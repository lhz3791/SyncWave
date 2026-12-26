//! 托盘仅运行 GLib 主循环；第一次打开托盘菜单时再初始化 GTK 3。
#[path = "linux_history.rs"]
mod history;
#[path = "linux_settings.rs"]
mod settings;
#[path = "status_notifier.rs"]
mod tray;
use super::{Event, Page, SYMBOL_SIZE};
use crate::i18n::tr;
use crate::{
    commands::{self, Action, Row, Setting},
    state::Core,
};
use gtk::{gdk, gio, glib, prelude::*, Align, Orientation::Vertical};
use std::{cell::RefCell, sync::Arc, time::Duration};

thread_local! {
    static DESKTOP: RefCell<Option<Desktop>> = const { RefCell::new(None) };
}

struct Desktop {
    main_loop: glib::MainLoop,
    bus: Option<gio::DBusConnection>,
    core: Arc<Core>,
    menu: Option<Menu>,
    context: Option<gtk::Menu>,
}

struct Section {
    list: gtk::Box,
    rows: Vec<(Row, gtk::Widget)>,
}

struct Menu {
    window: gtk::Window,
    clips: Section,
    devices: Section,
    history: history::History,
    settings: settings::Settings,
    status: gtk::Label,
    toast: Option<glib::SourceId>,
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
            menu: None,
            context: None,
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
                menu,
                context,
                main_loop,
                bus,
            }) = state.as_mut()
            else {
                return;
            };
            if matches!(event, Event::Open(_) | Event::Tray(..) | Event::ContextMenu)
                && !gtk::is_initialized()
            {
                if let Err(e) = gtk::init() {
                    log::error!("无法初始化 GTK: {e}");
                    return;
                }
                // Prefer animated page steps to jumping to a click anywhere on the track.
                if let Some(settings) = gtk::Settings::default() {
                    settings.set_gtk_primary_button_warps_slider(false);
                }
                follow_system_theme();
                install_styles();
            }
            match event {
                Event::Upgrade => crate::update::upgrade(core),
                Event::Dismiss => {
                    if let Some(m) = menu.take() {
                        drop(state);
                        m.window.close();
                    }
                }
                Event::ContextMenu => {
                    // Some hosts use ContextMenu directly instead of DBusMenu.
                    if let Some(m) = menu.take() {
                        // GTK must process the close before the popup grabs input.
                        drop(state);
                        m.window.close();
                        post(Event::ContextMenu);
                        return;
                    }
                    let popup = context
                        .get_or_insert_with(|| {
                            let popup = gtk::Menu::new();
                            let quit = gtk::MenuItem::with_label(tr("退出", "Quit"));
                            quit.connect_activate(|_| post(Event::Quit));
                            popup.append(&quit);
                            popup.show_all();
                            popup
                        })
                        .clone();
                    drop(state);
                    popup.popup_easy(3, gtk::current_event_time());
                }
                Event::Open(_) | Event::Tray(..) => {
                    if let Some(popup) = context {
                        popup.popdown();
                    }
                    if menu.is_some() && matches!(event, Event::Tray(..)) {
                        post(Event::Dismiss);
                        return;
                    }
                    let m = menu.get_or_insert_with(|| Menu::new(core));
                    m.refresh(core, Page::Settings);
                    m.refresh(core, Page::History);
                    // Measure the full panel before the first frame.
                    if let Some(child) = m.window.child() {
                        child.show_all();
                    }
                    if !m.window.has_toplevel_focus() {
                        m.center(match event {
                            Event::Tray(x, y) if x >= 0 && y >= 0 => Some((x, y)),
                            _ => None,
                        });
                        m.window.present();
                    }
                    if matches!(event, Event::Open(Page::History)) {
                        m.history.focus_search();
                    }
                }
                Event::Changed(page) => {
                    if let Some(m) = menu {
                        m.refresh(core, page);
                    }
                }
                Event::Status(_page, text) => {
                    if let Some(m) = menu {
                        m.feedback(&commands::line(&text));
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

fn follow_system_theme() {
    // GTK 3 tracks the desktop theme, but GNOME can change its dark preference separately.
    let gnome = std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|s| s.split(':').any(|part| part.eq_ignore_ascii_case("gnome")));
    if !gnome || std::env::var_os("GTK_THEME").is_some() {
        return;
    }
    let schema = gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup("org.gnome.desktop.interface", true))
        .filter(|schema| schema.has_key("color-scheme"));
    if let (Some(schema), Some(settings)) = (schema, gtk::Settings::default()) {
        gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None)
            .bind(
                "color-scheme",
                &settings,
                "gtk-application-prefer-dark-theme",
            )
            .get_only()
            .mapping(|value, _| Some((value.str()? == "prefer-dark").to_value()))
            .build();
    }
}

fn install_styles() {
    let Some(screen) = gdk::Screen::default() else {
        return;
    };
    // 一份样式表：共享的颜色定义与基础控件在前，各区域只补充各自的布局。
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

// Use an alpha mask so icons track GTK theme, focus and hover colours.
fn symbol(bytes: &'static [u8]) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_has_window(false);
    area.set_size_request(SYMBOL_SIZE, SYMBOL_SIZE);
    area.set_valign(Align::Center);
    area.set_halign(Align::Center);
    let pix = gtk::gdk_pixbuf::Pixbuf::from_read(bytes).expect("UI symbol");
    let scale = f64::from(SYMBOL_SIZE) / f64::from(pix.width());
    let mask = pix
        .create_surface(1, None::<&gtk::gdk::Window>)
        .expect("symbol mask");
    area.connect_draw(move |widget, cr| {
        let color = widget.style_context().color(widget.state_flags());
        cr.set_source_rgba(color.red(), color.green(), color.blue(), color.alpha());
        cr.scale(scale, scale);
        let _ = cr.mask_surface(&mask, 0., 0.);
        gtk::glib::Propagation::Stop
    });
    area
}

fn moving_panel(window: &gtk::Window) -> bool {
    let display = window.display();
    let Some(pointer) = display.default_seat().and_then(|s| s.pointer()) else {
        return false;
    };
    if display.type_().name() != "GdkWaylandDisplay" {
        return display.device_is_grabbed(&pointer);
    }
    // Wayland keeps the moving toplevel activated while the compositor owns
    // keyboard focus. The pointer may already be well outside the handle.
    window.window().is_some_and(|surface| {
        surface.state().contains(gdk::WindowState::FOCUSED)
            && surface
                .device_position(&pointer)
                .3
                .contains(gdk::ModifierType::BUTTON1_MASK)
    })
}

fn drag_handle(window: &gtk::Window) -> gtk::EventBox {
    // Make the full top inset draggable, keeping the search entry and filter independent.
    let drag = gtk::EventBox::new();
    drag.set_height_request(super::DRAG_HEIGHT);
    drag.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
    let grip = gtk::Box::new(Vertical, 0);
    class(&grip, "ds-grip");
    grip.set_halign(Align::Center);
    grip.set_valign(Align::Center);
    drag.add(&grip);
    drag.connect_realize(|area| {
        if let Some(surface) = area.window() {
            surface.set_cursor(gdk::Cursor::from_name(&area.display(), "grab").as_ref());
        }
    });
    let weak = window.downgrade();
    drag.connect_button_press_event(move |_, event| {
        if event.button() == 1 {
            if let Some(window) = weak.upgrade() {
                let (x, y) = event.root();
                window.begin_move_drag(1, x as i32, y as i32, event.time());
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    drag
}

impl Menu {
    fn new(core: &Arc<Core>) -> Self {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("SyncWave");
        window.set_decorated(false);
        window.set_resizable(false);
        window.set_skip_taskbar_hint(true);
        window.set_skip_pager_hint(true);
        window.set_keep_above(true);
        window.set_default_size(super::PANEL_W, -1);
        class(&window, "ds-window");
        window.connect_focus_out_event(|window, _| {
            // A window move temporarily takes keyboard focus. Check the grab
            // before the idle callback, since the button may be up by then.
            if moving_panel(window) {
                return glib::Propagation::Proceed;
            }
            let weak = window.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(w) = weak.upgrade() {
                    if !w.is_active() && w.group().and_then(|g| g.current_grab()).is_none() {
                        w.close();
                    }
                }
            });
            glib::Propagation::Proceed
        });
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
                    state
                        .as_ref()
                        .and_then(|desktop| desktop.menu.as_ref())
                        .is_some_and(|m| m.settings.escape() || m.history.escape())
                });
                if !cancelled {
                    win.close();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.connect_destroy(|win| {
            DESKTOP.with(|d| {
                if let Some(desktop) = d.borrow_mut().as_mut() {
                    if desktop.menu.as_ref().is_some_and(|m| &m.window == win) {
                        desktop.menu.take();
                    }
                }
            });
        });
        let overlay = gtk::Overlay::new();
        window.add(&overlay);
        let root = gtk::Box::new(Vertical, 0);
        // The scrollbar lives at the edge. Section content has its own inset.
        root.set_margin_start(2);
        root.set_margin_end(2);
        root.set_margin_bottom(6);
        overlay.add(&root);
        root.add(&drag_handle(&window));
        let clips = Section::new();
        let devices = Section::new();
        let history = history::History::new(&window, &clips.list, &root);
        let settings = settings::Settings::new(core, &devices.list, &root);
        let status = label("");
        class(&status, "ds-toast");
        status.set_halign(Align::Center);
        status.set_valign(Align::End);
        status.set_margin_bottom(14);
        status.set_hexpand(false);
        status.set_max_width_chars(40);
        status.set_no_show_all(true);
        overlay.add_overlay(&status);
        overlay.set_overlay_pass_through(&status, true);
        Self {
            window,
            clips,
            devices,
            settings,
            history,
            status,
            toast: None,
        }
    }

    fn center(&self, point: Option<(i32, i32)>) {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        // Wayland places top-level windows itself. Leave the native backend in use.
        if display.type_().name() == "GdkWaylandDisplay" {
            return;
        }
        let pointer = display.default_seat().and_then(|s| s.pointer()).map(|p| {
            let (_, x, y) = p.position();
            (x, y)
        });
        let (x, y) = point.or(pointer).unwrap_or((0, 0));
        let Some(monitor) = display.monitor_at_point(x, y) else {
            return;
        };
        let area = monitor.workarea();
        let (_, size) = self.window.preferred_size();
        let (x, y) = super::centered_origin(
            (area.x(), area.y(), area.width(), area.height()),
            size.width.max(super::PANEL_W),
            size.height,
        );
        self.window.move_(x, y);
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
        let scale = self.window.scale_factor();
        match page {
            Page::History => {
                self.clips.refresh(core, page, scale);
                self.history.filter(&self.clips.rows);
            }
            Page::Settings => {
                self.devices.refresh(core, page, scale);
                self.settings.refresh(
                    core,
                    &self.devices.list,
                    self.devices.rows.first().map(|(row, _)| row),
                );
            }
        }
    }
}

impl Section {
    fn new() -> Self {
        Self {
            list: gtk::Box::new(Vertical, 0),
            rows: vec![],
        }
    }
    fn refresh(&mut self, core: &Arc<Core>, page: Page, scale: i32) {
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
                let w: gtk::Widget = match page {
                    Page::Settings => settings::device(core, &row).upcast(),
                    Page::History => history::item(core, &row, scale).upcast(),
                };
                self.list.add(&w);
                w.show_all();
                w
            };
            self.list.reorder_child(&widget, index as i32);
            self.rows.insert(index, (row, widget));
        }
    }
}
