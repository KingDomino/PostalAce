//! Native Win32 GDI `WS_EX_NOACTIVATE` **"Check All"** button docked cleanly beside the
//! `"Release to Recipient"` button on PMTools's PIMMS **Package Check Out** tab.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DeleteObject, FillRect, InvalidateRect, LineTo, MoveToEx,
    RoundRect, SelectObject, SetBkMode, SetTextColor, DT_CENTER, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, FW_BOLD, FW_NORMAL, HDC, HFONT, PS_SOLID, TRANSPARENT,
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

pub const PMTOOLS_BTN_WIDTH: i32 = 164;
pub const PMTOOLS_BTN_HEIGHT: i32 = 59;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckAllVisual {
    Ready { pending_count: Option<usize> },
    Working { done: usize, total: usize },
    Done { checked_total: usize },
    Error(String),
}

impl Default for CheckAllVisual {
    fn default() -> Self {
        Self::Ready {
            pending_count: None,
        }
    }
}

struct PmToolsBtnRuntime {
    hwnd: HWND,
    visible: bool,
    drag: DragButtonState,
    visual: CheckAllVisual,
    font_label: HFONT,
    font_sub: HFONT,
}

thread_local! {
    static PMTOOLS_BTN_RT: RefCell<Option<PmToolsBtnRuntime>> = const { RefCell::new(None) };
}

pub fn hide_pmtools_check_all_btn() {
    let to_hide = PMTOOLS_BTN_RT.with(|cell| {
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

pub fn update_pmtools_check_all_btn(x: i32, y: i32, w: i32, h: i32, visual: CheckAllVisual) {
    enum Op {
        None,
        Repaint(HWND),
        MoveAndShow(HWND, i32, i32, i32, i32),
    }

    let op = PMTOOLS_BTN_RT.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return Op::None;
        };
        let Some(rt) = borrow.as_mut() else {
            return Op::None;
        };
        let visual_changed = rt.visual != visual;
        if visual_changed {
            rt.visual = visual;
        }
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
        if !rt.visible || moved {
            rt.visible = true;
            let (bw, bh) = rt.drag.size();
            Op::MoveAndShow(rt.hwnd, rt.drag.bounds.left, rt.drag.bounds.top, bw, bh)
        } else if visual_changed {
            Op::Repaint(rt.hwnd)
        } else {
            Op::None
        }
    });

    match op {
        Op::None => {}
        Op::Repaint(h) => unsafe {
            let _ = InvalidateRect(h, None, false);
        },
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
    }
}

pub struct PmToolsCheckAllWindow {
    hwnd: HWND,
}

impl PmToolsCheckAllWindow {
    pub fn create() -> Option<Self> {
        let hwnd = unsafe {
            create_overlay_window(
                "PostalProPmToolsCheckAllClass",
                "Postal Pro Check All",
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                PMTOOLS_BTN_WIDTH,
                PMTOOLS_BTN_HEIGHT,
                Some(IDC_HAND),
                Some(pmtools_btn_wnd_proc),
            )?
        };
        let rt = PmToolsBtnRuntime {
            hwnd,
            visible: false,
            drag: DragButtonState::new(PMTOOLS_BTN_WIDTH, PMTOOLS_BTN_HEIGHT),
            visual: CheckAllVisual::default(),
            font_label: create_ui_font(-15, FW_BOLD.0 as i32),
            font_sub: create_ui_font(-11, FW_NORMAL.0 as i32),
        };
        PMTOOLS_BTN_RT.with(|cell| {
            *cell.borrow_mut() = Some(rt);
        });
        Some(Self { hwnd })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn take_events(&self) -> (bool, (i32, i32)) {
        PMTOOLS_BTN_RT.with(|cell| {
            cell.try_borrow_mut()
                .ok()
                .and_then(|mut b| b.as_mut().map(|rt| rt.drag.take_events()))
                .unwrap_or((false, (0, 0)))
        })
    }
}

impl Drop for PmToolsCheckAllWindow {
    fn drop(&mut self) {
        let taken =
            PMTOOLS_BTN_RT.with(|cell| cell.try_borrow_mut().ok().and_then(|mut b| b.take()));
        if let Some(rt) = taken {
            unsafe {
                let _ = DestroyWindow(rt.hwnd);
                let _ = DeleteObject(rt.font_label);
                let _ = DeleteObject(rt.font_sub);
            }
        }
    }
}

unsafe extern "system" fn pmtools_btn_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            let dragging = PMTOOLS_BTN_RT.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|b| b.as_ref().map(|rt| rt.drag.dragging))
                    .unwrap_or(false)
            });
            set_system_cursor(if dragging { IDC_SIZEALL } else { IDC_HAND });
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let (move_pos, need_invalidate) = PMTOOLS_BTN_RT.with(|cell| {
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
            let changed = PMTOOLS_BTN_RT.with(|cell| {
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
            let need_capture = PMTOOLS_BTN_RT.with(|cell| {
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
            let was_down = PMTOOLS_BTN_RT.with(|cell| {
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
                PMTOOLS_BTN_RT.with(|cell| {
                    if let Ok(borrow) = cell.try_borrow() {
                        if let Some(rt) = borrow.as_ref() {
                            paint_check_all_btn(dc, rt, w, h);
                        }
                    }
                });
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_check_all_btn(dc: HDC, rt: &PmToolsBtnRuntime, w: i32, h: i32) {
    let bg_brush = CreateSolidBrush(COLORREF(rgb(240, 240, 240)));
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    FillRect(dc, &full, bg_brush);
    let _ = DeleteObject(bg_brush);

    let (fill_col, border_col, show_checkbox_icon, label_text, sub_text) = match &rt.visual {
        CheckAllVisual::Ready { pending_count } => {
            let is_empty = *pending_count == Some(0);
            let (fill, border) = if is_empty {
                if rt.drag.hovered {
                    (rgb(112, 124, 140), rgb(92, 104, 120))
                } else {
                    (rgb(130, 140, 155), rgb(110, 120, 136))
                }
            } else if rt.drag.mouse_down && !rt.drag.dragging {
                (rgb(0, 34, 82), rgb(0, 24, 60))
            } else if rt.drag.hovered {
                (rgb(0, 68, 152), rgb(0, 47, 108))
            } else {
                (rgb(0, 47, 108), rgb(0, 34, 82))
            };
            let sub = match pending_count {
                Some(0) => "No pending items".to_string(),
                Some(1) => "1 package".to_string(),
                Some(n) => format!("{n} packages"),
                None => "All pending".to_string(),
            };
            (fill, border, true, "Check All".to_string(), sub)
        }
        CheckAllVisual::Working { done, total } => {
            let sub = if *total > 0 {
                format!("{done} of {total}")
            } else {
                "Please wait...".to_string()
            };
            (
                rgb(30, 96, 170),
                rgb(22, 74, 134),
                false,
                "Checking...".to_string(),
                sub,
            )
        }
        CheckAllVisual::Done { checked_total } => {
            let (title, sub) = if *checked_total > 0 {
                (
                    format!("Checked {checked_total}!"),
                    "Ready to release".to_string(),
                )
            } else {
                ("No Packages".to_string(), "Nothing to check".to_string())
            };
            (rgb(14, 138, 78), rgb(10, 108, 60), true, title, sub)
        }
        CheckAllVisual::Error(msg) => (
            rgb(185, 34, 46),
            rgb(142, 24, 34),
            false,
            "Check All Failed".to_string(),
            msg.clone(),
        ),
    };

    let fill_brush = CreateSolidBrush(COLORREF(fill_col));
    let border_pen = CreatePen(PS_SOLID, 1, COLORREF(border_col));
    let op = SelectObject(dc, border_pen);
    let ob = SelectObject(dc, fill_brush);
    let _ = RoundRect(dc, 1, 1, w - 1, h - 1, 8, 8);
    SelectObject(dc, op);
    SelectObject(dc, ob);
    let _ = DeleteObject(fill_brush);
    let _ = DeleteObject(border_pen);

    SetBkMode(dc, TRANSPARENT);
    let mid_y = h / 2 + 2;
    let old_font = SelectObject(dc, rt.font_label);

    if show_checkbox_icon {
        let bx = 18;
        let by = (h - 18) / 2;
        let box_pen = CreatePen(PS_SOLID, 2, COLORREF(rgb(235, 244, 255)));
        let box_brush = CreateSolidBrush(COLORREF(fill_col));
        let op = SelectObject(dc, box_pen);
        let ob = SelectObject(dc, box_brush);
        let _ = RoundRect(dc, bx, by, bx + 18, by + 18, 4, 4);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(box_pen);
        let _ = DeleteObject(box_brush);

        let chk_pen = CreatePen(PS_SOLID, 2, COLORREF(rgb(255, 255, 255)));
        let op = SelectObject(dc, chk_pen);
        let _ = MoveToEx(dc, bx + 4, by + 9, None);
        let _ = LineTo(dc, bx + 8, by + 13);
        let _ = LineTo(dc, bx + 14, by + 5);
        SelectObject(dc, op);
        let _ = DeleteObject(chk_pen);

        let text_left = bx + 26;
        SetTextColor(dc, COLORREF(rgb(255, 255, 255)));
        let mut top_rc = RECT {
            left: text_left,
            top: (h / 2) - 21,
            right: w - 10,
            bottom: mid_y,
        };
        draw_text(
            dc,
            &label_text,
            &mut top_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        SelectObject(dc, rt.font_sub);
        SetTextColor(dc, COLORREF(rgb(206, 224, 248)));
        let mut bot_rc = RECT {
            left: text_left,
            top: mid_y - 1,
            right: w - 10,
            bottom: (h / 2) + 21,
        };
        draw_text(
            dc,
            &sub_text,
            &mut bot_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
    } else {
        SetTextColor(dc, COLORREF(rgb(255, 255, 255)));
        let mut top_rc = RECT {
            left: 8,
            top: (h / 2) - 21,
            right: w - 8,
            bottom: mid_y,
        };
        draw_text(
            dc,
            &label_text,
            &mut top_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );

        SelectObject(dc, rt.font_sub);
        SetTextColor(dc, COLORREF(rgb(220, 234, 252)));
        let mut bot_rc = RECT {
            left: 8,
            top: mid_y - 1,
            right: w - 8,
            bottom: (h / 2) + 21,
        };
        draw_text(
            dc,
            &sub_text,
            &mut bot_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }

    SelectObject(dc, old_font);
}
