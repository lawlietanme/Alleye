#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cli;
mod engine;
mod shell;
mod thumbs;

use std::ptr;
use std::sync::atomic::Ordering;

use alleye_core::SearchResult;
use engine::{AlleyeEngine, WM_APP_WORKER_MSG};
use shell::{
    copy_to_clipboard, is_autostart_enabled, open_path, reveal_in_explorer, set_autostart,
    show_about_dialog, tray_add, tray_remove, wide_nul, WM_APP_TRAY,
};
use thumbs::{ThumbCache, WM_APP_THUMB_READY};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetObjectW,
    InvalidateRect, LineTo, MoveToEx, Rectangle, RoundRect, SelectObject, SetBkColor, SetBkMode,
    SetStretchBltMode, SetTextColor, StretchBlt, BITMAP, CLEARTYPE_QUALITY, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    HALFTONE, HDC, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetParent, GetScrollInfo,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, LoadCursorW, LoadIconW, LoadImageW,
    MoveWindow, PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindow, TrackPopupMenu,
    TranslateMessage, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, EN_CHANGE,
    ES_AUTOHSCROLL, GWLP_USERDATA, ICON_BIG, ICON_SMALL, IDC_ARROW, IMAGE_ICON, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, MSG, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP,
    SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE, SIF_TRACKPOS,
    SW_HIDE, SW_SHOW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_CHAR, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL,
    WM_PAINT, WM_RBUTTONUP, WM_SETFONT, WM_SETICON, WM_SIZE, WM_TIMER, WM_VSCROLL, WNDCLASSW,
    WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

#[link(name = "user32")]
extern "system" {
    fn SetScrollInfo(hwnd: HWND, nbar: i32, lpsi: *const SCROLLINFO, redraw: i32) -> i32;
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

// IDM 6.43 matte charcoal dark-mode palette
const COL_CHROME: COLORREF = rgb(45, 45, 45);      // #2d2d2d toolbar & status bar
const COL_BG: COLORREF = rgb(30, 30, 30);          // #1e1e1e table/viewport background
const COL_EDIT_BG: COLORREF = rgb(24, 24, 24);     // #181818 search input
const COL_HEADER: COLORREF = rgb(38, 38, 38);      // #262626 table header & card surface
const COL_ALT: COLORREF = rgb(34, 34, 34);         // #222222 subtle alternating row
const COL_BTN_BG: COLORREF = rgb(54, 54, 54);      // #363636 flat dark button
const COL_HOVER: COLORREF = rgb(62, 65, 72);       // #3e4148 hover fill
const COL_SEL: COLORREF = rgb(48, 86, 138);        // #30568a active/selected row
const COL_ACTIVE_PILL: COLORREF = rgb(56, 78, 108); // #384e6c active filter/view pill
const COL_GRID: COLORREF = rgb(50, 50, 50);        // #323232 subtle table gridline
const COL_BORDER: COLORREF = rgb(72, 72, 72);      // #484848 crisp flat border
const COL_TEXT: COLORREF = rgb(236, 236, 236);     // #ececec primary text
const COL_MUTED: COLORREF = rgb(166, 166, 166);    // #a6a6a6 secondary text
// Soft pastel accents matching IDM icon palette
const COL_PC: COLORREF = rgb(118, 174, 240);       // #76aef0 soft blue
const COL_NAS: COLORREF = rgb(98, 194, 158);       // #62c29e soft teal
const COL_LAVENDER: COLORREF = rgb(162, 146, 224); // #a292e0 soft lavender
const COL_STOP: COLORREF = rgb(220, 110, 128);     // #dc6e80 soft coral
const COL_WARN: COLORREF = rgb(242, 198, 104);     // #f2c668 amber status

const ID_SEARCH_EDIT: isize = 101;
const ID_ADD_EDIT: isize = 109;
const ID_VIEWPORT: isize = 120;

const MENU_OPEN: u32 = 201;
const MENU_REVEAL: u32 = 202;
const MENU_COPY_PATH: u32 = 203;
const MENU_COPY_NAME: u32 = 204;

const TRAY_OPEN: u32 = 301;
const TRAY_AUTOSTART: u32 = 302;
const TRAY_ABOUT: u32 = 303;
const TRAY_EXIT: u32 = 304;

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_WATCHERS: usize = 1;
const STATUS_H: i32 = 26;
const HEADER_H: i32 = 28;
const DETAILS_ROW_H: i32 = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeFilter {
    All,
    Pc,
    Nas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Details,
    SmallIcon,
    MediumIcon,
    LargeIcon,
}

impl ViewMode {
    fn thumb_size(self) -> i32 {
        match self {
            Self::Details => 0,
            Self::SmallIcon => 48,
            Self::MediumIcon => 96,
            Self::LargeIcon => 160,
        }
    }

    fn cell_size(self) -> (i32, i32) {
        match self {
            Self::Details => (0, DETAILS_ROW_H),
            Self::SmallIcon => (128, 92),
            Self::MediumIcon => (160, 144),
            Self::LargeIcon => (220, 210),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolbarAction {
    ScopeAll,
    ScopePc,
    ScopeNas,
    ViewDetails,
    ViewSmall,
    ViewMedium,
    ViewLarge,
    RescanPc,
    RescanNas,
    ToggleAdd,
    ConfirmAdd,
    ToggleAutoStart,
    ShowInfo,
}

struct ToolbarBtn {
    rect: RECT,
    label: &'static str,
    action: ToolbarAction,
    active: bool,
    accent: COLORREF,
}

struct AppState {
    hwnd: HWND,
    viewport: HWND,
    search_edit: HWND,
    add_edit: HWND,
    font_ui: *mut core::ffi::c_void,
    font_bold: *mut core::ffi::c_void,
    font_small: *mut core::ffi::c_void,
    edit_bg_brush: *mut core::ffi::c_void,
    engine: AlleyeEngine,
    thumbs: ThumbCache,
    scope: ScopeFilter,
    view: ViewMode,
    show_add_row: bool,
    query_text: String,
    result: SearchResult,
    is_nas_map: Vec<bool>,
    selected_idx: Option<usize>,
    hover_idx: Option<usize>,
    hover_btn: Option<ToolbarAction>,
    scroll_y: i32,
    autostart_enabled: bool,
    really_exit: bool,
}

fn enable_dark_titlebar(hwnd: HWND) {
    unsafe {
        let lib = LoadLibraryW(wide_nul("dwmapi.dll").as_ptr());
        if lib.is_null() {
            return;
        }
        if let Some(proc_addr) = GetProcAddress(lib, b"DwmSetWindowAttribute\0".as_ptr()) {
            let func: unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32 =
                std::mem::transmute(proc_addr);
            let dark: i32 = 1;
            let _ = func(hwnd, 20, &dark as *const _ as *const _, 4);
            let _ = func(hwnd, 19, &dark as *const _ as *const _, 4);
        }
    }
}

fn enable_dark_scrollbar(hwnd: HWND) {
    unsafe {
        let lib = LoadLibraryW(wide_nul("uxtheme.dll").as_ptr());
        if lib.is_null() {
            return;
        }
        if let Some(proc_addr) = GetProcAddress(lib, b"SetWindowTheme\0".as_ptr()) {
            let func: unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32 =
                std::mem::transmute(proc_addr);
            let theme = wide_nul("DarkMode_Explorer");
            let _ = func(hwnd, theme.as_ptr(), ptr::null());
        }
    }
}

impl AppState {
    fn toolbar_height(&self) -> i32 {
        if self.show_add_row {
            116
        } else {
            80
        }
    }

    fn header_height(&self) -> i32 {
        if self.view == ViewMode::Details {
            HEADER_H
        } else {
            0
        }
    }

    fn toolbar_buttons(&self, w: i32) -> Vec<ToolbarBtn> {
        let pad = 10;
        let pc_busy = self.engine.pc_scanning.load(Ordering::Relaxed);
        let nas_busy = self.engine.nas_scanning.load(Ordering::Relaxed);
        let mk = |left: i32,
                  top: i32,
                  bw: i32,
                  bh: i32,
                  label: &'static str,
                  action: ToolbarAction,
                  active: bool,
                  accent: COLORREF| ToolbarBtn {
            rect: RECT {
                left,
                top,
                right: left + bw,
                bottom: top + bh,
            },
            label,
            action,
            active,
            accent,
        };

        let mut btns = Vec::with_capacity(11);

        // Row 1 right-aligned actions
        let add_x = w - pad - 86;
        let nas_x = add_x - 8 - 104;
        let pc_x = nas_x - 8 - 100;
        btns.push(mk(
            pc_x,
            10,
            100,
            30,
            if pc_busy { "Stop PC" } else { "Rescan PC" },
            ToolbarAction::RescanPc,
            pc_busy,
            if pc_busy { COL_STOP } else { COL_PC },
        ));
        btns.push(mk(
            nas_x,
            10,
            104,
            30,
            if nas_busy { "Stop NAS" } else { "Rescan NAS" },
            ToolbarAction::RescanNas,
            nas_busy,
            if nas_busy { COL_STOP } else { COL_LAVENDER },
        ));
        btns.push(mk(
            add_x,
            10,
            86,
            30,
            "+ Source",
            ToolbarAction::ToggleAdd,
            self.show_add_row,
            COL_NAS,
        ));

        // Row 2 left: Scope segmented pills (All | PC | NAS)
        btns.push(mk(
            pad,
            46,
            56,
            26,
            "All",
            ToolbarAction::ScopeAll,
            self.scope == ScopeFilter::All,
            COL_TEXT,
        ));
        btns.push(mk(
            pad + 60,
            46,
            56,
            26,
            "PC",
            ToolbarAction::ScopePc,
            self.scope == ScopeFilter::Pc,
            COL_PC,
        ));
        btns.push(mk(
            pad + 120,
            46,
            62,
            26,
            "NAS",
            ToolbarAction::ScopeNas,
            self.scope == ScopeFilter::Nas,
            COL_NAS,
        ));
        btns.push(mk(
            pad + 194,
            46,
            112,
            26,
            if self.autostart_enabled {
                "AutoStart: ON"
            } else {
                "AutoStart: OFF"
            },
            ToolbarAction::ToggleAutoStart,
            self.autostart_enabled,
            if self.autostart_enabled {
                COL_NAS
            } else {
                COL_MUTED
            },
        ));
        btns.push(mk(
            pad + 312,
            46,
            56,
            26,
            "Info",
            ToolbarAction::ShowInfo,
            false,
            COL_LAVENDER,
        ));

        // Row 2 right: 1-click view switcher
        let mut vx = w - pad - 68;
        btns.push(mk(
            vx,
            46,
            68,
            26,
            "Large",
            ToolbarAction::ViewLarge,
            self.view == ViewMode::LargeIcon,
            COL_TEXT,
        ));
        vx -= 74;
        btns.push(mk(
            vx,
            46,
            70,
            26,
            "Medium",
            ToolbarAction::ViewMedium,
            self.view == ViewMode::MediumIcon,
            COL_TEXT,
        ));
        vx -= 64;
        btns.push(mk(
            vx,
            46,
            60,
            26,
            "Small",
            ToolbarAction::ViewSmall,
            self.view == ViewMode::SmallIcon,
            COL_TEXT,
        ));
        vx -= 70;
        btns.push(mk(
            vx,
            46,
            66,
            26,
            "Details",
            ToolbarAction::ViewDetails,
            self.view == ViewMode::Details,
            COL_TEXT,
        ));

        if self.show_add_row {
            btns.push(mk(
                w - pad - 80,
                80,
                80,
                26,
                "Add",
                ToolbarAction::ConfirmAdd,
                false,
                COL_NAS,
            ));
        }

        btns
    }

    fn search_box_rect(&self, w: i32) -> RECT {
        let pad = 10;
        let pc_x = w - pad - 86 - 8 - 104 - 8 - 100;
        let right = (pc_x - 10).max(pad + 140);
        RECT {
            left: pad,
            top: 10,
            right,
            bottom: 40,
        }
    }

    fn add_box_rect(&self, w: i32) -> RECT {
        let pad = 10;
        RECT {
            left: pad,
            top: 80,
            right: (w - pad - 80 - 8).max(pad + 120),
            bottom: 106,
        }
    }

    fn effective_query(&self) -> String {
        let prefix = match self.scope {
            ScopeFilter::All => "",
            ScopeFilter::Pc => "pc:",
            ScopeFilter::Nas => "nas:",
        };
        match (prefix, self.query_text.trim()) {
            ("", q) => q.to_string(),
            (p, "") => p.to_string(),
            (p, q) => format!("{p} {q}"),
        }
    }

    fn refresh_search(&mut self) {
        let q = self.effective_query();
        let (res, is_nas_map) = self.engine.search(&q);
        self.result = res;
        self.is_nas_map = is_nas_map;
        if let Some(sel) = self.selected_idx {
            if sel >= self.result.hits.len() {
                self.selected_idx = None;
            }
        }
        self.update_scrollbar();
        unsafe {
            InvalidateRect(self.viewport, ptr::null(), 0);
            InvalidateRect(self.hwnd, ptr::null(), 0);
        }
    }

    fn layout(&mut self) {
        let mut rc: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let w = (rc.right - rc.left).max(480);
        let h = (rc.bottom - rc.top).max(240);

        let sr = self.search_box_rect(w);
        let ar = self.add_box_rect(w);
        let top_h = self.toolbar_height();
        let vp_h = (h - top_h - STATUS_H).max(40);

        unsafe {
            // Inset native EDIT inside our custom rounded border so no ugly 3D bevel appears.
            MoveWindow(
                self.search_edit,
                sr.left + 8,
                sr.top + 5,
                (sr.right - sr.left - 16).max(60),
                20,
                1,
            );
            let show_cmd = if self.show_add_row { SW_SHOW } else { SW_HIDE };
            ShowWindow(self.add_edit, show_cmd);
            if self.show_add_row {
                MoveWindow(
                    self.add_edit,
                    ar.left + 8,
                    ar.top + 4,
                    (ar.right - ar.left - 16).max(60),
                    18,
                    1,
                );
            }
            MoveWindow(self.viewport, 0, top_h, w, vp_h, 1);
        }
        self.update_scrollbar();
    }

    fn grid_cols(&self, vp_w: i32) -> i32 {
        match self.view {
            ViewMode::Details => 1,
            mode => {
                let (cell_w, _) = mode.cell_size();
                ((vp_w - 12) / cell_w).max(1)
            }
        }
    }

    fn content_height(&self, vp_w: i32) -> i32 {
        let count = self.result.hits.len() as i32;
        if count == 0 {
            return 0;
        }
        let cols = self.grid_cols(vp_w);
        let rows = (count + cols - 1) / cols;
        let (_, cell_h) = self.view.cell_size();
        match self.view {
            ViewMode::Details => rows.saturating_mul(cell_h),
            _ => rows.saturating_mul(cell_h + 6) + 12,
        }
    }

    fn update_scrollbar(&mut self) {
        let mut rc: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.viewport, &mut rc) };
        let vp_w = rc.right - rc.left;
        let vp_h = (rc.bottom - rc.top - self.header_height()).max(1);
        let total_h = self.content_height(vp_w);
        let max_scroll = (total_h - vp_h).max(0);
        self.scroll_y = self.scroll_y.clamp(0, max_scroll);
        let si = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: (total_h - 1).max(0),
            nPage: vp_h as u32,
            nPos: self.scroll_y,
            nTrackPos: 0,
        };
        unsafe {
            SetScrollInfo(self.viewport, SB_VERT, &si, 1);
        }
    }

    fn hit_test(&self, x: i32, y: i32) -> Option<usize> {
        let header_h = self.header_height();
        if y < header_h {
            return None;
        }
        let mut rc: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.viewport, &mut rc) };
        let vp_w = rc.right - rc.left;
        let y_abs = (y - header_h) + self.scroll_y;
        if y_abs < 0 {
            return None;
        }
        let (_, cell_h) = self.view.cell_size();
        let idx = match self.view {
            ViewMode::Details => (y_abs / cell_h) as usize,
            mode => {
                let (cell_w, _) = mode.cell_size();
                let stride_y = cell_h + 6;
                let cols = self.grid_cols(vp_w);
                let col = (x - 6) / cell_w;
                if col < 0 || col >= cols {
                    return None;
                }
                let row = (y_abs - 6) / stride_y;
                if row < 0 {
                    return None;
                }
                (row * cols + col) as usize
            }
        };
        if idx < self.result.hits.len() {
            Some(idx)
        } else {
            None
        }
    }

    fn trigger_action(&mut self, action: ToolbarAction) {
        match action {
            ToolbarAction::ScopeAll => {
                self.scope = ScopeFilter::All;
                self.scroll_y = 0;
                self.refresh_search();
            }
            ToolbarAction::ScopePc => {
                self.scope = ScopeFilter::Pc;
                self.scroll_y = 0;
                self.refresh_search();
            }
            ToolbarAction::ScopeNas => {
                self.scope = ScopeFilter::Nas;
                self.scroll_y = 0;
                self.refresh_search();
            }
            ToolbarAction::ViewDetails => self.set_view(ViewMode::Details),
            ToolbarAction::ViewSmall => self.set_view(ViewMode::SmallIcon),
            ToolbarAction::ViewMedium => self.set_view(ViewMode::MediumIcon),
            ToolbarAction::ViewLarge => self.set_view(ViewMode::LargeIcon),
            ToolbarAction::RescanPc => {
                if self.engine.pc_scanning.load(Ordering::Relaxed) {
                    self.engine.pc_cancel.store(true, Ordering::SeqCst);
                } else {
                    self.engine.start_pc_scan();
                }
                unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
            }
            ToolbarAction::RescanNas => {
                if self.engine.nas_scanning.load(Ordering::Relaxed) {
                    self.engine.nas_cancel.store(true, Ordering::SeqCst);
                } else {
                    self.engine.start_nas_scan();
                }
                unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
            }
            ToolbarAction::ToggleAdd => {
                self.show_add_row = !self.show_add_row;
                self.layout();
                if self.show_add_row {
                    unsafe { SetFocus(self.add_edit) };
                }
                unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
            }
            ToolbarAction::ConfirmAdd => {
                let raw = read_window_text(self.add_edit);
                self.engine.add_custom_source(&raw);
                self.show_add_row = false;
                self.layout();
                unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
            }
            ToolbarAction::ToggleAutoStart => {
                let target = !self.autostart_enabled;
                if set_autostart(target) {
                    self.autostart_enabled = target;
                } else {
                    self.autostart_enabled = is_autostart_enabled();
                }
                unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
            }
            ToolbarAction::ShowInfo => {
                show_about_dialog(self.hwnd);
            }
        }
    }

    fn set_view(&mut self, mode: ViewMode) {
        if self.view == mode {
            return;
        }
        self.view = mode;
        self.scroll_y = 0;
        self.hover_idx = None;
        self.update_scrollbar();
        unsafe {
            InvalidateRect(self.viewport, ptr::null(), 0);
            InvalidateRect(self.hwnd, ptr::null(), 0);
        }
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        unsafe {
            for h in [self.font_ui, self.font_bold, self.font_small, self.edit_bg_brush] {
                if !h.is_null() {
                    DeleteObject(h);
                }
            }
        }
    }
}

fn read_window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }
}

fn format_size(size: u64, is_dir: bool) -> String {
    if is_dir {
        return "<DIR>".to_string();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let s = size as f64;
    if s >= GB {
        format!("{:.2} GB", s / GB)
    } else if s >= MB {
        format!("{:.1} MB", s / MB)
    } else if s >= KB {
        format!("{:.0} KB", s / KB)
    } else {
        format!("{size} B")
    }
}

fn draw_text(hdc: HDC, text: &str, rect: &mut RECT, color: COLORREF, flags: u32) {
    let w = wide_nul(text);
    unsafe {
        SetTextColor(hdc, color);
        DrawTextW(hdc, w.as_ptr(), (w.len() - 1) as i32, rect, flags | DT_NOPREFIX);
    }
}

unsafe fn draw_line(hdc: HDC, x1: i32, y1: i32, x2: i32, y2: i32) {
    MoveToEx(hdc, x1, y1, ptr::null_mut());
    LineTo(hdc, x2, y2);
}

unsafe fn draw_rounded_box(
    hdc: HDC,
    rc: &RECT,
    fill_color: COLORREF,
    border_color: COLORREF,
    radius: i32,
) {
    let br = CreateSolidBrush(fill_color);
    let pen = CreatePen(PS_SOLID, 1, border_color);
    let old_br = SelectObject(hdc, br);
    let old_pen = SelectObject(hdc, pen);
    RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    DeleteObject(br);
    DeleteObject(pen);
}

fn draw_thumbnail(hdc: HDC, hbmp: *mut core::ffi::c_void, box_x: i32, box_y: i32, box_sz: i32) {
    unsafe {
        let mut bm: BITMAP = std::mem::zeroed();
        if GetObjectW(
            hbmp,
            std::mem::size_of::<BITMAP>() as i32,
            &mut bm as *mut _ as *mut _,
        ) == 0
            || bm.bmWidth <= 0
            || bm.bmHeight <= 0
        {
            return;
        }
        let scale = (box_sz as f32 / bm.bmWidth as f32)
            .min(box_sz as f32 / bm.bmHeight as f32)
            .min(1.0);
        let dst_w = ((bm.bmWidth as f32 * scale) as i32).max(1);
        let dst_h = ((bm.bmHeight as f32 * scale) as i32).max(1);
        let dst_x = box_x + (box_sz - dst_w) / 2;
        let dst_y = box_y + (box_sz - dst_h) / 2;

        let src_dc = CreateCompatibleDC(hdc);
        if src_dc.is_null() {
            return;
        }
        let old = SelectObject(src_dc, hbmp);
        SetStretchBltMode(hdc, HALFTONE);
        StretchBlt(
            hdc,
            dst_x,
            dst_y,
            dst_w,
            dst_h,
            src_dc,
            0,
            0,
            bm.bmWidth,
            bm.bmHeight,
            SRCCOPY,
        );
        SelectObject(src_dc, old);
        DeleteDC(src_dc);
    }
}

fn paint_chrome(state: &AppState, hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);

        let mem_dc = CreateCompatibleDC(hdc);
        let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem_dc, mem_bmp);

        let chrome_br = CreateSolidBrush(COL_CHROME);
        let border_pen = CreatePen(PS_SOLID, 1, COL_BORDER);
        let old_pen = SelectObject(mem_dc, border_pen);
        let old_font = SelectObject(mem_dc, state.font_ui);

        FillRect(mem_dc, &rc, chrome_br);
        SetBkMode(mem_dc, TRANSPARENT as i32);

        // Flat dark rounded border around search box (and add box when visible)
        let sr = state.search_box_rect(w);
        draw_rounded_box(mem_dc, &sr, COL_EDIT_BG, COL_BORDER, 6);
        if state.show_add_row {
            let ar = state.add_box_rect(w);
            draw_rounded_box(mem_dc, &ar, COL_EDIT_BG, COL_BORDER, 6);
        }

        // Paint all flat dark toolbar buttons
        for btn in state.toolbar_buttons(w) {
            let is_hover = state.hover_btn == Some(btn.action);
            let fill = if btn.active {
                COL_ACTIVE_PILL
            } else if is_hover {
                COL_HOVER
            } else {
                COL_BTN_BG
            };
            let bdr = if btn.active {
                btn.accent
            } else if is_hover {
                COL_MUTED
            } else {
                COL_BORDER
            };
            draw_rounded_box(mem_dc, &btn.rect, fill, bdr, 6);
            let mut tr = btn.rect;
            let text_col = if btn.active
                || matches!(
                    btn.action,
                    ToolbarAction::RescanPc
                        | ToolbarAction::RescanNas
                        | ToolbarAction::ToggleAdd
                        | ToolbarAction::ConfirmAdd
                        | ToolbarAction::ShowInfo
                )
            {
                btn.accent
            } else {
                COL_TEXT
            };
            draw_text(
                mem_dc,
                btn.label,
                &mut tr,
                text_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        // Subtle divider between toolbar and viewport, and above status bar
        let top_h = state.toolbar_height();
        draw_line(mem_dc, 0, top_h - 1, w, top_h - 1);
        let bot_top = (h - STATUS_H).max(top_h);
        draw_line(mem_dc, 0, bot_top, w, bot_top);

        // Bottom status bar text
        let (pc_total, nas_total) = state.engine.counts();
        let pending = if state.engine.nas_changes_pending.is_empty() {
            ""
        } else {
            "  |  • NAS có thay đổi"
        };
        let status = format!(
            "{} kết quả ({:.2} ms)  |  {} PC  |  {} NAS  |  {}  |  {}{}",
            state.result.total_matches,
            state.result.elapsed_us as f64 / 1000.0,
            pc_total,
            nas_total,
            state.engine.pc_status,
            state.engine.nas_status,
            pending
        );
        SelectObject(mem_dc, state.font_small);
        let mut status_rc = RECT {
            left: 10,
            top: bot_top,
            right: w - 10,
            bottom: h,
        };
        draw_text(
            mem_dc,
            &status,
            &mut status_rc,
            if pending.is_empty() { COL_MUTED } else { COL_WARN },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        BitBlt(hdc, 0, 0, w, top_h, mem_dc, 0, 0, SRCCOPY);
        BitBlt(hdc, 0, bot_top, w, STATUS_H, mem_dc, 0, bot_top, SRCCOPY);

        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_pen);
        SelectObject(mem_dc, old_bmp);
        DeleteObject(chrome_br);
        DeleteObject(border_pen);
        DeleteObject(mem_bmp);
        DeleteDC(mem_dc);
        EndPaint(hwnd, &ps);
    }
}

fn paint_viewport(state: &mut AppState, hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);

        let mem_dc = CreateCompatibleDC(hdc);
        let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem_dc, mem_bmp);

        let bg_brush = CreateSolidBrush(COL_BG);
        let alt_brush = CreateSolidBrush(COL_ALT);
        let hdr_brush = CreateSolidBrush(COL_HEADER);
        let hover_brush = CreateSolidBrush(COL_HOVER);
        let sel_brush = CreateSolidBrush(COL_SEL);
        let ph_brush = CreateSolidBrush(COL_EDIT_BG);
        let grid_pen = CreatePen(PS_SOLID, 1, COL_GRID);
        let old_pen = SelectObject(mem_dc, grid_pen);
        let old_font = SelectObject(mem_dc, state.font_ui);

        FillRect(mem_dc, &rc, bg_brush);
        SetBkMode(mem_dc, TRANSPARENT as i32);

        let header_h = state.header_height();
        let col1_x = 64;
        let name_w = (w / 3).clamp(190, 360);
        let col2_x = col1_x + name_w;
        let col3_x = col2_x + 96;

        let hits = &state.result.hits;
        if hits.is_empty() {
            let mut msg_rc = RECT {
                left: 18,
                top: header_h + 24,
                right: w - 18,
                bottom: header_h + 64,
            };
            draw_text(
                mem_dc,
                "Không có kết quả phù hợp.",
                &mut msg_rc,
                COL_MUTED,
                DT_LEFT | DT_SINGLELINE,
            );
        } else {
            let (_, cell_h) = state.view.cell_size();
            match state.view {
                ViewMode::Details => {
                    let body_h = (h - header_h).max(1);
                    let first_row = (state.scroll_y / cell_h).max(0) as usize;
                    let last_row = ((state.scroll_y + body_h) / cell_h + 1).max(0) as usize;
                    let end = last_row.min(hits.len());

                    for i in first_row..end {
                        let y = header_h + i as i32 * cell_h - state.scroll_y;
                        let row_rc = RECT {
                            left: 0,
                            top: y,
                            right: w,
                            bottom: y + cell_h,
                        };
                        let selected = state.selected_idx == Some(i);
                        let hovered = state.hover_idx == Some(i);
                        if selected {
                            FillRect(mem_dc, &row_rc, sel_brush);
                        } else if hovered {
                            FillRect(mem_dc, &row_rc, hover_brush);
                        } else if i % 2 == 1 {
                            FillRect(mem_dc, &row_rc, alt_brush);
                        }

                        let hit = &hits[i];
                        let is_nas = state
                            .is_nas_map
                            .get(hit.source_id as usize)
                            .copied()
                            .unwrap_or(false);
                        let mut badge_rc = RECT {
                            left: 8,
                            top: y,
                            right: col1_x - 4,
                            bottom: y + cell_h,
                        };
                        draw_text(
                            mem_dc,
                            if is_nas { "NAS" } else { "PC" },
                            &mut badge_rc,
                            if is_nas { COL_NAS } else { COL_PC },
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );

                        let mut name_rc = RECT {
                            left: col1_x + 8,
                            top: y,
                            right: col2_x - 8,
                            bottom: y + cell_h,
                        };
                        let disp = if hit.is_dir {
                            format!("[DIR] {}", hit.name)
                        } else {
                            hit.name.clone()
                        };
                        draw_text(
                            mem_dc,
                            &disp,
                            &mut name_rc,
                            COL_TEXT,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                        );

                        let mut size_rc = RECT {
                            left: col2_x + 6,
                            top: y,
                            right: col3_x - 8,
                            bottom: y + cell_h,
                        };
                        draw_text(
                            mem_dc,
                            &format_size(hit.size, hit.is_dir),
                            &mut size_rc,
                            COL_MUTED,
                            DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
                        );

                        let mut path_rc = RECT {
                            left: col3_x + 10,
                            top: y,
                            right: w - 8,
                            bottom: y + cell_h,
                        };
                        draw_text(
                            mem_dc,
                            &hit.full_path,
                            &mut path_rc,
                            COL_MUTED,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                        );

                        draw_line(mem_dc, 0, y + cell_h - 1, w, y + cell_h - 1);
                    }

                    // IDM-style subtle vertical column gridlines
                    for gx in [col1_x, col2_x, col3_x] {
                        draw_line(mem_dc, gx, header_h, gx, h);
                    }
                }
                mode => {
                    let (cell_w, _) = mode.cell_size();
                    let thumb_sz = mode.thumb_size();
                    let stride_y = cell_h + 6;
                    let cols = state.grid_cols(w);
                    let first_row = ((state.scroll_y - 6) / stride_y).max(0);
                    let last_row = ((state.scroll_y + h) / stride_y) + 1;
                    let total_rows = ((hits.len() as i32) + cols - 1) / cols;
                    let end_row = last_row.min(total_rows);
                    SelectObject(mem_dc, state.font_small);

                    for r in first_row..end_row {
                        for c in 0..cols {
                            let idx = (r * cols + c) as usize;
                            if idx >= hits.len() {
                                break;
                            }
                            let x = 6 + c * cell_w;
                            let y = 6 + r * stride_y - state.scroll_y;
                            let card = RECT {
                                left: x + 2,
                                top: y,
                                right: x + cell_w - 6,
                                bottom: y + cell_h,
                            };
                            let selected = state.selected_idx == Some(idx);
                            let hovered = state.hover_idx == Some(idx);
                            let card_fill = if selected {
                                COL_SEL
                            } else if hovered {
                                COL_HOVER
                            } else {
                                COL_HEADER
                            };
                            let card_bdr = if selected { COL_PC } else { COL_GRID };
                            draw_rounded_box(mem_dc, &card, card_fill, card_bdr, 8);

                            let hit = &hits[idx];
                            let box_x = card.left + ((card.right - card.left) - thumb_sz) / 2;
                            let box_y = y + 8;
                            let old_brush = SelectObject(mem_dc, ph_brush);
                            Rectangle(mem_dc, box_x, box_y, box_x + thumb_sz, box_y + thumb_sz);
                            SelectObject(mem_dc, old_brush);

                            if let Some(hbmp) = state.thumbs.get_or_request(&hit.full_path, thumb_sz)
                            {
                                draw_thumbnail(mem_dc, hbmp, box_x + 1, box_y + 1, thumb_sz - 2);
                            } else {
                                let mut ph_rc = RECT {
                                    left: box_x,
                                    top: box_y,
                                    right: box_x + thumb_sz,
                                    bottom: box_y + thumb_sz,
                                };
                                draw_text(
                                    mem_dc,
                                    if hit.is_dir { "DIR" } else { "..." },
                                    &mut ph_rc,
                                    COL_MUTED,
                                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                                );
                            }

                            let is_nas = state
                                .is_nas_map
                                .get(hit.source_id as usize)
                                .copied()
                                .unwrap_or(false);
                            let mut text_rc = RECT {
                                left: card.left + 5,
                                top: box_y + thumb_sz + 4,
                                right: card.right - 5,
                                bottom: card.bottom - 3,
                            };
                            draw_text(
                                mem_dc,
                                &hit.name,
                                &mut text_rc,
                                COL_TEXT,
                                DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS,
                            );

                            let mut tag_rc = RECT {
                                left: card.left + 6,
                                top: card.top + 3,
                                right: card.left + 38,
                                bottom: card.top + 16,
                            };
                            draw_text(
                                mem_dc,
                                if is_nas { "NAS" } else { "PC" },
                                &mut tag_rc,
                                if is_nas { COL_NAS } else { COL_PC },
                                DT_LEFT | DT_SINGLELINE,
                            );
                        }
                    }
                }
            }
        }

        // Fixed IDM-style dark column header bar in Details mode
        if header_h > 0 {
            let hdr_rc = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: header_h,
            };
            FillRect(mem_dc, &hdr_rc, hdr_brush);
            SelectObject(mem_dc, state.font_bold);
            let mut h1 = RECT { left: 4, top: 0, right: col1_x - 4, bottom: header_h };
            let mut h2 = RECT { left: col1_x + 8, top: 0, right: col2_x - 8, bottom: header_h };
            let mut h3 = RECT { left: col2_x + 6, top: 0, right: col3_x - 8, bottom: header_h };
            let mut h4 = RECT { left: col3_x + 10, top: 0, right: w - 8, bottom: header_h };
            draw_text(mem_dc, "Nguồn", &mut h1, COL_TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            draw_text(mem_dc, "Tên tệp", &mut h2, COL_TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            draw_text(mem_dc, "Kích thước", &mut h3, COL_TEXT, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
            draw_text(mem_dc, "Đường dẫn", &mut h4, COL_TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            for gx in [col1_x, col2_x, col3_x] {
                draw_line(mem_dc, gx, 0, gx, header_h);
            }
            let bdr_pen = CreatePen(PS_SOLID, 1, COL_BORDER);
            let prev = SelectObject(mem_dc, bdr_pen);
            draw_line(mem_dc, 0, header_h - 1, w, header_h - 1);
            SelectObject(mem_dc, prev);
            DeleteObject(bdr_pen);
        }

        BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);

        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_pen);
        SelectObject(mem_dc, old_bmp);
        DeleteObject(bg_brush);
        DeleteObject(alt_brush);
        DeleteObject(hdr_brush);
        DeleteObject(hover_brush);
        DeleteObject(sel_brush);
        DeleteObject(ph_brush);
        DeleteObject(grid_pen);
        DeleteObject(mem_bmp);
        DeleteDC(mem_dc);
        EndPaint(hwnd, &ps);
    }
}

fn show_context_menu(state: &mut AppState, hwnd: HWND, idx: usize) {
    let Some(hit) = state.result.hits.get(idx).cloned() else {
        return;
    };
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, MENU_OPEN as usize, wide_nul("Open").as_ptr());
        AppendMenuW(
            menu,
            MF_STRING,
            MENU_REVEAL as usize,
            wide_nul("Open Folder in Explorer").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            MENU_COPY_PATH as usize,
            wide_nul("Copy Full Path").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            MENU_COPY_NAME as usize,
            wide_nul("Copy Filename").as_ptr(),
        );

        let mut pt: POINT = std::mem::zeroed();
        GetCursorPos(&mut pt);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            ptr::null(),
        ) as u32;
        DestroyMenu(menu);

        match cmd {
            MENU_OPEN => open_path(&hit.full_path),
            MENU_REVEAL => reveal_in_explorer(&hit.full_path),
            MENU_COPY_PATH => copy_to_clipboard(hwnd, &hit.full_path),
            MENU_COPY_NAME => copy_to_clipboard(hwnd, &hit.name),
            _ => {}
        }
    }
}

unsafe fn track_leave(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    TrackMouseEvent(&mut tme);
}

unsafe extern "system" fn viewport_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let parent = GetParent(hwnd);
    let ptr = GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut AppState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_viewport(state, hwnd);
            0
        }
        WM_SIZE => {
            InvalidateRect(hwnd, ptr::null(), 0);
            0
        }
        WM_MOUSEMOVE => {
            track_leave(hwnd);
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let hit = state.hit_test(x, y);
            if hit != state.hover_idx {
                state.hover_idx = hit;
                InvalidateRect(hwnd, ptr::null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            if state.hover_idx.take().is_some() {
                InvalidateRect(hwnd, ptr::null(), 0);
            }
            0
        }
        WM_VSCROLL => {
            let mut si = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_TRACKPOS,
                nMin: 0,
                nMax: 0,
                nPage: 0,
                nPos: 0,
                nTrackPos: 0,
            };
            GetScrollInfo(hwnd, SB_VERT, &mut si);
            let max_pos = (si.nMax - si.nPage as i32 + 1).max(0);
            let kind = (wparam & 0xFFFF) as i32;
            let new_pos = match kind {
                SB_LINEUP => si.nPos - 36,
                SB_LINEDOWN => si.nPos + 36,
                SB_PAGEUP => si.nPos - si.nPage as i32,
                SB_PAGEDOWN => si.nPos + si.nPage as i32,
                SB_THUMBTRACK => si.nTrackPos,
                SB_TOP => 0,
                SB_BOTTOM => max_pos,
                _ => si.nPos,
            };
            state.scroll_y = new_pos.clamp(0, max_pos);
            state.update_scrollbar();
            InvalidateRect(hwnd, ptr::null(), 0);
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as i16) as i32;
            let step = if state.view == ViewMode::Details { 75 } else { 116 };
            state.scroll_y -= (delta * step) / 120;
            state.update_scrollbar();
            InvalidateRect(hwnd, ptr::null(), 0);
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            state.selected_idx = state.hit_test(x, y);
            SetFocus(hwnd);
            InvalidateRect(hwnd, ptr::null(), 0);
            0
        }
        WM_LBUTTONDBLCLK => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if let Some(idx) = state.hit_test(x, y) {
                state.selected_idx = Some(idx);
                if let Some(hit) = state.result.hits.get(idx) {
                    open_path(&hit.full_path);
                }
            }
            0
        }
        WM_RBUTTONUP => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if let Some(idx) = state.hit_test(x, y) {
                state.selected_idx = Some(idx);
                InvalidateRect(hwnd, ptr::null(), 0);
                show_context_menu(state, hwnd, idx);
            }
            0
        }
        WM_KEYDOWN => {
            if wparam as u16 == VK_RETURN {
                if let Some(idx) = state.selected_idx {
                    if let Some(hit) = state.result.hits.get(idx) {
                        open_path(&hit.full_path);
                    }
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn make_font(height: i32, weight: i32, name: &str) -> *mut core::ffi::c_void {
    CreateFontW(
        height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        1,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        wide_nul(name).as_ptr(),
    )
}

unsafe extern "system" fn main_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            enable_dark_titlebar(hwnd);
            let hinst = GetModuleHandleW(ptr::null());
            let font_ui = make_font(-14, 400, "Segoe UI");
            let font_bold = make_font(-13, 600, "Segoe UI");
            let font_small = make_font(-12, 400, "Segoe UI");
            let edit_bg_brush = CreateSolidBrush(COL_EDIT_BG);

            let search_edit = CreateWindowExW(
                0,
                wide_nul("EDIT").as_ptr(),
                wide_nul("").as_ptr(),
                WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
                0,
                0,
                100,
                22,
                hwnd,
                ID_SEARCH_EDIT as _,
                hinst,
                ptr::null(),
            );
            SendMessageW(search_edit, WM_SETFONT, font_ui as usize, 1);

            let add_edit = CreateWindowExW(
                0,
                wide_nul("EDIT").as_ptr(),
                wide_nul(r"\\192.168.1.10\Share").as_ptr(),
                WS_CHILD | ES_AUTOHSCROLL as u32,
                0,
                0,
                100,
                22,
                hwnd,
                ID_ADD_EDIT as _,
                hinst,
                ptr::null(),
            );
            SendMessageW(add_edit, WM_SETFONT, font_ui as usize, 1);

            let viewport = CreateWindowExW(
                0,
                wide_nul("AlleyeViewport").as_ptr(),
                wide_nul("").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL,
                0,
                0,
                100,
                100,
                hwnd,
                ID_VIEWPORT as _,
                hinst,
                ptr::null(),
            );
            enable_dark_scrollbar(viewport);

            let engine = AlleyeEngine::new(hwnd);
            let thumbs = ThumbCache::new(hwnd);
            let mut state = Box::new(AppState {
                hwnd,
                viewport,
                search_edit,
                add_edit,
                font_ui,
                font_bold,
                font_small,
                edit_bg_brush,
                engine,
                thumbs,
                scope: ScopeFilter::All,
                view: ViewMode::Details,
                show_add_row: false,
                query_text: String::new(),
                result: SearchResult {
                    total_matches: 0,
                    hits: Vec::new(),
                    elapsed_us: 0,
                },
                is_nas_map: Vec::new(),
                selected_idx: None,
                hover_idx: None,
                hover_btn: None,
                scroll_y: 0,
                autostart_enabled: is_autostart_enabled(),
                really_exit: false,
            });
            state.layout();
            state.refresh_search();
            SetFocus(search_edit);
            SetTimer(hwnd, TIMER_WATCHERS, 500, None);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            0
        }
        WM_CTLCOLOREDIT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            let hdc = wparam as HDC;
            SetTextColor(hdc, COL_TEXT);
            SetBkColor(hdc, COL_EDIT_BG);
            if !ptr.is_null() {
                (*ptr).edit_bg_brush as isize
            } else {
                0
            }
        }
        WM_SIZE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                (*ptr).layout();
                InvalidateRect(hwnd, ptr::null(), 0);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                paint_chrome(&*ptr, hwnd);
            }
            0
        }
        WM_MOUSEMOVE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                track_leave(hwnd);
                let state = &mut *ptr;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let hovered = state
                    .toolbar_buttons(rc.right - rc.left)
                    .into_iter()
                    .find(|b| {
                        x >= b.rect.left
                            && x < b.rect.right
                            && y >= b.rect.top
                            && y < b.rect.bottom
                    })
                    .map(|b| b.action);
                if hovered != state.hover_btn {
                    state.hover_btn = hovered;
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                if state.hover_btn.take().is_some() {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                if let Some(btn) = state
                    .toolbar_buttons(rc.right - rc.left)
                    .into_iter()
                    .find(|b| {
                        x >= b.rect.left
                            && x < b.rect.right
                            && y >= b.rect.top
                            && y < b.rect.bottom
                    })
                {
                    state.trigger_action(btn.action);
                }
            }
            0
        }
        WM_COMMAND => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                let id = (wparam & 0xFFFF) as isize;
                let code = ((wparam >> 16) & 0xFFFF) as u32;
                if id == ID_SEARCH_EDIT && code == EN_CHANGE {
                    state.query_text = read_window_text(state.search_edit);
                    state.scroll_y = 0;
                    state.refresh_search();
                }
            }
            0
        }
        WM_APP_WORKER_MSG => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                let dirty = state.engine.poll_messages();
                if dirty {
                    state.refresh_search();
                } else {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_APP_THUMB_READY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                if state.thumbs.drain_ready() {
                    InvalidateRect(state.viewport, ptr::null(), 0);
                }
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_WATCHERS {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
                if !ptr.is_null() {
                    let state = &mut *ptr;
                    if state.engine.poll_watchers() {
                        state.refresh_search();
                    }
                    state.engine.flush_pending_save();
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                SendMessageW((*ptr).viewport, WM_MOUSEWHEEL, wparam, lparam);
            }
            0
        }
        WM_CHAR => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() && GetFocus() != (*ptr).search_edit {
                SetFocus((*ptr).search_edit);
            }
            0
        }
        WM_APP_TRAY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                let evt = (lparam & 0xFFFF) as u32;
                if evt == WM_LBUTTONUP || evt == WM_LBUTTONDBLCLK {
                    ShowWindow(hwnd, SW_SHOW);
                    SetForegroundWindow(hwnd);
                    SetFocus(state.search_edit);
                } else if evt == WM_RBUTTONUP {
                    let menu = CreatePopupMenu();
                    if !menu.is_null() {
                        AppendMenuW(
                            menu,
                            MF_STRING,
                            TRAY_OPEN as usize,
                            wide_nul("Mở Alleye").as_ptr(),
                        );
                        let auto_flags = if state.autostart_enabled {
                            MF_STRING | MF_CHECKED
                        } else {
                            MF_STRING
                        };
                        AppendMenuW(
                            menu,
                            auto_flags,
                            TRAY_AUTOSTART as usize,
                            wide_nul("Khởi động cùng Windows").as_ptr(),
                        );
                        AppendMenuW(
                            menu,
                            MF_STRING,
                            TRAY_ABOUT as usize,
                            wide_nul("Thông tin (Info)").as_ptr(),
                        );
                        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
                        AppendMenuW(
                            menu,
                            MF_STRING,
                            TRAY_EXIT as usize,
                            wide_nul("Thoát hẳn").as_ptr(),
                        );
                        let mut pt: POINT = std::mem::zeroed();
                        GetCursorPos(&mut pt);
                        SetForegroundWindow(hwnd);
                        let cmd = TrackPopupMenu(
                            menu,
                            TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
                            pt.x,
                            pt.y,
                            0,
                            hwnd,
                            ptr::null(),
                        ) as u32;
                        DestroyMenu(menu);
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                        match cmd {
                            TRAY_OPEN => {
                                ShowWindow(hwnd, SW_SHOW);
                                SetForegroundWindow(hwnd);
                                SetFocus(state.search_edit);
                            }
                            TRAY_AUTOSTART => state.trigger_action(ToolbarAction::ToggleAutoStart),
                            TRAY_ABOUT => show_about_dialog(hwnd),
                            TRAY_EXIT => {
                                state.really_exit = true;
                                DestroyWindow(hwnd);
                            }
                            _ => {}
                        }
                    }
                }
            }
            0
        }
        WM_CLOSE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() && !(*ptr).really_exit {
                // Minimize to system tray instead of exiting so live NAS sync keeps running.
                ShowWindow(hwnd, SW_HIDE);
            } else {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            tray_remove(hwnd);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    if let Some(code) = cli::try_run_cli() {
        std::process::exit(code);
    }
    unsafe {
        let co_ok = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0;
        let hinst = GetModuleHandleW(ptr::null());
        let cursor = LoadCursorW(ptr::null_mut(), IDC_ARROW);
        let icon_big = LoadIconW(hinst, 1 as *const u16);
        let icon_small = LoadImageW(hinst, 1 as *const u16, IMAGE_ICON, 16, 16, 0);

        let vp_class_name = wide_nul("AlleyeViewport");
        let vp_wc = WNDCLASSW {
            style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(viewport_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: cursor,
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: vp_class_name.as_ptr(),
        };
        RegisterClassW(&vp_wc);

        let main_class_name = wide_nul("AlleyeMainWindow");
        let main_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: icon_big,
            hCursor: cursor,
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: main_class_name.as_ptr(),
        };
        RegisterClassW(&main_wc);

        let title = wide_nul("Alleye — PC & Synology NAS Instant Search");
        let hwnd = CreateWindowExW(
            0,
            main_class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1180,
            720,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        if hwnd.is_null() {
            if co_ok {
                CoUninitialize();
            }
            return;
        }
        if !icon_big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon_big as isize);
        }
        if !icon_small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon_small as isize);
        }
        tray_add(
            hwnd,
            if !icon_small.is_null() {
                icon_small
            } else {
                icon_big
            },
        );
        let start_hidden = std::env::args().any(|a| a == "--background" || a == "--minimized");
        if !start_hidden {
            ShowWindow(hwnd, SW_SHOW);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if co_ok {
            CoUninitialize();
        }
    }
}
