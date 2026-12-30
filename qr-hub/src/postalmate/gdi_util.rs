//! Shared Win32 GDI overlay window primitives used by Postal Pro's `WS_EX_NOACTIVATE`
//! overlays (`hud`, `pmtools_btn`, `qr_alias_btn`, `settings_btn`, `update_banner`,
//! `home_hints`).

use std::mem::{size_of, zeroed};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, SelectObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DRAW_TEXT_FORMAT, FF_SWISS, HDC, HFONT, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetClientRect, GetCursorPos, LoadCursorW, RegisterClassExW, SetCursor,
    WINDOW_EX_STYLE, WNDCLASSEXW, WNDPROC, WS_POPUP,
};

use crate::wide::to_wide_null;

pub const WM_MOUSELEAVE: u32 = 0x02A3;

/// Packs RGB bytes into a Win32 `COLORREF` (`0x00BBGGRR`).
#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// Creates a ClearType `Segoe UI` GDI font handle.
pub fn create_ui_font(height: i32, weight: i32) -> HFONT {
    let face = to_wide_null("Segoe UI");
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

/// Registers a popup overlay window class and creates the Win32 `HWND`.
pub unsafe fn create_overlay_window(
    class_name: &str,
    title: &str,
    ex_style: WINDOW_EX_STYLE,
    width: i32,
    height: i32,
    default_cursor: Option<PCWSTR>,
    wnd_proc: WNDPROC,
) -> Option<HWND> {
    let class_w = to_wide_null(class_name);
    let title_w = to_wide_null(title);
    let hinst = GetModuleHandleW(None).ok()?;
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: wnd_proc,
        hInstance: hinst.into(),
        hCursor: default_cursor
            .and_then(|c| LoadCursorW(None, c).ok())
            .unwrap_or_default(),
        lpszClassName: PCWSTR(class_w.as_ptr()),
        ..zeroed()
    };
    let _ = RegisterClassExW(&wc);

    CreateWindowExW(
        ex_style,
        PCWSTR(class_w.as_ptr()),
        PCWSTR(title_w.as_ptr()),
        WS_POPUP,
        0,
        0,
        width,
        height,
        None,
        None,
        hinst,
        None,
    )
    .ok()
}

/// Performs flicker-free double-buffered `WM_PAINT` rendering into `hwnd`.
pub unsafe fn double_buffered_paint(hwnd: HWND, paint: impl FnOnce(HDC, i32, i32)) {
    let mut ps: PAINTSTRUCT = zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    if !hdc.0.is_null() {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w > 0 && h > 0 {
            let mem_dc = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = SelectObject(mem_dc, bmp);

            paint(mem_dc, w, h);

            let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(mem_dc);
        }
    }
    let _ = EndPaint(hwnd, &ps);
}

/// Draws UTF-8 `text` cleanly via `DrawTextW`, excluding the trailing NUL character so no
/// font can ever render a stray trailing glyph.
pub unsafe fn draw_text(dc: HDC, text: &str, rect: &mut RECT, flags: DRAW_TEXT_FORMAT) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if !wide.is_empty() {
        let _ = DrawTextW(dc, &mut wide, rect, flags);
    }
}

/// Requests a `WM_MOUSELEAVE` notification once the pointer exits `hwnd`.
pub unsafe fn track_mouse_leave(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    let _ = TrackMouseEvent(&mut tme);
}

/// Sets the active cursor to a standard Win32 cursor resource.
pub unsafe fn set_system_cursor(cursor_id: PCWSTR) {
    if let Ok(cur) = LoadCursorW(None, cursor_id) {
        SetCursor(cur);
    }
}

/// Unpacks signed `(x, y)` client coordinates from a mouse message's `LPARAM`.
#[inline]
pub fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    )
}

/// Shared click + drag-after-5px interaction state used by draggable single-button overlays
/// (`pmtools_btn` and `qr_alias_btn`).
#[derive(Debug, Default)]
pub struct DragButtonState {
    pub bounds: RECT,
    pub hovered: bool,
    pub mouse_down: bool,
    pub dragging: bool,
    pub tracking_mouse: bool,
    pub mouse_down_pt: POINT,
    pub drag_last_pt: POINT,
    pub pending_click: bool,
    pub pending_drag_delta: (i32, i32),
}

impl DragButtonState {
    pub fn new(w: i32, h: i32) -> Self {
        Self {
            bounds: RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            ..Default::default()
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (
            self.bounds.right - self.bounds.left,
            self.bounds.bottom - self.bounds.top,
        )
    }

    pub fn on_hide(&mut self) {
        self.hovered = false;
        self.mouse_down = false;
        self.dragging = false;
    }

    pub fn take_events(&mut self) -> (bool, (i32, i32)) {
        let clicked = self.pending_click;
        self.pending_click = false;
        let delta = self.pending_drag_delta;
        self.pending_drag_delta = (0, 0);
        (clicked, delta)
    }

    /// Processes `WM_MOUSEMOVE`; returns `(new_pos_if_dragged, needs_repaint)`.
    pub unsafe fn on_mouse_move(&mut self, hwnd: HWND) -> (Option<(i32, i32, i32, i32)>, bool) {
        if self.mouse_down {
            let mut cur = POINT::default();
            if GetCursorPos(&mut cur).is_ok() {
                let mut repaint = false;
                if !self.dragging
                    && ((cur.x - self.mouse_down_pt.x).abs() > 5
                        || (cur.y - self.mouse_down_pt.y).abs() > 5)
                {
                    self.dragging = true;
                    self.drag_last_pt = self.mouse_down_pt;
                    repaint = true;
                }
                if self.dragging {
                    let dx = cur.x - self.drag_last_pt.x;
                    let dy = cur.y - self.drag_last_pt.y;
                    if dx != 0 || dy != 0 {
                        self.drag_last_pt = cur;
                        self.bounds.left += dx;
                        self.bounds.right += dx;
                        self.bounds.top += dy;
                        self.bounds.bottom += dy;
                        self.pending_drag_delta.0 += dx;
                        self.pending_drag_delta.1 += dy;
                        let (bw, bh) = self.size();
                        return (Some((self.bounds.left, self.bounds.top, bw, bh)), repaint);
                    }
                }
                return (None, repaint);
            }
            return (None, false);
        }

        if !self.tracking_mouse {
            track_mouse_leave(hwnd);
            self.tracking_mouse = true;
        }
        if !self.hovered {
            self.hovered = true;
            return (None, true);
        }
        (None, false)
    }

    pub fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        self.hovered = false;
        if !self.dragging {
            self.mouse_down = false;
        }
    }

    pub unsafe fn on_lbutton_down(&mut self) {
        self.mouse_down = true;
        self.dragging = false;
        let _ = GetCursorPos(&mut self.mouse_down_pt);
        self.drag_last_pt = self.mouse_down_pt;
    }

    /// Processes `WM_LBUTTONUP`; returns `true` if mouse was down (caller should release capture).
    pub fn on_lbutton_up(&mut self, lparam: LPARAM) -> bool {
        if !self.mouse_down {
            return false;
        }
        let (lx, ly) = lparam_xy(lparam);
        let was_drag = self.dragging;
        let (w, h) = self.size();
        let inside = (0..w).contains(&lx) && (0..h).contains(&ly);
        self.mouse_down = false;
        self.dragging = false;
        if !was_drag && inside {
            self.pending_click = true;
        }
        true
    }
}
