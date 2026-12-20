//! 各平台只负责原生控件及事件循环；操作、列表和权限判断共用 Rust 逻辑。
pub(crate) mod autostart;
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "windows", path = "windows.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod platform;

use crate::{i18n::tr, state::Core};
use std::sync::Arc;

pub(crate) use platform::run;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    History,
    Settings,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::History => tr("历史", "History"),
            Self::Settings => tr("设置", "Settings"),
        }
    }
}

fn tray_labels() -> [&'static str; 3] {
    [
        Page::History.title(),
        Page::Settings.title(),
        tr("退出", "Quit"),
    ]
}

fn tray_event(id: i32) -> Option<Event> {
    match id {
        1 => Some(Event::Open(Page::History)),
        2 => Some(Event::Open(Page::Settings)),
        3 => Some(Event::Quit),
        _ => None,
    }
}

fn history_heading() -> &'static str {
    tr("剪贴板历史", "Clipboard history")
}

fn language_button() -> &'static str {
    tr("English", "简体中文")
}

pub(crate) enum Event {
    LanguageChanged,
    Open(Page),
    Changed(Page),
    Status(Page, String),
    Notice(String, String),
    CheckUpdate,
    UpdatePrompt(crate::update::Prompt),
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

/// 只有设置窗口存活期间主动发现，关闭时立即取消定时器。
struct Discovery(tokio::task::JoinHandle<()>);

impl Discovery {
    fn start(core: &Arc<Core>) -> Self {
        let core = core.clone();
        Self(tokio::spawn(async move {
            loop {
                core.request_discovery();
                tokio::time::sleep(std::time::Duration::from_secs(12)).await;
                core.registry.prune_stale();
                core.emit_devices();
            }
        }))
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.0.abort();
    }
}
