// Core：应用核心状态，聚合配置/身份/配对表/历史/发现/连接/剪贴板通道
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::native::{Event, Page};

use crate::clipboard::model::ClipItem;
use crate::clipboard::monitor::ClipCmd;
use crate::config::Config;
use crate::discovery::DeviceRegistry;
use crate::error::AppResult;
use crate::history::{self, HistoryItem, HistoryPayload, HistoryStore};
use crate::identity::Identity;
use crate::net::connman::ConnMan;
use crate::net::protocol::ClipHead;
use crate::pairing::PairingManager;
use crate::peers::{now_ms, PairedPeer, PeerStore};

/// 重连退避：首次 5s，之后翻倍，最长 120s
pub const RETRY_BASE_MS: u64 = 5_000;
pub const RETRY_MAX_MS: u64 = 120_000;
/// 退避拉满后，主动发现的最小间隔（对端长期离线时避免退化成周期扫描）
pub const SLOW_SWEEP_INTERVAL_MS: u64 = 600_000;

/// 在同一把锁内检查图片是否仍是最新内容并投递写入，避免与新复制交错。
#[derive(Default)]
struct ClipboardTarget {
    tx: Option<tokio::sync::mpsc::UnboundedSender<ClipCmd>>,
    pending_image: Option<String>,
}

/// 发送端"已宣告、等对端拉取"的条目：复制/剪切时不传数据
#[derive(Clone)]
pub struct OutgoingItem {
    pub head: ClipHead,
    pub kind: OutgoingKind,
    pub created_ms: u64,
}

#[derive(Clone)]
pub enum OutgoingKind {
    Image {
        path: PathBuf,
        width: u32,
        height: u32,
    },
    Files {
        paths: Vec<PathBuf>,
        label: String,
        /// 宣告时给出的文件清单（拉取时用于检测内容变化）
        files: Vec<crate::net::protocol::FileMeta>,
    },
}

/// 接收端"已宣告、等本机拉取"的条目
#[derive(Clone)]
pub struct IncomingItem {
    pub head: ClipHead,
    pub transfer_id: String,
    /// 宣告方（拉取时要连着它）
    pub device_id: String,
    /// 对应的"待下载"历史条目
    pub history_id: String,
    pub label: String,
    pub kind: IncomingKind,
    pub created_ms: u64,
}

#[derive(Clone)]
pub enum IncomingKind {
    Image {
        width: u32,
        height: u32,
        size: u64,
    },
    Files {
        files: Vec<crate::net::protocol::FileMeta>,
        total: u64,
    },
}

/// 待拉取条目上限（超出丢弃最旧的）与存活时长
const PENDING_CAP: usize = 64;
const PENDING_TTL_MS: u64 = 24 * 60 * 60 * 1000;

fn gc_pending<T>(map: &mut HashMap<String, T>, created: impl Fn(&T) -> u64) {
    let now = now_ms();
    map.retain(|_, v| now.saturating_sub(created(v)) < PENDING_TTL_MS);
    while map.len() > PENDING_CAP {
        let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| created(v))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest);
    }
}

/// 每个来源最近一次已应用的 ts_ms（单调递增校验）
#[derive(Default)]
pub struct SeqGuard {
    last: Mutex<HashMap<String, u64>>,
}

/// 超过这个差值就认为对端时钟回退，而不是"旧内容晚到"
const CLOCK_JUMP_TOLERANCE_MS: u64 = 300_000;

impl SeqGuard {
    /// 接受则返回 true 并记录；比已应用内容更旧的返回 false
    pub fn accept(&self, origin_device_id: &str, ts_ms: u64) -> bool {
        let mut guard = self.last.lock().unwrap();
        let last = guard.get(origin_device_id).copied().unwrap_or(0);
        if ts_ms > last {
            guard.insert(origin_device_id.to_string(), ts_ms);
            return true;
        }
        if last.saturating_sub(ts_ms) > CLOCK_JUMP_TOLERANCE_MS {
            // 对端时钟回退（远旧于已应用内容）：重置基线，否则会永久丢弃该对端的入站内容
            log::warn!(
                "对端 {} 时间戳跳变（{} → {}），重置入站时序基线",
                origin_device_id,
                last,
                ts_ms
            );
            guard.insert(origin_device_id.to_string(), ts_ms);
            return true;
        }
        false
    }
}

pub struct Core {
    pub config: Arc<Config>,
    pub identity: Arc<Identity>,
    pub peers: Arc<PeerStore>,
    pub history: Arc<HistoryStore>,
    pub(crate) receive_quota: crate::storage::ReceiveQuota,
    pub registry: DeviceRegistry,
    pub conn: ConnMan,
    pub pairing: PairingManager,
    /// 监视线程句柄（core → clipboard 命令通道）
    monitor: Mutex<ClipboardTarget>,
    /// 监视线程直接投递到异步主循环，热重启时沿用同一通道。
    clip_item_tx: crate::clipboard::monitor::ClipEventTx,
    clip_item_rx: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<ClipItem>>>,
    // 仅投递值类型事件，系统窗口与控件始终归 UI 主线程所有。
    pub(crate) ui: OnceLock<fn(Event)>,
    pub sync_enabled: AtomicBool,
    /// 与监视线程共享的"最后见过/写入的内容指纹"（重启线程时沿用，避免回环广播）
    pub last_fp: crate::clipboard::monitor::SharedFingerprint,
    /// 平台原生"剪贴板已变化"广播（监视线程每次启动订阅一份）
    pub clip_change: crate::clipboard::backend::ChangeTx,
    /// 是否拿到了原生事件源（false 时监视线程退化为定时轮询）
    pub clip_events: AtomicBool,
    /// 入站时序守卫：同源条目只允许 ts_ms 递增地应用
    seq: SeqGuard,
    /// transfer_id → 待对端拉取的出站内容
    outgoing: Mutex<HashMap<String, OutgoingItem>>,
    /// transfer_id → 待本机拉取的入站内容
    incoming: Mutex<HashMap<String, IncomingItem>>,
    /// 正在拉取中的 transfer_id（防重复点击）
    pulling: Mutex<HashSet<String>>,
    /// 同一图片会被多个设备同时自动拉取，只在同一连接内防重。
    sending: Mutex<HashSet<(u64, String)>>,
    /// 待下载历史条目 id → 当前进度（%，变化时通知历史面板）
    progress: Mutex<HashMap<String, u8>>,
    /// 重连调度：device_id → (下次允许尝试的时刻 ms, 当前退避 ms)
    retry: Mutex<HashMap<String, (u64, u64)>>,
    /// 正在拨号中的设备（一次拨号会持续到会话结束，避免重复拨）
    dialing: Mutex<HashSet<String>>,
    /// 最近一次真正连上的地址：device_id → "ip:port"（重连时优先试它）
    last_good_addr: Mutex<HashMap<String, String>>,
    /// 发现需求通道（开设置窗口 / 重连失败时投递）——后台不做周期扫描
    discovery_req: tokio::sync::mpsc::Sender<()>,
    /// 「慢速扫描」限流：对端长期离线时，退避拉满后每 10 分钟才主动发现一次
    last_slow_sweep_ms: std::sync::atomic::AtomicU64,
    /// 端口变更通知（目前只有 SYNCWAVE_PORT 启动期生效；留作运行时改端口的入口，
    /// 免得 TCP 服务为了感知变更做周期检查）
    pub port_changed: tokio::sync::Notify,
    discovery_rx: Mutex<Option<tokio::sync::mpsc::Receiver<()>>>,
    /// 收到条目去重（近期 id）
    seen_ids: Mutex<HashSet<String>>,
}

impl Core {
    pub fn new(
        config: Arc<Config>,
        identity: Arc<Identity>,
        peers: Arc<PeerStore>,
        sync_enabled: bool,
    ) -> AppResult<Arc<Self>> {
        let history = Arc::new(HistoryStore::load_with_limit(
            &config.data_dir,
            crate::storage::mib(config.get().history_limit_mb),
        )?);
        let (clip_item_tx, clip_item_rx) = tokio::sync::mpsc::unbounded_channel();
        let (discovery_req, discovery_rx) = tokio::sync::mpsc::channel(1);
        Ok(Arc::new(Self {
            config,
            identity,
            peers,
            history,
            receive_quota: Default::default(),
            registry: DeviceRegistry::default(),
            conn: ConnMan::new(),
            pairing: PairingManager::new(),
            monitor: Mutex::default(),
            clip_item_tx,
            clip_item_rx: Mutex::new(Some(clip_item_rx)),
            ui: OnceLock::new(),
            sync_enabled: AtomicBool::new(sync_enabled),
            last_fp: Default::default(),
            clip_change: tokio::sync::broadcast::channel(8).0,
            clip_events: AtomicBool::new(false),
            seq: SeqGuard::default(),
            outgoing: Mutex::new(HashMap::new()),
            incoming: Mutex::new(HashMap::new()),
            pulling: Mutex::new(HashSet::new()),
            sending: Mutex::new(HashSet::new()),
            progress: Mutex::new(HashMap::new()),
            retry: Mutex::new(HashMap::new()),
            dialing: Mutex::new(HashSet::new()),
            last_good_addr: Mutex::new(HashMap::new()),
            discovery_req,
            discovery_rx: Mutex::new(Some(discovery_rx)),
            last_slow_sweep_ms: std::sync::atomic::AtomicU64::new(0),
            port_changed: tokio::sync::Notify::new(),
            seen_ids: Mutex::new(HashSet::new()),
        }))
    }

    /// 启动平台原生剪贴板变化监听（整个进程只调用一次）
    pub fn init_clipboard_events(&self) -> bool {
        let native = crate::clipboard::backend::start_change_watch(self.clip_change.clone());
        self.clip_events.store(native, Ordering::SeqCst);
        native
    }

    /// 启动或重启剪贴板监视线程（设备名/轮询间隔变化时调用）
    pub fn restart_monitor(&self, device_name: &str, poll_ms: u64) {
        let mut guard = self.monitor.lock().unwrap();
        if let Some(old) = guard.tx.take() {
            let _ = old.send(ClipCmd::Shutdown);
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = crate::clipboard::backend::create_backend();
        crate::clipboard::monitor::spawn(
            backend,
            self.clip_item_tx.clone(),
            rx,
            poll_ms,
            self.device_id_hex(),
            device_name.to_string(),
            // 沿用旧指纹：重启后不要把当前剪贴板当成"新复制"再广播一轮
            self.last_fp.clone(),
            self.clip_change.subscribe(),
            self.clip_events.load(Ordering::SeqCst),
        );
        guard.tx = Some(tx);
    }

    #[cfg(test)]
    pub(crate) fn test_clipboard(&self) -> tokio::sync::mpsc::UnboundedReceiver<ClipCmd> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.monitor.lock().unwrap().tx = Some(tx);
        rx
    }

    pub(crate) fn emit(&self, event: Event) {
        if let Some(post) = self.ui.get() {
            post(event);
        }
    }

    pub fn device_id_hex(&self) -> String {
        self.identity.device_id_hex()
    }

    pub fn device_name(&self) -> String {
        self.config.get().device_name
    }

    pub fn port(&self) -> u16 {
        self.config.get().port
    }

    pub fn is_sync_enabled(&self) -> bool {
        self.sync_enabled.load(Ordering::SeqCst)
    }

    pub fn take_clip_rx(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<ClipItem>> {
        self.clip_item_rx.lock().unwrap().take()
    }

    pub(crate) fn expect_image(&self, history_id: Option<&str>) {
        self.monitor.lock().unwrap().pending_image = history_id.map(str::to_owned);
    }

    fn enqueue_clipboard(&self, cmd: ClipCmd, expected_image: Option<&str>) -> bool {
        let mut target = self.monitor.lock().unwrap();
        if expected_image.is_some() && expected_image != target.pending_image.as_deref() {
            return false;
        }
        target.pending_image = None;
        if let Some(tx) = &target.tx {
            let _ = tx.send(cmd);
        }
        true
    }

    pub fn clipboard_apply_text(&self, text: String, html: Option<String>) {
        self.enqueue_clipboard(ClipCmd::ApplyText { text, html }, None);
    }
    pub fn clipboard_apply_image(&self, png: Vec<u8>) {
        self.enqueue_clipboard(ClipCmd::ApplyImage { png }, None);
    }
    pub(crate) fn apply_downloaded_image(&self, id: Option<&str>, png: Vec<u8>) -> bool {
        self.enqueue_clipboard(ClipCmd::ApplyImage { png }, id)
    }
    pub fn clipboard_apply_files(&self, paths: Vec<PathBuf>) {
        self.enqueue_clipboard(ClipCmd::ApplyFiles { paths }, None);
    }

    // ---------------- 事件 ----------------

    pub fn emit_devices(&self) {
        self.emit(Event::Changed(Page::Settings));
    }

    pub fn emit_history(&self) {
        self.emit(Event::Changed(Page::History));
    }

    pub fn history_status(&self, text: String) {
        self.emit(Event::Status(Page::History, text));
    }

    pub fn notify(&self, title: &str, body: &str) {
        self.emit(Event::Notice(title.into(), body.into()));
    }

    // ---------------- 历史 ----------------

    /// 文本历史条目（超长落盘）
    pub fn make_text_history(
        &self,
        direction: &str,
        head: &ClipHead,
        text: &str,
        html: &Option<String>,
    ) -> AppResult<HistoryItem> {
        let (inline, blob, truncated) = if text.len() <= crate::history::INLINE_TEXT_LIMIT {
            (text.to_string(), None, false)
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            let name = self.history.write_text_blob(&id, text)?;
            (history::text_summary(text), Some(name), true)
        };
        Ok(history::new_item(
            direction,
            &head.origin_device_id,
            &head.origin_name,
            HistoryPayload::Text {
                text: inline,
                html: html.clone(),
                blob,
                truncated,
            },
        ))
    }

    // ---------------- 本机捕获 → 广播 ----------------

    pub fn head_of(&self, item: &ClipItem) -> ClipHead {
        ClipHead {
            id: item.id.clone(),
            origin_device_id: item.origin_device_id.clone(),
            origin_name: item.origin_name.clone(),
            ts_ms: item.ts_ms,
        }
    }

    pub fn is_self_origin(&self, origin_device_id: &str) -> bool {
        origin_device_id == self.device_id_hex()
    }

    /// 收到条目去重（同 id 只处理一次）
    pub fn mark_seen(&self, id: &str) -> bool {
        let mut guard = self.seen_ids.lock().unwrap();
        if guard.len() > 2000 {
            guard.clear();
        }
        !guard.insert(id.to_string())
    }

    // ---------------- 按需传输（复制只宣告、粘贴才真传）----------------

    /// 记下一条"可被对端拉取"的本地内容
    pub fn remember_outgoing(&self, transfer_id: &str, item: OutgoingItem) {
        let mut guard = self.outgoing.lock().unwrap();
        guard.insert(transfer_id.to_string(), item);
        gc_pending(&mut guard, |i| i.created_ms);
    }

    pub fn outgoing_get(&self, transfer_id: &str) -> Option<OutgoingItem> {
        let mut guard = self.outgoing.lock().unwrap();
        gc_pending(&mut guard, |i| i.created_ms);
        guard.get(transfer_id).cloned()
    }

    /// 记下一条"待本机拉取"的远端内容
    pub fn remember_incoming(&self, item: IncomingItem) {
        let mut guard = self.incoming.lock().unwrap();
        guard.insert(item.transfer_id.clone(), item);
        gc_pending(&mut guard, |i| i.created_ms);
    }

    pub fn incoming_get(&self, transfer_id: &str) -> Option<IncomingItem> {
        let mut guard = self.incoming.lock().unwrap();
        gc_pending(&mut guard, |i| i.created_ms);
        guard.get(transfer_id).cloned()
    }

    /// 按"待下载"历史条目反查
    pub fn incoming_by_history(&self, history_id: &str) -> Option<IncomingItem> {
        let mut guard = self.incoming.lock().unwrap();
        gc_pending(&mut guard, |i| i.created_ms);
        guard
            .values()
            .find(|i| i.history_id == history_id)
            .cloned()
    }

    pub fn drop_incoming(&self, transfer_id: &str) {
        self.incoming.lock().unwrap().remove(transfer_id);
        self.pulling.lock().unwrap().remove(transfer_id);
    }

    /// 标记开始拉取；已在拉取中返回 false
    pub fn try_mark_pulling(&self, transfer_id: &str) -> bool {
        self.pulling.lock().unwrap().insert(transfer_id.to_string())
    }

    pub(crate) fn transfers_active(&self) -> bool {
        !self.pulling.lock().unwrap().is_empty() || !self.sending.lock().unwrap().is_empty()
    }

    pub fn clear_pulling(&self, transfer_id: &str) {
        self.pulling.lock().unwrap().remove(transfer_id);
    }

    /// 标记开始应答拉取（发送端防重）；已在发送中返回 false
    pub fn try_mark_sending(&self, key: &(u64, String)) -> bool {
        self.sending.lock().unwrap().insert(key.clone())
    }

    pub fn clear_sending(&self, key: &(u64, String)) {
        self.sending.lock().unwrap().remove(key);
    }

    /// 按需拉取的下载进度（按历史条目 id 索引，供历史窗口轮询）
    pub fn set_progress(&self, history_id: &str, pct: u8) {
        self.progress
            .lock()
            .unwrap()
            .insert(history_id.to_string(), pct);
        self.emit_history();
    }

    pub fn clear_progress(&self, history_id: &str) {
        if self.progress.lock().unwrap().remove(history_id).is_some() {
            self.emit_history();
        }
    }

    pub fn progress_of(&self, history_id: &str) -> Option<u8> {
        self.progress.lock().unwrap().get(history_id).copied()
    }

    /// 入站时序守卫：同一来源的条目只允许按 ts_ms 单调递增应用。
    /// 传输是并发的（文本即时、文件走分块流），后到的旧内容不得覆盖新内容。
    pub fn accept_inbound_ts(&self, origin_device_id: &str, ts_ms: u64) -> bool {
        self.seq.accept(origin_device_id, ts_ms)
    }

    // ---------------- 按需发现 + 重连调度 ----------------

    /// 请求一次发现（内部会合并/节流），不阻塞调用方
    pub fn request_discovery(&self) {
        let _ = self.discovery_req.try_send(());
    }

    pub fn take_discovery_rx(&self) -> Option<tokio::sync::mpsc::Receiver<()>> {
        self.discovery_rx.lock().unwrap().take()
    }

    /// 拨号许可：已连接、已在拨号中、或还没到重试时刻都不放行
    pub fn begin_dial(&self, device_id: &str) -> bool {
        let mut dialing = self.dialing.lock().unwrap();
        if dialing.contains(device_id) {
            return false;
        }
        let now = now_ms();
        if let Some((at, _)) = self.retry.lock().unwrap().get(device_id) {
            if now < *at {
                return false;
            }
        }
        dialing.insert(device_id.to_string());
        true
    }

    /// 拨号结束：成功则 2s 后允许重连（防抖动），失败按指数退避（5s → 120s 封顶）
    pub fn finish_dial(&self, device_id: &str, ok: bool) {
        self.dialing.lock().unwrap().remove(device_id);
        let now = now_ms();
        let mut retry = self.retry.lock().unwrap();
        if ok {
            retry.insert(device_id.to_string(), (now + 2_000, 2_000));
            return;
        }
        let prev = retry.get(device_id).map(|(_, d)| *d).unwrap_or(0);
        let delay = if prev == 0 {
            RETRY_BASE_MS
        } else {
            (prev * 2).min(RETRY_MAX_MS)
        };
        retry.insert(device_id.to_string(), (now + delay, delay));
    }

    /// 通知 TCP 服务重新绑定端口（改端口后调用；无改动时无需触发）
    pub fn notify_port_changed(&self) {
        self.port_changed.notify_waiters();
    }

    /// 当前退避时长（未排过则为 0）
    pub fn retry_delay(&self, device_id: &str) -> u64 {
        self.retry
            .lock()
            .unwrap()
            .get(device_id)
            .map(|(_, d)| *d)
            .unwrap_or(0)
    }

    /// 慢速扫描许可：对端长期离线时不要把「重连失败 → 触发发现」变成周期扫描。
    /// 退避已拉满的情况下，每 `SLOW_SWEEP_INTERVAL_MS` 才放行一次。
    pub fn slow_sweep_allowed(&self) -> bool {
        let now = now_ms();
        let last = self.last_slow_sweep_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) < SLOW_SWEEP_INTERVAL_MS {
            return false;
        }
        self.last_slow_sweep_ms.store(now, Ordering::Relaxed);
        true
    }

    /// 该设备下次允许重连的时刻（从未排过则 0 = 立即可试）
    pub fn retry_at(&self, device_id: &str) -> u64 {
        self.retry
            .lock()
            .unwrap()
            .get(device_id)
            .map(|(at, _)| *at)
            .unwrap_or(0)
    }

    /// 记录一次真正建立成功的连接地址（局域网/Tailscale 都可能；重连时优先复用它）
    pub fn record_good_addr(&self, device_id: &str, addr: &str) {
        self.last_good_addr
            .lock()
            .unwrap()
            .insert(device_id.to_string(), addr.to_string());
        // 这次通了：清掉退避，并把地址持久化，下次启动/重连先用它
        self.retry.lock().unwrap().remove(device_id);
        self.peers.remember_addr(device_id, addr);
    }

    /// 上次成功连上的地址（没有记录时返回 None）
    pub fn good_addr(&self, device_id: &str) -> Option<String> {
        self.last_good_addr.lock().unwrap().get(device_id).cloned()
    }

    pub fn paired_peer_of(&self, device_id: &str) -> Option<PairedPeer> {
        self.peers.get(device_id)
    }

    /// 恢复/暂停同步
    pub fn set_sync(&self, enabled: bool) {
        self.sync_enabled.store(enabled, Ordering::SeqCst);
        if !enabled {
            self.expect_image(None);
        }
        self.emit_devices();
    }

    /// sleep 快捷
    pub fn short_sleep() -> Duration {
        Duration::from_millis(200)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_schedule_backs_off_and_resets() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(crate::config::Config::load(dir.path()).unwrap());
        let id = Arc::new(crate::identity::Identity::load_or_create(dir.path()).unwrap());
        let peers = Arc::new(PeerStore::load(dir.path()).unwrap());
        let core = Core::new(cfg, id, peers, true).unwrap();
        let dev = "aa";

        // 从未试过：立即可拨，且同一时间只允许一次拨号
        assert_eq!(core.retry_at(dev), 0);
        assert!(core.begin_dial(dev));
        assert!(!core.begin_dial(dev), "拨号中不应重复放行");

        // 失败：5s 后才有机会
        core.finish_dial(dev, false);
        assert!(core.retry_at(dev) > now_ms() + 4_000);
        assert!(!core.begin_dial(dev), "退避期间不放行");

        // 连续失败退避翻倍（5s → 10s → 20s）
        core.finish_dial(dev, false);
        let second = core.retry_at(dev) - now_ms();
        assert!(second >= 9_000, "第二次退避应翻倍到 10s，实际 {second}ms");

        // 成功：2s 后可重连，长期退避被清掉
        core.finish_dial(dev, true);
        let after_ok = core.retry_at(dev).saturating_sub(now_ms());
        assert!(after_ok <= 2_100, "成功后应回到 2s，实际 {after_ok}ms");
    }

    #[test]
    fn seq_guard_drops_out_of_order_items() {
        let g = SeqGuard::default();
        assert!(g.accept("dev-a", 1000));
        // 同一来源的旧内容（传输慢、后到）必须被丢弃
        assert!(!g.accept("dev-a", 900));
        assert!(!g.accept("dev-a", 1000));
        assert!(g.accept("dev-a", 1001));
        // 不同来源互不影响
        assert!(g.accept("dev-b", 10));
        assert!(g.accept("dev-a", 1002));
        assert!(!g.accept("dev-b", 5));
    }

    #[test]
    fn seq_guard_recovers_from_clock_jump() {
        let g = SeqGuard::default();
        assert!(g.accept("dev-a", 10_000_000));
        // 对端时钟回退远超容忍窗口：重置基线并接受
        assert!(g.accept("dev-a", 1_000));
        // 重置后正常单调递增
        assert!(g.accept("dev-a", 1_001));
        assert!(!g.accept("dev-a", 1_000));
    }
}
