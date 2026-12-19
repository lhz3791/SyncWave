//! Linux StatusNotifierItem + 静态 DBusMenu。只使用 GLib 事件循环，
//! 不需要 AppIndicator 运行库、额外的轮询线程或已经初始化的 GTK 显示连接。
use super::{post, Event, Page};
use gtk::{
    gio,
    glib::{
        self,
        variant::{ObjectPath, ToVariant},
        Variant,
    },
};
use std::collections::BTreeMap;

const ITEM: &str = "org.kde.StatusNotifierItem";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const MENU: &str = "com.canonical.dbusmenu";
const PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/Menu";
const XML: &str = include_str!("status_notifier.xml");
const LABELS: [&str; 4] = ["剪贴板", "设置", "检查更新", "退出"];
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
    bus.register_object(
        PATH,
        &xml.lookup_interface(ITEM).unwrap(),
        |_, _, _, _, method, _, reply| {
            if method == "Activate" {
                post(Event::Open(Page::History));
            }
            if method == "SecondaryActivate" {
                post(Event::Open(Page::Settings));
            }
            reply.return_value(None);
        },
        move |_, _, _, _, key| match key {
            "Category" => "ApplicationStatus".to_variant(),
            "Id" => "syncwave".to_variant(),
            "Title" => "SyncWave 同频".to_variant(),
            "Status" => "Active".to_variant(),
            "WindowId" => 0u32.to_variant(),
            "IconPixmap" => icon.clone(),
            "ItemIsMenu" => true.to_variant(),
            "Menu" => ObjectPath::try_from(MENU_PATH).unwrap().to_variant(),
            _ => "".to_variant(),
        },
        |_, _, _, _, _, _| false,
    )?;
    bus.register_object(
        MENU_PATH,
        &xml.lookup_interface(MENU).unwrap(),
        |_, _, _, _, method, args, reply| {
            if let Some(value) = menu_call(method, &args) {
                reply.return_value(Some(&value));
            } else {
                reply.return_dbus_error(
                    "org.freedesktop.DBus.Error.InvalidArgs",
                    "Unknown menu item",
                );
            }
        },
        |_, _, _, _, key| match key {
            "Version" => 3u32.to_variant(),
            "TextDirection" => "ltr".to_variant(),
            "IconThemePath" => Vec::<String>::new().to_variant(),
            _ => "normal".to_variant(),
        },
        |_, _, _, _, _, _| false,
    )?;
    // Shell 重启、登录时托盘扩展延迟加载均由 NameOwnerChanged 重新注册。
    gio::bus_watch_name_on_connection(
        &bus,
        WATCHER,
        gio::BusNameWatcherFlags::NONE,
        |bus, _, _| {
            call(
                &bus,
                WATCHER,
                "/StatusNotifierWatcher",
                "RegisterStatusNotifierItem",
                (PATH,).to_variant(),
            )
        },
        |_, _| log::debug!("等待桌面 StatusNotifierWatcher"),
    );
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

fn properties(id: i32) -> Option<Properties> {
    if id == 0 {
        return Some(Properties::from([(
            "children-display".into(),
            "submenu".to_variant(),
        )]));
    }
    let label = LABELS.get(usize::try_from(id).ok()?.checked_sub(1)?)?;
    Some(Properties::from([
        ("label".into(), label.to_variant()),
        ("enabled".into(), true.to_variant()),
        ("visible".into(), true.to_variant()),
    ]))
}

fn event(id: i32, kind: &str) -> bool {
    let e = match id {
        1 => Event::Open(Page::History),
        2 => Event::Open(Page::Settings),
        3 => Event::CheckUpdate,
        4 => Event::Quit,
        _ => return false,
    };
    if kind == "clicked" {
        post(e);
    }
    true
}

fn menu_call(method: &str, args: &Variant) -> Option<Variant> {
    let id = || args.child_value(0).get::<i32>();
    Some(match method {
        "GetLayout" => {
            let root = id()?;
            let mut items = Vec::new();
            if root == 0 && args.child_value(1).get::<i32>()? != 0 {
                for i in 1..=LABELS.len() as i32 {
                    items.push((i, properties(i)?, Vec::<Variant>::new()).to_variant());
                }
            }
            (1u32, (root, properties(root)?, items)).to_variant()
        }
        "GetGroupProperties" => {
            let mut ids = args.child_value(0).get::<Vec<i32>>()?;
            if ids.is_empty() {
                ids.extend(0..=LABELS.len() as i32);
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
            event(id()?, args.child_value(1).str()?);
            ().to_variant()
        }
        "EventGroup" => {
            let events = args
                .child_value(0)
                .get::<Vec<(i32, String, Variant, u32)>>()?;
            let errors = events
                .into_iter()
                .filter_map(|(i, kind, _, _)| (!event(i, &kind)).then_some(i))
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
    fn static_menu_matches_dbusmenu_signature() {
        let args = (0i32, -1i32, Vec::<String>::new()).to_variant();
        let reply = menu_call("GetLayout", &args).unwrap();
        assert_eq!(reply.type_().as_str(), "(u(ia{sv}av))");
        assert_eq!(reply.child_value(1).child_value(2).n_children(), 4);
        assert!(properties(i32::MIN).is_none());
    }
}
