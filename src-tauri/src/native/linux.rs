//! 托盘仅运行 GLib 主循环；第一次打开面板时再初始化 GTK 3。
#[path = "linux_history.rs"]
mod history;
#[path = "linux_settings.rs"]
mod settings;
#[path = "status_notifier.rs"]
mod tray;
use super::{Event, Page};
use crate::i18n::tr;
use crate::{
    commands::{self, Action, Row, Setting},
    state::Core,
};
use gtk::{gdk, gdk_pixbuf::Pixbuf, gio, glib, prelude::*, Align, Orientation::Vertical};
use std::{cell::RefCell, sync::Arc, time::Duration};

thread_local! {
    static DESKTOP: RefCell<Option<Desktop>> = const { RefCell::new(None) };
}

struct Desktop {
    main_loop: glib::MainLoop,
    bus: Option<gio::DBusConnection>,
    core: Arc<Core>,
    windows: [Option<Panel>; 2],
}

enum Content {
    Settings(settings::Settings),
    History(history::History),
}

struct Panel {
    window: gtk::Window,
    list: gtk::Box,
    status: gtk::Label,
    toast: Option<glib::SourceId>,
    content: Content,
    rows: Vec<(Row, gtk::Box)>,
}

pub(crate) fn run(
    core: Arc<Core>,
    initial: Option<Page>,
) -> Result<(), Box<dyn std::error::Error>> {
    glib::set_application_name(tr("SyncWave 同频", "SyncWave"));
    let main_loop = glib::MainLoop::new(None, false);
    let bus = tray::install()
        .map_err(|e| log::warn!("桌面托盘不可用: {e}"))
        .ok();
    DESKTOP.with(|d| {
        d.replace(Some(Desktop {
            main_loop: main_loop.clone(),
            bus,
            core: core.clone(),
            windows: [None, None],
        }))
    });
    super::ready(&core, initial);
    main_loop.run();
    DESKTOP.with(|d| d.take());
    Ok(())
}

pub(super) fn post(event: Event) {
    // idle_add_once 总是排队，不会在 GTK 信号栈中重入或在工作线程上操作控件。
    glib::idle_add_once(move || {
        DESKTOP.with(|d| {
            let mut state = d.borrow_mut();
            let Some(Desktop {
                core,
                windows,
                main_loop,
                bus,
            }) = state.as_mut()
            else {
                return;
            };
            if matches!(event, Event::Open(_) | Event::UpdatePrompt(_)) && !gtk::is_initialized() {
                if let Err(e) = gtk::init() {
                    log::error!("无法初始化 GTK: {e}");
                    return;
                }
                install_styles();
                if let Ok(icon) = Pixbuf::from_read(&include_bytes!("../../icons/128x128.png")[..])
                {
                    gtk::Window::set_default_icon(&icon);
                }
            }
            match event {
                Event::LanguageChanged => {
                    crate::i18n::apply(core.config.get().language);
                    if let Some(bus) = bus {
                        tray::language_changed(bus);
                    }
                    let old = std::mem::take(windows);
                    // Closing a GTK window can synchronously call its destroy handler.
                    drop(state);
                    for (page, panel) in [Page::History, Page::Settings].into_iter().zip(old) {
                        if let Some(panel) = panel {
                            panel.window.close();
                            post(Event::Open(page));
                        }
                    }
                }
                Event::CheckUpdate => crate::update::check(core),
                Event::UpdatePrompt(prompt) => update_prompt(prompt),
                Event::Open(page) => {
                    let panel =
                        windows[page as usize].get_or_insert_with(|| Panel::new(core, page));
                    panel.refresh(core, page);
                    panel.window.show_all();
                    panel.window.present();
                }
                Event::Changed(page) => {
                    if let Some(panel) = &mut windows[page as usize] {
                        panel.refresh(core, page);
                    }
                }
                Event::Status(page, text) => {
                    if let Some(panel) = &mut windows[page as usize] {
                        panel.feedback(&commands::line(&text));
                    }
                }
                Event::Notice(title, body) => {
                    if let Some(bus) = bus {
                        tray::notify(bus, &title, &body);
                    }
                }
                Event::Quit => main_loop.quit(),
            }
        })
    });
}

fn update_prompt(prompt: crate::update::Prompt) {
    use gtk::ResponseType;
    let dialog = gtk::MessageDialog::new(
        None::<&gtk::Window>,
        gtk::DialogFlags::empty(),
        gtk::MessageType::Info,
        gtk::ButtonsType::None,
        &prompt.title,
    );
    dialog.set_title(tr("SyncWave 更新", "SyncWave Update"));
    dialog.set_secondary_text(Some(&prompt.message));
    if let Some(accept) = prompt.accept {
        dialog.add_button(tr("取消", "Cancel"), ResponseType::Cancel);
        dialog.add_button(accept, ResponseType::Accept);
        dialog.set_default_response(ResponseType::Cancel);
    } else {
        dialog.add_button(tr("关闭", "Close"), ResponseType::Close);
    }
    let reply = RefCell::new(Some(prompt.reply));
    dialog.connect_response(move |d, response| {
        if let Some(tx) = reply.take() {
            let _ = tx.send(response == ResponseType::Accept);
            d.close();
        }
    });
    dialog.present();
}

fn install_styles() {
    let Some(screen) = gdk::Screen::default() else {
        return;
    };
    // 一份样式表：共享的颜色定义与基础控件在前，两个页面只补充各自的布局。
    let css = concat!(
        include_str!("linux_common.css"),
        include_str!("linux_settings.css"),
        include_str!("linux_history.css"),
    );
    let provider = gtk::CssProvider::new();
    if let Err(e) = provider.load_from_data(css.as_bytes()) {
        log::warn!("面板样式加载失败: {e}");
        return;
    }
    gtk::StyleContext::add_provider_for_screen(
        &screen,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn class(widget: &impl IsA<gtk::Widget>, name: &str) {
    widget.style_context().add_class(name);
}

fn icon(name: &str, size: i32) -> gtk::Image {
    let img = gtk::Image::from_icon_name(Some(name), gtk::IconSize::Menu);
    img.set_pixel_size(size);
    img
}

fn logo(window: &gtk::Window, size: i32) -> gtk::Image {
    let scale = window.scale_factor();
    let edge = size * scale;
    let surface = Pixbuf::from_read(&include_bytes!("../../icons/128x128.png")[..])
        .ok()
        .and_then(|p| p.scale_simple(edge, edge, gtk::gdk_pixbuf::InterpType::Bilinear))
        .and_then(|p| p.create_surface(scale, None::<&gdk::Window>));
    gtk::Image::from_surface(surface.as_ref())
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_hexpand(true);
    label
}

fn text(value: &str, style: &str) -> gtk::Label {
    let l = label(value);
    class(&l, style);
    l
}

fn button(core: &Arc<Core>, page: Page, title: &str, action: Action) -> gtk::Button {
    let button = gtk::Button::with_label(title);
    let core = core.clone();
    button.connect_clicked(move |_| commands::perform(&core, page, action.clone()));
    button
}

impl Panel {
    fn new(core: &Arc<Core>, page: Page) -> Self {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(page.title());
        window.set_position(gtk::WindowPosition::Center);
        // 历史与设置共用同一窗口尺寸和外观。
        window.set_default_size(560, 680);
        class(&window, "ds-window");
        // 跟随实际主题色，包括运行时切换和 GTK_THEME 覆盖。
        window.connect_style_updated(|window| {
            let style = window.style_context();
            if let Some(base) = style.lookup_color("theme_base_color") {
                if base.red() + base.green() + base.blue() < 1.5 {
                    style.add_class("ds-dark");
                } else {
                    style.remove_class("ds-dark");
                }
            }
        });
        window.connect_key_press_event(move |win, e| {
            if e.keyval() == gdk::keys::constants::Escape {
                let cancelled = DESKTOP.with(|d| {
                    let state = d.borrow();
                    let Some(panel) = state
                        .as_ref()
                        .and_then(|desktop| desktop.windows[page as usize].as_ref())
                    else {
                        return false;
                    };
                    match &panel.content {
                        Content::Settings(settings) => settings.escape(),
                        Content::History(history) => history.escape(),
                    }
                });
                if !cancelled {
                    win.close();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.connect_destroy(move |win| {
            DESKTOP.with(|d| {
                if let Some(desktop) = d.borrow_mut().as_mut() {
                    let slot = &mut desktop.windows[page as usize];
                    if slot.as_ref().is_some_and(|panel| &panel.window == win) {
                        slot.take();
                    }
                }
            });
        });
        let list = gtk::Box::new(Vertical, 0);
        let overlay = gtk::Overlay::new();
        window.add(&overlay);
        let content = match page {
            Page::Settings => {
                Content::Settings(settings::Settings::new(core, &window, &list, &overlay))
            }
            Page::History => Content::History(history::History::new(&window, &list, &overlay)),
        };
        let status = label("");
        class(&status, "ds-toast");
        status.set_halign(Align::Center);
        status.set_valign(Align::End);
        status.set_hexpand(false);
        status.set_max_width_chars(40);
        status.set_no_show_all(true);
        overlay.add_overlay(&status);
        overlay.set_overlay_pass_through(&status, true);
        Self {
            window,
            list,
            status,
            toast: None,
            content,
            rows: vec![],
        }
    }

    fn feedback(&mut self, message: &str) {
        if let Some(timer) = self
            .toast
            .take()
            .and_then(|id| glib::MainContext::default().find_source_by_id(&id))
        {
            timer.destroy();
        }
        if message.is_empty() {
            self.status.hide();
            return;
        }
        // 容量输入错误时让提示避开底部的编辑控件。
        let editing = matches!(&self.content, Content::Settings(s) if s.editing_limit());
        self.status.set_margin_bottom(if editing { 78 } else { 14 });
        self.status.set_text(message);
        self.status.show();
        let weak = self.status.downgrade();
        self.toast = Some(glib::timeout_add_local_once(
            Duration::from_millis(2400),
            move || {
                if let Some(l) = weak.upgrade() {
                    l.hide();
                }
            },
        ));
    }

    fn refresh(&mut self, core: &Arc<Core>, page: Page) {
        let rows = commands::rows(core, page);
        // 按 ID 复用控件和缩略图；下载进度更新时仅替换变化的行。
        self.rows.retain(|(old, widget)| {
            let keep = rows.contains(old);
            if !keep {
                self.list.remove(widget);
            }
            keep
        });
        for (index, row) in rows.into_iter().enumerate() {
            if self.rows.get(index).is_some_and(|(old, _)| *old == row) {
                continue;
            }
            let widget = if let Some(pos) = self.rows.iter().position(|(old, _)| *old == row) {
                self.rows.remove(pos).1
            } else {
                let w = match page {
                    Page::Settings => settings::device(core, &row),
                    Page::History => history::item(core, &row, self.window.scale_factor()),
                };
                self.list.add(&w);
                w.show_all();
                w
            };
            self.list.reorder_child(&widget, index as i32);
            self.rows.insert(index, (row, widget));
        }
        match &self.content {
            Content::Settings(settings) => settings.refresh(core, self.rows.is_empty()),
            Content::History(history) => history.filter(&self.rows),
        }
    }
}
