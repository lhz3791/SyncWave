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
        let w = c.measure(title) + 18;
        let a = Area(right - w, y, w, 32);
        if primary {
            c.round(a, 6, c.t.soft);
        }
        c.text(
            a,
            title,
            if primary { c.t.accent } else { c.t.muted },
            DT_CENTER,
        );
        self.hit(a, title, action);
        right - w - 8
    }

    fn editor(&mut self, x: i32, y: i32, right: i32) {
        let c = self.c;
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
        let right = SETTINGS_W - INSET;
        c.rect(Area(INSET, 0, right - INSET, 1), t.edge);
        let top = DEVICE_TOP + (DEVICE_SPACE - 28) / 2;
        if editing {
            self.editor(INSET, DEVICE_TOP + 8, right);
        } else if let Some(row) = devices.first().filter(|r| r.kind == RowKind::Pairing) {
            let mut end = right;
            for (name, action) in row.buttons.iter().rev() {
                end = self.button(
                    end,
                    DEVICE_TOP + 9,
                    name,
                    Intent::Run(action.clone()),
                    matches!(action, Action::Respond(_, true)),
                );
            }
            c.text(
                Area(INSET, DEVICE_TOP + 4, end - INSET, 22),
                &row.title,
                t.accent,
                0,
            );
            c.text(
                Area(INSET, DEVICE_TOP + 26, end - INSET, 20),
                crate::native::pin_hint(),
                t.muted,
                0,
            );
        } else {
            let local = Area(INSET, top, 28, 28);
            let online_color = t.accent;
            let offline_color = if t.dark { 0x808080 } else { 0xa0a0a0 };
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
                c.rect(Area(INSET + 33, top + 6, 1, 16), t.edge);
            }
            for (i, row) in devices.iter().enumerate() {
                let RowKind::Device { platform, online } = row.kind else {
                    continue;
                };
                let area = Area(INSET + 39 + i as i32 * 32, top, 28, 28);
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
        c.rect(Area(INSET, y, right - INSET, 1), t.edge);
        for (i, key) in Setting::ALL.into_iter().enumerate() {
            let top = y + 8 + 32 * (i / 2) as i32;
            let pitch = (SETTINGS_W - INSET) / 2;
            let left = INSET + pitch * (i % 2) as i32;
            let enabled = key.available();
            let on = key.get(cfg);
            let x = left + pitch - INSET - 4 - 34;
            let track = if enabled && on { t.accent } else { t.off };
            c.pill(Area(x, top + 7, 34, 18), track, Some((on, t.bg)));
            c.text(
                Area(left + 4, top, x - left - 8, 32),
                key.title(),
                if enabled { t.text } else { t.muted },
                0,
            );
            self.targets.push(Target {
                area: Area(left, top, pitch - INSET, 32),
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
        let divider = y + 80;
        let foot = divider + (bottom - divider - 32) / 2;
        c.rect(Area(INSET, divider, right - INSET, 1), t.edge);
        let start = INSET + 28;
        self.button(
            start,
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
        let end = right - 38;
        if status.is_empty() {
            let available = crate::update::available();
            let label = crate::native::VERSION;
            let w = c.measure(label) + 6;
            let x = end - w - if available { 12 } else { 0 };
            c.caption(Area(x, foot, w, 32), label);
            if available {
                c.pill(Area(end - 6, foot + 13, 6, 6), t.accent, None);
                self.hit(Area(x - 4, foot, end - x + 8, 32), label, Intent::Upgrade);
            }
        } else {
            c.text(
                Area(start + 10, foot, end - start - 10, 32),
                status,
                t.muted,
                DT_CENTER,
            );
        }
    }

    pub(super) fn history<'r>(
        &mut self,
        filter: Filter,
        has_query: bool,
        count: usize,
        rows: impl Iterator<Item = &'r Row>,
        thumbs: &mut HashMap<PathBuf, image::RgbaImage>,
    ) {
        let c = self.c;
        let t = c.t;
        let (left, right) = (INSET, HISTORY_W - INSET);
        c.pill(
            Area((HISTORY_W - 32) / 2, (DRAG_HEIGHT - 3) / 2, 32, 3),
            t.off,
            None,
        );
        let category = Filter::tabs()
            .into_iter()
            .find(|(kind, _)| *kind == filter)
            .unwrap()
            .1;
        let select = right - c.measure(category) - 34;
        c.icon(ICON_CENTER - 10, 18, Icon::Search, t.muted);
        self.field = Some(Area(TITLE_X, 17, select - TITLE_X - 36, 22));
        if has_query {
            c.icon(select - 28, 18, Icon::Close, t.muted);
            self.hit(
                Area(select - 34, 12, 32, 32),
                tr("清空搜索", "Clear search"),
                Intent::Clear,
            );
        }
        c.text(
            Area(select, 12, right - select - 26, 32),
            category,
            t.muted,
            DT_RIGHT,
        );
        c.icon(HISTORY_W - ICON_CENTER - 10, 18, Icon::Chevron, t.muted);
        self.hit(
            Area(select, 12, right - select, 32),
            category,
            Intent::ChooseFilter,
        );
        c.rect(Area(left, HEADER_H - 1, right - left, 1), t.edge);
        if count == 0 {
            let hint = if !has_query && filter == Filter::All {
                tr("复制后，内容会显示在这里", "Copied items will appear here")
            } else {
                tr("没有符合条件的记录", "No matching items")
            };
            c.text(
                Area(left, HISTORY_TOP + 15, right - left, 40),
                hint,
                t.muted,
                DT_CENTER,
            );
        }
        for (i, row) in rows.enumerate() {
            let y = HISTORY_TOP + i as i32 * ROW_H;
            if let Some(path) = &row.thumb {
                if !thumbs.contains_key(path) {
                    if let Ok(img) = image::open(path) {
                        thumbs.insert(path.clone(), thumbnail(img, 20));
                    }
                }
            }
            let (body, more) = draw_row(c, row, y, thumbs, false);
            self.hit(
                more,
                tr("更多操作", "More actions"),
                Intent::More(row.id.clone()),
            );
            if let Some((title, action @ Action::Paste(_))) = row.buttons.first() {
                self.hit(
                    body,
                    &format!("{title}: {}", row.title),
                    Intent::Run(action.clone()),
                );
            }
        }
    }
}

// Redrawing a hover uses only cached thumbnails and masks. The trailing
// action owns a separate hit area, but shares the background of the row.
pub(super) fn draw_row(
    c: &Canvas,
    row: &Row,
    y: i32,
    thumbs: &HashMap<PathBuf, image::RgbaImage>,
    active: bool,
) -> (Area, Area) {
    let t = c.t;
    let left = ICON_CENTER - 10;
    let bounds = Area(ROW_INSET, y, HISTORY_W - 2 * ROW_INSET, ROW_H);
    let more = Area(HISTORY_W - ICON_CENTER - 16, y + (ROW_H - 32) / 2, 32, 32);
    let body = Area(bounds.0, y, more.0 - bounds.0, ROW_H);
    let bg = if active { t.soft } else { t.bg };
    c.rect(bounds, t.bg);
    if active {
        c.round(bounds, 8, bg);
        c.more(more);
    } else if row.awaiting_download() {
        c.symbol(more, crate::native::PENDING_ICON, t.muted);
    }
    let icon_y = y + (ROW_H - 20) / 2;
    if let Some(image) = row.thumb.as_ref().and_then(|p| thumbs.get(p)) {
        c.image(Area(left, icon_y, 20, 20), image, bg);
    } else {
        let glyph = match row.kind {
            RowKind::Text => Icon::Text,
            RowKind::Link => Icon::Link,
            RowKind::Path => Icon::Folder,
            RowKind::Image { .. } => Icon::Image,
            _ => Icon::File,
        };
        c.icon_on(left, icon_y, glyph, t.muted, bg);
    }
    let flags = if matches!(row.kind, RowKind::Path) {
        DT_PATH_ELLIPSIS
    } else {
        0
    };
    c.text(
        Area(TITLE_X, y, more.0 - TITLE_X - 8, ROW_H),
        &row.title,
        t.text,
        flags,
    );
    (body, more)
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
            if height == Page::History.height() {
                assert!(y >= DRAG_HEIGHT, "control overlaps the window drag area");
            }
            for &Area(a, b, c, d) in &areas[..i] {
                assert!(x + w <= a || a + c <= x || y + h <= b || b + d <= y);
            }
        }
    }

    #[test]
    fn scrollbar_drag_reaches_both_ends_at_each_scale() {
        for dpi in [96, 120, 144, 192] {
            MENU_DPI.set(dpi);
            for (track, visible, total) in [(176, 5, 7), (176, 5, 50), (42, 7, 10)] {
                for top in 0..=total - visible {
                    let thumb = Thumb::new(track, visible, total, top);
                    assert!(thumb.start >= 0 && thumb.start + thumb.length <= track);
                    assert_eq!(thumb.row(px(thumb.start)), top);
                    assert_eq!(thumb.row(-10), 0);
                    assert_eq!(thumb.row(px(track) + 10), total - visible);
                }
            }
        }
        MENU_DPI.set(96);
    }

    #[test]
    fn native_panel_targets_fit_and_do_not_overlap() {
        for dpi in [96, 120, 144, 192] {
            MENU_DPI.set(dpi);
            check_layout_at_current_dpi();
        }
        MENU_DPI.set(96);
    }

    fn check_layout_at_current_dpi() {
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
        // Check the actual GDI font, including Windows' per-monitor scaling.
        unsafe {
            let mut metrics: NONCLIENTMETRICSW = zeroed();
            metrics.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
            assert_ne!(
                SystemParametersInfoForDpi(
                    SPI_GETNONCLIENTMETRICS,
                    metrics.cbSize,
                    (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                    0,
                    MENU_DPI.get() as u32,
                ),
                0
            );
            let mut actual: LOGFONTW = zeroed();
            let len = size_of::<LOGFONTW>() as i32;
            assert_eq!(
                GetObjectW(canvas.font, len, (&mut actual as *mut LOGFONTW).cast()),
                len
            );
            let expected = metrics.lfMessageFont;
            let face = |f: &LOGFONTW| {
                let name = f.lfFaceName.split(|c| *c == 0).next().unwrap();
                String::from_utf16_lossy(name)
            };
            assert_eq!(face(&actual), face(&expected));
            assert_eq!(actual.lfHeight.abs(), expected.lfHeight.abs().max(px(14)));
            assert_eq!(actual.lfWeight, expected.lfWeight);
            assert_eq!(actual.lfQuality, expected.lfQuality);
        }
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
                if matches!(button.action, Intent::Run(Action::Respond(..))) {
                    assert!(canvas.measure(&button.title) + 10 <= button.area.2);
                }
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
        // visible row. Local and pending entries share the same primary target.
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
        );
        assert!(view.field.is_some());
        assert_eq!(rows.len(), 5);
        assert_eq!(view.field.unwrap().0, TITLE_X);
        assert_eq!(
            HISTORY_BASE + ROW_H * rows.len() as i32,
            Page::History.height()
        );
        for row in &rows {
            let body = view
                .targets
                .iter()
                .find(|t| t.action == Intent::Run(Action::Paste(row.id.clone())))
                .unwrap();
            let more = view
                .targets
                .iter()
                .find(|t| t.action == Intent::More(row.id.clone()))
                .unwrap();
            assert_eq!(body.area.0 + body.area.2, more.area.0);
            assert_eq!(body.area.3, ROW_H);
            assert_eq!(more.area.0 + more.area.2 / 2, HISTORY_W - ICON_CENTER);
            assert!(body.title.starts_with(row.buttons[0].0));
        }
        assert_eq!(view.targets.len(), 2 + 2 * rows.len());
        check_targets(&view, HISTORY_BASE + ROW_H * rows.len() as i32);
        unsafe {
            draw::detach(hwnd);
            DestroyWindow(hwnd);
        }
    }
}
