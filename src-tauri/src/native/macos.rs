//! AppKit 状态栏和原生面板。对象只在主线程持有，后台任务通过主队列发事件。
use super::{Discovery, Event, Page};
use crate::i18n::tr;
use crate::{
    commands::{self, Action, Row, Setting},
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
    MainThreadMarker, NSData, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString,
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
    core: Arc<Core>,
    panels: RefCell<[Option<Panel>; 2]>,
}

struct Panel {
    window: Retained<NSWindow>,
    name: Option<Retained<NSTextField>>,
    limit: Option<Retained<NSTextField>>,
    checks: Vec<Retained<NSSwitch>>,
    scroll: Retained<NSScrollView>,
    status: Retained<NSTextField>,
    rows: Vec<Row>,
    actions: Vec<Action>,
    _discovery: Option<Discovery>,
}

const SAVE: isize = 1;
const FOLDER: isize = 2;
const DISCOVER: isize = 3;
const SAVE_LIMIT: isize = 4;
const CHECK_UPDATE: isize = 5;
const LANGUAGE: isize = 6;
const OPTIONS: isize = 10;
const ROWS: isize = 100;

define_class!(
    // SAFETY: NSObject 子类，只在 AppKit 主线程使用，selector 与下方注册的签名一致。
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Desktop]
    struct Target;
    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSWindowDelegate for Target {
        #[unsafe(method(windowWillClose:))]
        fn closed(&self, note:&NSNotification) {
            let Some(window) = note.object().and_then(|v|v.downcast::<NSWindow>().ok()) else{return;};
            for slot in self.ivars().panels.borrow_mut().iter_mut() {
                if slot.as_ref().is_some_and(|p|std::ptr::eq(&*p.window,&*window)) {slot.take();break;}
            }
        }
    }

    impl Target {
        #[unsafe(method(menuAction:))]
        fn menu_action(&self, item:&NSMenuItem) {
            if let Some(event) = super::tray_event(item.tag() as i32) { post(event); }
        }

        #[unsafe(method(togglePreference:))]
        fn toggle_preference(&self, sender: &NSSwitch) {
            let Some(key) = Setting::ALL.get((sender.tag() - OPTIONS) as usize) else { return; };
            commands::perform(&self.ivars().core, Page::Settings, Action::Toggle(*key, sender.state() != 0));
        }

        #[unsafe(method(press:))]
        fn press(&self, sender:&NSButton) {
            let Some(window)=sender.window() else{return;};
            let panels=self.ivars().panels.borrow();
            for page in [Page::History,Page::Settings] {
                let Some(p)=&panels[page as usize] else{continue;};
                if !std::ptr::eq(&*window,&*p.window) {continue;}
                let action=match sender.tag() {
                    SAVE=>Action::Rename(p.name.as_ref().unwrap().stringValue().to_string()),
                    SAVE_LIMIT=>Action::ReceiveLimit(p.limit.as_ref().unwrap().stringValue().to_string()),
                    CHECK_UPDATE=>{post(Event::CheckUpdate);return;}
                    LANGUAGE=>Action::SwitchLanguage,
                    FOLDER=>Action::ReceiveDir,
                    DISCOVER=>Action::Discover,
                    tag if tag>=ROWS=>{
                        let Some(action)=p.actions.get((tag-ROWS) as usize) else{return;};
                        action.clone()
                    }
                    _=>return,
                };
                commands::perform(&self.ivars().core,page,action);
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
            core: core.clone(),
            panels: RefCell::new([None, None]),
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
        }
        let menu = NSMenu::new(mtm);
        for (i, title) in super::tray_labels().into_iter().enumerate() {
            if i == 2 {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            }
            let entry = NSMenuItem::new(mtm);
            entry.setTitle(&ns(title));
            entry.setTag(i as isize + 1);
            // SAFETY: Target 在整个应用生命周期内由主线程持有。
            unsafe {
                entry.setTarget(Some(&target));
                entry.setAction(Some(sel!(menuAction:)));
            }
            menu.addItem(&entry);
        }
        item.setMenu(Some(&menu));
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
    fn handle(&self, event: Event) {
        let mtm = self.mtm();
        let app = NSApplication::sharedApplication(mtm);
        match event {
            Event::Open(page) => {
                let window = {
                    let mut panels = self.ivars().panels.borrow_mut();
                    let panel = panels[page as usize].get_or_insert_with(|| Panel::new(self, page));
                    panel.refresh(self, page);
                    panel.window.clone()
                };
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
                window.makeKeyAndOrderFront(None);
            }
            Event::Changed(page) => {
                if let Some(p) = &mut self.ivars().panels.borrow_mut()[page as usize] {
                    p.refresh(self, page);
                }
            }
            Event::Status(page, text) => {
                if let Some(p) = &self.ivars().panels.borrow()[page as usize] {
                    p.status.setStringValue(&ns(&commands::line(&text)));
                }
            }
            Event::Notice(title, text) => notify(&title, &text),
            Event::LanguageChanged => {
                let desktop = self.ivars();
                crate::i18n::apply(desktop.core.config.get().language);
                if let Some(button) = desktop.item.button(mtm) {
                    button.setToolTip(Some(&ns(tr("SyncWave 同频", "SyncWave"))));
                }
                if let Some(menu) = desktop.item.menu(mtm) {
                    for (i, title) in super::tray_labels().into_iter().enumerate() {
                        if let Some(entry) = menu.itemWithTag(i as isize + 1) {
                            entry.setTitle(&ns(title));
                        }
                    }
                }
                let old = desktop.panels.take();
                for (page, panel) in [Page::History, Page::Settings].into_iter().zip(old) {
                    if let Some(panel) = panel {
                        panel.window.close();
                        post(Event::Open(page));
                    }
                }
            }
            Event::CheckUpdate => crate::update::check(&self.ivars().core),
            Event::UpdatePrompt(p) => {
                let alert = NSAlert::new(mtm);
                alert.setMessageText(&ns(&p.title));
                alert.setInformativeText(&ns(&p.message));
                if let Some(accept) = p.accept {
                    alert.addButtonWithTitle(&ns(tr("取消", "Cancel")));
                    alert.addButtonWithTitle(&ns(accept));
                } else {
                    alert.addButtonWithTitle(&ns(tr("关闭", "Close")));
                }
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
                let _ = p.reply.send(alert.runModal() == NSAlertSecondButtonReturn);
            }
            Event::Quit => app.terminate(None),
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

impl Panel {
    fn new(target: &Target, page: Page) -> Self {
        let mtm = target.mtm();
        let core = &target.ivars().core;
        // SAFETY: NSWindow 不使用关闭时隐式 release，生命周期由 Panel 管理。
        let window = unsafe {
            let w = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(
                    0.,
                    0.,
                    560.,
                    if page == Page::Settings { 560. } else { 484. },
                ),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            );
            w.setReleasedWhenClosed(false);
            w
        };
        window.setDelegate(Some(ProtocolObject::from_ref(target)));
        window.setTitle(&ns(page.title()));
        window.center();
        let view = window.contentView().unwrap();
        let mut name = None;
        let mut limit = None;
        let mut checks = vec![];
        let scroll_frame = if page == Page::Settings {
            let cfg = core.config.get();
            let heading = |y, title: &str| {
                label(&view, rect(22., y, 222., 22.), title, mtm)
                    .setFont(Some(&NSFont::boldSystemFontOfSize(14.)));
            };
            let muted = |frame, value: &str| {
                let line = label(&view, frame, value, mtm);
                line.setTextColor(Some(&NSColor::secondaryLabelColor()));
                line.setFont(Some(&NSFont::systemFontOfSize(12.)));
            };
            for (y, height) in [(326., 128.), (202., 82.), (36., 122.)] {
                let group = NSBox::initWithFrame(NSBox::alloc(mtm), rect(18., y, 524., height));
                group.setTitlePosition(NSTitlePosition::NoTitle);
                view.addSubview(&group);
            }
            let logo =
                NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(22., 497., 44., 44.));
            let data = NSData::with_bytes(include_bytes!("../../icons/128x128.png"));
            let image = NSImage::initWithData(NSImage::alloc(), &data);
            logo.setImage(image.as_deref());
            view.addSubview(&logo);
            label(
                &view,
                rect(80., 508., 84., 22.),
                tr("设备名称", "Device name"),
                mtm,
            )
            .setFont(Some(&NSFont::boldSystemFontOfSize(14.)));
            let input = NSTextField::textFieldWithString(&ns(&cfg.device_name), mtm);
            input.setFrame(rect(164., 506., 270., 26.));
            view.addSubview(&input);
            name = Some(input);
            target.button(&view, rect(443., 502., 101., 32.), tr("保存", "Save"), SAVE);
            heading(461., tr("设备与配对", "Devices & pairing"));
            target.button(
                &view,
                rect(433., 457., 111., 32.),
                tr("查找设备", "Find devices"),
                DISCOVER,
            );
            heading(291., tr("同步与偏好", "Sync & preferences"));
            for (i, key) in Setting::ALL.into_iter().enumerate() {
                let x = 35. + (i % 2) as f64 * 262.;
                let y = 249. - (i / 2) as f64 * 34.;
                label(&view, rect(x, y, 166., 21.), key.title(), mtm);
                let b = NSSwitch::initWithFrame(NSSwitch::alloc(mtm), rect(x + 186., y, 42., 24.));
                // SAFETY: 主线程 Target 在整个窗口生命周期内有效，selector 接收 NSSwitch。
                unsafe {
                    b.setTarget(Some(target));
                    b.setAction(Some(sel!(togglePreference:)));
                }
                b.setTag(OPTIONS + i as isize);
                b.setState(key.get(&cfg) as isize);
                b.setEnabled(key.available());
                view.addSubview(&b);
                checks.push(b);
            }
            heading(165., tr("文件接收", "Downloads"));
            label(
                &view,
                rect(35., 122., 295., 21.),
                tr("接收目录", "Download folder"),
                mtm,
            );
            muted(rect(35., 101., 368., 20.), &cfg.receive_dir);
            target.button(
                &view,
                rect(416., 106., 112., 32.),
                tr("打开目录", "Open folder"),
                FOLDER,
            );
            label(
                &view,
                rect(35., 72., 200., 22.),
                tr("容量上限", "Storage limit"),
                mtm,
            );
            muted(
                rect(35., 52., 250., 19.),
                tr(
                    "达到上限后暂停下载，不删除已有文件",
                    "At the limit, downloads stop. Files stay.",
                ),
            );
            let field =
                NSTextField::textFieldWithString(&ns(&cfg.receive_limit_gb.to_string()), mtm);
            field.setFrame(rect(300., 58., 76., 26.));
            view.addSubview(&field);
            limit = Some(field);
            label(&view, rect(383., 60., 32., 22.), "GB", mtm);
            target.button(
                &view,
                rect(416., 54., 112., 32.),
                tr("保存上限", "Save limit"),
                SAVE_LIMIT,
            );
            rect(22., 330., 516., 120.)
        } else {
            rect(12., 40., 536., 431.)
        };
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), scroll_frame);
        if page == Page::Settings {
            scroll.setDrawsBackground(false);
        }
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        view.addSubview(&scroll);
        let status_width = if page == Page::Settings {
            target.button(
                &view,
                rect(273., 4., 100., 32.),
                super::language_button(),
                LANGUAGE,
            );
            target.button(
                &view,
                rect(376., 4., 168., 32.),
                tr("检查更新", "Check for updates"),
                CHECK_UPDATE,
            );
            250.
        } else {
            521.
        };
        let status = label(&view, rect(18., 10., status_width, 22.), "", mtm);
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        Self {
            window,
            name,
            limit,
            checks,
            scroll,
            status,
            rows: vec![],
            actions: vec![],
            _discovery: (page == Page::Settings).then(|| Discovery::start(core)),
        }
    }

    fn refresh(&mut self, target: &Target, page: Page) {
        let mtm = target.mtm();
        let core = &target.ivars().core;
        if !self.checks.is_empty() {
            let cfg = core.config.get();
            for (key, b) in Setting::ALL.into_iter().zip(&self.checks) {
                b.setState(key.get(&cfg) as isize);
            }
        }
        let rows = commands::rows(core, page);
        if rows.is_empty() {
            self.status.setStringValue(&ns(if page == Page::History {
                tr("暂无记录", "No history yet")
            } else {
                tr("正在查找设备…", "Looking for devices…")
            }));
        } else if self.rows.is_empty() {
            self.status.setStringValue(&ns(""));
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
        let height = (rows.len() as f64 * 60.).max(viewport.size.height);
        let width = if page == Page::Settings { 500. } else { 516. };
        let doc = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., width, height));
        if rows.is_empty() && page == Page::Settings {
            label(
                &doc,
                rect(14., height - 52., 460., 22.),
                tr("尚未发现设备", "No devices found"),
                mtm,
            )
            .setFont(Some(&NSFont::boldSystemFontOfSize(14.)));
            label(
                &doc,
                rect(14., height - 78., 460., 22.),
                tr(
                    "在另一台设备上打开同频，然后查找设备",
                    "Open SyncWave on another computer, then search again.",
                ),
                mtm,
            )
            .setTextColor(Some(&NSColor::secondaryLabelColor()));
        }
        self.actions.clear();
        for (index, row) in rows.iter().enumerate() {
            let y = height - (index + 1) as f64 * 60.;
            let mut right = width;
            for (title, action) in row.buttons.iter().rev() {
                let width = if crate::i18n::english() {
                    if title.len() > 8 {
                        144.
                    } else {
                        74.
                    }
                } else if title.chars().count() > 2 {
                    100.
                } else {
                    61.
                };
                right -= width;
                target.button(
                    &doc,
                    rect(right, y + 14., width, 32.),
                    title,
                    ROWS + self.actions.len() as isize,
                );
                self.actions.push(action.clone());
            }
            let mut left = 6.;
            if let Some(path) = &row.thumb {
                if let Some(img) =
                    NSImage::initWithContentsOfFile(NSImage::alloc(), &ns(&path.to_string_lossy()))
                {
                    let thumb = NSImageView::initWithFrame(
                        NSImageView::alloc(mtm),
                        rect(5., y + 9., 42., 42.),
                    );
                    thumb.setImage(Some(&img));
                    doc.addSubview(&thumb);
                    left = 52.;
                }
            }
            label(
                &doc,
                rect(left, y + 30., right - left - 4., 20.),
                &row.title,
                mtm,
            )
            .setFont(Some(&NSFont::boldSystemFontOfSize(13.)));
            label(
                &doc,
                rect(left, y + 7., right - left - 4., 20.),
                &row.detail,
                mtm,
            )
            .setFont(Some(&NSFont::systemFontOfSize(11.)));
        }
        self.rows = rows;
        self.scroll.setDocumentView(Some(&doc));
        clip.scrollToPoint(NSPoint::new(
            0.,
            (height - viewport.size.height - offset).max(0.),
        ));
        self.scroll.reflectScrolledClipView(&clip);
    }
}
