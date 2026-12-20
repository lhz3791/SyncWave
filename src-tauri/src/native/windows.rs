//! Win32 标准控件和 Shell_NotifyIcon。原生句柄仅在消息线程使用。
#[path = "windows_draw.rs"]
mod draw;
#[path = "windows_panel.rs"]
mod panel;
use super::{Discovery, Event, Page};
use crate::i18n::tr;
use crate::{
    commands::{self, Action, Row, Setting},
    state::Core,
};
use panel::Panel;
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
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForSystem, Shell::*, WindowsAndMessaging::*},
    },
};

const CLASS: *const u16 = w!("SyncWave.Native");
const TRAY: u32 = WM_APP + 1;
const WAKE: u32 = WM_APP + 2;
const COMMAND: u32 = WM_APP + 3;
const CLOSE: u32 = WM_APP + 4;
const SCROLL: u32 = WM_APP + 5;
const CONTEXT: u32 = WM_APP + 6;
const THEME: u32 = WM_APP + 7;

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
            PostMessageW(hwnd, COMMAND, wp, lp);
        }
        WM_VSCROLL => {
            PostMessageW(hwnd, SCROLL, wp, lp);
        }
        WM_THEMECHANGED | WM_SETTINGCHANGE => {
            PostMessageW(hwnd, THEME, 0, 0);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_CONTEXTMENU if wp != hwnd as usize => {
            PostMessageW(hwnd, CONTEXT, wp, 0);
        }
        WM_PAINT => draw::paint(hwnd, hwnd),
        WM_DRAWITEM | WM_ERASEBKGND => return 1,
        WM_NCDESTROY => {
            draw::detach(hwnd);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_CTLCOLOREDIT => return draw::edit_color(hwnd, wp as HDC),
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
    // SAFETY: 窗口、原生控件和 GDI 资源仅在本线程创建、使用和释放。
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
                                *slot = Some(Panel::new(&core, page)?);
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
                            if let Some(p) = &mut panels[page as usize] {
                                p.status(&core, &text);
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
                if p.message(&core, &msg) {
                    continue;
                }
                if msg.message == CLOSE || (msg.message == WM_KEYDOWN && msg.wParam == 27) {
                    slot.take();
                    continue;
                }
                if IsDialogMessageW(p.hwnd, &msg) != 0 {
                    continue;
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        drop(panels);
        Shell_NotifyIconW(NIM_DELETE, &tray_data(host));
        DestroyWindow(host);
    }
    Ok(())
}

fn px(v: i32) -> i32 {
    // System-DPI aware (windows.manifest); Windows scales the complete window
    // when moving it to a monitor with a different scale factor.
    static DPI: OnceLock<i32> = OnceLock::new();
    (v * DPI.get_or_init(|| unsafe { GetDpiForSystem() as i32 }) + 48) / 96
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
        if crate::i18n::english() {
            w!("Segoe UI")
        } else {
            w!("Microsoft YaHei UI")
        },
    )
}
