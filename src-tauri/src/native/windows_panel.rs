//! Native input and focus handling for the two Windows panels. The layout is in
//! logical pixels, shared by painting and hit targets. Never index a changing row
//! by its visible position when handling a click.
use super::draw::{button_proc, Area, Canvas, Icon, Theme};
use super::*;
use crate::commands::{Filter, RowKind};
use std::{collections::HashMap, path::PathBuf};
use windows_sys::Win32::UI::{
    Controls::{SetScrollInfo, EM_SETCUEBANNER, EM_SETLIMITTEXT, EM_SETSEL},
    Input::KeyboardAndMouse::{EnableWindow, GetKeyState, SetFocus},
};

const EDIT: usize = 10;
const SCROLLBAR_ID: usize = 11;
const FIRST_BUTTON: usize = 20;
const TOAST: usize = 1;
// Both pages share one window size, margin and card style.
const PANEL_W: i32 = 536;
const PANEL_H: i32 = 652;
const HISTORY_W: i32 = PANEL_W;
const SETTINGS_W: i32 = PANEL_W;
const ROW_H: i32 = 70;
const HISTORY_TOP: i32 = 114;
const HISTORY_BASE: i32 = 128; // plus the visible history rows
const DEVICE_TOP: i32 = 120;
const SETTINGS_H: i32 = 512; // plus the visible device rows

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Name,
    Limit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Intent {
    Run(Action),
    Toggle(Setting),
    Edit(Field),
    Save,
    Cancel,
    Update,
    Filter(Filter),
    More(String),
    Clear,
}

struct Target {
    area: Area,
    title: String,
    action: Intent,
    enabled: bool,
}

struct Button {
    hwnd: HWND,
    target: Target,
}

pub(super) struct Panel {
    pub hwnd: HWND,
    page: Page,
    canvas: Canvas,
    logo: Option<image::RgbaImage>,
    thumbs: HashMap<PathBuf, image::RgbaImage>,
    edit: HWND,
    editing: Option<Field>,
    previous_value: String,
    scrollbar: HWND,
    buttons: Vec<Button>,
    rows: Vec<Row>,
    filter: Filter,
    query: String,
    top: usize,
    visible: usize,
    total: usize,
    height: i32,
    viewport: i32,
    status: String,
    _discovery: Option<Discovery>,
}

fn logo_size(settings: bool) -> i32 {
    if settings {
        48
    } else {
        40
    }
}

fn thumbnail(image: image::DynamicImage, edge: i32) -> image::RgbaImage {
    let size = px(edge) as u32;
    image.thumbnail(size, size).to_rgba8()
}

fn field_value(cfg: &crate::config::Settings, field: Field) -> String {
    match field {
        Field::Name => cfg.device_name.clone(),
        Field::Limit => cfg.receive_limit_gb.to_string(),
    }
}

fn work_area() -> RECT {
    unsafe {
        let mut area = RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        };
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut area as *mut RECT).cast(), 0);
        area
    }
}

impl Panel {
    pub(super) unsafe fn new(core: &Arc<Core>, page: Page) -> io::Result<Self> {
        let settings = page == Page::Settings;
        let width = if settings { SETTINGS_W } else { HISTORY_W };
        let max_height = PANEL_H;
        let hwnd = CreateWindowExW(
            0,
            CLASS,
            wide(page.title()).as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
            0,
            0,
            px(width),
            px(max_height),
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let canvas = match Canvas::new(hwnd, width, max_height) {
            Ok(c) => c,
            Err(e) => {
                DestroyWindow(hwnd);
                return Err(e);
            }
        };
        let child = |class, flags, id: usize| {
            CreateWindowExW(
                0,
                class,
                null(),
                WS_CHILD | flags,
                0,
                0,
                0,
                0,
                hwnd,
                id as HMENU,
                GetModuleHandleW(null()),
                null(),
            )
        };
        let edit = child(w!("EDIT"), WS_TABSTOP | ES_AUTOHSCROLL as u32, EDIT);
        let scrollbar = child(w!("SCROLLBAR"), SBS_VERT as u32, SCROLLBAR_ID);
        if edit.is_null() || scrollbar.is_null() {
            let err = io::Error::last_os_error();
            DestroyWindow(hwnd);
            return Err(err);
        }
        SendMessageW(edit, WM_SETFONT, canvas.body as _, 0);
        if !settings {
            SendMessageW(edit, EM_SETLIMITTEXT, 180, 0);
            let hint = wide(tr("搜索内容或设备", "Search clips or devices"));
            SendMessageW(edit, EM_SETCUEBANNER, 1, hint.as_ptr() as _);
        }
        Ok(Self {
            hwnd,
            page,
            canvas,
            edit,
            scrollbar,
            editing: None,
            previous_value: String::new(),
            logo: image::load_from_memory(include_bytes!("../../icons/128x128.png"))
                .ok()
                .map(|i| thumbnail(i, logo_size(settings))),
            thumbs: HashMap::new(),
            buttons: vec![],
            rows: vec![],
            filter: Filter::All,
            query: String::new(),
            top: 0,
            visible: 0,
            total: 0,
            height: 0,
            viewport: 0,
            status: String::new(),
            _discovery: settings.then(|| Discovery::start(core)),
        })
    }

    pub(super) unsafe fn refresh(&mut self, core: &Arc<Core>) {
        let rows = commands::rows(core, self.page);
        if rows != self.rows {
            self.thumbs
                .retain(|p, _| rows.iter().any(|r| r.thumb.as_ref() == Some(p)));
            self.rows = rows;
        } else if self.height != 0 && self.page == Page::History {
            return;
        }
        if let Some(field) = self.editing {
            if field_value(&core.config.get(), field) != self.previous_value {
                self.editing = None;
            }
        }
        self.render(core);
    }

    pub(super) unsafe fn status(&mut self, core: &Arc<Core>, text: &str) {
        self.status = commands::line(text);
        KillTimer(self.hwnd, TOAST);
        if !self.status.is_empty() {
            SetTimer(self.hwnd, TOAST, 3000, None);
        }
        self.render(core);
    }

    fn matches(&self) -> impl Iterator<Item = &Row> {
        self.rows
            .iter()
            .filter(|r| self.filter.includes(r, &self.query))
    }

    unsafe fn resize(&mut self, count: usize) {
        let work = work_area();
        let height = ((work.bottom - work.top) * 96 / px(96) - 48).max(1);
        let (width, base, capacity) = if self.page == Page::Settings {
            (SETTINGS_W, SETTINGS_H, count.clamp(1, 2))
        } else {
            (HISTORY_W, HISTORY_BASE, 7)
        };
        self.visible = capacity.min(((height - base) / ROW_H).max(1) as usize);
        self.total = count;
        self.top = self.top.min(count.saturating_sub(self.visible));
        // The window keeps one fixed size on both pages. A short work area (e.g.
        // 1080p at 200%) scrolls the full surface instead of shrinking text.
        let viewport = height.min(PANEL_H);
        let height = (base + self.visible as i32 * ROW_H).max(viewport);
        if self.height == height && self.viewport == viewport {
            return;
        }
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: px(width),
            bottom: px(viewport),
        };
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as _,
            fMask: SIF_RANGE | SIF_PAGE,
            nMin: 0,
            nMax: px(height) - 1,
            nPage: px(viewport) as _,
            nPos: 0,
            nTrackPos: 0,
        };
        SetScrollInfo(self.hwnd, SB_VERT, &info, 1);
        AdjustWindowRect(&mut rect, GetWindowLongW(self.hwnd, GWL_STYLE) as _, 0);
        let bar = if viewport < height {
            GetSystemMetrics(SM_CXVSCROLL)
        } else {
            0
        };
        let (w, h) = (rect.right - rect.left + bar, rect.bottom - rect.top);
        let mut old: RECT = zeroed();
        GetWindowRect(self.hwnd, &mut old);
        let (x, y) = if self.height == 0 {
            (
                (work.left + work.right - w) / 2,
                (work.top + work.bottom - h) / 2,
            )
        } else {
            (old.left, old.top.min(work.bottom - h).max(work.top))
        };
        SetWindowPos(
            self.hwnd,
            null_mut(),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        self.height = height;
        self.viewport = viewport;
    }

    unsafe fn render(&mut self, core: &Arc<Core>) {
        let settings = self.page == Page::Settings;
        let count = if settings {
            self.rows.len()
        } else {
            self.matches().count()
        };
        self.resize(count);
        let width = if settings { SETTINGS_W } else { HISTORY_W };
        let y = if settings { DEVICE_TOP } else { HISTORY_TOP };
        let mut view = View {
            c: &self.canvas,
            targets: vec![],
            field: None,
        };
        view.c.rect(Area(0, 0, width, self.height), view.c.t.bg);
        if let Some(logo) = &self.logo {
            let size = logo_size(settings);
            view.c.image(Area(22, 22, size, size), logo, view.c.t.bg);
        }
        if settings {
            view.settings(
                &core.config.get(),
                self.editing,
                &self.rows[self.top..(self.top + self.visible).min(count)],
                &self.status,
                self.height,
            );
        } else {
            let rows = self
                .rows
                .iter()
                .filter(|r| self.filter.includes(r, &self.query))
                .skip(self.top)
                .take(self.visible);
            view.history(
                self.filter,
                !self.query.is_empty(),
                count,
                rows,
                &mut self.thumbs,
                &self.status,
            );
        }
        if let Some(rect) = view.field {
            rect.place(self.edit);
            ShowWindow(self.edit, SW_SHOWNA);
        } else {
            ShowWindow(self.edit, SW_HIDE);
        }
        if count > self.visible {
            Area(width - 15, y, 13, self.visible as i32 * ROW_H - 4).place(self.scrollbar);
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as _,
                fMask: SIF_POS | SIF_PAGE | SIF_RANGE,
                nMin: 0,
                nMax: count as i32 - 1,
                nPage: self.visible as u32,
                nPos: self.top as i32,
                nTrackPos: 0,
            };
            SetScrollInfo(self.scrollbar, SB_CTL, &info, 1);
            ShowWindow(self.scrollbar, SW_SHOWNA);
        } else {
            ShowWindow(self.scrollbar, SW_HIDE);
        }
        self.reconcile(view.targets);
        RedrawWindow(
            self.hwnd,
            null(),
            null_mut(),
            RDW_INVALIDATE | RDW_ALLCHILDREN,
        );
    }

    // Keep focus and accessibility names on unchanged controls. Replaced buttons
    // get fresh HWNDs, so a queued click cannot apply to a different entry.
    unsafe fn reconcile(&mut self, targets: Vec<Target>) {
        let mut old = std::mem::take(&mut self.buttons);
        for target in targets {
            let h = if let Some(i) = old.iter().position(|b| b.target.action == target.action) {
                let b = old.swap_remove(i);
                if b.target.title != target.title {
                    SetWindowTextW(b.hwnd, wide(&target.title).as_ptr());
                }
                b.hwnd
            } else {
                let h = CreateWindowExW(
                    0,
                    w!("BUTTON"),
                    wide(&target.title).as_ptr(),
                    WS_CHILD | WS_TABSTOP | BS_OWNERDRAW as u32,
                    0,
                    0,
                    0,
                    0,
                    self.hwnd,
                    (FIRST_BUTTON + self.buttons.len()) as HMENU,
                    GetModuleHandleW(null()),
                    null(),
                );
                if h.is_null() {
                    continue;
                }
                SetWindowSubclass(h, Some(button_proc), 1, 0);
                h
            };
            target.area.place(h);
            EnableWindow(h, i32::from(target.enabled));
            ShowWindow(h, SW_SHOWNA);
            self.buttons.push(Button { hwnd: h, target });
        }
        for b in old {
            DestroyWindow(b.hwnd);
        }
    }

    unsafe fn input(&self) -> String {
        let mut buf = [0; 362];
        let len = GetWindowTextW(self.edit, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..len as usize])
    }

    unsafe fn invoke(&mut self, core: &Arc<Core>, intent: Intent) {
        let run = |a| commands::perform(core, self.page, a);
        match intent {
            Intent::Run(a) => run(a),
            Intent::Update => post(Event::CheckUpdate),
            Intent::Toggle(key) => run(Action::Toggle(key, !key.get(&core.config.get()))),
            Intent::Edit(field) => {
                self.editing = Some(field);
                self.previous_value = field_value(&core.config.get(), field);
                SendMessageW(
                    self.edit,
                    EM_SETLIMITTEXT,
                    if field == Field::Name { 64 } else { 10 },
                    0,
                );
                SetWindowTextW(self.edit, wide(&self.previous_value).as_ptr());
                self.render(core);
                SetFocus(self.edit);
                SendMessageW(self.edit, EM_SETSEL, 0, -1);
            }
            Intent::Save => {
                let input = self.input();
                if input.trim() == self.previous_value {
                    self.editing = None;
                    self.render(core);
                } else if let Some(f) = self.editing {
                    run(match f {
                        Field::Name => Action::Rename(input),
                        Field::Limit => Action::ReceiveLimit(input),
                    });
                }
            }
            Intent::Cancel => {
                self.editing = None;
                self.render(core);
            }
            Intent::Filter(filter) => {
                self.filter = filter;
                self.top = 0;
                self.render(core);
            }
            Intent::Clear => {
                SetWindowTextW(self.edit, w!(""));
                SetFocus(self.edit);
            }
            Intent::More(id) => {
                let Some(row) = self.rows.iter().find(|r| r.id == id) else {
                    return;
                };
                let menu = CreatePopupMenu();
                for (index, (title, action)) in row.buttons.iter().enumerate() {
                    if !matches!(action, Action::Paste(_)) {
                        AppendMenuW(menu, MF_STRING, index + 1, wide(title).as_ptr());
                    }
                }
                let mut point = zeroed();
                GetCursorPos(&mut point);
                let choice = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    point.x,
                    point.y,
                    0,
                    self.hwnd,
                    null(),
                );
                DestroyMenu(menu);
                if choice > 0 {
                    if let Some((_, a)) = row.buttons.get(choice as usize - 1) {
                        run(a.clone());
                    }
                }
            }
        }
    }

    unsafe fn scroll(&mut self, core: &Arc<Core>, to: usize) {
        let top = to.min(self.total.saturating_sub(self.visible));
        if self.top != top {
            self.top = top;
            self.render(core);
        }
    }

    pub(super) unsafe fn message(&mut self, core: &Arc<Core>, msg: &MSG) -> bool {
        let history = self.page == Page::History;
        let key = msg.wParam;
        match msg.message {
            COMMAND if msg.lParam as HWND == self.edit => {
                if history && (key >> 16) as u32 == EN_CHANGE {
                    self.query = self.input().trim().to_lowercase();
                    self.top = 0;
                    self.render(core);
                }
            }
            COMMAND if key >> 16 == 0 => {
                if let Some(b) = self
                    .buttons
                    .iter()
                    .find(|b| b.hwnd == msg.lParam as HWND && b.target.enabled)
                {
                    self.invoke(core, b.target.action.clone());
                }
            }
            CONTEXT if history => {
                if let Some(b) = self.buttons.iter().find(|b| b.hwnd == key as HWND) {
                    if let Intent::Run(Action::Paste(id)) | Intent::More(id) = &b.target.action {
                        self.invoke(core, Intent::More(id.clone()));
                    }
                }
            }
            THEME => {
                self.canvas.t = Theme::new(draw::dark_mode());
                self.canvas.apply_theme(self.hwnd);
                self.render(core);
            }
            WM_TIMER if key == TOAST => self.status(core, ""),
            SCROLL | WM_MOUSEWHEEL | WM_KEYDOWN
                if msg.message != WM_KEYDOWN || matches!(key, 33 | 34) =>
            {
                let code = match msg.message {
                    WM_MOUSEWHEEL if (key >> 16) as i16 > 0 => SB_LINEUP,
                    WM_MOUSEWHEEL => SB_LINEDOWN,
                    WM_KEYDOWN if key == 33 => SB_PAGEUP,
                    WM_KEYDOWN => SB_PAGEDOWN,
                    _ => (key & 65535) as i32,
                };
                let whole =
                    self.viewport < self.height && (msg.message != SCROLL || msg.lParam == 0);
                let (pos, step, page) = if whole {
                    (GetScrollPos(self.hwnd, SB_VERT), px(48), px(self.viewport))
                } else {
                    (self.top as i32, 1, self.visible as i32)
                };
                let dest = match code {
                    SB_LINEUP => pos - step,
                    SB_LINEDOWN => pos + step,
                    SB_PAGEUP => pos - page,
                    SB_PAGEDOWN => pos + page,
                    SB_THUMBPOSITION | SB_THUMBTRACK => (key >> 16) as i32,
                    SB_TOP => 0,
                    SB_BOTTOM => i32::MAX,
                    _ => return true,
                }
                .max(0);
                if whole {
                    windows_sys::Win32::UI::Controls::SetScrollPos(self.hwnd, SB_VERT, dest, 1);
                    self.render(core);
                } else {
                    self.scroll(core, dest as usize);
                }
            }
            WM_KEYDOWN if key == 27 && self.editing.is_some() => self.invoke(core, Intent::Cancel),
            WM_KEYDOWN if key == 27 && history && !self.input().is_empty() => {
                self.invoke(core, Intent::Clear)
            }
            WM_KEYDOWN if key == 27 && self.filter != Filter::All => {
                self.invoke(core, Intent::Filter(Filter::All))
            }
            WM_KEYDOWN if key == 0x46 && history && GetKeyState(0x11) < 0 => {
                SetFocus(self.edit);
                SendMessageW(self.edit, EM_SETSEL, 0, -1);
            }
            WM_KEYDOWN if key == 13 && msg.hwnd == self.edit => {
                if history {
                    if let Some(row) = self.matches().next().filter(|r| !r.kind.pending()) {
                        commands::perform(core, self.page, Action::Paste(row.id.clone()));
                    }
                } else {
                    self.invoke(core, Intent::Save);
                }
            }
            WM_KEYDOWN if key == 13 && self.buttons.iter().any(|b| b.hwnd == msg.hwnd) => {
                SendMessageW(msg.hwnd, BM_CLICK, 0, 0);
            }
            _ => return false,
        }
        true
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

#[path = "windows_view.rs"]
mod view;
use view::View;
