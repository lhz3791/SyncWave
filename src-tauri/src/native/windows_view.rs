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
        if let Intent::Run(ref a) = action {
            if let Some(bytes) = settings_icon(a) {
                let area = Area(right - 28, y, 28, 28);
                c.symbol(area, bytes, if primary { c.t.accent } else { c.t.muted });
                self.hit(area, title, action);
                return right - 34;
            }
        }
        let w = c.measure(title, c.small) + 18;
        let a = Area(right - w, y, w, 32);
        if primary {
            c.round(a, 6, c.t.soft, c.t.soft);
        }
        c.text(
            a,
            title,
            c.small,
            if primary { c.t.accent } else { c.t.muted },
            DT_CENTER,
        );
        self.hit(a, title, action);
        right - w - 8
    }

    fn editor(&mut self, x: i32, y: i32, right: i32) {
        let c = self.c;
        c.round(Area(x, y, right - 74 - x, 34), 8, c.t.bg, c.t.accent);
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
        editing: bool,
        devices: &[Row],
        status: &str,
        bottom: i32,
    ) {
        let c = self.c;
        let t = c.t;
        let right = SETTINGS_W - 16;
        c.rect(Area(16, 0, right - 16, 1), t.edge);
        let top = DEVICE_TOP + 9;
        if editing {
            self.editor(16, DEVICE_TOP + 6, right);
        } else if let Some(row) = devices.first().filter(|r| r.kind == RowKind::Pairing) {
            let mut end = right;
            for (name, action) in row.buttons.iter().rev() {
                end = self.button(
                    end,
                    DEVICE_TOP + 7,
                    name,
                    Intent::Run(action.clone()),
                    matches!(action, Action::Respond(_, true)),
                );
            }
            c.text(
                Area(16, DEVICE_TOP + 2, end - 16, 22),
                &row.title,
                c.bold,
                t.accent,
                0,
            );
            c.text(
                Area(16, DEVICE_TOP + 24, end - 16, 20),
                crate::native::pin_hint(),
                c.small,
                t.muted,
                0,
            );
        } else {
            let local = Area(16, top, 28, 28);
            let online_color = if t.dark { 0x33dbb1 } else { 0x00977d };
            let offline_color = if t.dark { 0x777d83 } else { 0x93989d };
            c.symbol(
                local,
                crate::commands::DevicePlatform::Windows.symbol(),
                online_color,
            );
            self.hit(
                local,
                &crate::native::local_tip(&cfg.device_name),
                Intent::Rename,
            );
            if !devices.is_empty() {
                c.rect(Area(49, top + 6, 1, 16), t.edge);
            }
            for (i, row) in devices.iter().enumerate() {
                let RowKind::Device { platform, online } = row.kind else {
                    continue;
                };
                let area = Area(55 + i as i32 * 32, top, 28, 28);
                c.symbol(
                    area,
                    platform.symbol(),
                    if online { online_color } else { offline_color },
                );
                self.hit(
                    area,
                    &format!("{}\n{}", row.title, row.detail),
                    Intent::More(row.id.clone()),
                );
            }
            self.button(
                right,
                top,
                tr("查找设备", "Find devices"),
                Intent::Run(Action::Discover),
                true,
            );
        }
        let y = DEVICE_TOP + DEVICE_SPACE;
        c.rect(Area(16, y, right - 16, 1), t.edge);
        for (i, key) in Setting::ALL.into_iter().enumerate() {
            let top = y + 4 + 26 * (i / 2) as i32;
            let pitch = (SETTINGS_W - 16) / 2;
            let left = 16 + pitch * (i % 2) as i32;
            let enabled = key.available();
            let on = key.get(cfg);
            let x = left + pitch - 50;
            let track = if enabled && on { t.switch_on } else { t.off };
            c.round(Area(x, top + 4, 34, 18), 9, track, track);
            let knob = if enabled { 0xffffff } else { t.bg };
            c.round(
                Area(x + if on { 18 } else { 2 }, top + 6, 14, 14),
                7,
                knob,
                knob,
            );
            c.text(
                Area(left, top, pitch - 54, 26),
                key.title(),
                c.small,
                if enabled { t.text } else { t.muted },
                0,
            );
            self.targets.push(Target {
                area: Area(left - 4, top, pitch - 8, 26),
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
        let foot = bottom - 40;
        c.rect(Area(16, foot - 5, right - 16, 1), t.edge);
        if !status.is_empty() {
            c.text(Area(16, foot, right - 16, 32), status, c.small, t.muted, 0);
        } else {
            self.button(
                42,
                foot + 2,
                &crate::native::folder_tip(&cfg.receive_dir),
                Intent::Run(Action::ReceiveDir),
                false,
            );
            c.icon(right - 24, foot + 6, Icon::Power, t.muted);
            self.hit(
                Area(right - 28, foot + 2, 28, 28),
                tr("退出", "Quit"),
                Intent::Quit,
            );
            let right = right - 38;
            let available = crate::update::available();
            let label = crate::native::VERSION;
            let w = c.measure(label, c.small) + 6;
            let x = right - w - if available { 12 } else { 0 };
            c.text(Area(x, foot, w, 32), label, c.small, t.muted, DT_RIGHT);
            if available {
                c.round(Area(right - 6, foot + 13, 6, 6), 3, 0x20bf64, 0x20bf64);
                self.hit(Area(x - 4, foot, right - x + 8, 32), label, Intent::Upgrade);
            }
        }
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
        let (left, right) = (16, HISTORY_W - 16);
        let category = Filter::tabs()
            .into_iter()
            .find(|(kind, _)| *kind == filter)
            .unwrap()
            .1;
        let select = right - c.measure(category, c.body) - 28;
        c.icon(left, 13, Icon::Search, t.muted);
        self.field = Some(Area(left + 26, 13, select - left - 62, 22));
        if has_query {
            c.icon(select - 28, 13, Icon::Close, t.muted);
            self.hit(
                Area(select - 34, 7, 32, 32),
                tr("清空搜索", "Clear search"),
                Intent::Clear,
            );
        }
        c.text(
            Area(select, 7, right - select - 22, 32),
            category,
            c.body,
            t.muted,
            DT_RIGHT,
        );
        c.icon(right - 20, 13, Icon::Chevron, t.muted);
        self.hit(
            Area(select, 7, right - select, 32),
            category,
            Intent::ChooseFilter,
        );
        c.rect(Area(0, HISTORY_TOP - 2, HISTORY_W, 1), t.edge);
        let mut bottom = HISTORY_TOP;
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
            bottom = y + ROW_H;
            let tile = Area(left, y + 8, 20, 20);
            let image = row.thumb.as_ref().and_then(|p| {
                if !thumbs.contains_key(p) {
                    thumbs.insert(p.clone(), thumbnail(image::open(p).ok()?, 20));
                }
                thumbs.get(p)
            });
            if let Some(img) = image {
                c.image(tile, img, t.bg);
            } else {
                let glyph = match row.kind {
                    RowKind::Text => Icon::Text,
                    RowKind::Link => Icon::Link,
                    RowKind::Path => Icon::Folder,
                    RowKind::Image { .. } => Icon::Image,
                    _ => Icon::File,
                };
                c.icon(left, y + 8, glyph, t.muted);
            }
            c.icon(right - 24, y + 8, Icon::More, t.muted);
            self.hit(
                Area(right - 30, y + 2, 30, 32),
                tr("更多操作", "More actions"),
                Intent::More(row.id.clone()),
            );
            let mut end = right - 32;
            if let Some((title, action @ Action::Paste(_))) = row.buttons.first() {
                if row.kind.pending() {
                    end = self.button(end, y + 2, title, Intent::Run(action.clone()), true);
                } else {
                    self.hit(
                        Area(left - 4, y + 3, right - left - 34, ROW_H - 6),
                        &format!("{title}: {}", row.title),
                        Intent::Run(action.clone()),
                    );
                }
            }
            let flags = if matches!(row.kind, RowKind::Link | RowKind::Path) {
                DT_PATH_ELLIPSIS
            } else {
                0
            };
            c.text(
                Area(left + 28, y, end - left - 32, ROW_H),
                &row.title,
                c.body,
                t.text,
                flags,
            );
        }
        if !status.is_empty() {
            c.text(
                Area(left, bottom, right - left, 24),
                status,
                c.small,
                t.muted,
                DT_CENTER,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_targets(view: &View<'_>, height: i32) {
        let width = if height == Page::Settings.height() {
            SETTINGS_W
        } else {
            PANEL_W
        };
        let areas: Vec<_> = view
            .targets
            .iter()
            .map(|t| t.area)
            .chain(view.field)
            .collect();
        for (i, &Area(x, y, w, h)) in areas.iter().enumerate() {
            assert!(x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= width && y + h <= height);
            for &Area(a, b, c, d) in &areas[..i] {
                assert!(x + w <= a || a + c <= x || y + h <= b || b + d <= y);
            }
        }
    }

    #[test]
    fn native_panel_targets_fit_and_do_not_overlap() {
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
        let height = Page::Settings.height();
        let canvas = unsafe { Canvas::new(hwnd, PANEL_W, Page::History.height()) }.unwrap();
        let cfg = Settings {
            device_name: "W".repeat(32),
            receive_dir: r"C:\Demo\Downloads".into(),
            ..Settings::default()
        };
        let devices = [Row {
            id: "example".into(),
            kind: RowKind::Pairing,
            title: "Check PIN  000000".into(),
            detail: String::new(),
            thumb: None,
            buttons: vec![
                ("Confirm", Action::Respond("example".into(), true)),
                ("Decline", Action::Respond("example".into(), false)),
            ],
        }];
        for editing in [false, true] {
            let mut view = View {
                c: &canvas,
                targets: vec![],
                field: None,
            };
            view.settings(&cfg, editing, &devices, "", height);
            assert_eq!(view.field.is_some(), editing);
            check_targets(&view, height);
            let cells: Vec<_> = view
                .targets
                .iter()
                .filter(|t| matches!(t.action, Intent::Toggle(_)))
                .map(|t| t.area)
                .collect();
            assert_eq!(cells.len(), 4);
            assert_eq!((cells[0].0, cells[1].0), (cells[2].0, cells[3].0));
            assert_eq!((cells[0].1, cells[2].1), (cells[1].1, cells[3].1));
            let folder = view
                .targets
                .iter()
                .find(|t| t.action == Intent::Run(Action::ReceiveDir))
                .unwrap();
            assert!(folder.title.contains(&cfg.receive_dir));
            assert!(view.targets.iter().any(|t| t.action == Intent::Quit));
            for button in &view.targets {
                let font = match button.action {
                    Intent::Run(Action::Respond(..)) => canvas.small,
                    _ => continue,
                };
                assert!(canvas.measure(&button.title, font) + 10 <= button.area.2);
            }
        }
        let peers: Vec<Row> = (0..DEVICE_SLOTS)
            .map(|index| Row {
                id: index.to_string(),
                kind: RowKind::Device {
                    platform: crate::commands::DevicePlatform::Windows,
                    online: index % 2 == 0,
                },
                title: format!("Laptop {index}"),
                detail: "Windows".into(),
                thumb: None,
                buttons: vec![("Unpair", Action::Unpair(index.to_string()))],
            })
            .collect();
        let mut view = View {
            c: &canvas,
            targets: vec![],
            field: None,
        };
        view.settings(&cfg, false, &peers, "", height);
        check_targets(&view, height);
        let icons: Vec<_> = view
            .targets
            .iter()
            .filter(|t| matches!(t.action, Intent::More(_)))
            .collect();
        assert_eq!(icons.len(), DEVICE_SLOTS);
        for (i, icon) in icons.iter().enumerate() {
            assert_eq!(icon.area.1, icons[0].area.1);
            assert!(icon.title.starts_with(&peers[i].title));
        }
        assert!(!view
            .targets
            .iter()
            .any(|t| matches!(t.action, Intent::Run(Action::Unpair(_)))));
        // Include the clear button, both kinds of row actions and the last
        // visible row. A pending download must never share the copy target.
        let rows: Vec<_> = (0..(Page::History.height() - HISTORY_BASE) / ROW_H)
            .map(|i| {
                let id = i.to_string();
                let pending = i % 2 == 0;
                Row {
                    kind: RowKind::Files { pending },
                    title: "Long filename ".repeat(12),
                    detail: String::new(),
                    thumb: None,
                    buttons: vec![(
                        if pending { "Get & copy" } else { "Copy" },
                        Action::Paste(id.clone()),
                    )],
                    id,
                }
            })
            .collect();
        let mut view = View {
            c: &canvas,
            targets: vec![],
            field: None,
        };
        view.history(
            Filter::All,
            true,
            rows.len(),
            rows.iter(),
            &mut HashMap::new(),
            "",
        );
        assert!(view.field.is_some());
        assert_eq!(view.targets.len(), 2 + 2 * rows.len());
        check_targets(&view, HISTORY_BASE + ROW_H * rows.len() as i32);
        unsafe {
            draw::detach(hwnd);
            DestroyWindow(hwnd);
        }
    }
}
