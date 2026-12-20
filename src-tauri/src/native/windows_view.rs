//! Layout for the Windows panels. Each interactive surface has a corresponding
//! native button; the bounds below are also the keyboard and mouse targets.
use super::*;
use crate::config::Settings;

pub(super) struct View<'a> {
    pub c: &'a Canvas,
    pub targets: Vec<Target>,
    pub field: Option<Area>,
}

impl View<'_> {
    fn hit(&mut self, area: Area, title: &str, action: Intent) {
        self.targets.push(Target {
            area,
            title: title.to_owned(),
            action,
            enabled: true,
        });
    }

    fn button(&mut self, right: i32, y: i32, title: &str, action: Intent, primary: bool) -> i32 {
        let c = self.c;
        let w = c.measure(title, c.small) + 26;
        let a = Area(right - w, y, w, 32);
        let (bg, edge, fg) = if primary {
            (c.t.soft, c.t.soft, c.t.accent)
        } else {
            (c.t.bg, c.t.edge, c.t.text)
        };
        c.round(a, 8, bg, edge);
        c.text(a, title, c.small, fg, DT_CENTER);
        self.hit(a, title, action);
        right - w - 8
    }

    fn link(&mut self, right: i32, y: i32, text: &str, intent: Intent) -> i32 {
        let c = self.c;
        let width = c.measure(text, c.body) + 12;
        let a = Area(right - width, y, width, 32);
        c.text(a, text, c.body, c.t.accent, DT_CENTER);
        self.hit(a, text, intent);
        right - width - 8
    }

    fn editor(&mut self, x: i32, y: i32, right: i32) {
        let c = self.c;
        c.round(Area(x, y, right - 74 - x, 34), 8, c.t.card, c.t.accent);
        self.field = Some(Area(x + 8, y + 7, right - 90 - x, 22));
        c.icon(right - 62, y + 7, Icon::Check, c.t.accent);
        c.icon(right - 26, y + 7, Icon::Close, c.t.muted);
        self.hit(
            Area(right - 68, y, 32, 34),
            tr("保存", "Save"),
            Intent::Save,
        );
        self.hit(
            Area(right - 32, y, 32, 34),
            tr("取消", "Cancel"),
            Intent::Cancel,
        );
    }

    pub(super) fn settings(
        &mut self,
        cfg: &Settings,
        editing: Option<Field>,
        devices: &[Row],
        status: &str,
        bottom: i32,
    ) {
        let c = self.c;
        let t = c.t;
        let right = SETTINGS_W - 22;
        let (state, bg, fg) = if cfg.sync_enabled {
            (tr("同步已开启", "Sync on"), t.soft, t.accent)
        } else {
            (tr("同步已暂停", "Sync paused"), t.edge, t.muted)
        };
        let badge_w = c.measure(state, c.small) + 38;
        let badge_x = right - badge_w;
        c.round(Area(badge_x, 31, badge_w, 29), 15, bg, bg);
        c.round(Area(badge_x + 11, 42, 7, 7), 4, fg, fg);
        c.text(
            Area(badge_x + 24, 31, badge_w - 30, 29),
            state,
            c.small,
            fg,
            0,
        );
        if editing == Some(Field::Name) {
            self.editor(82, 16, badge_x - 12);
        } else {
            let w = c.measure(&cfg.device_name, c.title).min(badge_x - 124) + 2;
            c.text(Area(84, 18, w, 30), &cfg.device_name, c.title, t.text, 0);
            c.icon(88 + w, 24, Icon::Edit, t.muted);
            self.hit(
                Area(80, 15, w + 34, 36),
                tr("修改设备名称", "Rename this device"),
                Intent::Edit(Field::Name),
            );
        }
        c.text(
            Area(85, 49, badge_x - 90, 21),
            tr("这台设备  ·  Windows", "This device  ·  Windows"),
            c.small,
            t.muted,
            0,
        );
        let find = tr("查找设备", "Find devices");
        let find_x = right - c.measure(find, c.body) - 32;
        c.text(
            Area(24, 82, find_x - 34, 32),
            tr("设备与配对", "Devices & pairing"),
            c.label,
            t.text,
            0,
        );
        c.icon(find_x + 4, 88, Icon::Sync, t.accent);
        c.text(
            Area(find_x + 27, 82, right - find_x - 26, 32),
            find,
            c.body,
            t.accent,
            0,
        );
        self.hit(
            Area(find_x, 82, right - find_x, 32),
            find,
            Intent::Run(Action::Discover),
        );

        let rows = devices.len().max(1) as i32;
        c.card(Area(22, DEVICE_TOP, right - 22, rows * ROW_H));
        for i in 0..rows {
            let y = DEVICE_TOP + i * ROW_H;
            if i > 0 {
                c.rect(Area(38, y, right - 54, 1), t.edge);
            }
            c.round(Area(38, y + 15, 40, 40), 11, t.soft, t.soft);
            c.icon(48, y + 25, Icon::Device, t.accent);
            if let Some(row) = devices.get(i as usize) {
                let mut end = right - 16;
                for (name, action) in row.buttons.iter().rev() {
                    end = self.button(
                        end,
                        y + 19,
                        name,
                        Intent::Run(action.clone()),
                        matches!(action, Action::Pair(_) | Action::Respond(_, true)),
                    );
                }
                let pin = matches!(row.buttons.first(), Some((_, Action::Respond(..))));
                c.text(
                    Area(90, y + 12, end - 94, 23),
                    &row.title,
                    c.bold,
                    if pin { t.accent } else { t.text },
                    0,
                );
                c.text(
                    Area(90, y + 36, end - 94, 21),
                    if pin {
                        tr("仅当两端 PIN 一致时确认", "Confirm only if both PINs match")
                    } else {
                        &row.detail
                    },
                    c.small,
                    t.muted,
                    0,
                );
            } else {
                c.text(
                    Area(90, y + 12, 400, 23),
                    tr("尚未发现设备", "No devices found"),
                    c.bold,
                    t.text,
                    0,
                );
                c.text(
                    Area(90, y + 36, 400, 21),
                    tr(
                        "在另一台设备上打开同频，然后查找设备",
                        "Open SyncWave on another computer, then search again.",
                    ),
                    c.small,
                    t.muted,
                    0,
                );
            }
        }

        let y = DEVICE_TOP + rows * ROW_H;
        c.text(
            Area(24, y + 16, 480, 26),
            tr("同步与偏好", "Sync & preferences"),
            c.label,
            t.text,
            0,
        );
        c.card(Area(22, y + 48, 492, 104));
        c.rect(Area(268, y + 49, 1, 102), t.edge);
        c.rect(Area(23, y + 100, 490, 1), t.edge);
        for (i, key) in Setting::ALL.into_iter().enumerate() {
            let x = 22 + 246 * (i % 2) as i32;
            let top = y + 48 + 52 * (i / 2) as i32;
            let enabled = key.available();
            let glyph = match key {
                Setting::Sync => Icon::Sync,
                Setting::Notify => Icon::Bell,
                Setting::Autostart => Icon::Power,
                Setting::Tailscale => Icon::Network,
            };
            c.icon(
                x + 15,
                top + 16,
                glyph,
                if enabled { t.accent } else { t.off },
            );
            c.text(
                Area(x + 41, top, 143, 52),
                key.title(),
                c.body,
                if enabled { t.text } else { t.muted },
                0,
            );
            let on = key.get(cfg);
            let color = if on && enabled { t.switch_on } else { t.off };
            c.round(Area(x + 186, top + 14, 44, 24), 12, color, color);
            c.round(
                Area(x + if on { 208 } else { 188 }, top + 16, 20, 20),
                10,
                0xffffff,
                0xffffff,
            );
            self.targets.push(Target {
                area: Area(x + 4, top + 4, 238, 44),
                title: format!(
                    "{}: {}",
                    key.title(),
                    if on {
                        tr("开", "On")
                    } else {
                        tr("关", "Off")
                    }
                ),
                action: Intent::Toggle(key),
                enabled,
            });
        }
        c.text(
            Area(24, y + 168, 480, 26),
            tr("文件接收", "Downloads"),
            c.label,
            t.text,
            0,
        );
        c.card(Area(22, y + 200, 492, 128));
        c.rect(Area(38, y + 264, 460, 1), t.edge);
        c.icon(38, y + 222, Icon::Folder, t.accent);
        let end = self.button(
            right - 16,
            y + 216,
            tr("打开目录", "Open folder"),
            Intent::Run(Action::ReceiveDir),
            false,
        );
        c.text(
            Area(70, y + 211, end - 78, 22),
            tr("接收目录", "Download folder"),
            c.body,
            t.text,
            0,
        );
        c.text(
            Area(70, y + 234, end - 78, 20),
            &cfg.receive_dir,
            c.small,
            t.muted,
            DT_PATH_ELLIPSIS,
        );
        c.icon(38, y + 286, Icon::Drive, t.accent);
        c.text(
            Area(70, y + 275, 220, 22),
            tr("容量上限", "Storage limit"),
            c.body,
            t.text,
            0,
        );
        let limit_x = if editing == Some(Field::Limit) {
            self.editor(320, y + 279, 498);
            320
        } else {
            let value = format!("{} GB", cfg.receive_limit_gb);
            let x = 470 - c.measure(&value, c.bold) - 4;
            c.text(
                Area(x, y + 280, 470 - x, 32),
                &value,
                c.bold,
                t.accent,
                DT_RIGHT,
            );
            c.icon(478, y + 286, Icon::Edit, t.muted);
            self.hit(
                Area(x - 6, y + 278, 506 - x, 36),
                tr("修改接收目录上限（GB）", "Edit storage limit (GB)"),
                Intent::Edit(Field::Limit),
            );
            x
        };
        c.text(
            Area(70, y + 298, limit_x - 85, 20),
            tr(
                "达到上限后暂停下载，不删除已有文件",
                "At the limit, downloads stop. Files stay.",
            ),
            c.small,
            t.muted,
            0,
        );
        let foot = bottom - 48;
        let end = self.link(
            right,
            foot,
            tr("检查更新", "Check for updates"),
            Intent::Update,
        );
        let end = self.link(
            end,
            foot,
            crate::native::language_button(),
            Intent::Run(Action::SwitchLanguage),
        );
        let note = if status.is_empty() {
            concat!("SyncWave  ·  v", env!("CARGO_PKG_VERSION"))
        } else {
            status
        };
        c.text(Area(22, foot, end - 24, 32), note, c.small, t.muted, 0);
    }

    pub(super) fn history<'r>(
        &mut self,
        filter: Filter,
        has_query: bool,
        count: usize,
        rows: impl Iterator<Item = &'r Row>,
        thumbs: &mut HashMap<PathBuf, image::RgbaImage>,
        status: &str,
    ) {
        let c = self.c;
        let t = c.t;
        // Same 22px margin and card style as Settings. `right` is the card edge.
        let (left, right) = (22, HISTORY_W - 22);
        let heading = crate::native::history_heading();
        let search = (left + 66 + c.measure(heading, c.title)).min(right - 230);
        c.text(
            Area(left + 52, 22, search - left - 60, 40),
            heading,
            c.title,
            t.text,
            0,
        );
        c.card(Area(search, 22, right - search, 40));
        c.icon(search + 12, 32, Icon::Search, t.muted);
        self.field = Some(Area(search + 37, 32, right - search - 78, 22));
        if has_query {
            c.icon(right - 33, 32, Icon::Close, t.muted);
            self.hit(
                Area(right - 39, 26, 32, 32),
                tr("清空搜索", "Clear search"),
                Intent::Clear,
            );
        }
        let mut x = left;
        for (tab, title) in Filter::tabs() {
            let w = c.measure(title, c.bold) + 26;
            let a = Area(x, 72, w, 30);
            if tab == filter {
                c.round(a, 9, t.soft, t.soft);
            }
            c.text(
                a,
                title,
                if tab == filter { c.bold } else { c.body },
                if tab == filter { t.accent } else { t.muted },
                DT_CENTER,
            );
            self.hit(a, title, Intent::Filter(tab));
            x += w + 4;
        }
        let label = if status.is_empty() {
            tr_format!("{count} 条记录", "Items: {count}")
        } else {
            status.to_owned()
        };
        c.text(
            Area(x, 72, right - x, 30),
            &label,
            c.small,
            t.muted,
            DT_RIGHT,
        );
        if count == 0 {
            let hint = if !has_query && filter == Filter::All {
                tr("复制后，内容会显示在这里", "Copied items will appear here")
            } else {
                tr("没有符合条件的记录", "No matching items")
            };
            c.text(
                Area(left, HISTORY_TOP + 15, right - left, 40),
                hint,
                c.body,
                t.muted,
                DT_CENTER,
            );
        }
        for (i, row) in rows.enumerate() {
            let y = HISTORY_TOP + i as i32 * ROW_H;
            c.card(Area(left, y, right - left, 63));
            let tile = Area(left + 13, y + 13, 36, 36);
            let image = row.thumb.as_ref().and_then(|p| {
                if !thumbs.contains_key(p) {
                    thumbs.insert(p.clone(), thumbnail(image::open(p).ok()?, 36));
                }
                thumbs.get(p)
            });
            if let Some(img) = image {
                c.image(tile, img, t.card);
            } else {
                let glyph = match row.kind {
                    RowKind::Text => Icon::Text,
                    RowKind::Link => Icon::Link,
                    RowKind::Path => Icon::Folder,
                    RowKind::Image { .. } => Icon::Image,
                    _ => Icon::File,
                };
                let (background, ink) = t.tile(&glyph);
                c.round(tile, 10, background, background);
                c.icon(left + 21, y + 21, glyph, ink);
            }
            c.icon(right - 33, y + 21, Icon::More, t.muted);
            self.hit(
                Area(right - 40, y + 14, 34, 34),
                tr("更多操作", "More actions"),
                Intent::More(row.id.clone()),
            );
            let mut end = right - 47;
            if let Some((title, action @ Action::Paste(_))) = row.buttons.first() {
                if row.kind.pending() {
                    end = self.button(end, y + 15, title, Intent::Run(action.clone()), true);
                } else {
                    c.icon(right - 66, y + 21, Icon::Copy, t.muted);
                    self.hit(
                        Area(left + 3, y + 3, right - left - 47, 57),
                        &format!("{title}: {}", row.title),
                        Intent::Run(action.clone()),
                    );
                    end = right - 75;
                }
            }
            let flags = if matches!(row.kind, RowKind::Link | RowKind::Path) {
                DT_PATH_ELLIPSIS
            } else {
                0
            };
            c.text(
                Area(left + 61, y + 9, end - left - 64, 23),
                &row.title,
                c.body,
                t.text,
                flags,
            );
            c.text(
                Area(left + 61, y + 32, end - left - 64, 21),
                &row.detail,
                c.small,
                t.muted,
                0,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_settings_targets_fit_and_do_not_overlap() {
        // A hidden system control gives us the actual Win32 font metrics. No
        // application instance, tray, clipboard or network activity is needed.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        let height = SETTINGS_H + ROW_H;
        let canvas = unsafe { Canvas::new(hwnd, SETTINGS_W, height) }.unwrap();
        let cfg = Settings {
            device_name: "W".repeat(32),
            receive_dir: r"C:\Demo\Downloads".into(),
            receive_limit_gb: u32::MAX,
            ..Settings::default()
        };
        let devices = [Row {
            id: "example".into(),
            kind: RowKind::Device,
            title: "Check PIN  000000".into(),
            detail: String::new(),
            thumb: None,
            buttons: vec![
                ("Confirm", Action::Respond("example".into(), true)),
                ("Decline", Action::Respond("example".into(), false)),
            ],
        }];
        for editing in [None, Some(Field::Name), Some(Field::Limit)] {
            let mut view = View {
                c: &canvas,
                targets: vec![],
                field: None,
            };
            view.settings(&cfg, editing, &devices, "", height);
            assert_eq!(view.field.is_some(), editing.is_some());
            let areas: Vec<_> = view
                .targets
                .iter()
                .map(|t| t.area)
                .chain(view.field)
                .collect();
            for (i, &Area(x, y, w, h)) in areas.iter().enumerate() {
                assert!(
                    x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= SETTINGS_W && y + h <= height
                );
                for &Area(a, b, c, d) in &areas[..i] {
                    assert!(x + w <= a || a + c <= x || y + h <= b || b + d <= y);
                }
            }
            for button in &view.targets {
                let font = match button.action {
                    Intent::Run(Action::Respond(..)) => canvas.small,
                    Intent::Update | Intent::Run(Action::SwitchLanguage) => canvas.body,
                    _ => continue,
                };
                assert!(canvas.measure(&button.title, font) + 10 <= button.area.2);
            }
        }
        unsafe {
            draw::detach(hwnd);
            DestroyWindow(hwnd);
        }
    }
}
