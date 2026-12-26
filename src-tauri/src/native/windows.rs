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
        UI::{
            HiDpi::{
                GetDpiForMonitor, GetDpiForSystem, GetSystemMetricsForDpi,
                SystemParametersInfoForDpi, MDT_EFFECTIVE_DPI,
            },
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
const SCROLL: u32 = WM_APP + 5;
const CONTEXT: u32 = WM_APP + 6;
const THEME: u32 = WM_APP + 7;
const ROW_FOCUS: u32 = WM_APP + 8;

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

struct Menu {
    hwnd: HWND,
    panels: [Panel; 2],
}

impl Menu {
    unsafe fn new(host: HWND, core: &Arc<Core>) -> io::Result<Self> {
        let mut point: POINT = zeroed();
        GetCursorPos(&mut point);
        let mut monitor: MONITORINFO = zeroed();
        monitor.cbSize = size_of::<MONITORINFO>() as _;
        let display = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(display, &mut monitor) == 0 {
            return Err(io::Error::last_os_error());
        }
        let (mut dpi, mut dpi_y) = (0, 0);
        if GetDpiForMonitor(display, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) != 0 || dpi == 0 {
            dpi = GetDpiForSystem();
        }
        MENU_DPI.set(dpi as i32);
        let area = monitor.rcWork;
        let settings = Page::Settings.height();
        let history = Page::History.height().min(
            ((area.bottom - area.top - 12) * 96 / px(96) - settings).max(panel::MIN_HISTORY_HEIGHT),
        );
        let w = px(super::PANEL_W) + 2 * GetSystemMetricsForDpi(SM_CXBORDER, dpi);
        let h = px(history) + px(settings) + 2 * GetSystemMetricsForDpi(SM_CYBORDER, dpi);
        let (x, y) = super::centered_origin(
            (
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
            ),
            w,
            h,
        );
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("SyncWave"),
            WS_POPUP | WS_BORDER | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            host,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = (|| -> io::Result<[Panel; 2]> {
            Ok([
                Panel::new(core, Page::History, hwnd, 0, history)?,
                Panel::new(core, Page::Settings, hwnd, history, settings)?,
            ])
        })();
        let mut panels = match result {
            Ok(p) => p,
            Err(e) => {
                DestroyWindow(hwnd);
                return Err(e);
            }
        };
        for panel in &mut panels {
            panel.refresh(core);
        }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        Ok(Self { hwnd, panels })
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        TRAY if lp as u32 == WM_LBUTTONUP => post(Event::Open(Page::History)),
        TRAY if matches!(lp as u32, WM_RBUTTONUP | WM_CONTEXTMENU) => post(Event::ContextMenu),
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
        WM_ACTIVATE
            if wp & 0xffff == WA_INACTIVE as usize
                && GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_POPUP != 0 =>
        {
            PostMessageW(hwnd, CLOSE, 0, 0);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_PAINT => draw::paint(hwnd, hwnd, false),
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
        // Discard the cached bitmap when the display scale changes mid-popup.
        WM_CLOSE | WM_DPICHANGED => {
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
        let mut menu: Option<Menu> = None;
        super::ready(&core, initial);
        let mut msg: MSG = zeroed();
        'pump: while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.hwnd == host && msg.message == WAKE {
                while let Ok(event) = rx.try_recv() {
                    match event {
                        Event::Open(page) => {
                            if menu.is_none() {
                                menu = Some(Menu::new(host, &core)?);
                            }
                            let popup = menu.as_ref().unwrap();
                            SetForegroundWindow(popup.hwnd);
                            if page == Page::History {
                                popup.panels[0].focus_search();
                            }
                        }
                        Event::ContextMenu => {
                            menu.take();
                            let popup = CreatePopupMenu();
                            if popup.is_null() {
                                continue;
                            }
                            let mut point: POINT = zeroed();
                            GetCursorPos(&mut point);
                            AppendMenuW(popup, MF_STRING, 1, wide(tr("退出", "Quit")).as_ptr());
                            SetForegroundWindow(host);
                            let choice = TrackPopupMenu(
                                popup,
                                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                                point.x,
                                point.y,
                                0,
                                host,
                                null(),
                            );
                            DestroyMenu(popup);
                            PostMessageW(host, WM_NULL, 0, 0);
                            if choice == 1 {
                                break 'pump;
                            }
                        }
                        Event::Dismiss => {
                            menu.take();
                        }
                        Event::Changed(page) => {
                            if let Some(popup) = &mut menu {
                                popup.panels[page as usize].refresh(&core);
                            }
                        }
                        Event::Status(_page, text) => {
                            if let Some(popup) = &mut menu {
                                // The shared footer has room for feedback without
                                // reserving a blank line below the history.
                                popup.panels[Page::Settings as usize].status(&core, &text);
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
                        Event::Upgrade => crate::update::upgrade(&core),
                        Event::Quit => break 'pump,
                    }
                }
                continue;
            }
            if let Some(popup) = &mut menu {
                if msg.hwnd == popup.hwnd && msg.message == THEME {
                    for panel in &mut popup.panels {
                        panel.message(&core, &msg);
                    }
                    continue;
                }
                if let Some(p) = popup
                    .panels
                    .iter_mut()
                    .find(|p| p.hwnd == msg.hwnd || IsChild(p.hwnd, msg.hwnd) != 0)
                {
                    if p.message(&core, &msg) {
                        continue;
                    }
                }
                if msg.hwnd == popup.hwnd || IsChild(popup.hwnd, msg.hwnd) != 0 {
                    if msg.message == CLOSE || (msg.message == WM_KEYDOWN && msg.wParam == 27) {
                        menu.take();
                        continue;
                    }
                    if IsDialogMessageW(popup.hwnd, &msg) != 0 {
                        continue;
                    }
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        drop(menu);
        Shell_NotifyIconW(NIM_DELETE, &tray_data(host));
        DestroyWindow(host);
    }
    Ok(())
}

thread_local! {
    // The UI thread owns one popup. Re-evaluate its monitor on every open.
    static MENU_DPI: std::cell::Cell<i32> = const { std::cell::Cell::new(96) };
}

fn px(v: i32) -> i32 {
    (v * MENU_DPI.get() + 48) / 96
}

unsafe fn ui_font(min_px: i32) -> HFONT {
    // Retain the system face, weight, smoothing and any larger user-selected size.
    let mut metrics: NONCLIENTMETRICSW = zeroed();
    metrics.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
    if SystemParametersInfoForDpi(
        SPI_GETNONCLIENTMETRICS,
        metrics.cbSize,
        (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
        0,
        MENU_DPI.get() as u32,
    ) != 0
    {
        let mut dialog = metrics.lfMessageFont;
        if dialog.lfHeight.abs() < px(min_px) {
            dialog.lfHeight = -px(min_px);
        }
        let font = CreateFontIndirectW(&dialog);
        if !font.is_null() {
            return font;
        }
    }
    GetStockObject(DEFAULT_GUI_FONT)
}
