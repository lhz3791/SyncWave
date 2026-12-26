//! Linux StatusNotifierItem + 仅含退出操作的 DBusMenu。只使用 GLib 事件循环，
//! 不需要 AppIndicator 运行库、额外的轮询线程或已经初始化的 GTK 显示连接。
use super::{post, Event};
use crate::i18n::tr;
use gtk::{
    gio,
    glib::{
        self,
        variant::{ObjectPath, ToVariant},
        Variant,
    },
};
use std::{cell::RefCell, collections::BTreeMap};

const ITEM: &str = "org.kde.StatusNotifierItem";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const MENU: &str = "com.canonical.dbusmenu";
const PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/Menu";
const XML: &str = include_str!("status_notifier.xml");

type Properties = BTreeMap<String, Variant>;

pub(super) fn install() -> Result<gio::DBusConnection, glib::Error> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    bus.set_exit_on_close(false);
    let xml = gio::DBusNodeInfo::for_xml(XML)?;
    let mut pixels = image::load_from_memory(include_bytes!("../../icons/32x32.png"))
        .expect("内嵌图标")
        .into_rgba8();
    for p in pixels.pixels_mut() {
        p.0.rotate_right(1);
    } // ARGB, network byte order
    let icon = vec![(
        pixels.width() as i32,
        pixels.height() as i32,
        pixels.into_raw(),
    )]
    .to_variant();
    bus.register_object(PATH, &xml.lookup_interface(ITEM).unwrap())
        .method_call(|_, _, _, _, method, args, reply| {
            if let Some((x, y)) = args.get::<(i32, i32)>() {
                match method {
                    "Activate" | "SecondaryActivate" => post(Event::Tray(x, y)),
                    "ContextMenu" => post(Event::ContextMenu),
                    _ => {}
                }
            }
            reply.return_value(None);
        })
        .property(move |_, _, _, _, key| match key {
            "Category" => "ApplicationStatus".to_variant(),
            "Id" => "syncwave".to_variant(),
            "Title" => tr("SyncWave 同频", "SyncWave").to_variant(),
            "Status" => "Active".to_variant(),
            "WindowId" => 0i32.to_variant(),
            "IconPixmap" => icon.clone(),
            "ItemIsMenu" => false.to_variant(),
            "Menu" => ObjectPath::try_from(MENU_PATH).unwrap().to_variant(),
            _ => "".to_variant(),
        })
        .build()?;
    bus.register_object(MENU_PATH, &xml.lookup_interface(MENU).unwrap())
        .method_call(move |_, sender, _, _, method, args, reply| {
            let trusted = HOSTS.with(|hosts| {
                sender.is_some_and(|s| hosts.borrow().values().any(|owner| owner == s))
            });
            let result = menu_call(method, &args, trusted);
            if let Some(value) = result {
                reply.return_value(Some(&value));
            } else {
                reply.return_dbus_error(
                    "org.freedesktop.DBus.Error.InvalidArgs",
                    "Unknown menu item",
                );
            }
        })
        .property(|_, _, _, _, key| match key {
            "Version" => 3u32.to_variant(),
            "TextDirection" => "ltr".to_variant(),
            "IconThemePath" => Vec::<String>::new().to_variant(),
            _ => "normal".to_variant(),
        })
        .build()?;
    // Shell 重启、登录时托盘扩展延迟加载均由 NameOwnerChanged 重新注册。
    for service in [WATCHER, "org.gnome.Shell", "org.kde.plasmashell"] {
        gio::bus_watch_name_on_connection(
            &bus,
            service,
            gio::BusNameWatcherFlags::NONE,
            |bus, service, owner| {
                HOSTS.with(|t| {
                    t.borrow_mut().insert(service.into(), owner.into());
                });
                if service != WATCHER {
                    return;
                }
                call(
                    &bus,
                    WATCHER,
                    "/StatusNotifierWatcher",
                    "RegisterStatusNotifierItem",
                    (PATH,).to_variant(),
                )
            },
            |_, service| {
                HOSTS.with(|t| {
                    t.borrow_mut().remove(service);
                })
            },
        );
    }
    Ok(bus)
}

fn call(bus: &gio::DBusConnection, service: &str, path: &str, method: &str, args: Variant) {
    bus.call(
        Some(service),
        path,
        service,
        method,
        Some(&args),
        None,
        gio::DBusCallFlags::NONE,
        3000,
        gio::Cancellable::NONE,
        |r| {
            if let Err(e) = r {
                log::warn!("桌面 D-Bus 调用失败: {e}");
            }
        },
    );
}

pub(super) fn notify(bus: &gio::DBusConnection, title: &str, body: &str) {
    let text = glib::markup_escape_text(&crate::commands::line(body));
    call(
        bus,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "Notify",
        (
            "SyncWave",
            0u32,
            "syncwave",
            title,
            text.as_str(),
            Vec::<String>::new(),
            Properties::new(),
            -1i32,
        )
            .to_variant(),
    );
}

thread_local! {
    static HOSTS: RefCell<BTreeMap<String,String>> = const { RefCell::new(BTreeMap::new()) };
}

const QUIT: i32 = 1;

fn properties(id: i32) -> Option<Properties> {
    match id {
        0 => Some(Properties::from([(
            "children-display".into(),
            "submenu".to_variant(),
        )])),
        QUIT => Some(Properties::from([
            ("label".into(), tr("退出", "Quit").to_variant()),
            ("enabled".into(), true.to_variant()),
            ("visible".into(), true.to_variant()),
        ])),
        _ => None,
    }
}

fn event(id: i32, kind: &str, trusted: bool) -> bool {
    if id == QUIT && kind == "clicked" {
        if !trusted {
            return false;
        }
        post(Event::Quit);
    }
    matches!(id, 0 | QUIT)
}

// Never export clipboard summaries, settings or device names to the shell.
fn menu_call(method: &str, args: &Variant, trusted: bool) -> Option<Variant> {
    let id = || args.child_value(0).get::<i32>();
    Some(match method {
        "GetLayout" => {
            let root = id()?;
            let mut children = Vec::new();
            if root == 0 && args.child_value(1).get::<i32>()? != 0 {
                children.push((QUIT, properties(QUIT)?, Vec::<Variant>::new()).to_variant());
            }
            (1u32, (root, properties(root)?, children)).to_variant()
        }
        "GetGroupProperties" => {
            let mut ids = args.child_value(0).get::<Vec<i32>>()?;
            if ids.is_empty() {
                ids.extend([0, QUIT]);
            }
            (ids.into_iter()
                .filter_map(|i| Some((i, properties(i)?)))
                .collect::<Vec<_>>(),)
                .to_variant()
        }
        "GetProperty" => (properties(id()?)?.remove(args.child_value(1).str()?)?,).to_variant(),
        "AboutToShow" => (false,).to_variant(),
        "AboutToShowGroup" => (Vec::<i32>::new(), Vec::<i32>::new()).to_variant(),
        "Event" => {
            event(id()?, args.child_value(1).str()?, trusted);
            ().to_variant()
        }
        "EventGroup" => {
            let events = args
                .child_value(0)
                .get::<Vec<(i32, String, Variant, u32)>>()?;
            let errors = events
                .into_iter()
                .filter_map(|(i, kind, _, _)| (!event(i, &kind, trusted)).then_some(i))
                .collect::<Vec<_>>();
            (errors,).to_variant()
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tray_context_menu_only_advertises_quit() {
        let args = (0i32, -1i32, Vec::<String>::new()).to_variant();
        let reply = menu_call("GetLayout", &args, true).unwrap();
        assert_eq!(reply.type_().as_str(), "(u(ia{sv}av))");
        let children = reply.child_value(1).child_value(2);
        assert_eq!(children.n_children(), 1);
        assert_eq!(
            properties(QUIT).unwrap()["label"].str(),
            Some(tr("退出", "Quit"))
        );
        assert!(properties(2).is_none());
        assert!(!event(QUIT, "clicked", false));
        assert!(!event(2, "clicked", true));
    }
}
