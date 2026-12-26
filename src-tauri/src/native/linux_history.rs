//! 历史菜单只对已有的预览做筛选，不读取正文或重新解码缩略图。
use super::{class, icon, text, Action, Core, Page, Row, DESKTOP};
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
use std::{cell::Cell, sync::Arc};

pub(super) struct History {
    search: gtk::SearchEntry,
    category: Cell<Filter>,
    category_title: gtk::Label,
    scroll: gtk::ScrolledWindow,
    empty: gtk::Box,
    hint: gtk::Label,
    reset: gtk::Button,
}

fn with_history(f: impl FnOnce(&History, &[(Row, gtk::Widget)], &Arc<Core>)) {
    DESKTOP.with(|d| {
        let desktop = d.borrow();
        let Some(desktop) = desktop.as_ref() else {
            return;
        };
        if let Some(menu) = &desktop.menu {
            f(&menu.history, &menu.clips.rows, &desktop.core);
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
    pub(super) fn new(window: &gtk::Window, list: &gtk::Box, parent: &gtk::Box) -> Self {
        let root = gtk::Box::new(Vertical, 0);
        class(&root, "ds-history");
        parent.add(&root);
        let head = gtk::Box::new(Horizontal, 4);
        class(&head, "clip-head");
        root.add(&head);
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
        head.add(&search);
        // The trigger and the menu need separate alignment. A ComboBox shares
        // its renderer and positions the selected item over the trigger.
        let category = gtk::MenuButton::new();
        let caption = gtk::Box::new(Horizontal, 5);
        let category_title = gtk::Label::new(Some(Filter::tabs()[0].1));
        // Reserve the longest translated label so changing filters cannot move
        // the trigger. The menu and trigger share the same outer width.
        let labels = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        labels.add_widget(&category_title);
        caption.add(&category_title);
        caption.add(&super::symbol(include_bytes!("symbols/chevron.png")));
        category.add(&caption);
        let hint = tr("按类型筛选", "Filter by type");
        category.set_tooltip_text(Some(hint));
        if let Some(accessible) = category.accessible() {
            accessible.set_name(hint);
        }
        let menu = gtk::Menu::new();
        class(&menu, "clip-filters");
        let widths = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        widths.add_widget(&category);
        widths.add_widget(&menu);
        menu.set_halign(Align::End);
        menu.set_rect_anchor_dy(5);
        menu.set_reserve_toggle_size(false);
        for (kind, title) in Filter::tabs() {
            let item = gtk::MenuItem::new();
            let label = gtk::Label::new(Some(title));
            labels.add_widget(&label);
            item.add(&label);
            item.connect_activate(move |_| {
                with_history(|history, _, _| history.select_category(kind, title));
            });
            menu.append(&item);
        }
        menu.show_all();
        category.set_popup(Some(&menu));
        head.add(&category);

        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        // Overlay the native slider on the list inset without resizing the rows.
        scroll.set_overlay_scrolling(true);
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(5 * 42 + 10);
        scroll.set_min_content_height(52);
        scroll.set_vexpand(true);
        class(list, "clip-list");
        scroll.add(list);
        root.add(&scroll);
        let empty = gtk::Box::new(Vertical, 6);
        empty.set_margin_top(10);
        empty.set_margin_bottom(10);
        empty.set_valign(Align::Center);
        empty.set_vexpand(true);
        class(&empty, "clip-empty");
        let empty_icon = icon("edit-paste-symbolic", 30);
        empty_icon.set_halign(Align::Center);
        empty.add(&empty_icon);
        let hint = gtk::Label::new(None);
        empty.add(&hint);
        let reset = gtk::Button::with_label(tr("清除筛选", "Clear filters"));
        class(&reset, "ds-accent");
        reset.set_halign(Align::Center);
        let all = category.clone();
        let entry = search.clone();
        reset.connect_clicked(move |_| {
            entry.set_text("");
            with_history(|history, _, _| history.reset_category());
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
        // Keep the placeholder visible without highlighting the filter on open.
        window.connect_focus_visible_notify(|window| {
            if window.gets_focus_visible() {
                class(window, "keyboard-focus");
            } else {
                window.style_context().remove_class("keyboard-focus");
            }
        });
        category.grab_focus();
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
                        super::post(super::Event::Dismiss);
                    }
                }
            });
        });
        Self {
            search,
            category: Cell::new(Filter::All),
            category_title,
            scroll,
            empty,
            hint,
            reset,
        }
    }

    fn select_category(&self, kind: Filter, title: &str) {
        if self.category.replace(kind) != kind {
            self.category_title.set_text(title);
            refilter();
        }
    }

    fn reset_category(&self) {
        let (kind, title) = Filter::tabs()[0];
        self.select_category(kind, title);
    }

    pub(super) fn focus_search(&self) {
        self.search.grab_focus();
    }

    pub(super) fn escape(&self) -> bool {
        if !self.search.text().is_empty() {
            self.search.set_text("");
            true
        } else if self.category.get() != Filter::All {
            self.reset_category();
            true
        } else {
            false
        }
    }

    pub(super) fn filter(&self, rows: &[(Row, gtk::Widget)]) {
        let filter = self.category.get();
        let query = self.search.text().trim().to_lowercase();
        let mut n = 0;
        for (row, widget) in rows {
            let show = filter.includes(row, &query);
            widget.set_visible(show);
            n += usize::from(show);
        }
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
        .and_then(|path| Pixbuf::from_file_at_scale(path, 20 * scale, 20 * scale, true).ok())
        .and_then(|pix| pix.create_surface(scale, None::<&gdk::Window>))
    {
        let image = gtk::Image::from_surface(Some(&surface));
        image.set_size_request(20, 20);
        return image;
    }
    let name = match row.kind {
        RowKind::Link => "web-browser-symbolic",
        RowKind::Path => "folder-symbolic",
        RowKind::Image { .. } => "image-x-generic-symbolic",
        RowKind::Files { .. } => "text-x-generic-symbolic",
        _ => "format-justify-left-symbolic",
    };
    let image = icon(name, 16);
    image.set_valign(Align::Center);
    class(&image, "ds-icon");
    image.set_size_request(20, 20);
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
    let detail = row.detail.clone();
    popup.connect_show(move |popup| {
        if popup.child().is_some() {
            return;
        }
        let items = gtk::Box::new(Vertical, 2);
        items.set_margin(5);
        let source = text(&detail, "ds-muted");
        source.set_max_width_chars(32);
        source.set_margin(8);
        source.set_tooltip_text(Some(&detail));
        items.add(&source);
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

pub(super) fn item(core: &Arc<Core>, row: &Row, scale: i32) -> gtk::EventBox {
    let area = gtk::EventBox::new();
    area.add_events(gdk::EventMask::ENTER_NOTIFY_MASK | gdk::EventMask::LEAVE_NOTIFY_MASK);
    let line = gtk::Box::new(Horizontal, 0);
    class(&line, "clip-row");
    area.add(&line);
    let body = gtk::Box::new(Horizontal, 10);
    body.add(&preview(row, scale));
    let title = super::label(&row.title);
    if matches!(
        row.kind,
        RowKind::Path | RowKind::Link | RowKind::Files { .. }
    ) {
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    }
    body.add(&title);
    let preview = format!("{}\n{}", row.title, row.detail);
    let more = more(core, row);
    // Keep one fixed action slot. Entering the cloud directly must not
    // change the action under the pointer. Entering the body reveals More
    // until the pointer leaves the row, including the trip to the menu.
    let slot = gtk::Stack::new();
    slot.set_valign(Align::Center);
    let line_ref = line.downgrade();
    let slot_ref = slot.downgrade();
    let update_slot = move || {
        if let (Some(line), Some(slot)) = (line_ref.upgrade(), slot_ref.upgrade()) {
            let style = line.style_context();
            let show_more = style.has_class("clip-reveal")
                || style.has_class("clip-focus")
                || style.has_class("clip-open");
            if slot.child_by_name("cloud").is_some() {
                slot.set_visible_child_name(if show_more { "more" } else { "cloud" });
            }
        }
    };
    let line_ref = line.downgrade();
    let refresh = update_slot.clone();
    more.connect_active_notify(move |button| {
        if let Some(line) = line_ref.upgrade() {
            if button.is_active() {
                class(&line, "clip-open");
            } else {
                line.style_context().remove_class("clip-open");
            }
            refresh();
        }
    });
    if let Some((title, action @ Action::Paste(_))) = row.buttons.first() {
        let copy = gtk::Button::new();
        class(&copy, "clip-copy");
        copy.set_hexpand(true);
        if let Some(accessible) = copy.accessible() {
            accessible.set_name(&format!("{title}: {}", row.title));
        }
        let hint = if row.kind.pending() {
            tr("点击下载并复制", "Click to download and copy")
        } else {
            tr("点击复制", "Click to copy")
        };
        copy.set_tooltip_text(Some(&format!("{hint}\n{preview}")));
        copy.add(&body);
        let core = core.clone();
        let action = action.clone();
        let pending = row.kind.pending();
        copy.connect_clicked(move |_| {
            commands::perform(&core, Page::History, action.clone());
            if !pending {
                super::post(super::Event::Dismiss);
            }
        });
        let menu = more.clone();
        copy.connect_button_press_event(move |_, e| {
            if e.button() == 3 {
                menu.set_active(true);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        if row.awaiting_download() {
            let cloud = gtk::Button::new();
            class(&cloud, "clip-cloud");
            cloud.set_can_focus(false);
            cloud.set_tooltip_text(Some(hint));
            if let Some(accessible) = cloud.accessible() {
                accessible.set_name(title);
            }
            cloud.add(&super::symbol(crate::native::PENDING_ICON));
            let target = copy.downgrade();
            cloud.connect_clicked(move |_| {
                if let Some(copy) = target.upgrade() {
                    copy.emit_clicked();
                }
            });
            slot.add_named(&cloud, "cloud");
            let refresh = update_slot.clone();
            copy.connect_enter_notify_event(move |copy, _| {
                if let Some(line) = copy.parent() {
                    class(&line, "clip-reveal");
                    refresh();
                }
                glib::Propagation::Proceed
            });
        }
        line.add(&copy);
    } else {
        // A download in progress has no Paste action.
        class(&body, "clip-pending");
        body.set_tooltip_text(Some(&preview));
        line.add(&body);
    }
    slot.add_named(&more, "more");
    slot.show_all();
    line.add(&slot);
    update_slot();
    let body = &line.children()[0];
    for child in [body, more.upcast_ref()] {
        let line_ref = line.downgrade();
        let refresh = update_slot.clone();
        child.connect_has_focus_notify(move |child| {
            if let Some(line) = line_ref.upgrade() {
                if child.has_focus() {
                    class(&line, "clip-focus");
                    refresh();
                } else {
                    line.style_context().remove_class("clip-focus");
                    // Wait for Tab to move from the body to More before hiding it.
                    glib::idle_add_local_once(refresh.clone());
                }
            }
        });
    }
    area.connect_enter_notify_event(|area, _| {
        class(area, "clip-hover");
        glib::Propagation::Proceed
    });
    area.connect_leave_notify_event(move |area, event| {
        if event.detail() != gdk::NotifyType::Inferior {
            area.style_context().remove_class("clip-hover");
            if let Some(line) = area.child() {
                line.style_context().remove_class("clip-reveal");
                update_slot();
            }
        }
        glib::Propagation::Proceed
    });
    area
}
