//! 三个平台共用的界面模型和操作。按钮携带记录/设备 ID，不按可能变化的行号执行。
use crate::config::Settings;
use crate::discovery::DiscoveredDevice;
use crate::error::{AppError, AppResult};
use crate::history::HistoryPayload;
use crate::native::{Event, Page};
use crate::peers::{now_ms, PairedPeer};
use crate::state::Core;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Setting {
    Sync,
    Notify,
    Autostart,
    Tailscale,
}

impl Setting {
    pub const ALL: [Self; 4] = [Self::Sync, Self::Notify, Self::Autostart, Self::Tailscale];

    pub fn title(self) -> &'static str {
        match self {
            Self::Sync => "自动同步",
            Self::Notify => "系统通知",
            Self::Autostart => "开机启动",
            Self::Tailscale => "Tailscale 发现",
        }
    }

    pub fn get(self, s: &Settings) -> bool {
        match self {
            Self::Sync => s.sync_enabled,
            Self::Notify => s.notify_on_text,
            Self::Autostart => s.autostart,
            Self::Tailscale => s.tailscale_discovery,
        }
    }

    pub fn available(self) -> bool {
        match self {
            Self::Tailscale => crate::tailscale::available(),
            Self::Autostart => !crate::config::multi_instance_enabled(),
            _ => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Rename(String),
    ReceiveLimit(String),
    Toggle(Setting, bool),
    ReceiveDir,
    Discover,
    Pair(String),
    Respond(String, bool),
    Unpair(String),
    Paste(String),
    Resend(String),
    Folder(String),
    Delete(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Device,
    Text,
    Link,
    Path,
    Image { pending: bool },
    Files { pending: bool },
}

impl RowKind {
    fn from_payload(payload: &HistoryPayload) -> Self {
        match payload {
            HistoryPayload::Image { pending, .. } => Self::Image { pending: *pending },
            HistoryPayload::Files { pending, .. } => Self::Files { pending: *pending },
            HistoryPayload::Text { text, .. } => {
                let s = text.trim_start();
                if ["https://", "http://"].iter().any(|prefix| {
                    s.get(..prefix.len())
                        .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
                }) {
                    Self::Link
                } else if s.starts_with('/')
                    || s.starts_with("~/")
                    || s.starts_with(r"\\")
                    || matches!(
                        s.as_bytes(),
                        [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\' | b'/', ..]
                    )
                {
                    // 路径字符串仍是文本，不可当作已传输的文件打开。
                    Self::Path
                } else {
                    Self::Text
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub kind: RowKind,
    pub id: String,
    pub title: String,
    pub detail: String,
    pub thumb: Option<PathBuf>,
    pub buttons: Vec<(&'static str, Action)>,
}

// 原生标签与列表都是单行；禁止剪贴板内容引入 NUL、换行或双向覆盖控制符。
pub(crate) fn line(text: &str) -> String {
    text.chars()
        .take(180)
        .map(|c| match c {
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

pub(crate) fn rows(core: &Core, page: Page) -> Vec<Row> {
    match page {
        Page::History => history(core),
        Page::Settings => devices(core),
    }
}

fn history(core: &Core) -> Vec<Row> {
    core.history
        .list()
        .into_iter()
        .map(|it| {
            let id = &it.id;
            let time = chrono::DateTime::from_timestamp_millis(it.ts_ms as i64)
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_default();
            let source = if it.direction == "in" {
                line(&it.origin_device_name)
            } else {
                "本机".into()
            };
            let mut row = Row {
                kind: RowKind::from_payload(&it.payload),
                id: id.clone(),
                title: line(&it.summary()),
                detail: format!("{time} · {source}"),
                thumb: None,
                buttons: vec![],
            };
            if it.is_pending() {
                if let Some(pct) = core.progress_of(id) {
                    row.detail = format!("下载中 {pct}% · {}", row.detail);
                } else {
                    row.buttons.push(("下载并复制", Action::Paste(id.clone())));
                }
            } else {
                row.buttons.push(("复制", Action::Paste(id.clone())));
                row.buttons.push(("同步", Action::Resend(id.clone())));
                match &it.payload {
                    HistoryPayload::Image { thumb, .. } if !thumb.is_empty() => {
                        row.thumb = Some(core.history.blob_path(thumb));
                    }
                    HistoryPayload::Files { .. } => {
                        row.buttons.push(("目录", Action::Folder(id.clone())))
                    }
                    _ => {}
                }
            }
            row.buttons.push(("删除", Action::Delete(id.clone())));
            row
        })
        .collect()
}

fn prompt(id: &str, name: &str, pin: &str, incoming: bool) -> Row {
    Row {
        kind: RowKind::Device,
        id: id.into(),
        title: format!("核对 PIN  {pin}  ·  {}", line(name)),
        detail: if incoming {
            "收到配对请求 · 两端数字一致才确认"
        } else {
            "发起配对 · 两端数字一致才确认"
        }
        .into(),
        thumb: None,
        buttons: vec![
            ("确认", Action::Respond(id.into(), true)),
            ("拒绝", Action::Respond(id.into(), false)),
        ],
    }
}

fn devices(core: &Core) -> Vec<Row> {
    let mut rows = Vec::new();
    if let Some(p) = core.pairing.incoming.lock().unwrap().as_ref() {
        rows.push(prompt(&p.request_id, &p.peer_name, &p.pin, true));
    }
    if let Some(p) = core.pairing.outgoing.lock().unwrap().as_ref() {
        rows.push(prompt(&p.request_id, &p.peer_name, &p.pin, false));
    }
    rows.extend(device_rows(
        &core.peers.all(),
        &core.registry.all(),
        &core.conn.online_ids(),
        now_ms(),
    ));
    rows
}

const DISCOVER_FRESH_MS: u64 = 180_000;

fn device_rows(
    paired: &[PairedPeer],
    found: &[DiscoveredDevice],
    online: &[String],
    now: u64,
) -> Vec<Row> {
    let mut list = vec![];
    let mut add = |id: &str, name: &str, platform: &str, paired: bool, connected: bool| {
        let status = if !paired {
            "可配对"
        } else if connected {
            "已连接"
        } else {
            "离线"
        };
        let button = if paired {
            ("解除配对", Action::Unpair(id.into()))
        } else {
            ("配对", Action::Pair(id.into()))
        };
        let short: String = id.chars().take(8).collect();
        let platform = match platform {
            "windows" => "Windows",
            "macos" => "macOS",
            "linux" => "Linux",
            other => other,
        };
        let row = Row {
            kind: RowKind::Device,
            id: id.into(),
            title: line(name),
            detail: format!("{status} · {} · {short}", line(platform)),
            thumb: None,
            buttons: vec![button],
        };
        list.push((!paired, !connected, row));
    };
    for p in paired {
        let dev = found.iter().find(|d| d.device_id == p.device_id);
        add(
            &p.device_id,
            dev.map_or(&p.name, |d| &d.name),
            dev.map_or(&p.platform, |d| &d.platform),
            true,
            online.contains(&p.device_id),
        );
    }
    for d in found {
        if !paired.iter().any(|p| p.device_id == d.device_id)
            && now.saturating_sub(d.last_seen_ms) < DISCOVER_FRESH_MS
        {
            add(&d.device_id, &d.name, &d.platform, false, true);
        }
    }
    list.sort_by(|a, b| (a.0, a.1, &a.2.title, &a.2.id).cmp(&(b.0, b.1, &b.2.title, &b.2.id)));
    list.into_iter().map(|(_, _, row)| row).collect()
}

pub(crate) fn perform(core: &Arc<Core>, page: Page, action: Action) {
    let core = core.clone();
    tokio::spawn(async move {
        let result = execute(core.clone(), action).await;
        let message = match result {
            Ok(message) => message.to_string(),
            Err(e) => {
                log::warn!("操作失败: {e}");
                e.to_string()
            }
        };
        core.emit(Event::Changed(page));
        core.emit(Event::Status(page, line(&message)));
    });
}

async fn execute(core: Arc<Core>, action: Action) -> AppResult<&'static str> {
    use Action::*;
    match action {
        Rename(name) => {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 32 || name.chars().any(char::is_control) {
                return Err(AppError::Config("设备名需为 1 到 32 个可见字符".into()));
            }
            if core.device_name() != name {
                let s = core.config.update(|s| s.device_name = name.to_owned())?;
                core.restart_monitor(name, s.poll_interval_ms);
                crate::core::readvertise(&core)?;
            }
            Ok("设备名已保存")
        }
        Toggle(key, enabled) => {
            if !key.available() {
                return Err(AppError::Config("此选项当前不可用".into()));
            }
            if key == Setting::Autostart {
                crate::native::autostart::set(enabled)?;
            }
            core.config.update(|s| match key {
                Setting::Sync => s.sync_enabled = enabled,
                Setting::Notify => s.notify_on_text = enabled,
                Setting::Tailscale => s.tailscale_discovery = enabled,
                Setting::Autostart => s.autostart = enabled,
            })?;
            if key == Setting::Sync {
                core.set_sync(enabled);
            }
            if key == Setting::Tailscale && enabled {
                core.request_discovery();
            }
            Ok("设置已保存")
        }
        ReceiveLimit(value) => {
            let gb = value
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| AppError::Config("接收目录上限请输入正整数（GB）".into()))?;
            core.config.update(|s| s.receive_limit_gb = gb)?;
            Ok("接收目录上限已保存，已有文件不会被删除")
        }
        ReceiveDir => {
            let path = core.config.get().receive_dir;
            std::fs::create_dir_all(&path)?;
            open::that_detached(path)?;
            Ok("已打开接收目录")
        }
        Discover => {
            core.request_discovery();
            Ok("正在查找设备…")
        }
        Pair(id) => {
            crate::pairing::start_pairing_outgoing(core, &id).await?;
            Ok("配对流程结束")
        }
        Respond(id, accept) => {
            if !core.pairing.respond_incoming(&id, accept)
                && !core.pairing.respond_outgoing(&id, accept)
            {
                return Err(AppError::Other("配对请求已失效".into()));
            }
            Ok(if accept {
                "已确认，等待对方"
            } else {
                "已拒绝"
            })
        }
        Unpair(id) => {
            core.peers.remove(&id)?;
            if let Some(conn) = core.conn.get(&id) {
                conn.kill();
            }
            Ok("已解除配对")
        }
        Paste(id) => {
            let item = core.history.get(&id).ok_or(AppError::Cancelled)?;
            if item.is_pending() {
                crate::core::pull_pending(core, &id).await?;
                Ok("已请求下载")
            } else {
                crate::core::copy_history_item(&core, &id)?;
                Ok("已复制")
            }
        }
        Resend(id) => {
            crate::core::resend_history_item(core, &id).await?;
            Ok("已同步到在线设备")
        }
        Folder(id) => {
            let item = core.history.get(&id).ok_or(AppError::Cancelled)?;
            let HistoryPayload::Files {
                local_dir, files, ..
            } = &item.payload
            else {
                return Err(AppError::Cancelled);
            };
            let path = local_dir
                .as_ref()
                .map(PathBuf::from)
                .or_else(|| {
                    files
                        .iter()
                        .find_map(|f| Some(PathBuf::from(f.path.as_ref()?).parent()?.to_owned()))
                })
                .filter(|p| p.is_dir())
                .ok_or_else(|| AppError::Other("目录不存在".into()))?;
            open::that_detached(path)?;
            Ok("已打开文件夹")
        }
        Delete(id) => {
            let removed = core.history.remove(&id).ok_or(AppError::Cancelled)?;
            if removed.is_pending() {
                if let Some(item) = core.incoming_by_history(&id) {
                    core.drop_incoming(&item.transfer_id);
                }
            }
            core.clear_progress(&id);
            Ok("已删除记录")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> PairedPeer {
        PairedPeer {
            device_id: "aaaa".into(),
            ed_pk: String::new(),
            name: "同名设备".into(),
            platform: "linux".into(),
            fingerprint: String::new(),
            paired_at_ms: 0,
            last_sync_ms: 0,
            last_addrs: Vec::new(),
        }
    }
    fn dev(id: &str, last_seen_ms: u64) -> DiscoveredDevice {
        DiscoveredDevice {
            device_id: id.into(),
            name: "同名设备".into(),
            platform: "linux".into(),
            fingerprint: String::new(),
            addr: "192.168.1.9:41830".into(),
            alt_addrs: Vec::new(),
            via: "mdns".into(),
            last_seen_ms,
        }
    }
    #[tokio::test]
    async fn receive_limit_default_validation_and_persistence() {
        use crate::{config::Config, identity::Identity, peers::PeerStore};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        std::fs::write(path.join("settings.json"), r#"{"device_name":"old"}"#).unwrap();
        let core = Core::new(
            Arc::new(Config::load(path).unwrap()),
            Arc::new(Identity::load_or_create(path).unwrap()),
            Arc::new(PeerStore::load(path).unwrap()),
            true,
        )
        .unwrap();
        assert_eq!(core.config.get().receive_limit_gb, 5);
        for bad in ["", "0", "-2", "1.5", "99999999999"] {
            assert!(execute(core.clone(), Action::ReceiveLimit(bad.into()))
                .await
                .is_err());
        }
        assert_eq!(core.config.get().receive_limit_gb, 5);
        execute(core.clone(), Action::ReceiveLimit("12".into()))
            .await
            .unwrap();
        assert_eq!(core.config.get().receive_limit_gb, 12);
        let saved = Config::load(path).unwrap().get();
        assert_eq!(saved.receive_limit_gb, 12);
        assert_eq!(saved.device_name, "old");
    }

    #[test]
    fn clipboard_previews_distinguish_links_and_paths_from_files() {
        for (value, kind) in [
            ("  HTTPS://example.org/file.zip", RowKind::Link),
            ("http://localhost", RowKind::Link),
            ("链接：https://example.org", RowKind::Text),
            (r"D:\文档\报告.pdf", RowKind::Path),
            (r"\\server\file", RowKind::Path),
            ("/tmp/file", RowKind::Path),
            ("~/文件", RowKind::Path),
            ("a: note", RowKind::Text),
            ("🔗", RowKind::Text),
        ] {
            let payload = HistoryPayload::Text {
                text: value.into(),
                html: None,
                blob: None,
                truncated: false,
            };
            assert_eq!(RowKind::from_payload(&payload), kind, "{value}");
        }
    }

    #[test]
    fn stale_unpaired_device_is_hidden() {
        let now = 1_000_000;
        let rows = device_rows(
            &[peer()],
            &[dev("aaaa", now), dev("bbbb", now - DISCOVER_FRESH_MS)],
            &[],
            now,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "aaaa");
    }
    #[test]
    fn fresh_unpaired_device_is_listed_after_paired_ones() {
        let rows = device_rows(
            &[peer()],
            &[dev("bbbb", 0), dev("aaaa", 0)],
            &["aaaa".into()],
            1000,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "aaaa");
        assert_eq!(rows[1].buttons[0].1, Action::Pair("bbbb".into()));
    }
    #[test]
    fn paired_device_stays_visible_when_offline() {
        let rows = device_rows(&[peer()], &[], &[], 1_000_000);
        assert!(rows[0].detail.starts_with("离线"));
        assert_eq!(rows[0].buttons[0].1, Action::Unpair("aaaa".into()));
    }
    #[test]
    fn pin_actions_bind_the_original_request() {
        let row = prompt("id", "设备\n\0", "012345", true);
        assert!(row.title.starts_with("核对 PIN  012345"));
        assert!(!row.title.contains(['\0', '\n']));
        assert_eq!(row.buttons[0].1, Action::Respond("id".into(), true));
        assert_eq!(row.buttons[1].1, Action::Respond("id".into(), false));
    }
}
