//! Native Win32 GDI `WS_EX_NOACTIVATE` button placed in the open white space below the
//! 5 pre-existing buttons on PostalMate's `TFormMainShip` -> "Other Activities" tab so
//! staff can open Postal Pro Settings without cluttering daily counter screens.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DeleteObject, Ellipse, FillRect, InvalidateRect, RoundRect,
    SelectObject, SetBkMode, SetTextColor, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FW_BOLD, FW_NORMAL,
    HDC, HFONT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, IDC_HAND, MA_NOACTIVATE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

use crate::postalmate::gdi_util::{
    create_overlay_window, create_ui_font, double_buffered_paint, draw_text, lparam_xy, rgb,
    set_system_cursor, track_mouse_leave, WM_MOUSELEAVE,
};

pub const SETTINGS_BTN_WIDTH: i32 = 289;
pub const SETTINGS_BTN_HEIGHT: i32 = 88;

struct SettingsBtnRuntime {
    hwnd: HWND,
    visible: bool,
    bounds: RECT,
    hovered: bool,
    mouse_down: bool,
    tracking_mouse: bool,
    pending_click: bool,
    font_title: HFONT,
    font_sub: HFONT,
}

thread_local! {
    static SETTINGS_BTN_RT: RefCell<Option<SettingsBtnRuntime>> = const { RefCell::new(None) };
}

pub fn hide_settings_btn() {
    let to_hide = SETTINGS_BTN_RT.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return None;
        };
        let rt = borrow.as_mut()?;
        if rt.visible {
            rt.visible = false;
            rt.hovered = false;
            rt.mouse_down = false;
            Some(rt.hwnd)
        } else {
            None
        }
    });
    if let Some(h) = to_hide {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

pub fn update_settings_btn(x: i32, y: i32, w: i32, h: i32) {
    let move_op = SETTINGS_BTN_RT.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return None;
        };
        let rt = borrow.as_mut()?;
        let moved = rt.bounds.left != x
            || rt.bounds.top != y
            || (rt.bounds.right - rt.bounds.left) != w
            || (rt.bounds.bottom - rt.bounds.top) != h;
        if moved {
            rt.bounds = RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
        }
        if !rt.visible || moved {
            rt.visible = true;
            Some((rt.hwnd, x, y, w, h))
        } else {
            None
        }
    });

    if let Some((hwnd, bx, by, bw, bh)) = move_op {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                bx,
                by,
                bw,
                bh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

pub struct SettingsButtonWindow {
    hwnd: HWND,
}

impl SettingsButtonWindow {
    pub fn create() -> Option<Self> {
        let hwnd = unsafe {
            create_overlay_window(
                "PostalProSettingsBtnClass",
                "Postal Pro Settings Button",
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                SETTINGS_BTN_WIDTH,
                SETTINGS_BTN_HEIGHT,
                Some(IDC_HAND),
                Some(settings_btn_wnd_proc),
            )?
        };
        let rt = SettingsBtnRuntime {
            hwnd,
            visible: false,
            bounds: RECT {
                left: 0,
                top: 0,
                right: SETTINGS_BTN_WIDTH,
                bottom: SETTINGS_BTN_HEIGHT,
            },
            hovered: false,
            mouse_down: false,
            tracking_mouse: false,
            pending_click: false,
            font_title: create_ui_font(-16, FW_BOLD.0 as i32),
            font_sub: create_ui_font(-12, FW_NORMAL.0 as i32),
        };
        SETTINGS_BTN_RT.with(|cell| {
            *cell.borrow_mut() = Some(rt);
        });
        Some(Self { hwnd })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn take_clicked(&self) -> bool {
        SETTINGS_BTN_RT.with(|cell| {
            cell.try_borrow_mut()
                .ok()
                .and_then(|mut b| {
                    b.as_mut().map(|rt| {
                        let clicked = rt.pending_click;
                        rt.pending_click = false;
                        clicked
                    })
                })
                .unwrap_or(false)
        })
    }
}

impl Drop for SettingsButtonWindow {
    fn drop(&mut self) {
        let taken =
            SETTINGS_BTN_RT.with(|cell| cell.try_borrow_mut().ok().and_then(|mut b| b.take()));
        if let Some(rt) = taken {
            unsafe {
                let _ = DestroyWindow(rt.hwnd);
                let _ = DeleteObject(rt.font_title);
                let _ = DeleteObject(rt.font_sub);
            }
        }
    }
}

unsafe extern "system" fn settings_btn_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            set_system_cursor(IDC_HAND);
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let need_invalidate = SETTINGS_BTN_RT.with(|cell| {
                let Ok(mut borrow) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(rt) = borrow.as_mut() else {
                    return false;
                };
                if !rt.tracking_mouse {
                    track_mouse_leave(hwnd);
                    rt.tracking_mouse = true;
                }
                if !rt.hovered {
                    rt.hovered = true;
                    return true;
                }
                false
            });
            if need_invalidate {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = SETTINGS_BTN_RT.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut b| {
                        b.as_mut().map(|rt| {
                            rt.tracking_mouse = false;
                            rt.hovered = false;
                            rt.mouse_down = false;
                            true
                        })
                    })
                    .unwrap_or(false)
            });
            if changed {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let need_capture = SETTINGS_BTN_RT.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut b| {
                        b.as_mut().map(|rt| {
                            rt.mouse_down = true;
                            true
                        })
                    })
                    .unwrap_or(false)
            });
            if need_capture {
                SetCapture(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (lx, ly) = lparam_xy(lparam);
            let was_down = SETTINGS_BTN_RT.with(|cell| {
                let Ok(mut borrow) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(rt) = borrow.as_mut() else {
                    return false;
                };
                if !rt.mouse_down {
                    return false;
                }
                rt.mouse_down = false;
                let w = rt.bounds.right - rt.bounds.left;
                let h = rt.bounds.bottom - rt.bounds.top;
                if (0..w).contains(&lx) && (0..h).contains(&ly) {
                    rt.pending_click = true;
                }
                true
            });
            if was_down {
                let _ = ReleaseCapture();
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            double_buffered_paint(hwnd, |dc, w, h| {
                SETTINGS_BTN_RT.with(|cell| {
                    if let Ok(borrow) = cell.try_borrow() {
                        if let Some(rt) = borrow.as_ref() {
                            paint_settings_btn(dc, rt, w, h);
                        }
                    }
                });
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_settings_btn(dc: HDC, rt: &SettingsBtnRuntime, w: i32, h: i32) {
    let page_bg = CreateSolidBrush(COLORREF(rgb(255, 255, 255)));
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    FillRect(dc, &full, page_bg);
    let _ = DeleteObject(page_bg);

    let (fill_col, border_col) = if rt.mouse_down {
        (rgb(0, 34, 82), rgb(0, 28, 68))
    } else if rt.hovered {
        (rgb(0, 62, 138), rgb(0, 47, 108))
    } else {
        (rgb(0, 47, 108), rgb(0, 36, 84))
    };

    let fill_brush = CreateSolidBrush(COLORREF(fill_col));
    let border_pen = CreatePen(PS_SOLID, 1, COLORREF(border_col));
    let op = SelectObject(dc, border_pen);
    let ob = SelectObject(dc, fill_brush);
    let _ = RoundRect(dc, 1, 1, w - 1, h - 1, 10, 10);
    SelectObject(dc, op);
    SelectObject(dc, ob);
    let _ = DeleteObject(fill_brush);
    let _ = DeleteObject(border_pen);

    // Left circular accent icon badge
    let cx = 36;
    let cy = h / 2;
    let paint_circle = |r: i32, fill: u32, stroke: u32, pen_w: i32| {
        let b = CreateSolidBrush(COLORREF(fill));
        let p = CreatePen(PS_SOLID, pen_w, COLORREF(stroke));
        let op = SelectObject(dc, p);
        let ob = SelectObject(dc, b);
        let _ = Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(b);
        let _ = DeleteObject(p);
    };
    paint_circle(18, rgb(22, 78, 148), rgb(76, 130, 198), 1);
    paint_circle(8, rgb(22, 78, 148), rgb(241, 245, 249), 3);
    paint_circle(3, rgb(209, 18, 38), rgb(209, 18, 38), 1);

    SetBkMode(dc, TRANSPARENT);
    let text_left = 64;
    let mid_y = h / 2 + 2;

    let f0 = SelectObject(dc, rt.font_title);
    SetTextColor(dc, COLORREF(rgb(255, 255, 255)));
    let mut top_r = RECT {
        left: text_left,
        top: (h / 2) - 24,
        right: w - 12,
        bottom: mid_y,
    };
    draw_text(
        dc,
        "Postal Pro Settings",
        &mut top_r,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    SelectObject(dc, rt.font_sub);
    SetTextColor(dc, COLORREF(rgb(198, 218, 245)));
    let mut bot_r = RECT {
        left: text_left,
        top: mid_y - 1,
        right: w - 12,
        bottom: (h / 2) + 24,
    };
    draw_text(
        dc,
        "Automations, Shortcuts & QR Hub",
        &mut bot_r,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    SelectObject(dc, f0);
}
