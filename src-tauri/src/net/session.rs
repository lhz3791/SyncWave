// 会话运行时：加密帧读写线程 + 消息分发 + 心跳
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncWriteExt as _, BufWriter};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::mpsc;

use crate::error::AppError;
use crate::net::connman::{self, Outbound, PeerConn};
use crate::net::crypto::{AeadKind, SessionKeys};
use crate::net::protocol::codec::parse_binary_owned;
use crate::net::protocol::{codec, FrameFlags, Msg};
use crate::state::Core;

pub(crate) const DEVICE_NAME_CAP: &str = "device-name-v1";

/// 会话内二进制传输路由表
pub struct SessionCtx {
    pub inbound: Mutex<HashMap<String, mpsc::Sender<XferFrame>>>,
    /// 握手协商出的会话 AEAD（观测/日志用；握手完成前为 None）
    aead: Mutex<Option<AeadKind>>,
    pub(crate) sync_names: bool,
}

#[derive(Debug)]
pub enum XferFrame {
    Chunk(Vec<u8>),
    End(String),     // sha256 hex
    Cancel(String),  // 原因
}

impl SessionCtx {
    pub fn new() -> Self {
        Self::from_caps(&[])
    }

    pub(crate) fn from_caps(caps: &[String]) -> Self {
        Self {
            sync_names: caps.iter().any(|cap| cap == DEVICE_NAME_CAP),
            inbound: Mutex::new(HashMap::new()),
            aead: Mutex::new(None),
        }
    }

    pub fn set_aead(&self, kind: AeadKind) {
        *self.aead.lock().unwrap() = Some(kind);
    }

    pub fn aead(&self) -> Option<AeadKind> {
        *self.aead.lock().unwrap()
    }

    pub fn register(&self, tid: &str, tx: mpsc::Sender<XferFrame>) {
        self.inbound.lock().unwrap().insert(tid.to_string(), tx);
    }

    pub fn unregister(&self, tid: &str) {
        self.inbound.lock().unwrap().remove(tid);
    }
}

/// 启动已握手的会话：读写循环直至断开
pub async fn run_with_channel(
    core: Arc<Core>,
    socket: tokio::net::TcpStream,
    conn: Arc<PeerConn>,
    mut keys: SessionKeys,
    rx: mpsc::Receiver<Outbound>,
) {
    let ctx = conn.ctx.clone();
    // 记下协商结果：日志里能直接确认「新↔新走 AES-GCM、旧版本退回 ChaCha」
    ctx.set_aead(keys.kind);
    log::info!(
        "会话建立: {}（{}）AEAD={}",
        conn.name.read().clone(),
        conn.device_id,
        keys.kind.label()
    );
    let (rd, wr) = socket.into_split();
    let mut closed_rx = conn.closed.subscribe();
    let (send_keys, mut recv_keys) = keys.split();

    // 新连接先同步当前值（包括离线期间的改名），之后只响应实际变更。
    // 旧版无法解析新增的控制消息，未声明能力时不订阅。
    let names = ctx.sync_names.then(|| {
        let mut names = core.config.watch_device_name();
        names.mark_changed();
        names
    });
    let writer = tokio::spawn(writer_task(wr, send_keys, rx, names));
    core.emit_devices();

    // 心跳线程
    {
        let conn = conn.clone();
        let mut ping_rx = conn.closed.subscribe();
        tokio::spawn(async move {
            // 心跳周期可配（默认 30s）；每次唤醒先判死再发 ping，
            // 空闲时这条会话唯一的周期性活动就是它
            let mut tick = tokio::time::interval(connman::ping_interval());
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        if conn.since_pong() > connman::pong_timeout() {
                            log::warn!("对端 {} 心跳超时", conn.device_id);
                            conn.kill();
                            return;
                        }
                        let _ = conn.send_control(Msg::Ping { ts_ms: crate::peers::now_ms() }).await;
                    }
                    _ = ping_rx.changed() => return,
                }
            }
        });
    }

    // 读循环
    let mut rd = rd;
    loop {
        let frame = tokio::select! {
            f = codec::read_frame(&mut rd) => {
                match f { Ok(f) => f, Err(e) => { log::info!("会话 {} 读取结束: {e}", conn.device_id); break; } }
            }
            _ = closed_rx.changed() => break,
        };
        match frame.flags {
            FrameFlags::ENCRYPTED => {
                let pt = match recv_keys.open_msg(&frame.payload) {
                    Ok(p) => p,
                    Err(e) => {
                        log::warn!("解密失败，断开会话: {e}");
                        break;
                    }
                };
                let msg: Msg = match serde_json::from_slice(&pt) {
                    Ok(m) => m,
                    Err(e) => {
                        log::warn!("控制消息解析失败: {e}");
                        break;
                    }
                };
                let cont = dispatch_control(&core, &conn, &ctx, msg).await;
                if !cont {
                    break;
                }
            }
            FrameFlags::ENCRYPTED_BINARY => {
                let pt = match recv_keys.open_binary(frame.payload) {
                    Ok(p) => p,
                    Err(e) => {
                        log::warn!("数据解密失败: {e}");
                        break;
                    }
                };
                let (tid, _seq, data) = match parse_binary_owned(pt) {
                    Ok(x) => x,
                    Err(_) => continue,
                };
                let tid_hex = crate::identity::hex_encode(&tid);
                let sender = ctx.inbound.lock().unwrap().get(&tid_hex).cloned();
                if let Some(s) = sender {
                    let _ = s.send(XferFrame::Chunk(data)).await;
                }
            }
            FrameFlags::PLAIN => {
                log::warn!("会话中出现明文帧，忽略");
            }
            FrameFlags(_) => {
                log::warn!("未知帧类型，忽略");
            }
        }
    }

    conn.kill();
    core.conn.remove(&conn.device_id, conn.conn_id);
    let _ = writer.await;
    core.emit_devices();
    log::info!("会话结束: {}", conn.device_id);
}

async fn writer_task(
    wr: OwnedWriteHalf,
    mut keys: crate::net::crypto::SendHalf,
    mut rx: mpsc::Receiver<Outbound>,
    mut names: Option<tokio::sync::watch::Receiver<String>>,
) {
    let mut buf = BufWriter::with_capacity(64 * 1024, wr);
    loop {
        let out = if let Some(names) = &mut names {
            tokio::select! {
                result = names.changed() => {
                    if result.is_err() { break; }
                    let name = names.borrow_and_update().clone();
                    Outbound::Control(Msg::DeviceName { name })
                }
                o = rx.recv() => match o { Some(o) => o, None => break },
            }
        } else {
            match rx.recv().await { Some(o) => o, None => break }
        };
        let r = match out {
            Outbound::Control(m) => match serde_json::to_vec(&m) {
                Ok(json) => match keys.seal_msg(&json) {
                    Ok(ct) => codec::write_frame(&mut buf, FrameFlags::ENCRYPTED, &ct).await,
                    Err(e) => Err(e),
                },
                Err(e) => Err(AppError::protocol(format!("序列化: {e}"))),
            },
            Outbound::Binary {
                transfer_id,
                seq,
                data,
            } => {
                // 头部前插（一次 memmove）后就地加密：
                // 不再为每块 512KB 数据额外分配 payload 与密文两个缓冲
                let mut payload = data;
                payload.splice(
                    0..0,
                    transfer_id.iter().copied().chain(seq.to_be_bytes()),
                );
                match keys.seal_binary(payload) {
                    Ok(ct) => codec::write_frame(&mut buf, FrameFlags::ENCRYPTED_BINARY, &ct).await,
                    Err(e) => Err(e),
                }
            }
            Outbound::Kill => break,
        };
        if r.is_err() {
            break;
        }
        // 每帧 flush 保证低延迟（512KB 块摊薄成本）
        if tokio::io::AsyncWriteExt::flush(&mut buf).await.is_err() {
            break;
        }
    }
    let _ = buf.shutdown().await;
}

fn update_peer_name(core: &Core, conn: &PeerConn, name: &str) {
    let name = name.trim();
    if !crate::config::valid_device_name(name) || !conn.is_alive() {
        return;
    }
    *conn.name.write() = name.to_owned();
    if core.peers.remember_name(conn, name) {
        core.emit_devices();
    }
}

/// 返回 false 表示应结束会话
async fn dispatch_control(
    core: &Arc<Core>,
    conn: &Arc<PeerConn>,
    ctx: &Arc<SessionCtx>,
    msg: Msg,
) -> bool {
    match msg {
        Msg::DeviceName { name } => {
            if ctx.sync_names {
                update_peer_name(core, conn, &name);
            }
            true
        }
        Msg::Ping { ts_ms } => {
            conn.touch_pong();
            let _ = conn.send_control(Msg::Pong { ts_ms }).await;
            true
        }
        Msg::Pong { .. } => {
            conn.touch_pong();
            true
        }
        Msg::ClipText { head, text, html } => {
            crate::core::handle_inbound_text(core, conn, head, text, html).await;
            true
        }
        Msg::ClipImage {
            head,
            width,
            height,
            size,
            transfer_id,
        } => {
            crate::core::handle_announce_image(
                core,
                conn,
                head,
                width,
                height,
                size,
                transfer_id,
            )
            .await;
            true
        }
        Msg::ClipOffer {
            head,
            transfer_id,
            label,
            files,
            total_size,
        } => {
            crate::core::handle_announce_offer(
                core,
                conn,
                head,
                transfer_id,
                label,
                files,
                total_size,
            )
            .await;
            true
        }
        Msg::ClipPull {
            transfer_id,
        } => {
            // 拉取应答是长任务（整批文件流式发送）。这里绝不能 await：
            // 读循环是单循环逐帧 dispatch，一旦阻塞，对端回的 TransferAck /
            // Pong / ClipCancel 都读不进来 —— ack 的 waiter 只有读循环能
            // resolve，同步执行必然死等心跳判死（约 75s）后连人带连接一起失败。
            let core = core.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                crate::core::handle_pull(core, conn, transfer_id).await;
            });
            true
        }
        Msg::TransferAck {
            transfer_id,
            ok,
            error,
        } => {
            conn.resolve_waiter(
                &transfer_id,
                if ok {
                    Ok(())
                } else {
                    Err(error.unwrap_or_else(|| "传输失败".into()))
                },
            );
            true
        }
        Msg::ClipCancel {
            transfer_id,
            reason,
        } => {
            conn.resolve_waiter(&transfer_id, Err(reason.clone()));
            // 通知本地接收任务取消
            let sender = ctx.inbound.lock().unwrap().get(&transfer_id).cloned();
            if let Some(s) = sender {
                let _ = s.send(XferFrame::Cancel(reason)).await;
            }
            true
        }
        Msg::TransferEnd { transfer_id, sha256 } => {
            let sender = ctx.inbound.lock().unwrap().get(&transfer_id).cloned();
            match sender {
                Some(s) => {
                    let _ = s.send(XferFrame::End(sha256)).await;
                }
                None => {
                    // 没有对应的接收任务（已失败/已结束/未知 id）：直接回失败回执，
                    // 避免发送端干等 120s 后报"确认超时"
                    let _ = conn
                        .send_control(Msg::TransferAck {
                            transfer_id,
                            ok: false,
                            error: Some("传输已失效".into()),
                        })
                        .await;
                }
            }
            true
        }
        Msg::Bye { .. } => false,
    }
}

/// 会话结束前的清理（供调用方复用）
pub fn session_cleanup(core: &Arc<Core>, conn: &Arc<PeerConn>) {
    conn.kill();
    core.conn.remove(&conn.device_id, conn.conn_id);
}
