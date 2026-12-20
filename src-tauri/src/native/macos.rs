//! AppKit 状态栏和原生面板。对象只在主线程持有，后台任务通过主队列发事件。
use super::{Discovery, Event, Page};
use crate::i18n::tr;
use crate::{
    commands::{self, Action, Row, RowKind, Setting},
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
    /// 打开“更多”菜单时的操作快照；菜单项只保存快照中的序号。
    menu: RefCell<Vec<Action>>,
}

struct Panel {
    window: Retained<NSWindow>,
    name: Option<Retained<NSTextField>>,
    limit: Option<Retained<NSTextField>>,
    count: Option<Retained<NSTextField>>,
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
const MORE: isize = 10_000;
// 历史和设置共用同一窗口尺寸、边距和卡片样式。
const W: f64 = 560.;
const H: f64 = 660.;
const M: f64 = 24.;
const ROW: f64 = 60.;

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

        #[unsafe(method(more:))]
        fn more(&self, sender: &NSButton) {
            let Some(window) = sender.window() else { return; };
            let items: Vec<(String, Action)> = {
                let panels = self.ivars().panels.borrow();
                let Some(p) = panels[Page::History as usize]
                    .as_ref()
                    .filter(|p| std::ptr::eq(&*p.window, &*window))
                else { return; };
                let Some(row) = p.rows.get((sender.tag() - MORE) as usize) else { return; };
                row.buttons
                    .iter()
                    .filter(|(_, a)| !matches!(a, Action::Paste(_)))
                    .map(|(title, a)| (title.to_string(), a.clone()))
                    .collect()
            };
            let mtm = self.mtm();
            let menu = NSMenu::new(mtm);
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
                snapshot.push(action);
            }
            *self.ivars().menu.borrow_mut() = snapshot;
            let at = NSPoint::new(0., sender.bounds().size.height + 4.);
            menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(sender));
        }

        #[unsafe(method(rowAction:))]
        fn row_action(&self, item: &NSMenuItem) {
            let action = self.ivars().menu.borrow().get(item.tag() as usize).cloned();
            if let Some(action) = action {
                commands::perform(&self.ivars().core, Page::History, action);
            }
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

    /// 无边框按钮：`accent` 时使用强调色文字，否则为透明点击区域。
    fn flat(&self, parent: &NSView, frame: NSRect, title: &str, tag: isize, accent: bool) {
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
            b.setContentTintColor(Some(&NSColor::controlAccentColor()));
        }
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

/// 区块标题与行标题用字重区分。
fn heading(parent: &NSView, top: f64, value: &str, mtm: MainThreadMarker) {
    let text = label(parent, rect(M + 4., fy(top, 18.), 300., 18.), value, mtm);
    text.setFont(Some(&NSFont::boldSystemFontOfSize(13.)));
}

/// 自上而下的 y 坐标换算为 AppKit 的左下角坐标。
fn fy(top: f64, height: f64) -> f64 {
    H - top - height
}

fn card(parent: &NSView, frame: NSRect, fill: &NSColor, mtm: MainThreadMarker) -> Retained<NSBox> {
    let b = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    b.setBoxType(NSBoxType::Custom);
    b.setTitlePosition(NSTitlePosition::NoTitle);
    b.setBorderWidth(1.);
    b.setCornerRadius(12.);
    b.setBorderColor(&NSColor::separatorColor());
    b.setFillColor(fill);
    b.setContentViewMargins(NSSize::new(0., 0.));
    parent.addSubview(&b);
    b
}

fn rule(parent: &NSView, x: f64, y: f64, width: f64, mtm: MainThreadMarker) {
    let line = NSBox::initWithFrame(NSBox::alloc(mtm), rect(x, y, width, 1.));
    line.setBoxType(NSBoxType::Separator);
    parent.addSubview(&line);
}

fn symbol(kind: RowKind) -> (&'static str, Retained<NSColor>) {
    match kind {
        RowKind::Device => ("desktopcomputer", NSColor::systemTealColor()),
        RowKind::Link => ("link", NSColor::systemBlueColor()),
        RowKind::Path => ("folder", NSColor::systemOrangeColor()),
        RowKind::Image { .. } => ("photo", NSColor::systemPinkColor()),
        RowKind::Files { .. } => ("doc", NSColor::systemOrangeColor()),
        RowKind::Text => ("text.alignleft", NSColor::systemPurpleColor()),
    }
}

fn glyph(parent: &NSView, frame: NSRect, name: &str, tint: &NSColor, mtm: MainThreadMarker) {
    if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)
    {
        let icon = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
        icon.setImage(Some(&img));
        icon.setContentTintColor(Some(tint));
        parent.addSubview(&icon);
    }
}

impl Panel {
    fn new(target: &Target, page: Page) -> Self {
        let mtm = target.mtm();
        let core = &target.ivars().core;
        // SAFETY: NSWindow 不使用关闭时隐式 release，生命周期由 Panel 管理。
        let window = unsafe {
            let w = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0., 0., W, H),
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
        let surface = NSColor::controlBackgroundColor();
        let mut name = None;
        let mut limit = None;
        let mut count = None;
        let mut checks = vec![];
        let width = W - 2. * M;
        let logo =
            NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(M, fy(24., 44.), 44., 44.));
        let data = NSData::with_bytes(include_bytes!("../../icons/128x128.png"));
        let image = NSImage::initWithData(NSImage::alloc(), &data);
        logo.setImage(image.as_deref());
        view.addSubview(&logo);
        let scroll_frame = if page == Page::Settings {
            let cfg = core.config.get();
            let input = NSTextField::textFieldWithString(&ns(&cfg.device_name), mtm);
            input.setFrame(rect(M + 58., fy(24., 26.), 360., 26.));
            input.setFont(Some(&NSFont::boldSystemFontOfSize(16.)));
            view.addSubview(&input);
            name = Some(input);
            muted(
                &view,
                rect(M + 60., fy(54., 16.), 360., 16.),
                tr("这台设备  ·  macOS", "This device  ·  macOS"),
                mtm,
            );
            target.button(
                &view,
                rect(W - M - 84., fy(23., 28.), 84., 28.),
                tr("保存", "Save"),
                SAVE,
            );

            heading(&view, 92., tr("设备与配对", "Devices & pairing"), mtm);
            target.flat(
                &view,
                rect(W - M - 110., fy(87., 28.), 110., 28.),
                tr("查找设备", "Find devices"),
                DISCOVER,
                true,
            );
            card(&view, rect(M, fy(114., 120.), width, 120.), &surface, mtm);

            heading(&view, 250., tr("同步与偏好", "Sync & preferences"), mtm);
            card(&view, rect(M, fy(272., 192.), width, 192.), &surface, mtm);
            for (i, key) in Setting::ALL.into_iter().enumerate() {
                let top = 272. + 48. * i as f64;
                if i > 0 {
                    rule(&view, M + 16., fy(top, 1.), width - 32., mtm);
                }
                let enabled = key.available();
                let name = match key {
                    Setting::Sync => "arrow.triangle.2.circlepath",
                    Setting::Notify => "bell",
                    Setting::Autostart => "power",
                    Setting::Tailscale => "network",
                };
                let tint = if enabled {
                    NSColor::systemTealColor()
                } else {
                    NSColor::tertiaryLabelColor()
                };
                glyph(
                    &view,
                    rect(M + 16., fy(top + 15., 18.), 18., 18.),
                    name,
                    &tint,
                    mtm,
                );
                let title = label(
                    &view,
                    rect(M + 46., fy(top + 14., 20.), 350., 20.),
                    key.title(),
                    mtm,
                );
                if !enabled {
                    title.setTextColor(Some(&NSColor::secondaryLabelColor()));
                    title.setToolTip(Some(&ns(if key == Setting::Tailscale {
                        tr(
                            "未找到 Tailscale，请先安装后重新打开设置",
                            "Install Tailscale, then reopen Settings.",
                        )
                    } else {
                        tr(
                            "多实例调试时无法修改开机启动",
                            "Login settings are unavailable in multi-instance mode.",
                        )
                    })));
                }
                let b = NSSwitch::initWithFrame(
                    NSSwitch::alloc(mtm),
                    rect(W - M - 16. - 42., fy(top + 12., 24.), 42., 24.),
                );
                // SAFETY: 主线程 Target 在整个窗口生命周期内有效，selector 接收 NSSwitch。
                unsafe {
                    b.setTarget(Some(target));
                    b.setAction(Some(sel!(togglePreference:)));
                }
                b.setTag(OPTIONS + i as isize);
                b.setState(key.get(&cfg) as isize);
                b.setEnabled(enabled);
                view.addSubview(&b);
                checks.push(b);
            }

            heading(&view, 480., tr("文件接收", "Downloads"), mtm);
            card(&view, rect(M, fy(502., 96.), width, 96.), &surface, mtm);
            label(
                &view,
                rect(M + 16., fy(509., 20.), 280., 20.),
                tr("接收目录", "Download folder"),
                mtm,
            );
            muted(
                &view,
                rect(M + 16., fy(528., 16.), width - 160., 16.),
                &cfg.receive_dir,
                mtm,
            );
            target.button(
                &view,
                rect(W - M - 16. - 112., fy(510., 32.), 112., 32.),
                tr("打开目录", "Open folder"),
                FOLDER,
            );
            rule(&view, M + 16., fy(550., 1.), width - 32., mtm);
            label(
                &view,
                rect(M + 16., fy(557., 20.), 200., 20.),
                tr("容量上限", "Storage limit"),
                mtm,
            );
            muted(
                &view,
                rect(M + 16., fy(576., 16.), 270., 16.),
                tr(
                    "达到上限后暂停下载，不删除已有文件",
                    "At the limit, downloads stop. Files stay.",
                ),
                mtm,
            );
            let field =
                NSTextField::textFieldWithString(&ns(&cfg.receive_limit_gb.to_string()), mtm);
            field.setFrame(rect(
                W - M - 16. - 100. - 8. - 28. - 72.,
                fy(561., 26.),
                72.,
                26.,
            ));
            view.addSubview(&field);
            limit = Some(field);
            label(
                &view,
                rect(W - M - 16. - 100. - 8. - 28., fy(563., 20.), 28., 20.),
                "GB",
                mtm,
            );
            target.button(
                &view,
                rect(W - M - 16. - 100., fy(558., 32.), 100., 32.),
                tr("保存上限", "Save limit"),
                SAVE_LIMIT,
            );
            rect(M + 1., fy(115., 118.), width - 2., 118.)
        } else {
            label(
                &view,
                rect(M + 58., fy(23., 25.), width - 58., 25.),
                super::history_heading(),
                mtm,
            )
            .setFont(Some(&NSFont::boldSystemFontOfSize(19.)));
            count = Some(muted(
                &view,
                rect(M + 58., fy(51., 18.), width - 58., 18.),
                "",
                mtm,
            ));
            rect(M, fy(80., 524.), width, 524.)
        };
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), scroll_frame);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        view.addSubview(&scroll);
        let status_width = if page == Page::Settings {
            target.flat(
                &view,
                rect(W - M - 150., fy(610., 28.), 150., 28.),
                tr("检查更新", "Check for updates"),
                CHECK_UPDATE,
                true,
            );
            target.flat(
                &view,
                rect(W - M - 150. - 8. - 110., fy(610., 28.), 110., 28.),
                super::language_button(),
                LANGUAGE,
                true,
            );
            250.
        } else {
            width
        };
        let status = muted(
            &view,
            rect(M + 4., fy(614., 20.), status_width, 20.),
            "",
            mtm,
        );
        Self {
            window,
            name,
            limit,
            count,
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
        if page == Page::Settings {
            if rows.is_empty() {
                self.status
                    .setStringValue(&ns(tr("正在查找设备…", "Looking for devices…")));
            } else if self.rows.is_empty() {
                self.status.setStringValue(&ns(""));
            }
        }
        if let Some(count) = &self.count {
            count.setStringValue(&ns(&tr_format!("{} 条记录", "Items: {}", rows.len())));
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
        let width = self.scroll.contentSize().width;
        let height = (rows.len() as f64 * ROW).max(viewport.size.height);
        let doc = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., width, height));
        if rows.is_empty() {
            let (title, hint) = if history {
                (
                    tr("复制后，内容会显示在这里", "Copied items will appear here"),
                    "",
                )
            } else {
                (
                    tr("尚未发现设备", "No devices found"),
                    tr(
                        "在另一台设备上打开同频，然后查找设备",
                        "Open SyncWave on another computer, then search again.",
                    ),
                )
            };
            let top = if history { 25. } else { 36. };
            let x = 68.;
            let tint = NSColor::systemTealColor();
            let y = height - top - if history { 28. } else { 38. };
            let tile = card(
                &doc,
                rect(16., y, 36., 36.),
                &tint.colorWithAlphaComponent(0.13),
                mtm,
            );
            tile.setBorderWidth(0.);
            let name = if history {
                "doc.on.clipboard"
            } else {
                "network"
            };
            glyph(&doc, rect(25., y + 9., 18., 18.), name, &tint, mtm);
            let title = label(
                &doc,
                rect(x, height - top - 20., width - x - 16., 20.),
                title,
                mtm,
            );
            if history {
                title.setTextColor(Some(&NSColor::secondaryLabelColor()));
            } else {
                title.setFont(Some(&NSFont::boldSystemFontOfSize(13.)));
                muted(
                    &doc,
                    rect(x, height - top - 40., width - x - 16., 16.),
                    hint,
                    mtm,
                );
            }
        }
        self.actions.clear();
        let surface = NSColor::controlBackgroundColor();
        for (index, row) in rows.iter().enumerate() {
            let y = height - (index + 1) as f64 * ROW;
            if history {
                card(&doc, rect(0., y + 4., width, 52.), &surface, mtm);
            } else if index > 0 {
                rule(&doc, 12., y + ROW, width - 24., mtm);
            }
            // 所有按钮的操作按行内顺序保存，序号即视图标签。
            let first = self.actions.len() as isize;
            self.actions
                .extend(row.buttons.iter().map(|(_, a)| a.clone()));
            let mut right = width - 12.;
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
                more.setFrame(rect(right - 28., y + 16., 28., 28.));
                more.setTag(MORE + index as isize);
                more.setToolTip(Some(&ns(tr("更多操作", "More actions"))));
                doc.addSubview(&more);
                right -= 36.;
            }
            for (k, (title, action)) in row.buttons.iter().enumerate().rev() {
                let paste = matches!(action, Action::Paste(_));
                if history && !(paste && row.kind.pending()) {
                    if paste {
                        click = Some((first + k as isize, right));
                    }
                    continue;
                }
                let w = if crate::i18n::english() {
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
                right -= w;
                if history {
                    target.flat(
                        &doc,
                        rect(right, y + 14., w, 32.),
                        title,
                        ROWS + first + k as isize,
                        true,
                    );
                } else {
                    target.button(
                        &doc,
                        rect(right, y + 14., w, 32.),
                        title,
                        ROWS + first + k as isize,
                    );
                }
                right -= 8.;
            }
            // 类型图标使用随系统外观切换的颜色，已有缩略图保留原色。
            let tile = rect(12., y + 12., 36., 36.);
            let thumb = row.thumb.as_ref().and_then(|path| {
                NSImage::initWithContentsOfFile(NSImage::alloc(), &ns(&path.to_string_lossy()))
            });
            if let Some(img) = thumb {
                let view = NSImageView::initWithFrame(NSImageView::alloc(mtm), tile);
                view.setImage(Some(&img));
                doc.addSubview(&view);
            } else {
                let (name, tint) = symbol(row.kind);
                let base = card(&doc, tile, &tint.colorWithAlphaComponent(0.13), mtm);
                base.setBorderWidth(0.);
                base.setCornerRadius(10.);
                glyph(&doc, rect(21., y + 21., 18., 18.), name, &tint, mtm);
            }
            let text_width = right - 60. + 8.;
            label(&doc, rect(60., y + 30., text_width, 18.), &row.title, mtm)
                .setFont(Some(&NSFont::systemFontOfSize(13.)));
            muted(&doc, rect(60., y + 11., text_width, 16.), &row.detail, mtm);
            // 点击整行复制。透明按钮放在最上层，避开右侧的其他控件。
            if let Some((tag, end)) = click {
                target.flat(&doc, rect(0., y + 4., end - 4., 52.), "", ROWS + tag, false);
            }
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
