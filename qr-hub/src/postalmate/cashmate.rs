//! Pure Win32 bridge for **CashMate (`Cashmate.exe`)** — PostalMate's POS Register
//! (`TFormMainRegister`).
//!
//! Provides lightweight, timeout-safe discovery of the main POS register window and its
//! footer action buttons (`Ship`, `Mailbox`, `Total`) so Postal Pro can bind `Ctrl+S`,
//! `Ctrl+M`, and `Ctrl+Enter` (with hold-`Ctrl` shortcut badge preview) without interfering
//! with CashMate modal dialogs, tender screens, or text entry.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetParent, GetWindow, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
    IsWindow, IsWindowVisible, GW_CHILD, GW_HWNDNEXT,
};

use crate::postalmate::win32_util::{
    click_button_hwnd, enum_child_windows, enum_process_top_windows, find_pids_by_exe_name,
    get_class_name, get_window_rect, get_window_text_safe, has_blocking_modal_over, hwnd,
};

/// Keyboard shortcut actions supported on CashMate's main POS Register (`TFormMainRegister`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CashMateAction {
    Ship,
    Mailbox,
    Total,
}

impl CashMateAction {
    pub fn key_label(self) -> &'static str {
        match self {
            Self::Ship => "Ctrl+S",
            Self::Mailbox => "Ctrl+M",
            Self::Total => "Ctrl+Enter",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Ship => "Ship",
            Self::Mailbox => "Mailbox",
            Self::Total => "Total",
        }
    }
}

/// Maps a virtual-key code (with `Ctrl` held alone) to a CashMate POS Register action.
pub fn cashmate_action_from_vk(vk: u16) -> Option<CashMateAction> {
    match vk {
        0x53 => Some(CashMateAction::Ship),    // 'S'
        0x4D => Some(CashMateAction::Mailbox), // 'M'
        v if v == VK_RETURN.0 => Some(CashMateAction::Total),
        _ => None,
    }
}

/// Matches a normalized CashMate footer `TBitBtn` caption to its shortcut action.
pub fn match_cashmate_button_caption(raw: &str) -> Option<CashMateAction> {
    let clean = raw
        .replace('&', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    match clean.as_str() {
        "ship" => Some(CashMateAction::Ship),
        "mailbox" | "mailboxes" => Some(CashMateAction::Mailbox),
        "total" => Some(CashMateAction::Total),
        _ => None,
    }
}

/// Live snapshot of discovered CashMate (`Cashmate.exe`) POS Register controls.
#[derive(Debug, Clone, Default)]
pub struct CashMateControls {
    pub process_id: u32,
    pub register_window: isize,
    pub ship_button: isize,
    pub mailbox_button: isize,
    pub total_button: isize,
    /// `true` when `Total` is actually topmost over the overlapping `Save` button.
    pub total_is_topmost: bool,
}

impl CashMateControls {
    pub fn is_register_open(&self) -> bool {
        let h = hwnd(self.register_window);
        !h.0.is_null()
            && unsafe {
                IsWindow(h).as_bool() && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool()
            }
    }

    pub fn button_hwnd(&self, action: CashMateAction) -> isize {
        match action {
            CashMateAction::Ship => self.ship_button,
            CashMateAction::Mailbox => self.mailbox_button,
            CashMateAction::Total => {
                if self.total_is_topmost {
                    self.total_button
                } else {
                    0
                }
            }
        }
    }
}

pub struct CashMateBridge {
    pub current: CashMateControls,
}

impl CashMateBridge {
    pub fn new() -> Self {
        Self {
            current: CashMateControls::default(),
        }
    }

    pub fn reset(&mut self) {
        self.current = CashMateControls::default();
    }

    /// Discovers running `Cashmate.exe`, its `TFormMainRegister` window, and the
    /// `Ship`, `Mailbox`, and `Total` footer buttons.
    pub fn refresh(&mut self) -> CashMateControls {
        let pids = find_pids_by_exe_name("Cashmate.exe");
        if pids.is_empty() {
            if self.current.process_id != 0 {
                self.reset();
            }
            return self.current.clone();
        }

        let pid = select_active_cashmate_pid(&pids);
        if self.current.process_id != 0 && self.current.process_id != pid {
            self.reset();
        }

        let mut c = CashMateControls {
            process_id: pid,
            ..Default::default()
        };

        for h in enum_process_top_windows(pid, true) {
            if unsafe { IsHungAppWindow(h).as_bool() } {
                continue;
            }
            if get_class_name(h) == "TFormMainRegister" {
                c.register_window = h.0 as isize;
                break;
            }
        }

        if c.register_window != 0 {
            populate_register_buttons(&mut c);
        }

        self.current = c.clone();
        c
    }

    pub fn is_cashmate_foreground(&self, overlay_hwnds: &[HWND]) -> bool {
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() || self.current.process_id == 0 {
            return false;
        }
        if overlay_hwnds.iter().any(|&h| !h.0.is_null() && fg == h) {
            return false;
        }
        let mut fg_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        }
        fg_pid == self.current.process_id
    }

    pub fn has_open_modal_over_register(&self) -> bool {
        self.current.is_register_open()
            && has_blocking_modal_over(
                self.current.process_id,
                self.current.register_window,
                &[],
                is_ignored_cashmate_aux_class,
            )
    }

    /// Clicks the footer `TBitBtn` for `action` via `BM_CLICK` (without moving the cursor).
    pub fn trigger_action(&self, action: CashMateAction) -> bool {
        if !self.current.is_register_open() || self.has_open_modal_over_register() {
            return false;
        }
        let btn_raw = self.current.button_hwnd(action);
        btn_raw != 0 && click_button_hwnd(hwnd(btn_raw))
    }

    /// Returns `(key_label, screen_rect)` pairs for all currently active, clickable CashMate
    /// shortcut buttons so the hold-`Ctrl` hint overlay can draw badges directly on them.
    pub fn visible_shortcut_button_rects(&self) -> Vec<(&'static str, RECT)> {
        let mut out = Vec::with_capacity(3);
        for action in [
            CashMateAction::Mailbox,
            CashMateAction::Ship,
            CashMateAction::Total,
        ] {
            let raw = self.current.button_hwnd(action);
            if raw == 0 {
                continue;
            }
            let btn = hwnd(raw);
            if unsafe {
                IsWindow(btn).as_bool()
                    && IsWindowVisible(btn).as_bool()
                    && IsWindowEnabled(btn).as_bool()
            } {
                if let Some(rect) = get_window_rect(btn) {
                    out.push((action.key_label(), rect));
                }
            }
        }
        out
    }
}

fn populate_register_buttons(c: &mut CashMateControls) {
    let mut save_button: isize = 0;

    for h in enum_child_windows(hwnd(c.register_window)) {
        if unsafe { !IsWindowVisible(h).as_bool() } {
            continue;
        }
        if get_class_name(h) != "TBitBtn" {
            continue;
        }
        let caption = get_window_text_safe(h);
        if let Some(action) = match_cashmate_button_caption(&caption) {
            match action {
                CashMateAction::Ship if c.ship_button == 0 => c.ship_button = h.0 as isize,
                CashMateAction::Mailbox if c.mailbox_button == 0 => c.mailbox_button = h.0 as isize,
                CashMateAction::Total if c.total_button == 0 => c.total_button = h.0 as isize,
                _ => {}
            }
        } else if caption.trim().eq_ignore_ascii_case("save") && save_button == 0 {
            save_button = h.0 as isize;
        }
    }

    c.total_is_topmost = if c.total_button == 0 {
        false
    } else if save_button == 0 {
        true
    } else {
        is_sibling_above(hwnd(c.total_button), hwnd(save_button))
    };
}

/// Returns `true` when `first` appears ahead of `second` in their shared parent's Win32
/// child Z-order (meaning `first` is painted on top of `second`).
fn is_sibling_above(first: HWND, second: HWND) -> bool {
    let Ok(parent) = (unsafe { GetParent(first) }) else {
        return true;
    };
    if parent.0.is_null() {
        return true;
    }
    let mut cur = unsafe { GetWindow(parent, GW_CHILD) }.unwrap_or_default();
    while !cur.0.is_null() {
        if cur == first {
            return true;
        }
        if cur == second {
            return false;
        }
        cur = unsafe { GetWindow(cur, GW_HWNDNEXT) }.unwrap_or_default();
    }
    true
}

fn is_ignored_cashmate_aux_class(cls: &str) -> bool {
    matches!(
        cls,
        "TApplication"
            | "TPUtilWindow"
            | "TFormEvents"
            | "THintWindow"
            | "tooltips_class32"
            | "SysShadow"
            | "IME"
            | "MSCTFIME UI"
            | "GDI+ Hook Window Class"
            | "Chrome_WidgetWin_0"
            | "Chrome_SystemMessageWindow"
            | "Base_PowerMessageWindow"
    )
}

fn select_active_cashmate_pid(pids: &[u32]) -> u32 {
    if pids.len() == 1 {
        return pids[0];
    }
    for &pid in pids {
        for h in enum_process_top_windows(pid, true) {
            if get_class_name(h) == "TFormMainRegister" {
                return pid;
            }
        }
    }
    pids[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cashmate_vk_mapping_matches_ship_mailbox_and_total() {
        assert_eq!(cashmate_action_from_vk(0x53), Some(CashMateAction::Ship));
        assert_eq!(cashmate_action_from_vk(0x4D), Some(CashMateAction::Mailbox));
        assert_eq!(
            cashmate_action_from_vk(VK_RETURN.0),
            Some(CashMateAction::Total)
        );
        assert_eq!(cashmate_action_from_vk(0x41), None);
        assert_eq!(CashMateAction::Ship.key_label(), "Ctrl+S");
        assert_eq!(CashMateAction::Mailbox.key_label(), "Ctrl+M");
        assert_eq!(CashMateAction::Total.key_label(), "Ctrl+Enter");
    }

    #[test]
    fn cashmate_button_caption_matching_is_exact_and_case_insensitive() {
        assert_eq!(
            match_cashmate_button_caption("Ship"),
            Some(CashMateAction::Ship)
        );
        assert_eq!(
            match_cashmate_button_caption("&Ship"),
            Some(CashMateAction::Ship)
        );
        assert_eq!(
            match_cashmate_button_caption("Mailbox"),
            Some(CashMateAction::Mailbox)
        );
        assert_eq!(
            match_cashmate_button_caption("Mailboxes"),
            Some(CashMateAction::Mailbox)
        );
        assert_eq!(
            match_cashmate_button_caption("Total"),
            Some(CashMateAction::Total)
        );
        assert_eq!(match_cashmate_button_caption("Save"), None);
        assert_eq!(match_cashmate_button_caption("Help"), None);
    }

    #[test]
    fn total_button_respects_topmost_flag_over_save() {
        let mut c = CashMateControls {
            total_button: 0x100,
            total_is_topmost: true,
            ..Default::default()
        };
        assert_eq!(c.button_hwnd(CashMateAction::Total), 0x100);
        c.total_is_topmost = false;
        assert_eq!(c.button_hwnd(CashMateAction::Total), 0);
    }
}
