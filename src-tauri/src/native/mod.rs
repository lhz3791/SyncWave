//! 各平台只负责原生控件及事件循环；操作、列表和权限判断共用 Rust 逻辑。
pub(crate) mod autostart;
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "windows", path = "windows.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod platform;

use crate::{
    commands::{Action, DevicePlatform},
    i18n::tr,
    state::Core,
};
use std::sync::Arc;

pub(crate) use platform::run;

// 托盘菜单按逻辑像素布局，历史列表和设备设置共享菜单宽度。
const PANEL_W: i32 = if cfg!(target_os = "macos") { 328 } else { 360 };
#[cfg(any(target_os = "linux", windows))]
const DRAG_HEIGHT: i32 = 12;
#[cfg(not(target_os = "linux"))]
const PANEL_H: i32 = if cfg!(windows) { 276 } else { 252 };
#[cfg(not(target_os = "linux"))]
const SETTINGS_WIDTH: i32 = PANEL_W;
#[cfg(not(target_os = "linux"))]
const SETTINGS_HEIGHT: i32 = if cfg!(windows) { 176 } else { 152 };
const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const SYMBOL_SIZE: i32 = 14;
const PENDING_ICON: &[u8] = include_bytes!("symbols/pending.png");

// All dimensions are in the display backend's own coordinate system.
#[cfg(any(target_os = "linux", windows))]
fn centered_origin(area: (i32, i32, i32, i32), width: i32, height: i32) -> (i32, i32) {
    let (x, y, w, h) = area;
    (x + (w - width).max(0) / 2, y + (h - height).max(0) / 2)
}

impl DevicePlatform {
    fn symbol(self) -> &'static [u8] {
        match self {
            Self::Linux => include_bytes!("symbols/linux.png"),
            Self::Windows => include_bytes!("symbols/windows.png"),
            Self::MacOS => include_bytes!("symbols/macos.png"),
            Self::Other => include_bytes!("symbols/computer.png"),
        }
    }
}

fn settings_icon(action: &Action) -> Option<&'static [u8]> {
    match action {
        Action::ReceiveDir => Some(include_bytes!("symbols/folder.png")),
        Action::Discover => Some(include_bytes!("symbols/find.png")),
        Action::Pair(_) => Some(include_bytes!("symbols/pair.png")),
        Action::Unpair(_) => Some(include_bytes!("symbols/unpair.png")),
        _ => None,
    }
}

fn local_tip(name: &str) -> String {
    format!(
        "{name}\n{}",
        tr("本机 · 点击修改名称", "This device · Click to rename")
    )
}

fn folder_tip(path: &str) -> String {
    format!("{}\n{path}", tr("打开接收目录", "Open download folder"))
}

fn pin_hint() -> &'static str {
    tr("仅当两端 PIN 一致时确认", "Confirm only if both PINs match")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    History,
    Settings,
}

#[cfg(not(target_os = "linux"))]
impl Page {
    #[cfg(target_os = "macos")]
    fn width(self) -> i32 {
        match self {
            Self::History => PANEL_W,
            Self::Settings => SETTINGS_WIDTH,
        }
    }

    fn height(self) -> i32 {
        match self {
            Self::History => PANEL_H,
            Self::Settings => SETTINGS_HEIGHT,
        }
    }
}

pub(crate) enum Event {
    #[cfg(target_os = "linux")]
    Tray(i32, i32),
    #[cfg(any(target_os = "linux", windows))]
    ContextMenu,
    Dismiss,
    Open(Page),
    Changed(Page),
    Status(Page, String),
    Notice(String, String),
    Upgrade,
    Quit,
}

// 必须在平台唤醒机制安装完成后调用；事件不携带任何原生对象。
fn ready(core: &Arc<Core>, initial: Option<Page>) {
    let _ = core.ui.set(platform::post);
    if !crate::config::multi_instance_enabled() {
        if let Err(e) = crate::instance::listen(core.clone()) {
            log::warn!("不能接收二次启动请求: {e}");
        }
    }
    if let Some(page) = initial {
        core.emit(Event::Open(page));
    }
}

/// 仅在托盘菜单打开期间发现设备并检查版本。
struct Discovery(tokio::task::JoinHandle<()>);

impl Discovery {
    fn start(core: &Arc<Core>) -> Self {
        let core = core.clone();
        Self(tokio::spawn(async move {
            let mut updates = tokio::time::interval(std::time::Duration::from_secs(1800));
            let mut discovery = tokio::time::interval(std::time::Duration::from_secs(12));
            loop {
                tokio::select! {
                    _ = updates.tick() => crate::update::probe(&core),
                    _ = discovery.tick() => {
                        core.request_discovery();
                        core.registry.prune_stale();
                        core.emit_devices();
                    }
                }
            }
        }))
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(all(test, any(target_os = "linux", windows)))]
#[test]
fn panel_centers_in_the_selected_work_area() {
    assert_eq!(centered_origin((0, 0, 1920, 1032), 330, 406), (795, 313));
    assert_eq!(
        centered_origin((-1024, 32, 1024, 736), 328, 263),
        (-676, 268)
    );
    assert_eq!(centered_origin((200, 10, 320, 400), 330, 406), (200, 10));
}
