//! 三个平台共用的界面模型和操作。按钮携带记录/设备 ID，不按可能变化的行号执行。
use crate::config::Settings;
use crate::discovery::DiscoveredDevice;
use crate::error::{AppError, AppResult};
use crate::history::HistoryPayload;
use crate::i18n::tr;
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
            Self::Sync => tr("自动同步", "Auto sync"),
            Self::Notify => tr("系统通知", "Notifications"),
            Self::Autostart => tr("开机启动", "Start at login"),
            Self::Tailscale => tr("Tailscale 发现", "Tailscale"),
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
pub(crate) enum DevicePlatform {
    Windows,
    MacOS,
    Linux,
    Other,
}

impl DevicePlatform {
    pub fn from_os(os: &str) -> Self {
        match os.to_ascii_lowercase().as_str() {
            "windows" => Self::Windows,
            "macos" => Self::MacOS,
            "linux" => Self::Linux,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Pairing,
    Device {
        platform: DevicePlatform,
        online: bool,
    },
    Text,
    Link,
    Path,
    Image {
        pending: bool,
    },
    Files {
        pending: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Filter {
    #[default]
    All,
    Text,
    Link,
    Image,
    Files,
}

impl Filter {
    pub fn tabs() -> [(Self, &'static str); 5] {
        [
            (Self::All, tr("全部", "All")),
            (Self::Text, tr("文本", "Text")),
            (Self::Link, tr("链接", "Links")),
            (Self::Image, tr("图片", "Images")),
            (Self::Files, tr("文件", "Files")),
        ]
    }

    pub fn includes(self, row: &Row, query: &str) -> bool {
        matches!(
            (self, row.kind),
            (Self::All, _)
                | (Self::Text, RowKind::Text | RowKind::Path)
                | (Self::Link, RowKind::Link)
                | (Self::Image, RowKind::Image { .. })
                | (Self::Files, RowKind::Files { .. })
        ) && (query.is_empty()
            || row.title.to_lowercase().contains(query)
            || row.detail.to_lowercase().contains(query))
    }
}

impl RowKind {
    #[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
    pub fn pending(self) -> bool {
        matches!(
            self,
            Self::Image { pending: true } | Self::Files { pending: true }
        )
    }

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

impl Row {
    // Once a download starts its progress replaces the pending marker.
    pub fn awaiting_download(&self) -> bool {
        self.kind.pending() && matches!(self.buttons.first(), Some((_, Action::Paste(_))))
    }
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
        Page::History => history(core).collect(),
        Page::Settings => devices(core),
    }
}

fn history(core: &Core) -> impl Iterator<Item = Row> + '_ {
    core.history.list().into_iter().map(move |it| {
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
            tr("本机", "Local").into()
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
                row.title = tr_format!("下载中 {pct}% · {}", "Downloading {pct}% · {}", row.title);
            } else {
                row.buttons
                    .push((tr("下载并复制", "Get & copy"), Action::Paste(id.clone())));
            }
        } else {
            row.buttons
                .push((tr("复制", "Copy"), Action::Paste(id.clone())));
            row.buttons
                .push((tr("同步", "Sync"), Action::Resend(id.clone())));
            match &it.payload {
                HistoryPayload::Image { thumb, .. } if !thumb.is_empty() => {
                    row.thumb = Some(core.history.blob_path(thumb));
                }
                HistoryPayload::Files { .. } => row
                    .buttons
                    .push((tr("目录", "Folder"), Action::Folder(id.clone()))),
                _ => {}
            }
        }
        row.buttons
            .push((tr("删除", "Delete"), Action::Delete(id.clone())));
        row
    })
}

fn prompt(id: &str, name: &str, pin: &str, incoming: bool) -> Row {
    Row {
        kind: RowKind::Pairing,
        id: id.into(),
        title: tr_format!("核对 PIN  {pin}", "Check PIN  {pin}"),
        detail: format!(
            "{}\n{}",
            line(name),
            if incoming {
                tr(
                    "收到配对请求 · 两端数字一致才确认",
                    "Pairing request · Confirm only if both PINs match",
                )
            } else {
                tr(
                    "发起配对 · 两端数字一致才确认",
                    "Pairing · Confirm only if both PINs match",
                )
            }
        ),
        thumb: None,
        buttons: vec![
            (tr("确认", "Confirm"), Action::Respond(id.into(), true)),
            (tr("拒绝", "Decline"), Action::Respond(id.into(), false)),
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
    // 配对时暂用设备栏核对 PIN，响应后恢复图标。
    if !rows.is_empty() {
        return rows;
    }
    let mut paired = core.peers.all();
    let found = core.registry.all();
    let now = now_ms();
    // 旧客户端没有名称同步能力，仍可在在线时通过发现刷新显示名，不写入配对表。
    for peer in &mut paired {
        if let Some(conn) = core.conn.get(&peer.device_id).filter(|c| !c.ctx.sync_names) {
            peer.name = found
                .iter()
                .find(|d| {
                    d.device_id == peer.device_id
                        && now.saturating_sub(d.last_seen_ms) < DISCOVER_FRESH_MS
                })
                .map_or_else(|| conn.name.read().clone(), |d| d.name.clone());
        }
    }
    rows.extend(device_rows(&paired, &found, &core.conn.online_ids(), now));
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
            tr("可配对", "Available")
        } else if connected {
            tr("已连接", "Connected")
        } else {
            tr("离线", "Offline")
        };
        let button = if paired {
            (tr("解除配对", "Unpair"), Action::Unpair(id.into()))
        } else {
            (tr("配对", "Pair"), Action::Pair(id.into()))
        };
        let short: String = id.chars().take(8).collect();
        let os = DevicePlatform::from_os(platform);
        let platform = match os {
            DevicePlatform::Windows => "Windows",
            DevicePlatform::MacOS => "macOS",
            DevicePlatform::Linux => "Linux",
            DevicePlatform::Other => platform,
        };
        let row = Row {
            kind: RowKind::Device {
                platform: os,
                online: connected,
            },
            id: id.into(),
            title: line(name),
            detail: format!("{status} · {} · {short}", line(platform)),
            thumb: None,
            buttons: vec![button],
        };
        list.push((!paired, row));
    };
    for p in paired {
        // 发现记录可能滞后，不能覆盖已配对设备通过加密会话确认的名称。
        add(
            &p.device_id,
            &p.name,
            &p.platform,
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
    // 同系统图标外观相同，连接状态变化时不移动设备。
    list.sort_by(|a, b| (a.0, &a.1.title, &a.1.id).cmp(&(b.0, &b.1.title, &b.1.id)));
    list.into_iter().map(|(_, row)| row).collect()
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
            if !crate::config::valid_device_name(name) {
                return Err(AppError::Config(
                    tr(
                        "设备名需为 1 到 32 个可见字符",
                        "Enter a name with 1–32 visible characters.",
                    )
                    .into(),
                ));
            }
            if core.device_name() != name {
                core.config.update(|s| s.device_name = name.to_owned())?;
                crate::core::readvertise(&core)?;
            }
            Ok(tr("设备名已保存", "Device name saved"))
        }
        Toggle(key, enabled) => {
            if !key.available() {
                return Err(AppError::Config(
                    tr("此选项当前不可用", "This option is unavailable.").into(),
                ));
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
            Ok(tr("设置已保存", "Settings saved"))
        }
        ReceiveDir => {
            let path = core.config.get().receive_dir;
            std::fs::create_dir_all(&path)?;
            open::that_detached(path)?;
            Ok(tr("已打开接收目录", "Download folder opened"))
        }
        Discover => {
            core.request_discovery();
            Ok(tr("正在查找设备…", "Looking for devices…"))
        }
        Pair(id) => {
            crate::pairing::start_pairing_outgoing(core, &id).await?;
            Ok(tr("配对流程结束", "Pairing finished"))
        }
        Respond(id, accept) => {
            if !core.pairing.respond_incoming(&id, accept)
                && !core.pairing.respond_outgoing(&id, accept)
            {
                return Err(AppError::Other(
                    tr("配对请求已失效", "Pairing request expired").into(),
                ));
            }
            Ok(if accept {
                tr(
                    "已确认，等待对方",
                    "Confirmed. Waiting for the other device…",
                )
            } else {
                tr("已拒绝", "Declined")
            })
        }
        Unpair(id) => {
            core.peers.remove(&id)?;
            if let Some(conn) = core.conn.get(&id) {
                conn.kill();
            }
            Ok(tr("已解除配对", "Device unpaired"))
        }
        Paste(id) => {
            let item = core.history.get(&id).ok_or(AppError::Cancelled)?;
            if item.is_pending() {
                crate::core::pull_pending(core, &id).await?;
                Ok(tr("已请求下载", "Download requested"))
            } else {
                crate::core::copy_history_item(&core, &id)?;
                Ok(tr("已复制", "Copied"))
            }
        }
        Resend(id) => {
            crate::core::resend_history_item(core, &id).await?;
            Ok(tr("已同步到在线设备", "Synced to online devices"))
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
                .ok_or_else(|| AppError::Other(tr("目录不存在", "Folder not found").into()))?;
            open::that_detached(path)?;
            Ok(tr("已打开文件夹", "Folder opened"))
        }
        Delete(id) => {
            let removed = core.history.remove(&id).ok_or(AppError::Cancelled)?;
            if removed.is_pending() {
                if let Some(item) = core.incoming_by_history(&id) {
                    core.drop_incoming(&item.transfer_id);
                }
            }
            core.clear_progress(&id);
            Ok(tr("已删除记录", "Entry deleted"))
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
    fn history_filters_match_preview_and_source_without_changing_download_state() {
        let mut row = Row {
            kind: RowKind::Path,
            id: "sample".into(),
            title: r"C:\Docs\报告.pdf".into(),
            detail: "Studio PC".into(),
            thumb: None,
            buttons: vec![],
        };
        assert_eq!(Filter::tabs().len(), 5);
        assert!(Filter::Text.includes(&row, "docs"));
        assert!(Filter::All.includes(&row, "studio"));
        assert!(!Filter::Files.includes(&row, ""));
        assert!(!row.kind.pending());
        row.kind = RowKind::Files { pending: true };
        assert!(Filter::Files.includes(&row, "报告"));
        assert!(!Filter::Text.includes(&row, "报告"));
        assert!(!Filter::All.includes(&row, "other"));
        assert!(row.kind.pending());
    }

    #[test]
    fn download_marker_is_only_shown_before_a_transfer_starts() {
        for kind in [
            RowKind::Files { pending: true },
            RowKind::Image { pending: true },
        ] {
            let mut row = Row {
                kind,
                id: "sample".into(),
                title: String::new(),
                detail: String::new(),
                thumb: None,
                buttons: vec![("Get & copy", Action::Paste("sample".into()))],
            };
            assert!(row.awaiting_download());
            row.buttons = vec![("Delete", Action::Delete(row.id.clone()))];
            assert!(!row.awaiting_download());
            row.kind = RowKind::Files { pending: false };
            row.buttons = vec![("Copy", Action::Paste(row.id.clone()))];
            assert!(!row.awaiting_download());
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
        assert!(rows[0].detail.starts_with(tr("离线", "Offline")));
        assert_eq!(rows[0].buttons[0].1, Action::Unpair("aaaa".into()));
    }
    #[test]
    fn connection_changes_color_without_reordering_devices() {
        let mut a = peer();
        a.name = "A".into();
        let mut b = a.clone();
        b.name = "B".into();
        b.device_id = "bbbb".into();
        let paired = [a, b];
        for (id, first_online) in [("aaaa", true), ("bbbb", false)] {
            let rows = device_rows(&paired, &[dev("cccc", 0)], &[id.into()], 1000);
            assert_eq!(
                rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
                ["aaaa", "bbbb", "cccc"]
            );
            assert!(
                matches!(rows[0].kind, RowKind::Device { online, .. } if online == first_online)
            );
            assert!(
                matches!(rows[1].kind, RowKind::Device { online, .. } if online != first_online)
            );
            assert!(matches!(rows[2].kind, RowKind::Device { online: true, .. }));
        }
    }

    #[test]
    fn device_icons_use_platform_metadata_and_keep_the_short_id() {
        for (platform, expected) in [
            ("Windows", DevicePlatform::Windows),
            ("macos", DevicePlatform::MacOS),
            ("linux", DevicePlatform::Linux),
            ("other", DevicePlatform::Other),
        ] {
            let mut device = peer();
            device.platform = platform.into();
            device.device_id = "12345678abcdef00".into();
            let rows = device_rows(&[device], &[], &[], 0);
            assert!(
                matches!(rows[0].kind, RowKind::Device { platform, .. } if platform == expected)
            );
            assert!(rows[0].detail.ends_with("12345678"));
        }
    }

    #[test]
    fn pin_actions_bind_the_original_request() {
        let row = prompt("id", "设备\n\0", "012345", true);
        assert_eq!(row.title, tr("核对 PIN  012345", "Check PIN  012345"));
        assert!(row.detail.starts_with("设备"));
        assert!(!row.title.contains(['\0', '\n']));
        assert_eq!(row.buttons[0].1, Action::Respond("id".into(), true));
        assert_eq!(row.buttons[1].1, Action::Respond("id".into(), false));
    }
}
