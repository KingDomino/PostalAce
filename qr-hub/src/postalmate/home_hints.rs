//! PostalMate Home Screen (`TFormMainShip`) keyboard navigation map and hold-`Ctrl`
//! click-through layered Win32 shortcut hint overlay.
//!
//! Holding `Ctrl` on PostalMate's Home Screen displays crisp keycap badges (`Ctrl+1`..`Ctrl+5`
//! for tabs, `Ctrl+P`, `Ctrl+D`, etc. beneath each visible action button, plus `Ctrl+O` /
//! `Ctrl+H` on the footer) in a single `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`
//! overlay window that appears/disappears instantaneously without stealing focus or blocking
//! mouse clicks.

use std::cell::RefCell;
use std::mem::zeroed;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, InvalidateRect,
    RoundRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_SWISS,
    FW_BOLD, FW_NORMAL, HFONT, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, RegisterClassExW,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, HWND_TOPMOST, LWA_COLORKEY,
    MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, WM_APP,
    WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::wide::to_wide_null;

/// Posted to the worker thread whenever `Ctrl` transitions on the Home Screen so the hint
/// overlay appears/disappears within ~1ms instead of waiting for the 75ms poll timer.
pub const WM_SYNC_HOME_HINTS: u32 = WM_APP + 0x31;

/// Shortcut keybind for our own `"Postal Pro Settings"` overlay button on Other Activities.
pub const VK_POSTALPRO_SETTINGS_SHORTCUT: u16 = 0x53; // 'S'
pub const POSTALPRO_SETTINGS_SHORTCUT_LABEL: &str = "Ctrl+S";

const HTTRANSPARENT: isize = -1;
const TRANSPARENT_COLOR_KEY: u32 = rgb(255, 0, 255);

const TAB_BADGE_LABELS: [&str; 5] = ["Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4", "Ctrl+5"];

/// Visual style of a single shortcut hint badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintBadgeStyle {
    /// Tab switch badge for the currently selected tab.
    ActiveTab,
    /// Tab switch badge for an inactive tab (`Ctrl+1`..`Ctrl+5`).
    Tab,
    /// Action button badge (`Ctrl+P`, `Ctrl+D`, etc.).
    Action,
    /// Small, unintrusive passive hint at the bottom of the Home Screen when Ctrl is not held.
    PassiveHint,
}

/// Passive prompt text shown quietly near the bottom of the Home Screen when `Ctrl` is not held.
pub const PASSIVE_HOME_HINT_TEXT: &str = "Hold CTRL - See Keyboard Shortcuts";
const PASSIVE_HOME_HINT_WIDTH: i32 = 228;
const PASSIVE_HOME_HINT_HEIGHT: i32 = 22;

/// One shortcut pill rendered inside the Home Screen hint overlay (screen coordinates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintBadge {
    pub rect: RECT,
    pub label: String,
    pub style: HintBadgeStyle,
}

/// Maps top-row `1`..`5` or numpad `1`..`5` virtual-key codes to a 0-based Home Screen tab index.
pub fn tab_index_from_vk(vk: u16) -> Option<usize> {
    match vk {
        0x31..=0x35 => Some((vk - 0x31) as usize), // '1'..='5'
        0x61..=0x65 => Some((vk - 0x61) as usize), // VK_NUMPAD1..=VK_NUMPAD5
        _ => None,
    }
}

/// Normalizes a Win32 caption by collapsing runs of whitespace (including `\r\n`) into
/// single spaces and converting to ASCII lowercase for resilient matching.
fn canonical_text(raw: &str) -> String {
    raw.replace('&', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Returns the `(vk, display_label)` shortcut for a visible button on PostalMate's Home
/// Screen (`TFormMainShip`), scoped to the active `TTabSheet` name (plus footer buttons).
pub fn home_button_shortcut(tab_name: &str, button_caption: &str) -> Option<(u16, &'static str)> {
    let tab = canonical_text(tab_name);
    let btn = canonical_text(button_caption);

    // Footer buttons visible across every Home Screen tab.
    if btn == "p.o.s." {
        return Some((0x4F, "Ctrl+O")); // 'O'
    }
    if btn == "help" {
        return Some((0x48, "Ctrl+H")); // 'H'
    }

    match tab.as_str() {
        "ship/mail" => {
            if btn.contains("parcel") {
                Some((0x50, "Ctrl+P")) // 'P'
            } else if btn.contains("drop-off") || btn.contains("drop off") {
                Some((0x44, "Ctrl+D")) // 'D'
            } else if btn.contains("quick postage") {
                Some((0x51, "Ctrl+Q")) // 'Q'
            } else if btn.contains("consolidate") {
                Some((0x43, "Ctrl+C")) // 'C'
            } else {
                None
            }
        }
        "pack/crate" => {
            if btn.contains("with shipment") {
                Some((0x57, "Ctrl+W")) // 'W'
            } else if btn.contains("no shipment") {
                Some((0x4E, "Ctrl+N")) // 'N'
            } else if btn.contains("retrieve") || btn.contains("estimate") {
                Some((0x52, "Ctrl+R")) // 'R'
            } else {
                None
            }
        }
        "quote" => {
            if btn == "shipment" {
                Some((0x53, "Ctrl+S")) // 'S'
            } else if btn.contains("no shipment") || btn.contains("pro pack") {
                Some((0x4E, "Ctrl+N")) // 'N'
            } else {
                None
            }
        }
        "receive/hold" => {
            if btn.contains("accept") {
                Some((0x41, "Ctrl+A")) // 'A'
            } else if btn.contains("release") {
                Some((0x52, "Ctrl+R")) // 'R'
            } else if btn.contains("view") || btn.contains("manage") {
                Some((0x56, "Ctrl+V")) // 'V'
            } else {
                None
            }
        }
        "other activities" => {
            if btn.contains("carrier pickup") {
                Some((0x43, "Ctrl+C")) // 'C'
            } else if btn.contains("find package") {
                Some((0x46, "Ctrl+F")) // 'F'
            } else if btn.contains("void shipment") {
                Some((0x56, "Ctrl+V")) // 'V'
            } else if btn.contains("time clock") {
                Some((0x54, "Ctrl+T")) // 'T'
            } else if btn.contains("last package") {
                Some((0x4C, "Ctrl+L")) // 'L'
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Computes the screen-space badge rect for a tab row inside `TListBox`.
pub fn tab_badge_rect(lb_rect: RECT, visible_row: usize, item_height: i32) -> RECT {
    let badge_w = 54;
    let badge_h = 22.min((item_height - 6).max(16));
    let row_top = lb_rect.top + (visible_row as i32) * item_height;
    let left = (lb_rect.right - badge_w - 10).max(lb_rect.left + 4);
    let top = row_top + (item_height - badge_h) / 2;
    RECT {
        left,
        top,
        right: left + badge_w,
        bottom: top + badge_h,
    }
}

/// Computes the screen-space badge rect centered near the bottom edge inside an action button
/// (directly beneath the button's icon and caption text, never overlapping neighboring rows).
pub fn button_badge_rect(btn_rect: RECT, label: &str) -> RECT {
    let btn_w = (btn_rect.right - btn_rect.left).max(40);
    let preferred_w = if label.len() > 6 { 78 } else { 58 };
    let badge_w = preferred_w.min(btn_w - 8);
    let badge_h = 22;
    let left = btn_rect.left + (btn_w - badge_w) / 2;
    let top = (btn_rect.bottom - badge_h - 5).max(btn_rect.top + 4);
    RECT {
        left,
        top,
        right: left + badge_w,
        bottom: top + badge_h,
    }
}

/// Builds action button shortcut badges for CashMate's POS Register (`Ctrl+M`, `Ctrl+S`, `Ctrl+Enter`).
pub fn build_cashmate_hint_badges(action_buttons: &[(&str, RECT)]) -> Vec<HintBadge> {
    action_buttons
        .iter()
        .map(|&(label, rect)| HintBadge {
            rect: button_badge_rect(rect, label),
            label: label.to_string(),
            style: HintBadgeStyle::Action,
        })
        .collect()
}

/// Computes the small, unintrusive `"Hold CTRL - See Keyboard Shortcuts"` hint rect at the
/// bottom of the Home Screen near where the green Update Available banner sits (never
/// overlapping the Settings button, Update Banner, shipping buttons, or bottom footer).
pub fn compute_passive_home_hint_rect(
    page_rect: RECT,
    is_page_control: bool,
    footer_top: i32,
    settings_btn_width: i32,
    update_banner_width: i32,
    update_banner_visible: bool,
) -> Option<RECT> {
    let avail_h = footer_top - page_rect.bottom;
    if avail_h < 34 || (update_banner_visible && avail_h < 90) {
        return None;
    }
    let tab_left = if is_page_control {
        page_rect.left + 4
    } else {
        page_rect.left
    };
    let banner_x = tab_left + 2 + settings_btn_width + 12;
    let max_slot_w = (page_rect.right - banner_x - 4).max(0);
    if max_slot_w < 170 {
        return None;
    }
    let slot_w = update_banner_width.min(max_slot_w);
    let w = PASSIVE_HOME_HINT_WIDTH.min(slot_w);
    let h = PASSIVE_HOME_HINT_HEIGHT;
    let left = banner_x + (slot_w - w) / 2;
    let top = (footer_top - h - 8).max(page_rect.bottom + 4);
    Some(RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    })
}

/// Builds the single subtle passive hint shown on the Home Screen while `Ctrl` is NOT held.
pub fn build_passive_home_hint_badge(rect: RECT) -> HintBadge {
    HintBadge {
        rect,
        label: PASSIVE_HOME_HINT_TEXT.to_string(),
        style: HintBadgeStyle::PassiveHint,
    }
}

/// Builds the full list of Home Screen shortcut badges for the active tab, tab list,
/// footer buttons, and optional Postal Pro Settings button.
pub fn build_home_hint_badges(
    tab_list: Option<(RECT, usize, Option<usize>, usize, i32)>,
    action_buttons: &[(&str, RECT)],
    settings_btn_rect: Option<RECT>,
    pos_btn_rect: Option<RECT>,
    help_btn_rect: Option<RECT>,
) -> Vec<HintBadge> {
    let mut badges = Vec::with_capacity(14);

    if let Some((lb_rect, count, cur_sel, top_index, item_height)) = tab_list {
        let lb_h = (lb_rect.bottom - lb_rect.top).max(0);
        let max_visible_rows = if item_height > 0 {
            (lb_h / item_height) as usize
        } else {
            0
        };
        for (idx, &label) in TAB_BADGE_LABELS.iter().enumerate() {
            if idx >= count || idx < top_index {
                continue;
            }
            let vis_row = idx - top_index;
            if vis_row >= max_visible_rows {
                continue;
            }
            badges.push(HintBadge {
                rect: tab_badge_rect(lb_rect, vis_row, item_height),
                label: label.to_string(),
                style: if cur_sel == Some(idx) {
                    HintBadgeStyle::ActiveTab
                } else {
                    HintBadgeStyle::Tab
                },
            });
        }
    }

    for &(label, rect) in action_buttons {
        badges.push(HintBadge {
            rect: button_badge_rect(rect, label),
            label: label.to_string(),
            style: HintBadgeStyle::Action,
        });
    }

    if let Some(rect) = settings_btn_rect {
        badges.push(HintBadge {
            rect: button_badge_rect(rect, POSTALPRO_SETTINGS_SHORTCUT_LABEL),
            label: POSTALPRO_SETTINGS_SHORTCUT_LABEL.to_string(),
            style: HintBadgeStyle::Action,
        });
    }

    if let Some(rect) = pos_btn_rect {
        badges.push(HintBadge {
            rect: button_badge_rect(rect, "Ctrl+O"),
            label: "Ctrl+O".to_string(),
            style: HintBadgeStyle::Action,
        });
    }

    if let Some(rect) = help_btn_rect {
        badges.push(HintBadge {
            rect: button_badge_rect(rect, "Ctrl+H"),
            label: "Ctrl+H".to_string(),
            style: HintBadgeStyle::Action,
        });
    }

    badges
}

fn union_badge_bounds(badges: &[HintBadge]) -> Option<RECT> {
    let first = badges.first()?;
    let mut left = first.rect.left;
    let mut top = first.rect.top;
    let mut right = first.rect.right;
    let mut bottom = first.rect.bottom;
    for b in &badges[1..] {
        left = left.min(b.rect.left);
        top = top.min(b.rect.top);
        right = right.max(b.rect.right);
        bottom = bottom.max(b.rect.bottom);
    }
    Some(RECT {
        left: left - 4,
        top: top - 4,
        right: right + 4,
        bottom: bottom + 4,
    })
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

struct HomeHintsRuntime {
    hwnd: HWND,
    visible: bool,
    bounds: RECT,
    badges: Vec<HintBadge>,
    font_badge: HFONT,
    font_passive: HFONT,
}

thread_local! {
    static HOME_HINTS_RT: RefCell<Option<HomeHintsRuntime>> = const { RefCell::new(None) };
}

pub fn hide_home_hints() {
    let to_hide = HOME_HINTS_RT.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return None;
        };
        let rt = borrow.as_mut()?;
        if rt.visible {
            rt.visible = false;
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

pub fn update_home_hints(badges: Vec<HintBadge>) {
    let Some(bounds) = union_badge_bounds(&badges) else {
        hide_home_hints();
        return;
    };

    enum Op {
        None,
        MoveAndShow(HWND, i32, i32, i32, i32),
        Repaint(HWND),
    }

    let op = HOME_HINTS_RT.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return Op::None;
        };
        let Some(rt) = borrow.as_mut() else {
            return Op::None;
        };
        let moved = rt.bounds.left != bounds.left
            || rt.bounds.top != bounds.top
            || rt.bounds.right != bounds.right
            || rt.bounds.bottom != bounds.bottom;
        let changed = rt.badges != badges;
        if moved {
            rt.bounds = bounds;
        }
        if changed {
            rt.badges = badges;
        }
        if !rt.visible || moved {
            rt.visible = true;
            Op::MoveAndShow(
                rt.hwnd,
                bounds.left,
                bounds.top,
                (bounds.right - bounds.left).max(1),
                (bounds.bottom - bounds.top).max(1),
            )
        } else if changed {
            Op::Repaint(rt.hwnd)
        } else {
            Op::None
        }
    });

    match op {
        Op::None => {}
        Op::MoveAndShow(hwnd, x, y, w, h) => unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(hwnd, None, false);
        },
        Op::Repaint(hwnd) => unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(hwnd, None, false);
        },
    }
}

pub struct HomeHintsWindow {
    hwnd: HWND,
}

impl HomeHintsWindow {
    pub fn create() -> Option<Self> {
        let class_name = to_wide_null("PostalProHomeHintsClass");
        let title = to_wide_null("Postal Pro Home Shortcuts");

        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(home_hints_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..zeroed()
            };
            let _ = RegisterClassExW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                hinst,
                None,
            )
            .ok()?;

            let _ =
                SetLayeredWindowAttributes(hwnd, COLORREF(TRANSPARENT_COLOR_KEY), 0, LWA_COLORKEY);

            let font_badge = create_ui_font(-12, FW_BOLD.0 as i32);
            let font_passive = create_ui_font(-11, FW_NORMAL.0 as i32);

            let rt = HomeHintsRuntime {
                hwnd,
                visible: false,
                bounds: RECT::default(),
                badges: Vec::new(),
                font_badge,
                font_passive,
            };

            HOME_HINTS_RT.with(|cell| {
                *cell.borrow_mut() = Some(rt);
            });

            Some(Self { hwnd })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for HomeHintsWindow {
    fn drop(&mut self) {
        let taken =
            HOME_HINTS_RT.with(|cell| cell.try_borrow_mut().ok().and_then(|mut b| b.take()));
        if let Some(rt) = taken {
            unsafe {
                let _ = DestroyWindow(rt.hwnd);
                let _ = DeleteObject(rt.font_badge);
                let _ = DeleteObject(rt.font_passive);
            }
        }
    }
}

fn create_ui_font(height: i32, weight: i32) -> HFONT {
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

unsafe extern "system" fn home_hints_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT),
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.0.is_null() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let w = (rc.right - rc.left).max(1);
                let h = (rc.bottom - rc.top).max(1);

                let mem_dc = CreateCompatibleDC(hdc);
                let bmp = CreateCompatibleBitmap(hdc, w, h);
                let old_bmp = SelectObject(mem_dc, bmp);

                HOME_HINTS_RT.with(|cell| {
                    if let Ok(borrow) = cell.try_borrow() {
                        if let Some(rt) = borrow.as_ref() {
                            paint_home_hints(mem_dc, w, h, rt);
                        }
                    }
                });

                let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(bmp);
                let _ = DeleteDC(mem_dc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_home_hints(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    w: i32,
    h: i32,
    rt: &HomeHintsRuntime,
) {
    // Fill entire canvas with the LWA_COLORKEY chroma key so only the keycap pills appear.
    let key_brush = CreateSolidBrush(COLORREF(TRANSPARENT_COLOR_KEY));
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    FillRect(hdc, &full, key_brush);
    let _ = DeleteObject(key_brush);

    SetBkMode(hdc, TRANSPARENT);
    let ox = rt.bounds.left;
    let oy = rt.bounds.top;

    for badge in &rt.badges {
        let (fill, border, text_color, font, radius) = match badge.style {
            HintBadgeStyle::ActiveTab => (
                rgb(21, 128, 61),   // emerald green active tab
                rgb(134, 239, 172), // crisp mint border
                rgb(255, 255, 255),
                rt.font_badge,
                7,
            ),
            HintBadgeStyle::Tab => (
                rgb(15, 37, 68),   // Postal Pro deep navy
                rgb(96, 165, 250), // crisp sky blue border
                rgb(255, 255, 255),
                rt.font_badge,
                7,
            ),
            HintBadgeStyle::Action => (
                rgb(15, 37, 68),    // Postal Pro deep navy
                rgb(147, 197, 253), // bright keycap rim
                rgb(255, 255, 255),
                rt.font_badge,
                7,
            ),
            HintBadgeStyle::PassiveHint => (
                rgb(244, 246, 249), // whisper-light neutral pill
                rgb(209, 217, 228), // soft border
                rgb(100, 116, 139), // muted slate text
                rt.font_passive,
                10,
            ),
        };

        let left = badge.rect.left - ox;
        let top = badge.rect.top - oy;
        let right = badge.rect.right - ox;
        let bottom = badge.rect.bottom - oy;

        let brush = CreateSolidBrush(COLORREF(fill));
        let pen = CreatePen(PS_SOLID, 1, COLORREF(border));
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, pen);
        let _ = RoundRect(hdc, left, top, right, bottom, radius, radius);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(brush);
        let _ = DeleteObject(pen);

        let old_font = SelectObject(hdc, font);
        SetTextColor(hdc, COLORREF(text_color));
        let mut text_rc = RECT {
            left: left + 2,
            top,
            right: right - 2,
            bottom,
        };
        let mut text_w = to_wide_null(&badge.label);
        let _ = DrawTextW(
            hdc,
            &mut text_w,
            &mut text_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_number_maps_top_row_and_numpad_1_through_5() {
        for i in 0..5 {
            assert_eq!(tab_index_from_vk(0x31 + i as u16), Some(i));
            assert_eq!(tab_index_from_vk(0x61 + i as u16), Some(i));
        }
        assert_eq!(tab_index_from_vk(0x30), None);
        assert_eq!(tab_index_from_vk(0x36), None);
        assert_eq!(tab_index_from_vk(0x66), None);
    }

    #[test]
    fn all_five_home_tabs_have_conflict_free_shortcuts() {
        type ButtonExpectation<'a> = (&'a str, u16, &'a str);
        type TabExpectation<'a> = (&'a str, &'a [ButtonExpectation<'a>]);
        let tabs: &[TabExpectation<'_>] = &[
            (
                "Ship/Mail",
                &[
                    ("Parcel or\r\ndocument", 0x50, "Ctrl+P"),
                    ("Drop-off with\r\ncarrier label", 0x44, "Ctrl+D"),
                    ("Quick Postage", 0x51, "Ctrl+Q"),
                    ("Consolidate\r\npackages", 0x43, "Ctrl+C"),
                ],
            ),
            (
                "Pack/Crate",
                &[
                    ("Pro Pack\r\nWith Shipment", 0x57, "Ctrl+W"),
                    ("Pro Pack \r\nNo Shipment", 0x4E, "Ctrl+N"),
                    ("Retrieve Pro\r\nPack Estimate", 0x52, "Ctrl+R"),
                ],
            ),
            (
                "Quote",
                &[
                    ("Shipment", 0x53, "Ctrl+S"),
                    ("Pro Pack \r\nNo Shipment", 0x4E, "Ctrl+N"),
                ],
            ),
            (
                "Receive/Hold",
                &[
                    ("Accept from Driver", 0x41, "Ctrl+A"),
                    ("Release\r\n to Customer", 0x52, "Ctrl+R"),
                    ("View/Manage", 0x56, "Ctrl+V"),
                ],
            ),
            (
                "Other Activities",
                &[
                    ("Carrier Pickup", 0x43, "Ctrl+C"),
                    ("Find Package", 0x46, "Ctrl+F"),
                    ("Void Shipment", 0x56, "Ctrl+V"),
                    ("Time Clock", 0x54, "Ctrl+T"),
                    ("Last Package\r\nLabel(s)", 0x4C, "Ctrl+L"),
                ],
            ),
        ];

        for &(tab, buttons) in tabs {
            let mut used_vks = std::collections::HashSet::new();
            // Reserve footer shortcuts on every tab to guarantee zero collision.
            used_vks.insert(home_button_shortcut(tab, "P.O.S.").unwrap().0);
            used_vks.insert(home_button_shortcut(tab, "Help").unwrap().0);
            if tab == "Other Activities" {
                used_vks.insert(VK_POSTALPRO_SETTINGS_SHORTCUT);
            }
            for &(caption, expected_vk, expected_label) in buttons {
                let (vk, label) = home_button_shortcut(tab, caption)
                    .unwrap_or_else(|| panic!("missing shortcut for ({tab}, {caption:?})"));
                assert_eq!(vk, expected_vk, "tab={tab} caption={caption:?}");
                assert_eq!(label, expected_label, "tab={tab} caption={caption:?}");
                assert!(
                    used_vks.insert(vk),
                    "duplicate VK 0x{vk:X} on tab {tab} ({caption:?})"
                );
            }
        }
    }

    #[test]
    fn build_home_hint_badges_positions_tabs_legend_and_buttons_cleanly() {
        let lb = RECT {
            left: 253,
            top: 451,
            right: 519,
            bottom: 731,
        };
        let parcel_btn = RECT {
            left: 550,
            top: 455,
            right: 840,
            bottom: 586,
        };
        let pos_btn = RECT {
            left: 162,
            top: 881,
            right: 355,
            bottom: 968,
        };
        let badges = build_home_hint_badges(
            Some((lb, 5, Some(0), 0, 56)),
            &[("Ctrl+P", parcel_btn)],
            None,
            Some(pos_btn),
            None,
        );
        // 5 tabs + 1 action + 1 footer POS = 7 badges
        assert_eq!(badges.len(), 7);
        assert_eq!(badges[0].label, "Ctrl+1");
        assert_eq!(badges[0].style, HintBadgeStyle::ActiveTab);
        assert_eq!(badges[1].label, "Ctrl+2");
        assert_eq!(badges[1].style, HintBadgeStyle::Tab);
        assert!(badges[0].rect.right < lb.right);
        // Action badge sits inside the bottom of the button so it never overlaps Row 2.
        assert!(badges[5].rect.bottom <= parcel_btn.bottom);
        assert!(badges[5].rect.top >= parcel_btn.top);
    }

    #[test]
    fn passive_home_hint_sits_quietly_below_update_banner_without_overlap() {
        let page_ctrl = RECT {
            left: 544,
            top: 448,
            right: 1447,
            bottom: 731,
        };
        let footer_top = 872;
        let rect = compute_passive_home_hint_rect(page_ctrl, true, footer_top, 289, 289, true)
            .expect("passive hint should fit");
        // Sits strictly to the right of Settings (839), below Update Banner (827), above Footer (872).
        assert!(rect.left >= 854);
        assert!(rect.right <= 854 + 289);
        assert!(rect.top > 827);
        assert!(rect.bottom < footer_top);

        let badge = build_passive_home_hint_badge(rect);
        assert_eq!(badge.label, "Hold CTRL - See Keyboard Shortcuts");
        assert_eq!(badge.style, HintBadgeStyle::PassiveHint);
    }

    #[test]
    fn cashmate_hint_badges_size_ctrl_enter_wider_than_single_key_pills() {
        let ship_rc = RECT {
            left: 947,
            top: 879,
            right: 1139,
            bottom: 966,
        };
        let total_rc = RECT {
            left: 1138,
            top: 879,
            right: 1330,
            bottom: 966,
        };
        let badges = build_cashmate_hint_badges(&[("Ctrl+S", ship_rc), ("Ctrl+Enter", total_rc)]);
        assert_eq!(badges.len(), 2);
        let ship_w = badges[0].rect.right - badges[0].rect.left;
        let total_w = badges[1].rect.right - badges[1].rect.left;
        assert_eq!(ship_w, 58);
        assert_eq!(total_w, 78);
        assert!(badges[1].rect.bottom <= total_rc.bottom);
    }

    #[test]
    fn home_hints_window_show_and_hide_does_not_panic() {
        let win = HomeHintsWindow::create().expect("HomeHintsWindow::create should succeed");
        let badge = HintBadge {
            rect: RECT {
                left: -32000,
                top: -32000,
                right: -31940,
                bottom: -31978,
            },
            label: "Ctrl+1".to_string(),
            style: HintBadgeStyle::ActiveTab,
        };
        update_home_hints(vec![badge]);
        hide_home_hints();
        assert!(!win.hwnd().0.is_null());
    }
}
