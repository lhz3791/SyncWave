//! GTK 设置面板。展示和编辑分开，设备刷新时保留正在输入的内容。
use super::{button, class, icon, label, text, Action, Core, Page, Row, Setting};
use crate::i18n::tr;
use crate::{commands, native::Discovery};
use gtk::{
    gdk,
    gdk_pixbuf::Pixbuf,
    prelude::*,
    Align,
    Orientation::{Horizontal, Vertical},
};
use std::sync::Arc;

pub(super) struct Settings {
    name: Editor,
    limit: Editor,
    badge: gtk::Label,
    switches: Vec<(Setting, gtk::Switch)>,
    empty: gtk::Box,
    _discovery: Discovery,
}

fn icon_button(name: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::new();
    b.add(&icon(name, 16));
    b.set_tooltip_text(Some(tip));
    b.set_valign(Align::Center);
    class(&b, "flat");
    class(&b, "ds-icon-button");
    b
}

fn card() -> gtk::Box {
    let b = gtk::Box::new(Vertical, 0);
    class(&b, "ds-card");
    b
}

fn section(title: &str) -> (gtk::Box, gtk::Box) {
    let section = gtk::Box::new(Vertical, 8);
    let head = gtk::Box::new(Horizontal, 8);
    head.add(&text(title, "ds-heading"));
    section.add(&head);
    (section, head)
}

struct Editor {
    stack: gtk::Stack,
    display: gtk::Label,
}

impl Editor {
    fn new(core: &Arc<Core>, is_limit: bool) -> Self {
        let stack = gtk::Stack::new();
        stack.set_hhomogeneous(false);
        stack.set_halign(if is_limit { Align::End } else { Align::Start });
        let tip = if is_limit {
            tr("修改接收目录上限（GB）", "Edit download limit (GB)")
        } else {
            tr("修改设备名称", "Rename this device")
        };
        let read = gtk::Button::new();
        read.set_tooltip_text(Some(tip));
        class(&read, "flat");
        class(&read, "ds-edit");
        let content = gtk::Box::new(Horizontal, 8);
        let display = text("", if is_limit { "ds-value" } else { "ds-name" });
        display.set_hexpand(false);
        display.set_max_width_chars(if is_limit { 14 } else { 21 });
        content.add(&display);
        let pencil = icon("document-edit-symbolic", 14);
        class(&pencil, "ds-muted");
        content.add(&pencil);
        read.add(&content);
        stack.add_named(&read, "view");

        let edit = gtk::Box::new(Horizontal, 4);
        let entry = gtk::Entry::new();
        entry.set_width_chars(if is_limit { 7 } else { 20 });
        entry.set_valign(Align::Center);
        entry.set_tooltip_text(Some(tip));
        if is_limit {
            entry.set_input_purpose(gtk::InputPurpose::Digits);
        } else {
            entry.set_max_length(32);
        }
        edit.add(&entry);
        if is_limit {
            edit.add(&gtk::Label::new(Some("GB")));
        }
        let save = icon_button(
            "object-select-symbolic",
            tr("保存（Enter）", "Save (Enter)"),
        );
        class(&save, "ds-accent");
        let cancel = icon_button("window-close-symbolic", tr("取消（Esc）", "Cancel (Esc)"));
        edit.add(&save);
        edit.add(&cancel);
        stack.add_named(&edit, "edit");

        let parent = stack.downgrade();
        let input = entry.clone();
        let c = core.clone();
        read.connect_clicked(move |_| {
            let Some(stack) = parent.upgrade() else {
                return;
            };
            let s = c.config.get();
            input.set_text(&if is_limit {
                s.receive_limit_gb.to_string()
            } else {
                s.device_name
            });
            stack.set_visible_child_name("edit");
            input.grab_focus();
            input.select_region(0, -1);
        });
        let parent = stack.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(stack) = parent.upgrade() {
                stack.set_visible_child_name("view");
            }
        });
        let input = entry.clone();
        save.connect_clicked(move |_| input.emit_activate());
        let c = core.clone();
        let parent = stack.downgrade();
        entry.connect_activate(move |e| {
            let value = e.text().trim().to_owned();
            let s = c.config.get();
            let unchanged = if is_limit {
                value.parse().ok() == Some(s.receive_limit_gb)
            } else {
                value == s.device_name
            };
            if unchanged {
                if let Some(stack) = parent.upgrade() {
                    stack.set_visible_child_name("view");
                }
                return;
            }
            let action = if is_limit {
                Action::ReceiveLimit(value)
            } else {
                Action::Rename(value)
            };
            commands::perform(&c, Page::Settings, action);
        });
        Self { stack, display }
    }

    fn update(&self, value: &str) {
        if self.display.text() != value {
            self.display.set_text(value);
            self.stack.set_visible_child_name("view");
        }
    }

    fn cancel(&self) -> bool {
        if self.stack.visible_child_name().as_deref() != Some("edit") {
            return false;
        }
        self.stack.set_visible_child_name("view");
        true
    }
}

impl Settings {
    pub(super) fn new(
        core: &Arc<Core>,
        window: &gtk::Window,
        list: &gtk::Box,
        overlay: &gtk::Overlay,
    ) -> Self {
        class(window, "ds-settings");
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(640);
        scroll.set_min_content_height(320);
        window.set_default_size(536, -1);
        overlay.add(&scroll);
        let root = gtk::Box::new(Vertical, 18);
        root.set_margin(22);
        scroll.add(&root);
        let s = core.config.get();
        let top = gtk::Box::new(Horizontal, 12);
        let scale = window.scale_factor();
        let edge = 48 * scale;
        if let Some(logo) = Pixbuf::from_read(&include_bytes!("../../icons/128x128.png")[..])
            .ok()
            .and_then(|p| p.scale_simple(edge, edge, gtk::gdk_pixbuf::InterpType::Bilinear))
            .and_then(|p| p.create_surface(scale, None::<&gdk::Window>))
        {
            top.add(&gtk::Image::from_surface(Some(&logo)));
        }
        let identity = gtk::Box::new(Vertical, 0);
        identity.set_hexpand(true);
        let name = Editor::new(core, false);
        identity.add(&name.stack);
        let caption = text(
            tr("这台设备  ·  Linux", "This device  ·  Linux"),
            "ds-muted",
        );
        caption.set_margin_start(4);
        identity.add(&caption);
        top.add(&identity);
        let badge = gtk::Label::new(None);
        badge.set_valign(Align::Center);
        class(&badge, "ds-badge");
        top.add(&badge);
        root.add(&top);

        let (devices, head) = section(tr("设备与配对", "Devices & pairing"));
        let find = button(
            core,
            Page::Settings,
            tr("查找设备", "Find devices"),
            Action::Discover,
        );
        class(&find, "flat");
        class(&find, "ds-search");
        class(&find, "ds-accent");
        find.set_image(Some(&icon("view-refresh-symbolic", 15)));
        find.set_always_show_image(true);
        head.add(&find);
        let device_box = card();
        let empty = gtk::Box::new(Horizontal, 12);
        class(&empty, "ds-device");
        let network = icon("network-workgroup-symbolic", 20);
        class(&network, "ds-avatar");
        empty.add(&network);
        let hint = gtk::Box::new(Vertical, 3);
        hint.add(&text(tr("尚未发现设备", "No devices found"), "ds-title"));
        hint.add(&text(
            tr(
                "在另一台设备上打开同频，然后查找设备",
                "Open SyncWave on another computer, then search again.",
            ),
            "ds-muted",
        ));
        empty.add(&hint);
        empty.show_all();
        empty.set_no_show_all(true);
        device_box.add(&empty);
        list.set_spacing(0);
        device_box.add(list);
        devices.add(&device_box);
        root.add(&devices);

        let (options, _) = section(tr("同步与偏好", "Sync & preferences"));
        let grid = gtk::Grid::new();
        grid.set_column_homogeneous(true);
        class(&grid, "ds-card");
        let mut switches = vec![];
        for (i, key) in Setting::ALL.into_iter().enumerate() {
            let (symbol, hint) = match key {
                Setting::Sync => (
                    "view-refresh-symbolic",
                    tr(
                        "自动同步文本和图片，文件按需下载",
                        "Sync text and images automatically. Download files on demand.",
                    ),
                ),
                Setting::Notify => (
                    "preferences-system-notifications-symbolic",
                    tr(
                        "收到剪贴板内容时显示系统通知",
                        "Show a notification when clipboard content arrives",
                    ),
                ),
                Setting::Autostart => (
                    "system-shutdown-symbolic",
                    tr(
                        "登录后自动在托盘运行",
                        "Start in the system tray when you sign in",
                    ),
                ),
                Setting::Tailscale => (
                    "network-workgroup-symbolic",
                    tr(
                        "通过 Tailscale 查找其他网络上的设备",
                        "Find computers on other networks using Tailscale",
                    ),
                ),
            };
            let cell = gtk::Box::new(Horizontal, 10);
            class(&cell, "ds-option");
            if i % 2 == 1 {
                class(&cell, "ds-right");
            }
            if i >= 2 {
                class(&cell, "ds-bottom");
            }
            let img = icon(symbol, 16);
            class(&img, "ds-symbol");
            cell.add(&img);
            let title = gtk::Label::new(Some(key.title()));
            title.set_xalign(0.0);
            title.set_hexpand(true);
            cell.add(&title);
            let switch = gtk::Switch::new();
            switch.set_valign(Align::Center);
            switch.set_active(key.get(&s));
            title.set_mnemonic_widget(Some(&switch));
            let enabled = key.available();
            switch.set_sensitive(enabled);
            title.set_sensitive(enabled);
            if enabled {
                switch.set_tooltip_text(Some(hint));
            } else {
                cell.set_tooltip_text(Some(if key == Setting::Tailscale {
                    tr(
                        "未找到 Tailscale，请先安装后重新打开设置",
                        "Install Tailscale, then reopen Settings.",
                    )
                } else {
                    tr(
                        "多实例调试时无法修改开机启动",
                        "Login settings are unavailable in multi-instance mode.",
                    )
                }));
            }
            let c = core.clone();
            switch.connect_active_notify(move |b| {
                if b.is_active() != key.get(&c.config.get()) {
                    commands::perform(&c, Page::Settings, Action::Toggle(key, b.is_active()));
                }
            });
            cell.add(&switch);
            grid.attach(&cell, (i % 2) as i32, (i / 2) as i32, 1, 1);
            switches.push((key, switch));
        }
        options.add(&grid);
        root.add(&options);

        let (files, _) = section(tr("文件接收", "Downloads"));
        let storage = card();
        let folder = gtk::Box::new(Horizontal, 12);
        class(&folder, "ds-storage");
        let img = icon("folder-download-symbolic", 18);
        class(&img, "ds-symbol");
        folder.add(&img);
        let path = gtk::Box::new(Vertical, 3);
        path.add(&label(tr("接收目录", "Download folder")));
        let location = text(&s.receive_dir, "ds-muted");
        location.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        location.set_tooltip_text(Some(&s.receive_dir));
        location.set_selectable(true);
        path.add(&location);
        folder.add(&path);
        let open = button(
            core,
            Page::Settings,
            tr("打开目录", "Open folder"),
            Action::ReceiveDir,
        );
        class(&open, "ds-secondary");
        open.set_valign(Align::Center);
        folder.add(&open);
        storage.add(&folder);
        let quota = gtk::Box::new(Horizontal, 12);
        class(&quota, "ds-storage");
        class(&quota, "ds-bottom");
        let img = icon("drive-harddisk-symbolic", 18);
        class(&img, "ds-symbol");
        quota.add(&img);
        let info = gtk::Box::new(Vertical, 3);
        info.add(&label(tr("容量上限", "Storage limit")));
        info.add(&text(
            tr(
                "达到上限后暂停下载，不删除已有文件",
                "At the limit, downloads stop. Files stay.",
            ),
            "ds-muted",
        ));
        quota.add(&info);
        let limit = Editor::new(core, true);
        quota.add(&limit.stack);
        storage.add(&quota);
        files.add(&storage);
        root.add(&files);

        let about = gtk::Box::new(Horizontal, 10);
        about.add(&text(
            concat!("SyncWave  ·  v", env!("CARGO_PKG_VERSION")),
            "ds-muted",
        ));
        let language = button(
            core,
            Page::Settings,
            crate::native::language_button(),
            Action::SwitchLanguage,
        );
        class(&language, "flat");
        class(&language, "ds-accent");
        language.set_tooltip_text(Some(tr("切换到英文", "Switch to Simplified Chinese")));
        about.add(&language);
        let update = gtk::Button::with_label(tr("检查更新", "Check for updates"));
        class(&update, "flat");
        class(&update, "ds-accent");
        update.connect_clicked(|_| super::post(super::Event::CheckUpdate));
        about.add(&update);
        root.add(&about);

        Self {
            name,
            limit,
            badge,
            switches,
            empty,
            _discovery: Discovery::start(core),
        }
    }

    pub(super) fn escape(&self) -> bool {
        self.name.cancel() | self.limit.cancel()
    }

    pub(super) fn refresh(&self, core: &Core, empty: bool) {
        let s = core.config.get();
        self.name.update(&s.device_name);
        self.limit.update(&format!("{} GB", s.receive_limit_gb));
        self.empty.set_visible(empty);
        for (key, switch) in &self.switches {
            switch.set_active(key.get(&s));
        }
        if s.sync_enabled {
            self.badge.set_text(tr("●  同步已开启", "●  Sync on"));
            class(&self.badge, "ds-on");
        } else {
            self.badge.set_text(tr("同步已暂停", "Sync paused"));
            self.badge.style_context().remove_class("ds-on");
        }
    }

    pub(super) fn editing_limit(&self) -> bool {
        self.limit.stack.visible_child_name().as_deref() == Some("edit")
    }
}

pub(super) fn device(core: &Arc<Core>, row: &Row) -> gtk::Box {
    let line = gtk::Box::new(Horizontal, 12);
    class(&line, "ds-device");
    let prompt = matches!(row.buttons.first(), Some((_, Action::Respond(..))));
    let img = icon(
        if prompt {
            "dialog-password-symbolic"
        } else {
            "computer-symbolic"
        },
        20,
    );
    class(&img, "ds-avatar");
    line.add(&img);
    let content = gtk::Box::new(Vertical, 3);
    let title = text(&row.title, if prompt { "ds-pin" } else { "ds-title" });
    title.set_tooltip_text(Some(&row.title));
    content.add(&title);
    let detail = text(&row.detail, "ds-muted");
    detail.set_tooltip_text(Some(&row.detail));
    content.add(&detail);
    line.add(&content);
    for (title, action) in &row.buttons {
        let b = button(core, Page::Settings, title, action.clone());
        b.set_valign(Align::Center);
        class(
            &b,
            if matches!(action, Action::Pair(_) | Action::Respond(_, true)) {
                "suggested-action"
            } else {
                "ds-secondary"
            },
        );
        if matches!(action, Action::Unpair(_)) {
            class(&b, "ds-unpair");
        }
        line.add(&b);
    }
    line
}
