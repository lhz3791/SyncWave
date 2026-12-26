//! Retained GDI surface. Only a data or UI change redraws the layout; exposing a
//! window just copies pixels. Native edit and button HWNDs keep focus and input.
use super::*;
use std::{cell::RefCell, collections::HashMap};
use windows_sys::Win32::UI::{
    Controls::WM_MOUSELEAVE,
    Input::KeyboardAndMouse::{GetCapture, GetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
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
    pub off: u32,
    pub dark: bool,
}

impl Theme {
    pub fn new(dark: bool) -> Self {
        let pick = |light, night| if dark { night } else { light };
        Self {
            bg: pick(0xffffff, 0x1c1c1c),
            edge: pick(0xe5e5e5, 0x383838),
            text: pick(0x262626, 0xefefef),
            muted: pick(0x666666, 0xb4b4b4),
            accent: pick(0x202020, 0xf2f2f2),
            soft: pick(0xf0f0f0, 0x303030),
            off: pick(0xbcbcbc, 0x666666),
            dark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Area(pub i32, pub i32, pub i32, pub i32);
impl Area {
    pub(super) fn pixels(self) -> RECT {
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
    masks: RefCell<HashMap<&'static [u8], image::GrayImage>>,
    pub font: HFONT,
    caption: HFONT,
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
        let font = ui_font(14);
        SelectObject(dc, font);
        let t = Theme::new(dark_mode());
        let canvas = Self {
            dc,
            bitmap,
            t,
            masks: RefCell::default(),
            font,
            caption: ui_font(13),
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
    pub fn round(&self, a: Area, r: i32, color: u32) {
        let b = a.pixels();
        unsafe {
            SetDCBrushColor(self.dc, rgb(color));
            SetDCPenColor(self.dc, rgb(color));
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
    pub fn measure(&self, text: &str) -> i32 {
        let mut size: SIZE = unsafe { zeroed() };
        let buf = wide(text);
        unsafe {
            GetTextExtentPoint32W(self.dc, buf.as_ptr(), buf.len() as i32 - 1, &mut size);
        }
        (size.cx * 96 + px(96) - 1) / px(96)
    }
    pub fn text(&self, a: Area, s: &str, color: u32, flags: u32) {
        unsafe {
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
    pub fn caption(&self, a: Area, s: &str) {
        unsafe {
            let old = SelectObject(self.dc, self.caption);
            self.text(a, s, self.t.muted, DT_RIGHT);
            SelectObject(self.dc, old);
        }
    }

    // A canvas lives at a single DPI. Cache only alpha so a theme change can
    // recolor the same mask without decoding another PNG for every history row.
    pub fn symbol(&self, area: Area, bytes: &'static [u8], color: u32) {
        self.symbol_on(area, bytes, color, self.t.bg);
    }

    pub fn more(&self, area: Area) {
        self.symbol_on(
            area,
            include_bytes!("symbols/more.png"),
            self.t.muted,
            self.t.soft,
        );
    }

    fn symbol_on(&self, area: Area, bytes: &'static [u8], color: u32, bg: u32) {
        let mut masks = self.masks.borrow_mut();
        let alpha = masks.entry(bytes).or_insert_with(|| {
            let edge = px(crate::native::SYMBOL_SIZE) as u32;
            let src = image::load_from_memory(bytes)
                .expect("embedded symbol")
                .into_rgba8();
            let mask = image::GrayImage::from_fn(src.width(), src.height(), |x, y| {
                image::Luma([src.get_pixel(x, y)[3]])
            });
            image::imageops::resize(&mask, edge, edge, image::imageops::FilterType::Lanczos3)
        });
        let [_, r, g, b] = color.to_be_bytes();
        let icon = image::RgbaImage::from_fn(alpha.width(), alpha.height(), |x, y| {
            image::Rgba([r, g, b, alpha.get_pixel(x, y)[0]])
        });
        self.blit(area, icon, bg);
    }

    // Composite the knob into the track before painting. Its bounding box
    // otherwise covers the antialiased pixels outside the rounded ends.
    pub fn pill(&self, area: Area, color: u32, knob: Option<(bool, u32)>) {
        let (w, h) = (px(area.2) as u32, px(area.3) as u32);
        let radius = w.min(h) as f32 * 0.5;
        let [_, r, g, b] = color.to_be_bytes();
        let image = image::RgbaImage::from_fn(w, h, |x, y| {
            let x = x as f32 + 0.5;
            let y = y as f32 + 0.5;
            let dy = (radius - y.min(h as f32 - y)).max(0.0);
            let coverage = |dx: f32, r: f32| (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            let dx = (radius - x.min(w as f32 - x)).max(0.0);
            let mut pixel = image::Rgba([r, g, b, (coverage(dx, radius) * 255.0).round() as u8]);
            if let Some((on, fill)) = knob {
                let cx = if on { w as f32 - radius } else { radius };
                let a = coverage(x - cx, radius * 7.0 / 9.0);
                for (dst, src) in pixel.0[..3].iter_mut().zip(&fill.to_be_bytes()[1..]) {
                    *dst = (*dst as f32 * (1.0 - a) + *src as f32 * a).round() as u8;
                }
            }
            pixel
        });
        self.blit(area, image, self.t.bg);
    }

    pub fn image(&self, a: Area, image: &image::RgbaImage, bg: u32) {
        self.blit(a, image.clone(), bg);
    }

    fn blit(&self, a: Area, mut pixels: image::RgbaImage, bg: u32) {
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

    pub fn icon(&self, x: i32, y: i32, glyph: Icon, color: u32) {
        self.icon_on(x, y, glyph, color, self.t.bg);
    }

    pub fn icon_on(&self, x: i32, y: i32, glyph: Icon, color: u32, bg: u32) {
        let bytes: &'static [u8] = match glyph {
            Icon::Chevron => include_bytes!("symbols/chevron.png"),
            Icon::Check => include_bytes!("symbols/check.png"),
            Icon::Power => include_bytes!("symbols/power.png"),
            Icon::Close => include_bytes!("symbols/close.png"),
            Icon::Search => include_bytes!("symbols/search.png"),
            Icon::Folder => include_bytes!("symbols/folder.png"),
            Icon::File => include_bytes!("symbols/file.png"),
            Icon::Text => include_bytes!("symbols/text.png"),
            Icon::Link => include_bytes!("symbols/link.png"),
            Icon::Image => include_bytes!("symbols/image.png"),
        };
        self.symbol_on(Area(x, y, 20, 20), bytes, color, bg);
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
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
            for font in [self.font, self.caption] {
                if font != GetStockObject(DEFAULT_GUI_FONT) {
                    DeleteObject(font);
                }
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

pub(super) unsafe fn paint(hwnd: HWND, parent: HWND, highlight: bool) {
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
        if highlight {
            // Tint a rounded portion of the retained image, keeping the native
            // button and the cached text and icons intact.
            let saved = SaveDC(dc);
            let region = CreateRoundRectRgn(0, 0, r.right + 1, r.bottom + 1, px(16), px(16));
            if saved != 0 && !region.is_null() {
                ExtSelectClipRgn(dc, region, RGN_AND);
                let tint = if GetPropW(parent, DARK).is_null() {
                    BLACK_BRUSH
                } else {
                    WHITE_BRUSH
                };
                FillRect(dc, &r, GetStockObject(tint));
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: if GetCapture() == hwnd {
                        210
                    } else if GetFocus() == hwnd {
                        225
                    } else {
                        236
                    },
                    AlphaFormat: 0,
                };
                if GdiAlphaBlend(
                    dc, 0, 0, r.right, r.bottom, src, origin.x, origin.y, r.right, r.bottom, blend,
                ) == 0
                {
                    BitBlt(
                        dc, 0, 0, r.right, r.bottom, src, origin.x, origin.y, SRCCOPY,
                    );
                }
            }
            if saved != 0 {
                RestoreDC(dc, saved);
            }
            if !region.is_null() {
                DeleteObject(region);
            }
        }
    }
    EndPaint(hwnd, &ps);
}

// Keep the native scrollbar's range and accessibility API. Paint the same
// cached surface as the rest of the panel, without the system arrow buttons.
pub(super) unsafe extern "system" fn scrollbar_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd, GetParent(hwnd), false);
            return 0;
        }
        // The stock control also draws directly during hover and capture
        // changes, outside WM_PAINT. Panel::message handles the pointer.
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => {
            return 0
        }
        WM_CAPTURECHANGED => {
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(scrollbar_proc), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

pub(super) unsafe fn track_leave(hwnd: HWND) -> bool {
    let mut track = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as _,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    TrackMouseEvent(&mut track) != 0
}

// Native buttons retain keyboard, screen reader and click behavior. Only their
// paint layer is replaced; no application pointers travel in window messages.
pub(super) unsafe extern "system" fn button_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    row_body: usize,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            // The row body shares the highlight painted behind its actions.
            let highlight = row_body == 0 && (GetFocus() == hwnd || !GetPropW(hwnd, HOT).is_null());
            paint(hwnd, GetParent(hwnd), highlight);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(null_mut(), IDC_HAND));
            return 1;
        }
        WM_MOUSEMOVE if GetPropW(hwnd, HOT).is_null() => {
            if track_leave(hwnd) {
                SetPropW(hwnd, HOT, 1usize as _);
                InvalidateRect(hwnd, null(), 0);
            }
        }
        WM_MOUSELEAVE => {
            RemovePropW(hwnd, HOT);
            InvalidateRect(hwnd, null(), 0);
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED => {
            InvalidateRect(hwnd, null(), 0);
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            PostMessageW(GetParent(hwnd), ROW_FOCUS, 0, 0);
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
