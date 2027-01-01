//! Zero-UAC per-user Windows self-installer, Start Menu / Desktop shortcuts, and uninstaller.
//!
//! When a release binary is launched from outside `%LOCALAPPDATA%\PostalAce\`
//! (for example from Downloads, Desktop, or a legacy `%LOCALAPPDATA%\PostalPro\`,
//! `%LOCALAPPDATA%\QR Hub\`, or `%LOCALAPPDATA%\PostalAnnexQRScanner\` installation),
//! [`handle_startup`] installs it into the canonical per-user directory, creates the
//! Start Menu shortcut, registers Add/Remove Programs (`HKCU\...\Uninstall\PostalAce`),
//! automatically removes any legacy PostalPro / QR Hub installation (stopping it if
//! running, deleting its install folder, shortcuts, and Installed Apps entry while
//! preserving `%APPDATA%\PostalPro\config.json` and `%APPDATA%\QR Hub\config.json`
//! for settings migration), launches the installed copy, and asks the caller to exit.
//! Subsequent auto-updates run `self_replace` in place so all shortcuts remain valid
//! with zero UAC prompts.

use std::path::{Path, PathBuf};

use directories::BaseDirs;

/// Full display name shown in Windows Installed Apps and shortcut tooltips.
pub const APP_DISPLAY_NAME: &str = "PostalAce";
/// Shortcut filename placed in Start Menu Programs and optionally on Desktop.
pub const SHORTCUT_FILENAME: &str = "PostalAce.lnk";
/// Directory name under `%LOCALAPPDATA%` holding the installed executable.
pub const INSTALL_DIR_NAME: &str = "PostalAce";
/// Canonical installed executable filename.
pub const INSTALLED_EXE_NAME: &str = "PostalAce.exe";
/// Per-user Uninstall registry subkey under `HKEY_CURRENT_USER`.
pub const UNINSTALL_REG_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\PostalAce";

/// Legacy PostalPro shortcut filenames automatically cleaned up when PostalAce installs.
pub const POSTAL_PRO_SHORTCUT_FILENAME: &str = "Postal Pro.lnk";
pub const POSTAL_PRO_ALT_SHORTCUT_FILENAME: &str = "PostalPro.lnk";
/// Legacy PostalPro Uninstall registry subkey automatically removed when PostalAce installs.
pub const POSTAL_PRO_UNINSTALL_REG_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\PostalPro";
/// Legacy PostalPro directory name under `%LOCALAPPDATA%`.
pub const POSTAL_PRO_INSTALL_DIR_NAME: &str = "PostalPro";
/// Legacy PostalPro executable filename.
pub const POSTAL_PRO_EXE_NAME: &str = "PostalPro.exe";

/// Redundant QR Hub shortcut filename automatically removed when PostalAce installs.
pub const QR_HUB_SHORTCUT_FILENAME: &str = "QR Hub.lnk";
/// Redundant QR Hub Uninstall registry subkey automatically removed when PostalAce installs.
pub const QR_HUB_UNINSTALL_REG_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\QRHub";
/// Redundant QR Hub directory name under `%LOCALAPPDATA%`.
pub const QR_HUB_INSTALL_DIR_NAME: &str = "QR Hub";
/// Redundant QR Hub executable filename.
pub const QR_HUB_EXE_NAME: &str = "QR Hub.exe";

/// Legacy v2.0.1 shortcut filename cleaned up on upgrade and uninstall.
pub const LEGACY_SHORTCUT_FILENAME: &str = "PostalAnnex+ Amazon QR Scanner.lnk";
/// Legacy v2.0.1 Uninstall registry subkey cleaned up on upgrade and uninstall.
pub const LEGACY_UNINSTALL_REG_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\PostalAnnexQRScanner";
/// Legacy v2.0.1 directory name under `%LOCALAPPDATA%`.
pub const LEGACY_INSTALL_DIR_NAME: &str = "PostalAnnexQRScanner";
/// Legacy v2.0.1 executable filename.
pub const LEGACY_EXE_NAME: &str = "PostalAnnexQRScanner.exe";

/// Action returned by [`handle_startup`] telling `main()` whether to run or exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupAction {
    RunApp {
        just_installed: bool,
        just_updated: bool,
    },
    Exit,
}

/// Parsed command-line installer and lifecycle flags.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CliFlags {
    pub install: bool,
    pub uninstall: bool,
    pub quiet: bool,
    pub portable: bool,
    pub show: bool,
    pub just_installed: bool,
    pub just_updated: bool,
}

/// Parses installer CLI flags from an argument iterator (skipping argv[0] or scanning all).
pub fn parse_cli_flags<I, S>(args: I) -> CliFlags
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut flags = CliFlags::default();
    for arg in args {
        match arg.as_ref().trim().to_ascii_lowercase().as_str() {
            "--install" | "/install" => flags.install = true,
            "--uninstall" | "/uninstall" => flags.uninstall = true,
            "--quiet" | "/quiet" | "/s" => flags.quiet = true,
            "--portable" | "/portable" => flags.portable = true,
            "--show" | "/show" => flags.show = true,
            "--just-installed" => flags.just_installed = true,
            "--just-updated" => flags.just_updated = true,
            _ => {}
        }
    }
    flags
}

/// Returns `true` if two filesystem paths refer to the same location under Windows semantics.
///
/// Strips `\\?\` / `//?/` extended path prefixes, normalizes `/` vs `\`, trims trailing
/// separators, and compares ASCII case-insensitively.
pub fn paths_equivalent(a: &Path, b: &Path) -> bool {
    normalize_path_for_cmp(a) == normalize_path_for_cmp(b)
}

fn normalize_path_for_cmp(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or(raw);
    stripped.trim_end_matches('\\').to_ascii_lowercase()
}

/// Returns the canonical per-user installation directory (`%LOCALAPPDATA%\PostalAce`).
pub fn install_dir() -> Option<PathBuf> {
    BaseDirs::new().map(|b| b.data_local_dir().join(INSTALL_DIR_NAME))
}

/// Returns the canonical installed executable path (`%LOCALAPPDATA%\PostalAce\PostalAce.exe`).
pub fn install_exe_path() -> Option<PathBuf> {
    install_dir().map(|dir| dir.join(INSTALLED_EXE_NAME))
}

/// Returns the legacy PostalPro installation directory (`%LOCALAPPDATA%\PostalPro`).
pub fn postal_pro_install_dir() -> Option<PathBuf> {
    BaseDirs::new().map(|b| b.data_local_dir().join(POSTAL_PRO_INSTALL_DIR_NAME))
}

/// Returns the legacy PostalPro executable path (`%LOCALAPPDATA%\PostalPro\PostalPro.exe`).
pub fn postal_pro_install_exe_path() -> Option<PathBuf> {
    postal_pro_install_dir().map(|dir| dir.join(POSTAL_PRO_EXE_NAME))
}

/// Returns the redundant standalone QR Hub installation directory (`%LOCALAPPDATA%\QR Hub`).
pub fn qr_hub_install_dir() -> Option<PathBuf> {
    BaseDirs::new().map(|b| b.data_local_dir().join(QR_HUB_INSTALL_DIR_NAME))
}

/// Returns the redundant standalone QR Hub executable path (`%LOCALAPPDATA%\QR Hub\QR Hub.exe`).
pub fn qr_hub_install_exe_path() -> Option<PathBuf> {
    qr_hub_install_dir().map(|dir| dir.join(QR_HUB_EXE_NAME))
}

/// Returns the legacy v2.0.1 installation directory (`%LOCALAPPDATA%\PostalAnnexQRScanner`).
pub fn legacy_install_dir() -> Option<PathBuf> {
    BaseDirs::new().map(|b| b.data_local_dir().join(LEGACY_INSTALL_DIR_NAME))
}

/// Returns the legacy v2.0.1 installed executable path
/// (`%LOCALAPPDATA%\PostalAnnexQRScanner\PostalAnnexQRScanner.exe`).
pub fn legacy_install_exe_path() -> Option<PathBuf> {
    legacy_install_dir().map(|dir| dir.join(LEGACY_EXE_NAME))
}

fn matches_exe_bases(exe_name: &str, bases: &[&str]) -> bool {
    let lower = exe_name.trim().to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".exe") else {
        return false;
    };
    bases.iter().any(|base| {
        if stem == *base {
            return true;
        }
        let Some(rest) = stem.strip_prefix(base) else {
            return false;
        };
        let rest = rest.trim_start();
        rest.strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Returns `true` if `exe_name` belongs to a legacy PostalPro process (`PostalPro.exe` or a
/// downloaded `PostalPro-windows-*.exe`, including browser-numbered duplicates like `(1)`).
pub fn is_legacy_postalpro_process_name(exe_name: &str) -> bool {
    const BASES: [&str; 3] = [
        "postalpro",
        "postalpro-windows-x64",
        "postalpro-windows-arm64",
    ];
    matches_exe_bases(exe_name, &BASES)
}

/// Returns `true` if `exe_name` belongs to another running PostalAce (or legacy PostalPro)
/// instance (installed exe or downloaded release binary, including browser-numbered
/// duplicates like `PostalAce-windows-x64 (1).exe`) that should be stopped when upgrading
/// from a freshly downloaded executable.
pub fn is_postalace_process_name(exe_name: &str) -> bool {
    const BASES: [&str; 3] = [
        "postalace",
        "postalace-windows-x64",
        "postalace-windows-arm64",
    ];
    matches_exe_bases(exe_name, &BASES) || is_legacy_postalpro_process_name(exe_name)
}

/// Returns `true` if `exe_name` belongs to a redundant standalone QR Hub / legacy scanner
/// executable that should be stopped before PostalAce deletes its installation folder.
pub fn is_redundant_qr_hub_process_name(exe_name: &str) -> bool {
    let trimmed = exe_name.trim();
    trimmed.eq_ignore_ascii_case("QR Hub.exe")
        || trimmed.eq_ignore_ascii_case("QR-Hub.exe")
        || trimmed.eq_ignore_ascii_case("PostalAnnexQRScanner.exe")
}

/// Removes a redundant legacy installation directory (such as `%LOCALAPPDATA%\QR Hub`)
/// unless the currently running executable lives inside it. Returns `true` if the
/// directory existed and was removed.
pub fn remove_redundant_install_dir(dir: &Path, cur_exe: &Path) -> bool {
    if !dir.exists() {
        return false;
    }
    if cur_exe
        .parent()
        .is_some_and(|parent| paths_equivalent(parent, dir))
    {
        return false;
    }
    for attempt in 0..4 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return true,
            Err(_) if attempt < 3 => {
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            Err(_) => return false,
        }
    }
    false
}

/// Returns `true` when the current process executable is already running from [`install_exe_path`].
pub fn is_running_from_install_dir() -> bool {
    let (Ok(exe), Some(dest)) = (std::env::current_exe(), install_exe_path()) else {
        return false;
    };
    paths_equivalent(&exe, &dest)
}

/// Returns `true` when this launch is an external installer/upgrade executable (for example,
/// a freshly downloaded `PostalAce-windows-x64.exe` from the website) that should stop any
/// running older PostalAce / PostalPro instance, replace `%LOCALAPPDATA%\PostalAce\PostalAce.exe`,
/// and relaunch instead of showing the "already running" notice.
pub fn should_self_install_upgrade(flags: CliFlags) -> bool {
    if flags.portable || flags.uninstall || is_running_from_install_dir() {
        return false;
    }
    !cfg!(debug_assertions) || flags.install
}

/// Removes leftover `.old*` / `.new*` update artifacts beside `exe_name` in `dir`.
pub fn cleanup_staged_binaries(dir: &Path, exe_name: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let old_prefix = format!("{exe_name}.old");
    let new_prefix = format!("{exe_name}.new");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(&old_prefix) || name_str.starts_with(&new_prefix) {
            let path = entry.path();
            for attempt in 0..4 {
                if std::fs::remove_file(&path).is_ok() || !path.exists() {
                    break;
                }
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
            }
        }
    }
}

/// Removes leftover update staging/backup binaries beside the currently running executable
/// (and inside `%LOCALAPPDATA%\PostalAce` if different). Safe to call right after the
/// single-instance mutex has been acquired so the exiting previous version's `.old.<pid>`
/// image mapping has already been released by Windows.
pub fn cleanup_old_binaries_for_current_exe() {
    if let Ok(cur_exe) = std::env::current_exe() {
        if let (Some(dir), Some(name)) = (
            cur_exe.parent(),
            cur_exe.file_name().and_then(|n| n.to_str()),
        ) {
            cleanup_staged_binaries(dir, name);
        }
    }
    if let Some(dir) = install_dir() {
        cleanup_staged_binaries(&dir, INSTALLED_EXE_NAME);
    }
}

/// Runs startup self-install, maintenance, or uninstall checks before opening the GUI window.
pub fn handle_startup() -> StartupAction {
    let flags = parse_cli_flags(std::env::args().skip(1));
    #[cfg(windows)]
    {
        win32_impl::handle_startup_windows(flags)
    }
    #[cfg(not(windows))]
    {
        if flags.uninstall {
            StartupAction::Exit
        } else {
            StartupAction::RunApp {
                just_installed: flags.just_installed,
                just_updated: flags.just_updated,
            }
        }
    }
}

/// Creates or refreshes the Start Menu shortcut pointing to the installed executable.
pub fn ensure_start_menu_shortcut() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        win32_impl::ensure_start_menu_shortcut_win()
    }
    #[cfg(not(windows))]
    {
        Err("Start Menu shortcuts are only supported on Windows.".to_string())
    }
}

/// Creates or refreshes a Desktop shortcut pointing to the installed executable (or current exe).
pub fn create_desktop_shortcut() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        win32_impl::create_desktop_shortcut_win()
    }
    #[cfg(not(windows))]
    {
        Err("Desktop shortcuts are only supported on Windows.".to_string())
    }
}

#[cfg(windows)]
mod win32_impl {
    use std::ffi::{c_void, OsString};
    use std::fs;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use windows::core::{Interface, GUID, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, BOOL, ERROR_SUCCESS, HANDLE, HWND, LPARAM, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
        WPARAM,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
        REG_SZ, REG_VALUE_TYPE,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_Startup, IShellLinkW, SHGetKnownFolderPath,
        ShellLink, KF_FLAG_CREATE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, MessageBoxW, PostMessageW, IDYES,
        MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE,
        WM_APP, WM_CLOSE,
    };

    use super::{
        install_dir, install_exe_path, is_legacy_postalpro_process_name, is_postalace_process_name,
        is_redundant_qr_hub_process_name, is_running_from_install_dir, legacy_install_dir,
        legacy_install_exe_path, paths_equivalent, postal_pro_install_dir,
        postal_pro_install_exe_path, qr_hub_install_dir, qr_hub_install_exe_path,
        remove_redundant_install_dir, CliFlags, StartupAction, APP_DISPLAY_NAME,
        INSTALLED_EXE_NAME, LEGACY_SHORTCUT_FILENAME, LEGACY_UNINSTALL_REG_SUBKEY,
        POSTAL_PRO_ALT_SHORTCUT_FILENAME, POSTAL_PRO_SHORTCUT_FILENAME,
        POSTAL_PRO_UNINSTALL_REG_SUBKEY, QR_HUB_SHORTCUT_FILENAME, QR_HUB_UNINSTALL_REG_SUBKEY,
        SHORTCUT_FILENAME, UNINSTALL_REG_SUBKEY,
    };
    use crate::config::DEFAULT_GITHUB_REPO;
    use crate::updater::CURRENT_VERSION;
    use crate::wide::to_wide_null;

    const WM_POSTALACE_GRACEFUL_EXIT: u32 = WM_APP + 0x21;

    struct ComGuard {
        should_uninitialize: bool,
    }

    impl ComGuard {
        fn init() -> Result<Self, String> {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninitialize: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninitialize: false,
                })
            } else {
                Err(format!("CoInitializeEx failed: {hr:?}"))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninitialize {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    fn known_folder_path(folder_id: &GUID) -> Result<PathBuf, String> {
        let raw = unsafe { SHGetKnownFolderPath(folder_id, KF_FLAG_CREATE, HANDLE::default()) }
            .map_err(|e| format!("SHGetKnownFolderPath failed: {e}"))?;
        // Copy out losslessly (paths may hold unpaired surrogates), then free the shell buffer.
        let path = PathBuf::from(OsString::from_wide(unsafe { raw.as_wide() }));
        unsafe { CoTaskMemFree(Some(raw.0 as *const c_void)) };
        Ok(path)
    }

    fn create_shortcut(
        lnk_path: &Path,
        target_exe: &Path,
        working_dir: &Path,
        description: &str,
    ) -> Result<(), String> {
        if let Some(parent) = lnk_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!("Failed creating shortcut folder {}: {e}", parent.display())
            })?;
        }

        let _com = ComGuard::init()?;
        let shell_link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("CoCreateInstance(ShellLink) failed: {e}"))?;

        let target_w = to_wide_null(target_exe);
        let work_w = to_wide_null(working_dir);
        let desc_w = to_wide_null(description);
        let lnk_w = to_wide_null(lnk_path);

        unsafe {
            shell_link
                .SetPath(PCWSTR(target_w.as_ptr()))
                .map_err(|e| format!("IShellLinkW::SetPath failed: {e}"))?;
            shell_link
                .SetWorkingDirectory(PCWSTR(work_w.as_ptr()))
                .map_err(|e| format!("IShellLinkW::SetWorkingDirectory failed: {e}"))?;
            shell_link
                .SetDescription(PCWSTR(desc_w.as_ptr()))
                .map_err(|e| format!("IShellLinkW::SetDescription failed: {e}"))?;
            shell_link
                .SetIconLocation(PCWSTR(target_w.as_ptr()), 0)
                .map_err(|e| format!("IShellLinkW::SetIconLocation failed: {e}"))?;

            let persist: IPersistFile = shell_link
                .cast()
                .map_err(|e| format!("QueryInterface(IPersistFile) failed: {e}"))?;
            persist
                .Save(PCWSTR(lnk_w.as_ptr()), true)
                .map_err(|e| format!("IPersistFile::Save({}) failed: {e}", lnk_path.display()))?;
        }

        Ok(())
    }

    fn set_reg_value(
        hkey: HKEY,
        name: &str,
        kind: REG_VALUE_TYPE,
        data: &[u8],
    ) -> Result<(), String> {
        let name_w = to_wide_null(name);
        let err = unsafe { RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), 0, kind, Some(data)) };
        if err != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW({name}) failed: {err:?}"));
        }
        Ok(())
    }

    fn set_reg_sz(hkey: HKEY, name: &str, value: &str) -> Result<(), String> {
        let bytes: Vec<u8> = to_wide_null(value)
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        set_reg_value(hkey, name, REG_SZ, &bytes)
    }

    fn set_reg_dword(hkey: HKEY, name: &str, value: u32) -> Result<(), String> {
        set_reg_value(hkey, name, REG_DWORD, &value.to_le_bytes())
    }

    fn delete_reg_tree(subkey: &str) {
        let subkey_w = to_wide_null(subkey);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()));
        }
    }

    fn register_uninstall_entry(dir: &Path, exe_path: &Path) -> Result<(), String> {
        let subkey_w = to_wide_null(UNINSTALL_REG_SUBKEY);
        let mut hkey = HKEY::default();
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
        };
        if err != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW failed: {err:?}"));
        }
        let _guard = RegKeyGuard(hkey);

        let exe_str = exe_path.to_string_lossy();
        let dir_str = dir.to_string_lossy();
        let estimated_kb = fs::metadata(exe_path)
            .map(|m| ((m.len() / 1024).max(1)).min(u32::MAX as u64) as u32)
            .unwrap_or(8000);

        set_reg_sz(hkey, "DisplayName", APP_DISPLAY_NAME)?;
        set_reg_sz(hkey, "DisplayVersion", CURRENT_VERSION)?;
        set_reg_sz(hkey, "Publisher", "PostalAnnex+")?;
        set_reg_sz(hkey, "DisplayIcon", &format!("{exe_str},0"))?;
        set_reg_sz(hkey, "InstallLocation", &dir_str)?;
        set_reg_sz(
            hkey,
            "UninstallString",
            &format!("\"{exe_str}\" --uninstall"),
        )?;
        set_reg_sz(
            hkey,
            "QuietUninstallString",
            &format!("\"{exe_str}\" --uninstall --quiet"),
        )?;
        set_reg_sz(
            hkey,
            "URLInfoAbout",
            &format!("https://github.com/{DEFAULT_GITHUB_REPO}"),
        )?;
        set_reg_dword(hkey, "NoModify", 1)?;
        set_reg_dword(hkey, "NoRepair", 1)?;
        set_reg_dword(hkey, "EstimatedSize", estimated_kb)?;

        Ok(())
    }

    fn install_binary(src_exe: &Path, dest_dir: &Path, dest_exe: &Path) -> Result<(), String> {
        fs::create_dir_all(dest_dir).map_err(|e| {
            format!(
                "Failed creating install directory {}: {e}",
                dest_dir.display()
            )
        })?;

        let temp_new = dest_dir.join(format!("{INSTALLED_EXE_NAME}.new"));
        let _ = fs::remove_file(&temp_new);
        fs::copy(src_exe, &temp_new)
            .map_err(|e| format!("Failed copying executable to {}: {e}", temp_new.display()))?;

        let mut backup_path: Option<PathBuf> = None;
        if dest_exe.exists() {
            let candidate_old = dest_dir.join(format!("{INSTALLED_EXE_NAME}.old"));
            let old_path = if fs::remove_file(&candidate_old).is_ok() || !candidate_old.exists() {
                candidate_old
            } else {
                dest_dir.join(format!("{INSTALLED_EXE_NAME}.old.{}", std::process::id()))
            };
            if let Err(err) = fs::rename(dest_exe, &old_path) {
                let _ = fs::remove_file(&temp_new);
                return Err(format!(
                    "Failed moving existing executable {}: {err}",
                    dest_exe.display()
                ));
            }
            backup_path = Some(old_path);
        }

        if let Err(err) = fs::rename(&temp_new, dest_exe) {
            if let Some(old) = backup_path {
                let _ = fs::rename(old, dest_exe);
            }
            let _ = fs::remove_file(&temp_new);
            return Err(format!(
                "Failed placing installed executable {}: {err}",
                dest_exe.display()
            ));
        }

        if let Some(old) = backup_path {
            let _ = fs::remove_file(old);
        }
        cleanup_old_binaries(dest_dir);

        Ok(())
    }

    fn cleanup_old_binaries(dir: &Path) {
        super::cleanup_staged_binaries(dir, INSTALLED_EXE_NAME);
    }

    fn start_menu_shortcut_path(filename: &str) -> Result<PathBuf, String> {
        Ok(known_folder_path(&FOLDERID_Programs)?.join(filename))
    }

    fn desktop_shortcut_path(filename: &str) -> Result<PathBuf, String> {
        Ok(known_folder_path(&FOLDERID_Desktop)?.join(filename))
    }

    fn startup_shortcut_path(filename: &str) -> Result<PathBuf, String> {
        Ok(known_folder_path(&FOLDERID_Startup)?.join(filename))
    }

    fn resolve_shortcut_target() -> Result<(PathBuf, PathBuf), String> {
        let dest_dir =
            install_dir().ok_or_else(|| "Could not locate %LOCALAPPDATA%.".to_string())?;
        let dest_exe = dest_dir.join(INSTALLED_EXE_NAME);
        if dest_exe.exists() {
            Ok((dest_exe, dest_dir))
        } else {
            let cur = std::env::current_exe()
                .map_err(|e| format!("Could not resolve executable path: {e}"))?;
            let work = cur.parent().map(Path::to_path_buf).unwrap_or(dest_dir);
            Ok((cur, work))
        }
    }

    /// Removes `filename` from Start Menu, Desktop, and Startup folders (best effort).
    fn remove_shortcuts(filename: &str) -> bool {
        let mut removed = false;
        let paths = [
            start_menu_shortcut_path(filename),
            desktop_shortcut_path(filename),
            startup_shortcut_path(filename),
        ];
        for lnk in paths.into_iter().flatten() {
            if fs::remove_file(lnk).is_ok() {
                removed = true;
            }
        }
        removed
    }

    fn delete_run_reg_value(name: &str) {
        let run_key = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let val_name = to_wide_null(name);
        let mut hkey = HKEY::default();
        let err = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(run_key.as_ptr()),
                0,
                KEY_WRITE,
                &mut hkey,
            )
        };
        if err == ERROR_SUCCESS {
            let _guard = RegKeyGuard(hkey);
            unsafe {
                let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            }
        }
    }

    fn find_other_pids_matching(mut pred: impl FnMut(&str) -> bool) -> Vec<u32> {
        let self_pid = std::process::id();
        let mut target_pids = Vec::new();
        unsafe {
            if let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                let mut entry: PROCESSENTRY32W = zeroed();
                entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
                if Process32FirstW(snap, &mut entry).is_ok() {
                    loop {
                        if entry.th32ProcessID != self_pid {
                            let len = entry
                                .szExeFile
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(entry.szExeFile.len());
                            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                            if pred(&name) {
                                target_pids.push(entry.th32ProcessID);
                            }
                        }
                        if Process32NextW(snap, &mut entry).is_err() {
                            break;
                        }
                    }
                }
                let _ = CloseHandle(snap);
            }
        }
        target_pids
    }

    fn wait_or_terminate_pids(pids: &[u32], graceful_wait_ms: u32, kill_wait_ms: u32) {
        for &pid in pids {
            unsafe {
                if let Ok(proc_h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid)
                {
                    if WaitForSingleObject(proc_h, graceful_wait_ms).0 != 0 {
                        let _ = TerminateProcess(proc_h, 0);
                        let _ = WaitForSingleObject(proc_h, kill_wait_ms);
                    }
                    let _ = CloseHandle(proc_h);
                }
            }
        }
    }

    fn signal_tray_graceful_exit_and_stop(target_pids: &[u32]) {
        unsafe extern "system" fn graceful_exit_cb(h: HWND, lp: LPARAM) -> BOOL {
            let pids = &*(lp.0 as *const Vec<u32>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pids.contains(&pid) {
                let mut cls_buf = [0u16; 128];
                let n = GetClassNameW(h, &mut cls_buf);
                if n > 0 {
                    let cls = String::from_utf16_lossy(&cls_buf[..n as usize]);
                    if cls == "PostalAceTrayHostClass" || cls == "PostalProTrayHostClass" {
                        let _ = PostMessageW(h, WM_POSTALACE_GRACEFUL_EXIT, WPARAM(0), LPARAM(0));
                    }
                }
            }
            BOOL(1)
        }
        let pids_vec = target_pids.to_vec();
        unsafe {
            let _ = EnumWindows(
                Some(graceful_exit_cb),
                LPARAM((&pids_vec as *const Vec<u32>) as isize),
            );
        }

        wait_or_terminate_pids(target_pids, 800, 2500);
    }

    /// Stops any other running PostalAce or legacy PostalPro instance so a freshly
    /// downloaded executable from the website can overwrite `%LOCALAPPDATA%\PostalAce\PostalAce.exe`
    /// and relaunch seamlessly.
    fn stop_running_app_processes() -> bool {
        let target_pids = find_other_pids_matching(is_postalace_process_name);
        if target_pids.is_empty() {
            return false;
        }

        signal_tray_graceful_exit_and_stop(&target_pids);
        log_installer(&format!(
            "stopped {} running PostalAce/PostalPro process(es) for upgrade",
            target_pids.len()
        ));
        true
    }

    /// Stops any lingering legacy PostalPro process so `%LOCALAPPDATA%\PostalPro` can be
    /// removed cleanly after migrating to PostalAce.
    fn stop_legacy_postalpro_processes() {
        let target_pids = find_other_pids_matching(is_legacy_postalpro_process_name);
        if target_pids.is_empty() {
            return;
        }
        signal_tray_graceful_exit_and_stop(&target_pids);
    }

    fn install_binary_with_retry(
        src_exe: &Path,
        dest_dir: &Path,
        dest_exe: &Path,
    ) -> Result<(), String> {
        let mut last_err = String::new();
        for attempt in 0..6 {
            match install_binary(src_exe, dest_dir, dest_exe) {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last_err = err;
                    if attempt < 5 {
                        std::thread::sleep(std::time::Duration::from_millis(150));
                    }
                }
            }
        }
        Err(last_err)
    }

    /// Gracefully closes (and if needed terminates) any running standalone QR Hub or
    /// legacy PostalAnnexQRScanner process so its executable can be deleted cleanly.
    fn stop_redundant_qr_hub_processes() {
        let target_pids = find_other_pids_matching(is_redundant_qr_hub_process_name);
        if target_pids.is_empty() {
            return;
        }

        unsafe extern "system" fn close_cb(h: HWND, lp: LPARAM) -> BOOL {
            let pids = &*(lp.0 as *const Vec<u32>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pids.contains(&pid) {
                let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            BOOL(1)
        }
        unsafe {
            let _ = EnumWindows(
                Some(close_cb),
                LPARAM((&target_pids as *const Vec<u32>) as isize),
            );
        }

        wait_or_terminate_pids(&target_pids, 600, 400);
    }

    fn log_installer(msg: &str) {
        crate::log::append(&format!("installer: {msg}"));
    }

    /// Detects and removes any legacy PostalPro, standalone QR Hub, or v2.0.1
    /// PostalAnnexQRScanner installation alongside PostalAce: stops running legacy
    /// processes, removes Start Menu / Desktop / Startup shortcuts (migrating an existing
    /// Desktop shortcut to `PostalAce.lnk` when `migrate_desktop_shortcut` is true), cleans
    /// Installed Apps & Run registry entries, and deletes legacy `%LOCALAPPDATA%` install
    /// folders while preserving `%APPDATA%\PostalPro\config.json` and `%APPDATA%\QR Hub\config.json`
    /// for settings migration.
    fn cleanup_legacy_install_artifacts(cur_exe: &Path, migrate_desktop_shortcut: bool) {
        let postal_pro_dir = postal_pro_install_dir();
        let qr_hub_dir = qr_hub_install_dir();
        let legacy_dir = legacy_install_dir();
        let postal_pro_dir_present = postal_pro_dir.as_deref().is_some_and(Path::exists);
        let qr_hub_dir_present = qr_hub_dir.as_deref().is_some_and(Path::exists);
        let legacy_dir_present = legacy_dir.as_deref().is_some_and(Path::exists);

        let had_legacy_desktop_shortcut = [
            POSTAL_PRO_SHORTCUT_FILENAME,
            POSTAL_PRO_ALT_SHORTCUT_FILENAME,
        ]
        .iter()
        .any(|name| desktop_shortcut_path(name).is_ok_and(|p| p.exists()));

        let postal_pro_shortcuts_removed = remove_shortcuts(POSTAL_PRO_SHORTCUT_FILENAME)
            | remove_shortcuts(POSTAL_PRO_ALT_SHORTCUT_FILENAME);
        let qr_shortcuts_removed = remove_shortcuts(QR_HUB_SHORTCUT_FILENAME);
        let legacy_shortcuts_removed = remove_shortcuts(LEGACY_SHORTCUT_FILENAME);

        if migrate_desktop_shortcut && had_legacy_desktop_shortcut {
            let _ = create_desktop_shortcut_win();
        }

        delete_reg_tree(POSTAL_PRO_UNINSTALL_REG_SUBKEY);
        delete_reg_tree(QR_HUB_UNINSTALL_REG_SUBKEY);
        delete_reg_tree(LEGACY_UNINSTALL_REG_SUBKEY);
        delete_run_reg_value("PostalPro");
        delete_run_reg_value("Postal Pro");
        delete_run_reg_value("QR Hub");
        delete_run_reg_value("QRHub");
        delete_run_reg_value("PostalAnnexQRScanner");

        if postal_pro_dir_present {
            stop_legacy_postalpro_processes();
        }
        if qr_hub_dir_present || legacy_dir_present {
            stop_redundant_qr_hub_processes();
        }

        let postal_pro_dir_removed = postal_pro_dir
            .as_deref()
            .is_some_and(|dir| remove_redundant_install_dir(dir, cur_exe));
        let qr_dir_removed = qr_hub_dir
            .as_deref()
            .is_some_and(|dir| remove_redundant_install_dir(dir, cur_exe));
        let legacy_dir_removed = legacy_dir
            .as_deref()
            .is_some_and(|dir| remove_redundant_install_dir(dir, cur_exe));

        if postal_pro_shortcuts_removed
            || postal_pro_dir_removed
            || qr_shortcuts_removed
            || legacy_shortcuts_removed
            || qr_dir_removed
            || legacy_dir_removed
        {
            log_installer(&format!(
                "removed legacy install artifacts (postalpro_dir={postal_pro_dir_removed}, postalpro_shortcuts={postal_pro_shortcuts_removed}, qr_dir={qr_dir_removed}, qr_shortcuts={qr_shortcuts_removed}, legacy_dir={legacy_dir_removed}, legacy_shortcuts={legacy_shortcuts_removed})"
            ));
        }
    }

    /// Ensures the Start Menu shortcut and Installed Apps entry exist (best effort).
    /// `refresh_shortcut` rewrites an existing shortcut instead of keeping it.
    fn register_install(dir: &Path, exe: &Path, refresh_shortcut: bool) {
        if let Ok(lnk) = start_menu_shortcut_path(SHORTCUT_FILENAME) {
            if refresh_shortcut || !lnk.exists() {
                let _ = create_shortcut(&lnk, exe, dir, APP_DISPLAY_NAME);
            }
        }
        let _ = register_uninstall_entry(dir, exe);
    }

    fn message_box(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
        let text_w = to_wide_null(text);
        let title_w = to_wide_null(APP_DISPLAY_NAME);
        unsafe {
            MessageBoxW(
                HWND::default(),
                PCWSTR(text_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                style,
            )
        }
    }

    pub(super) fn ensure_start_menu_shortcut_win() -> Result<PathBuf, String> {
        let (target_exe, work_dir) = resolve_shortcut_target()?;
        let lnk = start_menu_shortcut_path(SHORTCUT_FILENAME)?;
        create_shortcut(&lnk, &target_exe, &work_dir, APP_DISPLAY_NAME)?;
        Ok(lnk)
    }

    pub(super) fn create_desktop_shortcut_win() -> Result<PathBuf, String> {
        let (target_exe, work_dir) = resolve_shortcut_target()?;
        let lnk = desktop_shortcut_path(SHORTCUT_FILENAME)?;
        create_shortcut(&lnk, &target_exe, &work_dir, APP_DISPLAY_NAME)?;
        Ok(lnk)
    }

    fn run_uninstall(quiet: bool) {
        if !quiet
            && message_box(
                "Uninstall PostalAce?\n\nYour saved printer and PostalMate settings will be kept.",
                MB_YESNO | MB_ICONQUESTION,
            ) != IDYES
        {
            return;
        }

        let cur_exe = std::env::current_exe().unwrap_or_default();
        stop_running_app_processes();
        remove_shortcuts(SHORTCUT_FILENAME);
        delete_reg_tree(UNINSTALL_REG_SUBKEY);
        cleanup_legacy_install_artifacts(&cur_exe, false);

        if let Some(dir) = install_dir() {
            cleanup_old_binaries(&dir);
            // Windows cannot remove a directory that is any process's working directory,
            // and shortcuts launch PostalAce with the install dir as its CWD.
            let _ = std::env::set_current_dir(std::env::temp_dir());
            let dest_exe = dir.join(INSTALLED_EXE_NAME);
            if is_running_from_install_dir() {
                if self_replace::self_delete_outside_path(&dir).is_err() {
                    let _ = self_replace::self_delete();
                }
            } else if dest_exe.exists() {
                let _ = fs::remove_file(&dest_exe);
            }
            let _ = fs::remove_dir(&dir);
        }

        if !quiet {
            message_box(
                "PostalAce has been uninstalled.",
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    pub(super) fn handle_startup_windows(flags: CliFlags) -> StartupAction {
        if flags.uninstall {
            run_uninstall(flags.quiet);
            return StartupAction::Exit;
        }

        if flags.portable {
            return StartupAction::RunApp {
                just_installed: false,
                just_updated: flags.just_updated,
            };
        }

        let (Ok(cur_exe), Some(dest_dir), Some(dest_exe)) =
            (std::env::current_exe(), install_dir(), install_exe_path())
        else {
            return StartupAction::RunApp {
                just_installed: false,
                just_updated: flags.just_updated,
            };
        };

        if paths_equivalent(&cur_exe, &dest_exe) {
            cleanup_old_binaries(&dest_dir);
            cleanup_legacy_install_artifacts(&cur_exe, true);
            register_install(&dest_dir, &dest_exe, false);
            return StartupAction::RunApp {
                just_installed: flags.just_installed,
                just_updated: flags.just_updated,
            };
        }

        let from_legacy_install = postal_pro_install_exe_path()
            .is_some_and(|pp_exe| paths_equivalent(&cur_exe, &pp_exe))
            || legacy_install_exe_path()
                .is_some_and(|legacy_exe| paths_equivalent(&cur_exe, &legacy_exe))
            || qr_hub_install_exe_path().is_some_and(|qr_exe| paths_equivalent(&cur_exe, &qr_exe));
        let had_existing_postalace = dest_exe.exists();
        let is_update_migration =
            had_existing_postalace || from_legacy_install || flags.just_updated;

        // Debug builds only self-install when explicitly asked to (`--install`).
        let should_install = !cfg!(debug_assertions) || flags.install;
        if should_install {
            let stopped_running = stop_running_app_processes();
            if stopped_running {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if install_binary_with_retry(&cur_exe, &dest_dir, &dest_exe).is_ok() {
                cleanup_legacy_install_artifacts(&cur_exe, true);
                register_install(&dest_dir, &dest_exe, true);
                let launch_flag = if is_update_migration || stopped_running {
                    "--just-updated"
                } else {
                    "--just-installed"
                };
                // Launch with `dest_dir` as CWD so the child never inherits a legacy install
                // folder lock (e.g. `%LOCALAPPDATA%\PostalPro`) and can delete it cleanly.
                if Command::new(&dest_exe)
                    .current_dir(&dest_dir)
                    .arg(launch_flag)
                    .spawn()
                    .is_ok()
                {
                    return StartupAction::Exit;
                }
                return StartupAction::RunApp {
                    just_installed: !(is_update_migration || stopped_running),
                    just_updated: is_update_migration || stopped_running,
                };
            }
        }

        StartupAction::RunApp {
            just_installed: flags.just_installed,
            just_updated: flags.just_updated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_flags_case_insensitively() {
        assert_eq!(parse_cli_flags::<[&str; 0], &str>([]), CliFlags::default());

        let parsed = parse_cli_flags([
            "--Install",
            "/QUIET",
            "--portable",
            "--just-installed",
            "--JUST-UPDATED",
            "ignored-arg",
        ]);
        assert!(parsed.install);
        assert!(!parsed.uninstall);
        assert!(parsed.quiet);
        assert!(parsed.portable);
        assert!(parsed.just_installed);
        assert!(parsed.just_updated);

        let uninstall = parse_cli_flags(["/uninstall", "--quiet"]);
        assert!(uninstall.uninstall);
        assert!(uninstall.quiet);
        assert!(!uninstall.just_updated);
    }

    #[test]
    fn paths_equivalent_handles_windows_prefixes_slashes_and_casing() {
        assert!(paths_equivalent(
            Path::new(r"\\?\C:\Users\Domino\AppData\Local\QR Hub\QR Hub.exe"),
            Path::new(r"c:/users/domino/appdata/local/qr hub/qr hub.exe")
        ));
        assert!(paths_equivalent(
            Path::new(r"C:\Apps\QR Hub\"),
            Path::new(r"c:\apps\qr hub")
        ));
        assert!(!paths_equivalent(
            Path::new(r"C:\Users\Domino\Downloads\QR-Hub-windows-x64.exe"),
            Path::new(r"C:\Users\Domino\AppData\Local\QR Hub\QR Hub.exe")
        ));
    }

    #[test]
    fn install_exe_path_uses_canonical_directory_and_filename() {
        let exe = install_exe_path().expect("install path should resolve");
        let dir = exe.parent().expect("install dir parent");
        assert_eq!(exe.file_name().unwrap(), "PostalAce.exe");
        assert_eq!(dir.file_name().unwrap(), "PostalAce");
        assert_eq!(APP_DISPLAY_NAME, "PostalAce");
        assert_eq!(SHORTCUT_FILENAME, "PostalAce.lnk");

        let postal_pro = postal_pro_install_exe_path().expect("postalpro path should resolve");
        assert_eq!(postal_pro.file_name().unwrap(), POSTAL_PRO_EXE_NAME);
        assert_eq!(
            postal_pro.parent().unwrap().file_name().unwrap(),
            POSTAL_PRO_INSTALL_DIR_NAME
        );

        let qr_hub = qr_hub_install_exe_path().expect("qr hub install path should resolve");
        assert_eq!(qr_hub.file_name().unwrap(), QR_HUB_EXE_NAME);
        assert_eq!(
            qr_hub.parent().unwrap().file_name().unwrap(),
            QR_HUB_INSTALL_DIR_NAME
        );

        let legacy = legacy_install_exe_path().expect("legacy install path should resolve");
        assert_eq!(legacy.file_name().unwrap(), LEGACY_EXE_NAME);
        assert_eq!(
            legacy.parent().unwrap().file_name().unwrap(),
            LEGACY_INSTALL_DIR_NAME
        );
    }

    #[test]
    fn postalace_process_name_matching_covers_current_and_legacy_postalpro_exes() {
        assert!(is_postalace_process_name("PostalAce.exe"));
        assert!(is_postalace_process_name("postalace.exe"));
        assert!(is_postalace_process_name("PostalAce (1).exe"));
        assert!(is_postalace_process_name("PostalAce-windows-x64.exe"));
        assert!(is_postalace_process_name("PostalAce-windows-x64 (1).exe"));
        assert!(is_postalace_process_name("PostalAce-windows-arm64.exe"));
        assert!(is_postalace_process_name("PostalAce-windows-arm64 (2).exe"));
        // Also matches legacy PostalPro binaries so upgrades stop them cleanly.
        assert!(is_postalace_process_name("PostalPro.exe"));
        assert!(is_postalace_process_name("postalpro.exe"));
        assert!(is_postalace_process_name("PostalPro (1).exe"));
        assert!(is_postalace_process_name("PostalPro-windows-x64.exe"));
        assert!(is_postalace_process_name("PostalPro-windows-x64 (1).exe"));
        assert!(is_postalace_process_name("PostalPro-windows-arm64.exe"));
        assert!(is_legacy_postalpro_process_name("PostalPro.exe"));
        assert!(!is_legacy_postalpro_process_name("PostalAce.exe"));
        assert!(!is_postalace_process_name("PostalAceHelper.exe"));
        assert!(!is_postalace_process_name(
            "PostalAce-windows-x64 (copy).exe"
        ));
        assert!(!is_postalace_process_name("PM_Win.exe"));
        assert!(!is_postalace_process_name("PMTools.exe"));
        assert!(!is_postalace_process_name("QR Hub.exe"));
    }

    #[test]
    fn redundant_qr_hub_process_name_matching_is_precise() {
        assert!(is_redundant_qr_hub_process_name("QR Hub.exe"));
        assert!(is_redundant_qr_hub_process_name("qr hub.exe"));
        assert!(is_redundant_qr_hub_process_name("QR-Hub.exe"));
        assert!(is_redundant_qr_hub_process_name("PostalAnnexQRScanner.exe"));
        assert!(!is_redundant_qr_hub_process_name("PostalAce.exe"));
        assert!(!is_redundant_qr_hub_process_name("PostalPro.exe"));
        assert!(!is_redundant_qr_hub_process_name("PM_Win.exe"));
    }

    #[test]
    fn remove_redundant_install_dir_deletes_only_when_not_running_inside_it() {
        let base = std::env::temp_dir().join(format!(
            "postalace_legacy_cleanup_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let legacy_dir = base.join("PostalPro");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_exe = legacy_dir.join("PostalPro.exe");
        std::fs::write(&legacy_exe, b"dummy").unwrap();

        // Must NOT delete if cur_exe is inside the folder itself
        assert!(!remove_redundant_install_dir(&legacy_dir, &legacy_exe));
        assert!(legacy_dir.exists());

        // Must delete when PostalAce is running from elsewhere
        let postalace_exe = base.join("PostalAce").join("PostalAce.exe");
        assert!(remove_redundant_install_dir(&legacy_dir, &postalace_exe));
        assert!(!legacy_dir.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn startup_action_carries_install_and_update_flags() {
        let action = StartupAction::RunApp {
            just_installed: false,
            just_updated: true,
        };
        assert_eq!(
            action,
            StartupAction::RunApp {
                just_installed: false,
                just_updated: true,
            }
        );
        assert_ne!(action, StartupAction::Exit);
    }

    #[test]
    fn cleanup_staged_binaries_removes_old_and_new_artifacts_only() {
        let dir = std::env::temp_dir().join(format!(
            "postalace_cleanup_staged_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let keep_exe = dir.join("PostalAce.exe");
        let keep_other = dir.join("notes.txt");
        let rm_old = dir.join("PostalAce.exe.old");
        let rm_old_pid = dir.join("PostalAce.exe.old.4242");
        let rm_new = dir.join("PostalAce.exe.new");
        let rm_new_pid = dir.join("PostalAce.exe.new.4242");
        for p in [
            &keep_exe,
            &keep_other,
            &rm_old,
            &rm_old_pid,
            &rm_new,
            &rm_new_pid,
        ] {
            std::fs::write(p, b"data").unwrap();
        }

        cleanup_staged_binaries(&dir, "PostalAce.exe");

        assert!(keep_exe.exists());
        assert!(keep_other.exists());
        assert!(!rm_old.exists());
        assert!(!rm_old_pid.exists());
        assert!(!rm_new.exists());
        assert!(!rm_new_pid.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
