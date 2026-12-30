//! Compact native Win32 GDI `WS_EX_NOACTIVATE` green update banner displayed inside
//! PostalMate whenever a newer Postal Pro release is available.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DeleteObject, Ellipse, FillRect, InvalidateRect, LineTo, MoveToEx,
    RoundRect, SelectObject, SetBkMode, SetTextColor, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FW_BOLD, FW_NORMAL, HDC, HFONT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, IDC_ARROW, IDC_HAND,
    MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST,
};

use crate::postalmate::gdi_util::{
    create_overlay_window, create_ui_font, double_buffered_paint, draw_text, lparam_xy, rgb,
    set_system_cursor, track_mouse_leave, WM_MOUSELEAVE,
};
use crate::postalmate::UpdateBannerVisual;

pub const UPDATE_BANNER_WIDTH: i32 = 289;
pub const UPDATE_BANNER_HEIGHT: i32 = 50;

struct UpdateBannerRuntime {
    hwnd: HWND,
    visible: bool,
    bounds: RECT,
    visual: UpdateBannerVisual,
    hovered: bool,
    mouse_down: bool,
    tracking_mouse: bool,
    pending_click: bool,
    font_title: HFONT,
    font_sub: HFONT,
}

thread_local! {
    static UPDATE_BANNER_RT: RefCell<Option<UpdateBannerRuntime>> = const { RefCell::new(None) };
}

pub fn hide_update_banner() {
    let to_hide = UPDATE_BANNER_RT.with(|cell| {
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

pub fn update_update_banner(x: i32, y: i32, w: i32, h: i32, visual: UpdateBannerVisual) {
    enum Op {
        None,
        MoveAndShow(HWND, i32, i32, i32, i32),
        Repaint(HWND),
    }

    let op = UPDATE_BANNER_RT.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return Op::None;
        };
        let Some(rt) = borrow.as_mut() else {
            return Op::None;
        };
        let moved = rt.bounds.left != x
            || rt.bounds.top != y
            || (rt.bounds.right - rt.bounds.left) != w
            || (rt.bounds.bottom - rt.bounds.top) != h;
        let visual_changed = rt.visual != visual;
        if moved {
            rt.bounds = RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
        }
        if visual_changed {
            rt.visual = visual;
            if !rt.visual.is_clickable() {
                rt.mouse_down = false;
            }
        }
        if !rt.visible || moved {
            rt.visible = true;
            Op::MoveAndShow(rt.hwnd, x, y, w, h)
        } else if visual_changed {
            Op::Repaint(rt.hwnd)
        } else {
            Op::None
        }
    });

    match op {
        Op::None => {}
        Op::MoveAndShow(hwnd, bx, by, bw, bh) => unsafe {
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
        },
        Op::Repaint(hwnd) => unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        },
    }
}

pub struct UpdateBannerWindow {
    hwnd: HWND,
}

impl UpdateBannerWindow {
    pub fn create() -> Option<Self> {
        let hwnd = unsafe {
            create_overlay_window(
                "PostalProUpdateBannerClass",
                "Postal Pro Update Banner",
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                UPDATE_BANNER_WIDTH,
                UPDATE_BANNER_HEIGHT,
                Some(IDC_HAND),
                Some(update_banner_wnd_proc),
            )?
        };
        let rt = UpdateBannerRuntime {
            hwnd,
            visible: false,
            bounds: RECT {
                left: 0,
                top: 0,
                right: UPDATE_BANNER_WIDTH,
                bottom: UPDATE_BANNER_HEIGHT,
            },
            visual: UpdateBannerVisual::Hidden,
            hovered: false,
            mouse_down: false,
            tracking_mouse: false,
            pending_click: false,
            font_title: create_ui_font(-14, FW_BOLD.0 as i32),
            font_sub: create_ui_font(-11, FW_NORMAL.0 as i32),
        };
        UPDATE_BANNER_RT.with(|cell| {
            *cell.borrow_mut() = Some(rt);
        });
        Some(Self { hwnd })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn take_clicked(&self) -> bool {
        UPDATE_BANNER_RT.with(|cell| {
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

impl Drop for UpdateBannerWindow {
    fn drop(&mut self) {
        let taken =
            UPDATE_BANNER_RT.with(|cell| cell.try_borrow_mut().ok().and_then(|mut b| b.take()));
        if let Some(rt) = taken {
            unsafe {
                let _ = DestroyWindow(rt.hwnd);
                let _ = DeleteObject(rt.font_title);
                let _ = DeleteObject(rt.font_sub);
            }
        }
    }
}

unsafe extern "system" fn update_banner_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            let clickable = UPDATE_BANNER_RT.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|b| b.as_ref().map(|rt| rt.visual.is_clickable()))
                    .unwrap_or(false)
            });
            set_system_cursor(if clickable { IDC_HAND } else { IDC_ARROW });
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let need_invalidate = UPDATE_BANNER_RT.with(|cell| {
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
            let changed = UPDATE_BANNER_RT.with(|cell| {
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
            let need_capture = UPDATE_BANNER_RT.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut b| {
                        b.as_mut().map(|rt| {
                            if rt.visual.is_clickable() {
                                rt.mouse_down = true;
                                true
                            } else {
                                false
                            }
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
            let was_down = UPDATE_BANNER_RT.with(|cell| {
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
                if rt.visual.is_clickable() && (0..w).contains(&lx) && (0..h).contains(&ly) {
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
                UPDATE_BANNER_RT.with(|cell| {
                    if let Ok(borrow) = cell.try_borrow() {
                        if let Some(rt) = borrow.as_ref() {
                            paint_update_banner(dc, w, h, rt);
                        }
                    }
                });
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_update_banner(hdc: HDC, w: i32, h: i32, rt: &UpdateBannerRuntime) {
    let outer_bg = CreateSolidBrush(COLORREF(rgb(240, 240, 240)));
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    FillRect(hdc, &full, outer_bg);
    let _ = DeleteObject(outer_bg);

    let (fill_color, border_color, badge_bg_color, sub_color, title, subtitle, progress_pct) =
        match &rt.visual {
            UpdateBannerVisual::Hidden => return,
            UpdateBannerVisual::Available { version } => {
                let fill = if rt.mouse_down {
                    rgb(20, 83, 45)
                } else if rt.hovered {
                    rgb(22, 101, 52)
                } else {
                    rgb(21, 128, 61)
                };
                (
                    fill,
                    rgb(15, 81, 50),
                    rgb(34, 197, 94),
                    rgb(220, 252, 231),
                    format!("Postal Pro v{version} Available"),
                    "Click to update & restart".to_string(),
                    None,
                )
            }
            UpdateBannerVisual::Downloading { version, pct } => {
                let sub = match pct {
                    Some(p) => format!("Downloading update ({p}%)..."),
                    None => "Downloading update...".to_string(),
                };
                (
                    rgb(22, 101, 52),
                    rgb(15, 81, 50),
                    rgb(34, 197, 94),
                    rgb(220, 252, 231),
                    format!("Updating to v{version}..."),
                    sub,
                    *pct,
                )
            }
            UpdateBannerVisual::Verifying { version } => (
                rgb(22, 101, 52),
                rgb(15, 81, 50),
                rgb(34, 197, 94),
                rgb(220, 252, 231),
                format!("Verifying v{version}..."),
                "Checking SHA-256 signature...".to_string(),
                Some(100),
            ),
            UpdateBannerVisual::Restarting { version } => (
                rgb(22, 101, 52),
                rgb(15, 81, 50),
                rgb(34, 197, 94),
                rgb(220, 252, 231),
                format!("Restarting to v{version}..."),
                "Approve admin prompt to finish".to_string(),
                Some(100),
            ),
            UpdateBannerVisual::Failed { version } => {
                let fill = if rt.mouse_down {
                    rgb(127, 29, 29)
                } else if rt.hovered {
                    rgb(153, 27, 27)
                } else {
                    rgb(185, 28, 28)
                };
                (
                    fill,
                    rgb(127, 29, 29),
                    rgb(239, 68, 68),
                    rgb(254, 226, 226),
                    format!("Update v{version} failed"),
                    "Click to retry update".to_string(),
                    None,
                )
            }
        };

    let card_brush = CreateSolidBrush(COLORREF(fill_color));
    let border_pen = CreatePen(PS_SOLID, 1, COLORREF(border_color));
    let old_brush = SelectObject(hdc, card_brush);
    let old_pen = SelectObject(hdc, border_pen);
    let _ = RoundRect(hdc, 0, 0, w, h, 10, 10);
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(card_brush);
    let _ = DeleteObject(border_pen);

    if let Some(pct) = progress_pct {
        let bar_h = 3;
        let bar_w = (((w - 12).max(0) as u32) * (pct.min(100) as u32) / 100) as i32;
        if bar_w > 0 {
            let prog_brush = CreateSolidBrush(COLORREF(rgb(134, 239, 172)));
            let prog_rc = RECT {
                left: 6,
                top: h - bar_h - 2,
                right: 6 + bar_w,
                bottom: h - 2,
            };
            FillRect(hdc, &prog_rc, prog_brush);
            let _ = DeleteObject(prog_brush);
        }
    }

    let badge_d = (h - 18).clamp(24, 30);
    let badge_x = 11;
    let badge_y = (h - badge_d) / 2;
    let badge_brush = CreateSolidBrush(COLORREF(badge_bg_color));
    let badge_pen = CreatePen(PS_SOLID, 1, COLORREF(badge_bg_color));
    let ob = SelectObject(hdc, badge_brush);
    let op = SelectObject(hdc, badge_pen);
    let _ = Ellipse(hdc, badge_x, badge_y, badge_x + badge_d, badge_y + badge_d);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    let _ = DeleteObject(badge_brush);
    let _ = DeleteObject(badge_pen);

    let cx = badge_x + badge_d / 2;
    let cy = badge_y + badge_d / 2;
    let arrow_pen = CreatePen(PS_SOLID, 2, COLORREF(rgb(255, 255, 255)));
    let op2 = SelectObject(hdc, arrow_pen);
    let _ = MoveToEx(hdc, cx, cy - 5, None);
    let _ = LineTo(hdc, cx, cy + 4);
    let _ = MoveToEx(hdc, cx - 4, cy + 1, None);
    let _ = LineTo(hdc, cx, cy + 5);
    let _ = LineTo(hdc, cx + 4, cy + 1);
    SelectObject(hdc, op2);
    let _ = DeleteObject(arrow_pen);

    SetBkMode(hdc, TRANSPARENT);
    let text_left = badge_x + badge_d + 10;
    let text_right = w - 10;
    let text_flags = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;

    let old_font = SelectObject(hdc, rt.font_title);
    SetTextColor(hdc, COLORREF(rgb(255, 255, 255)));
    let mut title_rc = RECT {
        left: text_left,
        top: 5,
        right: text_right,
        bottom: h / 2 + 2,
    };
    draw_text(hdc, &title, &mut title_rc, text_flags);

    SelectObject(hdc, rt.font_sub);
    SetTextColor(hdc, COLORREF(sub_color));
    let mut sub_rc = RECT {
        left: text_left,
        top: h / 2,
        right: text_right,
        bottom: h - 5,
    };
    draw_text(hdc, &subtitle, &mut sub_rc, text_flags);

    SelectObject(hdc, old_font);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_banner_show_paint_and_hide_does_not_panic() {
        let banner =
            UpdateBannerWindow::create().expect("UpdateBannerWindow::create should succeed");
        update_update_banner(
            -32000,
            -32000,
            UPDATE_BANNER_WIDTH,
            UPDATE_BANNER_HEIGHT,
            UpdateBannerVisual::Available {
                version: "0.1.1".to_string(),
            },
        );
        update_update_banner(
            -32000,
            -32000,
            UPDATE_BANNER_WIDTH,
            UPDATE_BANNER_HEIGHT,
            UpdateBannerVisual::Downloading {
                version: "0.1.1".to_string(),
                pct: Some(55),
            },
        );
        hide_update_banner();
        assert!(!banner.take_clicked());
    }
}
