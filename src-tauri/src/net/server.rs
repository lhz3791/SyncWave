// TCP 服务器 + 会话握手 + 主动连接
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::discovery::DiscoveredDevice;
use crate::error::{AppError, AppResult};
use crate::net::connman::PeerConn;
use crate::net::crypto::{
    b64_decode, b64_encode, derive_session_keys, ephemeral_secret, AeadKind,
};
use crate::net::protocol::{codec, FrameFlags, PlainMsg};
use crate::net::session::{run_with_channel, SessionCtx, DEVICE_NAME_CAP};
use crate::peers::now_ms;
use crate::state::Core;
use x25519_dalek::{PublicKey as XPublicKey, StaticSecret as XSecret};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 探测是一次性短连接（Tailscale 发现用），超时给短一些，避免拖住整轮扫描
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// 探测报文里设备名的展示上限（对端数据不可信，先截断）
const PROBE_NAME_MAX_CHARS: usize = 64;

/// 主动连接一个已配对设备
pub async fn connect_to_peer(core: Arc<Core>, addr: String) -> AppResult<()> {    let stream = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect(addr.clone()),
    )
    .await
    .map_err(|_| AppError::net("连接超时"))??;
    // 禁用 Nagle：帧头（5B）与控制消息都是小段，Nagle + 对端 delayed ACK
    // 会给小消息叠 40ms 级延迟，抵消 writer 每帧 flush 的低延迟设计
    let _ = stream.set_nodelay(true);

    // 握手（发起方）
    let (eph_secret, hello) = build_hello(&core, b"ds-hello1");
    let (mut rd, mut wr) = stream.into_split();
    codec::write_frame(&mut wr, FrameFlags::PLAIN, &codec::plain_json(&hello)?).await?;

    let frame = tokio::time::timeout(HANDSHAKE_TIMEOUT, codec::read_frame(&mut rd)).await
        .map_err(|_| AppError::net("握手超时"))??;
    let PlainMsg::HelloAck {
        device_id,
        name,
        platform,
        ed_pk,
        eph_pk,
        port: _,
        caps,
        ts_ms,
        sig,
    } = codec::parse_plain(&frame.payload)?
    else {
        return Err(AppError::protocol("期待 HelloAck"));
    };

    let peer = verify_hello(
        &core,
        &device_id,
        &name,
        &platform,
        &ed_pk,
        &eph_pk,
        ts_ms,
        &sig,
        b"ds-hello2",
    )?;

    let mut keys = derive_session_keys(
        &eph_secret,
        &peer.eph,
        &core.identity.ed_public_bytes(),
        &peer.ed,
        true,
    )?;
    // 按对端宣告的算法协商会话 AEAD（老版本不带 caps 自动退回 ChaCha）
    keys.kind = AeadKind::negotiate(&caps);

    // 会话注册
    let (tx, rx) = PeerConn::new_channel();
    let ctx = Arc::new(SessionCtx::from_caps(&caps));
    let record_id = device_id.clone();
    let conn = PeerConn::wrap(
        device_id,
        name,
        platform,
        false,
        core.conn.next_conn_id(),
        tx,
        ctx.clone(),
    );
    if matches!(
        core.conn.register(conn.clone(), &core.device_id_hex()),
        crate::net::connman::RegisterOutcome::Dropped
    ) {
        conn.kill();
        return Ok(()); // 已有规范连接
    }
    // 记下这条路径能用：下次重连先试它（换网络后不用先等过期局域网地址超时）
    core.record_good_addr(&record_id, &addr);

    let socket = rd.reunite(wr).map_err(|e| AppError::net(format!("流重组失败: {e}")))?;
    run_with_channel(core, socket, conn, keys, rx).await;
    Ok(())
}

/// 探测一个地址上的 SyncWave 实例（Tailscale 等无组播的网络里的发现手段）：
/// 只做一次身份握手，不建立会话、不要求已配对，得到 device_id/名称/平台/端口。
pub async fn probe_peer(core: &Arc<Core>, target: SocketAddr) -> AppResult<DiscoveredDevice> {
    let stream = tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect(target))
        .await
        .map_err(|_| AppError::net("探测连接超时"))??;
    // 探测是一来一回两条小消息，不吃 Nagle 的亏
    let _ = stream.set_nodelay(true);
    let (mut rd, mut wr) = stream.into_split();

    let ts = now_ms();
    let msg = PlainMsg::Probe {
        device_id: core.device_id_hex(),
        name: core.device_name(),
        platform: std::env::consts::OS.to_string(),
        ed_pk: b64_encode(&core.identity.ed_public_bytes()),
        ts_ms: ts,
        sig: b64_encode(&core.identity.sign(&signed_material(b"ds-probe1", &[], ts))),
    };
    codec::write_frame(&mut wr, FrameFlags::PLAIN, &codec::plain_json(&msg)?).await?;

    let frame = tokio::time::timeout(PROBE_TIMEOUT, codec::read_frame(&mut rd))
        .await
        .map_err(|_| AppError::net("探测应答超时"))??;
    let PlainMsg::ProbeAck {
        device_id,
        name,
        platform,
        ed_pk,
        port,
        ts_ms,
        sig,
    } = codec::parse_plain(&frame.payload)?
    else {
        return Err(AppError::protocol("期待 ProbeAck"));
    };

    if device_id == core.device_id_hex() {
        return Err(AppError::protocol("探测到了自己"));
    }
    let ed = verify_signed(
        &device_id,
        &ed_pk,
        ts_ms,
        &sig,
        b"ds-probe2",
        &port.to_be_bytes(),
    )?;
    // 端口以对方自报为准（对方可能改过监听端口）
    let addr = SocketAddr::new(target.ip(), port);
    Ok(DiscoveredDevice {
        device_id,
        name: truncate_chars(&name, PROBE_NAME_MAX_CHARS),
        platform,
        fingerprint: crate::identity::fingerprint_of(&ed),
        addr: addr.to_string(),
        alt_addrs: Vec::new(),
        via: "tailscale".into(),
        last_seen_ms: now_ms(),
    })
}

/// 服务器主循环（端口可在设置中修改，周期性自检重绑）
pub async fn run_server(core: Arc<Core>) {
    loop {
        let port = core.port();
        match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
            Ok(listener) => {
                log::info!("TCP 服务监听 0.0.0.0:{port}");
                loop {
                    tokio::select! {
                        // 端口变更靠显式通知（CFG 改动时调 notify_port_changed），
                        // 不做周期自查，空闲时这个 select 只在 accept 上等待
                        _ = core.port_changed.notified() => {
                            if core.port() != port {
                                log::info!("端口变更，重新绑定");
                                break;
                            }
                        }
                        r = listener.accept() => {
                            match r {
                                Ok((socket, peer)) => {
                                    let core2 = core.clone();
                                    tokio::spawn(async move {
                                        if let Err(e) = handle_incoming(core2, socket).await {
                                            log::debug!("来自 {peer} 的连接结束: {e}");
                                        }
                                    });
                                }
                                Err(e) => log::warn!("accept 失败: {e}"),
                            }
                        }
                    }
                }
            }
            Err(e) => {
                log::warn!("绑定端口 {port} 失败: {e}");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

/// 处理入站连接：Hello → 会话；PairHello → 配对
async fn handle_incoming(core: Arc<Core>, socket: TcpStream) -> AppResult<()> {
    // 禁用 Nagle（本方向发送的小消息不被攒批，详见 connect_to_peer 处注释）
    let _ = socket.set_nodelay(true);
    // 入站连接的源端口是临时的，重连地址要用 Hello 里自报的监听端口 + 这里的对端 IP
    let peer_ip = socket.peer_addr().ok().map(|a| a.ip());
    let (mut rd, mut wr) = socket.into_split();
    let frame = tokio::time::timeout(HANDSHAKE_TIMEOUT, codec::read_frame(&mut rd)).await
        .map_err(|_| AppError::net("首帧超时"))??;
    let msg = codec::parse_plain(&frame.payload)?;

    match msg {
        PlainMsg::Probe {
            device_id,
            name: _,
            platform: _,
            ed_pk,
            ts_ms,
            sig,
        } => {
            // 探测：只要求身份自洽（device_id ↔ 公钥 + 签名），不要求已配对，
            // 也不建立会话；回一条带监听端口的应答后关连接
            verify_signed(&device_id, &ed_pk, ts_ms, &sig, b"ds-probe1", &[])?;
            if device_id == core.device_id_hex() {
                return Ok(());
            }
            let ts = now_ms();
            let port = core.port();
            let ack = PlainMsg::ProbeAck {
                device_id: core.device_id_hex(),
                name: core.device_name(),
                platform: std::env::consts::OS.to_string(),
                ed_pk: b64_encode(&core.identity.ed_public_bytes()),
                port,
                ts_ms: ts,
                sig: b64_encode(
                    &core
                        .identity
                        .sign(&signed_material(b"ds-probe2", &port.to_be_bytes(), ts)),
                ),
            };
            codec::write_frame(&mut wr, FrameFlags::PLAIN, &codec::plain_json(&ack)?).await?;
            Ok(())
        }
        PlainMsg::PairHello { .. } => {
            // 配对流程（复用 socket）
            let socket = rd.reunite(wr).map_err(|e| AppError::net(format!("流重组失败: {e}")))?;
            crate::pairing::handle_incoming_pairing(core, socket, msg).await?;
            Ok(())
        }
        PlainMsg::Hello {
            device_id,
            name,
            platform,
            ed_pk,
            eph_pk,
            port: peer_listen_port,
            caps,
            ts_ms,
            sig,
        } => {
            let peer = verify_hello(
                &core,
                &device_id,
                &name,
                &platform,
                &ed_pk,
                &eph_pk,
                ts_ms,
                &sig,
                b"ds-hello1",
            )?;

            // 回 HelloAck
            let (eph_secret, ack) = build_hello(&core, b"ds-hello2");
            codec::write_frame(&mut wr, FrameFlags::PLAIN, &codec::plain_json(&ack)?).await?;

            let mut keys = derive_session_keys(
                &eph_secret,
                &peer.eph,
                &core.identity.ed_public_bytes(),
                &peer.ed,
                false,
            )?;
            keys.kind = AeadKind::negotiate(&caps);

            let (tx, rx) = PeerConn::new_channel();
            let ctx = Arc::new(SessionCtx::from_caps(&caps));
            let device_id_for_record = device_id.clone();
            let conn = PeerConn::wrap(
                device_id,
                name,
                platform,
                true,
                core.conn.next_conn_id(),
                tx,
                ctx.clone(),
            );
            if matches!(
                core.conn.register(conn.clone(), &core.device_id_hex()),
                crate::net::connman::RegisterOutcome::Dropped
            ) {
                conn.kill();
                return Ok(());
            }
            // 记住这条能连通的地址（对端自报端口），下次重连/重启直接用它
            if let (Some(ip), true) = (peer_ip, peer_listen_port != 0) {
                core.record_good_addr(&device_id_for_record, &format!("{ip}:{peer_listen_port}"));
            }

            let socket = rd.reunite(wr).map_err(|e| AppError::net(format!("流重组失败: {e}")))?;
            run_with_channel(core, socket, conn, keys, rx).await;
            Ok(())
        }
        other => Err(AppError::protocol(format!("未知的握手消息: {:?}", first_tag(&other)))),
    }
}

// ---------------- Hello 构造与校验 ----------------

struct VerifiedPeer {
    ed: [u8; 32],
    eph: [u8; 32],
}

/// 待签名材料：prefix || extra || ts_be
fn signed_material(prefix: &[u8], extra: &[u8], ts_ms: u64) -> Vec<u8> {
    let mut msg = Vec::with_capacity(prefix.len() + extra.len() + 8);
    msg.extend_from_slice(prefix);
    msg.extend_from_slice(extra);
    msg.extend_from_slice(&ts_ms.to_be_bytes());
    msg
}

/// 校验「身份自洽」：device_id 由公钥派生 + 签名有效 + 时间窗内。
/// 不涉及与本地配对表的关系（配对校验在 verify_hello 里），因此探测报文也能用。
fn verify_signed(
    device_id: &str,
    ed_pk_b64: &str,
    ts_ms: u64,
    sig_b64: &str,
    prefix: &[u8],
    extra: &[u8],
) -> AppResult<[u8; 32]> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    let ed: [u8; 32] = b64_decode(ed_pk_b64)?
        .try_into()
        .map_err(|_| AppError::protocol("ed_pk 长度错误"))?;
    let vk = VerifyingKey::from_bytes(&ed)?;

    // device_id 与公钥绑定
    let derived = crate::identity::derive_device_id(&vk);
    let id_bytes = crate::peers::decode_device_id(device_id)
        .ok_or_else(|| AppError::protocol("device_id 格式错误"))?;
    if id_bytes != derived {
        return Err(AppError::protocol("device_id 与公钥不匹配"));
    }

    let sig: [u8; 64] = b64_decode(sig_b64)?
        .try_into()
        .map_err(|_| AppError::protocol("签名长度错误"))?;
    vk.verify(&signed_material(prefix, extra, ts_ms), &Signature::from_bytes(&sig))
        .map_err(|_| AppError::protocol("握手签名无效"))?;

    // 时间窗
    if now_ms().abs_diff(ts_ms) > 120_000 {
        return Err(AppError::protocol("握手时间戳偏差过大"));
    }
    Ok(ed)
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

#[allow(clippy::too_many_arguments)]
fn verify_hello(
    core: &Arc<Core>,
    device_id: &str,
    _name: &str,
    _platform: &str,
    ed_pk_b64: &str,
    eph_pk_b64: &str,
    ts_ms: u64,
    sig_b64: &str,
    prefix: &[u8],
) -> AppResult<VerifiedPeer> {
    if device_id == core.device_id_hex() {
        return Err(AppError::protocol("收到自己的连接"));
    }
    let eph: [u8; 32] = b64_decode(eph_pk_b64)?
        .try_into()
        .map_err(|_| AppError::protocol("eph_pk 长度错误"))?;
    let ed = verify_signed(device_id, ed_pk_b64, ts_ms, sig_b64, prefix, &eph)?;

    // 必须已配对且公钥与存储一致
    let stored = core
        .peers
        .get(device_id)
        .ok_or_else(|| AppError::NotPaired("设备未配对".into()))?;
    if stored.ed_pk != ed_pk_b64 {
        return Err(AppError::protocol("公钥与配对记录不一致"));
    }

    Ok(VerifiedPeer { ed, eph })
}

fn build_hello(core: &Arc<Core>, prefix: &[u8]) -> (XSecret, PlainMsg) {
    let eph = ephemeral_secret();
    let eph_pub = XPublicKey::from(&eph).to_bytes();
    let ts = now_ms();
    let sig = core
        .identity
        .sign(&signed_material(prefix, &eph_pub, ts));

    let mut caps = AeadKind::our_caps();
    caps.push(DEVICE_NAME_CAP.into());
    let msg = if prefix == b"ds-hello1" {
        PlainMsg::Hello {
            device_id: core.device_id_hex(),
            name: core.device_name(),
            platform: std::env::consts::OS.to_string(),
            ed_pk: b64_encode(&core.identity.ed_public_bytes()),
            eph_pk: b64_encode(&eph_pub),
            port: core.port(),
            caps,
            ts_ms: ts,
            sig: b64_encode(&sig),
        }
    } else {
        PlainMsg::HelloAck {
            device_id: core.device_id_hex(),
            name: core.device_name(),
            platform: std::env::consts::OS.to_string(),
            ed_pk: b64_encode(&core.identity.ed_public_bytes()),
            eph_pk: b64_encode(&eph_pub),
            port: core.port(),
            caps,
            ts_ms: ts,
            sig: b64_encode(&sig),
        }
    };
    (eph, msg)
}

fn first_tag(msg: &PlainMsg) -> &'static str {
    match msg {
        PlainMsg::Probe { .. } => "probe",
        PlainMsg::ProbeAck { .. } => "probe_ack",
        PlainMsg::Hello { .. } => "hello",
        PlainMsg::HelloAck { .. } => "hello_ack",
        PlainMsg::PairHello { .. } => "pair_hello",
        PlainMsg::PairHelloAck { .. } => "pair_hello_ack",
        PlainMsg::PairBegin { .. } => "pair_begin",
        PlainMsg::PairChallenge { .. } => "pair_challenge",
        PlainMsg::PairIdentity { .. } => "pair_identity",
        PlainMsg::PairDone {} => "pair_done",
        PlainMsg::PairReject { .. } => "pair_reject",
    }
}

// mpsc 引用（保持导入使用）
#[allow(dead_code)]
fn _assert_send(_: mpsc::Receiver<()>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    use crate::net::protocol::{ClipHead, FileMeta, Msg};
    use ed25519_dalek::{Signer, SigningKey};
    use rand::rngs::OsRng;

    /// 造一对自洽的 (device_id, ed_pk_b64, 签名函数)
    fn keypair() -> (SigningKey, String, String) {
        use rand::RngCore;
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        let sk = SigningKey::from_bytes(&seed);
        let pk = sk.verifying_key();
        let id = crate::identity::hex_encode(&crate::identity::derive_device_id(&pk));
        (sk, id, b64_encode(&pk.to_bytes()))
    }

    #[test]
    fn probe_signature_roundtrip_and_tamper() {
        let (sk, id, pk_b64) = keypair();
        let ts = now_ms();
        let port: u16 = 41830;
        let sig = b64_encode(&sk.sign(&signed_material(b"ds-probe2", &port.to_be_bytes(), ts)).to_bytes());

        let ed = verify_signed(&id, &pk_b64, ts, &sig, b"ds-probe2", &port.to_be_bytes()).unwrap();
        assert_eq!(crate::identity::fingerprint_of(&ed), crate::identity::fingerprint_of(&sk.verifying_key().to_bytes()));

        // 端口被篡改 → 验签失败
        assert!(verify_signed(&id, &pk_b64, ts, &sig, b"ds-probe2", &41831u16.to_be_bytes()).is_err());
        // device_id 与公钥不匹配 → 拒绝
        assert!(verify_signed(&"00".repeat(16), &pk_b64, ts, &sig, b"ds-probe2", &port.to_be_bytes()).is_err());
        // 时间戳超出窗口 → 拒绝
        let old = ts.saturating_sub(600_000);
        let sig_old = b64_encode(&sk.sign(&signed_material(b"ds-probe2", &port.to_be_bytes(), old)).to_bytes());
        assert!(verify_signed(&id, &pk_b64, old, &sig_old, b"ds-probe2", &port.to_be_bytes()).is_err());
        // 前缀不同（探测报文被当成握手签名）→ 拒绝
        assert!(verify_signed(&id, &pk_b64, ts, &sig, b"ds-hello2", &port.to_be_bytes()).is_err());
    }

    #[test]
    fn hello_signature_includes_ephemeral_key() {
        let (sk, id, pk_b64) = keypair();
        let ts = now_ms();
        let eph = [7u8; 32];
        let sig = b64_encode(&sk.sign(&signed_material(b"ds-hello1", &eph, ts)).to_bytes());
        assert!(verify_signed(&id, &pk_b64, ts, &sig, b"ds-hello1", &eph).is_ok());
        assert!(verify_signed(&id, &pk_b64, ts, &sig, b"ds-hello1", &[8u8; 32]).is_err());
    }

    #[test]
    fn hello_caps_is_not_part_of_signature() {
        // caps 只做能力协商、不进签名材料：这是老版本互通的前提
        // （老版本的签名材料也不含 caps，双方对同一 prefix||eph||ts 验签必须成功）。
        // 若未来把 caps 加进 signed_material，本测试会失败提醒你重新评估兼容性
        let (sk, id, pk_b64) = keypair();
        let ts = now_ms();
        let eph = [9u8; 32];
        let sig = b64_encode(&sk.sign(&signed_material(b"ds-hello1", &eph, ts)).to_bytes());
        let hello_new = PlainMsg::Hello {
            device_id: id.clone(),
            name: "新".into(),
            platform: "linux".into(),
            ed_pk: pk_b64.clone(),
            eph_pk: b64_encode(&eph),
            port: 41830,
            caps: AeadKind::our_caps(),
            ts_ms: ts,
            sig: sig.clone(),
        };
        let hello_old = PlainMsg::Hello {
            device_id: id.clone(),
            name: "旧".into(),
            platform: "linux".into(),
            ed_pk: pk_b64.clone(),
            eph_pk: b64_encode(&eph),
            port: 0,
            caps: Vec::new(),
            ts_ms: ts,
            sig: sig.clone(),
        };
        for msg in [hello_new, hello_old] {
            // 无论 caps 有无/内容，签名都基于同一 prefix||eph||ts，验签必须成功
            verify_signed(&id, &pk_b64, ts, &sig, b"ds-hello1", &eph).unwrap();
            // 能完整往返解析（字段缺省/顺序都兼容）
            let bytes = codec::plain_json(&msg).unwrap();
            assert!(matches!(codec::parse_plain(&bytes).unwrap(), PlainMsg::Hello { .. }));
        }
    }

    #[test]
    fn probe_ack_name_is_truncated() {
        let long = "名".repeat(200);
        assert_eq!(truncate_chars(&long, 64).chars().count(), 64);
        assert_eq!(truncate_chars("短", 64), "短");
    }

    fn core_in(dir: &std::path::Path, name: &str) -> Arc<Core> {
        let cfg = Arc::new(crate::config::Config::load(dir).unwrap());
        cfg.update(|s| {
            s.device_name = name.into();
            s.port = 41830;
        })
        .unwrap();
        let id = Arc::new(crate::identity::Identity::load_or_create(dir).unwrap());
        let peers = Arc::new(crate::peers::PeerStore::load(dir).unwrap());
        Core::new(cfg, id, peers, true).unwrap()
    }

    /// 探测的端到端回环：服务端跑真实 handle_incoming，客户端跑 probe_peer
    #[tokio::test]
    async fn probe_roundtrip_returns_peer_identity_and_port() {
        let server_dir = tempfile::tempdir().unwrap();
        let server_core = core_in(server_dir.path(), "服务端");
        let server_id = server_core.device_id_hex();

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_core = server_core.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let c = accept_core.clone();
                tokio::spawn(async move {
                    let _ = handle_incoming(c, sock).await;
                });
            }
        });

        let client_dir = tempfile::tempdir().unwrap();
        let client_core = core_in(client_dir.path(), "客户端");
        let dev = probe_peer(
            &client_core,
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        )
        .await
        .unwrap();

        assert_eq!(dev.device_id, server_id);
        assert_eq!(dev.name, "服务端");
        assert_eq!(dev.via, "tailscale");
        // 端口以对方自报的监听端口为准（不是本次连接的临时端口）
        assert_eq!(dev.addr, "127.0.0.1:41830");
        assert_eq!(
            dev.fingerprint,
            crate::identity::fingerprint_of(&server_core.identity.ed_public_bytes())
        );
    }

    #[test]
    fn probe_target_addr_keeps_ip_and_peer_port() {        // 探测到的地址应当用「对方自报端口」而不是我们自己连的端口
        let target: SocketAddr = "100.64.1.2:41830".parse().unwrap();
        let addr = SocketAddr::new(target.ip(), 42999);
        assert_eq!(addr.to_string(), "100.64.1.2:42999");
        assert!(matches!(target.ip(), IpAddr::V4(Ipv4Addr { .. })));
    }

    // ---- 端到端拉取传输（真实 TCP + 握手 + 加密会话）----

    fn pair_each_other(a: &Arc<Core>, b: &Arc<Core>) {
        let mk = |c: &Arc<Core>| crate::peers::PairedPeer {
            device_id: c.device_id_hex(),
            ed_pk: b64_encode(&c.identity.ed_public_bytes()),
            name: c.device_name(),
            platform: "linux".into(),
            fingerprint: crate::identity::fingerprint_of(&c.identity.ed_public_bytes()),
            paired_at_ms: now_ms(),
            last_sync_ms: now_ms(),
            last_addrs: Vec::new(),
        };
        a.peers.upsert(mk(b)).unwrap();
        b.peers.upsert(mk(a)).unwrap();
    }

    async fn wait_until(deadline: std::time::Instant, mut f: impl FnMut() -> bool, msg: &str) {
        while !f() {
            assert!(std::time::Instant::now() < deadline, "{msg}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn paired_names_sync_on_connect_and_rename_without_clipboard_traffic() {
        use crate::commands::{self, Action};
        use crate::native::Page;

        let a_dir = tempfile::tempdir().unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let a = core_in(a_dir.path(), "A");
        let b = core_in(b_dir.path(), "B");
        pair_each_other(&a, &b);
        let aid = a.device_id_hex();
        let bid = b.device_id_hex();
        let original = a.peers.get(&bid).unwrap();
        a.set_sync(false);
        b.config.update(|s| s.device_name = "离线改名".into()).unwrap();

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = b.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            handle_incoming(server, socket).await.unwrap();
        });
        tokio::spawn(connect_to_peer(a.clone(), address.to_string()));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        wait_until(deadline, || a.peers.get(&bid).unwrap().name == "离线改名", "重连未同步名称").await;
        let conn = a.conn.get(&bid).unwrap();
        assert!(conn.ctx.sync_names);
        commands::perform(&a, Page::Settings, Action::Rename("  Desk  ".into()));
        commands::perform(&b, Page::Settings, Action::Rename("工作站".into()));
        wait_until(deadline, || {
            a.peers.get(&bid).unwrap().name == "工作站" && b.peers.get(&aid).unwrap().name == "Desk"
        }, "在线改名未双向同步").await;
        assert_eq!(a.conn.get(&bid).unwrap().conn_id, conn.conn_id);
        assert_eq!(conn.name.read().as_str(), "工作站");
        assert!(a.history.list().is_empty() && b.history.list().is_empty());

        // 过期的发现结果不能遮住已确认的名称，断开和重新加载后仍应保留。
        a.registry.upsert(DiscoveredDevice {
            device_id: bid.clone(), name: "B".into(), platform: "linux".into(),
            fingerprint: original.fingerprint.clone(), addr: address.to_string(),
            alt_addrs: vec![], via: "mdns".into(), last_seen_ms: now_ms(),
        });
        assert_eq!(commands::rows(&a, Page::Settings)[0].title, "工作站");
        conn.kill();
        wait_until(deadline, || a.conn.get(&bid).is_none(), "会话没有结束").await;
        assert_eq!(commands::rows(&a, Page::Settings)[0].title, "工作站");
        let saved = crate::peers::PeerStore::load(a_dir.path()).unwrap().get(&bid).unwrap();
        assert_eq!(saved.name, "工作站");
        assert_eq!(saved.ed_pk, original.ed_pk);
        assert_eq!(saved.paired_at_ms, original.paired_at_ms);
        assert!(saved.last_addrs.contains(&address.to_string()));
    }

    /// 覆盖拉取传输全链路。关键回归断点是「传输期间并发控制消息仍能被对端处理」：
    /// 若 ClipPull 在读循环里同步执行整个传输，对端的 TransferAck / 本端的其它
    /// 入站帧都要等心跳判死（约 75s）才能被读到——并发文本永远到不了服务端历史。
    #[tokio::test]
    async fn end_to_end_pull_with_concurrent_text() {
        let server_dir = tempfile::tempdir().unwrap();
        let server_core = core_in(server_dir.path(), "服务端");
        let client_dir = tempfile::tempdir().unwrap();
        let client_core = core_in(client_dir.path(), "客户端");
        pair_each_other(&server_core, &client_core);
        let server_id = server_core.device_id_hex();

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_core = server_core.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let c = accept_core.clone();
                tokio::spawn(async move {
                    let _ = handle_incoming(c, sock).await;
                });
            }
        });

        let dial_core = client_core.clone();
        tokio::spawn(async move {
            let _ = connect_to_peer(dial_core, format!("127.0.0.1:{port}")).await;
        });

        wait_until(
            std::time::Instant::now() + Duration::from_secs(5),
            || client_core.conn.get(&server_id).is_some(),
            "客户端未在 5s 内连上服务端",
        )
        .await;

        // 双方都是新版本 → 必须协商出 AES-GCM；握手确实把 caps 用上了才有此结果
        wait_until(
            std::time::Instant::now() + Duration::from_secs(2),
            || {
                client_core
                    .conn
                    .get(&server_id)
                    .map(|c| c.ctx.aead() == Some(crate::net::crypto::AeadKind::Aes256Gcm))
                    .unwrap_or(false)
            },
            "新版本会话未协商出 aes256gcm",
        )
        .await;

        // 服务端登记可拉取文件（1.2MB，跨 3 个 512KB 块）
        let data: Vec<u8> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
        let data_path = server_dir.path().join("data.bin");
        std::fs::write(&data_path, &data).unwrap();
        let tid = "ab".repeat(16);
        let head = ClipHead {
            id: uuid::Uuid::new_v4().to_string(),
            origin_device_id: server_id.clone(),
            origin_name: "服务端".into(),
            ts_ms: now_ms(),
        };
        let file_meta = FileMeta {
            path: "data.bin".into(),
            size: data.len() as u64,
            is_dir: false,
        };
        server_core.remember_outgoing(
            &tid,
            crate::state::OutgoingItem {
                head: head.clone(),
                kind: crate::state::OutgoingKind::Files {
                    paths: vec![data_path],
                    label: "data.bin".into(),
                    files: vec![file_meta.clone()],
                },
                created_ms: now_ms(),
            },
        );

        // 客户端登记待下载条目（等价于收到 ClipOffer 后的状态）
        let recv_dir = client_dir.path().join("recv");
        client_core
            .config
            .update(|s| s.receive_dir = recv_dir.to_string_lossy().into_owned())
            .unwrap();
        let item = crate::history::new_item(
            "in",
            &server_id,
            "服务端",
            crate::history::HistoryPayload::Files {
                files: vec![crate::history::FileEntry {
                    name: "data.bin".into(),
                    size: data.len() as u64,
                    path: None,
                }],
                local_dir: None,
                pending: true,
            },
        );
        let history_id = item.id.clone();
        let _ = client_core.history.push(item);
        client_core.remember_incoming(crate::state::IncomingItem {
            head,
            transfer_id: tid,
            device_id: server_id.clone(),
            history_id: history_id.clone(),
            label: "data.bin".into(),
            kind: crate::state::IncomingKind::Files {
                files: vec![file_meta],
                total: data.len() as u64,
            },
            created_ms: now_ms(),
        });

        // 发起拉取，然后立刻并发广播一条文本
        crate::core::pull_pending(client_core.clone(), &history_id)
            .await
            .unwrap();
        crate::core::broadcast_text(
            &client_core,
            ClipHead {
                id: uuid::Uuid::new_v4().to_string(),
                origin_device_id: client_core.device_id_hex(),
                origin_name: "客户端".into(),
                ts_ms: now_ms(),
            },
            "传输期间的并发消息".into(),
            None,
        )
        .await;

        // 文件完整到达
        wait_until(
            std::time::Instant::now() + Duration::from_secs(10),
            || !client_core.history.list()[0].is_pending(),
            "10s 内未完成接收",
        )
        .await;
        let item = client_core.history.list()[0].clone();
        let local_dir = match &item.payload {
            crate::history::HistoryPayload::Files { local_dir, .. } => {
                local_dir.clone().unwrap()
            }
            _ => panic!("类型不对"),
        };
        assert_eq!(
            std::fs::read(std::path::Path::new(&local_dir).join("data.bin")).unwrap(),
            data
        );

        // 并发文本及时到达服务端（读循环未被拉取应答阻塞的回归断言）
        wait_until(
            std::time::Instant::now() + Duration::from_secs(3),
            || {
                server_core.history.list().iter().any(|it| matches!(
                    &it.payload,
                    crate::history::HistoryPayload::Text { text, .. }
                        if text == "传输期间的并发消息"
                ))
            },
            "传输期间的控制消息 3s 内未到达服务端——读循环疑似被拉取应答阻塞",
        )
        .await;
    }

    /// 老版本互通：模拟一个「Hello 不带 caps」的旧客户端（本轮改动前的线格式），
    /// 验证签名仍可以通过、会话退回 chacha20poly1305、并且真正能传数据。
    /// （旧版本的握手签名字节不含 caps，HKDF info 也未变，所以能互解）
    #[tokio::test]
    async fn old_peer_without_caps_falls_back_to_chacha() {
        let server_dir = tempfile::tempdir().unwrap();
        let server_core = core_in(server_dir.path(), "服务端");
        let client_dir = tempfile::tempdir().unwrap();
        let client_core = core_in(client_dir.path(), "旧版客户端");
        pair_each_other(&server_core, &client_core);
        let server_id = server_core.device_id_hex();
        let client_id = client_core.device_id_hex();

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_core = server_core.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let c = accept_core.clone();
                tokio::spawn(async move {
                    let _ = handle_incoming(c, sock).await;
                });
            }
        });

        // ---- 客户端：按旧版本的线格式握手（Hello 里根本没有 caps 字段）----
        let mut sock = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
        let _ = sock.set_nodelay(true);
        let (eph_secret, mut hello) = build_hello(&client_core, b"ds-hello1");
        let mut v = serde_json::to_value(&hello).unwrap();
        assert!(v.get("caps").is_some(), "新版本 Hello 应带 caps");
        v.as_object_mut().unwrap().remove("caps");
        hello = serde_json::from_value(v).unwrap();
        codec::write_frame(&mut sock, FrameFlags::PLAIN, &codec::plain_json(&hello).unwrap())
            .await
            .unwrap();

        let frame = codec::read_frame(&mut sock).await.unwrap();
        let PlainMsg::HelloAck {
            device_id,
            name,
            platform,
            ed_pk,
            eph_pk,
            caps,
            ts_ms,
            sig,
            ..
        } = codec::parse_plain(&frame.payload).unwrap()
        else {
            panic!("期待 HelloAck");
        };
        // 服务端（新版本）仍会宣告自己的 caps，但客户端（旧版本）会忽略它
        assert!(caps.iter().any(|c| c == "chacha20poly1305"));
        let peer = verify_hello(
            &client_core,
            &device_id,
            &name,
            &platform,
            &ed_pk,
            &eph_pk,
            ts_ms,
            &sig,
            b"ds-hello2",
        )
        .unwrap();
        let mut keys = derive_session_keys(
            &eph_secret,
            &peer.eph,
            &client_core.identity.ed_public_bytes(),
            &peer.ed,
            true,
        )
        .unwrap();
        // 旧版本不知道协商：这就是它唯一的算法
        keys.kind = AeadKind::ChaCha20Poly1305;

        let (tx, rx) = PeerConn::new_channel();
        let conn = PeerConn::wrap(
            server_id.clone(),
            "服务端".into(),
            "linux".into(),
            false,
            client_core.conn.next_conn_id(),
            tx,
            Arc::new(crate::net::session::SessionCtx::new()),
        );
        let _ = client_core.conn.register(conn.clone(), &client_id);
        let run_core = client_core.clone();
        tokio::spawn(async move {
            run_with_channel(run_core, sock, conn, keys, rx).await;
        });

        // 服务端必须协商出 chacha（对端没宣告 aes）
        wait_until(
            std::time::Instant::now() + Duration::from_secs(5),
            || {
                server_core
                    .conn
                    .get(&client_id)
                    .map(|c| c.ctx.aead() == Some(AeadKind::ChaCha20Poly1305))
                    .unwrap_or(false)
            },
            "服务端未在 5s 内以 chacha 建立会话",
        )
        .await;

        assert!(!server_core.conn.get(&client_id).unwrap().ctx.sync_names);
        assert!(!SessionCtx::from_caps(&AeadKind::our_caps()).sync_names);

        // 真正跑一条加密消息：能到就说明双向密钥与帧格式都与旧版一致
        let text = "来自旧版本客户端的消息";
        assert!(
            client_core
                .conn
                .get(&server_id)
                .unwrap()
                .send_control(Msg::ClipText {
                    head: ClipHead {
                        id: uuid::Uuid::new_v4().to_string(),
                        origin_device_id: client_id.clone(),
                        origin_name: "旧版客户端".into(),
                        ts_ms: now_ms(),
                    },
                    text: text.into(),
                    html: None,
                })
                .await,
            "发送失败（会话已断）"
        );
        wait_until(
            std::time::Instant::now() + Duration::from_secs(3),
            || {
                server_core.history.list().iter().any(|it| matches!(
                    &it.payload,
                    crate::history::HistoryPayload::Text { text: t, .. } if t == text
                ))
            },
            "旧版本格式的加密消息未被服务端接收",
        )
        .await;
    }

    // ---- 性能基准（默认 ignore，手动跑：
    //      cargo test --release perf_ -- --ignored --nocapture --test-threads=1）----

    fn vm_hwm_kb() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|l| l.starts_with("VmHWM:"))
            .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse().ok()))
            .unwrap_or(0)
    }

    /// 全链路吞吐：真实 TCP + 握手 + 加密会话 + 512MB 拉取传输（回环，tmpfs 无磁盘干扰）。
    /// 顺带测小消息（ClipText）端到端延迟与内存峰值。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "性能基准，手动跑"]
    async fn perf_transfer_throughput() {
        let server_dir = tempfile::tempdir().unwrap();
        let server_core = core_in(server_dir.path(), "服务端");
        let client_dir = tempfile::tempdir().unwrap();
        let client_core = core_in(client_dir.path(), "客户端");
        pair_each_other(&server_core, &client_core);
        let server_id = server_core.device_id_hex();

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_core = server_core.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let c = accept_core.clone();
                tokio::spawn(async move {
                    let _ = handle_incoming(c, sock).await;
                });
            }
        });
        let dial_core = client_core.clone();
        tokio::spawn(async move {
            let _ = connect_to_peer(dial_core, format!("127.0.0.1:{port}")).await;
        });
        wait_until(
            std::time::Instant::now() + Duration::from_secs(5),
            || client_core.conn.get(&server_id).is_some(),
            "客户端未在 5s 内连上服务端",
        )
        .await;

        // ---- 小消息端到端延迟（ClipText 广播 → 对端历史落地）----
        // 注意：入站按 ts_ms 严格递增去重（SeqGuard），间隔仅 1~2ms 的连发
        // 可能落在同一毫秒而被丢弃——这里显式递增 ts，避免把去重当成丢包
        let ts_base = now_ms();
        let mut latencies_ms: Vec<f64> = Vec::new();
        for i in 0..20u32 {
            let tag = format!("perf-msg-{i}");
            let t0 = std::time::Instant::now();
            crate::core::broadcast_text(
                &client_core,
                ClipHead {
                    id: uuid::Uuid::new_v4().to_string(),
                    origin_device_id: client_core.device_id_hex(),
                    origin_name: "客户端".into(),
                    ts_ms: ts_base + i as u64,
                },
                tag.clone(),
                None,
            )
            .await;
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                let got = server_core
                    .history
                    .list()
                    .iter()
                    .any(|it| matches!(&it.payload,
                        crate::history::HistoryPayload::Text { text, .. } if text == &tag));
                if got {
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "小消息 {tag} 未到达");
                tokio::time::sleep(Duration::from_micros(200)).await;
            }
            latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        latencies_ms.sort_by(|a, b| a.total_cmp(b));
        let avg: f64 = latencies_ms.iter().sum::<f64>() / latencies_ms.len() as f64;
        println!(
            "小消息延迟(20条): avg {avg:.2}ms  p50 {:.2}ms  max {:.2}ms",
            latencies_ms[latencies_ms.len() / 2],
            latencies_ms[latencies_ms.len() - 1]
        );

        // ---- 512MB 拉取传输吞吐 ----
        const TOTAL: usize = 512 * 1024 * 1024;
        let chunk: Vec<u8> = (0..512 * 1024u32).map(|i| (i % 251) as u8).collect();
        let data_path = server_dir.path().join("big.bin");
        {
            use std::io::Write as _;
            let mut f = std::io::BufWriter::new(
                std::fs::File::create(&data_path).unwrap(),
            );
            for _ in 0..TOTAL / chunk.len() {
                f.write_all(&chunk).unwrap();
            }
            f.flush().unwrap();
        }
        let tid = "cd".repeat(16);
        let head = ClipHead {
            id: uuid::Uuid::new_v4().to_string(),
            origin_device_id: server_id.clone(),
            origin_name: "服务端".into(),
            ts_ms: now_ms(),
        };
        let file_meta = FileMeta {
            path: "big.bin".into(),
            size: TOTAL as u64,
            is_dir: false,
        };
        server_core.remember_outgoing(
            &tid,
            crate::state::OutgoingItem {
                head: head.clone(),
                kind: crate::state::OutgoingKind::Files {
                    paths: vec![data_path],
                    label: "big.bin".into(),
                    files: vec![file_meta.clone()],
                },
                created_ms: now_ms(),
            },
        );
        let recv_dir = client_dir.path().join("recv");
        client_core
            .config
            .update(|s| s.receive_dir = recv_dir.to_string_lossy().into_owned())
            .unwrap();
        let item = crate::history::new_item(
            "in",
            &server_id,
            "服务端",
            crate::history::HistoryPayload::Files {
                files: vec![crate::history::FileEntry {
                    name: "big.bin".into(),
                    size: TOTAL as u64,
                    path: None,
                }],
                local_dir: None,
                pending: true,
            },
        );
        let history_id = item.id.clone();
        let _ = client_core.history.push(item);
        client_core.remember_incoming(crate::state::IncomingItem {
            head,
            transfer_id: tid,
            device_id: server_id.clone(),
            history_id: history_id.clone(),
            label: "big.bin".into(),
            kind: crate::state::IncomingKind::Files {
                files: vec![file_meta],
                total: TOTAL as u64,
            },
            created_ms: now_ms(),
        });

        let hwm_before = vm_hwm_kb();
        let t0 = std::time::Instant::now();
        crate::core::pull_pending(client_core.clone(), &history_id)
            .await
            .unwrap();
        wait_until(
            std::time::Instant::now() + Duration::from_secs(120),
            || !client_core.history.list()[0].is_pending(),
            "120s 内未完成 512MB 接收",
        )
        .await;
        let dt = t0.elapsed();
        let hwm_delta_mb = (vm_hwm_kb().saturating_sub(hwm_before)) as f64 / 1024.0;

        // 完整性校验
        let item = client_core.history.list()[0].clone();
        let local_dir = match &item.payload {
            crate::history::HistoryPayload::Files { local_dir, .. } => {
                local_dir.clone().unwrap()
            }
            _ => panic!("类型不对"),
        };
        let got = std::fs::read(std::path::Path::new(&local_dir).join("big.bin")).unwrap();
        assert_eq!(got.len(), TOTAL, "大小不符");
        assert_eq!(&got[..chunk.len()], &chunk[..], "首块内容不符");
        assert_eq!(&got[TOTAL - chunk.len()..], &chunk[..], "末块内容不符");

        println!(
            "全链路 512MB 拉取: {:.2}s = {:.0} MB/s（回环，含双向 SHA-256、会话 AEAD、tmpfs 读写）",
            dt.as_secs_f64(),
            (TOTAL as f64 / 1024.0 / 1024.0) / dt.as_secs_f64()
        );
        println!("内存峰值增量: {hwm_delta_mb:.0} MB");
    }

    /// 对照组：裸 tokio TCP 回环 echo（同样 512KB 块，无加密无协议），估 TCP 本身的上限
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "性能基准，手动跑"]
    async fn perf_bare_tcp_loopback() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 512 * 1024];
                    loop {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if sock.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });

        let sock = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let _ = sock.set_nodelay(true);
        let (mut rd, mut wr) = sock.into_split();

        const TOTAL: usize = 512 * 1024 * 1024;
        let chunk = vec![0xABu8; 512 * 1024];
        let drain = tokio::spawn(async move {
            let mut sink = vec![0u8; 512 * 1024];
            let mut left = TOTAL;
            while left > 0 {
                let n = rd.read(&mut sink).await.unwrap();
                left -= n;
            }
        });
        let t0 = std::time::Instant::now();
        for _ in 0..TOTAL / chunk.len() {
            wr.write_all(&chunk).await.unwrap();
        }
        drain.await.unwrap();
        let dt = t0.elapsed();
        println!(
            "裸 TCP 回环 echo 512MB: {:.2}s = {:.0} MB/s（单向有效吞吐）",
            dt.as_secs_f64(),
            (TOTAL as f64 / 1024.0 / 1024.0) / dt.as_secs_f64()
        );
    }
}
