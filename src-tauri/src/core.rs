// 核心装配与高层流程（自由函数风格，统一以 Arc<Core> 为参数）
use crate::i18n::tr;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::clipboard::model::{ClipContent, ClipItem};
use crate::config::Config;
use crate::discovery::{self, DiscoveredDevice};
use crate::error::{AppError, AppResult};
use crate::history::{self, FileEntry, HistoryPayload};
use crate::identity::Identity;
use crate::net::{self, connman::PeerConn};
use crate::net::protocol::{ClipHead, FileMeta, Msg};
use crate::net::server;
use crate::net::transfer::{self, InboundMeta};
use crate::peers::{now_ms, PeerStore};
use crate::state::{Core, IncomingItem, IncomingKind, OutgoingItem, OutgoingKind};

/// Tailscale 单批并发探测的节点数
const TAILNET_PROBE_BATCH: usize = 8;
/// 两轮按需发现之间的最小间隔（窗口轮询/多次失败会被合并）
const SWEEP_MIN_INTERVAL_MS: u64 = 10_000;
/// 一次 mDNS 浏览窗口：够本地网段应答（实测 100~300ms）
const MDNS_BURST: Duration = Duration::from_millis(1_000);
/// 没有待重连设备时的等待上限（纯粹为了让 select 有个长定时器，实际靠事件唤醒）
const RECONNECT_IDLE_MS: u64 = 3_600_000;

static MDNS_DAEMON: OnceLock<mdns_sd::ServiceDaemon> = OnceLock::new();

pub fn mdns_daemon() -> Option<&'static mdns_sd::ServiceDaemon> {
    MDNS_DAEMON.get()
}

/// 设备名/端口变化后重新注册自身（同实例名覆盖 TXT 记录）。
/// 未启动 mDNS 时静默跳过。
pub fn readvertise(core: &Arc<Core>) -> AppResult<()> {
    use mdns_sd::ServiceInfo;

    let Some(daemon) = mdns_daemon() else {
        return Ok(());
    };
    let id = core.device_id_hex();
    let instance = format!("ds-{}", &id[..12.min(id.len())]);
    let props = discovery::self_props(&id, &core.device_name(), &core.identity.fingerprint());
    let service = ServiceInfo::new(
        discovery::SERVICE_TYPE,
        &instance,
        &format!("{instance}.local."),
        "",
        core.port(),
        props,
    )
    .map_err(|e| AppError::Mdns(format!("ServiceInfo: {e}")))?
    .enable_addr_auto();
    daemon
        .register(service)
        .map_err(|e| AppError::Mdns(tr_format!("mDNS 重新注册失败: {e}", "mDNS registration failed: {e}")))?;
    Ok(())
}

/// 应用启动：装配剪贴板线程 / 发现 / 服务器 / 主循环
pub fn start(
    config: Arc<Config>,
    identity: Arc<Identity>,
    peers: Arc<PeerStore>,
) -> AppResult<Arc<Core>> {
    let settings = config.get();
    // 心跳周期按配置生效（clamp 到 5~300s）
    let hb = crate::net::connman::set_heartbeat_secs(settings.heartbeat_secs);
    if hb != settings.heartbeat_secs {
        log::warn!(
            "heartbeat_secs={} 超出范围，已按 {}s 生效",
            settings.heartbeat_secs,
            hb
        );
    }
    log::info!(
        "会话心跳 {}s（{} 秒无回应判死）",
        hb,
        hb * 2 + 15
    );
    let core = Core::new(config.clone(), identity, peers, settings.sync_enabled)?;

    // 平台原生剪贴板变化监听 + 剪贴板监视线程（可热重启）
    if core.init_clipboard_events() {
        log::info!("剪贴板变化使用系统原生通知（无轮询）");
    } else {
        log::warn!("未拿到系统剪贴板通知，退化为 {}ms 轮询", settings.poll_interval_ms);
    }
    core.restart_monitor(settings.poll_interval_ms);
    let clip_rx = core.take_clip_rx().expect("clip rx 只取一次");

    // 发现：常驻的只有「注册自己」（应答别人查询，几乎零开销）。
    // 主动发现（mDNS 浏览 + Tailscale 探测）只在有需求时跑一轮：
    //   - 托盘菜单展开（native::Discovery 在菜单展开期间按需请求）
    //   - 已配对设备重连失败
    // 这样空闲时后台除了会话心跳没有任何周期任务。
    let (dev_tx, dev_rx) = mpsc::unbounded_channel::<DiscoveredDevice>();
    let self_id = core.device_id_hex();
    let self_name = settings.device_name.clone();
    let fp = core.identity.fingerprint();
    let port = settings.port;
    if matches!(crate::config::runtime_var("NO_MDNS").as_deref().and_then(|s| s.to_str()), Some("1" | "true")) {
        log::warn!("SYNCWAVE_NO_MDNS 已设置：不注册 mDNS（仅 Tailscale 探测）");
    } else {
        match discovery::spawn_advertiser(self_id, self_name, fp, port) {
            Ok(daemon) => {
                let _ = MDNS_DAEMON.set(daemon);
            }
            Err(e) => log::warn!("mDNS 不可用: {e}"),
        }
    }

    // 按需发现服务
    {
        let core2 = core.clone();
        let dev_tx = dev_tx.clone();
        let rx = core.take_discovery_rx().expect("discovery rx 只取一次");
        tokio::spawn(async move {
            discovery_service(core2, dev_tx, rx).await;
        });
    }

    // TCP 服务器
    {
        let core2 = core.clone();
        tokio::spawn(async move {
            server::run_server(core2).await;
        });
    }

    // 主循环
    {
        let core2 = core.clone();
        tokio::spawn(async move {
            main_loop(core2, clip_rx, dev_rx).await;
        });
    }

    // E2E 联调（SYNCWAVE_E2E_INITIATE=1）：向首个发现的设备自动发起配对
    if cfg!(feature = "e2e") && crate::config::multi_instance_enabled()
        && std::env::var("SYNCWAVE_E2E_INITIATE").as_deref() == Ok("1") {
        let core2 = core.clone();
        tokio::spawn(async move {
            for _ in 0..20 {
                core2.request_discovery();
                tokio::time::sleep(Duration::from_secs(2)).await;
                let Some(dev) = core2.registry.all().into_iter().next() else {
                    continue;
                };
                let id = dev.device_id.clone();
                match crate::pairing::start_pairing_outgoing(core2.clone(), &id).await {
                    Ok(_) => {
                        log::info!("E2E 自动配对完成: {}", dev.name);
                        return;
                    }
                    Err(e) => log::warn!("E2E 自动配对失败（重试中）: {e}"),
                }
            }
        });
    }

    Ok(core)
}

async fn main_loop(
    core: Arc<Core>,
    mut clip_rx: mpsc::UnboundedReceiver<ClipItem>,
    mut dev_rx: mpsc::UnboundedReceiver<DiscoveredDevice>,
) {
    loop {
        // 只在有「待重连设备」时才定时唤醒；全部连上后睡到天荒地老，靠事件打断
        let wait = next_reconnect_wait(&core);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {
                core.registry.prune_stale();
                dial_due_peers(&core, false);
            }
            Some(item) = clip_rx.recv() => {
                handle_local_clip(&core, item).await;
            }
            Some(dev) = dev_rx.recv() => {
                log::info!(
                    "发现设备（{}）: {} {} ({})",
                    if dev.via.is_empty() { "?" } else { dev.via.as_str() },
                    dev.name,
                    dev.addr,
                    &dev.device_id[..8.min(dev.device_id.len())]
                );
                core.registry.upsert(dev);
                core.emit_devices();
                // 新发现就是「立刻重连」的信号，不受退避限制
                dial_due_peers(&core, true);
            }
            else => break,
        }
    }
}

/// 距离下一次重连还需要等多久；没有待重连设备时返回一个很长的时间（等事件唤醒）
fn next_reconnect_wait(core: &Arc<Core>) -> Duration {
    let now = now_ms();
    let mut wait_ms = RECONNECT_IDLE_MS;
    for peer in core.peers.all() {
        if core.conn.get(&peer.device_id).is_some() {
            continue;
        }
        wait_ms = wait_ms.min(core.retry_at(&peer.device_id).saturating_sub(now));
    }
    Duration::from_millis(wait_ms.max(10))
}

/// 拨号重连：只处理「已配对 + 未连接 + 到了重试时刻」的设备。
/// 候选地址优先顺序：最近成功的地址 → 发现到的（局域网优先）→ peers.json 里持久化的地址。
fn dial_due_peers(core: &Arc<Core>, force: bool) {
    let now = now_ms();
    for peer in core.peers.all() {
        let id = peer.device_id.clone();
        if core.conn.get(&id).is_some() {
            continue;
        }
        if !force && core.retry_at(&id) > now {
            continue;
        }
        if !core.begin_dial(&id) {
            continue;
        }
        let addrs = candidate_addrs(core, &peer);
        let core2 = core.clone();
        tokio::spawn(async move {
            let mut connected = false;
            for addr in addrs {
                match server::connect_to_peer(core2.clone(), addr.clone()).await {
                    // 会话结束（或对端已抢占规范连接）：不再试别的地址
                    Ok(()) => {
                        connected = true;
                        break;
                    }
                    Err(e) => log::debug!("主动连接 {addr} 失败: {e}"),
                }
            }
            core2.finish_dial(&id, connected);
            if !connected {
                // 所有已知地址都不通：按需触发一轮发现。
                // 退避很短（刚断线）时每次都扫，方便尽快恢复；
                // 退避拉满（对端长期离线）后降到 10 分钟一次，避免变成后台周期扫描。
                let delay = core2.retry_delay(&id);
                if delay <= 15_000 || core2.slow_sweep_allowed() {
                    core2.request_discovery();
                }
            }
        });
    }
}

/// 候选地址：最近成功的 → 当前发现到的（局域网优先）→ 持久化的历史地址
fn candidate_addrs(core: &Arc<Core>, peer: &crate::peers::PairedPeer) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |addr: &str, out: &mut Vec<String>| {
        if !addr.is_empty() && !out.iter().any(|a| a == addr) {
            out.push(addr.to_string());
        }
    };
    if let Some(good) = core.good_addr(&peer.device_id) {
        push(&good, &mut out);
    }
    if let Some(dev) = core.registry.get(&peer.device_id) {
        for a in dev.candidates() {
            push(&a, &mut out);
        }
    }
    for a in &peer.last_addrs {
        push(a, &mut out);
    }
    out
}

/// 按需发现服务：平时挂起（零周期任务），收到需求才扫一轮。
/// 一轮 = mDNS 浏览 burst（局域网） + Tailscale 节点探测（跨网络）。
async fn discovery_service(
    core: Arc<Core>,
    dev_tx: mpsc::UnboundedSender<DiscoveredDevice>,
    mut rx: mpsc::Receiver<()>,
) {
    let mut learned_ports: HashMap<Ipv4Addr, u16> = HashMap::new();
    let mut last_sweep = 0u64;
    while rx.recv().await.is_some() {
        // 节流：窗口每秒轮询、多个拨号失败可能同时到达，合并成一轮
        let since = now_ms().saturating_sub(last_sweep);
        if since < SWEEP_MIN_INTERVAL_MS {
            tokio::time::sleep(Duration::from_millis(SWEEP_MIN_INTERVAL_MS - since)).await;
            while rx.try_recv().is_ok() {}
        }
        last_sweep = now_ms();
        log::debug!("按需发现：开始扫描");

        let mdns_sink: Arc<dyn Fn(DiscoveredDevice) + Send + Sync> = {
            let tx = dev_tx.clone();
            Arc::new(move |d| {
                let _ = tx.send(d);
            })
        };
        let mdns_task = {
            let self_id = core.device_id_hex();
            tokio::task::spawn_blocking(move || {
                if let Some(daemon) = mdns_daemon() {
                    if let Err(e) = discovery::browse_burst(daemon, &self_id, MDNS_BURST, &*mdns_sink)
                    {
                        log::debug!("mDNS 按需浏览失败: {e}");
                    }
                }
            })
        };
        let ts_task = {
            let core = core.clone();
            let dev_tx2 = dev_tx.clone();
            let ports = Arc::new(std::sync::Mutex::new(std::mem::take(&mut learned_ports)));
            let ports2 = ports.clone();
            async move {
                if core.config.get().tailscale_discovery {
                    match sweep_tailnet(&core, &dev_tx2, &ports2).await {
                        Ok(()) => {}
                        Err(e) => log::debug!("Tailscale 发现跳过: {e}"),
                    }
                }
                let mut guard = ports.lock().unwrap();
                std::mem::take(&mut *guard)
            }
        };
        let (_, ports) = tokio::join!(mdns_task, ts_task);
        learned_ports = ports;
        core.registry.prune_stale();
        core.emit_devices();
    }
}

/// Tailscale 一轮扫描：节点列表 → 按「上次学到的端口 > 本机端口 > 默认端口」探测
async fn sweep_tailnet(
    core: &Arc<Core>,
    dev_tx: &mpsc::UnboundedSender<DiscoveredDevice>,
    learned_ports: &Arc<std::sync::Mutex<HashMap<Ipv4Addr, u16>>>,
) -> Result<(), String> {
    let nodes = tokio::task::spawn_blocking(crate::tailscale::list_nodes)
        .await
        .map_err(|e| format!("任务失败: {e}"))??;
    if nodes.is_empty() {
        return Ok(());
    }

    let my_ips = discovery::local_tailnet_ipv4s();
    for batch in nodes.chunks(TAILNET_PROBE_BATCH) {
        let mut tasks = Vec::new();
        for node in batch {
            if my_ips.contains(&node.ip) {
                continue;
            }
            let mut ports: Vec<u16> = Vec::new();
            if let Some(p) = learned_ports.lock().unwrap().get(&node.ip) {
                ports.push(*p);
            }
            for p in [core.port(), crate::config::DEFAULT_PORT] {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
            for port in ports {
                let core2 = core.clone();
                let ip = node.ip;
                tasks.push((
                    ip,
                    tokio::spawn(async move {
                        let target = SocketAddr::new(IpAddr::V4(ip), port);
                        net::server::probe_peer(&core2, target)
                            .await
                            .map(|dev| (port, dev))
                    }),
                ));
            }
            log::debug!("Tailscale 探测节点: {} ({})", node.host, node.ip);
        }
        for (ip, task) in tasks {
            match task.await {
                Ok(Ok((port, dev))) => {
                    learned_ports.lock().unwrap().insert(ip, port);
                    if dev_tx.send(dev).is_err() {
                        return Ok(()); // 主循环已退出
                    }
                }
                // 端口没开 / 不是 SyncWave / 超时：正常情况，不刷日志
                Ok(Err(e)) => log::debug!("Tailscale 节点 {ip} 探测未命中: {e}"),
                Err(e) => log::debug!("Tailscale 探测任务异常: {e}"),
            }
        }
    }
    Ok(())
}

// ---------------- 本机捕获 → 历史 + 宣告 ----------------

/// 一条本机复制/剪切内容的后续动作
enum LocalAction {
    Text { text: String, html: Option<String> },
    Image { path: PathBuf, width: u32, height: u32 },
    Files { paths: Vec<PathBuf>, label: String },
    Skip,
}

async fn handle_local_clip(core: &Arc<Core>, item: ClipItem) {
    core.expect_image(None); // 本机新复制优先于仍在传输的图片
    let head = core.head_of(&item);
    let action: LocalAction = match item.content {
        ClipContent::Text { text, html } => {
            if let Ok(h) = core.make_text_history("local", &head, &text, &html) {
                let _ = core.history.push(h);
            }
            LocalAction::Text { text, html }
        }
        ClipContent::Image { png, width, height } => {
            let id = uuid::Uuid::new_v4().to_string();
            match core.history.write_image_blob(&id, &png) {
                Ok((blob, thumb, w, h, size)) => {
                    let path = core.history.blob_path(&blob);
                    let _ = core.history.push(history::new_item(
                        "local",
                        &head.origin_device_id,
                        &head.origin_name,
                        HistoryPayload::Image {
                            blob,
                            thumb,
                            width: w,
                            height: h,
                            size,
                            pending: false,
                        },
                    ));
                    LocalAction::Image { path, width, height }
                }
                Err(e) => {
                    log::warn!("图片历史写入失败，跳过宣告: {e}");
                    LocalAction::Skip
                }
            }
        }
        ClipContent::Files { files } => {
            let _ = core.history.push(history::new_item(
                "local",
                &head.origin_device_id,
                &head.origin_name,
                HistoryPayload::Files {
                    files: files
                        .iter()
                        .map(|f| FileEntry {
                            name: f.name.clone(),
                            size: f.size,
                            path: Some(f.path.to_string_lossy().into_owned()),
                        })
                        .collect(),
                    local_dir: None,
                    pending: false,
                },
            ));
            let label = files
                .first()
                .map(|f| f.name.clone())
                .unwrap_or_else(|| "文件".into());
            let paths = files.into_iter().map(|f| f.path).collect();
            LocalAction::Files { paths, label }
        }
    };
    core.emit_history();

    if !core.is_sync_enabled() {
        return;
    }
    match action {
        LocalAction::Skip => {}
        LocalAction::Text { text, html } => broadcast_text(core, head, text, html).await,
        LocalAction::Image {
            path,
            width,
            height,
        } => announce_image(core, head, path, width, height).await,
        LocalAction::Files { paths, label } => announce_files(core, head, paths, label).await,
    }
}

/// 文本：即时推送（内容小、要求低延迟）
pub async fn broadcast_text(core: &Arc<Core>, head: ClipHead, text: String, html: Option<String>) {
    let total = text.len() + html.as_ref().map(|h| h.len()).unwrap_or(0);
    if total > crate::net::protocol::MAX_TEXT_BYTES {
        log::warn!(
            "文本过大({}B)，超过单帧上限 {}B，已跳过广播",
            total,
            crate::net::protocol::MAX_TEXT_BYTES
        );
        return;
    }
    for conn in core.conn.all() {
        let head = head.clone();
        let text = text.clone();
        let html = html.clone();
        tokio::spawn(async move {
            let _ = conn.send_control(Msg::ClipText { head, text, html }).await;
        });
    }
}

fn new_transfer_id() -> String {
    // 32 位十六进制，与二进制帧里的 16 字节 transfer_id 对应
    uuid::Uuid::new_v4().simple().to_string()
}

/// 沿用 ClipImage → ClipPull 分块协议，新接收端自动请求，兼容旧版本。
pub async fn announce_image(
    core: &Arc<Core>,
    head: ClipHead,
    path: PathBuf,
    width: u32,
    height: u32,
) {
    let size = match std::fs::metadata(&path) {
        Ok(m) => m.len(),
        Err(e) => {
            log::warn!("图片元信息读取失败，跳过宣告: {e}");
            return;
        }
    };
    let transfer_id = new_transfer_id();
    core.remember_outgoing(
        &transfer_id,
        OutgoingItem {
            head: head.clone(),
            kind: OutgoingKind::Image {
                path,
                width,
                height,
            },
            created_ms: now_ms(),
        },
    );
    for conn in core.conn.all() {
        let msg = Msg::ClipImage {
            head: head.clone(),
            width,
            height,
            size,
            transfer_id: transfer_id.clone(),
        };
        tokio::spawn(async move {
            let _ = conn.send_control(msg).await;
        });
    }
    log::debug!("已宣告图片 {width}×{height}（{size}B），等对端拉取");
}

/// 文件：只宣告文件清单与大小，对端拉取时才真正传输
pub async fn announce_files(
    core: &Arc<Core>,
    head: ClipHead,
    paths: Vec<PathBuf>,
    label: String,
) {
    let entries = transfer::collect_batch(&paths);
    if entries.is_empty() {
        log::warn!("空批次，跳过宣告");
        return;
    }
    let files: Vec<FileMeta> = entries
        .iter()
        .map(|e| FileMeta {
            path: e.rel.clone(),
            size: e.size,
            is_dir: e.is_dir,
        })
        .collect();
    let total: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
    let transfer_id = new_transfer_id();
    core.remember_outgoing(
        &transfer_id,
        OutgoingItem {
            head: head.clone(),
            kind: OutgoingKind::Files {
                paths,
                label: label.clone(),
                files: files.clone(),
            },
            created_ms: now_ms(),
        },
    );
    for conn in core.conn.all() {
        let msg = Msg::ClipOffer {
            head: head.clone(),
            transfer_id: transfer_id.clone(),
            label: label.clone(),
            files: files.clone(),
            total_size: total,
        };
        tokio::spawn(async move {
            let _ = conn.send_control(msg).await;
        });
    }
    log::debug!("已宣告批次「{label}」（{} 个条目，{total}B），等对端拉取", files.len());
}

// ---------------- 远端宣告 → 待下载历史 ----------------

/// 宣告的合法性判重；返回 false 表示不需要处理
fn accept_announce(core: &Arc<Core>, head: &ClipHead, transfer_id: &str) -> bool {
    if !core.is_sync_enabled() || core.is_self_origin(&head.origin_device_id) {
        return false;
    }
    if crate::net::protocol::parse_transfer_id_hex(transfer_id).is_none() {
        log::warn!("非法的 transfer_id: {transfer_id}");
        return false;
    }
    if core.incoming_get(transfer_id).is_some() {
        return false; // 同一条宣告重复到达
    }
    !core.mark_seen(&head.id)
}

fn human_size(bytes: u64) -> String {
    history::human_size(bytes)
}

pub async fn handle_announce_image(
    core: &Arc<Core>,
    conn: &Arc<PeerConn>,
    head: ClipHead,
    width: u32,
    height: u32,
    size: u64,
    transfer_id: String,
) {
    if size == 0 || size > transfer::MAX_IMAGE_BYTES || size > core.history.limit_bytes() {
        log::warn!("图片为空或超过接收上限，跳过自动同步：{size} B");
        return;
    }
    if !accept_announce(core, &head, &transfer_id)
        || !core.accept_inbound_ts(&head.origin_device_id, head.ts_ms)
    {
        return;
    }
    let item = history::new_item(
        "in",
        &head.origin_device_id,
        &head.origin_name,
        HistoryPayload::Image {
            blob: String::new(),
            thumb: String::new(),
            width,
            height,
            size,
            pending: true,
        },
    );
    let history_id = item.id.clone();
    let _ = core.history.push(item);
    core.remember_incoming(IncomingItem {
        head,
        transfer_id,
        device_id: conn.device_id.clone(),
        history_id: history_id.clone(),
        label: tr_format!("图片 {width}×{height}", "Image {width}×{height}"),
        kind: IncomingKind::Image {
            width,
            height,
            size,
        },
        created_ms: now_ms(),
    });
    // 只等待请求入队；接收和校验由独立任务完成，不阻塞会话读循环。
    if let Err(e) = pull_pending(core.clone(), &history_id).await {
        log::warn!("图片自动同步失败，可在历史中重试：{e}");
        core.emit_history();
    }
}

pub async fn handle_announce_offer(
    core: &Arc<Core>,
    conn: &Arc<PeerConn>,
    head: ClipHead,
    transfer_id: String,
    label: String,
    files: Vec<FileMeta>,
    total_size: u64,
) {
    if files.is_empty() {
        let _ = conn
            .send_control(Msg::ClipCancel {
                transfer_id,
                reason: "空批次".into(),
            })
            .await;
        return;
    }
    if !accept_announce(core, &head, &transfer_id) {
        return;
    }
    let entries: Vec<FileEntry> = files
        .iter()
        .map(|f| FileEntry {
            name: f.path.clone(),
            size: f.size,
            path: None,
        })
        .collect();
    let item = history::new_item(
        "in",
        &head.origin_device_id,
        &head.origin_name,
        HistoryPayload::Files {
            files: entries,
            local_dir: None,
            pending: true,
        },
    );
    let history_id = item.id.clone();
    let _ = core.history.push(item);
    let origin = head.origin_name.clone();
    core.remember_incoming(IncomingItem {
        head,
        transfer_id,
        device_id: conn.device_id.clone(),
        history_id,
        label: label.clone(),
        kind: IncomingKind::Files {
            files,
            total: total_size,
        },
        created_ms: now_ms(),
    });
    core.emit_history();
    if core.config.get().notify_on_text {
        core.notify(
            tr("收到文件（待拉取）", "Files available"),
            &tr_format!(
                "来自「{origin}」：{label} · 共 {}，在托盘菜单中点「下载并复制」", "From {origin}: {label} · {}. Choose Get & copy in the tray menu.",
                human_size(total_size)
            ),
        );
    }
}

/// 图片自动请求，文件或失败重试由用户请求。
pub async fn pull_pending(core: Arc<Core>, history_id: &str) -> AppResult<()> {
    let item = core
        .incoming_by_history(history_id)
        .ok_or_else(|| AppError::Other(tr("该条目无需下载", "No download needed").into()))?;
    if !core.is_sync_enabled() {
        return Err(AppError::Other(tr("自动同步已关闭", "Auto sync is off").into()));
    }
    let reservation = if let IncomingKind::Files { files, total } = &item.kind {
        let actual = files.iter().try_fold(0u64, |sum, f| sum.checked_add(f.size));
        if actual != Some(*total) || files.iter().any(|f| f.is_dir && f.size != 0) {
            return Err(AppError::Protocol(tr("文件清单与宣告大小不一致", "File list and advertised size do not match").into()));
        }
        let cfg = core.config.get();
        Some(core.receive_quota.reserve(
            cfg.receive_dir.into(), u64::from(cfg.receive_limit_gb) * 1024 * 1024 * 1024, *total,
        ).await?)
    } else {
        None
    };
    if !core.try_mark_pulling(&item.transfer_id) {
        return Err(AppError::Other(tr("正在下载中", "Download already in progress").into()));
    }
    let Some(conn) = core.conn.get(&item.device_id) else {
        core.clear_pulling(&item.transfer_id);
        return Err(AppError::Other(tr("对方设备不在线，无法下载", "Cannot download while the other device is offline").into()));
    };
    let Some(tid) = crate::net::protocol::parse_transfer_id_hex(&item.transfer_id) else {
        core.clear_pulling(&item.transfer_id);
        return Err(AppError::Protocol(tr("非法 transfer_id", "Invalid transfer ID").into()));
    };

    let (is_image, image_w, image_h, files, total) = match &item.kind {
        IncomingKind::Image {
            width,
            height,
            size,
        } => (true, *width, *height, Vec::new(), *size),
        IncomingKind::Files { files, total } => (false, 0, 0, files.clone(), *total),
    };
    if is_image {
        core.expect_image(Some(history_id));
    }
    let meta = InboundMeta {
        reservation,
        tid_hex: item.transfer_id.clone(),
        tid,
        label: item.label.clone(),
        files,
        total,
        head: item.head.clone(),
        is_image,
        image_w,
        image_h,
        history_id: Some(history_id.to_string()),
    };
    // 首帧到达前也算下载中；接收任务退出时统一清除进度。
    core.set_progress(history_id, 0);
    // 先注册入站任务，再请对端发送（否则二进制帧可能先到）
    transfer::start_inbound(core.clone(), conn.clone(), meta);
    if !conn
        .send_control(Msg::ClipPull {
            transfer_id: item.transfer_id.clone(),
        })
        .await
    {
        conn.ctx.unregister(&item.transfer_id);
        core.clear_pulling(&item.transfer_id);
        return Err(AppError::Other(tr("连接不可用", "Connection unavailable").into()));
    }
    log::info!("已请求 {} 传输「{}」", item.device_id, item.label);
    Ok(())
}

/// 应答拉取期间持有：保证任何 return 路径都会释放「发送中」标记
struct SendingGuard {
    core: Arc<Core>,
    key: (u64, String),
}

impl Drop for SendingGuard {
    fn drop(&mut self) {
        self.core.clear_sending(&self.key);
    }
}

/// 发送端：回应拉取请求，把真实数据流式发过去
pub async fn handle_pull(core: Arc<Core>, conn: Arc<PeerConn>, transfer_id: String) {
    // 对端重复 ClipPull 时忽略后到的，否则两个流式发送会把同一 transfer 的
    // 数据块交错着发，接收端校验必然失败
    let key = (conn.conn_id, transfer_id.clone());
    if !core.try_mark_sending(&key) {
        log::warn!("重复的拉取请求已忽略: {transfer_id}");
        return;
    }
    let _guard = SendingGuard {
        core: core.clone(),
        key,
    };
    let Some(item) = core.outgoing_get(&transfer_id) else {
        let _ = conn
            .send_control(Msg::ClipCancel {
                transfer_id,
                reason: "内容已过期，请重新复制".into(),
            })
            .await;
        return;
    };
    match item.kind {
        OutgoingKind::Image {
            path,
            width,
            height,
        } => {
            if !path.exists() {
                let _ = conn
                    .send_control(Msg::ClipCancel {
                        transfer_id,
                        reason: "图片已不在本机（历史已被清理）".into(),
                    })
                    .await;
                return;
            }
            let _ =
                transfer::send_image_data(core, conn, &transfer_id, path, width, height).await;
        }
        OutgoingKind::Files {
            paths,
            label,
            files,
        } => {
            let _ =
                transfer::send_batch_data(core, conn, &transfer_id, paths, label, &files).await;
        }
    }
}

// ---------------- 远端接收 ----------------

pub async fn handle_inbound_text(
    core: &Arc<Core>,
    _conn: &Arc<PeerConn>,
    head: ClipHead,
    text: String,
    html: Option<String>,
) {
    if !core.is_sync_enabled() || core.is_self_origin(&head.origin_device_id) {
        return;
    }
    if core.mark_seen(&head.id) {
        return;
    }
    // 时序：传输并发（图片/文件走分块流），后到的旧内容不得覆盖新内容
    if !core.accept_inbound_ts(&head.origin_device_id, head.ts_ms) {
        log::debug!("丢弃过期文本（{} ms）", head.ts_ms);
        return;
    }
    match core.make_text_history("in", &head, &text, &html) {
        Ok(h) => {
            let _ = core.history.push(h);
        }
        Err(e) => log::warn!("历史写入失败: {e}"),
    }
    core.clipboard_apply_text(text, html);
    core.emit_history();
    if core.config.get().notify_on_text {
        core.notify(
            tr("收到文本", "Text received"),
            &tr_format!("来自「{}」，可直接粘贴", "From {}. Ready to paste.", head.origin_name),
        );
    }
}

pub async fn apply_remote_image(
    core: &Arc<Core>,
    head: &ClipHead,
    png: Vec<u8>,
    _width: u32,
    _height: u32,
    history_id: Option<&str>,
) -> AppResult<()> {
    if !core.is_sync_enabled() {
        return Ok(());
    }
    // 带历史 ID 的图片已在宣告时检查来源时序，落盘完成后再核对本机最新复制。
    let stale = history_id.is_none() && !core.accept_inbound_ts(&head.origin_device_id, head.ts_ms);
    let id = uuid::Uuid::new_v4().to_string();
    let (blob, thumb, w, h, size) = core.history.write_image_blob(&id, &png)?;
    let payload = HistoryPayload::Image {
        blob,
        thumb,
        width: w,
        height: h,
        size,
        pending: false,
    };
    let replaced = match history_id {
        Some(hid) => core.history.replace(hid, payload.clone()),
        None => false,
    };
    if !replaced {
        let _ = core.history.push(history::new_item(
            "in",
            &head.origin_device_id,
            &head.origin_name,
            payload,
        ));
    }
    if let Some(hid) = history_id {
        if let Some(item) = core.incoming_by_history(hid) {
            core.drop_incoming(&item.transfer_id);
        }
    }
    if stale || !core.apply_downloaded_image(history_id, png) {
        log::info!("图片已保存但未写剪贴板（本机已有更新的内容）");
        core.emit_history();
        return Ok(());
    }
    core.emit_history();
    if core.config.get().notify_on_text {
        core.notify(
            tr("收到图片", "Image received"),
            &tr_format!("来自「{}」，已在剪贴板，可直接粘贴", "From {}. Ready to paste.", head.origin_name),
        );
    }
    Ok(())
}

pub async fn apply_remote_files(
    core: &Arc<Core>,
    head: &ClipHead,
    dir: &Path,
    files: &[FileMeta],
    history_id: Option<&str>,
) -> AppResult<()> {
    if !core.is_sync_enabled() {
        return Ok(());
    }
    let force = history_id.is_some();
    let stale = !force && !core.accept_inbound_ts(&head.origin_device_id, head.ts_ms);
    let entries: Vec<FileEntry> = files
        .iter()
        .map(|f| FileEntry {
            name: f.path.clone(),
            size: f.size,
            path: None,
        })
        .collect();
    let payload = HistoryPayload::Files {
        files: entries,
        local_dir: Some(dir.to_string_lossy().into_owned()),
        pending: false,
    };
    let replaced = match history_id {
        Some(hid) => core.history.replace(hid, payload.clone()),
        None => false,
    };
    if !replaced {
        let _ = core.history.push(history::new_item(
            "in",
            &head.origin_device_id,
            &head.origin_name,
            payload,
        ));
    }
    if let Some(hid) = history_id {
        if let Some(item) = core.incoming_by_history(hid) {
            core.drop_incoming(&item.transfer_id);
        }
    }
    let paths: Vec<PathBuf> = files
        .iter()
        .filter_map(|f| transfer::inbound_target(dir, &f.path))
        .collect();
    if core.config.get().notify_on_text {
        core.notify(
            tr("已收到文件", "Files received"),
            &tr_format!("来自 {}：{}", "From {}: {}", head.origin_name, dir.display()),
        );
    }
    if !stale {
        core.clipboard_apply_files(paths);
    } else {
        log::info!("文件已保存但未写剪贴板（本机已有更新的内容）");
    }
    core.emit_history();
    Ok(())
}

// ---------------- 历史操作（供 commands） ----------------

/// 把一条历史重新宣告/广播给所有在线设备
pub async fn resend_history_item(core: Arc<Core>, id: &str) -> AppResult<()> {
    let item = core
        .history
        .get(id)
        .ok_or(crate::error::AppError::Cancelled)?;
    let head = ClipHead {
        id: uuid::Uuid::new_v4().to_string(),
        origin_device_id: core.device_id_hex(),
        origin_name: core.device_name(),
        ts_ms: now_ms(),
    };
    match &item.payload {
        HistoryPayload::Text { .. } => {
            let text = core.history.read_text(&item)?;
            let html = match &item.payload {
                HistoryPayload::Text { html, .. } => html.clone(),
                _ => None,
            };
            broadcast_text(&core, head, text, html).await;
            Ok(())
        }
        HistoryPayload::Image {
            blob,
            width,
            height,
            pending,
            ..
        } => {
            if *pending {
                return Err(AppError::Other(tr("该条目还没下载到本机", "Download this item first").into()));
            }
            let path = core.history.blob_path(blob);
            if !path.exists() {
                return Err(AppError::Other(tr("图片文件已不存在", "The image is no longer available").into()));
            }
            announce_image(&core, head, path, *width, *height).await;
            Ok(())
        }
        HistoryPayload::Files {
            files,
            local_dir,
            pending,
        } => {
            if *pending {
                return Err(AppError::Other(tr("该条目还没下载到本机", "Download this item first").into()));
            }
            let paths: Vec<PathBuf> = files
                .iter()
                .filter_map(|f| {
                    f.path
                        .clone()
                        .map(PathBuf::from)
                        .or_else(|| local_dir.as_ref().map(|d| PathBuf::from(d).join(&f.name)))
                })
                .collect();
            if paths.is_empty() {
                return Err(AppError::Other(tr("找不到文件路径", "File path not found").into()));
            }
            let label = files
                .first()
                .map(|f| display_name(&f.name))
                .unwrap_or_else(|| "文件".into());
            announce_files(&core, head, paths, label).await;
            Ok(())
        }
    }
}

/// 从历史复制到本机剪贴板（待下载条目需先 pull_pending）
pub fn copy_history_item(core: &Arc<Core>, id: &str) -> AppResult<()> {
    let item = core
        .history
        .get(id)
        .ok_or(crate::error::AppError::Cancelled)?;
    if item.is_pending() {
        return Err(AppError::Other(tr("该条目还没下载到本机", "Download this item first").into()));
    }
    match &item.payload {
        HistoryPayload::Text { .. } => {
            let text = core.history.read_text(&item)?;
            let html = match &item.payload {
                HistoryPayload::Text { html, .. } => html.clone(),
                _ => None,
            };
            core.clipboard_apply_text(text, html);
            Ok(())
        }
        HistoryPayload::Image { blob, .. } => {
            let png = std::fs::read(core.history.blob_path(blob))?;
            core.clipboard_apply_image(png);
            Ok(())
        }
        HistoryPayload::Files { files, local_dir, .. } => {
            let paths: Vec<PathBuf> = files
                .iter()
                .filter_map(|f| {
                    f.path
                        .clone()
                        .map(PathBuf::from)
                        .or_else(|| local_dir.as_ref().map(|d| PathBuf::from(d).join(&f.name)))
                })
                .collect();
            if paths.is_empty() {
                return Err(crate::error::AppError::Other(tr("找不到文件路径", "File path not found").into()));
            }
            core.clipboard_apply_files(paths);
            Ok(())
        }
    }
}

fn display_name(rel: &str) -> String {
    rel.rsplit('/').next().unwrap_or(rel).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::connman::Outbound;
    use crate::net::session::XferFrame;
    use sha2::{Digest, Sha256};
    use std::time::Duration;

    fn test_core(dir: &std::path::Path) -> Arc<Core> {
        let config = Arc::new(Config::load(dir).unwrap());
        let identity = Arc::new(Identity::load_or_create(dir).unwrap());
        let peers = Arc::new(PeerStore::load(dir).unwrap());
        Core::new(config, identity, peers, true).unwrap()
    }

    fn fake_conn(core: &Arc<Core>, device_id: &str, conn_id: u64) -> (Arc<PeerConn>, mpsc::Receiver<Outbound>) {
        let (tx, rx) = PeerConn::new_channel();
        let conn = PeerConn::wrap(
            device_id.into(),
            "对端".into(),
            "linux".into(),
            true,
            conn_id,
            tx,
            Arc::new(crate::net::session::SessionCtx::new()),
        );
        core.conn.register(conn.clone(), &core.device_id_hex());
        (conn, rx)
    }

    fn test_head() -> ClipHead {
        ClipHead {
            id: uuid::Uuid::new_v4().to_string(),
            origin_device_id: "peer-1".into(),
            origin_name: "对端".into(),
            ts_ms: now_ms(),
        }
    }

    fn sha_of(bytes: &[u8]) -> String {
        crate::net::crypto::sha256_hex(&{
            let mut h = Sha256::new();
            h.update(bytes);
            h.finalize()
        })
    }

    async fn next_control(rx: &mut mpsc::Receiver<Outbound>) -> Msg {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("等待控制消息超时")
            .expect("通道已关闭")
        {
            Outbound::Control(m) => m,
            Outbound::Binary { .. } => panic!("不该出现二进制帧"),
            Outbound::Kill => panic!("连接被 kill"),
        }
    }

    async fn wait_until(mut cond: impl FnMut() -> bool) {
        for _ in 0..100 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("等待条件超时");
    }

    // ---- 复制端：只宣告元信息，不传数据 ----

    #[tokio::test]
    async fn copy_image_announces_metadata_only() {
        let dir = tempfile::tempdir().unwrap();
        let core = test_core(dir.path());
        let (_conn, mut rx) = fake_conn(&core, "peer-1", 1);

        let png = {
            let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                2,
                2,
                image::Rgba([1u8, 2, 3, 255]),
            ));
            let mut out = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        let path = dir.path().join("pic.png");
        std::fs::write(&path, &png).unwrap();

        announce_image(&core, test_head(), path, 2, 2).await;

        match next_control(&mut rx).await {
            Msg::ClipImage {
                transfer_id, size, ..
            } => {
                assert_eq!(size, png.len() as u64);
                // 内容被记住，等对端拉取
                assert!(core.outgoing_get(&transfer_id).is_some());
            }
            other => panic!("期望仅元信息，实际 {other:?}"),
        }
        // 宣告阶段不应有任何二进制数据帧
        assert!(
            tokio::time::timeout(Duration::from_millis(200), rx.recv())
                .await
                .is_err(),
            "复制时不应真正传输数据"
        );
    }

    #[tokio::test]
    async fn copy_files_announces_metadata_only() {
        let dir = tempfile::tempdir().unwrap();
        let core = test_core(dir.path());
        let (_conn, mut rx) = fake_conn(&core, "peer-1", 2);

        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.bin");
        std::fs::write(&a, b"hello").unwrap();
        std::fs::write(&b, vec![7u8; 100]).unwrap();

        announce_files(&core, test_head(), vec![a, b], "批次".into()).await;

        match next_control(&mut rx).await {
            Msg::ClipOffer {
                transfer_id,
                files,
                total_size,
                label,
                ..
            } => {
                assert_eq!(label, "批次");
                assert_eq!(total_size, 105);
                assert_eq!(files.len(), 2);
                assert!(core.outgoing_get(&transfer_id).is_some());
            }
            other => panic!("期望仅元信息，实际 {other:?}"),
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(200), rx.recv())
                .await
                .is_err(),
            "复制时不应真正传输数据"
        );
    }

    #[tokio::test]
    async fn image_auto_pastes_unless_superseded_by_text() {
        use crate::clipboard::monitor::ClipCmd;
        let dir = tempfile::tempdir().unwrap();
        let core = test_core(dir.path());
        let (conn, mut rx) = fake_conn(&core, "peer-1", 3);

        let mut clip = core.test_clipboard();
        let png = include_bytes!("../icons/32x32.png");
        for i in 1..=2 {
            let tid = new_transfer_id();
            let mut head = test_head();
            head.ts_ms = i;
            handle_announce_image(&core, &conn, head, 32, 32, png.len() as u64, tid.clone()).await;
            assert!(matches!(next_control(&mut rx).await, Msg::ClipPull { transfer_id } if transfer_id == tid));
            let id = core.history.list()[0].id.clone();
            let tx = conn.ctx.inbound.lock().unwrap()[&tid].clone();
            if i == 2 {
                handle_inbound_text(&core, &conn, test_head(), "更新".into(), None).await;
                assert!(matches!(clip.try_recv(), Ok(ClipCmd::ApplyText { text, .. }) if text == "更新"));
            }
            tx.send(XferFrame::Chunk(png.to_vec())).await.unwrap();
            tx.send(XferFrame::End(sha_of(png))).await.unwrap();
            assert!(matches!(next_control(&mut rx).await, Msg::TransferAck { ok: true, .. }));
            assert!(!core.history.get(&id).unwrap().is_pending());
            if i == 1 {
                assert!(matches!(clip.try_recv(), Ok(ClipCmd::ApplyImage { png: data }) if data == png));
            }
            assert!(clip.try_recv().is_err());
        }
        assert_eq!(core.history.list().len(), 3);
    }

    // ---- 拉取：ClipPull → 分块到达 → 历史原地替换 + 落盘 + ack ----

    #[tokio::test]
    async fn pull_writes_files_and_replaces_pending_history() {
        let dir = tempfile::tempdir().unwrap();
        let recv_dir = dir.path().join("recv");
        let settings = serde_json::json!({"receive_dir": recv_dir, "receive_limit_gb": 1});
        std::fs::write(dir.path().join("settings.json"), settings.to_string()).unwrap();
        let core = test_core(dir.path());
        let (conn, mut rx) = fake_conn(&core, "peer-1", 4);

        let tid = "cd".repeat(16);
        let head = test_head();
        handle_announce_offer(
            &core,
            &conn,
            head,
            tid.clone(),
            "a.txt".into(),
            vec![FileMeta {
                path: "a.txt".into(),
                size: 5,
                is_dir: false,
            }],
            5,
        )
        .await;
        let history_id = core.history.list()[0].id.clone();
        assert!(core.history.list()[0].is_pending());
        assert!(rx.try_recv().is_err(), "文件仍然按需下载");
        std::fs::create_dir_all(&recv_dir).unwrap();
        let old = recv_dir.join("existing");
        std::fs::write(&old, b"keep").unwrap();
        let mut over = core.incoming_by_history(&history_id).unwrap();
        let original = over.clone();
        if let IncomingKind::Files { files, total } = &mut over.kind {
            *total = 1024 * 1024 * 1024;
            files[0].size = *total;
        }
        core.remember_incoming(over);
        assert!(pull_pending(core.clone(), &history_id).await.is_err());
        assert!(rx.try_recv().is_err());
        assert_eq!(std::fs::read(old).unwrap(), b"keep");
        core.remember_incoming(original);
        pull_pending(core.clone(), &history_id).await.unwrap();
        match next_control(&mut rx).await {
            Msg::ClipPull { transfer_id } => assert_eq!(transfer_id, tid),
            other => panic!("期望 ClipPull，实际 {other:?}"),
        }

        // 模拟对端把数据发过来
        let tx = conn.ctx.inbound.lock().unwrap().get(&tid).cloned().unwrap();
        tx.send(XferFrame::Chunk(b"hello".to_vec())).await.unwrap();
        tx.send(XferFrame::End(sha_of(b"hello"))).await.unwrap();

        wait_until(|| !core.history.list()[0].is_pending()).await;
        let item = core.history.list()[0].clone();
        assert!(!item.is_pending());
        let local_dir = match &item.payload {
            HistoryPayload::Files { local_dir, .. } => local_dir.clone().unwrap(),
            _ => panic!("类型不对"),
        };
        assert_eq!(
            std::fs::read(std::path::Path::new(&local_dir).join("a.txt")).unwrap(),
            b"hello"
        );
        // 待拉取登记已被消费
        assert!(core.incoming_by_history(&history_id).is_none());

        // 接收成功必须回 TransferAck（发送端不等超时）
        loop {
            match tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                Outbound::Control(Msg::TransferAck { ok, .. }) => {
                    assert!(ok, "校验通过应回 ok=true");
                    break;
                }
                Outbound::Control(_) => {}
                Outbound::Binary { .. } => panic!("不该有二进制帧"),
                Outbound::Kill => panic!("连接被 kill"),
            }
        }
    }

    // ---- 发送端：收到 ClipPull 才真正流式发送 ----

    #[tokio::test]
    async fn pull_request_streams_the_data() {
        let dir = tempfile::tempdir().unwrap();
        let core = test_core(dir.path());
        let (conn, mut rx) = fake_conn(&core, "peer-1", 5);

        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"hello").unwrap();
        let tid = "ef".repeat(16);
        core.remember_outgoing(
            &tid,
            OutgoingItem {
                head: test_head(),
                kind: OutgoingKind::Files {
                    paths: vec![path],
                    label: "a.txt".into(),
                    files: vec![FileMeta {
                        path: "a.txt".into(),
                        size: 5,
                        is_dir: false,
                    }],
                },
                created_ms: now_ms(),
            },
        );

        let core2 = core.clone();
        let conn2 = conn.clone();
        let tid2 = tid.clone();
        let task = tokio::spawn(async move {
            handle_pull(core2, conn2, tid2).await;
        });

        let mut got = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                Outbound::Binary { data, .. } => got.extend_from_slice(&data),
                Outbound::Control(Msg::TransferEnd { transfer_id, .. }) => {
                    conn.resolve_waiter(&transfer_id, Ok(()));
                    break;
                }
                Outbound::Control(other) => panic!("意外的控制消息: {other:?}"),
                Outbound::Kill => panic!("连接被 kill"),
            }
        }
        task.await.unwrap();
        assert_eq!(got, b"hello");
    }

    // ---- 拉取异常路径 ----

    #[tokio::test]
    async fn pull_for_expired_item_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let core = test_core(dir.path());
        let (conn, mut rx) = fake_conn(&core, "peer-1", 6);

        handle_pull(core.clone(), conn.clone(), "11".repeat(16)).await;

        match next_control(&mut rx).await {
            Msg::ClipCancel { reason, .. } => assert!(reason.contains("过期")),
            other => panic!("期望 ClipCancel，实际 {other:?}"),
        }
    }

    #[tokio::test]
    async fn pull_with_changed_file_list_aborts_instead_of_sending_bad_data() {
        let dir = tempfile::tempdir().unwrap();
        let core = test_core(dir.path());
        let (conn, _rx) = fake_conn(&core, "peer-1", 7);

        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"hello").unwrap();
        // 宣告时是 5 字节，实际内容变了
        let expected = vec![FileMeta {
            path: "a.txt".into(),
            size: 9,
            is_dir: false,
        }];
        let err = crate::net::transfer::send_batch_data(
            core.clone(),
            conn.clone(),
            &"22".repeat(16),
            vec![path],
            "a.txt".into(),
            &expected,
        )
        .await
        .unwrap_err();
        assert!(
            err.contains(crate::i18n::tr("清单已变化", "file list has changed")),
            "实际错误: {err}"
        );
    }
}
