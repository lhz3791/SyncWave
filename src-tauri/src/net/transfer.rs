// 分块传输：拉取应答端（chunks→TransferEnd→TransferAck）与接收端任务
use crate::i18n::tr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

use crate::error::AppResult;
use crate::net::connman::PeerConn;
use crate::net::protocol::{ClipHead, FileMeta, Msg, CHUNK_SIZE};
use crate::net::session::XferFrame;
use crate::peers::now_ms;
use crate::state::Core;

/// 传输进度事件节流器
struct Throttle {
    last_ms: u64,
    last_pct: u8,
}

impl Throttle {
    fn new() -> Self {
        Self {
            last_ms: 0,
            last_pct: 0,
        }
    }
    fn should_emit(&mut self, pct: u8, done: bool) -> bool {
        let now = now_ms();
        if done || now.saturating_sub(self.last_ms) > 300 || pct.saturating_sub(self.last_pct) >= 5 {
            self.last_ms = now;
            self.last_pct = pct;
            true
        } else {
            false
        }
    }
}

// ---------------- 发送端 ----------------

pub fn sanitize_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ' | '(' | ')') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        "batch".into()
    } else {
        trimmed.chars().take(80).collect()
    }
}

/// 批次成员（发送端展开后的条目）
#[derive(Debug, Clone)]
pub struct BatchEntry {
    pub path: PathBuf,
    /// 相对批次目录的路径
    pub rel: String,
    pub size: u64,
    /// 空目录占位（不传数据，接收端直接建目录）
    pub is_dir: bool,
}

fn walk_dir(dir: &Path, prefix: &str, out: &mut Vec<BatchEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = p
            .file_name()
            .map(|n| sanitize_component(&n.to_string_lossy()))
            .unwrap_or_else(|| "entry".into());
        let rel = format!("{prefix}/{name}");
        if p.is_dir() {
            let before = out.len();
            walk_dir(&p, &rel, out);
            if out.len() == before {
                // 空子目录：占位保留，否则接收端会丢掉它
                out.push(BatchEntry {
                    path: p,
                    rel,
                    size: 0,
                    is_dir: true,
                });
            }
        } else {
            let sz = e.metadata().map(|m| m.len()).unwrap_or(0);
            out.push(BatchEntry {
                path: p,
                rel,
                size: sz,
                is_dir: false,
            });
        }
    }
}

/// 展开一批顶层路径（目录递归、保留空目录）
pub fn collect_batch(paths: &[PathBuf]) -> Vec<BatchEntry> {
    let mut out: Vec<BatchEntry> = Vec::new();
    for p in paths {
        let top_name = p
            .file_name()
            .map(|n| sanitize_component(&n.to_string_lossy()))
            .unwrap_or_else(|| "batch".into());
        if p.is_dir() {
            let before = out.len();
            walk_dir(p, &top_name, &mut out);
            if out.len() == before {
                out.push(BatchEntry {
                    path: p.clone(),
                    rel: top_name,
                    size: 0,
                    is_dir: true,
                });
            }
        } else {
            let sz = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            out.push(BatchEntry {
                path: p.clone(),
                rel: top_name,
                size: sz,
                is_dir: false,
            });
        }
    }
    out
}

/// 入站相对路径 → 本机目标路径（过滤 `..`/空段，阻止目录穿越）
pub fn inbound_target(dir: &Path, rel: &str) -> Option<PathBuf> {
    let rel_clean = rel.replace('\\', "/");
    let parts: Vec<&str> = rel_clean
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".." && *s != ".")
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(dir.join(parts.iter().collect::<PathBuf>()))
}

/// 单文件落盘：与已有文件重名时追加 " (n)"，用 create_new 原子抢占名字
async fn unique_file(base: &Path, name: &str) -> crate::error::AppResult<PathBuf> {
    let cleaned = sanitize_component(name);
    let p = Path::new(&cleaned);
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&cleaned)
        .to_string();
    let ext = p.extension().and_then(|s| s.to_str()).map(|s| s.to_string());
    tokio::fs::create_dir_all(base).await?;
    for i in 0..10_000u32 {
        let file_name = match (&ext, i) {
            (Some(e), 0) => format!("{stem}.{e}"),
            (Some(e), n) => format!("{stem} ({n}).{e}"),
            (None, 0) => stem.clone(),
            (None, n) => format!("{stem} ({n})"),
        };
        let candidate = base.join(file_name);
        match tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
            .await
        {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(base.join(format!("{stem}-{}", uuid::Uuid::new_v4())))
}

/// 接收中断时清理：单文件只删自己，批次目录整目录删
async fn cleanup_partial(dir: &Path, files: &[FileMeta], flat: bool) {
    if flat {
        for f in files {
            if let Some(p) = inbound_target(dir, &f.path) {
                let _ = tokio::fs::remove_file(&p).await;
            }
        }
    } else {
        let _ = tokio::fs::remove_dir_all(dir).await;
    }
}

async fn unique_dir(base: &Path, label: &str) -> PathBuf {
    let stem = sanitize_component(label);
    let _ = tokio::fs::create_dir_all(base).await;
    // 用 create_dir 的原子性抢名字，避免两个并发批次选中同一个目录
    for i in 0..10_000 {
        let candidate = if i == 0 {
            base.join(&stem)
        } else {
            base.join(format!("{stem} ({i})"))
        };
        match tokio::fs::create_dir(&candidate).await {
            Ok(()) => return candidate,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => break,
        }
    }
    let fallback = base.join(format!("{stem}-{}", uuid::Uuid::new_v4()));
    let _ = tokio::fs::create_dir_all(&fallback).await;
    fallback
}

/// 把一批文件/目录发送给一个对端（图片传单文件路径）
/// 发送一条已宣告的图片（接收端已注册好入站任务，这里直接流式发送）
pub async fn send_image_data(
    core: Arc<Core>,
    conn: Arc<PeerConn>,
    transfer_id: &str,
    path: PathBuf,
    width: u32,
    height: u32,
) -> Result<(), String> {
    let label = tr_format!("图片 {width}×{height}", "Image {width}×{height}");
    let size = std::fs::metadata(&path)
        .map(|m| m.len())
        .map_err(|e| tr_format!("读取图片元数据失败: {e}", "Cannot read image metadata: {e}"))?;
    let rel = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image.png".into());
    let entries = vec![BatchEntry {
        path,
        rel,
        size,
        is_dir: false,
    }];
    stream_entries(core, conn, transfer_id, &label, &entries, size).await
}

/// 发送一条已宣告的文件批次（拉取应答）
pub async fn send_batch_data(
    core: Arc<Core>,
    conn: Arc<PeerConn>,
    transfer_id: &str,
    paths: Vec<PathBuf>,
    label: String,
    expected: &[FileMeta],
) -> Result<(), String> {
    let entries = collect_batch(&paths);
    if entries.is_empty() {
        return Err("空批次".into());
    }
    // 接收端按宣告的文件清单切分数据块：清单变了就不能硬发，否则就是一份坏数据
    let current: Vec<FileMeta> = entries
        .iter()
        .map(|e| FileMeta {
            path: e.rel.clone(),
            size: e.size,
            is_dir: e.is_dir,
        })
        .collect();
    if current != expected {
        return finish_err(
            &core,
            &conn,
            transfer_id,
            &label,
            tr("文件清单已变化（有文件被增删或改名），请重新复制", "The file list has changed. Copy the files again.").into(),
        );
    }
    let total: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
    let label = if label.is_empty() {
        "文件".to_string()
    } else {
        label
    };
    stream_entries(core, conn, transfer_id, &label, &entries, total).await
}

/// 流式发送（chunks → TransferEnd → 等 TransferAck）；失败一律回 ClipCancel 让对端收尾
async fn stream_entries(
    core: Arc<Core>,
    conn: Arc<PeerConn>,
    transfer_id: &str,
    label: &str,
    entries: &[BatchEntry],
    total_bytes: u64,
) -> Result<(), String> {
    let Some(tid) = crate::net::protocol::parse_transfer_id_hex(transfer_id) else {
        return Err(tr("非法传输 id", "Invalid transfer ID").into());
    };
    let tid_hex = transfer_id.to_string();

    core.history_status(tr_format!("正在发送 {label}", "Sending {label}"));

    let mut hasher = Sha256::new();
    let mut sent: u64 = 0;
    let mut seq: u32 = 0;
    let mut throttle = Throttle::new();

    for entry in entries {
        if entry.is_dir {
            continue; // 空目录占位不传数据
        }
        let mut file = match tokio::fs::File::open(&entry.path).await {
            Ok(f) => f,
            Err(e) => {
                return finish_err(
                    &core,
                    &conn,
                    &tid_hex,
                    label,
                    tr_format!("打开文件失败: {e}（源文件可能已被移动或删除）", "Cannot open file: {e}. It may have been moved or deleted."),
                )
            }
        };
        // 接收端按宣告的大小切分文件边界，大小必须与宣告一致
        if let Ok(m) = file.metadata().await {
            if m.len() != entry.size {
                return finish_err(
                    &core,
                    &conn,
                    &tid_hex,
                    label,
                    tr_format!(
                        "文件大小已变化（{}：宣告 {} 字节，实际 {} 字节）", "File size changed ({}: expected {} bytes, found {} bytes)",
                        entry.rel,
                        entry.size,
                        m.len()
                    ),
                );
            }
        }
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            let n = match file.read(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    return finish_err(&core, &conn, &tid_hex, label, tr_format!("读取失败: {e}", "Read failed: {e}"))
                }
            };
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            if !conn.send_binary(tid, seq, buf[..n].to_vec()).await {
                return finish_err(&core, &conn, &tid_hex, label, tr("连接中断", "Connection lost").into());
            }
            seq += 1;
            sent += n as u64;
            let pct = if total_bytes > 0 {
                ((sent as f64 / total_bytes as f64) * 100.0).min(99.0) as u8
            } else {
                100
            };
            if throttle.should_emit(pct, false) {
                core.history_status(tr_format!("发送中 {pct}% · {label}", "Sending {pct}% · {label}"));
            }
        }
    }

    let sha = crate::net::crypto::sha256_hex(&hasher.clone().finalize());
    let ack_rx = conn.add_waiter(&tid_hex);
    let _ = conn
        .send_control(Msg::TransferEnd {
            transfer_id: tid_hex.clone(),
            sha256: sha,
        })
        .await;
    match tokio::time::timeout(Duration::from_secs(120), ack_rx).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(e))) => {
            return finish_err(&core, &conn, &tid_hex, label, tr_format!("对端校验失败: {e}", "Verification failed on the other device: {e}"))
        }
        _ => {
            conn.drop_waiter(&tid_hex);
            return finish_err(&core, &conn, &tid_hex, label, tr("等待对端确认超时", "Timed out waiting for confirmation").into());
        }
    }

    core.history_status(tr_format!("发送完成 · {label}", "Sent · {label}"));
    Ok(())
}

/// 发送失败：通知界面 + 告诉对端放弃 + 清理等待者
fn finish_err(
    core: &Arc<Core>,
    conn: &Arc<PeerConn>,
    tid_hex: &str,
    label: &str,
    err: String,
) -> Result<(), String> {
    core.history_status(tr_format!("发送失败 · {label}：{err}", "Send failed · {label}: {err}"));
    conn.drop_waiter(tid_hex);
    let conn2 = conn.clone();
    let transfer_id = tid_hex.to_string();
    let reason = err.clone();
    tokio::spawn(async move {
        let _ = conn2
            .send_control(Msg::ClipCancel {
                transfer_id,
                reason,
            })
            .await;
    });
    Err(err)
}

// ---------------- 接收端 ----------------

pub const MAX_IMAGE_BYTES: u64 = 100 * 1024 * 1024;

/// 入站传输通用参数
pub struct InboundMeta {
    /// 文件在发出 ClipPull 前预留配额，传输任务退出时释放。图片走历史缓存。
    pub(crate) reservation: Option<crate::storage::Reservation>,
    pub tid_hex: String,
    pub tid: [u8; 16],
    pub label: String,
    pub files: Vec<FileMeta>,
    pub total: u64,
    pub head: ClipHead,
    pub is_image: bool,
    /// 图片临时累积缓冲（内存）
    pub image_w: u32,
    pub image_h: u32,
    /// 这条数据对应的"待下载"历史条目（拉取场景），完成后原地替换
    pub history_id: Option<String>,
}

fn spawn_recv(
    core: Arc<Core>,
    conn: Arc<PeerConn>,
    meta: InboundMeta,
    mut rx: mpsc::Receiver<XferFrame>,
) {
    let ctx = conn.ctx.clone();
    tokio::spawn(async move {
        let result = if meta.is_image {
            recv_image_bytes(&core, &meta, &mut rx).await
        } else {
            recv_files(&core, &meta, &mut rx).await
        };
        ctx.unregister(&meta.tid_hex);
        let done = result.is_ok();
        let cancelled = matches!(&result, Err(crate::error::AppError::Cancelled));
        let err = result.err();
        let err_msg = err.as_ref().map(|e| e.to_string());

        // 回执：成功也必须回，否则发送端只能等到 120s 超时后报错
        let _ = conn
            .send_control(Msg::TransferAck {
                transfer_id: meta.tid_hex.clone(),
                ok: done,
                error: err_msg.clone(),
            })
            .await;
        // 失败且不是对方发起的取消：告知对端尽快停止流式发送
        if let (false, Some(e)) = (cancelled, err_msg.as_ref()) {
            let _ = conn
                .send_control(Msg::ClipCancel {
                    transfer_id: meta.tid_hex.clone(),
                    reason: e.clone(),
                })
                .await;
        }

        if let Some(hid) = meta.history_id.as_deref() {
            core.clear_progress(hid);
            core.clear_pulling(&meta.tid_hex);
        }
        core.history_status(match err_msg {
            Some(e) => tr_format!("接收失败：{e}", "Download failed: {e}"),
            None => tr_format!("接收完成 · {}", "Downloaded · {}", meta.label),
        });
        if let Some(e) = err {
            log::warn!("接收失败({}): {e}", meta.label);
            if core.config.get().notify_on_text {
                core.notify(tr("接收失败", "Download failed"), &format!("{}：{e}", meta.label));
            }
        }
    });
}

/// 入站帧的空闲超时（对端卡住/断线时不让任务挂死）
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

async fn next_frame(rx: &mut mpsc::Receiver<XferFrame>) -> AppResult<Option<XferFrame>> {
    match tokio::time::timeout(IDLE_TIMEOUT, rx.recv()).await {
        Ok(Some(f)) => Ok(Some(f)),
        Ok(None) => Ok(None),
        Err(_) => Err(crate::error::AppError::net(tr("等待数据超时", "Timed out waiting for data"))),
    }
}

async fn recv_image_bytes(
    core: &Arc<Core>,
    meta: &InboundMeta,
    rx: &mut mpsc::Receiver<XferFrame>,
) -> AppResult<()> {
    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut hasher = Sha256::new();
    let mut throttle = Throttle::new();
    while let Some(frame) = next_frame(rx).await? {
        match frame {
            XferFrame::Chunk(data) => {
                if (buf.len() + data.len()) as u64 > meta.total.min(MAX_IMAGE_BYTES) {
                    return Err(crate::error::AppError::protocol(tr("图片超出宣告大小或接收上限", "Image exceeds the declared size or download limit")));
                }
                hasher.update(&data);
                buf.extend_from_slice(&data);
                let pct = if meta.total > 0 {
                    ((buf.len() as f64 / meta.total as f64) * 100.0).min(99.0) as u8
                } else {
                    0
                };
                if throttle.should_emit(pct, false) {
                    if let Some(hid) = meta.history_id.as_deref() {
                        core.set_progress(hid, pct);
                    }
                }
            }
            XferFrame::End(sha) => {
                let got = crate::net::crypto::sha256_hex(&{
                    hasher.clone().finalize()
                });
                if buf.len() as u64 != meta.total || got != sha {
                    return Err(crate::error::AppError::protocol(tr("图片校验失败", "Image verification failed")));
                }
                crate::core::apply_remote_image(
                    core,
                    &meta.head,
                    buf,
                    meta.image_w,
                    meta.image_h,
                    meta.history_id.as_deref(),
                )
                .await?;
                return Ok(());
            }
            XferFrame::Cancel(_reason) => {
                return Err(crate::error::AppError::Cancelled);
            }
        }
    }
    Err(crate::error::AppError::net(tr("连接中断", "Connection lost")))
}

async fn recv_files(
    core: &Arc<Core>,
    meta: &InboundMeta,
    rx: &mut mpsc::Receiver<XferFrame>,
) -> AppResult<()> {
    let receive_root = &meta.reservation.as_ref()
        .ok_or_else(|| crate::error::AppError::Other(tr("未预留接收目录空间", "No space reserved for this download").into()))?.root;

    // 单文件（且不在子目录里）直接落在接收目录，避免「文件名.后缀/文件名.后缀」套娃；
    // 多文件/目录批次仍然打包进一个以批次名命名的目录
    let flat = meta.files.len() == 1 && !meta.files[0].is_dir && !meta.files[0].path.contains('/');
    let (dir, files): (PathBuf, Vec<FileMeta>) = if flat {
        let raw = meta.files[0]
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&meta.files[0].path)
            .to_string();
        let path = unique_file(receive_root, &raw).await?;
        let mut f = meta.files[0].clone();
        f.path = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(raw);
        (receive_root.clone(), vec![f])
    } else {
        (unique_dir(receive_root, &meta.label).await, meta.files.to_vec())
    };

    // 按大小切分写入每个文件
    let mut writers: Vec<Option<tokio::fs::File>> = (0..files.len()).map(|_| None).collect();
    let mut cursor_file: usize = 0;
    let mut cursor_pos: u64 = 0;

    // 目录与空文件不携带数据块（按 size 切分时会被跳过），先显式创建出来，
    // 否则写回剪贴板的路径会指向不存在的文件。
    for f in files.iter() {
        let target = inbound_target(&dir, &f.path)
            .ok_or_else(|| crate::error::AppError::protocol(tr("空文件路径", "Empty file path")))?;
        if f.is_dir {
            tokio::fs::create_dir_all(&target).await?;
        } else if f.size == 0 {
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::File::create(&target).await?;
        }
    }

    let ensure_open = async |writers: &mut Vec<Option<tokio::fs::File>>,
                             idx: usize,
                             dir: &Path|
        -> AppResult<()> {
        if writers[idx].is_none() && !files[idx].is_dir {
            let target = inbound_target(dir, &files[idx].path)
                .ok_or_else(|| crate::error::AppError::protocol(tr("空文件路径", "Empty file path")))?;
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let f = tokio::fs::File::create(&target).await?;
            writers[idx] = Some(f);
        }
        Ok(())
    };

    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut throttle = Throttle::new();

    while let Some(frame) = next_frame(rx).await? {
        match frame {
            XferFrame::Chunk(data) => {
                hasher.update(&data);
                let chunk_len = data.len();
                let mut data: &[u8] = &data;
                while !data.is_empty() {
                    // 跳过 size==0 的空文件
                    while cursor_file < files.len() && cursor_pos >= files[cursor_file].size
                    {
                        cursor_file += 1;
                        cursor_pos = 0;
                    }
                    if cursor_file >= files.len() {
                        return Err(crate::error::AppError::protocol(tr("数据超出批次大小", "Data exceeds the declared batch size")));
                    }
                    ensure_open(&mut writers, cursor_file, &dir).await?;
                    let remain = files[cursor_file].size - cursor_pos;
                    let take = (remain as usize).min(data.len());
                    if let Some(f) = writers[cursor_file].as_mut() {
                        f.write_all(&data[..take]).await?;
                    }
                    cursor_pos += take as u64;
                    data = &data[take..];
                    if cursor_pos >= files[cursor_file].size {
                        if let Some(f) = writers[cursor_file].as_mut() {
                            f.flush().await?;
                        }
                    }
                }
                received += chunk_len as u64;
                let pct = if meta.total > 0 {
                    ((received as f64 / meta.total as f64) * 100.0).min(99.0) as u8
                } else {
                    0
                };
                if throttle.should_emit(pct, false) {
                    if let Some(hid) = meta.history_id.as_deref() {
                        core.set_progress(hid, pct);
                    }
                }
            }
            XferFrame::End(sha) => {
                let got = crate::net::crypto::sha256_hex(&{
                    hasher.clone().finalize()
                });
                if received != meta.total || got != sha {
                    // 清理残局
                    cleanup_partial(&dir, &files, flat).await;
                    return Err(crate::error::AppError::protocol(tr("文件校验失败", "File verification failed")));
                }
                // 刷盘
                for w in writers.iter_mut().flatten() {
                    w.flush().await?;
                }
                drop(writers);
                crate::core::apply_remote_files(
                    core,
                    &meta.head,
                    dir.as_path(),
                    &files,
                    meta.history_id.as_deref(),
                )
                .await?;
                return Ok(());
            }
            XferFrame::Cancel(_) => {
                cleanup_partial(&dir, &files, flat).await;
                return Err(crate::error::AppError::Cancelled);
            }
        }
    }
    cleanup_partial(&dir, &files, flat).await;
    Err(crate::error::AppError::net(tr("连接中断", "Connection lost")))
}

/// 供 core 调用：把入站任务注册到该会话的路由表并启动接收
pub fn start_inbound(core: Arc<Core>, conn: Arc<PeerConn>, meta: InboundMeta) {
    let (tx, rx) = mpsc::channel(64);
    conn.ctx.register(&meta.tid_hex, tx);
    spawn_recv(core, conn, meta, rx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::protocol::random_transfer_id;

    #[tokio::test]
    async fn unique_file_appends_counter() {
        let dir = tempfile::tempdir().unwrap();
        let a = unique_file(dir.path(), "园区巡检.rar").await.unwrap();
        assert_eq!(a.file_name().unwrap(), "园区巡检.rar");
        let b = unique_file(dir.path(), "园区巡检.rar").await.unwrap();
        assert_eq!(b.file_name().unwrap(), "园区巡检 (1).rar");
        assert!(a.exists() && b.exists());
    }

    #[tokio::test]
    async fn unique_file_without_extension() {
        let dir = tempfile::tempdir().unwrap();
        let _ = unique_file(dir.path(), "README").await.unwrap();
        let b = unique_file(dir.path(), "README").await.unwrap();
        assert_eq!(b.file_name().unwrap(), "README (1)");
    }

    #[test]
    fn collect_batch_keeps_empty_dirs_and_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("batch");
        std::fs::create_dir_all(root.join("empty_child")).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("sub/b.bin"), vec![7u8; 100]).unwrap();
        std::fs::write(root.join("empty.txt"), b"").unwrap();

        let entries = collect_batch(std::slice::from_ref(&root));
        let rels: Vec<&str> = entries.iter().map(|e| e.rel.as_str()).collect();
        assert!(rels.contains(&"batch/a.txt"));
        assert!(rels.contains(&"batch/sub/b.bin"));
        assert!(rels.contains(&"batch/empty.txt"));
        // 空子目录保留为目录占位，且不携带数据
        let empty_dir = entries
            .iter()
            .find(|e| e.rel == "batch/empty_child")
            .expect("空目录应保留");
        assert!(empty_dir.is_dir);
        assert_eq!(empty_dir.size, 0);
        let a = entries.iter().find(|e| e.rel == "batch/a.txt").unwrap();
        assert_eq!(a.size, 5);
        assert!(!a.is_dir);
    }

    #[test]
    fn collect_batch_empty_top_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("only");
        std::fs::create_dir_all(&root).unwrap();
        let entries = collect_batch(&[root]);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].size, 0);
    }

    #[test]
    fn inbound_target_blocks_traversal() {
        let base = PathBuf::from("/tmp/received/batch");
        assert_eq!(inbound_target(&base, "a/b.txt"), Some(base.join("a/b.txt")));
        assert_eq!(inbound_target(&base, "a//b.txt"), Some(base.join("a/b.txt")));
        // `..` 段被丢弃，不会越过批次目录
        assert_eq!(
            inbound_target(&base, "../../etc/passwd"),
            Some(base.join("etc/passwd"))
        );
        assert_eq!(inbound_target(&base, "/"), None);
        assert_eq!(inbound_target(&base, ".."), None);
    }

    #[tokio::test]
    async fn unique_dir_never_reuses_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let a = unique_dir(dir.path(), "批次").await;
        let b = unique_dir(dir.path(), "批次").await;
        let c = unique_dir(dir.path(), "批次").await;
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert!(a.exists() && b.exists() && c.exists());
        assert!(b.to_string_lossy().ends_with("批次 (1)"));
    }

    #[test]
    fn sanitize_component_filters_and_limits() {
        assert_eq!(sanitize_component("a/b:c"), "a_b_c");
        assert_eq!(sanitize_component("   "), "batch");
        assert!(sanitize_component(&"x".repeat(200)).chars().count() <= 80);
    }

    // ---- 接收端回执（否则发送端每次都要等 120s 才报"确认超时"）----

    fn test_core(dir: &std::path::Path) -> Arc<Core> {
        let config = Arc::new(crate::config::Config::load(dir).unwrap());
        let identity = Arc::new(crate::identity::Identity::load_or_create(dir).unwrap());
        let peers = Arc::new(crate::peers::PeerStore::load(dir).unwrap());
        crate::state::Core::new(config, identity, peers, true).unwrap()
    }

    fn tiny_png() -> Vec<u8> {
        let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            2,
            2,
            image::Rgba([1u8, 2, 3, 255]),
        ));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// 收集本端发出的控制消息，直到短暂静默：返回 (ack, 是否看到 ClipCancel)
    async fn collect_ack(
        rx: &mut mpsc::Receiver<crate::net::connman::Outbound>,
    ) -> (Option<(bool, Option<String>)>, bool) {
        let mut ack = None;
        let mut cancel = false;
        for _ in 0..8 {
            match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
                Ok(Some(crate::net::connman::Outbound::Control(Msg::TransferAck {
                    ok,
                    error,
                    ..
                }))) => ack = Some((ok, error)),
                Ok(Some(crate::net::connman::Outbound::Control(Msg::ClipCancel { .. }))) => {
                    cancel = true
                }
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        (ack, cancel)
    }

    #[tokio::test]
    async fn inbound_image_success_sends_positive_ack() {
        let dir = tempfile::tempdir().unwrap();
        let core = test_core(dir.path());
        let (tx, mut out_rx) = PeerConn::new_channel();
        let conn = PeerConn::wrap(
            "peer".into(),
            "对端".into(),
            "linux".into(),
            true,
            1,
            tx,
            Arc::new(crate::net::session::SessionCtx::new()),
        );

        let tid = random_transfer_id();
        let tid_hex = crate::identity::hex_encode(&tid);
        let png = tiny_png();
        let sha = crate::net::crypto::sha256_hex(&{
            let mut h = Sha256::new();
            h.update(&png);
            h.finalize()
        });
        let meta = InboundMeta {
            tid_hex: tid_hex.clone(),
            tid,
            label: "图片".into(),
            files: Vec::new(),
            total: png.len() as u64,
            head: ClipHead {
                id: "h1".into(),
                origin_device_id: "peer".into(),
                origin_name: "对端".into(),
                ts_ms: 1,
            },
            is_image: true,
            reservation: None,
            image_w: 2,
            image_h: 2,
            history_id: None,
        };
        let (frame_tx, frame_rx) = mpsc::channel(16);
        conn.ctx.register(&tid_hex, frame_tx.clone());
        spawn_recv(core, conn, meta, frame_rx);

        frame_tx.send(XferFrame::Chunk(png)).await.unwrap();
        frame_tx.send(XferFrame::End(sha)).await.unwrap();
        let (ack, _) = collect_ack(&mut out_rx).await;
        let (ok, error) = ack.expect("必须回 TransferAck");
        assert!(ok, "校验通过应回 ok=true，实际 error={error:?}");
    }

    #[tokio::test]
    async fn inbound_image_bad_checksum_acks_false_and_cancels() {
        let dir = tempfile::tempdir().unwrap();
        let core = test_core(dir.path());
        let (tx, mut out_rx) = PeerConn::new_channel();
        let conn = PeerConn::wrap(
            "peer".into(),
            "对端".into(),
            "linux".into(),
            true,
            2,
            tx,
            Arc::new(crate::net::session::SessionCtx::new()),
        );

        let tid = random_transfer_id();
        let tid_hex = crate::identity::hex_encode(&tid);
        let meta = InboundMeta {
            tid_hex: tid_hex.clone(),
            tid,
            label: "图片".into(),
            files: Vec::new(),
            total: 4,
            head: ClipHead {
                id: "h2".into(),
                origin_device_id: "peer".into(),
                origin_name: "对端".into(),
                ts_ms: 2,
            },
            is_image: true,
            reservation: None,
            image_w: 1,
            image_h: 1,
            history_id: None,
        };
        let (frame_tx, frame_rx) = mpsc::channel(16);
        conn.ctx.register(&tid_hex, frame_tx.clone());
        spawn_recv(core, conn, meta, frame_rx);

        frame_tx.send(XferFrame::Chunk(vec![1, 2, 3, 4])).await.unwrap();
        frame_tx
            .send(XferFrame::End("00".repeat(32)))
            .await
            .unwrap();
        let (ack, saw_cancel) = collect_ack(&mut out_rx).await;
        let (ok, error) = ack.expect("失败也必须回 TransferAck");
        assert!(!ok, "校验失败必须回 ok=false");
        assert!(error.is_some());
        assert!(saw_cancel, "失败时应同时通知对端取消");
    }
}
