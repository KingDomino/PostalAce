//! Native Win32 GDI `WS_EX_NOACTIVATE` **"Amazon/UPS QR Codes"** alias button placed
//! directly above PostalMate's built-in `"Print QR code label"` button on `TFormDropOff`.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, FillRect, GetTextExtentPoint32W,
    InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, FW_BOLD, HDC, HFONT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, IDC_HAND, IDC_SIZEALL,
    MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST,
};

use crate::postalmate::gdi_util::{
    create_overlay_window, create_ui_font, double_buffered_paint, draw_text, rgb,
    set_system_cursor, DragButtonState, WM_MOUSELEAVE,
};

pub const QR_ALIAS_DEFAULT_WIDTH: i32 = 262;
pub const QR_ALIAS_DEFAULT_HEIGHT: i32 = 36;
pub const QR_ALIAS_GAP_ABOVE: i32 = 6;
pub const QR_ALIAS_BUTTON_TEXT: &str = "Amazon/UPS QR Codes";

/// Computes `(x, y, w, h)` to dock the **"Amazon/UPS QR Codes"** alias button flush
/// directly above PostalMate's built-in `"Print QR code label"` button.
pub fn bounds_above_qr_button(
    qr_rect: RECT,
    offset_x: i32,
    offset_y: i32,
) -> Option<(i32, i32, i32, i32)> {
    let qr_w = qr_rect.right - qr_rect.left;
    let qr_h = qr_rect.bottom - qr_rect.top;
    if qr_w < 80 || qr_h < 20 {
        return None;
    }
    let w = qr_w.clamp(200, 360);
    let h = qr_h.clamp(32, 48);
    let x = qr_rect.left + offset_x;
    let y = qr_rect.top - h - QR_ALIAS_GAP_ABOVE + offset_y;
    Some((x, y, w, h))
}

struct QrAliasBtnRuntime {
    hwnd: HWND,
    visible: bool,
    drag: DragButtonState,
    rgn_size: (i32, i32),
    font_label: HFONT,
}

thread_local! {
    static QR_ALIAS_BTN_RT: RefCell<Option<QrAliasBtnRuntime>> = const { RefCell::new(None) };
}

unsafe fn apply_rounded_region(hwnd: HWND, w: i32, h: i32) {
    if w <= 0 || h <= 0 {
        return;
    }
    let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, 8, 8);
    if !rgn.is_invalid() && SetWindowRgn(hwnd, rgn, true) == 0 {
        let _ = DeleteObject(rgn);
    }
}

pub fn hide_qr_alias_btn() {
    let to_hide = QR_ALIAS_BTN_RT.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return None;
        };
        let rt = borrow.as_mut()?;
        if rt.visible {
            rt.visible = false;
            rt.drag.on_hide();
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

pub fn update_qr_alias_btn(x: i32, y: i32, w: i32, h: i32) {
    enum Op {
        None,
        MoveAndShow {
            hwnd: HWND,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            update_rgn: bool,
        },
    }

    let op = QR_ALIAS_BTN_RT.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return Op::None;
        };
        let Some(rt) = borrow.as_mut() else {
            return Op::None;
        };
        let (cur_w, cur_h) = rt.drag.size();
        let moved = !rt.drag.dragging
            && (rt.drag.bounds.left != x || rt.drag.bounds.top != y || cur_w != w || cur_h != h);
        if moved {
            rt.drag.bounds = RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
        }
        let (bw, bh) = rt.drag.size();
        let update_rgn = rt.rgn_size != (bw, bh);
        if update_rgn {
            rt.rgn_size = (bw, bh);
        }
        if !rt.visible || moved {
            rt.visible = true;
            Op::MoveAndShow {
                hwnd: rt.hwnd,
                x: rt.drag.bounds.left,
                y: rt.drag.bounds.top,
                w: bw,
                h: bh,
                update_rgn,
            }
        } else {
            Op::None
        }
    });

    if let Op::MoveAndShow {
        hwnd,
        x: bx,
        y: by,
        w: bw,
        h: bh,
        update_rgn,
    } = op
    {
        unsafe {
            if update_rgn {
                apply_rounded_region(hwnd, bw, bh);
            }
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

pub struct QrAliasButtonWindow {
    hwnd: HWND,
}

impl QrAliasButtonWindow {
    pub fn create() -> Option<Self> {
        let hwnd = unsafe {
            create_overlay_window(
                "PostalProDropOffQrAliasBtnClass",
                "Amazon/UPS QR Codes",
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                QR_ALIAS_DEFAULT_WIDTH,
                QR_ALIAS_DEFAULT_HEIGHT,
                Some(IDC_HAND),
                Some(qr_alias_btn_wnd_proc),
            )?
        };
        unsafe {
            apply_rounded_region(hwnd, QR_ALIAS_DEFAULT_WIDTH, QR_ALIAS_DEFAULT_HEIGHT);
        }
        let rt = QrAliasBtnRuntime {
            hwnd,
            visible: false,
            drag: DragButtonState::new(QR_ALIAS_DEFAULT_WIDTH, QR_ALIAS_DEFAULT_HEIGHT),
            rgn_size: (QR_ALIAS_DEFAULT_WIDTH, QR_ALIAS_DEFAULT_HEIGHT),
            font_label: create_ui_font(-14, FW_BOLD.0 as i32),
        };
        QR_ALIAS_BTN_RT.with(|cell| {
            *cell.borrow_mut() = Some(rt);
        });
        Some(Self { hwnd })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn take_events(&self) -> (bool, (i32, i32)) {
        QR_ALIAS_BTN_RT.with(|cell| {
            cell.try_borrow_mut()
                .ok()
                .and_then(|mut b| b.as_mut().map(|rt| rt.drag.take_events()))
                .unwrap_or((false, (0, 0)))
        })
    }
}

impl Drop for QrAliasButtonWindow {
    fn drop(&mut self) {
        let taken =
            QR_ALIAS_BTN_RT.with(|cell| cell.try_borrow_mut().ok().and_then(|mut b| b.take()));
        if let Some(rt) = taken {
            unsafe {
                let _ = DestroyWindow(rt.hwnd);
                let _ = DeleteObject(rt.font_label);
            }
        }
    }
}

unsafe extern "system" fn qr_alias_btn_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            let dragging = QR_ALIAS_BTN_RT.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|b| b.as_ref().map(|rt| rt.drag.dragging))
                    .unwrap_or(false)
            });
            set_system_cursor(if dragging { IDC_SIZEALL } else { IDC_HAND });
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let (move_pos, need_invalidate) = QR_ALIAS_BTN_RT.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut b| b.as_mut().map(|rt| rt.drag.on_mouse_move(hwnd)))
                    .unwrap_or((None, false))
            });
            if let Some((bx, by, bw, bh)) = move_pos {
                let _ = SetWindowPos(hwnd, HWND_TOPMOST, bx, by, bw, bh, SWP_NOACTIVATE);
            }
            if need_invalidate {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = QR_ALIAS_BTN_RT.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut b| {
                        b.as_mut().map(|rt| {
                            rt.drag.on_mouse_leave();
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
            let need_capture = QR_ALIAS_BTN_RT.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut b| {
                        b.as_mut().map(|rt| {
                            rt.drag.on_lbutton_down();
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
            let was_down = QR_ALIAS_BTN_RT.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut b| b.as_mut().map(|rt| rt.drag.on_lbutton_up(lparam)))
                    .unwrap_or(false)
            });
            if was_down {
                let _ = ReleaseCapture();
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            double_buffered_paint(hwnd, |dc, w, h| {
                QR_ALIAS_BTN_RT.with(|cell| {
                    if let Ok(borrow) = cell.try_borrow() {
                        if let Some(rt) = borrow.as_ref() {
                            paint_qr_alias_btn(dc, rt, w, h);
                        }
                    }
                });
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_mini_qr_icon(dc: HDC, ox: i32, oy: i32, color: u32) {
    const PATTERN: [u8; 7] = [
        0b1110111, 0b1010101, 0b1110111, 0b0000000, 0b1110101, 0b1010010, 0b1110101,
    ];
    let brush = CreateSolidBrush(COLORREF(color));
    for (row, &bits) in PATTERN.iter().enumerate() {
        for col in 0..7 {
            if (bits & (1 << (6 - col))) != 0 {
                let r = RECT {
                    left: ox + col * 2,
                    top: oy + (row as i32) * 2,
                    right: ox + col * 2 + 2,
                    bottom: oy + (row as i32) * 2 + 2,
                };
                FillRect(dc, &r, brush);
            }
        }
    }
    let _ = DeleteObject(brush);
}

unsafe fn paint_qr_alias_btn(dc: HDC, rt: &QrAliasBtnRuntime, w: i32, h: i32) {
    let (fill_col, border_col) = if rt.drag.mouse_down && !rt.drag.dragging {
        (rgb(0, 34, 82), rgb(0, 22, 56))
    } else if rt.drag.hovered {
        (rgb(0, 68, 152), rgb(0, 47, 108))
    } else {
        (rgb(0, 47, 108), rgb(0, 32, 78))
    };

    let fill_brush = CreateSolidBrush(COLORREF(fill_col));
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    FillRect(dc, &full, fill_brush);

    let border_pen = CreatePen(PS_SOLID, 1, COLORREF(border_col));
    let op = SelectObject(dc, border_pen);
    let ob = SelectObject(dc, fill_brush);
    let _ = RoundRect(dc, 0, 0, w, h, 8, 8);
    SelectObject(dc, op);
    SelectObject(dc, ob);
    let _ = DeleteObject(fill_brush);
    let _ = DeleteObject(border_pen);

    SetBkMode(dc, TRANSPARENT);
    let old_font = SelectObject(dc, rt.font_label);
    SetTextColor(dc, COLORREF(rgb(255, 255, 255)));

    let label_w: Vec<u16> = QR_ALIAS_BUTTON_TEXT.encode_utf16().collect();
    let mut text_sz = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &label_w, &mut text_sz);

    const ICON_SIZE: i32 = 14;
    const ICON_GAP: i32 = 9;
    let total_w = ICON_SIZE + ICON_GAP + text_sz.cx;
    let start_x = ((w - total_w) / 2).max(10);

    paint_mini_qr_icon(dc, start_x, (h - ICON_SIZE) / 2, rgb(241, 245, 249));

    let mut text_rc = RECT {
        left: start_x + ICON_SIZE + ICON_GAP,
        top: 0,
        right: (w - 8).max(start_x + ICON_SIZE + ICON_GAP + 10),
        bottom: h,
    };
    draw_text(
        dc,
        QR_ALIAS_BUTTON_TEXT,
        &mut text_rc,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    SelectObject(dc, old_font);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_dock_flush_above_postalmate_qr_button() {
        let qr_rect = RECT {
            left: 674,
            top: 220,
            right: 674 + 262,
            bottom: 220 + 36,
        };
        assert_eq!(
            bounds_above_qr_button(qr_rect, 0, 0),
            Some((674, 220 - 36 - QR_ALIAS_GAP_ABOVE, 262, 36))
        );
        assert_eq!(
            bounds_above_qr_button(qr_rect, 10, -4),
            Some((684, 220 - 36 - QR_ALIAS_GAP_ABOVE - 4, 262, 36))
        );

        let degenerate = RECT {
            left: 0,
            top: 0,
            right: 20,
            bottom: 10,
        };
        assert_eq!(bounds_above_qr_button(degenerate, 0, 0), None);
    }

    #[test]
    fn qr_alias_btn_show_paint_and_hide_does_not_panic() {
        let btn =
            QrAliasButtonWindow::create().expect("QrAliasButtonWindow::create should succeed");
        update_qr_alias_btn(-2000, -2000, 262, 36);
        update_qr_alias_btn(-2000, -2000, 280, 40);
        hide_qr_alias_btn();
        drop(btn);
    }
}
