// 剪贴板监视线程：事件驱动捕获 + 回环抑制 + 应用远端内容
//
// 变化检测优先走平台原生通知（Windows WM_CLIPBOARDUPDATE / Wayland data-control watch /
// X11 XFixes；macOS 没有公开通知，后台线程比对 changeCount），
// 只有在拿不到原生事件源时才退化为定时轮询（poll_ms）。
// 线程为阻塞式后端专用：内部用 current_thread runtime 做"命令 / 变化事件 / 兜底定时器"的 select。
use std::time::Duration;

use tokio::sync::broadcast;
use tokio::sync::mpsc;

use crate::clipboard::backend::{Captured, ClipboardBackend};
use crate::clipboard::model::{fingerprint_content, ClipContent, ClipItem};

/// 核心发往监视线程的命令
pub enum ClipCmd {
    /// 把远端内容写入本地剪贴板
    ApplyText { text: String, html: Option<String> },
    ApplyImage { png: Vec<u8> },
    ApplyFiles { paths: Vec<std::path::PathBuf> },
    Shutdown,
}

/// 监视线程 → 核心：捕获到的本机新复制内容
pub type ClipEventTx = mpsc::UnboundedSender<ClipItem>;

/// 最近一次见过/写入的内容指纹（跨监视线程重启共享）
pub type SharedFingerprint = std::sync::Arc<std::sync::Mutex<Option<String>>>;

pub struct Monitor {
    backend: Box<dyn ClipboardBackend>,
    item_tx: ClipEventTx,
    cmd_rx: mpsc::UnboundedReceiver<ClipCmd>,
    /// 兜底轮询间隔（仅在拿不到原生事件源时使用）
    poll: Duration,
    /// 回环抑制：最近一次见过/写入的内容指纹
    last_seen: SharedFingerprint,
    device_id_hex: String,
    device_name: tokio::sync::watch::Receiver<String>,
    /// 平台原生"剪贴板已变化"事件
    change_rx: broadcast::Receiver<()>,
    /// 是否有原生事件源（false 时用 poll 兜底）
    native_events: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn spawn(
    backend: Box<dyn ClipboardBackend>,
    item_tx: ClipEventTx,
    cmd_rx: mpsc::UnboundedReceiver<ClipCmd>,
    poll_ms: u64,
    device_id_hex: String,
    device_name: tokio::sync::watch::Receiver<String>,
    last_seen: SharedFingerprint,
    change_rx: broadcast::Receiver<()>,
    native_events: bool,
) -> std::thread::JoinHandle<()> {
    let monitor = Monitor {
        backend,
        item_tx,
        cmd_rx,
        poll: Duration::from_millis(poll_ms.max(50)),
        last_seen,
        device_id_hex,
        device_name,
        change_rx,
        native_events,
    };
    std::thread::Builder::new()
        .name("clipboard-monitor".into())
        .spawn(move || monitor.run())
        .expect("启动剪贴板线程失败")
}

impl Monitor {
    fn run(self) {
        let Monitor {
            mut backend,
            item_tx,
            mut cmd_rx,
            poll,
            last_seen,
            device_id_hex,
            device_name,
            mut change_rx,
            native_events,
        } = self;
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                log::error!("剪贴板监视线程 runtime 创建失败: {e}");
                return;
            }
        };
        log::info!(
            "剪贴板监视启动 (backend={}, 事件源={}, 兜底轮询={}ms)",
            backend.name(),
            if native_events { "原生通知" } else { "定时" },
            poll.as_millis()
        );

        rt.block_on(async move {
            // 启动先读一次当前剪贴板（沿用"开机同步现有内容"的行为）
            capture_once(
                &mut backend,
                &item_tx,
                &last_seen,
                &device_id_hex,
                &device_name,
            );

            let mut native = native_events;
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + poll, poll);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => match cmd {
                        Some(ClipCmd::Shutdown) | None => break,
                        Some(cmd) => apply_cmd(&mut backend, &last_seen, cmd),
                    },
                    r = change_rx.recv(), if native => match r {
                        // 原生通知：立刻读一次
                        Ok(()) => capture_once(
                            &mut backend, &item_tx, &last_seen, &device_id_hex, &device_name,
                        ),
                        // 事件积压：同样读一次（内容以最新为准）
                        Err(broadcast::error::RecvError::Lagged(_)) => capture_once(
                            &mut backend, &item_tx, &last_seen, &device_id_hex, &device_name,
                        ),
                        // 事件源结束（例如 Wayland 会话断开）：退化为定时轮询
                        Err(broadcast::error::RecvError::Closed) => {
                            log::warn!("剪贴板原生事件源已结束，退化为定时轮询");
                            native = false;
                        }
                    },
                    _ = tick.tick(), if !native => capture_once(
                        &mut backend, &item_tx, &last_seen, &device_id_hex, &device_name,
                    ),
                }
            }
        });
        log::info!("剪贴板监视退出");
    }
}

fn seen(last_seen: &SharedFingerprint) -> Option<String> {
    last_seen.lock().unwrap().clone()
}

fn mark_seen(last_seen: &SharedFingerprint, fp: String) {
    *last_seen.lock().unwrap() = Some(fp);
}

/// 读一次剪贴板；内容有变化才上报（回环抑制 + 变更检测）
fn capture_once(
    backend: &mut Box<dyn ClipboardBackend>,
    item_tx: &ClipEventTx,
    last_seen: &SharedFingerprint,
    device_id_hex: &str,
    device_name: &tokio::sync::watch::Receiver<String>,
) {
    let captured: Option<Captured> = match backend.capture() {
        Ok(c) => c,
        Err(e) => {
            log::debug!("剪贴板读取失败: {e}");
            None
        }
    };
    let Some(captured) = captured else {
        return;
    };
    // 回环抑制：与本机最近写入/广播的内容一致时忽略
    if seen(last_seen).as_ref() == Some(&captured.fingerprint) {
        return;
    }
    mark_seen(last_seen, captured.fingerprint);
    let item = ClipItem::new_local(captured.content, device_id_hex, &device_name.borrow());
    if item_tx.send(item).is_err() {
        log::warn!("核心通道已关闭，捕获丢弃");
    }
}

/// 应用远端内容（写完剪贴板后记指纹，避免自己再捕获一次）
fn apply_cmd(backend: &mut Box<dyn ClipboardBackend>, last_seen: &SharedFingerprint, cmd: ClipCmd) {
    match cmd {
        ClipCmd::ApplyText { text, html } => {
            let fp = crate::net::protocol::fingerprint_text(&text, html.as_deref());
            match backend.apply_text(&text, html.as_deref()) {
                Ok(()) => mark_seen(last_seen, fp),
                Err(e) => log::warn!("写剪贴板(文本)失败: {e}"),
            }
        }
        ClipCmd::ApplyImage { png } => {
            let fp = crate::net::protocol::fingerprint_bytes("image", &png);
            match backend.apply_image(&png) {
                Ok(()) => mark_seen(last_seen, fp),
                Err(e) => log::warn!("写剪贴板(图片)失败: {e}"),
            }
        }
        ClipCmd::ApplyFiles { paths } => {
            let result = fingerprint_content(&ClipContent::from_paths(&paths))
                .map_err(crate::error::AppError::from)
                .and_then(|fp| {
                    backend.apply_files_with_fingerprint(&paths, &fp)?;
                    Ok(fp)
                });
            match result {
                Ok(fp) => mark_seen(last_seen, fp),
                Err(e) => log::warn!("写剪贴板(文件)失败: {e}"),
            }
        }
        ClipCmd::Shutdown => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::model::ClipContent;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::timeout;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// 内容可从外部改写的假后端，用于模拟"别的应用复制了新内容"
    struct FakeBackend {
        content: Arc<Mutex<Option<ClipContent>>>,
        writes: Arc<AtomicUsize>,
    }

    impl ClipboardBackend for FakeBackend {
        fn capture(&mut self) -> crate::error::AppResult<Option<Captured>> {
            let guard = self.content.lock().unwrap();
            guard.clone().map(Captured::new).transpose()
        }
        fn apply_text(&mut self, t: &str, h: Option<&str>) -> crate::error::AppResult<()> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            *self.content.lock().unwrap() = Some(ClipContent::Text {
                text: t.into(),
                html: h.map(|s| s.into()),
            });
            Ok(())
        }
        fn apply_image(&mut self, _p: &[u8]) -> crate::error::AppResult<()> {
            Ok(())
        }
        fn apply_files(&mut self, _p: &[std::path::PathBuf]) -> crate::error::AppResult<()> {
            Ok(())
        }
        fn name(&self) -> &'static str {
            "fake"
        }
    }

    struct Harness {
        name: tokio::sync::watch::Sender<String>,
        cmd_tx: tokio::sync::mpsc::UnboundedSender<ClipCmd>,
        change_tx: Option<broadcast::Sender<()>>,
        item_rx: mpsc::UnboundedReceiver<ClipItem>,
        content: Arc<Mutex<Option<ClipContent>>>,
        writes: Arc<AtomicUsize>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Harness {
        fn start(
            content: Option<ClipContent>,
            poll_ms: u64,
            last_seen: SharedFingerprint,
            native: bool,
        ) -> Self {
            let (item_tx, item_rx) = mpsc::unbounded_channel();
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let (change_tx, change_rx) = broadcast::channel(8);
            let writes = Arc::new(AtomicUsize::new(0));
            let content = Arc::new(Mutex::new(content));
            let backend = FakeBackend {
                content: content.clone(),
                writes: writes.clone(),
            };
            let (name, name_rx) = tokio::sync::watch::channel("测试".to_string());
            let handle = spawn(
                Box::new(backend),
                item_tx,
                cmd_rx,
                poll_ms,
                "aa".into(),
                name_rx,
                last_seen,
                change_rx,
                native,
            );
            // 等监视线程把启动时的那次捕获做完
            std::thread::sleep(Duration::from_millis(80));
            Self {
                name,
                cmd_tx,
                change_tx: Some(change_tx),
                item_rx,
                content,
                writes,
                handle: Some(handle),
            }
        }

        fn set_content(&self, c: ClipContent) {
            *self.content.lock().unwrap() = Some(c);
        }

        fn fire(&self) {
            if let Some(tx) = &self.change_tx {
                let _ = tx.send(());
            }
        }

        fn close_events(&mut self) {
            self.change_tx = None;
        }

        async fn expect_item(&mut self) -> ClipItem {
            timeout(Duration::from_secs(2), self.item_rx.recv())
                .await
                .expect("应捕获到剪贴板变化")
                .expect("捕获通道意外关闭")
        }

        async fn expect_no_item(&mut self, within: Duration) {
            assert!(
                timeout(within, self.item_rx.recv()).await.is_err(),
                "不该产生捕获事件"
            );
        }

        fn stop(mut self) {
            let _ = self.cmd_tx.send(ClipCmd::Shutdown);
            if let Some(h) = self.handle.take() {
                h.join().unwrap();
            }
        }
    }

    fn text(s: &str) -> ClipContent {
        ClipContent::Text {
            text: s.into(),
            html: None,
        }
    }

    #[tokio::test]
    async fn rename_only_affects_future_captures() {
        let mut h = Harness::start(Some(text("first")), 60_000, Default::default(), true);
        assert_eq!(h.expect_item().await.origin_name, "测试");
        h.name.send_replace("新名称".into());
        h.set_content(text("next"));
        h.fire();
        let item = h.expect_item().await;
        assert_eq!(item.origin_name, "新名称");
        assert!(matches!(item.content, ClipContent::Text { text, .. } if text == "next"));
        h.stop();
    }

    #[tokio::test]
    async fn startup_captures_and_dedupes() {
        let mut h = Harness::start(Some(text("v1")), 2000, Default::default(), false);
        let first = h.expect_item().await;
        match first.content {
            ClipContent::Text { text, .. } => assert_eq!(text, "v1"),
            _ => panic!("wrong kind"),
        }
        assert_eq!(first.origin_device_id, "aa");
        // 内容未变 → 不再捕获
        h.expect_no_item(Duration::from_millis(120)).await;
        h.stop();
    }

    #[tokio::test]
    async fn native_event_triggers_capture_without_polling() {
        // 兜底轮询 60s：只有原生事件能触发捕获
        let mut h = Harness::start(None, 60_000, Default::default(), true);
        h.expect_no_item(Duration::from_millis(100)).await;

        h.set_content(text("hello"));
        h.fire();
        match h.expect_item().await.content {
            ClipContent::Text { text, .. } => assert_eq!(text, "hello"),
            _ => panic!("wrong kind"),
        }

        // 同一内容再来一次事件 → 指纹去重，不再上报
        h.fire();
        h.expect_no_item(Duration::from_millis(150)).await;
        h.stop();
    }

    #[test]
    fn file_echo_and_renamed_copy_are_suppressed_but_rewrite_is_captured() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, b"one").unwrap();
        std::fs::write(&b, b"one").unwrap();
        let first = ClipContent::from_paths(std::slice::from_ref(&a));
        let content = Arc::new(Mutex::new(Some(first)));
        let mut backend: Box<dyn ClipboardBackend> = Box::new(FakeBackend {
            content: content.clone(),
            writes: Default::default(),
        });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let last_seen = SharedFingerprint::default();
        apply_cmd(
            &mut backend,
            &last_seen,
            ClipCmd::ApplyFiles { paths: vec![a] },
        );
        let (_, name) = tokio::sync::watch::channel("测试".to_string());
        let mut capture = || capture_once(&mut backend, &tx, &last_seen, "aa", &name);
        capture();
        assert!(rx.is_empty());
        *content.lock().unwrap() = Some(ClipContent::from_paths(std::slice::from_ref(&b)));
        capture();
        assert!(rx.is_empty());
        std::fs::write(b, b"two").unwrap();
        capture();
        assert!(matches!(
            rx.try_recv().unwrap().content,
            ClipContent::Files { .. }
        ));
        capture();
        assert!(rx.is_empty());
    }

    #[tokio::test]
    async fn apply_suppresses_echo() {
        let mut h = Harness::start(None, 2000, Default::default(), true);
        h.cmd_tx
            .send(ClipCmd::ApplyText {
                text: "远端文本".into(),
                html: None,
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(h.writes.load(Ordering::SeqCst), 1);
        // 写回后系统会推"已变化"事件，但指纹已记，不能回环广播
        h.fire();
        h.expect_no_item(Duration::from_millis(150)).await;
        h.stop();
    }

    #[tokio::test]
    async fn restart_keeps_last_fingerprint() {
        let content = text("v1");
        let fp = fingerprint_content(&content).unwrap();
        let shared: SharedFingerprint = Arc::new(Mutex::new(Some(fp)));
        let mut h = Harness::start(Some(content), 2000, shared, false);
        h.expect_no_item(Duration::from_millis(150)).await;
        h.stop();
    }

    #[tokio::test]
    async fn falls_back_to_polling_when_events_close() {
        let mut h = Harness::start(None, 60, Default::default(), true);
        h.close_events(); // 事件源结束（例如 Wayland 会话断开）
        h.set_content(text("polled"));
        match h.expect_item().await.content {
            ClipContent::Text { text, .. } => assert_eq!(text, "polled"),
            _ => panic!("wrong kind"),
        }
        h.stop();
    }
}
