//! 历史窗口只对已有的预览做筛选，不读取正文或重新解码缩略图。
use super::{class, icon, text, Action, Content, Core, Page, Row, DESKTOP};
use crate::commands::{self, Filter, RowKind};
use crate::i18n::tr;
use gtk::{
    gdk,
    gdk_pixbuf::Pixbuf,
    glib,
    prelude::*,
    Align,
    Orientation::{Horizontal, Vertical},
};
use std::sync::Arc;

pub(super) struct History {
    search: gtk::SearchEntry,
    tabs: Vec<(Filter, gtk::RadioButton)>,
    count: gtk::Label,
    scroll: gtk::ScrolledWindow,
    empty: gtk::Box,
    hint: gtk::Label,
    reset: gtk::Button,
}

fn with_history(f: impl FnOnce(&History, &[(Row, gtk::Box)], &Arc<Core>)) {
    DESKTOP.with(|d| {
        let desktop = d.borrow();
        let Some(desktop) = desktop.as_ref() else {
            return;
        };
        let Some(panel) = &desktop.windows[Page::History as usize] else {
            return;
        };
        if let Content::History(history) = &panel.content {
            f(history, &panel.rows, &desktop.core);
        }
    });
}

fn refilter() {
    with_history(|history, rows, _| {
        history.filter(rows);
        history.scroll.vadjustment().set_value(0.0);
    });
}

impl History {
    pub(super) fn new(window: &gtk::Window, list: &gtk::Box, overlay: &gtk::Overlay) -> Self {
        class(window, "ds-history");
        let root = gtk::Box::new(Vertical, 0);
        overlay.add(&root);
        let head = gtk::Box::new(Vertical, 12);
        class(&head, "clip-head");
        root.add(&head);
        let top = gtk::Box::new(Horizontal, 12);
        top.add(&super::logo(window, 40));
        let title = text(crate::native::history_heading(), "ds-name");
        top.add(&title);
        let search = gtk::SearchEntry::new();
        search.set_valign(Align::Center);
        search.set_width_chars(11);
        search.set_hexpand(true);
        search.set_placeholder_text(Some(tr("搜索内容或设备", "Search clips or devices")));
        search.set_tooltip_text(Some(tr(
            "Ctrl+F 搜索，Enter 复制第一条结果（不自动下载）",
            "Ctrl+F to search. Enter copies a local result without downloading.",
        )));
        search.set_max_length(180);
        search.connect_changed(|_| refilter());
        top.add(&search);
        head.add(&top);
        let bar = gtk::Box::new(Horizontal, 4);
        let mut tabs = Vec::new();
        for (kind, title) in Filter::tabs() {
            let tab = match tabs.first() {
                None => gtk::RadioButton::with_label(title),
                Some((_, first)) => gtk::RadioButton::with_label_from_widget(first, title),
            };
            tab.set_mode(false);
            class(&tab, "clip-tab");
            tab.connect_toggled(|b| {
                if b.is_active() {
                    refilter();
                }
            });
            bar.add(&tab);
            tabs.push((kind, tab));
        }
        let count = text("", "ds-muted");
        count.set_xalign(1.0);
        bar.add(&count);
        head.add(&bar);

        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_min_content_height(168);
        scroll.set_vexpand(true);
        list.set_spacing(7);
        class(list, "clip-list");
        scroll.add(list);
        root.add(&scroll);
        let empty = gtk::Box::new(Vertical, 12);
        empty.set_valign(Align::Center);
        empty.set_vexpand(true);
        class(&empty, "clip-empty");
        let empty_icon = icon("edit-paste-symbolic", 30);
        empty_icon.set_halign(Align::Center);
        class(&empty_icon, "clip-empty-icon");
        empty.add(&empty_icon);
        let hint = gtk::Label::new(None);
        empty.add(&hint);
        let reset = gtk::Button::with_label(tr("清除筛选", "Clear filters"));
        class(&reset, "ds-accent");
        reset.set_halign(Align::Center);
        let all = tabs[0].1.clone();
        let entry = search.clone();
        reset.connect_clicked(move |_| {
            entry.set_text("");
            all.set_active(true);
            all.grab_focus();
        });
        empty.add(&reset);
        root.add(&empty);
        // 再次从托盘打开时，show_all 不应把筛掉的条目重新显示出来。
        for area in [scroll.upcast_ref::<gtk::Widget>(), empty.upcast_ref()] {
            area.show_all();
            area.set_no_show_all(true);
        }
        // GTK 3 会隐藏获得焦点的搜索框的占位文字。
        gtk::prelude::GtkWindowExt::set_focus(window, Some(&tabs[0].1));
        let entry = search.clone();
        window.connect_key_press_event(move |_, e| {
            if e.state().contains(gdk::ModifierType::CONTROL_MASK)
                && e.keyval() == gdk::keys::constants::f
            {
                entry.grab_focus();
                entry.select_region(0, -1);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        search.connect_activate(|_| {
            // 只有首条匹配记录已经在本机时才复制，绝不跳过它复制另一条或触发下载。
            with_history(|_, rows, core| {
                if let Some((row, _)) = rows.iter().find(|(_, w)| w.is_visible()) {
                    if !row.kind.pending() {
                        commands::perform(core, Page::History, Action::Paste(row.id.clone()));
                    }
                }
            });
        });
        Self {
            search,
            tabs,
            count,
            scroll,
            empty,
            hint,
            reset,
        }
    }

    pub(super) fn escape(&self) -> bool {
        if !self.search.text().is_empty() {
            self.search.set_text("");
            true
        } else if !self.tabs[0].1.is_active() {
            self.tabs[0].1.set_active(true);
            true
        } else {
            false
        }
    }

    pub(super) fn filter(&self, rows: &[(Row, gtk::Box)]) {
        let filter = self
            .tabs
            .iter()
            .find(|(_, b)| b.is_active())
            .map_or(Filter::All, |(k, _)| *k);
        let query = self.search.text().trim().to_lowercase();
        let mut n = 0;
        for (row, widget) in rows {
            let show = filter.includes(row, &query);
            widget.set_visible(show);
            n += usize::from(show);
        }
        self.count.set_text(&tr_format!("{n} 条记录", "Items: {n}"));
        self.scroll.set_visible(n != 0);
        self.empty.set_visible(n == 0);
        if n == 0 {
            let filtered = filter != Filter::All || !query.is_empty();
            self.reset.set_visible(filtered);
            self.hint.set_text(if !filtered {
                tr("复制后，内容会显示在这里", "Copied items will appear here")
            } else {
                tr("没有符合条件的记录", "No matching items")
            });
        }
    }
}

fn preview(row: &Row, scale: i32) -> gtk::Image {
    if let Some(surface) = row
        .thumb
        .as_ref()
        .and_then(|path| Pixbuf::from_file_at_scale(path, 36 * scale, 36 * scale, true).ok())
        .and_then(|pix| pix.create_surface(scale, None::<&gdk::Window>))
    {
        let image = gtk::Image::from_surface(Some(&surface));
        image.set_size_request(36, 36);
        return image;
    }
    let (name, tint) = match row.kind {
        RowKind::Link => ("web-browser-symbolic", "clip-link"),
        RowKind::Path => ("folder-symbolic", "clip-file"),
        RowKind::Image { .. } => ("image-x-generic-symbolic", "clip-image"),
        RowKind::Files { .. } => ("text-x-generic-symbolic", "clip-file"),
        _ => ("format-justify-left-symbolic", "clip-text"),
    };
    let image = icon(name, 18);
    image.set_valign(Align::Center);
    class(&image, "ds-icon");
    class(&image, tint);
    image
}

fn more(core: &Arc<Core>, row: &Row) -> gtk::MenuButton {
    let more = gtk::MenuButton::new();
    more.set_valign(Align::Center);
    if let Some(accessible) = more.accessible() {
        accessible.set_name(tr("更多操作", "More actions"));
    }
    more.add(&icon("view-more-horizontal-symbolic", 18));
    class(&more, "clip-more");
    let popup = gtk::Popover::new(None::<&gtk::Widget>);
    // 只有打开菜单时才创建操作按钮。动作绑定记录 ID，而非筛选后的行号。
    let core = core.clone();
    let actions = row.buttons.clone();
    popup.connect_show(move |popup| {
        if popup.child().is_some() {
            return;
        }
        let items = gtk::Box::new(Vertical, 2);
        items.set_margin(5);
        for (_, action) in &actions {
            let (title, symbol) = match action {
                Action::Resend(_) => (
                    tr("同步到在线设备", "Sync to online devices"),
                    "view-refresh-symbolic",
                ),
                Action::Folder(_) => (tr("打开所在目录", "Show in folder"), "folder-open-symbolic"),
                Action::Delete(_) => (tr("删除记录", "Delete entry"), "edit-delete-symbolic"),
                _ => continue,
            };
            let item = gtk::Button::new();
            class(&item, "clip-action");
            if matches!(action, Action::Delete(_)) {
                class(&item, "clip-delete");
            }
            let content = gtk::Box::new(Horizontal, 8);
            content.add(&icon(symbol, 16));
            content.add(&gtk::Label::new(Some(title)));
            item.add(&content);
            let weak = popup.downgrade();
            let core = core.clone();
            let action = action.clone();
            item.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.popdown();
                }
                commands::perform(&core, Page::History, action.clone());
            });
            items.add(&item);
        }
        popup.add(&items);
        items.show_all();
    });
    more.set_popover(Some(&popup));
    more
}

pub(super) fn item(core: &Arc<Core>, row: &Row, scale: i32) -> gtk::Box {
    let line = gtk::Box::new(Horizontal, 0);
    class(&line, "clip-row");
    let body = gtk::Box::new(Horizontal, 12);
    body.add(&preview(row, scale));
    let info = gtk::Box::new(Vertical, 2);
    let title = text(&row.title, "clip-title");
    if matches!(
        row.kind,
        RowKind::Path | RowKind::Link | RowKind::Files { .. }
    ) {
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    }
    info.add(&title);
    info.add(&text(&row.detail, "ds-muted"));
    body.add(&info);
    let more = more(core, row);
    if row.kind.pending() {
        class(&body, "clip-pending");
        body.set_tooltip_text(Some(&row.title));
        line.add(&body);
        if let Some((title, action @ Action::Paste(_))) = row.buttons.first() {
            let download = super::button(core, Page::History, title, action.clone());
            class(&download, "clip-download");
            download.set_image(Some(&icon("folder-download-symbolic", 16)));
            download.set_always_show_image(true);
            download.set_valign(Align::Center);
            line.add(&download);
        }
    } else {
        let copy = gtk::Button::new();
        class(&copy, "clip-copy");
        copy.set_hexpand(true);
        if let Some(accessible) = copy.accessible() {
            accessible.set_name(&tr_format!("复制：{}", "Copy: {}", row.title));
        }
        copy.set_tooltip_text(Some(&tr_format!(
            "点击复制\n{}",
            "Click to copy\n{}",
            row.title
        )));
        let glyph = icon("edit-copy-symbolic", 16);
        class(&glyph, "clip-glyph");
        body.add(&glyph);
        copy.add(&body);
        let core = core.clone();
        let id = row.id.clone();
        copy.connect_clicked(move |_| {
            commands::perform(&core, Page::History, Action::Paste(id.clone()))
        });
        let menu = more.clone();
        copy.connect_button_press_event(move |_, e| {
            if e.button() == 3 {
                menu.set_active(true);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        line.add(&copy);
    }
    line.add(&more);
    line
}
