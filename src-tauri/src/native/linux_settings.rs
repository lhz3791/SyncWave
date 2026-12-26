//! GTK 设置面板。展示和编辑分开，设备刷新时保留正在输入的内容。
use super::{class, icon, text, Action, Core, Page, Row, Setting};
use crate::commands::{DevicePlatform, RowKind};
use crate::i18n::tr;
use crate::native::{settings_icon, SYMBOL_SIZE};
use crate::{commands, native::Discovery};
use gtk::{
    prelude::*,
    Align,
    Orientation::{Horizontal, Vertical},
};
use std::sync::Arc;

pub(super) struct Settings {
    name: NameEditor,
    switches: Vec<(Setting, gtk::Switch)>,
    version: gtk::Button,
    dot: gtk::DrawingArea,
    find: gtk::Button,
    peers: gtk::ScrolledWindow,
    separator: gtk::Separator,
    _discovery: Discovery,
}

// Use an alpha mask so icons track GTK theme, focus and hover colours.
fn symbol(bytes: &'static [u8]) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_has_window(false);
    area.set_size_request(SYMBOL_SIZE, SYMBOL_SIZE);
    area.set_valign(Align::Center);
    area.set_halign(Align::Center);
    let pix = gtk::gdk_pixbuf::Pixbuf::from_read(bytes).expect("device symbol");
    let scale = f64::from(SYMBOL_SIZE) / f64::from(pix.width());
    let mask = pix
        .create_surface(1, None::<&gtk::gdk::Window>)
        .expect("device mask");
    area.connect_draw(move |widget, cr| {
        let color = widget.style_context().color(widget.state_flags());
        cr.set_source_rgba(color.red(), color.green(), color.blue(), color.alpha());
        cr.scale(scale, scale);
        let _ = cr.mask_surface(&mask, 0., 0.);
        gtk::glib::Propagation::Stop
    });
    area
}

fn settings_button(core: &Arc<Core>, title: &str, action: &Action) -> gtk::Button {
    let b = gtk::Button::new();
    if let Some(bytes) = settings_icon(action) {
        b.add(&symbol(bytes));
        b.set_tooltip_text(Some(title));
        if let Some(accessible) = b.accessible() {
            accessible.set_name(title);
        }
        class(&b, "flat");
        class(&b, "ds-icon-button");
        class(
            &b,
            if matches!(action, Action::Unpair(_)) {
                "ds-unpair"
            } else {
                "ds-accent"
            },
        );
    } else {
        b.set_label(title);
        class(
            &b,
            if matches!(action, Action::Respond(_, true)) {
                "suggested-action"
            } else {
                "flat"
            },
        );
    }
    b.set_valign(Align::Center);
    let core = core.clone();
    let action = action.clone();
    b.connect_clicked(move |_| commands::perform(&core, Page::Settings, action.clone()));
    b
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

struct NameEditor {
    stack: gtk::Stack,
    read: gtk::Button,
}

impl NameEditor {
    fn new(core: &Arc<Core>) -> Self {
        let stack = gtk::Stack::new();
        stack.set_hhomogeneous(false);
        stack.set_halign(Align::Start);
        let tip = tr("修改设备名称", "Rename this device");
        let read = gtk::Button::new();
        read.set_tooltip_text(Some(tip));
        class(&read, "flat");
        class(&read, "ds-icon-button");
        class(&read, "ds-online");
        read.add(&symbol(DevicePlatform::Linux.symbol()));
        stack.add_named(&read, "view");

        let edit = gtk::Box::new(Horizontal, 4);
        let entry = gtk::Entry::new();
        entry.set_width_chars(12);
        entry.set_valign(Align::Center);
        entry.set_tooltip_text(Some(tip));
        entry.set_max_length(32);
        edit.add(&entry);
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
            input.set_text(&c.config.get().device_name);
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
            if value == c.config.get().device_name {
                if let Some(stack) = parent.upgrade() {
                    stack.set_visible_child_name("view");
                }
                return;
            }
            commands::perform(&c, Page::Settings, Action::Rename(value));
        });
        Self { stack, read }
    }

    fn update(&self, value: &str) {
        let tip = crate::native::local_tip(value);
        if self.read.tooltip_text().as_deref() == Some(tip.as_str()) {
            return;
        }
        self.read.set_tooltip_text(Some(&tip));
        if let Some(a) = self.read.accessible() {
            a.set_name(&tip);
        }
        self.stack.set_visible_child_name("view");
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
    pub(super) fn new(core: &Arc<Core>, list: &gtk::Box, parent: &gtk::Box) -> Self {
        let root = gtk::Box::new(Vertical, 4);
        class(&root, "ds-settings");
        root.set_margin_start(12);
        root.set_margin_end(12);
        root.set_margin_bottom(4);
        parent.add(&root);
        let s = core.config.get();
        let folder = settings_button(
            core,
            tr("打开接收目录", "Open download folder"),
            &Action::ReceiveDir,
        );
        folder.set_tooltip_text(Some(&crate::native::folder_tip(&s.receive_dir)));

        let top = gtk::Box::new(Horizontal, 5);
        class(&top, "ds-group");
        let name = NameEditor::new(core);
        top.add(&name.stack);
        let separator = gtk::Separator::new(Vertical);
        separator.set_valign(Align::Center);
        separator.set_size_request(1, 16);
        class(&separator, "ds-divider");
        top.add(&separator);
        let peers = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        peers.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        peers.set_hexpand(true);
        peers.set_min_content_width(1);
        list.set_orientation(Horizontal);
        list.set_spacing(4);
        peers.add(list);
        top.add(&peers);
        let find = settings_button(core, tr("查找设备", "Find devices"), &Action::Discover);
        top.add(&find);
        for w in [
            name.stack.upcast_ref::<gtk::Widget>(),
            separator.upcast_ref(),
            find.upcast_ref(),
        ] {
            w.show_all();
            w.set_no_show_all(true);
        }
        root.add(&top);

        let options = gtk::Grid::new();
        options.set_column_homogeneous(true);
        options.set_column_spacing(16);
        class(&options, "ds-group");
        let mut switches = vec![];
        for (i, key) in Setting::ALL.into_iter().enumerate() {
            let enabled = key.available();
            let hint = if !enabled {
                if key == Setting::Tailscale {
                    tr(
                        "未找到 Tailscale，请先安装后重新打开菜单",
                        "Install Tailscale, then reopen the menu.",
                    )
                } else {
                    tr(
                        "多实例调试时无法修改开机启动",
                        "Login settings are unavailable in multi-instance mode.",
                    )
                }
            } else {
                match key {
                    Setting::Sync => tr(
                        "自动同步文本和图片，文件按需下载",
                        "Sync text and images. Download files on demand.",
                    ),
                    Setting::Notify => tr(
                        "收到剪贴板内容时显示系统通知",
                        "Show a notification when clipboard content arrives",
                    ),
                    Setting::Autostart => tr(
                        "登录后自动在托盘运行",
                        "Start in the system tray when you sign in",
                    ),
                    Setting::Tailscale => tr(
                        "通过 Tailscale 查找其他网络上的设备",
                        "Find computers on other networks using Tailscale",
                    ),
                }
            };
            let cell = gtk::Box::new(Horizontal, 4);
            cell.set_sensitive(enabled);
            cell.set_tooltip_text(Some(hint));
            let switch = gtk::Switch::new();
            switch.set_valign(Align::Center);
            switch.set_active(key.get(&s));
            if let Some(accessible) = switch.accessible() {
                accessible.set_name(key.title());
            }
            // The label shares the action without adding a second keyboard stop.
            let title = gtk::Button::new();
            class(&title, "ds-option");
            title.set_can_focus(false);
            title.add(&super::label(key.title()));
            let control = switch.clone();
            title.connect_clicked(move |_| control.set_active(!control.is_active()));
            cell.pack_start(&title, true, true, 0);
            cell.pack_end(&switch, false, false, 0);
            let c = core.clone();
            switch.connect_active_notify(move |b| {
                if b.is_active() != key.get(&c.config.get()) {
                    commands::perform(&c, Page::Settings, Action::Toggle(key, b.is_active()));
                }
            });
            options.attach(&cell, (i % 2) as i32, (i / 2) as i32, 1, 1);
            switches.push((key, switch));
        }
        root.add(&options);

        let footer = gtk::Box::new(Horizontal, 4);
        class(&footer, "ds-group");
        class(&footer, "ds-footer");
        footer.add(&folder);
        let quit = icon_button("system-shutdown-symbolic", tr("退出", "Quit"));
        quit.connect_clicked(|_| super::post(super::Event::Quit));
        footer.pack_end(&quit, false, false, 0);
        let version = gtk::Button::new();
        version.set_valign(Align::Center);
        class(&version, "flat");
        class(&version, "ds-version");
        let content = gtk::Box::new(Horizontal, 6);
        content.add(&gtk::Label::new(Some(crate::native::VERSION)));
        let dot = gtk::DrawingArea::new();
        dot.set_size_request(6, 6);
        dot.set_valign(Align::Center);
        dot.set_no_show_all(true);
        dot.connect_draw(|_, cr| {
            cr.set_source_rgb(0.12, 0.76, 0.4);
            cr.arc(3., 3., 3., 0., std::f64::consts::TAU);
            let _ = cr.fill();
            gtk::glib::Propagation::Stop
        });
        content.add(&dot);
        version.add(&content);
        version.connect_clicked(|_| super::post(super::Event::Upgrade));
        footer.pack_end(&version, false, false, 0);
        root.add(&footer);

        Self {
            name,
            switches,
            version,
            dot,
            find,
            peers,
            separator,
            _discovery: Discovery::start(core),
        }
    }

    pub(super) fn escape(&self) -> bool {
        self.name.cancel()
    }

    pub(super) fn refresh(&self, core: &Core, list: &gtk::Box, first: Option<&Row>) {
        let s = core.config.get();
        let available = crate::update::available();
        self.dot.set_visible(available);
        self.version.set_sensitive(available);
        self.name.update(&s.device_name);
        let pairing = first.is_some_and(|row| row.kind == RowKind::Pairing);
        self.separator.set_visible(first.is_some() && !pairing);
        self.name.stack.set_visible(!pairing);
        self.find.set_visible(!pairing);
        list.set_orientation(if pairing { Vertical } else { Horizontal });
        self.peers.set_policy(
            if pairing {
                gtk::PolicyType::Never
            } else {
                gtk::PolicyType::Automatic
            },
            gtk::PolicyType::Never,
        );
        for (key, switch) in &self.switches {
            switch.set_active(key.get(&s));
        }
    }
}

pub(super) fn device(core: &Arc<Core>, row: &Row) -> gtk::Box {
    let line = gtk::Box::new(Horizontal, 6);
    if let RowKind::Device { platform, online } = row.kind {
        let tip = format!("{}\n{}", row.title, row.detail);
        let peer = gtk::MenuButton::new();
        peer.set_valign(Align::Center);
        peer.set_tooltip_text(Some(&tip));
        peer.connect_toggled(|peer| peer.set_has_tooltip(!peer.is_active()));
        if let Some(a) = peer.accessible() {
            a.set_name(&tip);
        }
        class(&peer, "flat");
        class(&peer, "ds-icon-button");
        class(&peer, if online { "ds-online" } else { "ds-offline" });
        peer.add(&symbol(platform.symbol()));
        let popup = gtk::Popover::new(None::<&gtk::Widget>);
        let actions = gtk::Box::new(Horizontal, 2);
        actions.set_margin(4);
        for (title, action) in &row.buttons {
            let b = settings_button(core, title, action);
            let weak = popup.downgrade();
            b.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.popdown();
                }
            });
            actions.add(&b);
        }
        actions.show_all();
        popup.add(&actions);
        peer.set_popover(Some(&popup));
        line.add(&peer);
    } else {
        let prompt = gtk::Box::new(Vertical, 0);
        prompt.set_tooltip_text(Some(&row.detail));
        prompt.add(&text(&row.title, "ds-pin"));
        prompt.add(&text(crate::native::pin_hint(), "ds-muted"));
        line.add(&prompt);
        for (title, action) in &row.buttons {
            line.add(&settings_button(core, title, action));
        }
    }
    line
}
