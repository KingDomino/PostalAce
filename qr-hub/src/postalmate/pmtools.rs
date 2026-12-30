//! Pure Win32 + UI Automation bridge for **PMTools (`PMTools.exe`)** — specifically the
//! **PIMMS** (*Package Inventory & Mail Management Service*) **Package Check Out** tab.
//!
//! Discovery runs strictly with lightweight, timeout-safe Win32 window queries so the
//! 75 ms worker tick stays instant. When the associate clicks **Check All**, a background
//! thread checks every unchecked `CHK` box using an adaptive, closed-loop strategy:
//! 1. Zero-coordinate keyboard Space on the focused `DataGridViewCheckBoxCell` (triggers
//!    WinForms's authentic `OnCommonContentClick` / `CellValueChanged` with zero mouse
//!    coordinate, header-click, scrollbar, or double-click hazards).
//! 2. Zero-coordinate UIA native patterns (`InvokePattern` / `TogglePattern` / `LegacyIAccessible`).
//! 3. Scroll-settled, header/scrollbar-clamped, double-click-safe direct client click.
//! 4. UIA `ValuePattern::SetValue("True")` fallback.
//!
//! Once a method succeeds on the first unchecked row, it is promoted as the preferred
//! method for all remaining rows so 100+ package lists complete rapidly and cleanly.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::BSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationGridPattern,
    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationScrollItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
    ToggleState_On, TreeScope_Descendants, UIA_CheckBoxControlTypeId, UIA_GridPatternId,
    UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId, UIA_ScrollBarControlTypeId,
    UIA_ScrollItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_SPACE};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsHungAppWindow, IsWindow, IsWindowVisible,
    WM_KEYDOWN, WM_KEYUP,
};

use crate::postalmate::win32_util::{
    client_click_hwnd, enum_child_windows, enum_process_top_windows, find_pids_by_exe_name,
    get_class_name, get_client_rect, get_window_rect, get_window_text_safe,
    has_blocking_modal_over, hwnd, normalize_caption, send_msg_timeout_ms,
    wait_for_user_input_idle, ComGuard,
};

const MSG_TIMEOUT_MS: u32 = 150;

/// Live snapshot of discovered PMTools PIMMS Package Check Out controls.
#[derive(Debug, Clone, Default)]
pub struct PmToolsControls {
    pub process_id: u32,
    pub pimms_window: isize,
    pub checkout_tab_page: isize,
    pub grid: isize,
    pub release_button: isize,
    pub submit_button: isize,
    pub count_label: isize,
    pub pending_count: Option<usize>,
    pub pmb_label: Option<String>,
}

impl PmToolsControls {
    pub fn is_checkout_open(&self) -> bool {
        let win = hwnd(self.pimms_window);
        let tab = hwnd(self.checkout_tab_page);
        let grid = hwnd(self.grid);
        !win.0.is_null()
            && !tab.0.is_null()
            && !grid.0.is_null()
            && unsafe {
                IsWindow(win).as_bool()
                    && IsWindowVisible(win).as_bool()
                    && IsWindow(tab).as_bool()
                    && IsWindowVisible(tab).as_bool()
                    && IsWindow(grid).as_bool()
                    && IsWindowVisible(grid).as_bool()
            }
    }
}

/// Live atomic progress shared between the background UIA Check-All thread and the overlay.
#[derive(Debug, Default)]
pub struct CheckAllProgress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
}

impl CheckAllProgress {
    pub fn reset(&self) {
        self.done.store(0, Ordering::Relaxed);
        self.total.store(0, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> (usize, usize) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
}

/// Result summary returned when a Check-All pass completes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckAllSummary {
    pub total: usize,
    pub newly_checked: usize,
    pub already_checked: usize,
    pub failed: usize,
    pub diag: String,
}

impl CheckAllSummary {
    pub fn checked_total(&self) -> usize {
        self.newly_checked + self.already_checked
    }
}

pub struct PmToolsBridge {
    pub current: PmToolsControls,
}

impl PmToolsBridge {
    pub fn new() -> Self {
        Self {
            current: PmToolsControls::default(),
        }
    }

    pub fn reset(&mut self) {
        self.current = PmToolsControls::default();
    }

    pub fn refresh(&mut self) -> PmToolsControls {
        let pids = find_pids_by_exe_name("PMTools.exe");
        if pids.is_empty() {
            self.current = PmToolsControls::default();
            return self.current.clone();
        }

        let (pid, pimms_hwnd) = select_active_pmtools_pid(&pids);
        let mut c = PmToolsControls {
            process_id: pid,
            pimms_window: pimms_hwnd.map(|h| h.0 as isize).unwrap_or(0),
            ..Default::default()
        };

        if let Some(pimms) = pimms_hwnd {
            if unsafe { !IsHungAppWindow(pimms).as_bool() } {
                populate_checkout_controls(pimms, &mut c);
            }
        }

        self.current = c.clone();
        c
    }

    pub fn is_pmtools_foreground(&self, check_all_hwnd: HWND) -> bool {
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return false;
        }
        if !check_all_hwnd.0.is_null() && fg == check_all_hwnd {
            return true;
        }
        if self.current.process_id == 0 {
            return false;
        }
        let mut fg_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        }
        fg_pid == self.current.process_id
    }

    pub fn has_open_modal_over_pimms(&self) -> bool {
        has_blocking_modal_over(
            self.current.process_id,
            self.current.pimms_window,
            &[],
            is_ignored_aux_class,
        )
    }
}

/// Safe clickable data-cell bounds inside `dgvCheckOutList` (strictly excluding the
/// `"Top Row"` column header and any vertical/horizontal scrollbars).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DataViewport {
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
}

impl DataViewport {
    fn contains(self, x: i32, y: i32) -> bool {
        x >= self.min_x && x < self.max_x && y >= self.min_y && y < self.max_y
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckMethod {
    SpaceKey,
    UiaPattern,
    SafeClientClick,
    ValueSetTrue,
}

impl CheckMethod {
    const ALL: [Self; 4] = [
        Self::SpaceKey,
        Self::UiaPattern,
        Self::SafeClientClick,
        Self::ValueSetTrue,
    ];

    fn ordered(preferred: Option<Self>) -> [Self; 4] {
        let Some(pref) = preferred else {
            return Self::ALL;
        };
        let mut out = [pref; 4];
        let mut i = 1;
        for m in Self::ALL {
            if m != pref {
                out[i] = m;
                i += 1;
            }
        }
        out
    }

    fn tag(self) -> &'static str {
        match self {
            Self::SpaceKey => "space",
            Self::UiaPattern => "uia",
            Self::SafeClientClick => "click",
            Self::ValueSetTrue => "setval",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellOutcome {
    NewlyChecked,
    AlreadyChecked,
    Failed,
}

/// Tracks the previous safe client click so consecutive scrolled rows landing at the exact
/// same Y coordinate never trigger WinForms double-click coalescing.
#[derive(Debug, Default)]
struct ClickHistory {
    last: Option<(i32, i32, Instant)>,
    toggle_dir: i32,
}

impl ClickHistory {
    /// Returns a double-click-safe client X inside `[cell_left, cell_right)` clamped to `vp`.
    fn adjust_x(
        &mut self,
        cx: i32,
        cy: i32,
        cell_left: i32,
        cell_right: i32,
        vp: DataViewport,
    ) -> i32 {
        let mut chosen_x = cx;
        if let Some((lx, ly, at)) = self.last {
            if at.elapsed() < Duration::from_millis(550)
                && (chosen_x - lx).abs() <= 2
                && (cy - ly).abs() <= 2
            {
                self.toggle_dir = if self.toggle_dir >= 0 { -1 } else { 1 };
                let shifted = cx + self.toggle_dir * 3;
                let lo = cell_left.max(vp.min_x) + 2;
                let hi = (cell_right.min(vp.max_x) - 3).max(lo);
                chosen_x = shifted.clamp(lo, hi);
            }
        }
        self.last = Some((chosen_x, cy, Instant::now()));
        chosen_x
    }
}

/// Checks every unchecked `CHK` checkbox in PMTools's `dgvCheckOutList` grid via COM
/// UI Automation. Runs safely on a background worker thread without blocking hooks or UI.
pub fn execute_check_all_packages(
    grid_hwnd_raw: isize,
    progress: Arc<CheckAllProgress>,
) -> Result<CheckAllSummary, String> {
    progress.reset();
    let grid_hwnd = hwnd(grid_hwnd_raw);
    if !is_grid_alive(grid_hwnd) {
        return Err("Package Check Out grid is no longer open".to_string());
    }

    // Wait briefly if the user happens to hold Shift/Ctrl/Alt so WinForms DataGridView
    // never converts a normal checkbox selection into a multi-row Shift+Click range select.
    let _ = wait_for_user_input_idle(Duration::from_millis(250));

    let _com = ComGuard::init(COINIT_MULTITHREADED)?;

    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("Failed to initialize UI Automation: {e}"))?;
        let grid_el = uia
            .ElementFromHandle(grid_hwnd)
            .map_err(|e| format!("Could not attach to PMTools package grid: {e}"))?;

        let expected_rows = grid_el
            .GetCurrentPatternAs::<IUIAutomationGridPattern>(UIA_GridPatternId)
            .ok()
            .and_then(|g| g.CurrentRowCount().ok())
            .filter(|&n| n > 0)
            .map(|n| n as usize);
        if let Some(n) = expected_rows {
            progress.total.store(n, Ordering::Relaxed);
        }

        let (rows, viewport) = collect_rows_and_viewport(grid_hwnd, &uia, &grid_el)?;
        if !rows.is_empty() || expected_rows == Some(0) {
            return Ok(run_check_all_pass(grid_hwnd, &rows, viewport, &progress));
        }

        let fallback_rows = collect_rows_via_descendants(&uia, &grid_el)?;
        Ok(run_check_all_pass(
            grid_hwnd,
            &fallback_rows,
            viewport,
            &progress,
        ))
    }
}

fn is_grid_alive(grid_hwnd: HWND) -> bool {
    !grid_hwnd.0.is_null()
        && unsafe {
            IsWindow(grid_hwnd).as_bool()
                && IsWindowVisible(grid_hwnd).as_bool()
                && IsWindowEnabled(grid_hwnd).as_bool()
                && !IsHungAppWindow(grid_hwnd).as_bool()
        }
}

/// A `(checkbox_cell, optional_commit_sibling)` pair from `dgvCheckOutList`.
type CheckRow = (IUIAutomationElement, Option<IUIAutomationElement>);

/// Walks direct children of `dgvCheckOutList` in O(rows) to collect `(chk_cell, commit_sibling)`
/// AND measure exact column-header / scrollbar exclusions for `DataViewport`.
unsafe fn collect_rows_and_viewport(
    grid_hwnd: HWND,
    uia: &IUIAutomation,
    grid_el: &IUIAutomationElement,
) -> Result<(Vec<CheckRow>, DataViewport), String> {
    let client = get_client_rect(grid_hwnd).unwrap_or(RECT {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    });
    let mut viewport = DataViewport {
        min_x: client.left,
        min_y: client.top,
        max_x: client.right,
        max_y: client.bottom,
    };

    let walker = uia
        .RawViewWalker()
        .map_err(|e| format!("RawViewWalker failed: {e}"))?;

    let mut rows: Vec<(IUIAutomationElement, Option<IUIAutomationElement>)> = Vec::new();
    let mut child_opt = walker.GetFirstChildElement(grid_el).ok();
    while let Some(row_el) = child_opt {
        let next = walker.GetNextSiblingElement(&row_el).ok();

        let is_scrollbar = row_el
            .CurrentControlType()
            .is_ok_and(|ct| ct == UIA_ScrollBarControlTypeId);
        if is_scrollbar {
            if let Ok(sr) = row_el.CurrentBoundingRectangle() {
                exclude_scrollbar_from_viewport(grid_hwnd, sr, &mut viewport);
            }
            child_opt = next;
            continue;
        }

        let is_header_row = row_el
            .CurrentName()
            .is_ok_and(|n| n.to_string().eq_ignore_ascii_case("Top Row"));
        if is_header_row {
            if let Ok(hr) = row_el.CurrentBoundingRectangle() {
                let mut pt = POINT {
                    x: hr.left,
                    y: hr.bottom,
                };
                if ScreenToClient(grid_hwnd, &mut pt).as_bool() && pt.y > viewport.min_y {
                    viewport.min_y = pt.y + 1;
                }
            }
            child_opt = next;
            continue;
        }

        // Inspect up to the first 4 cells of the row to locate the CHK checkbox cell and an
        // adjacent non-checkbox sibling cell (used to trigger EndEdit commit).
        let mut chk_cell: Option<IUIAutomationElement> = None;
        let mut sibling_cell: Option<IUIAutomationElement> = None;
        let mut cell_opt = walker.GetFirstChildElement(&row_el).ok();
        let mut col_idx = 0;
        while let Some(cell) = cell_opt {
            let next_cell = walker.GetNextSiblingElement(&cell).ok();
            if chk_cell.is_none() && is_checkbox_cell(&cell) {
                chk_cell = Some(cell);
            } else if sibling_cell.is_none() {
                sibling_cell = Some(cell);
            }
            col_idx += 1;
            if (chk_cell.is_some() && sibling_cell.is_some()) || col_idx >= 4 {
                break;
            }
            cell_opt = next_cell;
        }
        if let Some(chk) = chk_cell {
            rows.push((chk, sibling_cell));
        }

        child_opt = next;
    }

    Ok((rows, viewport))
}

unsafe fn exclude_scrollbar_from_viewport(grid_hwnd: HWND, sb_rect: RECT, vp: &mut DataViewport) {
    let sb_w = sb_rect.right - sb_rect.left;
    let sb_h = sb_rect.bottom - sb_rect.top;
    if sb_w <= 0 || sb_h <= 0 {
        return;
    }
    let mut tl = POINT {
        x: sb_rect.left,
        y: sb_rect.top,
    };
    if !ScreenToClient(grid_hwnd, &mut tl).as_bool() {
        return;
    }
    if sb_h > sb_w && tl.x > vp.min_x + 40 {
        vp.max_x = vp.max_x.min(tl.x);
    } else if sb_w > sb_h && tl.y > vp.min_y + 20 {
        vp.max_y = vp.max_y.min(tl.y);
    }
}

unsafe fn collect_rows_via_descendants(
    uia: &IUIAutomation,
    grid_el: &IUIAutomationElement,
) -> Result<Vec<CheckRow>, String> {
    let walker = uia.RawViewWalker().ok();
    let cond = uia
        .CreateTrueCondition()
        .map_err(|e| format!("CreateTrueCondition failed: {e}"))?;
    let elements = grid_el
        .FindAll(TreeScope_Descendants, &cond)
        .map_err(|e| format!("FindAll failed: {e}"))?;
    let len = elements.Length().unwrap_or(0);

    let mut rows = Vec::new();
    for i in 0..len {
        if let Ok(el) = elements.GetElement(i) {
            if is_checkbox_cell(&el) {
                let sibling = walker
                    .as_ref()
                    .and_then(|w| w.GetNextSiblingElement(&el).ok());
                rows.push((el, sibling));
            }
        }
    }
    Ok(rows)
}

unsafe fn run_check_all_pass(
    grid_hwnd: HWND,
    rows: &[CheckRow],
    viewport: DataViewport,
    progress: &CheckAllProgress,
) -> CheckAllSummary {
    let total = rows.len();
    progress.total.store(total, Ordering::Relaxed);
    if total == 0 {
        return CheckAllSummary::default();
    }

    let mut summary = CheckAllSummary {
        total,
        ..Default::default()
    };
    let mut preferred: Option<CheckMethod> = None;
    let mut clicks = ClickHistory::default();
    let mut failed_indices: Vec<usize> = Vec::new();
    let mut last_commit_sibling: Option<&IUIAutomationElement> = None;

    for (idx, (cell, sibling)) in rows.iter().enumerate() {
        if !is_grid_alive(grid_hwnd) {
            summary.failed += total - idx;
            break;
        }
        let mut diag_buf = if idx == 0 { Some(String::new()) } else { None };
        match ensure_cell_checked(
            grid_hwnd,
            cell,
            sibling.as_ref(),
            viewport,
            &mut preferred,
            &mut clicks,
            diag_buf.as_mut(),
        ) {
            CellOutcome::NewlyChecked => {
                summary.newly_checked += 1;
                last_commit_sibling = sibling.as_ref();
            }
            CellOutcome::AlreadyChecked => summary.already_checked += 1,
            CellOutcome::Failed => failed_indices.push(idx),
        }
        if let Some(d) = diag_buf {
            summary.diag = d;
        }
        progress.done.store(idx + 1, Ordering::Relaxed);
    }

    // One clean retry pass over any rows that failed transiently (e.g. mid-scroll paint).
    for idx in failed_indices {
        if !is_grid_alive(grid_hwnd) {
            summary.failed += 1;
            continue;
        }
        let (cell, sibling) = &rows[idx];
        match ensure_cell_checked(
            grid_hwnd,
            cell,
            sibling.as_ref(),
            viewport,
            &mut preferred,
            &mut clicks,
            None,
        ) {
            CellOutcome::NewlyChecked => {
                summary.newly_checked += 1;
                last_commit_sibling = sibling.as_ref();
            }
            CellOutcome::AlreadyChecked => summary.already_checked += 1,
            CellOutcome::Failed => summary.failed += 1,
        }
    }

    // Ensure the final checked row commits its edit buffer before Release is clicked.
    if let Some(sib) = last_commit_sibling {
        let _ = sib.SetFocus();
    }

    summary
}

unsafe fn is_checkbox_cell(cell: &IUIAutomationElement) -> bool {
    if cell
        .CurrentControlType()
        .is_ok_and(|ct| ct == UIA_CheckBoxControlTypeId)
    {
        return true;
    }
    if cell
        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        .is_ok()
    {
        return true;
    }
    cell.CurrentName()
        .is_ok_and(|n| n.to_string().to_ascii_uppercase().starts_with("CHK "))
}

unsafe fn is_cell_checked(cell: &IUIAutomationElement) -> Option<bool> {
    if let Ok(toggle) = cell.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
    {
        if let Ok(state) = toggle.CurrentToggleState() {
            return Some(state == ToggleState_On);
        }
    }
    if let Ok(val) = cell.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
        if let Ok(v) = val.CurrentValue() {
            let s = v.to_string();
            if s.eq_ignore_ascii_case("true") {
                return Some(true);
            }
            if s.eq_ignore_ascii_case("false") {
                return Some(false);
            }
        }
    }
    None
}

unsafe fn scroll_and_settle_cell_rect(
    grid_hwnd: HWND,
    cell: &IUIAutomationElement,
    vp: DataViewport,
) -> Result<(i32, i32, i32, i32), String> {
    if let Ok(scroll) =
        cell.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
    {
        let _ = scroll.ScrollIntoView();
    }
    let _ = cell.SetFocus();

    let deadline = Instant::now() + Duration::from_millis(55);
    loop {
        let err = match cell.CurrentBoundingRectangle() {
            Ok(rect) => {
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                if w > 0 && h > 0 {
                    let mut tl = POINT {
                        x: rect.left,
                        y: rect.top,
                    };
                    let mut br = POINT {
                        x: rect.right,
                        y: rect.bottom,
                    };
                    if ScreenToClient(grid_hwnd, &mut tl).as_bool()
                        && ScreenToClient(grid_hwnd, &mut br).as_bool()
                    {
                        let cx = (tl.x + br.x) / 2;
                        let cy = (tl.y + br.y) / 2;
                        if vp.contains(cx, cy) {
                            return Ok((cx, cy, tl.x, br.x));
                        }
                        format!(
                            "outside_vp=({cx},{cy})_vp=({}..{},{}..{})",
                            vp.min_x, vp.max_x, vp.min_y, vp.max_y
                        )
                    } else {
                        "ScreenToClient_failed".to_string()
                    }
                } else {
                    format!(
                        "empty_rect=({},{},{},{})",
                        rect.left, rect.top, rect.right, rect.bottom
                    )
                }
            }
            Err(e) => format!("rect_err={e}"),
        };
        if Instant::now() >= deadline {
            return Err(err);
        }
        thread::sleep(Duration::from_millis(12));
    }
}

unsafe fn send_space_to_grid(grid_hwnd: HWND) -> bool {
    let ok1 = send_msg_timeout_ms(
        grid_hwnd,
        WM_KEYDOWN,
        WPARAM(VK_SPACE.0 as usize),
        LPARAM(0x0039_0001),
        MSG_TIMEOUT_MS,
    )
    .is_some();
    let ok2 = send_msg_timeout_ms(
        grid_hwnd,
        WM_KEYUP,
        WPARAM(VK_SPACE.0 as usize),
        LPARAM((0xC039_0001u32) as isize),
        MSG_TIMEOUT_MS,
    )
    .is_some();
    ok1 && ok2
}

unsafe fn try_uia_native_toggle(cell: &IUIAutomationElement) -> bool {
    if let Ok(toggle) = cell.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
    {
        if toggle.Toggle().is_ok() {
            return true;
        }
    }
    if let Ok(inv) = cell.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
        if inv.Invoke().is_ok() {
            return true;
        }
    }
    if let Ok(legacy) = cell.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
        UIA_LegacyIAccessiblePatternId,
    ) {
        if legacy.DoDefaultAction().is_ok() {
            return true;
        }
    }
    false
}

unsafe fn ensure_cell_checked(
    grid_hwnd: HWND,
    cell: &IUIAutomationElement,
    commit_sibling: Option<&IUIAutomationElement>,
    viewport: DataViewport,
    preferred: &mut Option<CheckMethod>,
    clicks: &mut ClickHistory,
    mut diag: Option<&mut String>,
) -> CellOutcome {
    let init_state = is_cell_checked(cell);
    if init_state == Some(true) {
        if let Some(d) = diag.as_deref_mut() {
            d.push_str("already=true");
        }
        return CellOutcome::AlreadyChecked;
    }

    let commit_edit = || {
        if let Some(sib) = commit_sibling {
            let _ = sib.SetFocus();
        }
    };

    if let Some(d) = diag.as_deref_mut() {
        d.push_str(&format!("init={init_state:?}"));
    }

    for method in CheckMethod::ordered(*preferred) {
        let attempted = match method {
            CheckMethod::SpaceKey => {
                let _ = cell.SetFocus();
                send_space_to_grid(grid_hwnd)
            }
            CheckMethod::UiaPattern => {
                let _ = cell.SetFocus();
                try_uia_native_toggle(cell)
            }
            CheckMethod::SafeClientClick => {
                match scroll_and_settle_cell_rect(grid_hwnd, cell, viewport) {
                    Ok((cx, cy, cell_l, cell_r)) => {
                        let safe_x = clicks.adjust_x(cx, cy, cell_l, cell_r, viewport);
                        client_click_hwnd(grid_hwnd, safe_x, cy, MSG_TIMEOUT_MS)
                    }
                    Err(err) => {
                        if let Some(d) = diag.as_deref_mut() {
                            d.push_str(&format!(" click_skip={err}"));
                        }
                        false
                    }
                }
            }
            CheckMethod::ValueSetTrue => {
                let _ = cell.SetFocus();
                cell.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok()
                    .is_some_and(|val| val.SetValue(&BSTR::from("True")).is_ok())
            }
        };

        if !attempted {
            continue;
        }

        commit_edit();
        let after = is_cell_checked(cell);
        if let Some(d) = diag.as_deref_mut() {
            d.push_str(&format!(" {}->after={after:?}", method.tag()));
        }
        match after {
            Some(true) => {
                *preferred = Some(method);
                return CellOutcome::NewlyChecked;
            }
            // Anti-uncheck guard: if state became unreadable (None), do NOT blindly toggle again!
            None => return CellOutcome::Failed,
            Some(false) => {}
        }
    }

    CellOutcome::Failed
}

fn populate_checkout_controls(pimms_hwnd: HWND, out: &mut PmToolsControls) {
    let mut tab_page = HWND(std::ptr::null_mut());
    for child in enum_child_windows(pimms_hwnd) {
        if unsafe { !IsWindowVisible(child).as_bool() } {
            continue;
        }
        if is_winforms_window_class(&get_class_name(child))
            && normalize_caption(&get_window_text_safe(child))
                .eq_ignore_ascii_case("Package Check Out")
        {
            tab_page = child;
            break;
        }
    }

    if tab_page.0.is_null() {
        return;
    }
    out.checkout_tab_page = tab_page.0 as isize;

    for child in enum_child_windows(tab_page) {
        if unsafe { !IsWindowVisible(child).as_bool() } {
            continue;
        }
        let cls = get_class_name(child);
        let txt = normalize_caption(&get_window_text_safe(child));

        if out.grid == 0 && is_winforms_window_class(&cls) && txt.is_empty() {
            if let Some(r) = get_window_rect(child) {
                if (r.right - r.left) >= 300 && (r.bottom - r.top) >= 120 {
                    out.grid = child.0 as isize;
                }
            }
        } else if out.release_button == 0
            && is_winforms_button_class(&cls)
            && txt.to_ascii_lowercase().contains("release to recipient")
        {
            out.release_button = child.0 as isize;
        } else if out.submit_button == 0
            && is_winforms_button_class(&cls)
            && txt.eq_ignore_ascii_case("Submit")
        {
            out.submit_button = child.0 as isize;
        } else if out.count_label == 0 && is_winforms_static_class(&cls) {
            if let Some(count) = parse_pending_item_count(&txt) {
                out.count_label = child.0 as isize;
                out.pending_count = Some(count);
                out.pmb_label = parse_pmb_label(&txt);
            }
        }
    }
}

fn select_active_pmtools_pid(pids: &[u32]) -> (u32, Option<HWND>) {
    for &pid in pids {
        for h in enum_process_top_windows(pid, true) {
            if unsafe { IsHungAppWindow(h).as_bool() } {
                continue;
            }
            if is_winforms_window_class(&get_class_name(h))
                && is_pimms_window_title(&get_window_text_safe(h))
            {
                return (pid, Some(h));
            }
        }
    }
    (pids[0], None)
}

fn is_ignored_aux_class(cls: &str) -> bool {
    cls.eq_ignore_ascii_case("SysShadow")
        || cls.eq_ignore_ascii_case("tooltips_class32")
        || cls.eq_ignore_ascii_case("MicrosoftWindowsTooltip")
        || cls == "#32768"
}

/// Returns `true` for PMTools's PIMMS window title
/// (`"Package Inventory & Mail Management Service"`).
pub fn is_pimms_window_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("package inventory") && lower.contains("mail management")
}

pub fn is_winforms_window_class(cls: &str) -> bool {
    cls.starts_with("WindowsForms10.Window.8.app.")
}

pub fn is_winforms_static_class(cls: &str) -> bool {
    cls.starts_with("WindowsForms10.Static.app.")
}

pub fn is_winforms_button_class(cls: &str) -> bool {
    cls.starts_with("WindowsForms10.Button.app.")
}

/// Parses the pending package count from PIMMS's status label, e.g.
/// `"6 inventory item(s) for PMB 305"` -> `Some(6)`.
pub fn parse_pending_item_count(text: &str) -> Option<usize> {
    let lower = text.trim().to_ascii_lowercase();
    if !lower.contains("inventory item") {
        return None;
    }
    lower.split_whitespace().next()?.parse::<usize>().ok()
}

/// Extracts the mailbox label (e.g. `"PMB 305"`) from `"6 inventory item(s) for PMB 305"`.
pub fn parse_pmb_label(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let idx = trimmed.to_ascii_lowercase().find(" for ")?;
    let rest = trimmed[idx + 5..].trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pending_item_count_and_pmb_label() {
        assert_eq!(
            parse_pending_item_count("6 inventory item(s) for PMB 305"),
            Some(6)
        );
        assert_eq!(
            parse_pending_item_count("142 inventory item(s) for PMB 104"),
            Some(142)
        );
        assert_eq!(
            parse_pending_item_count("0 inventory item(s) for PMB 305"),
            Some(0)
        );
        assert_eq!(parse_pending_item_count("Package Check Out"), None);
        assert_eq!(parse_pending_item_count(""), None);

        assert_eq!(
            parse_pmb_label("6 inventory item(s) for PMB 305").as_deref(),
            Some("PMB 305")
        );
        assert_eq!(parse_pmb_label("No items"), None);
    }

    #[test]
    fn matches_pimms_window_title_and_winforms_classes() {
        assert!(is_pimms_window_title(
            "Package Inventory & Mail Management Service"
        ));
        assert!(is_pimms_window_title(
            "Package Inventory  Mail Management Service"
        ));
        assert!(!is_pimms_window_title(
            "PMTools Workbench ver 18.8.2102  PostalAnnex"
        ));
        assert!(is_winforms_window_class(
            "WindowsForms10.Window.8.app.0.13f2da9_r3_ad1"
        ));
        assert!(is_winforms_static_class(
            "WindowsForms10.Static.app.0.13f2da9_r3_ad1"
        ));
        assert!(is_winforms_button_class(
            "WindowsForms10.Button.app.0.13f2da9_r3_ad1"
        ));
        assert!(!is_winforms_window_class("TFormDropOff"));
    }

    #[test]
    fn click_history_shifts_repeated_same_spot_clicks_inside_viewport() {
        let vp = DataViewport {
            min_x: 0,
            min_y: 25,
            max_x: 500,
            max_y: 350,
        };
        assert!(!vp.contains(19, 12)); // inside header row -> rejected!
        assert!(vp.contains(19, 34));

        let mut hist = ClickHistory::default();
        let x1 = hist.adjust_x(19, 320, 4, 34, vp);
        let x2 = hist.adjust_x(19, 320, 4, 34, vp);
        assert_eq!(x1, 19);
        assert_ne!(x2, x1);
        assert!((x2 - x1).abs() >= 3);
        assert!(vp.contains(x2, 320));
    }

    #[test]
    fn check_method_ordering_promotes_proven_method_first() {
        assert_eq!(
            CheckMethod::ordered(None),
            [
                CheckMethod::SpaceKey,
                CheckMethod::UiaPattern,
                CheckMethod::SafeClientClick,
                CheckMethod::ValueSetTrue,
            ]
        );
        assert_eq!(
            CheckMethod::ordered(Some(CheckMethod::SafeClientClick)),
            [
                CheckMethod::SafeClientClick,
                CheckMethod::SpaceKey,
                CheckMethod::UiaPattern,
                CheckMethod::ValueSetTrue,
            ]
        );
    }
}
