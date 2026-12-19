//! Win32 标准控件和 Shell_NotifyIcon。原生句柄仅在消息线程使用。
use super::{Discovery, Event, Page};
use crate::i18n::tr;
use crate::{
    commands::{self, Action, Row, Setting},
    state::Core,
};
use std::{
    io,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::{mpsc, Arc, OnceLock},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, SystemServices::*},
        UI::{
            Controls::{BST_CHECKED, EM_SETLIMITTEXT, EM_SETMARGINS},
            HiDpi::GetDpiForSystem,
            Input::KeyboardAndMouse::EnableWindow,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: *const u16 = w!("SyncWave.Native");
const TRAY: u32 = WM_APP + 1;
const WAKE: u32 = WM_APP + 2;
const COMMAND: u32 = WM_APP + 3;
const CLOSE: u32 = WM_APP + 4;
const NAME: usize = 10;
const SAVE: usize = 11;
const FOLDER: usize = 12;
const DISCOVER: usize = 13;
const LIMIT: usize = 14;
const SAVE_LIMIT: usize = 15;
const CHECK_UPDATE: usize = 16;
const LANGUAGE: usize = 17;
const OPTIONS: usize = 20;
const LIST: usize = 30;
const STATUS: usize = 31;
const PREVIEW: usize = 32;
const BUTTONS: usize = 40;

// 消息只负责唤醒；绝不把来自其他进程的 WPARAM/LPARAM 解引用为 Rust 指针。
static SINK: OnceLock<(usize, mpsc::Sender<Event>)> = OnceLock::new();
static RESTART: OnceLock<u32> = OnceLock::new();

pub(super) fn post(event: Event) {
    if let Some((hwnd, tx)) = SINK.get() {
        if tx.send(event).is_ok() {
            unsafe {
                PostMessageW(*hwnd as HWND, WAKE, 0, 0);
            }
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
fn copy_text(buf: &mut [u16], text: &str) {
    let mut pos = 0;
    for c in text.chars() {
        if pos + c.len_utf16() >= buf.len() {
            break;
        }
        pos += c.encode_utf16(&mut buf[pos..]).len();
    }
    buf[pos] = 0;
}

unsafe fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = zeroed();
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = 1;
    data
}

unsafe fn add_tray(hwnd: HWND, icon: HICON) -> bool {
    let mut data = tray_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = TRAY;
    data.hIcon = icon;
    copy_text(&mut data.szTip, tr("SyncWave 同频", "SyncWave"));
    Shell_NotifyIconW(NIM_ADD, &data) != 0
}

unsafe fn menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    for (i, title) in super::tray_labels().into_iter().enumerate() {
        if i == 2 {
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        }
        AppendMenuW(menu, MF_STRING, i + 1, wide(title).as_ptr());
    }
    let mut p = zeroed();
    GetCursorPos(&mut p);
    SetForegroundWindow(hwnd);
    let choice = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        p.x,
        p.y,
        0,
        hwnd,
        null(),
    );
    DestroyMenu(menu);
    PostMessageW(hwnd, WM_NULL, 0, 0);
    if let Some(event) = super::tray_event(choice) {
        post(event);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        TRAY if matches!(lp as u32, WM_RBUTTONUP | WM_LBUTTONUP | WM_CONTEXTMENU) => menu(hwnd),
        // 将同步的子控件回调交回主循环，避免嵌套窗口消息重入 Panel。
        WM_COMMAND => {
            PostMessageW(hwnd, COMMAND, wp, 0);
        }
        m if m != 0
            && RESTART.get() == Some(&m)
            && SINK.get().is_some_and(|s| s.0 == hwnd as usize) =>
        {
            add_tray(hwnd, GetClassLongPtrW(hwnd, GCLP_HICON) as HICON);
        }
        WM_CLOSE => {
            PostMessageW(hwnd, CLOSE, 0, 0);
        }
        WM_ENDSESSION if wp != 0 => {
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

pub(crate) fn run(
    core: Arc<Core>,
    initial: Option<Page>,
) -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: 窗口类和资源属于当前模块；消息循环退出后先释放子控件再删除共享字体。
    unsafe {
        let instance = GetModuleHandleW(null());
        let mut icon = LoadIconW(instance, 101usize as _);
        if icon.is_null() {
            icon = LoadIconW(null_mut(), IDI_APPLICATION);
        }
        let class = WNDCLASSW {
            hInstance: instance,
            hIcon: icon,
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: CLASS,
            hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..zeroed()
        };
        if RegisterClassW(&class) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        // 隐藏的顶层窗口可收到 Explorer 重启后的 TaskbarCreated 广播。
        let host = CreateWindowExW(
            0,
            CLASS,
            w!("SyncWave"),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if host.is_null() || !add_tray(host, icon) {
            return Err(io::Error::last_os_error().into());
        }
        let _ = RESTART.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        let (tx, rx) = mpsc::channel();
        let _ = SINK.set((host as usize, tx));
        let font = ui_font(15, 400);
        let mut panels: [Option<Panel>; 2] = [None, None];
        super::ready(&core, initial);
        let mut msg: MSG = zeroed();
        'pump: while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.hwnd == host && msg.message == WAKE {
                while let Ok(event) = rx.try_recv() {
                    match event {
                        Event::Open(page) => {
                            let slot = &mut panels[page as usize];
                            if slot.is_none() {
                                *slot = Some(Panel::new(&core, page, font)?);
                            }
                            let p = slot.as_mut().unwrap();
                            p.refresh(&core);
                            ShowWindow(p.hwnd, SW_RESTORE);
                            SetForegroundWindow(p.hwnd);
                        }
                        Event::Changed(page) => {
                            if let Some(p) = &mut panels[page as usize] {
                                p.refresh(&core);
                            }
                        }
                        Event::Status(page, text) => {
                            if let Some(p) = &panels[page as usize] {
                                p.status(&text);
                            }
                        }
                        Event::Notice(title, text) => {
                            let mut data = tray_data(host);
                            data.uFlags = NIF_INFO;
                            data.dwInfoFlags = NIIF_INFO;
                            copy_text(&mut data.szInfoTitle, &title);
                            copy_text(&mut data.szInfo, &text);
                            Shell_NotifyIconW(NIM_MODIFY, &data);
                        }
                        Event::LanguageChanged => {
                            crate::i18n::apply(core.config.get().language);
                            let mut data = tray_data(host);
                            data.uFlags = NIF_TIP;
                            copy_text(&mut data.szTip, tr("SyncWave 同频", "SyncWave"));
                            Shell_NotifyIconW(NIM_MODIFY, &data);
                            for page in [Page::History, Page::Settings] {
                                if panels[page as usize].take().is_some() {
                                    post(Event::Open(page));
                                }
                            }
                        }
                        Event::CheckUpdate => crate::update::check(&core),
                        Event::UpdatePrompt(p) => {
                            let flags = if p.accept.is_some() {
                                MB_YESNO | MB_DEFBUTTON2
                            } else {
                                MB_OK
                            };
                            let response = MessageBoxW(
                                host,
                                wide(&p.message).as_ptr(),
                                wide(&p.title).as_ptr(),
                                flags | MB_ICONINFORMATION | MB_SETFOREGROUND,
                            );
                            let _ = p.reply.send(response == IDYES);
                        }
                        Event::Quit => break 'pump,
                    }
                }
                continue;
            }
            if let Some(slot) = panels.iter_mut().find(|s| {
                s.as_ref()
                    .is_some_and(|p| p.hwnd == msg.hwnd || IsChild(p.hwnd, msg.hwnd) != 0)
            }) {
                let p = slot.as_mut().unwrap();
                match msg.message {
                    CLOSE => {
                        slot.take();
                        continue;
                    }
                    WM_KEYDOWN if msg.wParam == 27 => {
                        slot.take();
                        continue;
                    }
                    WM_KEYDOWN if msg.wParam == 13 && msg.hwnd == p.control(NAME) => {
                        p.command(&core, SAVE);
                        continue;
                    }
                    WM_KEYDOWN if msg.wParam == 13 && msg.hwnd == p.control(LIMIT) => {
                        p.command(&core, SAVE_LIMIT);
                        continue;
                    }
                    COMMAND => {
                        p.command(&core, msg.wParam);
                        continue;
                    }
                    _ => {}
                }
                if IsDialogMessageW(p.hwnd, &msg) != 0 {
                    continue;
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        drop(panels);
        DeleteObject(font);
        Shell_NotifyIconW(NIM_DELETE, &tray_data(host));
        DestroyWindow(host);
    }
    Ok(())
}

fn px(v: i32) -> i32 {
    (v * unsafe { GetDpiForSystem() } as i32 + 48) / 96
}

unsafe fn ui_font(size: i32, weight: i32) -> HFONT {
    CreateFontW(
        -px(size),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET as _,
        0,
        0,
        CLEARTYPE_QUALITY as _,
        0,
        w!("Microsoft YaHei UI"),
    )
}

struct Panel {
    hwnd: HWND,
    heading_font: HFONT,
    page: Page,
    rows: Vec<Row>,
    _discovery: Option<Discovery>,
}

impl Panel {
    unsafe fn new(core: &Arc<Core>, page: Page, font: HFONT) -> io::Result<Self> {
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: px(520),
            bottom: px(if page == Page::Settings { 548 } else { 450 }),
        };
        AdjustWindowRect(&mut rect, style, 0);
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        let hwnd = CreateWindowExW(
            0,
            CLASS,
            wide(page.title()).as_ptr(),
            style,
            (GetSystemMetrics(SM_CXSCREEN) - width) / 2,
            (GetSystemMetrics(SM_CYSCREEN) - height) / 2,
            width,
            height,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let panel = Self {
            hwnd,
            heading_font: if page == Page::Settings {
                ui_font(16, 600)
            } else {
                null_mut()
            },
            page,
            rows: vec![],
            _discovery: (page == Page::Settings).then(|| Discovery::start(core)),
        };
        let child = |id: usize, kind: *const u16, text: &str, flags: u32, x, y, w, h| {
            let ctrl = CreateWindowExW(
                0,
                kind,
                wide(text).as_ptr(),
                WS_VISIBLE | WS_CHILD | flags,
                px(x),
                px(y),
                px(w),
                px(h),
                hwnd,
                id as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            SendMessageW(ctrl, WM_SETFONT, font as _, 1);
            ctrl
        };
        let label = SS_ENDELLIPSIS | SS_NOPREFIX | SS_CENTERIMAGE;
        if page == Page::Settings {
            let cfg = core.config.get();
            let heading = |x, y, text: &str| {
                let h = child(0, w!("STATIC"), text, label, x, y, 100, 28);
                SendMessageW(h, WM_SETFONT, panel.heading_font as _, 1);
            };
            let logo = child(
                0,
                w!("STATIC"),
                "",
                SS_ICON | SS_CENTERIMAGE,
                20,
                18,
                36,
                36,
            );
            SendMessageW(
                logo,
                STM_SETICON,
                GetClassLongPtrW(hwnd, GCLP_HICON) as _,
                0,
            );
            heading(68, 22, tr("设备名称", "Device name"));
            let name = child(
                NAME,
                w!("EDIT"),
                &cfg.device_name,
                WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
                168,
                22,
                218,
                28,
            );
            SendMessageW(name, EM_SETLIMITTEXT, 64, 0);
            SendMessageW(name, EM_SETMARGINS, EC_LEFTMARGIN as _, px(6) as _);
            child(
                SAVE,
                w!("BUTTON"),
                tr("保存", "Save"),
                WS_TABSTOP,
                398,
                20,
                102,
                32,
            );
            child(0, w!("STATIC"), "", SS_ETCHEDHORZ, 20, 68, 480, 2);
            heading(20, 83, tr("设备与配对", "Devices & pairing"));
            child(
                DISCOVER,
                w!("BUTTON"),
                tr("查找设备", "Find devices"),
                WS_TABSTOP,
                398,
                81,
                102,
                32,
            );
            let list = child(
                LIST,
                w!("LISTBOX"),
                "",
                WS_BORDER | WS_TABSTOP | WS_VSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
                20,
                121,
                480,
                96,
            );
            SendMessageW(list, LB_SETITEMHEIGHT, 0, px(31) as _);
            for i in 0..2 {
                child(
                    BUTTONS + i,
                    w!("BUTTON"),
                    "",
                    WS_TABSTOP,
                    398 - i as i32 * 112,
                    225,
                    102,
                    31,
                );
            }
            heading(20, 262, tr("同步与偏好", "Sync & preferences"));
            for (i, key) in Setting::ALL.into_iter().enumerate() {
                let c = child(
                    OPTIONS + i,
                    w!("BUTTON"),
                    key.title(),
                    WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                    24 + (i % 2) as i32 * 246,
                    298 + (i / 2) as i32 * 34,
                    225,
                    27,
                );
                EnableWindow(c, key.available() as i32);
            }
            child(0, w!("STATIC"), "", SS_ETCHEDHORZ, 20, 372, 480, 2);
            heading(20, 386, tr("文件接收", "Downloads"));
            child(
                0,
                w!("STATIC"),
                &cfg.receive_dir,
                SS_PATHELLIPSIS | SS_NOPREFIX | SS_CENTERIMAGE,
                24,
                423,
                362,
                28,
            );
            child(
                FOLDER,
                w!("BUTTON"),
                tr("打开目录", "Open folder"),
                WS_TABSTOP,
                398,
                421,
                102,
                32,
            );
            child(
                0,
                w!("STATIC"),
                tr("容量上限", "Storage limit"),
                label,
                24,
                466,
                140,
                28,
            );
            let limit = child(
                LIMIT,
                w!("EDIT"),
                &cfg.receive_limit_gb.to_string(),
                WS_BORDER | WS_TABSTOP | ES_NUMBER as u32,
                248,
                466,
                98,
                28,
            );
            SendMessageW(limit, EM_SETLIMITTEXT, 10, 0);
            SendMessageW(limit, EM_SETMARGINS, EC_LEFTMARGIN as _, px(6) as _);
            child(0, w!("STATIC"), "GB", label, 354, 466, 38, 28);
            child(
                SAVE_LIMIT,
                w!("BUTTON"),
                tr("保存上限", "Save limit"),
                WS_TABSTOP,
                398,
                464,
                102,
                32,
            );
            child(
                STATUS,
                w!("STATIC"),
                tr(
                    "达到上限后暂停下载，不删除已有文件",
                    "At the limit, downloads stop. Files stay.",
                ),
                label,
                24,
                508,
                236,
                24,
            );
            child(
                LANGUAGE,
                w!("BUTTON"),
                super::language_button(),
                WS_TABSTOP,
                266,
                505,
                96,
                30,
            );
            child(
                CHECK_UPDATE,
                w!("BUTTON"),
                tr("检查更新", "Check for updates"),
                WS_TABSTOP,
                368,
                505,
                132,
                30,
            );
            return Ok(panel);
        }
        let y = 14;
        child(
            LIST,
            w!("LISTBOX"),
            "",
            WS_BORDER | WS_TABSTOP | WS_VSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
            14,
            y,
            492,
            361 - y,
        );
        child(
            PREVIEW,
            w!("STATIC"),
            "",
            SS_BITMAP | SS_CENTERIMAGE,
            14,
            366,
            50,
            50,
        );
        for i in 0..4 {
            child(
                BUTTONS + i,
                w!("BUTTON"),
                "",
                WS_TABSTOP,
                76 + i as i32 * 109,
                375,
                102,
                32,
            );
        }
        child(STATUS, w!("STATIC"), "", label, 14, 416, 492, 24);
        Ok(panel)
    }

    unsafe fn control(&self, id: usize) -> HWND {
        GetDlgItem(self.hwnd, id as i32)
    }
    unsafe fn status(&self, text: &str) {
        SetWindowTextW(self.control(STATUS), wide(&commands::line(text)).as_ptr());
    }
    unsafe fn selected(&self) -> Option<&Row> {
        self.rows
            .get(SendMessageW(self.control(LIST), LB_GETCURSEL, 0, 0) as usize)
    }

    unsafe fn refresh(&mut self, core: &Arc<Core>) {
        if self.page == Page::Settings {
            let cfg = core.config.get();
            for (i, k) in Setting::ALL.into_iter().enumerate() {
                SendMessageW(
                    self.control(OPTIONS + i),
                    BM_SETCHECK,
                    k.get(&cfg) as usize,
                    0,
                );
            }
        }
        let rows = commands::rows(core, self.page);
        if rows == self.rows && !rows.is_empty() {
            return;
        }
        let list = self.control(LIST);
        let selected = self
            .selected()
            .and_then(|old| rows.iter().position(|r| r.id == old.id))
            .unwrap_or(0);
        let top = SendMessageW(list, LB_GETTOPINDEX, 0, 0);
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for row in &rows {
            let text = if self.page == Page::History {
                format!("{}   {}", row.detail, row.title)
            } else {
                format!("{}   {}", row.title, row.detail)
            };
            SendMessageW(list, LB_ADDSTRING, 0, wide(&text).as_ptr() as _);
        }
        if self.page == Page::Settings {
            if rows.is_empty() {
                SendMessageW(
                    list,
                    LB_ADDSTRING,
                    0,
                    wide(tr(
                        "  尚未发现设备，请在另一台设备上打开同频",
                        "  No devices found. Open SyncWave on another computer.",
                    ))
                    .as_ptr() as _,
                );
            }
            EnableWindow(list, (!rows.is_empty()) as i32);
        } else if rows.is_empty() {
            self.status(tr("暂无记录", "No history yet"));
        } else if self.rows.is_empty() {
            self.status("");
        }
        self.rows = rows;
        SendMessageW(list, LB_SETCURSEL, selected, 0);
        SendMessageW(list, LB_SETTOPINDEX, top as _, 0);
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        InvalidateRect(list, null(), 1);
        self.update_actions();
    }

    unsafe fn update_actions(&self) {
        let row = self.selected();
        let count = if self.page == Page::Settings { 2 } else { 4 };
        for i in 0..count {
            let btn = self.control(BUTTONS + i);
            if let Some((label, _)) = row.and_then(|r| r.buttons.get(i)) {
                SetWindowTextW(btn, wide(label).as_ptr());
                ShowWindow(btn, SW_SHOW);
            } else {
                ShowWindow(btn, SW_HIDE);
            }
        }
        if self.page == Page::Settings {
            return;
        }
        let mut bitmap = null_mut();
        if let Some(image) = row
            .and_then(|r| r.thumb.as_ref())
            .and_then(|p| image::open(p).ok())
        {
            let edge = px(48) as u32;
            let mut rgba = image.thumbnail(edge, edge).into_rgba8();
            for p in rgba.pixels_mut() {
                p.0.swap(0, 2);
                p.0[3] = 0;
            }
            bitmap = CreateBitmap(
                rgba.width() as _,
                rgba.height() as _,
                1,
                32,
                rgba.as_ptr().cast(),
            );
        }
        let old = SendMessageW(
            self.control(PREVIEW),
            STM_SETIMAGE,
            IMAGE_BITMAP as _,
            bitmap as _,
        );
        if old != 0 {
            DeleteObject(old as _);
        }
    }

    unsafe fn command(&self, core: &Arc<Core>, wp: usize) {
        let id = wp & 0xffff;
        let notification = (wp >> 16) as u32;
        let action = match id {
            SAVE => {
                let mut buf = [0u16; 66];
                let len = GetWindowTextW(self.control(NAME), buf.as_mut_ptr(), buf.len() as i32);
                Action::Rename(String::from_utf16_lossy(&buf[..len as usize]))
            }
            SAVE_LIMIT => {
                let mut buf = [0u16; 11];
                let len = GetWindowTextW(self.control(LIMIT), buf.as_mut_ptr(), buf.len() as i32);
                Action::ReceiveLimit(String::from_utf16_lossy(&buf[..len as usize]))
            }
            CHECK_UPDATE => {
                post(Event::CheckUpdate);
                return;
            }
            LANGUAGE => Action::SwitchLanguage,
            FOLDER => Action::ReceiveDir,
            DISCOVER => Action::Discover,
            LIST if notification == LBN_SELCHANGE => {
                self.update_actions();
                return;
            }
            LIST if notification == LBN_DBLCLK => {
                let Some((_, Action::Paste(id))) = self.selected().and_then(|r| r.buttons.first())
                else {
                    return;
                };
                Action::Paste(id.clone())
            }
            id if (OPTIONS..OPTIONS + 4).contains(&id) => Action::Toggle(
                Setting::ALL[id - OPTIONS],
                SendMessageW(self.control(id), BM_GETCHECK, 0, 0) == BST_CHECKED as isize,
            ),
            id if (BUTTONS..BUTTONS + 4).contains(&id) => {
                let Some((_, a)) = self.selected().and_then(|r| r.buttons.get(id - BUTTONS)) else {
                    return;
                };
                a.clone()
            }
            _ => return,
        };
        commands::perform(core, self.page, action);
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            if self.page == Page::History {
                let old = SendMessageW(self.control(PREVIEW), STM_SETIMAGE, IMAGE_BITMAP as _, 0);
                if old != 0 {
                    DeleteObject(old as _);
                }
            }
            DestroyWindow(self.hwnd);
            if !self.heading_font.is_null() {
                DeleteObject(self.heading_font);
            }
        }
    }
}
