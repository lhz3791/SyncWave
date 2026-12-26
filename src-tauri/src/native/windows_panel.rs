//! Native input and focus handling for the two tray menu sections. The layout is in
//! logical pixels, shared by painting and hit targets. Never index a changing row
//! by its visible position when handling a click.
use super::draw::{button_proc, Area, Canvas, Icon, Theme};
use super::*;
use crate::commands::{Filter, RowKind};
use crate::native::{settings_icon, DRAG_HEIGHT, PANEL_W};
use std::{collections::HashMap, path::PathBuf};
use windows_sys::Win32::UI::{
    Controls::{
        SetScrollInfo, EM_SETCUEBANNER, EM_SETLIMITTEXT, EM_SETMARGINS, EM_SETSEL, WM_MOUSELEAVE,
    },
    Input::KeyboardAndMouse::{
        EnableWindow, GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus,
    },
};

const EDIT: usize = 10;
const SCROLLBAR_ID: usize = 11;
const FIRST_BUTTON: usize = 20;
const TOAST: usize = 1;
// The parent popup owns and destroys both child windows before dropping their canvases.
const HISTORY_W: i32 = PANEL_W;
const SETTINGS_W: i32 = crate::native::SETTINGS_WIDTH;
const INSET: i32 = 20;
const ROW_H: i32 = 42;
const DEVICE_SLOTS: usize = ((SETTINGS_W - 2 * INSET - 68) / 32) as usize;
const HEADER_H: i32 = 56;
const LIST_PAD: i32 = 5;
const HISTORY_TOP: i32 = HEADER_H + LIST_PAD;
const HISTORY_BASE: i32 = HISTORY_TOP + LIST_PAD;
// Match the device and footer icon centers across both panel sections.
const ICON_CENTER: i32 = INSET + 14;
const TITLE_X: i32 = ICON_CENTER + 20;
const ROW_INSET: i32 = INSET - 6;
pub(super) const MIN_HISTORY_HEIGHT: i32 = HISTORY_BASE + ROW_H;
const DEVICE_TOP: i32 = 0;
const DEVICE_SPACE: i32 = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Intent {
    Run(Action),
    Toggle(Setting),
    Rename,
    Save,
    Cancel,
    Upgrade,
    Quit,
    ChooseFilter,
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
    tooltip: Option<(HWND, Vec<u16>)>,
}

// A popup can be owned by the top-level panel. Release it when its button is removed.
unsafe fn tooltip(button: HWND, title: &str) -> Option<(HWND, Vec<u16>)> {
    use windows_sys::Win32::UI::Controls::{
        TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH,
        TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
    };
    let tip = CreateWindowExW(
        WS_EX_TOPMOST,
        TOOLTIPS_CLASSW,
        null(),
        WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
        0,
        0,
        0,
        0,
        button,
        null_mut(),
        GetModuleHandleW(null()),
        null(),
    );
    if tip.is_null() {
        return None;
    }
    let mut text = wide(title);
    let mut tool: TTTOOLINFOW = zeroed();
    tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
    tool.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
    tool.hwnd = button;
    tool.uId = button as usize;
    tool.lpszText = text.as_mut_ptr();
    SendMessageW(tip, TTM_SETMAXTIPWIDTH, 0, px(340) as _);
    SendMessageW(tip, TTM_ADDTOOLW, 0, &tool as *const _ as _);
    Some((tip, text))
}

// Layout is in logical pixels. Dragging uses physical pixels relative to the
// scrollbar child, including when the pointer leaves its bounds.
#[derive(Clone, Copy)]
struct Thumb {
    start: i32,
    length: i32,
    travel: i32,
    last: usize,
}

impl Thumb {
    fn new(track: i32, visible: usize, total: usize, top: usize) -> Self {
        debug_assert!(total > visible);
        let last = total - visible;
        let length = (track * visible as i32 / total as i32).clamp(18, track - 1);
        let travel = track - length;
        let start = (travel as usize * top + last / 2) / last;
        Self {
            start: start as i32,
            length,
            travel,
            last,
        }
    }

    fn row(self, offset: i32) -> usize {
        let travel = px(self.travel) as usize;
        let offset = offset.clamp(0, travel as i32) as usize;
        (offset * self.last + travel / 2) / travel
    }
}

pub(super) struct Panel {
    pub hwnd: HWND,
    page: Page,
    canvas: Canvas,
    thumbs: HashMap<PathBuf, image::RgbaImage>,
    edit: HWND,
    original_name: Option<String>,
    scrollbar: HWND,
    thumb: Option<Thumb>,
    drag: Option<i32>,
    more_area: Option<Area>,
    cloud_press: Option<HWND>,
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

fn thumbnail(image: image::DynamicImage, edge: i32) -> image::RgbaImage {
    let size = px(edge) as u32;
    image.thumbnail(size, size).to_rgba8()
}

impl Panel {
    pub(super) unsafe fn new(
        core: &Arc<Core>,
        page: Page,
        parent: HWND,
        top: i32,
        height: i32,
    ) -> io::Result<Self> {
        let settings = page == Page::Settings;
        let width = if settings { SETTINGS_W } else { HISTORY_W };
        let max_height = page.height();
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
            0,
            px(top),
            px(width),
            px(height),
            parent,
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
        SetWindowSubclass(scrollbar, Some(draw::scrollbar_proc), 1, 0);
        SendMessageW(edit, WM_SETFONT, canvas.font as _, 0);
        if !settings {
            SendMessageW(
                edit,
                EM_SETMARGINS,
                (EC_LEFTMARGIN | EC_RIGHTMARGIN) as _,
                0,
            );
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
            thumb: None,
            drag: None,
            original_name: None,
            thumbs: HashMap::new(),
            more_area: None,
            cloud_press: None,
            buttons: vec![],
            rows: vec![],
            filter: Filter::All,
            query: String::new(),
            top: 0,
            visible: 0,
            total: 0,
            height: 0,
            viewport: height,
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
        if self
            .original_name
            .as_ref()
            .is_some_and(|old| *old != core.config.get().device_name)
        {
            self.original_name = None;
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
        let viewport = self.viewport;
        let height = if self.page == Page::Settings {
            self.visible = if self.rows.iter().any(|row| row.kind == RowKind::Pairing) {
                1
            } else {
                DEVICE_SLOTS
            };
            self.page.height()
        } else {
            self.visible = ((viewport - HISTORY_BASE) / ROW_H).max(1) as usize;
            viewport.max(HISTORY_BASE + self.visible as i32 * ROW_H)
        };
        self.total = count;
        self.top = self.top.min(count.saturating_sub(self.visible));
        if self.height == height && self.viewport == viewport {
            return;
        }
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
        if settings {
            view.settings(
                &core.config.get(),
                self.original_name.is_some(),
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
            );
        }
        if let Some(rect) = view.field {
            rect.place(self.edit);
            ShowWindow(self.edit, SW_SHOWNA);
        } else {
            ShowWindow(self.edit, SW_HIDE);
        }
        if count > self.visible {
            let track = if settings {
                DEVICE_SPACE
            } else {
                self.visible as i32 * ROW_H
            };
            let thumb = Thumb::new(track - 4, self.visible, count, self.top);
            self.thumb = Some(thumb);
            Area(width - 15, y + 2, 13, track - 4).place(self.scrollbar);
            view.c.pill(
                Area(width - 10, y + 2 + thumb.start, 4, thumb.length),
                view.c.t.off,
                None,
            );
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as _,
                fMask: SIF_POS | SIF_PAGE | SIF_RANGE,
                nMin: 0,
                nMax: count as i32 - 1,
                nPage: self.visible as u32,
                nPos: self.top as i32,
                nTrackPos: 0,
            };
            SetScrollInfo(self.scrollbar, SB_CTL, &info, 0);
            ShowWindow(self.scrollbar, SW_SHOWNA);
        } else {
            self.thumb = None;
            self.drag = None;
            if GetCapture() == self.scrollbar {
                ReleaseCapture();
            }
            ShowWindow(self.scrollbar, SW_HIDE);
        }
        self.reconcile(view.targets);
        self.more_area = None;
        if !settings {
            self.update_more(false);
        }
        RedrawWindow(
            self.hwnd,
            null(),
            null_mut(),
            RDW_INVALIDATE | RDW_ALLCHILDREN,
        );
    }

    fn cloud_visible(&self, target: &Target) -> bool {
        let Intent::More(id) = &target.action else {
            return false;
        };
        Some(target.area) != self.more_area
            && self
                .rows
                .iter()
                .any(|row| &row.id == id && row.awaiting_download())
    }

    // Keep every native target in the tab order. Repaint only the previous
    // and current row, without rebuilding or shifting the list.
    unsafe fn update_more(&mut self, keyboard: bool) {
        let mut point: POINT = zeroed();
        let on_list = GetCursorPos(&mut point) != 0
            && ScreenToClient(self.hwnd, &mut point) != 0
            && (px(ROW_INSET)..px(HISTORY_W - ROW_INSET)).contains(&point.x);
        let focus = GetFocus();
        let focused = self.buttons.iter().find(|b| b.hwnd == focus).map(|b| {
            let Area(_, y, _, h) = b.target.area;
            px(y + h / 2)
        });
        let at_y = |y: i32| {
            self.buttons.iter().find(|b| {
                let top = b.target.area.1 - (ROW_H - 32) / 2;
                matches!(b.target.action, Intent::More(_))
                    && (px(top)..px(top + ROW_H)).contains(&y)
            })
        };
        // Entering the trailing slot directly keeps a visible cloud clickable.
        // Once the body has revealed More, keep it until the pointer leaves.
        let hover = on_list
            .then(|| at_y(point.y + GetScrollPos(self.hwnd, SB_VERT)))
            .flatten()
            .filter(|b| point.x < px(b.target.area.0) || !self.cloud_visible(&b.target))
            .map(|b| b.target.area);
        let focus = focused.and_then(at_y).map(|b| b.target.area);
        let next = if keyboard {
            focus.or(hover)
        } else {
            hover.or(focus)
        };
        if next == self.more_area {
            return;
        }
        for b in &self.buttons {
            let area = b.target.area;
            if Some(area) != next && Some(area) != self.more_area {
                continue;
            }
            let Intent::More(id) = &b.target.action else {
                continue;
            };
            let Some(row) = self.rows.iter().find(|row| &row.id == id) else {
                continue;
            };
            let y = area.1 - (ROW_H - 32) / 2;
            view::draw_row(&self.canvas, row, y, &self.thumbs, Some(area) == next);
            let mut dirty = Area(0, y, HISTORY_W, ROW_H).pixels();
            OffsetRect(&mut dirty, 0, -GetScrollPos(self.hwnd, SB_VERT));
            RedrawWindow(
                self.hwnd,
                &dirty,
                null_mut(),
                RDW_INVALIDATE | RDW_ALLCHILDREN,
            );
        }
        self.more_area = next;
    }

    // Keep focus and accessibility names on unchanged controls. Replaced buttons
    // get fresh HWNDs, so a queued click cannot apply to a different entry.
    unsafe fn reconcile(&mut self, targets: Vec<Target>) {
        let mut old = std::mem::take(&mut self.buttons);
        for target in targets {
            let icon = match &target.action {
                Intent::Rename => true,
                Intent::More(_) => self.page == Page::Settings,
                Intent::Run(a) => settings_icon(a).is_some(),
                _ => false,
            };
            let (h, tip) = if let Some(i) = old.iter().position(|b| {
                b.target.action == target.action && (!icon || b.target.title == target.title)
            }) {
                let b = old.swap_remove(i);
                if b.target.title != target.title {
                    SetWindowTextW(b.hwnd, wide(&target.title).as_ptr());
                }
                (b.hwnd, b.tooltip)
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
                let row_body = matches!(target.action, Intent::Run(Action::Paste(_)));
                SetWindowSubclass(h, Some(button_proc), 1, usize::from(row_body));
                (
                    h,
                    if icon {
                        tooltip(h, &target.title)
                    } else if let Intent::Run(Action::Respond(id, _)) = &target.action {
                        self.rows
                            .iter()
                            .find(|row| &row.id == id)
                            .and_then(|row| tooltip(h, &row.detail))
                    } else {
                        None
                    },
                )
            };
            target.area.place(h);
            EnableWindow(h, i32::from(target.enabled));
            ShowWindow(h, SW_SHOWNA);
            self.buttons.push(Button {
                hwnd: h,
                target,
                tooltip: tip,
            });
        }
        for b in old {
            if let Some((tip, _)) = &b.tooltip {
                DestroyWindow(*tip);
            }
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
            Intent::Run(a) => {
                if let Action::Paste(id) = &a {
                    if self
                        .rows
                        .iter()
                        .any(|row| &row.id == id && !row.kind.pending())
                    {
                        post(Event::Dismiss);
                    }
                }
                run(a)
            }
            Intent::Quit => post(Event::Quit),
            Intent::Upgrade => post(Event::Upgrade),
            Intent::Toggle(key) => run(Action::Toggle(key, !key.get(&core.config.get()))),
            Intent::Rename => {
                let name = core.config.get().device_name;
                SendMessageW(self.edit, EM_SETLIMITTEXT, 64, 0);
                SetWindowTextW(self.edit, wide(&name).as_ptr());
                self.original_name = Some(name);
                self.render(core);
                SetFocus(self.edit);
                SendMessageW(self.edit, EM_SETSEL, 0, -1);
            }
            Intent::Save => {
                let input = self.input();
                let Some(old) = &self.original_name else {
                    return;
                };
                if input.trim() == old {
                    self.original_name = None;
                    self.render(core);
                } else {
                    run(Action::Rename(input));
                }
            }
            Intent::Cancel => {
                self.original_name = None;
                self.render(core);
            }
            Intent::ChooseFilter => {
                let menu = CreatePopupMenu();
                let tabs = Filter::tabs();
                for (i, (kind, title)) in tabs.iter().enumerate() {
                    let flags = if *kind == self.filter {
                        MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    AppendMenuW(menu, flags, i + 1, wide(title).as_ptr());
                }
                let mut point = POINT {
                    x: px(HISTORY_W - INSET),
                    y: px(HISTORY_TOP - 12) - GetScrollPos(self.hwnd, SB_VERT),
                };
                ClientToScreen(self.hwnd, &mut point);
                let choice = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTALIGN,
                    point.x,
                    point.y,
                    0,
                    self.hwnd,
                    null(),
                );
                DestroyMenu(menu);
                if choice > 0 {
                    if let Some((filter, _)) = tabs.get(choice as usize - 1) {
                        self.invoke(core, Intent::Filter(*filter));
                    }
                }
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
                if self.page == Page::History {
                    let detail = row.detail.replace('&', "&&");
                    AppendMenuW(menu, MF_GRAYED, 0, wide(&detail).as_ptr());
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                }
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

    pub(super) unsafe fn focus_search(&self) {
        SetFocus(self.edit);
        SendMessageW(self.edit, EM_SETSEL, 0, -1);
    }

    pub(super) unsafe fn message(&mut self, core: &Arc<Core>, msg: &MSG) -> bool {
        let history = self.page == Page::History;
        let key = msg.wParam;
        if history && matches!(msg.message, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
            self.cloud_press = None;
            if msg.hwnd == self.hwnd
                && (0..px(DRAG_HEIGHT)).contains(&((msg.lParam >> 16) as i16 as i32))
            {
                // Let Windows move the parent popup using the original screen coordinates.
                let point = (msg.pt.x as u16 as isize) | ((msg.pt.y as u16 as isize) << 16);
                SendMessageW(
                    GetParent(self.hwnd),
                    WM_NCLBUTTONDOWN,
                    HTCAPTION as usize,
                    point,
                );
                return true;
            }
            if self
                .buttons
                .iter()
                .any(|b| b.hwnd == msg.hwnd && self.cloud_visible(&b.target))
            {
                // Avoid focusing the menu button in the middle of a cloud click.
                SetCapture(msg.hwnd);
                self.cloud_press = Some(msg.hwnd);
                return true;
            }
        }
        if self.cloud_press == Some(msg.hwnd) && GetCapture() == msg.hwnd {
            if msg.message == WM_MOUSEMOVE {
                return true;
            }
            if msg.message == WM_LBUTTONUP {
                self.cloud_press = None;
                ReleaseCapture();
                if WindowFromPoint(msg.pt) == msg.hwnd {
                    if let Some(button) = self
                        .buttons
                        .iter()
                        .find(|b| b.hwnd == msg.hwnd && self.cloud_visible(&b.target))
                    {
                        if let Intent::More(id) = &button.target.action {
                            commands::perform(core, self.page, Action::Paste(id.clone()));
                        }
                    }
                }
                return true;
            }
        }
        if history && matches!(msg.message, WM_MOUSEMOVE | WM_MOUSELEAVE | ROW_FOCUS) {
            if msg.message == WM_MOUSEMOVE && msg.hwnd == self.hwnd {
                draw::track_leave(self.hwnd);
            }
            self.update_more(msg.message == ROW_FOCUS);
        }
        if msg.hwnd == self.scrollbar {
            if let Some(thumb) = self.thumb {
                let y = (msg.lParam >> 16) as i16 as i32;
                match msg.message {
                    WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                        let start = px(thumb.start);
                        if y < start {
                            self.scroll(core, self.top.saturating_sub(self.visible));
                        } else if y >= start + px(thumb.length) {
                            self.scroll(core, self.top + self.visible);
                        } else {
                            SetCapture(self.scrollbar);
                            self.drag = Some(y - start);
                        }
                        return true;
                    }
                    WM_MOUSEMOVE if GetCapture() == self.scrollbar => {
                        if let Some(grab) = self.drag {
                            self.scroll(core, thumb.row(y - grab));
                        }
                        return true;
                    }
                    WM_LBUTTONUP if GetCapture() == self.scrollbar => {
                        self.drag = None;
                        ReleaseCapture();
                        return true;
                    }
                    _ => {}
                }
            }
        }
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
            WM_KEYDOWN if key == 27 && self.original_name.is_some() => {
                self.invoke(core, Intent::Cancel)
            }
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
                        post(Event::Dismiss);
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

#[path = "windows_view.rs"]
mod view;
use view::View;
