//! AppKit 状态栏和原生面板。对象只在主线程持有，后台任务通过主队列发事件。
use super::{settings_icon, Discovery, Event, Page, SYMBOL_SIZE};
use crate::i18n::tr;
use crate::{
    commands::{self, Action, DevicePlatform, Filter, Row, RowKind, Setting},
    state::Core,
};
use dispatch2::DispatchQueue;
use objc2::{
    define_class, msg_send,
    rc::{autoreleasepool, Retained},
    runtime::ProtocolObject,
    sel, AllocAnyThread, DefinedClass, MainThreadOnly,
};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSData, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSRectEdge, NSSize, NSString,
};
use std::{
    cell::{OnceCell, RefCell},
    sync::Arc,
};

thread_local! {
    static TARGET: OnceCell<Retained<Target>> = const { OnceCell::new() };
}

struct Desktop {
    item: Retained<NSStatusItem>,
    popover: Retained<NSPopover>,
    core: Arc<Core>,
    panels: RefCell<[Option<Panel>; 2]>,
    /// 打开“更多”菜单时的操作快照；菜单项只保存快照中的序号。
    menu: RefCell<Vec<(Page, Action)>>,
}

struct DownloadSlot {
    body: NSTrackingRectTag,
    row: NSTrackingRectTag,
    cloud: Retained<NSButton>,
    more: Retained<NSButton>,
}

struct Panel {
    view: Retained<NSView>,
    search: Option<(Retained<NSSearchField>, Retained<NSPopUpButton>)>,
    local: Option<Retained<NSButton>>,
    dot: Option<Retained<NSImageView>>,
    switches: Vec<Retained<NSSwitch>>,
    scroll: Retained<NSScrollView>,
    status: Retained<NSTextField>,
    rows: Vec<Row>,
    actions: Vec<Action>,
    downloads: Vec<DownloadSlot>,
    _discovery: Option<Discovery>,
}

const RENAME: isize = 1;
const FOLDER: isize = 2;
const DISCOVER: isize = 3;
const UPGRADE: isize = 5;
const QUIT: isize = 6;
const OPTIONS: isize = 10;
const ROWS: isize = 100;
const MORE: isize = 10_000;
// 历史单行展示，设备行留出核对配对信息的空间。
const M: f64 = 16.;
const CLIP_H: f64 = 36.;
const STRIP_H: f64 = 46.;

define_class!(
    // SAFETY: NSObject 子类，只在 AppKit 主线程使用，selector 与下方注册的签名一致。
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Desktop]
    struct Target;
    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSPopoverDelegate for Target {
        #[unsafe(method(popoverDidClose:))]
        fn closed(&self, _note: &NSNotification) {
            self.ivars().panels.take();
            self.ivars().popover.setContentViewController(None);
            self.ivars().menu.borrow_mut().clear();
        }
    }

    impl Target {
        #[unsafe(method(toggleMenu:))]
        fn toggle_menu(&self, sender: &NSButton) {
            let mtm = self.mtm();
            let app = NSApplication::sharedApplication(mtm);
            if let Some(event) = app.currentEvent().filter(|e| {
                e.r#type() == NSEventType::RightMouseUp ||
                    (e.r#type() == NSEventType::LeftMouseUp &&
                     e.modifierFlags().contains(NSEventModifierFlags::Control))
            }) {
                self.ivars().popover.close();
                let menu = NSMenu::new(mtm);
                let quit = NSMenuItem::new(mtm);
                quit.setTitle(&ns(tr("退出", "Quit")));
                // SAFETY: NSApplication handles terminate: for the lifetime of this menu.
                unsafe {
                    quit.setTarget(Some(&app));
                    quit.setAction(Some(sel!(terminate:)));
                }
                menu.addItem(&quit);
                NSMenu::popUpContextMenu_withEvent_forView(&menu, &event, sender);
                return;
            }
            post(if self.ivars().popover.isShown() {
                Event::Dismiss
            } else {
                Event::Open(Page::History)
            });
        }

        #[unsafe(method(filterHistory:))]
        fn filter_history(&self, _sender: &NSControl) {
            post(Event::Changed(Page::History));
        }

        #[unsafe(method(togglePreference:))]
        fn toggle_preference(&self, sender: &NSSwitch) {
            let Some(key) = Setting::ALL.get((sender.tag() - OPTIONS) as usize) else {
                return;
            };
            commands::perform(
                &self.ivars().core,
                Page::Settings,
                Action::Toggle(*key, sender.state() != 0),
            );
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.update_download_slot(event.trackingNumber(), true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            self.update_download_slot(event.trackingNumber(), false);
        }

        #[unsafe(method(more:))]
        fn more(&self, sender: &NSButton) {
            let (page, detail, items) = {
                let panels = self.ivars().panels.borrow();
                let Some((page, p)) = [Page::History, Page::Settings]
                    .into_iter()
                    .find_map(|page| {
                        panels[page as usize]
                            .as_ref()
                            .filter(|p| sender.isDescendantOf(&p.view))
                            .map(|p| (page, p))
                    })
                else {
                    return;
                };
                let Some(row) = p.rows.get((sender.tag() - MORE) as usize) else {
                    return;
                };
                let items: Vec<_> = row
                    .buttons
                    .iter()
                    .filter(|(_, a)| !matches!(a, Action::Paste(_)))
                    .map(|(title, a)| (title.to_string(), a.clone()))
                    .collect();
                (page, row.detail.clone(), items)
            };
            let mtm = self.mtm();
            let menu = NSMenu::new(mtm);
            if page == Page::History {
                let source = NSMenuItem::new(mtm);
                source.setTitle(&ns(&detail));
                source.setEnabled(false);
                menu.addItem(&source);
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            }
            let mut snapshot = vec![];
            for (title, action) in items {
                let item = NSMenuItem::new(mtm);
                item.setTitle(&ns(&title));
                item.setTag(snapshot.len() as isize);
                // SAFETY: Target 在整个应用生命周期内由主线程持有。
                unsafe {
                    item.setTarget(Some(self));
                    item.setAction(Some(sel!(rowAction:)));
                }
                menu.addItem(&item);
                snapshot.push((page, action));
            }
            *self.ivars().menu.borrow_mut() = snapshot;
            let at = NSPoint::new(0., sender.bounds().size.height + 4.);
            menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(sender));
        }

        #[unsafe(method(rowAction:))]
        fn row_action(&self, item: &NSMenuItem) {
            let action = self.ivars().menu.borrow().get(item.tag() as usize).cloned();
            if let Some((page, action)) = action {
                commands::perform(&self.ivars().core, page, action);
            }
        }

        #[unsafe(method(press:))]
        fn press(&self, sender: &NSButton) {
            if sender.tag() == RENAME {
                self.rename_device();
                return;
            }
            let panels = self.ivars().panels.borrow();
            for page in [Page::History, Page::Settings] {
                let Some(p) = &panels[page as usize] else {
                    continue;
                };
                if !sender.isDescendantOf(&p.view) {
                    continue;
                }
                let action = match sender.tag() {
                    QUIT => {
                        post(Event::Quit);
                        return;
                    }
                    UPGRADE => {
                        post(Event::Upgrade);
                        return;
                    }
                    FOLDER => Action::ReceiveDir,
                    DISCOVER => Action::Discover,
                    tag if tag >= ROWS => {
                        let Some(action) = p.actions.get((tag - ROWS) as usize) else {
                            return;
                        };
                        action.clone()
                    }
                    _ => return,
                };
                if let Action::Paste(id) = &action {
                    if p.rows.iter().any(|r| &r.id == id && !r.kind.pending()) {
                        post(Event::Dismiss);
                    }
                }
                commands::perform(&self.ivars().core, page, action);
                break;
            }
        }
    }
);

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}
fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub(crate) fn run(
    core: Arc<Core>,
    initial: Option<Page>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mtm = MainThreadMarker::new().ok_or("AppKit 必须从主线程启动")?;
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        let this = Target::alloc(mtm).set_ivars(Desktop {
            item: item.clone(),
            popover: NSPopover::new(mtm),
            core: core.clone(),
            panels: RefCell::new([None, None]),
            menu: RefCell::new(vec![]),
        });
        // SAFETY: Desktop 已初始化，NSObject.init 不访问其他实例变量。
        let target: Retained<Target> = unsafe { msg_send![super(this), init] };
        TARGET.with(|t| {
            let _ = t.set(target.clone());
        });
        if let Some(button) = item.button(mtm) {
            let data = NSData::with_bytes(include_bytes!("../../icons/32x32.png"));
            if let Some(icon) = NSImage::initWithData(NSImage::alloc(), &data) {
                icon.setSize(NSSize::new(18., 18.));
                button.setImage(Some(&icon));
            } else {
                button.setTitle(&ns("SyncWave"));
            }
            button.setToolTip(Some(&ns(tr("SyncWave 同频", "SyncWave"))));
            let _ = button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
            // SAFETY: The status button sends itself to the process-lifetime target.
            unsafe {
                button.setTarget(Some(&target));
                button.setAction(Some(sel!(toggleMenu:)));
            }
        }
        let popover = &target.ivars().popover;
        popover.setBehavior(NSPopoverBehavior::Transient);
        popover.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        super::ready(&core, initial);
        app.run();
        bar.removeStatusItem(&item);
    });
    Ok(())
}

pub(super) fn post(event: Event) {
    DispatchQueue::main().exec_async(move || {
        autoreleasepool(|_| {
            TARGET.with(|slot| {
                if let Some(target) = slot.get() {
                    target.handle(event);
                }
            })
        })
    });
}

impl Target {
    fn update_download_slot(&self, tag: NSTrackingRectTag, entering: bool) {
        let Ok(panels) = self.ivars().panels.try_borrow() else {
            return;
        };
        let Some(panel) = &panels[Page::History as usize] else {
            return;
        };
        for slot in &panel.downloads {
            if (entering && tag == slot.body) || (!entering && tag == slot.row) {
                slot.cloud.setHidden(entering);
                slot.more.setHidden(!entering);
            }
        }
    }

    fn handle(&self, event: Event) {
        let mtm = self.mtm();
        let app = NSApplication::sharedApplication(mtm);
        match event {
            Event::Dismiss => self.ivars().popover.close(),
            Event::Open(page) => {
                let desktop = self.ivars();
                let Some(button) = desktop.item.button(mtm) else {
                    return;
                };
                if !desktop.popover.isShown() {
                    let root = NSView::initWithFrame(
                        NSView::alloc(mtm),
                        rect(
                            0.,
                            0.,
                            super::PANEL_W.into(),
                            (super::PANEL_H + super::SETTINGS_HEIGHT).into(),
                        ),
                    );
                    let mut sections = desktop.panels.borrow_mut();
                    for part in [Page::Settings, Page::History] {
                        let mut section = Panel::new(self, part);
                        section.refresh(self, part);
                        root.addSubview(&section.view);
                        sections[part as usize] = Some(section);
                    }
                    drop(sections);
                    let controller = NSViewController::new(mtm);
                    controller.setView(&root);
                    desktop.popover.setContentViewController(Some(&controller));
                    #[allow(deprecated)]
                    app.activateIgnoringOtherApps(true);
                    desktop.popover.showRelativeToRect_ofView_preferredEdge(
                        button.bounds(),
                        &button,
                        NSRectEdge::MinY,
                    );
                }
                if page == Page::History {
                    if let Some((search, _)) = desktop.panels.borrow()[0]
                        .as_ref()
                        .and_then(|p| p.search.as_ref())
                    {
                        if let Some(window) = search.window() {
                            window.makeFirstResponder(Some(search));
                        }
                    }
                }
            }
            Event::Changed(page) => {
                if let Some(p) = &mut self.ivars().panels.borrow_mut()[page as usize] {
                    p.refresh(self, page);
                }
            }
            Event::Status(page, text) => {
                if let Some(p) = &self.ivars().panels.borrow()[page as usize] {
                    let message = commands::line(&text);
                    p.status.setStringValue(&ns(&message));
                    p.status.setToolTip(Some(&ns(&message)));
                    if page == Page::Settings {
                        if let Ok(time) =
                            dispatch2::DispatchTime::try_from(std::time::Duration::from_secs(3))
                        {
                            let _ = DispatchQueue::main().after(time, move || {
                                TARGET.with(|slot| {
                                    if let Some(target) = slot.get() {
                                        if let Some(panel) =
                                            &target.ivars().panels.borrow()[page as usize]
                                        {
                                            if panel.status.stringValue().to_string() == message {
                                                panel.status.setStringValue(&ns(""));
                                                panel.status.setToolTip(None);
                                            }
                                        }
                                    }
                                })
                            });
                        }
                    }
                }
            }
            Event::Notice(title, text) => notify(&title, &text),
            Event::Upgrade => crate::update::upgrade(&self.ivars().core),
            Event::Quit => app.terminate(None),
        }
    }

    fn rename_device(&self) {
        let mtm = self.mtm();
        let core = &self.ivars().core;
        let title = tr("修改设备名称", "Rename this device");
        let value = core.config.get().device_name;
        let dialog = NSAlert::new(mtm);
        dialog.setMessageText(&ns(title));
        let field = NSTextField::textFieldWithString(&ns(&value), mtm);
        field.setFrame(rect(0., 0., 240., 26.));
        dialog.setAccessoryView(Some(&field));
        dialog.addButtonWithTitle(&ns(tr("保存", "Save")));
        dialog.addButtonWithTitle(&ns(tr("取消", "Cancel")));
        dialog.window().setInitialFirstResponder(Some(&field));
        if dialog.runModal() == NSAlertFirstButtonReturn {
            let input = field.stringValue().to_string();
            commands::perform(core, Page::Settings, Action::Rename(input));
        }
    }

    fn button(&self, parent: &NSView, frame: NSRect, title: &str, tag: isize) {
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns(title),
                Some(self),
                Some(sel!(press:)),
                self.mtm(),
            )
        };
        b.setFrame(frame);
        b.setTag(tag);
        parent.addSubview(&b);
    }

    /// 无边框按钮：`accent` 时使用主文字色，否则为透明点击区域。
    fn flat(
        &self,
        parent: &NSView,
        frame: NSRect,
        title: &str,
        tag: isize,
        accent: bool,
    ) -> Retained<NSButton> {
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns(title),
                Some(self),
                Some(sel!(press:)),
                self.mtm(),
            )
        };
        b.setBordered(false);
        if accent {
            b.setContentTintColor(Some(&NSColor::labelColor()));
        }
        b.setFrame(frame);
        b.setTag(tag);
        parent.addSubview(&b);
        b
    }
}

#[allow(deprecated)]
fn notify(title: &str, body: &str) {
    use objc2_foundation::{NSUserNotification, NSUserNotificationCenter};
    let notification = NSUserNotification::new();
    notification.setTitle(Some(&ns(title)));
    notification.setInformativeText(Some(&ns(body)));
    NSUserNotificationCenter::defaultUserNotificationCenter().deliverNotification(&notification);
}

fn label(
    parent: &NSView,
    frame: NSRect,
    value: &str,
    mtm: MainThreadMarker,
) -> Retained<NSTextField> {
    let text = NSTextField::labelWithString(&ns(value), mtm);
    text.setFrame(frame);
    text.setUsesSingleLineMode(true);
    text.setToolTip(Some(&ns(value)));
    parent.addSubview(&text);
    text
}

/// 次要文字：小号、次级颜色。
fn muted(
    parent: &NSView,
    frame: NSRect,
    value: &str,
    mtm: MainThreadMarker,
) -> Retained<NSTextField> {
    let text = label(parent, frame, value, mtm);
    text.setTextColor(Some(&NSColor::secondaryLabelColor()));
    text.setFont(Some(&NSFont::systemFontOfSize(12.)));
    text
}

fn template(bytes: &[u8], description: &str) -> Retained<NSImage> {
    let data = NSData::with_bytes(bytes);
    let image = NSImage::initWithData(NSImage::alloc(), &data).expect("settings symbol");
    let size = f64::from(SYMBOL_SIZE);
    image.setSize(NSSize::new(size, size));
    image.setTemplate(true);
    image.setAccessibilityDescription(Some(&ns(description)));
    image
}

fn device_icon(button: &NSButton, platform: DevicePlatform, online: bool, tip: &str) {
    button_icon(button, platform.symbol(), tip);
    let color = if online {
        NSColor::labelColor()
    } else {
        NSColor::systemGrayColor()
    };
    button.setContentTintColor(Some(&color));
}

fn button_icon(button: &NSButton, bytes: &[u8], title: &str) {
    button.setImage(Some(&template(bytes, title)));
    button.setImagePosition(NSCellImagePosition::ImageOnly);
    button.setToolTip(Some(&ns(title)));
}

fn rule(parent: &NSView, x: f64, y: f64, width: f64, mtm: MainThreadMarker) {
    let line = NSBox::initWithFrame(NSBox::alloc(mtm), rect(x, y, width, 1.));
    line.setBoxType(NSBoxType::Separator);
    parent.addSubview(&line);
}

fn symbol(kind: RowKind) -> &'static str {
    match kind {
        RowKind::Device { .. } | RowKind::Pairing => "desktopcomputer",
        RowKind::Link => "link",
        RowKind::Path => "folder",
        RowKind::Image { .. } => "photo",
        RowKind::Files { .. } => "doc",
        RowKind::Text => "text.alignleft",
    }
}

fn glyph(parent: &NSView, frame: NSRect, name: &str, mtm: MainThreadMarker) {
    if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)
    {
        let icon = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
        icon.setImage(Some(&img));
        icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        parent.addSubview(&icon);
    }
}

impl Panel {
    fn new(target: &Target, page: Page) -> Self {
        let mtm = target.mtm();
        let core = &target.ivars().core;
        let w = f64::from(page.width());
        let height = f64::from(page.height());
        let fy = |top: f64, h: f64| height - top - h;
        let offset = if page == Page::History {
            f64::from(super::SETTINGS_HEIGHT)
        } else {
            0.
        };
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., offset, w, height));
        let mut search = None;
        let mut local = None;
        let mut dot = None;
        let mut switches = vec![];
        let width = w - 2. * M;
        let scroll_frame = if page == Page::Settings {
            let cfg = core.config.get();
            rule(&view, M, fy(0., 1.), width, mtm);
            let folder = target.flat(&view, rect(M, fy(114., 28.), 28., 28.), "", FOLDER, false);
            button_icon(
                &folder,
                settings_icon(&Action::ReceiveDir).unwrap(),
                &super::folder_tip(&cfg.receive_dir),
            );
            let quit = target.flat(
                &view,
                rect(w - M - 28., fy(114., 28.), 28., 28.),
                "",
                QUIT,
                false,
            );
            let title = ns(tr("退出", "Quit"));
            if let Some(power) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &ns("power"),
                Some(&title),
            ) {
                quit.setImage(Some(&power));
                quit.setImagePosition(NSCellImagePosition::ImageOnly);
            } else {
                quit.setTitle(&title);
            }
            quit.setToolTip(Some(&title));
            let this = target.flat(&view, rect(M, fy(9., 28.), 28., 28.), "", RENAME, true);
            local = Some(this);
            let find = target.flat(
                &view,
                rect(w - M - 28., fy(8., 28.), 28., 28.),
                "",
                DISCOVER,
                true,
            );
            button_icon(
                &find,
                settings_icon(&Action::Discover).unwrap(),
                tr("查找设备", "Find devices"),
            );
            rule(&view, M, fy(46., 1.), width, mtm);
            for (i, key) in Setting::ALL.into_iter().enumerate() {
                let pitch = (width + 16.) / 2.;
                let left = M + pitch * (i % 2) as f64;
                let top = 49. + 26. * (i / 2) as f64;
                let enabled = key.available();
                let b = NSSwitch::initWithFrame(
                    NSSwitch::alloc(mtm),
                    rect(left + pitch - 50., fy(top + 2., 22.), 34., 22.),
                );
                b.setControlSize(NSControlSize::Small);
                b.setToolTip(Some(&ns(key.title())));
                let title = target.flat(
                    &view,
                    rect(left, fy(top, 26.), pitch - 54., 26.),
                    key.title(),
                    OPTIONS + i as isize,
                    false,
                );
                title.setAlignment(NSTextAlignment::Left);
                title.setEnabled(enabled);
                // SAFETY: The menu retains both controls. Label clicks activate
                // the switch, whose target receives the resulting state.
                unsafe {
                    title.setTarget(Some(&b));
                    title.setAction(Some(sel!(performClick:)));
                    b.setTarget(Some(target));
                    b.setAction(Some(sel!(togglePreference:)));
                }
                if !enabled {
                    let hint = ns(if key == Setting::Tailscale {
                        tr(
                            "未找到 Tailscale，请先安装后重新打开菜单",
                            "Install Tailscale, then reopen the menu.",
                        )
                    } else {
                        tr(
                            "多实例调试时无法修改开机启动",
                            "Login settings are unavailable in multi-instance mode.",
                        )
                    });
                    title.setToolTip(Some(&hint));
                    b.setToolTip(Some(&hint));
                }
                b.setTag(OPTIONS + i as isize);
                b.setState(key.get(&cfg) as isize);
                b.setEnabled(enabled);
                view.addSubview(&b);
                switches.push(b);
            }

            rule(&view, M, fy(106., 1.), width, mtm);
            let version = target.flat(
                &view,
                rect(w - M - 108., fy(114., 28.), 68., 28.),
                super::VERSION,
                UPGRADE,
                false,
            );
            version.setFont(Some(&NSFont::systemFontOfSize(12.)));
            let marker = NSImageView::initWithFrame(
                NSImageView::alloc(mtm),
                rect(w - M - 40., fy(124., 8.), 8., 8.),
            );
            let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &ns("circle.fill"),
                None,
            );
            marker.setImage(image.as_deref());
            marker.setContentTintColor(Some(&NSColor::labelColor()));
            marker.setHidden(true);
            view.addSubview(&marker);
            dot = Some(marker);
            rect(M + 34., fy(0., STRIP_H), width - 68., STRIP_H)
        } else {
            let entry = NSSearchField::initWithFrame(
                NSSearchField::alloc(mtm),
                rect(M, fy(8., 26.), width - 84., 26.),
            );
            entry.setPlaceholderString(Some(&ns(tr("搜索内容或设备", "Search clips or devices"))));
            entry.setSendsSearchStringImmediately(true);
            let kind = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                rect(w - M - 80., fy(8., 26.), 80., 26.),
                false,
            );
            for (_, title) in Filter::tabs() {
                kind.addItemWithTitle(&ns(title));
            }
            // SAFETY: Both controls send filterHistory: to the main-thread target.
            unsafe {
                entry.setTarget(Some(target));
                entry.setAction(Some(sel!(filterHistory:)));
                kind.setTarget(Some(target));
                kind.setAction(Some(sel!(filterHistory:)));
            }
            view.addSubview(&entry);
            view.addSubview(&kind);
            search = Some((entry, kind));
            rule(&view, M, fy(40., 1.), width, mtm);
            rect(M, fy(44., 5. * CLIP_H), width, 5. * CLIP_H)
        };
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), scroll_frame);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(page == Page::History);
        scroll.setHasHorizontalScroller(page == Page::Settings);
        scroll.setAutohidesScrollers(true);
        view.addSubview(&scroll);
        let status_frame = if page == Page::Settings {
            rect(M + 34., fy(118., 20.), width - 144., 20.)
        } else {
            rect(M, fy(228., 20.), width, 20.)
        };
        let status = muted(&view, status_frame, "", mtm);
        Self {
            view,
            search,
            local,
            dot,
            switches,
            scroll,
            status,
            rows: vec![],
            actions: vec![],
            downloads: vec![],
            _discovery: (page == Page::Settings).then(|| Discovery::start(core)),
        }
    }

    fn refresh(&mut self, target: &Target, page: Page) {
        let mtm = target.mtm();
        let core = &target.ivars().core;
        if !self.switches.is_empty() {
            let cfg = core.config.get();
            if let Some(dot) = &self.dot {
                dot.setHidden(!crate::update::available());
            }
            if let Some(local) = &self.local {
                device_icon(
                    local,
                    DevicePlatform::MacOS,
                    true,
                    &super::local_tip(&cfg.device_name),
                );
            }
            for (key, b) in Setting::ALL.into_iter().zip(&self.switches) {
                b.setState(key.get(&cfg) as isize);
            }
        }
        let mut rows = commands::rows(core, page);
        if let Some((entry, kind)) = &self.search {
            let query = entry.stringValue().to_string().trim().to_lowercase();
            let filter = Filter::tabs()
                .get(kind.indexOfSelectedItem() as usize)
                .map(|(f, _)| *f)
                .unwrap_or_default();
            rows.retain(|row| filter.includes(row, &query));
        }
        if self.rows == rows && self.scroll.documentView().is_some() {
            return;
        }
        let clip = self.scroll.contentView();
        let viewport = clip.bounds();
        let offset = self
            .scroll
            .documentView()
            .map(|v| (v.frame().size.height - viewport.origin.y - viewport.size.height).max(0.))
            .unwrap_or_default();
        let history = page == Page::History;
        let strip = !history && !rows.first().is_some_and(|r| r.kind == RowKind::Pairing);
        let row_h = if history { CLIP_H } else { STRIP_H };
        if !history {
            self.scroll.setHasHorizontalScroller(strip);
            self.scroll.setHasVerticalScroller(!strip);
        }
        let size = self.scroll.contentSize();
        let (width, height) = if strip {
            (size.width.max(6. + rows.len() as f64 * 32.), size.height)
        } else {
            (size.width, (rows.len() as f64 * row_h).max(size.height))
        };
        let doc = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., width, height));
        if history && rows.is_empty() {
            muted(
                &doc,
                rect(0., height - 32., width, 20.),
                tr("复制后，内容会显示在这里", "Copied items will appear here"),
                mtm,
            );
        }
        if strip && !rows.is_empty() {
            let divider =
                NSBox::initWithFrame(NSBox::alloc(mtm), rect(0., (height - 16.) / 2., 1., 16.));
            divider.setBoxType(NSBoxType::Separator);
            doc.addSubview(&divider);
        }
        self.actions.clear();
        self.downloads.clear();
        for (index, row) in rows.iter().enumerate() {
            if let RowKind::Device { platform, online } = row.kind {
                let peer = target.flat(
                    &doc,
                    rect(6. + index as f64 * 32., (height - 28.) / 2., 28., 28.),
                    "",
                    MORE + index as isize,
                    false,
                );
                device_icon(
                    &peer,
                    platform,
                    online,
                    &format!("{}\n{}", row.title, row.detail),
                );
                // SAFETY: more: receives the same NSButton and uses its row tag.
                unsafe {
                    peer.setAction(Some(sel!(more:)));
                }
                continue;
            }
            let y = height - (index + 1) as f64 * row_h;
            // 所有按钮的操作按行内顺序保存，序号即视图标签。
            let first = self.actions.len() as isize;
            self.actions
                .extend(row.buttons.iter().map(|(_, a)| a.clone()));
            let mut right = width - 4.;
            let mut click = None;
            if history {
                // SAFETY: Target 在整个应用生命周期内由主线程持有，selector 接收 NSButton。
                let more = unsafe {
                    NSButton::buttonWithTitle_target_action(
                        &ns("⋯"),
                        Some(target),
                        Some(sel!(more:)),
                        mtm,
                    )
                };
                if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &ns("ellipsis"),
                    Some(&ns(tr("更多操作", "More actions"))),
                ) {
                    more.setImage(Some(&img));
                }
                more.setBordered(false);
                more.setFrame(rect(right - 28., y + 4., 28., 28.));
                more.setTag(MORE + index as isize);
                more.setToolTip(Some(&ns(tr("更多操作", "More actions"))));
                doc.addSubview(&more);
                right -= 36.;
                if row.awaiting_download() {
                    let cloud = target.flat(&doc, more.frame(), "", ROWS + first, false);
                    button_icon(&cloud, super::PENDING_ICON, row.buttons[0].0);
                    cloud.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
                    more.setHidden(true);
                    // Entering the body reveals More until the pointer leaves the
                    // entire row. A direct click on the cloud still downloads.
                    // SAFETY: Target owns the panel and handles both tracking events.
                    let track = |w| unsafe {
                        doc.addTrackingRect_owner_userData_assumeInside(
                            rect(0., y, w, row_h),
                            target,
                            std::ptr::null_mut(),
                            false,
                        )
                    };
                    self.downloads.push(DownloadSlot {
                        body: track(right),
                        row: track(width),
                        cloud,
                        more,
                    });
                }
            }
            for (k, (title, action)) in row.buttons.iter().enumerate().rev() {
                if history {
                    if matches!(action, Action::Paste(_)) {
                        click = Some((first + k as isize, right));
                    }
                    continue;
                }
                let w = if crate::i18n::english() { 72. } else { 62. };
                right -= w;
                target.button(
                    &doc,
                    rect(right, y + (row_h - 32.) / 2., w, 32.),
                    title,
                    ROWS + first + k as isize,
                );
                right -= 4.;
            }
            if !history {
                label(&doc, rect(0., y + 23., right, 20.), &row.title, mtm)
                    .setToolTip(Some(&ns(&row.detail)));
                muted(&doc, rect(0., y + 5., right, 16.), super::pin_hint(), mtm)
                    .setToolTip(Some(&ns(&row.detail)));
                continue;
            }
            let tile = rect(0., y + 8., 20., 20.);
            let thumb = row.thumb.as_ref().and_then(|path| {
                NSImage::initWithContentsOfFile(NSImage::alloc(), &ns(&path.to_string_lossy()))
            });
            if let Some(img) = thumb {
                let view = NSImageView::initWithFrame(NSImageView::alloc(mtm), tile);
                view.setImage(Some(&img));
                doc.addSubview(&view);
            } else {
                glyph(&doc, rect(1., y + 9., 18., 18.), symbol(row.kind), mtm);
            }
            let preview = ns(&format!("{}\n{}", row.title, row.detail));
            label(&doc, rect(28., y + 8., right - 28., 20.), &row.title, mtm)
                .setToolTip(Some(&preview));
            if let Some((tag, end)) = click {
                target
                    .flat(
                        &doc,
                        rect(0., y + 1., end, row_h - 2.),
                        "",
                        ROWS + tag,
                        false,
                    )
                    .setToolTip(Some(&preview));
            }
        }
        self.rows = rows;
        self.scroll.setDocumentView(Some(&doc));
        clip.scrollToPoint(if strip {
            NSPoint::new(viewport.origin.x.min((width - size.width).max(0.)), 0.)
        } else {
            NSPoint::new(0., (height - size.height - offset).max(0.))
        });
        self.scroll.reflectScrolledClipView(&clip);
    }
}
