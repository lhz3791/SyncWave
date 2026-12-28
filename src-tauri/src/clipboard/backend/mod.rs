// 剪贴板后端抽象与平台装配
use std::path::PathBuf;

use crate::clipboard::model::{fingerprint_content, ClipContent};
use crate::error::AppResult;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

/// 一次捕获结果：内容 + 指纹
#[derive(Debug, Clone)]
pub struct Captured {
    pub fingerprint: String,
    pub content: ClipContent,
}

impl Captured {
    pub(super) fn new(content: ClipContent) -> AppResult<Self> {
        let fingerprint = fingerprint_content(&content)?;
        Ok(Self {
            fingerprint,
            content,
        })
    }
}

/// 平台剪贴板后端（阻塞式，运行在专用线程）
pub trait ClipboardBackend: Send {
    fn capture(&mut self) -> AppResult<Option<Captured>>;
    fn apply_text(&mut self, text: &str, html: Option<&str>) -> AppResult<()>;
    fn apply_image(&mut self, png: &[u8]) -> AppResult<()>;
    fn apply_files(&mut self, paths: &[PathBuf]) -> AppResult<()>;
    /// 监视线程已计算文件指纹，组合后端可复用它抑制回环，避免再次读文件。
    fn apply_files_with_fingerprint(&mut self, paths: &[PathBuf], _fp: &str) -> AppResult<()> {
        self.apply_files(paths)
    }
    /// 后端名称（日志用）
    fn name(&self) -> &'static str;
}

/// 剪贴板变化事件源：平台原生通知（Windows `WM_CLIPBOARDUPDATE` / Wayland data-control watch /
/// X11 XFixes selection notify）推送到这个广播通道；macOS 没有公开通知，内部退化为 changeCount 轮询。
/// 用 broadcast 是因为监视线程可能热重启，每次重启订阅一份，事件源只启动一次。
pub type ChangeTx = tokio::sync::broadcast::Sender<()>;

/// 启动进程级"剪贴板已变化"监听（幂等：整个进程只应调用一次）。
/// 返回 true 表示有原生事件源（不要再用定时轮询兜底）。
pub fn start_change_watch(tx: ChangeTx) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::start_change_watch(tx)
    }
    #[cfg(target_os = "macos")]
    {
        macos::start_change_watch(tx)
    }
    #[cfg(target_os = "windows")]
    {
        windows::start_change_watch(tx)
    }
}

/// 装配当前平台可用的后端（Linux 下为 Wayland+X11 组合）
pub fn create_backend() -> Box<dyn ClipboardBackend> {
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::CompositeBackend::create())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacBackend::create())
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsBackend::create())
    }
}
