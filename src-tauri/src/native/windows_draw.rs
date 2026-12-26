//! Retained GDI surface. Only a data or UI change redraws the layout; exposing a
//! window just copies pixels. Native edit and button HWNDs keep focus and input.
use super::*;
use windows_sys::Win32::UI::{
    Controls::WM_MOUSELEAVE,
    Input::KeyboardAndMouse::{GetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
};

const SURFACE: *const u16 = w!("SyncWave.Surface");
const DARK: *const u16 = w!("SyncWave.Dark");
const HOT: *const u16 = w!("SyncWave.Hot");

pub(super) fn dark_mode() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
        .is_ok_and(|light| light == 0)
}

// Palette values are written as HTML RGB, converted to COLORREF only here.
fn rgb(color: u32) -> u32 {
    color.swap_bytes() >> 8
}

#[derive(Clone, Copy)]
pub(super) struct Theme {
    pub bg: u32,
    pub edge: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub soft: u32,
    pub switch_on: u32,
    pub off: u32,
    pub dark: bool,
}

impl Theme {
    pub fn new(dark: bool) -> Self {
        let pick = |light, night| if dark { night } else { light };
        Self {
            bg: pick(0xffffff, 0x1b1d1f),
            edge: pick(0xe5e7e7, 0x353839),
            text: pick(0x282d30, 0xefefef),
            muted: pick(0x63696c, 0xb2b6b8),
            accent: pick(0x006c5a, 0x72dcc6),
            soft: pick(0xdaf6ef, 0x193d3c),
            switch_on: pick(0x00846c, 0x1fb196),
            off: pick(0xb8c1c7, 0x58636d),
            dark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Area(pub i32, pub i32, pub i32, pub i32);
impl Area {
    fn pixels(self) -> RECT {
        let Self(x, y, w, h) = self;
        RECT {
            left: px(x),
            top: px(y),
            right: px(x + w),
            bottom: px(y + h),
        }
    }
    pub unsafe fn place(self, hwnd: HWND) {
        let r = self.pixels();
        SetWindowPos(
            hwnd,
            null_mut(),
            r.left,
            r.top - GetScrollPos(GetParent(hwnd), SB_VERT),
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW,
        );
    }
}

pub(super) struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    pub body: HFONT,
    pub small: HFONT,
    pub bold: HFONT,
    pub t: Theme,
}

impl Canvas {
    pub unsafe fn new(hwnd: HWND, width: i32, height: i32) -> io::Result<Self> {
        let screen = GetDC(hwnd);
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, px(width), px(height));
        ReleaseDC(hwnd, screen);
        if dc.is_null() || bitmap.is_null() || SetPropW(hwnd, SURFACE, dc) == 0 {
            let err = io::Error::last_os_error();
            DeleteDC(dc);
            DeleteObject(bitmap);
            return Err(err);
        }
        SelectObject(dc, bitmap);
        SelectObject(dc, GetStockObject(DC_PEN));
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SetBkMode(dc, TRANSPARENT as i32);
        let t = Theme::new(dark_mode());
        let canvas = Self {
            dc,
            bitmap,
            t,
            body: ui_font(15, 400),
            small: ui_font(13, 400),
            bold: ui_font(15, 600),
        };
        canvas.apply_theme(hwnd);
        canvas.rect(Area(0, 0, width, height), t.bg);
        Ok(canvas)
    }

    pub unsafe fn apply_theme(&self, hwnd: HWND) {
        use windows_sys::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
        };
        let dark = i32::from(self.t.dark);
        if self.t.dark {
            SetPropW(hwnd, DARK, 1usize as _);
        } else {
            RemovePropW(hwnd, DARK);
        }
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast(),
            4,
        );
    }

    pub fn rect(&self, a: Area, color: u32) {
        unsafe {
            SetDCBrushColor(self.dc, rgb(color));
            FillRect(self.dc, &a.pixels(), GetStockObject(DC_BRUSH));
        }
    }
    pub fn round(&self, a: Area, r: i32, color: u32, edge: u32) {
        let b = a.pixels();
        unsafe {
            SetDCBrushColor(self.dc, rgb(color));
            SetDCPenColor(self.dc, rgb(edge));
            RoundRect(
                self.dc,
                b.left,
                b.top,
                b.right,
                b.bottom,
                px(2 * r),
                px(2 * r),
            );
        }
    }
    pub fn measure(&self, text: &str, font: HFONT) -> i32 {
        let mut size: SIZE = unsafe { zeroed() };
        let buf = wide(text);
        unsafe {
            SelectObject(self.dc, font);
            GetTextExtentPoint32W(self.dc, buf.as_ptr(), buf.len() as i32 - 1, &mut size);
        }
        (size.cx * 96 + px(96) - 1) / px(96)
    }
    pub fn text(&self, a: Area, s: &str, font: HFONT, color: u32, flags: u32) {
        unsafe {
            SelectObject(self.dc, font);
            SetTextColor(self.dc, rgb(color));
            DrawTextW(
                self.dc,
                wide(s).as_ptr(),
                -1,
                &mut a.pixels(),
                flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
    }
    pub fn symbol(&self, area: Area, bytes: &[u8], color: u32) {
        let edge = px(crate::native::SYMBOL_SIZE) as u32;
        let mut image = image::load_from_memory(bytes)
            .expect("settings symbol")
            .resize_exact(edge, edge, image::imageops::FilterType::Triangle)
            .into_rgba8();
        let [_, r, g, b] = color.to_be_bytes();
        for pixel in image.pixels_mut() {
            pixel.0[..3].copy_from_slice(&[r, g, b]);
        }
        self.image(area, &image, self.t.bg);
    }

    pub fn image(&self, a: Area, image: &image::RgbaImage, bg: u32) {
        let mut pixels = image.clone();
        for p in pixels.pixels_mut() {
            let alpha = p[3] as u32;
            for i in 0..3 {
                let base = (bg >> (16 - i * 8)) & 255;
                p[i] = ((p[i] as u32 * alpha + base * (255 - alpha)) / 255) as u8;
            }
            p.0.swap(0, 2);
        }
        let (w, h) = (pixels.width() as i32, pixels.height() as i32);
        let mut info: BITMAPINFO = unsafe { zeroed() };
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as _;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        unsafe {
            SetDIBitsToDevice(
                self.dc,
                px(a.0) + (px(a.2) - w) / 2,
                px(a.1) + (px(a.3) - h) / 2,
                w as _,
                h as _,
                0,
                0,
                0,
                h as _,
                pixels.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
            );
        }
    }

    // Small line icons use the same geometry on every Windows version, without
    // depending on a particular icon font or the system's emoji fallback.
    pub fn icon(&self, x: i32, y: i32, glyph: Icon, color: u32) {
        let dc = self.dc;
        unsafe {
            let pen = CreatePen(PS_SOLID, px(1).max(1), rgb(color));
            let previous = SelectObject(dc, pen);
            let brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
            let line = |points: &[(i32, i32)]| {
                MoveToEx(dc, px(x + points[0].0), px(y + points[0].1), null_mut());
                for (dx, dy) in &points[1..] {
                    LineTo(dc, px(x + dx), px(y + dy));
                }
            };
            let box_ = |l, t, r, b| {
                RoundRect(dc, px(x + l), px(y + t), px(x + r), px(y + b), px(4), px(4));
            };
            let circle = |cx, cy, r| {
                Ellipse(
                    dc,
                    px(x + cx - r),
                    px(y + cy - r),
                    px(x + cx + r),
                    px(y + cy + r),
                );
            };
            use Icon::*;
            match glyph {
                Chevron => line(&[(5, 8), (10, 13), (15, 8)]),
                Power => {
                    line(&[(10, 2), (10, 10)]);
                    line(&[
                        (6, 5),
                        (3, 8),
                        (3, 13),
                        (6, 16),
                        (10, 17),
                        (14, 16),
                        (17, 13),
                        (17, 8),
                        (14, 5),
                    ]);
                }
                Check => line(&[(2, 10), (8, 16), (18, 4)]),
                Close => {
                    line(&[(4, 4), (16, 16)]);
                    line(&[(16, 4), (4, 16)]);
                }
                Search => {
                    circle(8, 8, 6);
                    line(&[(12, 12), (18, 18)]);
                }
                Folder => line(&[(1, 16), (1, 4), (8, 4), (10, 6), (18, 6), (18, 16), (1, 16)]),
                File => {
                    box_(3, 1, 17, 19);
                    line(&[(6, 6), (14, 6)]);
                    line(&[(6, 10), (14, 10)]);
                    line(&[(6, 14), (11, 14)]);
                }
                Text => {
                    for dy in [4, 8, 12, 16] {
                        line(&[(2, dy), (if dy == 16 { 12 } else { 18 }, dy)]);
                    }
                }
                Link => {
                    circle(10, 10, 9);
                    line(&[(6, 14), (9, 8), (14, 6), (11, 12), (6, 14)]);
                }
                Image => {
                    box_(1, 2, 19, 18);
                    circle(6, 7, 2);
                    line(&[(2, 16), (11, 8), (17, 14)]);
                }
                More => {
                    for dx in [4, 10, 16] {
                        self.round(Area(x + dx - 1, y + 9, 3, 3), 2, color, color);
                    }
                }
            }
            SelectObject(dc, brush);
            SelectObject(dc, previous);
            DeleteObject(pen);
        }
    }
}

pub(super) enum Icon {
    Chevron,
    Check,
    Power,
    Close,
    Search,
    Folder,
    File,
    Text,
    Link,
    Image,
    More,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            for object in [self.bitmap, self.body, self.small, self.bold] {
                DeleteObject(object);
            }
        }
    }
}

pub(super) unsafe fn detach(hwnd: HWND) {
    RemovePropW(hwnd, SURFACE);
    RemovePropW(hwnd, DARK);
}

pub(super) unsafe fn edit_color(hwnd: HWND, dc: HDC) -> LRESULT {
    let t = Theme::new(!GetPropW(hwnd, DARK).is_null());
    SetTextColor(dc, rgb(t.text));
    SetBkColor(dc, rgb(t.bg));
    SetDCBrushColor(dc, rgb(t.bg));
    GetStockObject(DC_BRUSH) as _
}

pub(super) unsafe fn paint(hwnd: HWND, parent: HWND) {
    let mut ps = zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let src = GetPropW(parent, SURFACE);
    if !src.is_null() {
        let mut origin: POINT = zeroed();
        MapWindowPoints(hwnd, parent, &mut origin, 1);
        origin.y += GetScrollPos(parent, SB_VERT);
        let mut r: RECT = zeroed();
        GetClientRect(hwnd, &mut r);
        BitBlt(
            dc, 0, 0, r.right, r.bottom, src, origin.x, origin.y, SRCCOPY,
        );
        if hwnd != parent && (GetFocus() == hwnd || !GetPropW(hwnd, HOT).is_null()) {
            let old_pen = SelectObject(dc, GetStockObject(DC_PEN));
            let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
            let theme = Theme::new(!GetPropW(parent, DARK).is_null());
            let edge = if GetFocus() == hwnd {
                theme.accent
            } else {
                theme.switch_on
            };
            SetDCPenColor(dc, rgb(edge));
            RoundRect(dc, 0, 0, r.right, r.bottom, px(15), px(15));
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
        }
    }
    EndPaint(hwnd, &ps);
}

// Native buttons retain keyboard, screen reader and click behavior. Only their
// paint layer is replaced; no application pointers travel in window messages.
pub(super) unsafe extern "system" fn button_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd, GetParent(hwnd));
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(null_mut(), IDC_HAND));
            return 1;
        }
        WM_MOUSEMOVE if GetPropW(hwnd, HOT).is_null() => {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            if TrackMouseEvent(&mut track) != 0 {
                SetPropW(hwnd, HOT, 1usize as _);
                InvalidateRect(hwnd, null(), 0);
            }
        }
        WM_MOUSELEAVE => {
            RemovePropW(hwnd, HOT);
            InvalidateRect(hwnd, null(), 0);
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            InvalidateRect(hwnd, null(), 0);
        }
        WM_NCDESTROY => {
            RemovePropW(hwnd, HOT);
            RemoveWindowSubclass(hwnd, Some(button_proc), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}
