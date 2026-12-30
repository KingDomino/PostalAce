//! Shared Win32 process/window inspection helpers and the hardened auto-clicking engine
//! used across PostalMate (`bridge.rs`), PMTools (`pmtools.rs`), and CashMate (`cashmate.rs`).
//!
//! Design principles for reliable auto-clicking:
//! 1. **Prefer direct window messages (`BM_CLICK`, `WM_LBUTTONDOWN`/`WM_LBUTTONUP` in
//!    client coordinates) over physical cursor hijacking.** Direct messages never move
//!    the user's mouse, cannot hit occluding windows, and cannot turn into a drag/box
//!    selection if the user nudges the mouse.
//! 2. **When hardware input is genuinely required** (e.g. a Delphi popup that ignores
//!    posted mouse messages), **verify everything before firing**:
//!    - Wait briefly for the user to release any mouse button or modifier (`Shift`/`Ctrl`/`Alt`);
//!      abort cleanly if the user is actively clicking/dragging/holding modifiers.
//!    - Verify via `WindowFromPoint` that the target screen coordinate actually hits the
//!      intended window (or a child of the intended form) — NEVER click an occluded point.
//!    - Use atomic virtual-desktop absolute `SendInput` locking BOTH `LEFTDOWN` and `LEFTUP`
//!      to the exact same normalized `(nx, ny)` coordinates so mouse drift can never create
//!      a drag / marquee box selection, then restore the user's cursor position.

use std::mem::{size_of, zeroed};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, BOOL, HWND, LPARAM, POINT, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WPARAM,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, IsWindowEnabled, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, VIRTUAL_KEY,
    VK_CONTROL, VK_DOWN, VK_LBUTTON, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsChild, IsHungAppWindow, IsWindow, IsWindowVisible, PostMessageW,
    SendMessageTimeoutW, SetCursorPos, WindowFromPoint, GA_ROOT, GWL_EXSTYLE, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    WM_GETTEXT, WM_LBUTTONDOWN, WM_LBUTTONUP, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

pub const SYNTHETIC_TAG: usize = 0x5050_524F; // "PPRO"
pub const BM_GETCHECK: u32 = 0x00F0;
pub const BM_CLICK: u32 = 0x00F5;
pub const BST_CHECKED: usize = 1;
pub const MK_LBUTTON: usize = 0x0001;
pub const CROSS_PROC_TIMEOUT_MS: u32 = 50;

/// RAII COM apartment initializer that cleanly handles `RPC_E_CHANGED_MODE` (where the
/// thread is already initialized in another apartment and must NOT be uninitialized).
pub struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    pub fn init(coinit: COINIT) -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, coinit) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(format!("COM initialization failed ({hr:?})"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

#[inline]
pub fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut std::ffi::c_void)
}

pub fn get_window_rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r).is_ok() }.then_some(r)
}

pub fn get_client_rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetClientRect(h, &mut r).is_ok() }.then_some(r)
}

pub fn get_class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(h, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

pub fn get_window_text_local(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(h, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

/// Timeout-safe cross-process window text reader. Uses `SendMessageTimeoutW` with
/// `SMTO_ABORTIFHUNG` so a busy/closing target app can NEVER stall our worker or hook.
pub fn get_window_text_safe(h: HWND) -> String {
    if h.0.is_null() || unsafe { !IsWindow(h).as_bool() } {
        return String::new();
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    if pid == std::process::id() {
        return get_window_text_local(h);
    }
    if unsafe { IsHungAppWindow(h).as_bool() } {
        return String::new();
    }
    let mut buf = [0u16; 512];
    let mut copied: usize = 0;
    let res = unsafe {
        SendMessageTimeoutW(
            h,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            CROSS_PROC_TIMEOUT_MS,
            Some(&mut copied),
        )
    };
    if res.0 == 0 || copied == 0 {
        String::new()
    } else {
        let n = copied.min(buf.len().saturating_sub(1));
        String::from_utf16_lossy(&buf[..n])
    }
}

pub fn send_msg_timeout(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<usize> {
    send_msg_timeout_ms(h, msg, wp, lp, CROSS_PROC_TIMEOUT_MS)
}

pub fn send_msg_timeout_ms(
    h: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    timeout_ms: u32,
) -> Option<usize> {
    if h.0.is_null() || unsafe { !IsWindow(h).as_bool() || IsHungAppWindow(h).as_bool() } {
        return None;
    }
    let mut out: usize = 0;
    let res = unsafe {
        SendMessageTimeoutW(
            h,
            msg,
            wp,
            lp,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            timeout_ms,
            Some(&mut out),
        )
    };
    (res.0 != 0).then_some(out)
}

pub fn is_checkbox_checked_safe(h: HWND) -> bool {
    send_msg_timeout(h, BM_GETCHECK, WPARAM(0), LPARAM(0)) == Some(BST_CHECKED)
}

pub fn normalize_caption(raw: &str) -> String {
    raw.replace('&', "")
        .replace("\r\n", " ")
        .replace('\n', " ")
        .trim()
        .to_string()
}

pub fn is_non_modal_overlay_window(h: HWND) -> bool {
    let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
    (ex & WS_EX_TRANSPARENT.0) != 0 || (ex & WS_EX_NOACTIVATE.0) != 0
}

pub fn is_pid_foreground(target_pid: u32) -> bool {
    if target_pid == 0 {
        return false;
    }
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return false;
    }
    let mut fg_pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
    }
    fg_pid == target_pid
}

/// Returns all PIDs whose executable filename matches `exe_name` (ASCII case-insensitive).
pub fn find_pids_by_exe_name(exe_name: &str) -> Vec<u32> {
    find_pids_matching(|name| name.eq_ignore_ascii_case(exe_name))
}

/// Returns all PIDs whose executable filename satisfies `pred`.
pub fn find_pids_matching(mut pred: impl FnMut(&str) -> bool) -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if pred(&name) {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    pids
}

pub fn enum_process_top_windows(target_pid: u32, visible_only: bool) -> Vec<HWND> {
    struct Ctx {
        pid: u32,
        visible_only: bool,
        out: Vec<HWND>,
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        if ctx.visible_only && !IsWindowVisible(h).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == ctx.pid {
            ctx.out.push(h);
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        pid: target_pid,
        visible_only,
        out: Vec::new(),
    };
    let _ = unsafe { EnumWindows(Some(cb), LPARAM((&mut ctx as *mut Ctx) as isize)) };
    ctx.out
}

pub fn enum_child_windows(parent: HWND) -> Vec<HWND> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<HWND>);
        out.push(h);
        BOOL(1)
    }
    let mut out = Vec::new();
    let _ = unsafe {
        EnumChildWindows(
            parent,
            Some(cb),
            LPARAM((&mut out as *mut Vec<HWND>) as isize),
        )
    };
    out
}

/// Returns `true` when `target_raw` is disabled OR another enabled non-auxiliary top-level
/// window of `pid` sits above `target_raw` in Z-order (ignoring any HWNDs in `allowed_raws`).
pub fn has_blocking_modal_over(
    pid: u32,
    target_raw: isize,
    allowed_raws: &[isize],
    is_ignored_class: fn(&str) -> bool,
) -> bool {
    if pid == 0 || target_raw == 0 {
        return false;
    }
    let target = hwnd(target_raw);
    if unsafe { !IsWindow(target).as_bool() || !IsWindowVisible(target).as_bool() } {
        return false;
    }
    if unsafe { !IsWindowEnabled(target).as_bool() } {
        return true;
    }
    for h in enum_process_top_windows(pid, true) {
        let raw = h.0 as isize;
        if raw == target_raw {
            break;
        }
        if allowed_raws.contains(&raw) {
            continue;
        }
        if unsafe { !IsWindowEnabled(h).as_bool() } {
            continue;
        }
        if is_non_modal_overlay_window(h) {
            continue;
        }
        let cls = get_class_name(h);
        if is_ignored_class(&cls) {
            continue;
        }
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Hardened Auto-Clicking Engine
// ---------------------------------------------------------------------------

#[inline]
pub fn is_vk_down(vk: VIRTUAL_KEY) -> bool {
    (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000) != 0
}

/// Returns `true` if the user is currently pressing any mouse button or modifier key
/// (`Shift`, `Ctrl`, `Alt`) that would alter or collide with an automated click.
pub fn is_user_mouse_or_modifier_held() -> bool {
    is_vk_down(VK_LBUTTON)
        || is_vk_down(VK_RBUTTON)
        || is_vk_down(VK_MBUTTON)
        || is_vk_down(VK_SHIFT)
        || is_vk_down(VK_CONTROL)
        || is_vk_down(VK_MENU)
}

/// Waits up to `max_wait` for physical mouse buttons and modifier keys (`Shift`/`Ctrl`/`Alt`)
/// to be released. Returns `true` once clear, or `false` if the user is still holding input.
pub fn wait_for_user_input_idle(max_wait: Duration) -> bool {
    let deadline = Instant::now() + max_wait;
    while is_user_mouse_or_modifier_held() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(12));
    }
    true
}

/// Clicks a standard Win32 button/checkbox via `PostMessageW(BM_CLICK)` only after
/// verifying the handle is live, visible, and enabled. Never moves the cursor.
pub fn click_button_hwnd(btn: HWND) -> bool {
    if btn.0.is_null()
        || unsafe {
            !IsWindow(btn).as_bool()
                || !IsWindowVisible(btn).as_bool()
                || !IsWindowEnabled(btn).as_bool()
        }
    {
        return false;
    }
    unsafe { PostMessageW(btn, BM_CLICK, WPARAM(0), LPARAM(0)).is_ok() }
}

/// Sends a direct client-coordinate left click (`WM_LBUTTONDOWN` + `WM_LBUTTONUP`) straight
/// to `target` via `SendMessageTimeoutW`. Never moves the physical mouse cursor, cannot hit
/// occluding windows, and cannot accidentally drag/box-select.
pub fn client_click_hwnd(target: HWND, cx: i32, cy: i32, timeout_ms: u32) -> bool {
    if target.0.is_null()
        || unsafe {
            !IsWindow(target).as_bool()
                || !IsWindowVisible(target).as_bool()
                || !IsWindowEnabled(target).as_bool()
                || IsHungAppWindow(target).as_bool()
        }
    {
        return false;
    }
    let Some(cr) = get_client_rect(target) else {
        return false;
    };
    if cr.right <= cr.left || cr.bottom <= cr.top {
        return false;
    }
    if cx < cr.left || cx >= cr.right || cy < cr.top || cy >= cr.bottom {
        return false;
    }
    let lp = make_lparam(cx, cy);
    let ok1 =
        send_msg_timeout_ms(target, WM_LBUTTONDOWN, WPARAM(MK_LBUTTON), lp, timeout_ms).is_some();
    if !ok1 {
        return false;
    }
    send_msg_timeout_ms(target, WM_LBUTTONUP, WPARAM(0), lp, timeout_ms).is_some()
}

/// Packs `(x, y)` client coordinates into a Win32 `LPARAM` (`MAKELPARAM`).
#[inline]
pub fn make_lparam(x: i32, y: i32) -> LPARAM {
    LPARAM((((y & 0xFFFF) << 16) | (x & 0xFFFF)) as isize)
}

/// Verifies that the screen point `(screen_x, screen_y)` currently hits a window belonging
/// to `expected_pid`, and (when `expected_target` is non-null) hits `expected_target`, one
/// of its children, or shares its root ancestor. Prevents clicking through to an occluding
/// window, modal, or different application.
pub fn is_screen_point_unoccluded(
    expected_pid: u32,
    expected_target: HWND,
    screen_x: i32,
    screen_y: i32,
) -> bool {
    let hit = unsafe {
        WindowFromPoint(POINT {
            x: screen_x,
            y: screen_y,
        })
    };
    if hit.0.is_null() {
        return false;
    }
    let mut hit_pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hit, Some(&mut hit_pid));
    }
    if hit_pid != expected_pid {
        return false;
    }
    if expected_target.0.is_null() {
        return true;
    }
    if hit == expected_target || unsafe { IsChild(expected_target, hit).as_bool() } {
        return true;
    }
    let hit_root = unsafe { GetAncestor(hit, GA_ROOT) };
    let exp_root = unsafe { GetAncestor(expected_target, GA_ROOT) };
    !hit_root.0.is_null() && hit_root == exp_root
}

/// Converts virtual-desktop screen pixel `(x, y)` into Win32 `SendInput` normalized
/// `[0, 65535]` coordinates for `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`.
/// Works accurately across single-monitor and multi-monitor (including negative-origin)
/// Windows layouts.
pub fn to_virtual_desktop_abs(x: i32, y: i32, vx: i32, vy: i32, vw: i32, vh: i32) -> (i32, i32) {
    let w = vw.max(1) as i64;
    let h = vh.max(1) as i64;
    let nx = (((x as i64 - vx as i64) * 65536 + 32768) / w).clamp(0, 65535) as i32;
    let ny = (((y as i64 - vy as i64) * 65536 + 32768) / h).clamp(0, 65535) as i32;
    (nx, ny)
}

/// Performs a safety-verified, coordinate-locked hardware click ONLY as a fallback when
/// direct window messages are not accepted by a custom control.
///
/// Guarantees:
/// - Aborts if `expected_target` is invalid, hidden, disabled, or hung.
/// - Waits up to 220ms for user mouse buttons / modifiers (`Shift`/`Ctrl`/`Alt`) to clear;
///   aborts if the user is still actively holding input.
/// - Aborts if `WindowFromPoint(screen_x, screen_y)` does not hit `expected_target` /
///   `expected_pid` (never clicks an occluding window).
/// - Locks BOTH `LEFTDOWN` and `LEFTUP` to the exact same absolute virtual-desktop
///   coordinate `(nx, ny)` so mouse drift can never create a drag or box selection.
/// - Restores the user's original cursor position immediately after `LEFTUP`.
pub fn verified_hardware_click(
    expected_pid: u32,
    expected_target: HWND,
    screen_x: i32,
    screen_y: i32,
) -> bool {
    if !expected_target.0.is_null()
        && unsafe {
            !IsWindow(expected_target).as_bool()
                || !IsWindowVisible(expected_target).as_bool()
                || !IsWindowEnabled(expected_target).as_bool()
                || IsHungAppWindow(expected_target).as_bool()
        }
    {
        return false;
    }

    if !wait_for_user_input_idle(Duration::from_millis(220)) {
        crate::log::append("click_guard: aborted hardware click (user input/modifier held)");
        return false;
    }

    if !is_screen_point_unoccluded(expected_pid, expected_target, screen_x, screen_y) {
        crate::log::append(&format!(
            "click_guard: aborted occluded hardware click at ({screen_x},{screen_y}) for pid={expected_pid}"
        ));
        return false;
    }

    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    let (nx, ny) = to_virtual_desktop_abs(screen_x, screen_y, vx, vy, vw, vh);

    let mut prev = POINT::default();
    let had_prev = unsafe { GetCursorPos(&mut prev).is_ok() };

    let abs_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

    // Atomic [MOVE, MOVE|LEFTDOWN] batch guarantees controls receive hover/hit-test
    // updates at (nx, ny) before LEFTDOWN with zero possibility of interleaving user drift.
    unsafe {
        let down = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: nx,
                        dy: ny,
                        dwFlags: abs_flags,
                        dwExtraInfo: SYNTHETIC_TAG,
                        ..zeroed()
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: nx,
                        dy: ny,
                        dwFlags: abs_flags | MOUSEEVENTF_LEFTDOWN,
                        dwExtraInfo: SYNTHETIC_TAG,
                        ..zeroed()
                    },
                },
            },
        ];
        SendInput(&down, size_of::<INPUT>() as i32);
    }
    thread::sleep(Duration::from_millis(12));
    unsafe {
        let up = [INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    dwFlags: abs_flags | MOUSEEVENTF_LEFTUP,
                    dwExtraInfo: SYNTHETIC_TAG,
                    ..zeroed()
                },
            },
        }];
        SendInput(&up, size_of::<INPUT>() as i32);
    }

    if had_prev {
        thread::sleep(Duration::from_millis(5));
        let _ = unsafe { SetCursorPos(prev.x, prev.y) };
    }
    true
}

pub fn send_tagged_key(vk: VIRTUAL_KEY) {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        dwExtraInfo: SYNTHETIC_TAG,
                        ..zeroed()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        dwFlags: KEYEVENTF_KEYUP,
                        dwExtraInfo: SYNTHETIC_TAG,
                        ..zeroed()
                    },
                },
            },
        ];
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn send_tagged_alt_down() {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_MENU,
                        dwExtraInfo: SYNTHETIC_TAG,
                        ..zeroed()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_DOWN,
                        dwFlags: KEYEVENTF_EXTENDEDKEY,
                        dwExtraInfo: SYNTHETIC_TAG,
                        ..zeroed()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_DOWN,
                        dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                        dwExtraInfo: SYNTHETIC_TAG,
                        ..zeroed()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_MENU,
                        dwFlags: KEYEVENTF_KEYUP,
                        dwExtraInfo: SYNTHETIC_TAG,
                        ..zeroed()
                    },
                },
            },
        ];
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_desktop_abs_maps_single_and_multi_monitor_coordinates() {
        // Standard 1920x1080 primary monitor at (0, 0)
        let (x0, y0) = to_virtual_desktop_abs(0, 0, 0, 0, 1920, 1080);
        assert!(x0 <= 20 && y0 <= 40);
        let (xm, ym) = to_virtual_desktop_abs(960, 540, 0, 0, 1920, 1080);
        assert!((xm - 32768).abs() <= 40);
        assert!((ym - 32768).abs() <= 40);
        let (xe, ye) = to_virtual_desktop_abs(1919, 1079, 0, 0, 1920, 1080);
        assert!(xe >= 65450 && ye >= 65450);

        // Dual-monitor layout with left monitor at x = -1920..0, primary 0..1920 (vw = 3840)
        let (lx, ly) = to_virtual_desktop_abs(-1920, 0, -1920, 0, 3840, 1080);
        assert!(lx <= 20 && ly <= 40);
        let (mid_x, _) = to_virtual_desktop_abs(0, 540, -1920, 0, 3840, 1080);
        assert!((mid_x - 32768).abs() <= 40);
    }

    #[test]
    fn make_lparam_packs_signed_xy_cleanly() {
        let lp = make_lparam(14, 22);
        assert_eq!((lp.0 & 0xFFFF) as i16 as i32, 14);
        assert_eq!(((lp.0 >> 16) & 0xFFFF) as i16 as i32, 22);
    }
}
