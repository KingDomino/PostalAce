//! Pure Win32 PostalMate (`PM_Win.exe`) bridge: resilient multi-PID discovery,
//! timeout-safe cross-process window inspection, direct tracking/RMA injection,
//! zero-cursor-first carrier dropdown & auto-UPS switching, verified dialog dismissal,
//! and verified `TFormPMReceiptPrintConfirm` (`Receipt Options`) auto-skip.

use std::collections::HashSet;
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, ScreenToClient, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Descendants};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, IsWindowEnabled, SetFocus, ToUnicodeEx,
    VK_CAPITAL, VK_DOWN, VK_NUMLOCK, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetDlgCtrlID, GetForegroundWindow,
    GetGUIThreadInfo, GetMenu, GetParent, GetWindowLongW, GetWindowThreadProcessId,
    IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, PostMessageW, SendMessageTimeoutW,
    SetForegroundWindow, SetWindowLongW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    GUITHREADINFO, GWL_EXSTYLE, SMTO_ABORTIFHUNG, SMTO_BLOCK, SPI_GETWORKAREA, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_COMMAND, WM_SETTEXT, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

use crate::config::PostalMateConfig;
use crate::postalmate::should_auto_intercept_in_postalmate;
use crate::postalmate::win32_util::{
    click_button_hwnd, client_click_hwnd, enum_child_windows, enum_process_top_windows,
    find_pids_by_exe_name, get_class_name, get_client_rect, get_window_rect, get_window_text_local,
    get_window_text_safe, has_blocking_modal_over, hwnd, is_checkbox_checked_safe,
    is_pid_foreground, normalize_caption, send_msg_timeout, send_tagged_alt_down, send_tagged_key,
    verified_hardware_click, ComGuard,
};
use crate::wide::to_wide_null;

const EM_SETSEL: u32 = 0x00B1;
const WM_CLEAR: u32 = 0x0303;
const EN_CHANGE: usize = 0x0300;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;
const LB_GETCOUNT: u32 = 0x018B;
const LB_GETTOPINDEX: u32 = 0x018E;
const LB_GETITEMHEIGHT: u32 = 0x01A1;
const LBN_SELCHANGE: usize = 1;

/// Snapshot of PostalMate's Home Screen left sidebar `TListBox` tab selector.
#[derive(Debug, Clone, Copy)]
pub struct HomeTabListInfo {
    pub hwnd: isize,
    pub rect: RECT,
    pub count: usize,
    pub cur_sel: Option<usize>,
    pub top_index: usize,
    pub item_height: i32,
}

#[derive(Debug, Clone, Default)]
pub struct DropOffControls {
    pub process_id: u32,
    pub dropoff_window: isize,
    pub main_ship_window: isize,
    pub is_main_ship_visible: bool,
    pub main_tab_listbox: isize,
    pub main_page_control: isize,
    pub main_active_tab_sheet: isize,
    pub main_active_tab_name: String,
    pub main_tab_buttons: Vec<(String, isize)>,
    pub main_other_activities_tab: isize,
    pub main_ship_footer_panel: isize,
    pub main_pos_button: isize,
    pub main_help_button: isize,
    pub active_ship_window: isize,
    pub active_ship_footer_panel: isize,
    pub active_ship_footer_left_btn_x: i32,
    pub active_ship_header_panel: isize,
    pub ship_to_window: isize,
    pub tracking_edit: isize,
    pub ok_button: isize,
    pub qr_button: isize,
    pub grid: isize,
    pub delete_button: isize,
    pub no_receipts_checkbox: isize,
    pub record_button: isize,
    pub close_button: isize,
    pub footer_panel: isize,
    pub main_dropoff_button: isize,
}

impl DropOffControls {
    pub fn is_dropoff_open(&self) -> bool {
        let h = hwnd(self.dropoff_window);
        !h.0.is_null() && unsafe { IsWindow(h).as_bool() && IsWindowVisible(h).as_bool() }
    }

    pub fn is_shipping_screen_open(&self) -> bool {
        let h = hwnd(self.active_ship_window);
        !h.0.is_null() && unsafe { IsWindow(h).as_bool() && IsWindowVisible(h).as_bool() }
    }

    pub fn is_record_enabled(&self) -> bool {
        let h = hwnd(self.record_button);
        !h.0.is_null() && unsafe { IsWindow(h).as_bool() && IsWindowEnabled(h).as_bool() }
    }

    pub fn is_delete_enabled(&self) -> bool {
        let h = hwnd(self.delete_button);
        !h.0.is_null() && unsafe { IsWindow(h).as_bool() && IsWindowEnabled(h).as_bool() }
    }

    pub fn is_no_receipts_checked(&self) -> bool {
        is_checkbox_checked_safe(hwnd(self.no_receipts_checkbox))
    }
}

pub struct PostalMateBridge {
    pub current: DropOffControls,
    dismissed_dialogs: HashSet<isize>,
    allow_email_popup_until: Option<Instant>,
    recent_dropoff_until: Option<Instant>,
    ship_to_form_hwnd: isize,
    ship_to_entered_at: Option<Instant>,
    ship_to_checked_for_visit: bool,
    dropdown_busy: Arc<AtomicBool>,
    home_tab_gen: Arc<AtomicU64>,
}

impl PostalMateBridge {
    pub fn new() -> Self {
        Self {
            current: DropOffControls::default(),
            dismissed_dialogs: HashSet::new(),
            allow_email_popup_until: None,
            recent_dropoff_until: None,
            ship_to_form_hwnd: 0,
            ship_to_entered_at: None,
            ship_to_checked_for_visit: false,
            dropdown_busy: Arc::new(AtomicBool::new(false)),
            home_tab_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Clears all cached window handles and per-session dialog state when PostalMate
    /// closes or restarts with a new PID.
    pub fn reset_for_restart(&mut self) {
        self.current = DropOffControls::default();
        self.dismissed_dialogs.clear();
        self.allow_email_popup_until = None;
        self.recent_dropoff_until = None;
        self.ship_to_form_hwnd = 0;
        self.ship_to_entered_at = None;
        self.ship_to_checked_for_visit = false;
    }

    pub fn refresh(&mut self) -> DropOffControls {
        let pids = find_pids_by_exe_name("PM_Win.exe");
        if pids.is_empty() {
            if self.current.process_id != 0 {
                self.reset_for_restart();
            }
            return self.current.clone();
        }

        let pid = select_active_postalmate_pid(&pids);
        if self.current.process_id != 0 && self.current.process_id != pid {
            self.reset_for_restart();
        }

        let mut c = DropOffControls {
            process_id: pid,
            ..Default::default()
        };

        for h in enum_process_top_windows(pid, false) {
            if unsafe { IsHungAppWindow(h).as_bool() } {
                continue;
            }
            let cls = get_class_name(h);
            let visible = unsafe { IsWindowVisible(h).as_bool() };
            if cls == "TFormDropOff" && visible {
                c.dropoff_window = h.0 as isize;
            } else if cls == "TFormMainShip" {
                c.main_ship_window = h.0 as isize;
                c.is_main_ship_visible = visible;
            } else {
                if cls == "TFormShipToFindMain" && visible {
                    c.ship_to_window = h.0 as isize;
                }
                if c.active_ship_window == 0
                    && visible
                    && cls.starts_with("TForm")
                    && !is_ignored_auxiliary_class(&cls)
                    && unsafe { !GetMenu(h).0.is_null() }
                {
                    c.active_ship_window = h.0 as isize;
                }
            }
        }

        if c.dropoff_window != 0 {
            self.recent_dropoff_until = Some(Instant::now() + Duration::from_secs(10));
            populate_dropoff_children(&mut c);
            if c.dropoff_window == self.current.dropoff_window {
                preserve_live_dropoff_children(&mut c, &self.current);
            }
        }

        if c.main_ship_window != 0 && c.is_main_ship_visible && c.dropoff_window == 0 {
            populate_main_ship_children(&mut c);
        }

        if c.dropoff_window == 0 && !c.is_main_ship_visible && c.active_ship_window != 0 {
            populate_active_ship_chrome(&mut c);
        }

        // Retain dismissed dialogs only while STILL visible — Delphi reuses form HWNDs
        // (hiding instead of destroying), so clearing once hidden keeps auto-skip working
        // across every transaction in the same session.
        self.dismissed_dialogs.retain(|&raw| {
            let h = hwnd(raw);
            unsafe { IsWindow(h).as_bool() && IsWindowVisible(h).as_bool() }
        });
        self.current = c.clone();
        c
    }

    pub fn is_postalmate_foreground(&self, overlay_hwnds: &[HWND]) -> bool {
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return false;
        }
        if overlay_hwnds.iter().any(|&h| !h.0.is_null() && fg == h) {
            return true;
        }
        is_pid_foreground(self.current.process_id)
    }

    pub fn has_open_modal_over_main_ship(&self) -> bool {
        self.current.is_main_ship_visible
            && has_blocking_modal_over(
                self.current.process_id,
                self.current.main_ship_window,
                &[],
                is_ignored_auxiliary_class,
            )
    }

    pub fn has_open_modal_over_dropoff(&self) -> bool {
        self.current.is_dropoff_open()
            && has_blocking_modal_over(
                self.current.process_id,
                self.current.dropoff_window,
                &[
                    self.current.main_ship_window,
                    self.current.active_ship_window,
                ],
                is_ignored_auxiliary_class,
            )
    }

    pub fn has_open_modal_over_shipping_screen(&self) -> bool {
        self.current.is_shipping_screen_open()
            && has_blocking_modal_over(
                self.current.process_id,
                self.current.active_ship_window,
                &[self.current.main_ship_window],
                is_ignored_auxiliary_class,
            )
    }

    /// Returns `true` if PostalMate's Drop-Off `TrackingEdit` currently has keyboard focus.
    pub fn is_tracking_edit_focused(&self) -> bool {
        if !self.current.is_dropoff_open() || self.current.tracking_edit == 0 {
            return false;
        }
        let drop_hwnd = hwnd(self.current.dropoff_window);
        if unsafe { !IsWindowEnabled(drop_hwnd).as_bool() } {
            return false;
        }
        get_focused_child_in_window(drop_hwnd).0 as isize == self.current.tracking_edit
    }

    /// Asynchronously clears PostalMate's `TrackingEdit` (safe to call from `WH_KEYBOARD_LL`).
    pub fn clear_tracking_edit_async(&self) {
        if self.current.tracking_edit == 0 {
            return;
        }
        let edit = hwnd(self.current.tracking_edit);
        unsafe {
            let _ = PostMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
            let _ = PostMessageW(edit, WM_CLEAR, WPARAM(0), LPARAM(0));
        }
    }

    /// Checks if PostalMate's `TrackingEdit` currently has keyboard focus and contains an
    /// unambiguous return QR code (`AFNLFBF|`, `AFNLF|`, `HR|`, `UNPK-`). If so, clears
    /// `TrackingEdit` asynchronously and returns the raw scanned payload.
    pub fn try_intercept_tracking_enter(&self) -> Option<String> {
        if !self.is_tracking_edit_focused() {
            return None;
        }
        let edit_hwnd = hwnd(self.current.tracking_edit);
        let text = get_window_text_safe(edit_hwnd);
        if !should_auto_intercept_in_postalmate(&text) {
            return None;
        }
        // Clear asynchronously so hook threads never stall on cross-process WM_SETTEXT.
        self.clear_tracking_edit_async();
        Some(text)
    }

    /// Prepares Drop-Off controls for injection (opening Drop-Off from Home if needed).
    pub fn prepare_dropoff_for_inject(&mut self) -> Result<DropOffControls, String> {
        let mut c = self.refresh();
        if c.process_id == 0 {
            return Err("PostalMate is not running".to_string());
        }

        if !c.is_dropoff_open() && self.open_dropoff() {
            for _ in 0..24 {
                thread::sleep(Duration::from_millis(50));
                c = self.refresh();
                if c.is_dropoff_open() && c.tracking_edit != 0 && c.ok_button != 0 {
                    break;
                }
            }
        }

        if !c.is_dropoff_open() || c.tracking_edit == 0 || c.ok_button == 0 {
            return Err("PostalMate Drop-Off screen is not open".to_string());
        }
        if unsafe { !IsWindowEnabled(hwnd(c.dropoff_window)).as_bool() } {
            return Err("PostalMate has a modal dialog open".to_string());
        }
        Ok(c)
    }

    pub fn trigger_record(&mut self, request_email_popup: bool) -> Option<String> {
        let c = self.refresh();
        if !c.is_dropoff_open() {
            return None;
        }
        if !c.is_record_enabled() {
            return Some("Scan a package first".to_string());
        }
        if request_email_popup {
            self.allow_email_popup_until = Some(Instant::now() + Duration::from_secs(15));
        } else {
            self.allow_email_popup_until = None;
        }
        click_button_hwnd(hwnd(c.record_button));
        Some(if request_email_popup {
            "Recording (Email prompt shown)...".to_string()
        } else if c.is_no_receipts_checked() {
            "Recording (No receipt)...".to_string()
        } else {
            "Recording & printing...".to_string()
        })
    }

    pub fn trigger_pm_qr(&mut self) -> Option<String> {
        let c = self.refresh();
        if !c.is_dropoff_open() || c.qr_button == 0 {
            return None;
        }
        if !click_button_hwnd(hwnd(c.qr_button)) {
            return Some("PM QR button disabled".to_string());
        }
        Some("Opening PostalMate QR menu...".to_string())
    }

    pub fn toggle_no_receipts(&mut self) -> Option<String> {
        let c = self.refresh();
        if !c.is_dropoff_open() || c.no_receipts_checkbox == 0 {
            return None;
        }
        let was_checked = c.is_no_receipts_checked();
        click_button_hwnd(hwnd(c.no_receipts_checkbox));
        restore_dropoff_edit_focus_async(c.dropoff_window, c.tracking_edit, 60);
        Some(if was_checked {
            "Receipt mode: PRINT".to_string()
        } else {
            "Receipt mode: NO RECEIPT".to_string()
        })
    }

    pub fn trigger_delete(&mut self) -> Option<String> {
        let c = self.refresh();
        if !c.is_dropoff_open() || !c.is_delete_enabled() {
            return Some("No item selected to delete".to_string());
        }
        click_button_hwnd(hwnd(c.delete_button));
        restore_dropoff_edit_focus_async(c.dropoff_window, c.tracking_edit, 120);
        Some("Deleted selected item".to_string())
    }

    pub fn trigger_close(&mut self) -> Option<String> {
        let c = self.refresh();
        if !c.is_dropoff_open() || c.close_button == 0 || self.has_open_modal_over_dropoff() {
            return None;
        }
        click_button_hwnd(hwnd(c.close_button));
        Some("Closing Drop-Off...".to_string())
    }

    pub fn focus_tracking_input(&self) -> Option<String> {
        if !self.current.is_dropoff_open() || self.current.tracking_edit == 0 {
            return None;
        }
        let drop = hwnd(self.current.dropoff_window);
        let edit = hwnd(self.current.tracking_edit);
        if unsafe { !IsWindowEnabled(drop).as_bool() } {
            return None;
        }
        focus_control(drop, edit);
        let _ = unsafe { PostMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1)) };
        Some("Scan box focused".to_string())
    }

    /// Opens PostalMate's Drop-Off screen strictly from the visible main shipping screen
    /// (`TFormMainShip`) when no shipment is in progress — never mid-shipment.
    pub fn open_dropoff(&mut self) -> bool {
        let c = self.refresh();
        if c.is_dropoff_open() {
            let _ = self.focus_tracking_input();
            return true;
        }

        if !can_open_dropoff_from_home(
            false,
            c.is_main_ship_visible,
            c.main_ship_window,
            c.is_shipping_screen_open(),
            self.has_open_modal_over_main_ship(),
        ) {
            return false;
        }

        let main = hwnd(c.main_ship_window);
        if unsafe { !IsWindowEnabled(main).as_bool() } {
            return false;
        }
        if c.main_dropoff_button != 0 && click_button_hwnd(hwnd(c.main_dropoff_button)) {
            focus_dropoff_when_ready_async(c.process_id);
            return true;
        }
        false
    }

    /// Reads the live geometry and selection state of PostalMate Home Screen's left
    /// sidebar `TListBox` (timeout-safe).
    pub fn get_home_tab_list_info(&self) -> Option<HomeTabListInfo> {
        if !self.current.is_main_ship_visible
            || self.current.is_dropoff_open()
            || self.current.main_tab_listbox == 0
        {
            return None;
        }
        let lb = hwnd(self.current.main_tab_listbox);
        if unsafe { !IsWindow(lb).as_bool() || !IsWindowVisible(lb).as_bool() } {
            return None;
        }
        let rect = get_window_rect(lb)?;
        let count_raw = send_msg_timeout(lb, LB_GETCOUNT, WPARAM(0), LPARAM(0))? as isize;
        if count_raw <= 0 {
            return None;
        }
        let cur_raw =
            send_msg_timeout(lb, LB_GETCURSEL, WPARAM(0), LPARAM(0)).unwrap_or(usize::MAX) as isize;
        let top_raw =
            send_msg_timeout(lb, LB_GETTOPINDEX, WPARAM(0), LPARAM(0)).unwrap_or(0) as isize;
        let item_h_raw =
            send_msg_timeout(lb, LB_GETITEMHEIGHT, WPARAM(0), LPARAM(0)).unwrap_or(56) as isize;
        let count = (count_raw as usize).min(16);
        let item_height = (item_h_raw as i32).clamp(24, 120);
        Some(HomeTabListInfo {
            hwnd: self.current.main_tab_listbox,
            rect,
            count,
            cur_sel: (cur_raw >= 0 && (cur_raw as usize) < count).then_some(cur_raw as usize),
            top_index: top_raw.max(0) as usize,
            item_height,
        })
    }

    /// Switches PostalMate's Home Screen tab (`0 = Ship/Mail` .. `4 = Other Activities`)
    /// off the keyboard hook thread without moving the user's mouse cursor.
    pub fn select_home_tab(&self, tab_index: usize) -> bool {
        let Some(info) = self.get_home_tab_list_info() else {
            return false;
        };
        if tab_index >= info.count {
            return false;
        }
        if info.cur_sel == Some(tab_index) {
            return true;
        }

        let pm_pid = self.current.process_id;
        let lb_raw = info.hwnd;
        let prev_sheet = self.current.main_active_tab_sheet;
        let top_index = info.top_index;
        let item_height = info.item_height;
        let width = (info.rect.right - info.rect.left).max(40);
        let gen = self.home_tab_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let gen_ref = Arc::clone(&self.home_tab_gen);

        thread::spawn(move || {
            let lb = hwnd(lb_raw);
            if unsafe { !IsWindow(lb).as_bool() || !IsWindowEnabled(lb).as_bool() } {
                return;
            }
            // Primary: LB_SETCURSEL + WM_COMMAND(LBN_SELCHANGE) triggers Delphi's OnClick
            // directly without touching mouse capture or VK_CONTROL.
            let _ = send_msg_timeout(lb, LB_SETCURSEL, WPARAM(tab_index), LPARAM(0));
            if let Ok(parent) = unsafe { GetParent(lb) } {
                if !parent.0.is_null() {
                    let ctrl_id = (unsafe { GetDlgCtrlID(lb) } as usize) & 0xFFFF;
                    let wp = WPARAM((LBN_SELCHANGE << 16) | ctrl_id);
                    let _ = unsafe { PostMessageW(parent, WM_COMMAND, wp, LPARAM(lb.0 as isize)) };
                }
            }

            // Wait briefly for the previous TTabSheet to hide (confirming the switch).
            for _ in 0..5 {
                thread::sleep(Duration::from_millis(12));
                if gen_ref.load(Ordering::SeqCst) != gen {
                    return;
                }
                if prev_sheet == 0 || unsafe { !IsWindowVisible(hwnd(prev_sheet)).as_bool() } {
                    return;
                }
            }

            // Fallback (only if still latest switch, PostalMate still foreground, and tab didn't move):
            if gen_ref.load(Ordering::SeqCst) == gen
                && is_pid_foreground(pm_pid)
                && tab_index >= top_index
            {
                let rel_y = ((tab_index - top_index) as i32) * item_height + item_height / 2;
                let rel_x = (width / 2).clamp(10, width - 10);
                let _ = client_click_hwnd(lb, rel_x, rel_y, 120);
            }
        });
        true
    }

    /// Clicks a visible, enabled Home Screen `TBitBtn` via `BM_CLICK` (never steals cursor).
    pub fn click_home_button(&self, btn_raw: isize, is_dropoff: bool) -> bool {
        if btn_raw == 0 || !self.current.is_main_ship_visible || self.current.is_dropoff_open() {
            return false;
        }
        if !click_button_hwnd(hwnd(btn_raw)) {
            return false;
        }
        if is_dropoff {
            focus_dropoff_when_ready_async(self.current.process_id);
        }
        true
    }

    /// Keyboard / HUD (`F4` or "Carrier ▾") carrier dropdown opener for the active row in
    /// `TDBGrid`, sharing the exact same cursor-safe, occlusion-checked state machine as auto-UPS.
    pub fn trigger_carrier_dropdown(&self, cfg: &PostalMateConfig) -> Option<String> {
        if !self.current.is_dropoff_open() || self.current.grid == 0 {
            return None;
        }
        if !self.current.is_record_enabled() {
            return Some("Scan a package first to pick carrier".to_string());
        }
        if self.dropdown_busy.swap(true, Ordering::SeqCst) {
            return None;
        }

        let busy = Arc::clone(&self.dropdown_busy);
        let pid = self.current.process_id;
        let drop_raw = self.current.dropoff_window;
        let grid_raw = self.current.grid;
        let start_ratio = cfg.carrier_col_start;
        let end_ratio = cfg.carrier_col_end;

        thread::spawn(move || {
            let _guard = BusyReset(busy);
            let _ = open_carrier_dropdown(
                pid,
                hwnd(drop_raw),
                hwnd(grid_raw),
                start_ratio,
                end_ratio,
                false,
            );
        });

        Some("Carrier dropdown opened".to_string())
    }

    /// Watches for PostalMate's `TFormPMReceiptPrintConfirm` ("Receipt Options") dialog
    /// and unchecks `Emailed`, verifies `Printed == true && Emailed == false`, then clicks `OK`.
    pub fn check_and_handle_receipt_options(&mut self, cfg: &PostalMateConfig) -> Option<String> {
        if !cfg.auto_skip_email_receipt || self.current.process_id == 0 {
            return None;
        }
        let recently_in_dropoff = self.current.is_dropoff_open()
            || self
                .recent_dropoff_until
                .is_some_and(|until| Instant::now() < until);
        if !recently_in_dropoff {
            return None;
        }
        if self
            .allow_email_popup_until
            .is_some_and(|until| Instant::now() < until)
        {
            return None;
        }

        let pm_pid = self.current.process_id;
        for h in enum_process_top_windows(pm_pid, true) {
            let raw = h.0 as isize;
            if self.dismissed_dialogs.contains(&raw) {
                continue;
            }
            if get_class_name(h) == "TFormPMReceiptPrintConfirm" {
                self.dismissed_dialogs.insert(raw);
                thread::spawn(move || handle_receipt_options_dialog(pm_pid, raw));
                return Some("Receipt Options skipped -> Printing".to_string());
            }
        }
        None
    }

    /// Watches for PostalMate's two non-1Z UPS upload warnings over Drop-Off:
    /// 1. `TFormOnlineError` (`"Online Transaction Incomplete"`) -> clicks `OK` while Drop-Off is open.
    /// 2. `#32770` `"Error"` TaskDialog (`"UPS Access Point™ upload failed..."`) -> verifies
    ///    exact text via UI Automation before clicking `OK`.
    pub fn check_and_handle_ups_ap_error(
        &mut self,
        cfg: &PostalMateConfig,
        restore_qr_hub_hwnd: HWND,
    ) -> Option<String> {
        if !cfg.auto_dismiss_ups_ap_error || self.current.process_id == 0 {
            return None;
        }
        let dropoff_open = self.current.is_dropoff_open();
        let recently_in_dropoff = dropoff_open
            || self
                .recent_dropoff_until
                .is_some_and(|until| Instant::now() < until);
        if !recently_in_dropoff {
            return None;
        }

        let drop_raw = self.current.dropoff_window;
        let restore_raw = restore_qr_hub_hwnd.0 as isize;

        for h in enum_process_top_windows(self.current.process_id, true) {
            let raw = h.0 as isize;
            if self.dismissed_dialogs.contains(&raw) {
                continue;
            }
            if unsafe { !IsWindowEnabled(h).as_bool() } {
                continue;
            }
            let cls = get_class_name(h);

            if dropoff_open && cls == "TFormOnlineError" {
                let ok_btn = enum_child_windows(h).into_iter().find(|&child| {
                    if unsafe { !IsWindowVisible(child).as_bool() } {
                        return false;
                    }
                    let c_cls = get_class_name(child);
                    (c_cls == "TBitBtn" || c_cls == "TButton")
                        && normalize_caption(&get_window_text_safe(child))
                            .eq_ignore_ascii_case("OK")
                });
                if let Some(ok_btn) = ok_btn {
                    self.dismissed_dialogs.insert(raw);
                    let ok_raw = ok_btn.0 as isize;
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(30));
                        if click_task_dialog_button(hwnd(raw), hwnd(ok_raw)) {
                            restore_qr_hub_if_clear(drop_raw, restore_raw);
                        }
                    });
                    return Some("Dismissed Online Transaction Incomplete dialog".to_string());
                }
                continue;
            }

            if cls != "#32770" {
                continue;
            }
            if !normalize_caption(&get_window_text_safe(h)).eq_ignore_ascii_case("Error") {
                continue;
            }

            let mut has_direct_ui = false;
            let mut ok_btn = HWND(std::ptr::null_mut());
            let mut other_btn = false;

            for child in enum_child_windows(h) {
                if unsafe { !IsWindowVisible(child).as_bool() } {
                    continue;
                }
                let c_cls = get_class_name(child);
                if c_cls == "DirectUIHWND" {
                    has_direct_ui = true;
                } else if c_cls == "Button" {
                    if normalize_caption(&get_window_text_safe(child)).eq_ignore_ascii_case("OK") {
                        ok_btn = child;
                    } else {
                        other_btn = true;
                    }
                }
            }

            if has_direct_ui && !ok_btn.0.is_null() && !other_btn {
                self.dismissed_dialogs.insert(raw);
                let ok_raw = ok_btn.0 as isize;
                thread::spawn(move || {
                    handle_ups_ap_error_dialog(raw, ok_raw, drop_raw, restore_raw)
                });
                return Some("Checking UPS Access Point popup...".to_string());
            }
        }
        None
    }

    /// One-time check upon entering `TFormShipToFindMain`: checks
    /// `"Show only records for this customer"` once if unchecked, while letting the user
    /// uncheck it freely afterward and preserving search-box focus without stealing focus.
    pub fn check_and_handle_ship_to_filter(
        &mut self,
        cfg: &PostalMateConfig,
    ) -> Option<&'static str> {
        if !cfg.auto_check_ship_to_customer_only || self.current.process_id == 0 {
            self.ship_to_form_hwnd = 0;
            self.ship_to_entered_at = None;
            self.ship_to_checked_for_visit = false;
            return None;
        }

        let form_raw = self.current.ship_to_window;
        if form_raw == 0 {
            self.ship_to_form_hwnd = 0;
            self.ship_to_entered_at = None;
            self.ship_to_checked_for_visit = false;
            return None;
        }

        if form_raw != self.ship_to_form_hwnd || self.ship_to_entered_at.is_none() {
            self.ship_to_form_hwnd = form_raw;
            self.ship_to_entered_at = Some(Instant::now());
            self.ship_to_checked_for_visit = false;
            return None;
        }

        if self.ship_to_checked_for_visit {
            return None;
        }

        if self
            .ship_to_entered_at
            .is_none_or(|t| t.elapsed() < Duration::from_millis(180))
        {
            return None;
        }

        let form = hwnd(form_raw);
        if unsafe {
            !IsWindow(form).as_bool()
                || !IsWindowVisible(form).as_bool()
                || !IsWindowEnabled(form).as_bool()
                || IsHungAppWindow(form).as_bool()
        } {
            return None;
        }

        let chk = find_ship_to_customer_only_checkbox(form);
        if chk.0.is_null() || unsafe { !IsWindowEnabled(chk).as_bool() } {
            return None;
        }

        self.ship_to_checked_for_visit = true;

        if is_checkbox_checked_safe(chk) {
            return Some("ship_to: already checked");
        }

        let prev_focus = get_focused_child_in_window(form);
        let prev_was_edit = !prev_focus.0.is_null() && get_class_name(prev_focus) == "TEdit";

        click_button_hwnd(chk);

        if prev_was_edit {
            let prev_raw = prev_focus.0 as isize;
            let chk_raw = chk.0 as isize;
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(60));
                let f = hwnd(form_raw);
                let e = hwnd(prev_raw);
                // Only return focus to the search box if Ship-To is STILL foreground and
                // focus is still sitting on the checkbox we clicked (never steal focus!).
                if unsafe {
                    GetForegroundWindow() == f
                        && IsWindow(f).as_bool()
                        && IsWindowVisible(f).as_bool()
                        && IsWindowEnabled(f).as_bool()
                        && IsWindow(e).as_bool()
                        && get_focused_child_in_window(f).0 as isize == chk_raw
                } {
                    focus_control(f, e);
                }
            });
        }

        Some("ship_to: auto-checked 'Show only records for this customer'")
    }
}

struct BusyReset(Arc<AtomicBool>);
impl Drop for BusyReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Returns focus to Drop-Off's tracking box after a short delay ONLY if `TFormDropOff` is
/// still the active foreground window (never yanks focus from QR Hub or another app).
fn restore_dropoff_edit_focus_async(drop_raw: isize, edit_raw: isize, delay_ms: u64) {
    if drop_raw == 0 || edit_raw == 0 {
        return;
    }
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(delay_ms));
        let drop = hwnd(drop_raw);
        let edit = hwnd(edit_raw);
        if unsafe {
            GetForegroundWindow() == drop
                && IsWindow(drop).as_bool()
                && IsWindowEnabled(drop).as_bool()
                && IsWindow(edit).as_bool()
        } {
            focus_control(drop, edit);
        }
    });
}

fn handle_ups_ap_error_dialog(dlg_raw: isize, ok_raw: isize, drop_raw: isize, restore_raw: isize) {
    thread::sleep(Duration::from_millis(25));
    let dlg = hwnd(dlg_raw);
    let ok_btn = hwnd(ok_raw);
    if unsafe { !IsWindow(dlg).as_bool() || !IsWindowVisible(dlg).as_bool() } {
        return;
    }

    let Some(body_text) = read_dialog_uia_text(dlg) else {
        return;
    };
    if is_ups_access_point_upload_error(&body_text) && click_task_dialog_button(dlg, ok_btn) {
        restore_qr_hub_if_clear(drop_raw, restore_raw);
    }
}

fn restore_qr_hub_if_clear(drop_raw: isize, restore_raw: isize) {
    if restore_raw == 0 {
        return;
    }
    thread::sleep(Duration::from_millis(90));
    let drop = hwnd(drop_raw);
    if !drop.0.is_null() && unsafe { IsWindow(drop).as_bool() && !IsWindowEnabled(drop).as_bool() }
    {
        return;
    }
    let app = hwnd(restore_raw);
    if unsafe { IsWindow(app).as_bool() } {
        show_window_and_focus(app);
    }
}

fn is_ups_access_point_upload_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("ups access point") && lower.contains("upload failed")
}

/// Strictly validates PostalMate's `#32770` `"Confirm"` TaskDialog body text when switching
/// a non-1Z Drop-Off row to UPS, rejecting destructive confirmations (Delete / Discard / Close).
fn is_ups_confirm_dialog_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("delete")
        || lower.contains("discard")
        || lower.contains("unsaved")
        || lower.contains("void")
        || lower.contains("cancel")
    {
        return false;
    }
    lower.contains("ups")
        && (lower.contains("tracking") || lower.contains("valid") || lower.contains("carrier"))
}

fn read_dialog_uia_text(dlg: HWND) -> Option<String> {
    let _com = ComGuard::init(COINIT_MULTITHREADED).ok()?;
    unsafe {
        let uia: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = uia.ElementFromHandle(dlg).ok()?;
        let cond = uia.CreateTrueCondition().ok()?;
        let elements = root.FindAll(TreeScope_Descendants, &cond).ok()?;
        let count = elements.Length().ok()?;

        let mut combined = String::new();
        for i in 0..count.min(32) {
            if let Ok(el) = elements.GetElement(i) {
                if let Ok(name) = el.CurrentName() {
                    let s = name.to_string();
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        if !combined.is_empty() {
                            combined.push(' ');
                        }
                        combined.push_str(trimmed);
                    }
                }
            }
        }
        (!combined.is_empty()).then_some(combined)
    }
}

fn handle_receipt_options_dialog(pm_pid: u32, dlg_raw: isize) {
    thread::sleep(Duration::from_millis(30));
    let dlg = hwnd(dlg_raw);
    if unsafe { !IsWindow(dlg).as_bool() || !IsWindowVisible(dlg).as_bool() } {
        return;
    }

    let mut printed_chk = HWND(std::ptr::null_mut());
    let mut emailed_chk = HWND(std::ptr::null_mut());
    let mut ok_btn = HWND(std::ptr::null_mut());

    for child in enum_child_windows(dlg) {
        if unsafe { !IsWindowVisible(child).as_bool() } {
            continue;
        }
        let cls = get_class_name(child);
        let txt = normalize_caption(&get_window_text_safe(child));
        if cls == "TSSCheckBox" || cls == "TCheckBox" {
            if txt.eq_ignore_ascii_case("Printed") {
                printed_chk = child;
            } else if txt.eq_ignore_ascii_case("Emailed") {
                emailed_chk = child;
            }
        } else if (cls == "TBitBtn" || cls == "TButton") && txt.eq_ignore_ascii_case("OK") {
            ok_btn = child;
        }
    }

    if printed_chk.0.is_null() || emailed_chk.0.is_null() || ok_btn.0.is_null() {
        return;
    }

    // Wait up to 200ms for both checkboxes to finish initial paint so we NEVER mistake an
    // unpainted blank bitmap for an unchecked box and accidentally toggle Printed OFF.
    let paint_deadline = Instant::now() + Duration::from_millis(200);
    let (mut printed_state, mut emailed_state) = loop {
        if unsafe { !IsWindow(dlg).as_bool() || !IsWindowVisible(dlg).as_bool() } {
            return;
        }
        let p = read_tss_checkbox_state(printed_chk);
        let e = read_tss_checkbox_state(emailed_chk);
        if p.is_some() && e.is_some() {
            break (p, e);
        }
        if Instant::now() >= paint_deadline {
            crate::log::append("receipt_options: checkboxes unpainted/unreadable; aborting safely");
            return;
        }
        thread::sleep(Duration::from_millis(20));
    };

    if emailed_state == Some(true) {
        toggle_tss_checkbox_verified(pm_pid, emailed_chk, false);
        emailed_state = read_tss_checkbox_state(emailed_chk);
    }

    if printed_state == Some(false) {
        toggle_tss_checkbox_verified(pm_pid, printed_chk, true);
        printed_state = read_tss_checkbox_state(printed_chk);
    }

    // Hard verification gate: ONLY click OK when Printed == Some(true) AND Emailed == Some(false).
    if printed_state == Some(true) && emailed_state == Some(false) {
        click_button_hwnd(ok_btn);
    }
}

fn toggle_tss_checkbox_verified(pm_pid: u32, chk: HWND, desired: bool) {
    // Tier 1: Zero-cursor direct client-area click using real control height (DPI-safe).
    if let Some(cr) = get_client_rect(chk) {
        let w = (cr.right - cr.left).max(1);
        let h = (cr.bottom - cr.top).max(1);
        let cx = 14.min(w / 2).max(2);
        let cy = (h / 2).max(2);
        let _ = client_click_hwnd(chk, cx, cy, 150);
        thread::sleep(Duration::from_millis(40));
        if read_tss_checkbox_state(chk) == Some(desired) {
            return;
        }
    }

    // Tier 2: Verified occlusion-checked, coordinate-locked hardware click fallback.
    if let Some(r) = get_window_rect(chk) {
        let x = r.left + 14.min(((r.right - r.left) / 2).max(2));
        let y = (r.top + r.bottom) / 2;
        if verified_hardware_click(pm_pid, chk, x, y) {
            thread::sleep(Duration::from_millis(45));
        }
    }
}

/// Captures a window's pixels as top-down BGRA via `PrintWindow` + `GetDIBits`.
fn capture_window_bgra(target: HWND, width: i32, height: i32) -> Option<Vec<u8>> {
    if width <= 0 || height <= 0 {
        return None;
    }
    unsafe {
        let screen_dc = GetDC(HWND(std::ptr::null_mut()));
        if screen_dc.0.is_null() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.0.is_null() {
            ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
            return None;
        }
        let bmp = CreateCompatibleBitmap(screen_dc, width, height);
        if bmp.0.is_null() {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, bmp);
        let _ = PrintWindow(target, mem_dc, PRINT_WINDOW_FLAGS(0));

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..zeroed()
        };

        let mut buf = vec![0u8; (width * height * 4) as usize];
        let lines = GetDIBits(
            mem_dc,
            bmp,
            0,
            height as u32,
            Some(buf.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

        (lines > 0).then_some(buf)
    }
}

/// Pure classifier for a captured Delphi `TSSCheckBox` BGRA image.
/// Returns `None` when the surface is completely uniform (unpainted / blank frame) so
/// callers wait instead of misreading an unpainted checkbox as unchecked.
fn classify_tss_checkbox_bgra(bgra: &[u8], w: i32, h: i32) -> Option<bool> {
    if w < 20 || h < 16 || bgra.len() < (w * h * 4) as usize {
        return None;
    }

    // Sanity check: a painted checkbox always has luminance variance (box border vs fill).
    let mut min_lum = 255u32;
    let mut max_lum = 0u32;
    let sample_w = w.min(28);
    let sample_h = h.min(30);
    for y in 0..sample_h {
        for x in 0..sample_w {
            let idx = ((y * w + x) * 4) as usize;
            let lum = pixel_lum(bgra, idx);
            min_lum = min_lum.min(lum);
            max_lum = max_lum.max(lum);
        }
    }
    if max_lum.saturating_sub(min_lum) < 25 {
        return None;
    }

    let max_x = (w - 1).min(27);
    let max_y = (h - 3).min(29);
    let mut dark = 0u32;
    for y in 4..max_y {
        for x in 4..max_x {
            let idx = ((y * w + x) * 4) as usize;
            if pixel_lum(bgra, idx) < 100 {
                dark += 1;
            }
        }
    }
    Some(dark >= 20)
}

fn read_tss_checkbox_state(chk: HWND) -> Option<bool> {
    if chk.0.is_null() || unsafe { !IsWindow(chk).as_bool() } {
        return None;
    }
    if get_class_name(chk) == "TCheckBox" {
        return Some(is_checkbox_checked_safe(chk));
    }
    let r = get_window_rect(chk)?;
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let bgra = capture_window_bgra(chk, w, h)?;
    classify_tss_checkbox_bgra(&bgra, w, h)
}

#[inline]
fn pixel_lum(bgra: &[u8], idx: usize) -> u32 {
    let b = bgra[idx] as u32;
    let g = bgra[idx + 1] as u32;
    let r = bgra[idx + 2] as u32;
    (299 * r + 587 * g + 114 * b) / 1000
}

/// Pure detector for the solid black `►` active-row indicator in `TDBGrid`'s left gutter.
/// Scans the full grid height (no 340px cap) and ignores horizontal row-divider lines that
/// span most of the gutter width so it always returns the vertical centroid of the active row.
fn find_indicator_row_in_bgra(bgra: &[u8], w: i32, h: i32) -> Option<i32> {
    if w < 40 || h < 50 || bgra.len() < (w * h * 4) as usize {
        return None;
    }
    let x_start = 4;
    let x_end = 33.min(w - 1);
    let scan_w = (x_end - x_start) as u32;
    if scan_w < 8 {
        return None;
    }
    // A horizontal grid border spans > 60% of the gutter; the `►` arrow is compact (<= 55%).
    let max_arrow_px = (scan_w * 55 / 100).max(8);

    let y_start = 31;
    let y_end = h - 4;
    if y_end <= y_start {
        return None;
    }

    let mut best_score = 0u64;
    let mut best_centroid_y: Option<i32> = None;

    let mut run_score = 0u64;
    let mut run_weighted_y = 0u64;
    let mut run_len = 0u32;

    let flush_run = |run_score: &mut u64,
                     run_weighted_y: &mut u64,
                     run_len: &mut u32,
                     best_score: &mut u64,
                     best_centroid_y: &mut Option<i32>| {
        if *run_len >= 3 && *run_score >= 12 && *run_score > *best_score {
            *best_score = *run_score;
            *best_centroid_y = Some((*run_weighted_y / *run_score) as i32);
        }
        *run_score = 0;
        *run_weighted_y = 0;
        *run_len = 0;
    };

    for y in y_start..y_end {
        let mut dark = 0u32;
        for x in x_start..x_end {
            let idx = ((y * w + x) * 4) as usize;
            if pixel_lum(bgra, idx) < 95 {
                dark += 1;
            }
        }
        if dark >= 2 && dark <= max_arrow_px {
            run_score += dark as u64;
            run_weighted_y += (y as u64) * (dark as u64);
            run_len += 1;
        } else {
            flush_run(
                &mut run_score,
                &mut run_weighted_y,
                &mut run_len,
                &mut best_score,
                &mut best_centroid_y,
            );
        }
    }
    flush_run(
        &mut run_score,
        &mut run_weighted_y,
        &mut run_len,
        &mut best_score,
        &mut best_centroid_y,
    );

    best_centroid_y.filter(|&y| y >= 34)
}

fn find_active_grid_row_rel_y(grid: HWND, grid_rect: RECT) -> i32 {
    const FALLBACK_ROW1_Y: i32 = 43;
    let h = grid_rect.bottom - grid_rect.top;

    // 1. Exact source of truth: if TDBGridInplaceEdit is already visible inside `grid`,
    //    its vertical center IS the active row with zero pixel guesswork.
    let inplace = find_grid_inplace_editor(grid);
    if !inplace.0.is_null() {
        if let Some(ir) = get_window_rect(inplace) {
            let rel_y = ((ir.top + ir.bottom) / 2) - grid_rect.top;
            if rel_y >= 30 && rel_y < h - 4 {
                return rel_y;
            }
        }
    }

    // 2. Capture full grid and find the `►` active-row indicator cluster in the left gutter.
    let w = grid_rect.right - grid_rect.left;
    if let Some(bgra) = capture_window_bgra(grid, w, h) {
        if let Some(y) = find_indicator_row_in_bgra(&bgra, w, h) {
            return y;
        }
    }
    FALLBACK_ROW1_Y
}

pub fn set_edit_text(edit: HWND, text: &str) {
    let wide = to_wide_null(text);
    unsafe {
        let mut _res = 0usize;
        let _ = SendMessageTimeoutW(
            edit,
            WM_SETTEXT,
            WPARAM(0),
            LPARAM(wide.as_ptr() as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            150,
            Some(&mut _res),
        );
        if let Ok(parent) = GetParent(edit) {
            if !parent.0.is_null() {
                let ctrl_id = GetDlgCtrlID(edit) as usize;
                let wp = (EN_CHANGE << 16) | (ctrl_id & 0xFFFF);
                let _ = PostMessageW(parent, WM_COMMAND, WPARAM(wp), LPARAM(edit.0 as isize));
            }
        }
    }
}

/// Ensures the Postal Pro window has `WS_EX_TOOLWINDOW` and NOT `WS_EX_APPWINDOW` so it
/// never appears in the Windows taskbar or Alt+Tab.
pub fn apply_ephemeral_tool_window_style(target: HWND) {
    if target.0.is_null() || unsafe { !IsWindow(target).as_bool() } {
        return;
    }
    unsafe {
        let ex = GetWindowLongW(target, GWL_EXSTYLE) as u32;
        let desired = (ex | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0;
        if desired != ex {
            let _ = SetWindowLongW(target, GWL_EXSTYLE, desired as i32);
            let _ = SetWindowPos(
                target,
                HWND(std::ptr::null_mut()),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

pub fn show_window_and_focus(target: HWND) {
    if target.0.is_null() || unsafe { !IsWindow(target).as_bool() } {
        return;
    }
    apply_ephemeral_tool_window_style(target);
    if let Some(r) = get_window_rect(target) {
        if r.left < -5000 || r.top < -5000 {
            let mut work = RECT::default();
            let got_work = unsafe {
                SystemParametersInfoW(
                    SPI_GETWORKAREA,
                    0,
                    Some((&mut work as *mut RECT).cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
                .is_ok()
            };
            if got_work {
                let w = (r.right - r.left).max(460);
                let h = (r.bottom - r.top).max(600);
                let cx = work.left + ((work.right - work.left) - w) / 2;
                let cy = work.top + ((work.bottom - work.top) - h) / 2;
                unsafe {
                    let _ = SetWindowPos(
                        target,
                        HWND(std::ptr::null_mut()),
                        cx,
                        cy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }
    unsafe {
        if !IsWindowVisible(target).as_bool() {
            let _ = ShowWindow(target, SW_SHOW);
        }
    }
    bring_window_to_front(target);
}

pub fn hide_window(target: HWND) {
    if target.0.is_null() || unsafe { !IsWindow(target).as_bool() } {
        return;
    }
    unsafe {
        let _ = ShowWindow(target, SW_HIDE);
    }
}

fn focus_dropoff_when_ready_async(pm_pid: u32) {
    if pm_pid == 0 {
        return;
    }
    thread::spawn(move || {
        for _ in 0..60 {
            thread::sleep(Duration::from_millis(50));
            if !is_pid_foreground(pm_pid) {
                return;
            }
            for h in enum_process_top_windows(pm_pid, true) {
                if get_class_name(h) == "TFormDropOff" && unsafe { IsWindowEnabled(h).as_bool() } {
                    let mut tmp = DropOffControls {
                        process_id: pm_pid,
                        dropoff_window: h.0 as isize,
                        ..Default::default()
                    };
                    populate_dropoff_children(&mut tmp);
                    if tmp.tracking_edit != 0 && is_pid_foreground(pm_pid) {
                        focus_control(h, hwnd(tmp.tracking_edit));
                    }
                    return;
                }
            }
        }
    });
}

pub fn bring_window_to_front(target: HWND) {
    if target.0.is_null()
        || unsafe { !IsWindow(target).as_bool() || IsHungAppWindow(target).as_bool() }
    {
        return;
    }
    unsafe {
        if IsIconic(target).as_bool() {
            let _ = ShowWindow(target, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let fg_hung = !fg.0.is_null() && IsHungAppWindow(fg).as_bool();
        let fg_thread = if !fg.0.is_null() && !fg_hung {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_thread = GetWindowThreadProcessId(target, None);
        let cur_thread = GetCurrentThreadId();
        let attach_fg = fg_thread != 0 && fg_thread != cur_thread;
        let attach_target = target_thread != 0 && target_thread != cur_thread;
        if attach_fg {
            let _ = AttachThreadInput(cur_thread, fg_thread, true);
        }
        if attach_target {
            let _ = AttachThreadInput(cur_thread, target_thread, true);
        }
        let _ = SetForegroundWindow(target);
        if attach_target {
            let _ = AttachThreadInput(cur_thread, target_thread, false);
        }
        if attach_fg {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
    }
}

pub fn focus_control(target_window: HWND, control: HWND) {
    if control.0.is_null()
        || unsafe {
            !IsWindow(control).as_bool()
                || !IsWindow(target_window).as_bool()
                || IsHungAppWindow(target_window).as_bool()
        }
    {
        return;
    }
    unsafe {
        let target_thread = GetWindowThreadProcessId(target_window, None);
        let cur_thread = GetCurrentThreadId();
        let attached = target_thread != 0 && target_thread != cur_thread;
        if attached {
            let _ = AttachThreadInput(cur_thread, target_thread, true);
        }
        let _ = SetForegroundWindow(target_window);
        let _ = SetFocus(control);
        if attached {
            let _ = AttachThreadInput(cur_thread, target_thread, false);
        }
    }
}

pub fn find_window_by_title(title: &str) -> Option<HWND> {
    enum_process_top_windows(std::process::id(), false)
        .into_iter()
        .find(|&h| get_window_text_local(h).trim() == title)
}

fn select_active_postalmate_pid(pids: &[u32]) -> u32 {
    if pids.len() == 1 {
        return pids[0];
    }
    let mut best_pid = *pids.last().unwrap_or(&0);
    let mut best_score = 0u8;

    for &pid in pids {
        for h in enum_process_top_windows(pid, false) {
            if unsafe { IsHungAppWindow(h).as_bool() } {
                continue;
            }
            let cls = get_class_name(h);
            let visible = unsafe { IsWindowVisible(h).as_bool() };
            let score = if cls == "TFormDropOff" && visible {
                4
            } else if cls == "TFormMainShip" {
                3
            } else if visible
                && cls.starts_with("TForm")
                && !is_ignored_auxiliary_class(&cls)
                && unsafe { !GetMenu(h).0.is_null() }
            {
                2
            } else if cls.starts_with("TForm") && visible {
                1
            } else {
                0
            };
            if score > best_score {
                best_score = score;
                best_pid = pid;
            }
        }
    }
    best_pid
}

fn find_ship_to_customer_only_checkbox(ship_to_form: HWND) -> HWND {
    for h in enum_child_windows(ship_to_form) {
        if unsafe { !IsWindowVisible(h).as_bool() } {
            continue;
        }
        if get_class_name(h) == "TCheckBox"
            && normalize_caption(&get_window_text_safe(h))
                .to_ascii_lowercase()
                .contains("show only records for this customer")
        {
            return h;
        }
    }
    HWND(std::ptr::null_mut())
}

fn populate_main_ship_children(c: &mut DropOffControls) {
    let record_footer_panel = |c: &mut DropOffControls, h: HWND| {
        if c.main_ship_footer_panel == 0 {
            if let Ok(parent) = unsafe { GetParent(h) } {
                if !parent.0.is_null() && get_class_name(parent) == "TPanel" {
                    c.main_ship_footer_panel = parent.0 as isize;
                }
            }
        }
    };

    for h in enum_child_windows(hwnd(c.main_ship_window)) {
        if unsafe { !IsWindowVisible(h).as_bool() } {
            continue;
        }
        let cls = get_class_name(h);
        if cls == "TListBox" && c.main_tab_listbox == 0 {
            c.main_tab_listbox = h.0 as isize;
        } else if cls == "TPageControl" && c.main_page_control == 0 {
            c.main_page_control = h.0 as isize;
        } else if cls == "TTabSheet" {
            let txt = normalize_caption(&get_window_text_safe(h));
            if c.main_active_tab_sheet == 0 {
                c.main_active_tab_sheet = h.0 as isize;
                c.main_active_tab_name = txt.clone();
            }
            if txt.eq_ignore_ascii_case("Other Activities") {
                c.main_other_activities_tab = h.0 as isize;
            }
        } else if cls == "TBitBtn" {
            let caption = normalize_caption(&get_window_text_safe(h));
            let txt = caption.to_ascii_lowercase();
            if txt == "p.o.s." {
                if c.main_pos_button == 0 {
                    c.main_pos_button = h.0 as isize;
                }
                record_footer_panel(c, h);
            } else if txt == "help" {
                if c.main_help_button == 0 {
                    c.main_help_button = h.0 as isize;
                }
                record_footer_panel(c, h);
            } else {
                if c.main_dropoff_button == 0 && txt.contains("drop-off") {
                    c.main_dropoff_button = h.0 as isize;
                }
                if unsafe { IsWindowEnabled(h).as_bool() } {
                    c.main_tab_buttons.push((caption, h.0 as isize));
                }
            }
        }
    }
}

fn populate_active_ship_chrome(c: &mut DropOffControls) {
    let form = hwnd(c.active_ship_window);
    let mut footer_panel: isize = 0;
    let mut header_panel: isize = 0;

    for h in enum_child_windows(form) {
        if unsafe { !IsWindowVisible(h).as_bool() } {
            continue;
        }
        let cls = get_class_name(h);
        if footer_panel == 0 && cls == "TBitBtn" {
            let txt = normalize_caption(&get_window_text_safe(h)).to_ascii_lowercase();
            if matches!(txt.as_str(), "help" | "cancel" | "next" | "back" | "close") {
                if let Ok(parent) = unsafe { GetParent(h) } {
                    if !parent.0.is_null() && get_class_name(parent) == "TPanel" {
                        footer_panel = parent.0 as isize;
                    }
                }
            }
        } else if header_panel == 0 && cls == "TPCSScaleDisplay" {
            if let Ok(parent) = unsafe { GetParent(h) } {
                if !parent.0.is_null() && get_class_name(parent) == "TPanel" {
                    header_panel = parent.0 as isize;
                }
            }
        }
    }

    c.active_ship_footer_panel = footer_panel;
    c.active_ship_header_panel = header_panel;

    if footer_panel != 0 {
        let mut min_btn_left = i32::MAX;
        for ch in enum_child_windows(hwnd(footer_panel)) {
            if unsafe { IsWindowVisible(ch).as_bool() } && get_class_name(ch) == "TBitBtn" {
                if let Some(r) = get_window_rect(ch) {
                    min_btn_left = min_btn_left.min(r.left);
                }
            }
        }
        if min_btn_left != i32::MAX {
            c.active_ship_footer_left_btn_x = min_btn_left;
        }
    }
}

fn populate_dropoff_children(c: &mut DropOffControls) {
    for h in enum_child_windows(hwnd(c.dropoff_window)) {
        let cls = get_class_name(h);
        match cls.as_str() {
            "TBitBtn" => {
                let txt = normalize_caption(&get_window_text_safe(h));
                let parent = unsafe { GetParent(h).unwrap_or(HWND(std::ptr::null_mut())) };
                if txt.eq_ignore_ascii_case("Record") {
                    c.record_button = h.0 as isize;
                    c.footer_panel = parent.0 as isize;
                } else if txt.eq_ignore_ascii_case("Close") {
                    c.close_button = h.0 as isize;
                } else if txt.eq_ignore_ascii_case("Delete") {
                    c.delete_button = h.0 as isize;
                } else if txt.eq_ignore_ascii_case("OK") {
                    c.ok_button = h.0 as isize;
                } else {
                    let lower = txt.to_ascii_lowercase();
                    if lower.contains("print qr") || lower.contains("qr code") {
                        c.qr_button = h.0 as isize;
                    }
                }
            }
            "TCheckBox" => {
                if normalize_caption(&get_window_text_safe(h))
                    .to_ascii_lowercase()
                    .contains("no receipt")
                {
                    c.no_receipts_checkbox = h.0 as isize;
                }
            }
            "TDBGrid" => {
                c.grid = h.0 as isize;
            }
            "TEdit" if unsafe { IsWindowVisible(h).as_bool() } => {
                let parent = unsafe { GetParent(h).unwrap_or(HWND(std::ptr::null_mut())) };
                let pl = normalize_caption(&get_window_text_safe(parent)).to_ascii_lowercase();
                if pl.contains("tracking") || pl.contains("scan") {
                    c.tracking_edit = h.0 as isize;
                }
            }
            _ => {}
        }
    }
}

fn preserve_live_dropoff_children(dst: &mut DropOffControls, prev: &DropOffControls) {
    let keep = |dst_slot: &mut isize, prev_val: isize| {
        if *dst_slot == 0 && prev_val != 0 && unsafe { IsWindow(hwnd(prev_val)).as_bool() } {
            *dst_slot = prev_val;
        }
    };
    keep(&mut dst.tracking_edit, prev.tracking_edit);
    keep(&mut dst.ok_button, prev.ok_button);
    keep(&mut dst.qr_button, prev.qr_button);
    keep(&mut dst.grid, prev.grid);
    keep(&mut dst.delete_button, prev.delete_button);
    keep(&mut dst.no_receipts_checkbox, prev.no_receipts_checkbox);
    keep(&mut dst.record_button, prev.record_button);
    keep(&mut dst.close_button, prev.close_button);
    keep(&mut dst.footer_panel, prev.footer_panel);
}

fn get_focused_child_in_window(win: HWND) -> HWND {
    unsafe {
        let tid = GetWindowThreadProcessId(win, None);
        if tid == 0 {
            return HWND(std::ptr::null_mut());
        }
        let mut info: GUITHREADINFO = zeroed();
        info.cbSize = size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(tid, &mut info).is_ok() {
            info.hwndFocus
        } else {
            HWND(std::ptr::null_mut())
        }
    }
}

fn find_grid_inplace_editor(grid: HWND) -> HWND {
    for h in enum_child_windows(grid) {
        if unsafe { !IsWindowVisible(h).as_bool() } {
            continue;
        }
        let cls = get_class_name(h).to_ascii_lowercase();
        if cls.contains("inplace") || cls.contains("edit") || cls.contains("combo") {
            return h;
        }
    }
    HWND(std::ptr::null_mut())
}

fn is_inplace_in_carrier_col(inplace: HWND, grid_rect: RECT, start_r: f32, end_r: f32) -> bool {
    let Some(ir) = get_window_rect(inplace) else {
        return false;
    };
    let cx = (ir.left + ir.right) / 2;
    let w = (grid_rect.right - grid_rect.left) as f32;
    let min_x = grid_rect.left + (w * (start_r - 0.04)) as i32;
    let max_x = grid_rect.left + (w * (end_r + 0.04)) as i32;
    cx >= min_x && cx <= max_x
}

pub fn is_grid_popup_open(pm_pid: u32) -> bool {
    !find_visible_grid_popup(pm_pid).0.is_null()
}

fn find_visible_grid_popup(pm_pid: u32) -> HWND {
    if pm_pid == 0 {
        return HWND(std::ptr::null_mut());
    }
    for h in enum_process_top_windows(pm_pid, true) {
        let cls = get_class_name(h).to_ascii_lowercase();
        if cls.contains("popupdatalist")
            || cls.contains("popuplist")
            || cls.contains("lookuplistbox")
            || cls == "combolbox"
            || cls.contains("dropdown")
        {
            return h;
        }
    }
    HWND(std::ptr::null_mut())
}

fn is_ignored_auxiliary_class(cls: &str) -> bool {
    if cls.is_empty() {
        return true;
    }
    let lower = cls.to_ascii_lowercase();
    matches!(
        cls,
        "TApplication"
            | "TFormMainShip"
            | "TFormDropOff"
            | "TFrmWaitDialog"
            | "TFormDropOffQRCode"
            | "TPUtilWindow"
            | "TFMAppClass"
            | "Shell Embedding"
            | "SysShadow"
            | "tooltips_class32"
            | "#32768"
            | "IME"
            | "MSCTFIME UI"
            | "ComboLBox"
            | "GDI+ Hook Window Class"
    ) || lower.starts_with("chrome_")
        || lower.starts_with("base_power")
        || lower.contains("popup")
        || lower.contains("lookuplistbox")
        || lower.contains("hint")
        || lower.contains("tooltip")
        || lower.contains("shadow")
}

/// Executes tracking injection + optional UPS carrier switch + clean focus restoration.
/// Always runs serialized off the hook thread so concurrent scans never fight over input.
pub fn execute_inject_tracking(
    c: DropOffControls,
    text: &str,
    set_carrier_ups: bool,
    stay_in_qr_hub: bool,
    app_hwnd_raw: isize,
    cfg: &PostalMateConfig,
) -> Result<String, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Empty tracking/RMA string".to_string());
    }

    let drop_hwnd = hwnd(c.dropoff_window);
    let edit_hwnd = hwnd(c.tracking_edit);
    let ok_hwnd = hwnd(c.ok_button);
    let app_hwnd = hwnd(app_hwnd_raw);

    let want_ups = set_carrier_ups && cfg.auto_set_ups_carrier && c.grid != 0;

    // Hide QR Hub before interacting with TDBGrid so PostalMate is foreground & unoccluded.
    if (want_ups || !stay_in_qr_hub)
        && !app_hwnd.0.is_null()
        && unsafe { IsWindow(app_hwnd).as_bool() && IsWindowVisible(app_hwnd).as_bool() }
    {
        hide_window(app_hwnd);
        thread::sleep(Duration::from_millis(30));
    }
    if want_ups {
        unsafe {
            let _ = AllowSetForegroundWindow(c.process_id);
            let _ = BringWindowToTop(drop_hwnd);
        }
        bring_window_to_front(drop_hwnd);
        thread::sleep(Duration::from_millis(35));
    }

    set_edit_text(edit_hwnd, trimmed);
    thread::sleep(Duration::from_millis(25));
    click_button_hwnd(ok_hwnd);

    // Wait up to 2.5s for PostalMate to ingest the entry (cold first row can take 1.7s+).
    let wait_start = Instant::now();
    let mut retried_ok = false;
    for _ in 0..100 {
        thread::sleep(Duration::from_millis(25));
        if unsafe { !IsWindowEnabled(drop_hwnd).as_bool() } {
            break;
        }
        let edit_empty = get_window_text_safe(edit_hwnd).trim().is_empty();
        if edit_empty && c.is_record_enabled() {
            break;
        }
        if !retried_ok && !edit_empty && wait_start.elapsed() >= Duration::from_millis(350) {
            retried_ok = true;
            bring_window_to_front(drop_hwnd);
            click_button_hwnd(ok_hwnd);
        }
    }

    let edit_empty = get_window_text_safe(edit_hwnd).trim().is_empty();
    let rec_en = c.is_record_enabled();
    let drop_en = unsafe { IsWindowEnabled(drop_hwnd).as_bool() };
    crate::log::append(&format!(
        "inject_wait: ms={} edit_empty={} record_en={} drop_en={} want_ups={}",
        wait_start.elapsed().as_millis(),
        edit_empty,
        rec_en,
        drop_en,
        want_ups
    ));

    if !edit_empty && drop_en {
        return Err(format!(
            "PostalMate did not accept tracking number {trimmed}"
        ));
    }

    // Let Delphi finish painting the new row & active-row triangle in TDBGrid.
    thread::sleep(Duration::from_millis(90));

    let mut ups_note = "";
    if want_ups && unsafe { IsWindowEnabled(drop_hwnd).as_bool() } && c.is_record_enabled() {
        let grid_hwnd = hwnd(c.grid);
        if set_active_row_carrier_to_ups(
            c.process_id,
            drop_hwnd,
            grid_hwnd,
            edit_hwnd,
            app_hwnd,
            cfg.carrier_col_start,
            cfg.carrier_col_end,
        ) {
            ups_note = " (Carrier: UPS)";
        }
    }

    if stay_in_qr_hub && !app_hwnd.0.is_null() && unsafe { IsWindow(app_hwnd).as_bool() } {
        thread::sleep(Duration::from_millis(60));
        show_window_and_focus(app_hwnd);
    } else if !stay_in_qr_hub {
        thread::sleep(Duration::from_millis(90));
        if unsafe { IsWindow(drop_hwnd).as_bool() && IsWindowEnabled(drop_hwnd).as_bool() } {
            focus_control(drop_hwnd, edit_hwnd);
        }
    }

    Ok(format!(
        "Injected {trimmed} into PostalMate Drop-Off{ups_note}"
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropdownOutcome {
    Opened(HWND),
    AlreadyUps,
    Failed,
}

/// Shared, cursor-safe state machine that opens the active row's Carrier `TPopupDataList`
/// in PostalMate's Drop-Off `TDBGrid` (used by both `F4` and auto-UPS).
///
/// Phase 1 uses direct client-area window messages (`WM_LBUTTONDOWN`/`WM_LBUTTONUP`) +
/// `Alt+Down` so the user's physical cursor is NEVER touched. Only if Delphi rejects posted
/// messages does Phase 2 fall back to occlusion-checked, coordinate-locked hardware clicks.
fn open_carrier_dropdown(
    pm_pid: u32,
    drop_hwnd: HWND,
    grid_hwnd: HWND,
    start_ratio: f32,
    end_ratio: f32,
    skip_if_already_ups: bool,
) -> DropdownOutcome {
    let is_ready = || unsafe {
        IsWindow(drop_hwnd).as_bool()
            && IsWindowVisible(drop_hwnd).as_bool()
            && IsWindowEnabled(drop_hwnd).as_bool()
            && IsWindow(grid_hwnd).as_bool()
            && IsWindowVisible(grid_hwnd).as_bool()
            && !IsHungAppWindow(drop_hwnd).as_bool()
    };

    if !is_ready() {
        return DropdownOutcome::Failed;
    }

    let existing_popup = find_visible_grid_popup(pm_pid);
    if !existing_popup.0.is_null() {
        return DropdownOutcome::Opened(existing_popup);
    }

    let Some(grid_rect) = get_window_rect(grid_hwnd) else {
        crate::log::append("carrier_dropdown: failed to get grid_rect");
        return DropdownOutcome::Failed;
    };
    let grid_w = grid_rect.right - grid_rect.left;
    if grid_w < 100 {
        return DropdownOutcome::Failed;
    }

    unsafe {
        let _ = AllowSetForegroundWindow(pm_pid);
        let _ = BringWindowToTop(drop_hwnd);
    }
    focus_control(drop_hwnd, grid_hwnd);
    thread::sleep(Duration::from_millis(45));

    if !is_ready() {
        return DropdownOutcome::Failed;
    }

    let active_y = find_active_grid_row_rel_y(grid_hwnd, grid_rect);
    let max_safe_x = (grid_w - 22).max(40);
    let carrier_rel_x =
        ((grid_w as f32 * ((start_ratio + end_ratio) * 0.5)) as i32).clamp(40, max_safe_x);
    let arrow_rel_x =
        ((grid_w as f32 * (end_ratio - 0.014)) as i32).clamp(carrier_rel_x, max_safe_x);

    let wait_for_popup = |max_ms: u64| -> HWND {
        let deadline = Instant::now() + Duration::from_millis(max_ms);
        loop {
            let h = find_visible_grid_popup(pm_pid);
            if !h.0.is_null() {
                return h;
            }
            if !is_ready() || Instant::now() >= deadline {
                return HWND(std::ptr::null_mut());
            }
            thread::sleep(Duration::from_millis(20));
        }
    };

    let wait_for_inplace_or_popup = |max_ms: u64| -> (HWND, HWND) {
        let deadline = Instant::now() + Duration::from_millis(max_ms);
        loop {
            let p = find_visible_grid_popup(pm_pid);
            if !p.0.is_null() {
                return (HWND(std::ptr::null_mut()), p);
            }
            if !is_ready() {
                return (HWND(std::ptr::null_mut()), HWND(std::ptr::null_mut()));
            }
            let h = find_grid_inplace_editor(grid_hwnd);
            if !h.0.is_null() && is_inplace_in_carrier_col(h, grid_rect, start_ratio, end_ratio) {
                return (h, HWND(std::ptr::null_mut()));
            }
            if Instant::now() >= deadline {
                return (HWND(std::ptr::null_mut()), HWND(std::ptr::null_mut()));
            }
            thread::sleep(Duration::from_millis(20));
        }
    };

    let inplace_is_already_ups = |inplace: HWND| -> bool {
        skip_if_already_ups
            && !inplace.0.is_null()
            && normalize_caption(&get_window_text_safe(inplace)).eq_ignore_ascii_case("UPS")
    };

    let open_inplace_client_only = |inplace: HWND| -> DropdownOutcome {
        if inplace_is_already_ups(inplace) {
            return DropdownOutcome::AlreadyUps;
        }
        if let Some(cr) = get_client_rect(inplace) {
            let iw = cr.right - cr.left;
            let ih = cr.bottom - cr.top;
            if iw > 16 && ih > 4 && client_click_hwnd(inplace, iw - 9, ih / 2, 150) {
                let p = wait_for_popup(180);
                if !p.0.is_null() {
                    return DropdownOutcome::Opened(p);
                }
            }
        }
        if is_ready() && is_pid_foreground(pm_pid) {
            send_tagged_alt_down();
            let p = wait_for_popup(200);
            if !p.0.is_null() {
                return DropdownOutcome::Opened(p);
            }
        }
        DropdownOutcome::Failed
    };

    let screen_to_client_pt = |target: HWND, sx: i32, sy: i32| -> Option<(i32, i32)> {
        let mut pt = POINT { x: sx, y: sy };
        unsafe { ScreenToClient(target, &mut pt).as_bool() }.then_some((pt.x, pt.y))
    };

    // ---- Phase 1: Zero-cursor direct client-area messages ----
    let existing_inplace = find_grid_inplace_editor(grid_hwnd);
    if !existing_inplace.0.is_null()
        && is_inplace_in_carrier_col(existing_inplace, grid_rect, start_ratio, end_ratio)
    {
        match open_inplace_client_only(existing_inplace) {
            DropdownOutcome::Failed => {}
            other => return other,
        }
    } else if let Some((cx, cy)) = screen_to_client_pt(
        grid_hwnd,
        grid_rect.left + carrier_rel_x,
        grid_rect.top + active_y,
    ) {
        if client_click_hwnd(grid_hwnd, cx, cy, 150) {
            let (mut inplace, popup) = wait_for_inplace_or_popup(180);
            if !popup.0.is_null() {
                return DropdownOutcome::Opened(popup);
            }
            if inplace.0.is_null() && is_ready() {
                // Second click offset +12px (outside double-click box) for Col 0 -> Col 1 transition.
                let x2 = (carrier_rel_x + 12).min(max_safe_x);
                if let Some((cx2, cy2)) =
                    screen_to_client_pt(grid_hwnd, grid_rect.left + x2, grid_rect.top + active_y)
                {
                    if client_click_hwnd(grid_hwnd, cx2, cy2, 150) {
                        let (inp2, pop2) = wait_for_inplace_or_popup(200);
                        if !pop2.0.is_null() {
                            return DropdownOutcome::Opened(pop2);
                        }
                        inplace = inp2;
                    }
                }
            }
            if !inplace.0.is_null() {
                match open_inplace_client_only(inplace) {
                    DropdownOutcome::Failed => {}
                    other => return other,
                }
            }
        }
    }

    if !is_ready() {
        return DropdownOutcome::Failed;
    }

    // ---- Phase 2: Verified, occlusion-checked, coordinate-locked hardware click fallback ----
    let Some(grid_rect) = get_window_rect(grid_hwnd) else {
        return DropdownOutcome::Failed;
    };
    let screen_carrier_x = grid_rect.left + carrier_rel_x;
    let screen_carrier_y = grid_rect.top + active_y;
    let screen_arrow_x = grid_rect.left + arrow_rel_x;

    let click_inplace_hw = |inplace: HWND| -> DropdownOutcome {
        if inplace_is_already_ups(inplace) {
            return DropdownOutcome::AlreadyUps;
        }
        if let Some(ir) = get_window_rect(inplace) {
            if ir.right - ir.left > 16
                && verified_hardware_click(pm_pid, inplace, ir.right - 9, (ir.top + ir.bottom) / 2)
            {
                let p = wait_for_popup(260);
                if !p.0.is_null() {
                    return DropdownOutcome::Opened(p);
                }
            }
        }
        DropdownOutcome::Failed
    };

    // If Phase 1 already opened TDBGridInplaceEdit in the Carrier column, click its dropdown
    // arrow directly without re-clicking the grid cell.
    let phase1_inplace = find_grid_inplace_editor(grid_hwnd);
    if !phase1_inplace.0.is_null()
        && is_inplace_in_carrier_col(phase1_inplace, grid_rect, start_ratio, end_ratio)
    {
        match click_inplace_hw(phase1_inplace) {
            DropdownOutcome::Failed => {}
            other => return other,
        }
    }

    if !verified_hardware_click(pm_pid, grid_hwnd, screen_carrier_x, screen_carrier_y) {
        return DropdownOutcome::Failed;
    }
    let (inplace, popup) = wait_for_inplace_or_popup(220);
    if !popup.0.is_null() {
        return DropdownOutcome::Opened(popup);
    }
    if !inplace.0.is_null() {
        match click_inplace_hw(inplace) {
            DropdownOutcome::Failed => {}
            other => return other,
        }
    }

    if !is_ready() {
        return DropdownOutcome::Failed;
    }
    let screen_carrier_x2 = grid_rect.left + (carrier_rel_x + 12).min(max_safe_x);
    if verified_hardware_click(pm_pid, grid_hwnd, screen_carrier_x2, screen_carrier_y) {
        let (inp2, pop2) = wait_for_inplace_or_popup(240);
        if !pop2.0.is_null() {
            return DropdownOutcome::Opened(pop2);
        }
        if !inp2.0.is_null() {
            match click_inplace_hw(inp2) {
                DropdownOutcome::Failed => {}
                other => return other,
            }
        }
    }

    if is_ready() && verified_hardware_click(pm_pid, grid_hwnd, screen_arrow_x, screen_carrier_y) {
        let p = wait_for_popup(260);
        if !p.0.is_null() {
            return DropdownOutcome::Opened(p);
        }
    }

    if is_ready() && is_pid_foreground(pm_pid) {
        send_tagged_alt_down();
        let p = wait_for_popup(260);
        if !p.0.is_null() {
            return DropdownOutcome::Opened(p);
        }
    }

    crate::log::append(&format!(
        "carrier_dropdown: TPopupDataList did not open at ({screen_carrier_x},{screen_carrier_y}) arrow=({screen_arrow_x},{screen_carrier_y})"
    ));
    DropdownOutcome::Failed
}

/// Switches the active row's Carrier cell in PostalMate's Drop-Off `TDBGrid` from
/// `Auto-Detect` to `UPS`, then verifies and accepts PostalMate's `#32770` `"Confirm"` dialog.
fn set_active_row_carrier_to_ups(
    pm_pid: u32,
    drop_hwnd: HWND,
    grid_hwnd: HWND,
    tracking_edit_hwnd: HWND,
    app_hwnd: HWND,
    start_ratio: f32,
    end_ratio: f32,
) -> bool {
    if !app_hwnd.0.is_null()
        && unsafe { IsWindow(app_hwnd).as_bool() && IsWindowVisible(app_hwnd).as_bool() }
    {
        hide_window(app_hwnd);
        thread::sleep(Duration::from_millis(30));
    }

    let popup =
        match open_carrier_dropdown(pm_pid, drop_hwnd, grid_hwnd, start_ratio, end_ratio, true) {
            DropdownOutcome::AlreadyUps => {
                crate::log::append("auto_ups: row carrier is already UPS");
                return true;
            }
            DropdownOutcome::Opened(p) => p,
            DropdownOutcome::Failed => return false,
        };

    if !select_ups_from_popup(pm_pid, popup) {
        crate::log::append("auto_ups: failed to select UPS row from popup");
        return false;
    }

    // Wait for PostalMate's verified "#32770" "Confirm" warning dialog and click "&Yes".
    let mut confirmed = wait_and_accept_ups_confirm_dialog(pm_pid, drop_hwnd, 800);

    // If the popup closed without triggering validation yet, focus TrackingEdit to commit.
    if !confirmed
        && unsafe { IsWindowEnabled(drop_hwnd).as_bool() }
        && !tracking_edit_hwnd.0.is_null()
        && unsafe { IsWindow(tracking_edit_hwnd).as_bool() }
    {
        focus_control(drop_hwnd, tracking_edit_hwnd);
        confirmed = wait_and_accept_ups_confirm_dialog(pm_pid, drop_hwnd, 600);
    }
    crate::log::append(&format!("auto_ups: done confirmed={confirmed}"));
    true
}

fn select_ups_from_popup(pm_pid: u32, popup: HWND) -> bool {
    // Allow TPopupDataList to finish its initial paint before PrintWindow measures Row 0.
    thread::sleep(Duration::from_millis(25));
    if unsafe { !IsWindow(popup).as_bool() || !IsWindowVisible(popup).as_bool() } {
        return false;
    }

    let wait_popup_closed = |max_ms: u64| -> bool {
        let deadline = Instant::now() + Duration::from_millis(max_ms);
        while Instant::now() < deadline {
            if unsafe { !IsWindow(popup).as_bool() || !IsWindowVisible(popup).as_bool() } {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        unsafe { !IsWindow(popup).as_bool() || !IsWindowVisible(popup).as_bool() }
    };

    if let Some(pr) = get_window_rect(popup) {
        let pw = (pr.right - pr.left).max(1);
        let ph = (pr.bottom - pr.top).max(1);
        let ups_rel_y = find_ups_row_rel_y(popup, pr);
        let rel_x = 45.min((pw / 2).max(10));

        crate::log::append(&format!(
            "auto_ups: selecting UPS at rel=({rel_x},{ups_rel_y}) inside popup ({},{},{pw}x{ph})",
            pr.left, pr.top
        ));

        // Tier 1: Zero-cursor direct client click on TPopupDataList (converted via ScreenToClient).
        let mut client_pt = POINT {
            x: pr.left + rel_x,
            y: pr.top + ups_rel_y,
        };
        if unsafe { ScreenToClient(popup, &mut client_pt).as_bool() }
            && client_click_hwnd(popup, client_pt.x, client_pt.y, 150)
            && wait_popup_closed(160)
        {
            return true;
        }

        // Tier 2: Verified occlusion-checked hardware click on TPopupDataList.
        if let Some(fresh_pr) = get_window_rect(popup) {
            if verified_hardware_click(
                pm_pid,
                popup,
                fresh_pr.left + rel_x,
                fresh_pr.top + ups_rel_y,
            ) && wait_popup_closed(200)
            {
                return true;
            }
        }
    }

    // Tier 3: Keyboard fallback ONLY while popup is still visibly open and PostalMate is active.
    if unsafe { IsWindow(popup).as_bool() && IsWindowVisible(popup).as_bool() }
        && is_pid_foreground(pm_pid)
    {
        send_tagged_key(VK_DOWN);
        thread::sleep(Duration::from_millis(35));
        send_tagged_key(VK_RETURN);
        return wait_popup_closed(200);
    }

    unsafe { !IsWindow(popup).as_bool() || !IsWindowVisible(popup).as_bool() }
}

/// Pure detector for row 1 (`UPS`) inside a captured `TPopupDataList` BGRA image by locating
/// Windows selection blue (`#0078D7`) of row 0 (`Auto-detect`).
fn find_ups_row_in_bgra(bgra: &[u8], w: i32, h: i32) -> Option<i32> {
    if w < 40 || h < 40 || bgra.len() < (w * h * 4) as usize {
        return None;
    }
    let x_start = 10.min(w - 1);
    let x_end = (w - 22).clamp(x_start + 1, w);
    let mut blue_top: Option<i32> = None;
    let mut blue_bot: Option<i32> = None;

    for y in 0..h.min(72) {
        let mut blue_px = 0i32;
        for x in x_start..x_end {
            let idx = ((y * w + x) * 4) as usize;
            let b = bgra[idx] as i32;
            let g = bgra[idx + 1] as i32;
            let r = bgra[idx + 2] as i32;
            if b > 160 && b - r > 80 && g > 70 {
                blue_px += 1;
            }
        }
        if blue_px >= (x_end - x_start) / 3 {
            if blue_top.is_none() {
                blue_top = Some(y);
            }
            blue_bot = Some(y);
        } else if blue_top.is_some() {
            break;
        }
    }

    if let (Some(t), Some(b)) = (blue_top, blue_bot) {
        let row_h = (b - t + 1).clamp(16, 48);
        if t <= 10 {
            return Some((b + 1 + row_h / 2).min(h - 4));
        }
    }
    None
}

fn find_ups_row_rel_y(popup: HWND, popup_rect: RECT) -> i32 {
    let w = popup_rect.right - popup_rect.left;
    let h = popup_rect.bottom - popup_rect.top;
    let fallback = ((h - 2) * 3 / 14).clamp(24, (h - 6).max(24));

    for attempt in 0..2 {
        if let Some(bgra) = capture_window_bgra(popup, w, h) {
            if let Some(y) = find_ups_row_in_bgra(&bgra, w, h) {
                return y;
            }
        }
        if attempt == 0 {
            thread::sleep(Duration::from_millis(25));
        }
    }
    fallback
}

/// Polls up to `timeout_ms` for PostalMate's `#32770` `"Confirm"` TaskDialog when changing
/// a non-1Z row from `Auto-Detect` to `UPS`, verifies via UIA that it is NOT a Delete/Close
/// confirmation, and clicks `&Yes`.
fn wait_and_accept_ups_confirm_dialog(pm_pid: u32, drop_hwnd: HWND, timeout_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if let Some((dlg, yes_btn)) = find_ups_confirm_dialog(pm_pid, drop_hwnd) {
            if let Some(body) = read_dialog_uia_text(dlg) {
                if !is_ups_confirm_dialog_text(&body) {
                    crate::log::append(&format!(
                        "auto_ups: skipped unrelated Confirm dialog: {body}"
                    ));
                    return false;
                }
            }
            return click_task_dialog_button(dlg, yes_btn);
        }
        thread::sleep(Duration::from_millis(25));
    }
    false
}

/// Reliably clicks a Win32 `Button` hosted inside a Windows TaskDialog (`#32770` +
/// `DirectUIHWND` + `CtrlNotifySink`), even when the dialog is not currently foreground.
fn click_task_dialog_button(dlg: HWND, btn: HWND) -> bool {
    let is_closed = || unsafe { !IsWindow(dlg).as_bool() || !IsWindowVisible(dlg).as_bool() };
    let wait_closed = |ms: u64| -> bool {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            if is_closed() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        is_closed()
    };

    if is_closed() {
        return true;
    }

    // Attempt 1: standard BM_CLICK.
    if click_button_hwnd(btn) && wait_closed(100) {
        return true;
    }

    // Attempt 2: direct client-area click at the button's true center (works when inactive).
    if !is_closed() {
        if let Some(cr) = get_client_rect(btn) {
            let cx = ((cr.right - cr.left) / 2).max(2);
            let cy = ((cr.bottom - cr.top) / 2).max(2);
            if client_click_hwnd(btn, cx, cy, 150) && wait_closed(120) {
                return true;
            }
        }
    }

    // Attempt 3: briefly activate dialog, send BM_CLICK, and restore previous foreground window.
    if is_closed() {
        return true;
    }
    let prev_fg = unsafe { GetForegroundWindow() };
    bring_window_to_front(dlg);
    thread::sleep(Duration::from_millis(30));
    let _ = click_button_hwnd(btn);
    let closed = wait_closed(250);
    if !prev_fg.0.is_null() && prev_fg != dlg && unsafe { IsWindow(prev_fg).as_bool() } {
        bring_window_to_front(prev_fg);
    }
    closed
}

fn find_ups_confirm_dialog(pm_pid: u32, drop_hwnd: HWND) -> Option<(HWND, HWND)> {
    if unsafe { IsWindowEnabled(drop_hwnd).as_bool() } {
        return None;
    }

    for h in enum_process_top_windows(pm_pid, true) {
        if h == drop_hwnd {
            break;
        }
        if unsafe { !IsWindowEnabled(h).as_bool() } || get_class_name(h) != "#32770" {
            continue;
        }
        if !normalize_caption(&get_window_text_safe(h)).eq_ignore_ascii_case("Confirm") {
            continue;
        }

        let mut has_direct_ui = false;
        let mut yes_btn = HWND(std::ptr::null_mut());
        let mut has_no_btn = false;

        for child in enum_child_windows(h) {
            if unsafe { !IsWindowVisible(child).as_bool() } {
                continue;
            }
            let cls = get_class_name(child);
            if cls == "DirectUIHWND" {
                has_direct_ui = true;
            } else if cls == "Button" {
                let txt = normalize_caption(&get_window_text_safe(child));
                if txt.eq_ignore_ascii_case("Yes") {
                    yes_btn = child;
                } else if txt.eq_ignore_ascii_case("No") {
                    has_no_btn = true;
                }
            }
        }

        if has_direct_ui && !yes_btn.0.is_null() && has_no_btn {
            return Some((h, yes_btn));
        }
    }
    None
}

/// Translates a `WH_KEYBOARD_LL` virtual key + scan code into its exact Unicode text using
/// live `GetAsyncKeyState(VK_SHIFT)` and `GetKeyState(VK_CAPITAL)` state.
pub fn translate_vk_to_string(vk: u32, scan_code: u32) -> Option<String> {
    let mut state = [0u8; 256];
    unsafe {
        if (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 {
            state[VK_SHIFT.0 as usize] = 0x80;
        }
        if (GetKeyState(VK_CAPITAL.0 as i32) as u16 & 0x0001) != 0 {
            state[VK_CAPITAL.0 as usize] = 0x01;
        }
        if (GetKeyState(VK_NUMLOCK.0 as i32) as u16 & 0x0001) != 0 {
            state[VK_NUMLOCK.0 as usize] = 0x01;
        }
        let layout = GetKeyboardLayout(0);
        let mut buf = [0u16; 8];
        let count = ToUnicodeEx(vk, scan_code, &state, &mut buf, 0x0004, layout);
        if count > 0 {
            let s = String::from_utf16_lossy(&buf[..count as usize]);
            if !s.is_empty() && !s.chars().all(|c| c.is_control()) {
                return Some(s);
            }
        }
    }
    None
}

fn can_open_dropoff_from_home(
    dropoff_open: bool,
    main_ship_visible: bool,
    main_ship_window: isize,
    shipping_screen_open: bool,
    modal_over_main_ship: bool,
) -> bool {
    !dropoff_open
        && main_ship_visible
        && main_ship_window != 0
        && !shipping_screen_open
        && !modal_over_main_ship
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_bgra(w: i32, h: i32, val: u8) -> Vec<u8> {
        vec![val; (w * h * 4) as usize]
    }

    fn set_px(bgra: &mut [u8], w: i32, x: i32, y: i32, r: u8, g: u8, b: u8) {
        let idx = ((y * w + x) * 4) as usize;
        bgra[idx] = b;
        bgra[idx + 1] = g;
        bgra[idx + 2] = r;
        bgra[idx + 3] = 255;
    }

    #[test]
    fn ignored_auxiliary_classes_cover_tooltips_hints_and_shadows_only() {
        assert!(is_ignored_auxiliary_class("THintWindow"));
        assert!(is_ignored_auxiliary_class("SysShadow"));
        assert!(is_ignored_auxiliary_class("tooltips_class32"));
        assert!(is_ignored_auxiliary_class("#32768"));
        assert!(is_ignored_auxiliary_class("TBalloonHint"));

        assert!(!is_ignored_auxiliary_class("#32770"));
        assert!(!is_ignored_auxiliary_class("TFormPMReceiptPrintConfirm"));
        assert!(!is_ignored_auxiliary_class("TFormOnlineError"));
        assert!(!is_ignored_auxiliary_class("TFormShipmentVoid"));
    }

    #[test]
    fn ups_access_point_upload_error_matcher_is_strict() {
        assert!(is_ups_access_point_upload_error(
            "UPS Access Point™ upload failed. Please enter the following tracking numbers into the UPS Access Point™ website to receive credit:\r\nTEST123"
        ));
        assert!(!is_ups_access_point_upload_error(
            "A package with this tracking number has already been recorded."
        ));
        assert!(!is_ups_access_point_upload_error(
            "Printer offline or out of paper."
        ));
    }

    #[test]
    fn ups_confirm_dialog_matcher_accepts_ups_warning_and_rejects_delete_or_discard() {
        assert!(is_ups_confirm_dialog_text(
            "Confirm This does not appear to be a valid tracking number for UPS. Continue? Yes No"
        ));
        assert!(!is_ups_confirm_dialog_text(
            "Confirm Are you sure you want to delete this item? Yes No"
        ));
        assert!(!is_ups_confirm_dialog_text(
            "Confirm Discard unsaved drop-off packages? Yes No"
        ));
        assert!(!is_ups_confirm_dialog_text(
            "Confirm Void this UPS shipment? Yes No"
        ));
    }

    #[test]
    fn open_dropoff_only_allowed_from_home_screen_never_mid_shipment() {
        assert!(can_open_dropoff_from_home(
            false, true, 0x1000, false, false
        ));
        assert!(!can_open_dropoff_from_home(
            false, false, 0x1000, true, false
        ));
        assert!(!can_open_dropoff_from_home(
            false, true, 0x1000, true, false
        ));
        assert!(!can_open_dropoff_from_home(
            false, true, 0x1000, false, true
        ));
        assert!(!can_open_dropoff_from_home(
            true, true, 0x1000, false, false
        ));
        assert!(!can_open_dropoff_from_home(false, true, 0, false, false));
    }

    #[test]
    fn indicator_detector_ignores_gridlines_and_finds_bottom_rows_beyond_340px() {
        let w = 100;
        let h = 420;
        let mut bgra = blank_bgra(w, h, 240);

        // Draw dark horizontal row divider lines every 28px spanning the entire gutter.
        for row_y in (58..h).step_by(28) {
            for x in 0..35 {
                set_px(&mut bgra, w, x, row_y, 30, 30, 30);
            }
        }

        // Draw a compact `►` triangle centered at y = 376 (well beyond the old 340px cap!).
        for dy in -4..=4_i32 {
            let width = 6 - dy.abs();
            for dx in 0..width {
                set_px(&mut bgra, w, 14 + dx, 376 + dy, 0, 0, 0);
            }
        }

        let detected = find_indicator_row_in_bgra(&bgra, w, h).expect("should detect triangle");
        assert!(
            (detected - 376).abs() <= 1,
            "expected centroid ~376, got {detected}"
        );
    }

    #[test]
    fn tss_checkbox_classifier_distinguishes_unpainted_unchecked_and_checked() {
        let w = 120;
        let h = 28;

        // Completely blank/unpainted frame -> None (must not misread as unchecked!)
        let blank = blank_bgra(w, h, 255);
        assert_eq!(classify_tss_checkbox_bgra(&blank, w, h), None);
        let zeroed = blank_bgra(w, h, 0);
        assert_eq!(classify_tss_checkbox_bgra(&zeroed, w, h), None);

        // Painted unchecked box: crisp outer border at x=2..22, y=2..22, light interior.
        let mut unchecked = blank_bgra(w, h, 245);
        for i in 2..=22 {
            set_px(&mut unchecked, w, i, 2, 120, 120, 120);
            set_px(&mut unchecked, w, i, 22, 120, 120, 120);
            set_px(&mut unchecked, w, 2, i, 120, 120, 120);
            set_px(&mut unchecked, w, 22, i, 120, 120, 120);
        }
        assert_eq!(classify_tss_checkbox_bgra(&unchecked, w, h), Some(false));

        // Checked box: dark checkmark strokes inside x=6..18, y=6..18.
        let mut checked = unchecked.clone();
        for k in 0..8 {
            set_px(&mut checked, w, 7 + k, 12 + (k / 2), 0, 0, 0);
            set_px(&mut checked, w, 7 + k, 13 + (k / 2), 0, 0, 0);
            set_px(&mut checked, w, 12 + k, 16 - k, 0, 0, 0);
            set_px(&mut checked, w, 12 + k, 17 - k, 0, 0, 0);
        }
        assert_eq!(classify_tss_checkbox_bgra(&checked, w, h), Some(true));
    }

    #[test]
    fn ups_popup_row_detector_finds_row_1_below_blue_auto_detect_highlight() {
        let w = 210;
        let h = 163;
        let mut bgra = blank_bgra(w, h, 255);
        // Row 0 highlighted in Windows selection blue (#0078D7) at y=2..24 (row_h = 23).
        for y in 2..=24 {
            for x in 2..190 {
                set_px(&mut bgra, w, x, y, 0, 120, 215);
            }
        }
        // Row 1 ("UPS") sits immediately below y=24 -> center around 25 + 11 = 36.
        assert_eq!(find_ups_row_in_bgra(&bgra, w, h), Some(36));
    }
}
