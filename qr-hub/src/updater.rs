//! Architecture-aware GitHub Releases auto-updater with SHA-256 verification and self-replace.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::config::{
    config_dir, legacy_postal_pro_config_dir, UpdateChannel, DEFAULT_GITHUB_REPO,
    LEGACY_POSTAL_PRO_REPO,
};
use crate::postalmate::UpdateBannerVisual;
use semver::Version;
use serde::{Deserialize, Serialize};

/// Current application version from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Embedded release notes for the current version, used as an offline fallback for "What's New?".
pub const CURRENT_CHANGELOG: &str = "\
- Rebranded to PostalAce with seamless settings, shortcut, and auto-update migration from Postal Pro\n\
- Overhauled PostalAce auto-clicking across PostalMate and PMTools: prefers zero-cursor direct control messages, waits for user mouse/modifier keys to clear, blocks occluded clicks, and locks fallback clicks to a single virtual-desktop point so cursor drift can no longer trigger unintended drag or box selections\n\
- Hardened PMTools PIMMS Check All with column-header and scrollbar exclusion, scroll-settled double-click-safe clicks, adaptive check-method selection, and an anti-uncheck guard\n\
- Improved PostalMate Drop-Off reliability: serialized rapid tracking injections, raised cold-screen ingestion timeout, verified UPS confirm dialog text before accepting, fixed active-row detection below 340 px, fixed reused Delphi dialog auto-skip across multiple transactions, and moved blocking hotkey actions off the low-level keyboard hook\n\
- Fixed QR Hub's return-focus-after-scan behavior and preserved pending What's New notes when opening Settings from the tray";

const CHANGELOG_0_1_3: &str = "\
- Fixed one-click auto-updates hanging on \"Downloading update...\" while Postal Pro runs hidden in the system tray, with live download percentages, automatic retry on failure, atomic Windows binary replacement, and zero idle tray CPU usage\n\
- Added PostalMate Home Screen keyboard navigation (Ctrl+1\u{2013}5 to switch tabs, Ctrl+P Parcel, Ctrl+D Drop-Off, and conflict-free shortcuts across all 5 tabs) with hold-Ctrl shortcut badges and a quiet bottom hint\n\
- Added CashMate POS keyboard shortcuts (Ctrl+S Ship, Ctrl+M Mailbox, Ctrl+Enter Total) with hold-Ctrl badge preview";

const CHANGELOG_0_1_2: &str = "\
- Re-downloading Postal Pro from the website now automatically stops any running older copy (including v0.1.0), replaces the installed executable in place, and relaunches cleanly\n\
- Added graceful shutdown signaling between Postal Pro upgrades to clean up tray icons immediately";

const CHANGELOG_0_1_1: &str = "\
- Added a compact green Postal Pro Update Available banner inside PostalMate (below the shipping buttons beside Settings on Home, and across all PostalMate screens) for one-click update and admin relaunch\n\
- Added automatic periodic background update checks while running in the system tray\n\
- Removed mid-shipment Drop-Off launcher to keep active PostalMate shipments completely untouched";

const CHANGELOG_0_1_0: &str = "\
- Initial Postal Pro v0.1.0 release combining PostalMate Drop-Off automation, built-in QR Hub 4\" x 6\" thermal label printing, and direct RMA injection\n\
- Added Amazon/UPS QR Codes alias button docked above PostalMate's Print QR code label button\n\
- Added PMTools PIMMS Package Check Out one-click Check All button\n\
- Added Windows system tray mode, resilient PostalMate restart recovery, and SHA-256 verified GitHub Releases auto-updates";

const CHANGELOG_2_1_2: &str = "Improved UNPK scanning";

const CHANGELOG_2_1_1: &str = "UI Improvements";

const CHANGELOG_2_1_0: &str = "\
- Fixed scans being ignored while the \"What's New?\" window was open (scanning now closes it and processes the code)\n\
- Fixed old print and clipboard errors staying on screen after scanning the next package\n\
- Fixed the \"Copied\" badge showing even when the clipboard was busy and nothing was copied (it now shows a red warning to use Copy All)\n\
- Fixed \"&\" disappearing from printed label headers\n\
- Print errors now name the label that failed to print\n\
- The QR preview now explains why a code could not be generated\n\
- Fixed settings changes being lost if the app was closed right after making them\n\
- Fixed saved settings being silently wiped if the settings file got damaged (the old file is now kept and a warning is shown)\n\
- Fixed an update check that finishes during an update from interrupting the install\n\
- Updates now recover the app if installing a new version fails partway through\n\
- Updates are now only downloaded over secure connections, and the GitHub repository setting is checked for typos\n\
- Fixed the uninstaller leaving an empty QR Hub folder behind\n\
- Improved printer reliability on Windows, plus general code cleanup and stability fixes";

const CHANGELOG_2_0_4: &str = "\
- Added an update channel setting so a PC can test new versions before they are released to every store";

const CHANGELOG_2_0_3: &str = "\
- Statically linked the Windows C runtime to fix startup errors on clean Windows and ARM64 machines\n\
- Updated \"What's New?\" to show all unread release changelogs with separate headers per version when skipping updates\n\
- Updated Happy Returns printed label header to \"UPS Happy Returns\"\n\
- Added support for \"UNPK-\" QR codes (prints and copies content after \"-\", while encoding the full QR code)\n\
- Added support for \"1Z\" UPS tracking QR codes (prints and copies full code immediately with Caps Lock correction)";

const CHANGELOG_2_0_2: &str = "\
- Added a \"What's New?\" dialog that will pop up after updates\n\
- Added a button in the footer that allows you to report issues with the app\n\
- Changed window decorations to make the app more seamless\n\
- Changed the name of the app executable to QR Hub\n\
- Changed codebase to be more coherent";

/// Embedded release notes by version (newest first), used offline and when a release tag is not yet published.
pub const EMBEDDED_CHANGELOGS: &[(&str, &str)] = &[
    ("0.1.4", CURRENT_CHANGELOG),
    ("0.1.3", CHANGELOG_0_1_3),
    ("0.1.2", CHANGELOG_0_1_2),
    ("0.1.1", CHANGELOG_0_1_1),
    ("0.1.0", CHANGELOG_0_1_0),
    ("2.1.2", CHANGELOG_2_1_2),
    ("2.1.1", CHANGELOG_2_1_1),
    ("2.1.0", CHANGELOG_2_1_0),
    ("2.0.4", CHANGELOG_2_0_4),
    ("2.0.3", CHANGELOG_2_0_3),
    ("2.0.2", CHANGELOG_2_0_2),
];

/// A single version's changelog section shown inside the "What's New?" dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionChangelog {
    pub version: String,
    pub notes: String,
}

/// Release asset filename for Windows x86_64 builds.
pub const ASSET_X64: &str = "PostalAce-windows-x64.exe";

/// Release asset filename for Windows ARM64 builds.
pub const ASSET_ARM64: &str = "PostalAce-windows-arm64.exe";

/// Legacy release asset filename for Windows x86_64 builds (fallback during rename transition).
pub const LEGACY_ASSET_X64: &str = "PostalPro-windows-x64.exe";

/// Legacy release asset filename for Windows ARM64 builds (fallback during rename transition).
pub const LEGACY_ASSET_ARM64: &str = "PostalPro-windows-arm64.exe";

/// Combined SHA-256 checksum manifest attached to every GitHub Release.
pub const CHECKSUMS_ASSET: &str = "checksums.txt";

const CACHED_CHANGELOG_FILENAME: &str = "last-update-notes.json";

/// Release asset filename matching the currently compiled target architecture.
#[cfg(target_arch = "x86_64")]
pub const EXPECTED_ASSET: &str = ASSET_X64;

/// Release asset filename matching the currently compiled target architecture.
#[cfg(target_arch = "aarch64")]
pub const EXPECTED_ASSET: &str = ASSET_ARM64;

/// Fallback asset filename for non-x86_64/non-aarch64 targets.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub const EXPECTED_ASSET: &str = ASSET_X64;

/// Legacy release asset filename matching the currently compiled target architecture.
#[cfg(target_arch = "x86_64")]
pub const LEGACY_EXPECTED_ASSET: &str = LEGACY_ASSET_X64;

/// Legacy release asset filename matching the currently compiled target architecture.
#[cfg(target_arch = "aarch64")]
pub const LEGACY_EXPECTED_ASSET: &str = LEGACY_ASSET_ARM64;

/// Fallback legacy asset filename for non-x86_64/non-aarch64 targets.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub const LEGACY_EXPECTED_ASSET: &str = LEGACY_ASSET_X64;

/// Human-readable label for the current CPU architecture shown in Settings.
pub fn current_arch_label() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "x86_64"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "ARM64"
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        std::env::consts::ARCH
    }
}

/// Compares `current` version against a GitHub release `candidate_tag` (with or without leading `v`).
/// Returns `Ok(true)` iff `candidate_tag` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate_tag: &str) -> Result<bool, String> {
    let cur = Version::parse(strip_v_prefix(current))
        .map_err(|e| format!("Invalid current version \"{current}\": {e}"))?;
    let cand = Version::parse(strip_v_prefix(candidate_tag))
        .map_err(|e| format!("Invalid release tag \"{candidate_tag}\": {e}"))?;
    Ok(cand > cur)
}

/// Returns the tag with the highest semantic version (unparseable tags are ignored).
/// `2.1.0-test.1` sorts below `2.1.0`, so a promoted release always wins over its tests.
pub fn newest_tag<'a>(tags: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    tags.into_iter()
        .filter_map(|tag| Version::parse(strip_v_prefix(tag)).ok().map(|v| (v, tag)))
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, tag)| tag)
}

/// Trims whitespace and one leading `v`/`V` from a version tag (`" v2.0.3"` -> `"2.0.3"`).
pub fn strip_v_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
}

/// Extracts the expected lowercase 64-character SHA-256 hex digest for `asset_name`
/// from a standard `checksums.txt` file (`<sha256>  <filename>` or `<sha256> *<filename>`).
pub fn parse_checksum_for_asset(checksums_txt: &str, asset_name: &str) -> Option<String> {
    for line in checksums_txt.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(hash), Some(raw_name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let normalized_name = raw_name.trim_start_matches('*').trim_start_matches("./");
        if normalized_name == asset_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Builds the GitHub Issues URL for `repo`, falling back to [`DEFAULT_GITHUB_REPO`] when empty.
pub fn issues_url(repo: &str) -> String {
    let repo = normalize_repo(repo).unwrap_or(DEFAULT_GITHUB_REPO);
    format!("https://github.com/{repo}/issues")
}

/// Normalizes a user-entered repository to `owner/repo`, accepting a pasted
/// `https://github.com/owner/repo` URL. Returns `None` for anything else, so stray
/// scanner input in the Settings field can never be spliced into an API URL.
pub fn normalize_repo(repo: &str) -> Option<&str> {
    let repo = repo.trim();
    let repo = ["https://github.com/", "http://github.com/", "github.com/"]
        .iter()
        .find_map(|prefix| repo.strip_prefix(prefix))
        .unwrap_or(repo)
        .trim_matches('/');
    let valid_segment = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    let (owner, name) = repo.split_once('/')?;
    (valid_segment(owner) && valid_segment(name)).then_some(repo)
}

/// Returns the legacy repository slug to try when `repo` returns HTTP 404, allowing
/// PostalAce builds to keep auto-updating seamlessly before the GitHub repository is
/// renamed from `KingDomino/PostalPro` to `KingDomino/PostalAce`.
pub fn fallback_repo_on_not_found(repo: &str) -> Option<&'static str> {
    if normalize_repo(repo).is_some_and(|r| r.eq_ignore_ascii_case(DEFAULT_GITHUB_REPO)) {
        Some(LEGACY_POSTAL_PRO_REPO)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CachedChangelog {
    version: String,
    notes: String,
}

/// Returns the path where cached update release notes are stored (`%APPDATA%\PostalAce\last-update-notes.json`).
pub fn cached_changelog_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join(CACHED_CHANGELOG_FILENAME))
}

/// Persists release notes for `version` to the default cached changelog path.
pub fn save_cached_changelog(version: &str, notes: &str) -> Result<(), String> {
    let path = cached_changelog_path()
        .ok_or_else(|| "Could not determine user configuration directory".to_string())?;
    save_cached_changelog_to(&path, version, notes)
}

/// Loads cached release notes for `version` from the default cached changelog path
/// (falling back to legacy `%APPDATA%\PostalPro\last-update-notes.json`), if they match.
pub fn load_cached_changelog(version: &str) -> Option<String> {
    if let Some(path) = cached_changelog_path() {
        if let Some(notes) = load_cached_changelog_from(&path, version) {
            return Some(notes);
        }
    }
    let legacy = legacy_postal_pro_config_dir()?.join(CACHED_CHANGELOG_FILENAME);
    load_cached_changelog_from(&legacy, version)
}

fn save_cached_changelog_to(path: &Path, version: &str, notes: &str) -> Result<(), String> {
    let trimmed_notes = notes.trim();
    if trimmed_notes.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create changelog cache directory: {e}"))?;
    }
    let payload = CachedChangelog {
        version: strip_v_prefix(version).to_string(),
        notes: trimmed_notes.to_string(),
    };
    let json = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("Failed to serialize cached changelog: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Failed to write cached changelog: {e}"))
}

fn load_cached_changelog_from(path: &Path, version: &str) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let cached: CachedChangelog = serde_json::from_str(&raw).ok()?;
    if strip_v_prefix(&cached.version) != strip_v_prefix(version) {
        return None;
    }
    let notes = cached.notes.trim();
    if notes.is_empty() {
        None
    } else {
        Some(notes.to_string())
    }
}

/// Filters and orders changelogs for versions in `(last_seen, current]`, newest first.
///
/// Earlier entries in `available` take precedence when multiple entries exist for the same version.
/// When `last_seen` is `None` (e.g. upgrading from v2.0.1 or earlier), `2.0.1` is used as the
/// baseline so skipped `2.0.2`+ notes are all surfaced. If no unread entries match, falls back to
/// the single entry for `current`.
pub fn select_unread_changelogs(
    last_seen: Option<&str>,
    current: &str,
    available: Vec<VersionChangelog>,
) -> Vec<VersionChangelog> {
    let current_clean = strip_v_prefix(current);
    let Ok(current_ver) = Version::parse(current_clean) else {
        return vec![VersionChangelog {
            version: current_clean.to_string(),
            notes: CURRENT_CHANGELOG.to_string(),
        }];
    };

    let since_ver = last_seen
        .and_then(|s| Version::parse(strip_v_prefix(s)).ok())
        .unwrap_or_else(|| Version::new(2, 0, 1));

    let mut deduped: Vec<(Version, VersionChangelog)> = Vec::new();
    for entry in available {
        let trimmed_notes = entry.notes.trim();
        if trimmed_notes.is_empty() {
            continue;
        }
        let Ok(ver) = Version::parse(strip_v_prefix(&entry.version)) else {
            continue;
        };
        if !deduped.iter().any(|(existing_ver, _)| existing_ver == &ver) {
            let ver_str = ver.to_string();
            deduped.push((
                ver,
                VersionChangelog {
                    version: ver_str,
                    notes: trimmed_notes.to_string(),
                },
            ));
        }
    }

    let mut unread: Vec<(Version, VersionChangelog)> = deduped
        .iter()
        .filter(|(ver, _)| ver > &since_ver && ver <= &current_ver)
        .cloned()
        .collect();
    unread.sort_by(|a, b| b.0.cmp(&a.0));

    if !unread.is_empty() {
        return unread.into_iter().map(|(_, entry)| entry).collect();
    }

    if let Some((_, current_entry)) = deduped.into_iter().find(|(ver, _)| ver == &current_ver) {
        return vec![current_entry];
    }

    vec![VersionChangelog {
        version: current_ver.to_string(),
        notes: CURRENT_CHANGELOG.to_string(),
    }]
}

/// Builds the initial offline/cached list of unread changelogs from `last_seen` up to `current`.
pub fn initial_unread_changelogs(last_seen: Option<&str>, current: &str) -> Vec<VersionChangelog> {
    select_unread_changelogs(last_seen, current, local_changelogs(current))
}

/// Offline changelog sources: cached notes for `current` (if any), then the embedded notes.
fn local_changelogs(current: &str) -> Vec<VersionChangelog> {
    let current = strip_v_prefix(current);
    let cached = load_cached_changelog(current).map(|notes| VersionChangelog {
        version: current.to_string(),
        notes,
    });
    let embedded = EMBEDDED_CHANGELOGS
        .iter()
        .map(|&(version, notes)| VersionChangelog {
            version: version.to_string(),
            notes: notes.to_string(),
        });
    cached.into_iter().chain(embedded).collect()
}

/// Metadata for a newer release ready to be downloaded and installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub asset_name: String,
    pub asset_url: String,
    pub checksums_url: String,
    pub release_notes: Option<String>,
}

/// Commands processed by the background [`UpdateController`] worker thread.
#[derive(Debug, Clone)]
pub enum UpdateCommand {
    Check {
        repo: String,
        channel: UpdateChannel,
        silent: bool,
        initial_delay: Option<Duration>,
    },
    Install(AvailableUpdate),
    FetchChangelog {
        repo: String,
        since_version: Option<String>,
        current_version: String,
    },
}

/// Events emitted by the background [`UpdateController`] worker thread.
#[derive(Debug, Clone)]
pub enum UpdateEvent {
    Checking,
    UpToDate {
        silent: bool,
    },
    Available(AvailableUpdate),
    DownloadProgress {
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying,
    ReadyToRestart,
    ChangelogsLoaded(Vec<VersionChangelog>),
    /// An update *check* failed (`silent` for background checks).
    Error {
        message: String,
        silent: bool,
    },
    /// Downloading, verifying, or applying an update failed.
    InstallFailed(String),
}

/// Lifecycle state of the auto-updater shared across the UI and background overlays.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying,
    ReadyToRestart,
    /// The last update check failed.
    Error(String),
    /// The last install attempt failed (offers Retry).
    InstallFailed(String),
}

/// Point-in-time snapshot of [`UpdateController`] state for UI rendering.
#[derive(Debug, Clone)]
pub struct UpdateSnapshot {
    pub phase: UpdatePhase,
    pub available_update: Option<AvailableUpdate>,
    pub installing_update: bool,
    pub available_generation: u64,
    pub failed_generation: u64,
    pub changelog_generation: u64,
    pub latest_changelogs: Option<Vec<VersionChangelog>>,
}

/// Side-effect callbacks invoked directly on the background updater thread so updates
/// progress, report errors, and restart even when the main GUI window is hidden in the tray.
#[derive(Default)]
pub struct UpdateHooks {
    pub on_banner: Option<Arc<dyn Fn(UpdateBannerVisual) + Send + Sync>>,
    pub on_notify_available: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub on_ready_to_restart: Option<Arc<dyn Fn() + Send + Sync>>,
    pub on_ui_changed: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct UpdateSharedState {
    repo: String,
    channel: UpdateChannel,
    auto_check_updates: bool,
    phase: UpdatePhase,
    available_update: Option<AvailableUpdate>,
    installing_update: bool,
    last_banner_pct: Option<Option<u8>>,
    available_generation: u64,
    failed_generation: u64,
    changelog_generation: u64,
    latest_changelogs: Option<Vec<VersionChangelog>>,
}

struct UpdateControllerInner {
    tx: Mutex<Sender<UpdateCommand>>,
    state: Mutex<UpdateSharedState>,
    hooks: UpdateHooks,
}

impl UpdateControllerInner {
    fn emit_banner(&self, visual: UpdateBannerVisual) {
        if let Some(cb) = &self.hooks.on_banner {
            cb(visual);
        }
    }

    fn notify_available(&self, version: String) {
        if let Some(cb) = &self.hooks.on_notify_available {
            cb(version);
        }
    }

    fn notify_ready_to_restart(&self) {
        if let Some(cb) = &self.hooks.on_ready_to_restart {
            cb();
        }
    }

    fn notify_ui(&self) {
        if let Some(cb) = &self.hooks.on_ui_changed {
            cb();
        }
    }

    fn apply_event(&self, event: UpdateEvent) {
        let mut banner: Option<UpdateBannerVisual> = None;
        let mut notify_ver: Option<String> = None;
        let mut ready_to_restart = false;

        match event {
            UpdateEvent::Checking => {
                if let Ok(mut st) = self.state.lock() {
                    if !st.installing_update {
                        st.phase = UpdatePhase::Checking;
                    }
                }
            }
            UpdateEvent::UpToDate { .. } => {
                if let Ok(mut st) = self.state.lock() {
                    if st.installing_update {
                        return;
                    }
                    st.phase = UpdatePhase::UpToDate;
                    st.available_update = None;
                    st.last_banner_pct = None;
                }
                banner = Some(UpdateBannerVisual::Hidden);
            }
            UpdateEvent::Available(update) => {
                let version = update.version.clone();
                if let Ok(mut st) = self.state.lock() {
                    if st.installing_update {
                        return;
                    }
                    st.phase = UpdatePhase::Available;
                    st.available_update = Some(update);
                    st.available_generation = st.available_generation.wrapping_add(1);
                    st.last_banner_pct = None;
                }
                banner = Some(UpdateBannerVisual::Available {
                    version: version.clone(),
                });
                notify_ver = Some(version);
            }
            UpdateEvent::DownloadProgress { downloaded, total } => {
                if let Ok(mut st) = self.state.lock() {
                    st.installing_update = true;
                    st.phase = UpdatePhase::Downloading { downloaded, total };
                    let pct = total
                        .filter(|&t| t > 0)
                        .map(|t| ((downloaded.saturating_mul(100)) / t).min(100) as u8);
                    if let Some(version) = st.available_update.as_ref().map(|u| u.version.clone()) {
                        if st.last_banner_pct != Some(pct) {
                            st.last_banner_pct = Some(pct);
                            banner = Some(UpdateBannerVisual::Downloading { version, pct });
                        }
                    }
                }
            }
            UpdateEvent::Verifying => {
                if let Ok(mut st) = self.state.lock() {
                    st.phase = UpdatePhase::Verifying;
                    if let Some(version) = st.available_update.as_ref().map(|u| u.version.clone()) {
                        banner = Some(UpdateBannerVisual::Verifying { version });
                    }
                }
            }
            UpdateEvent::ReadyToRestart => {
                if let Ok(mut st) = self.state.lock() {
                    st.phase = UpdatePhase::ReadyToRestart;
                    if let Some(version) = st.available_update.as_ref().map(|u| u.version.clone()) {
                        banner = Some(UpdateBannerVisual::Restarting { version });
                    }
                }
                ready_to_restart = true;
            }
            UpdateEvent::ChangelogsLoaded(entries) => {
                if entries.is_empty() {
                    return;
                }
                if let Some(current_entry) = entries
                    .iter()
                    .find(|entry| entry.version == CURRENT_VERSION)
                {
                    let _ = save_cached_changelog(&current_entry.version, &current_entry.notes);
                }
                if let Ok(mut st) = self.state.lock() {
                    st.latest_changelogs = Some(entries);
                    st.changelog_generation = st.changelog_generation.wrapping_add(1);
                }
            }
            UpdateEvent::Error { message, silent } => {
                if let Ok(mut st) = self.state.lock() {
                    if st.installing_update {
                        return;
                    }
                    st.phase = if silent {
                        UpdatePhase::Idle
                    } else {
                        UpdatePhase::Error(message)
                    };
                }
            }
            UpdateEvent::InstallFailed(message) => {
                if let Ok(mut st) = self.state.lock() {
                    st.installing_update = false;
                    st.last_banner_pct = None;
                    st.phase = UpdatePhase::InstallFailed(message);
                    st.failed_generation = st.failed_generation.wrapping_add(1);
                    if let Some(version) = st.available_update.as_ref().map(|u| u.version.clone()) {
                        banner = Some(UpdateBannerVisual::Failed { version });
                    }
                }
            }
        }

        if let Some(vis) = banner {
            self.emit_banner(vis);
        }
        if let Some(ver) = notify_ver {
            self.notify_available(ver);
        }
        self.notify_ui();
        if ready_to_restart {
            self.notify_ready_to_restart();
        }
    }
}

/// Thread-safe, cloneable handle to the background auto-updater.
///
/// Processes every [`UpdateEvent`] directly on the `update-worker` thread so background
/// update checks, green PostalMate banner clicks, download progress, error recovery, and
/// restart teardown all execute reliably even when the main eframe window is hidden in the
/// Windows system tray (where Win32 does not deliver `WM_PAINT`).
#[derive(Clone)]
pub struct UpdateController {
    inner: Arc<UpdateControllerInner>,
}

impl UpdateController {
    /// Spawns the headless auto-updater worker thread wired directly to `hooks`.
    pub fn spawn(
        repo: String,
        channel: UpdateChannel,
        auto_check_updates: bool,
        hooks: UpdateHooks,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<UpdateCommand>();
        let inner = Arc::new(UpdateControllerInner {
            tx: Mutex::new(cmd_tx),
            state: Mutex::new(UpdateSharedState {
                repo,
                channel,
                auto_check_updates,
                phase: UpdatePhase::Idle,
                available_update: None,
                installing_update: false,
                last_banner_pct: None,
                available_generation: 0,
                failed_generation: 0,
                changelog_generation: 0,
                latest_changelogs: None,
            }),
            hooks,
        });

        let worker_inner = Arc::clone(&inner);
        thread::Builder::new()
            .name("update-worker".to_string())
            .spawn(move || {
                let emit = |event: UpdateEvent| -> bool {
                    worker_inner.apply_event(event);
                    true
                };
                run_command_loop(cmd_rx, &emit);
            })
            .expect("failed to spawn update-worker thread");

        Self { inner }
    }

    #[cfg(test)]
    fn new_for_test(
        repo: String,
        channel: UpdateChannel,
        auto_check_updates: bool,
        hooks: UpdateHooks,
    ) -> (Self, Receiver<UpdateCommand>) {
        let (cmd_tx, cmd_rx) = mpsc::channel::<UpdateCommand>();
        let inner = Arc::new(UpdateControllerInner {
            tx: Mutex::new(cmd_tx),
            state: Mutex::new(UpdateSharedState {
                repo,
                channel,
                auto_check_updates,
                phase: UpdatePhase::Idle,
                available_update: None,
                installing_update: false,
                last_banner_pct: None,
                available_generation: 0,
                failed_generation: 0,
                changelog_generation: 0,
                latest_changelogs: None,
            }),
            hooks,
        });
        (Self { inner }, cmd_rx)
    }

    /// Updates repository / channel / auto-check settings used by subsequent checks.
    pub fn update_settings(&self, repo: String, channel: UpdateChannel, auto_check_updates: bool) {
        if let Ok(mut st) = self.inner.state.lock() {
            st.repo = repo;
            st.channel = channel;
            st.auto_check_updates = auto_check_updates;
        }
    }

    /// Triggers an interactive (non-silent) GitHub Releases check.
    pub fn check_manual(&self) {
        let cmd = {
            let Ok(mut st) = self.inner.state.lock() else {
                return;
            };
            if st.installing_update {
                return;
            }
            st.phase = UpdatePhase::Checking;
            UpdateCommand::Check {
                repo: st.repo.trim().to_string(),
                channel: st.channel,
                silent: false,
                initial_delay: None,
            }
        };
        self.inner.notify_ui();
        if let Ok(tx) = self.inner.tx.lock() {
            let _ = tx.send(cmd);
        }
    }

    /// Triggers a quiet background update check when `auto_check_updates` is enabled and no
    /// check/install is already in flight or update already queued.
    pub fn check_silent(&self, initial_delay: Option<Duration>) {
        let cmd = {
            let Ok(st) = self.inner.state.lock() else {
                return;
            };
            if !st.auto_check_updates
                || st.installing_update
                || st.available_update.is_some()
                || st.phase == UpdatePhase::Checking
            {
                return;
            }
            UpdateCommand::Check {
                repo: st.repo.trim().to_string(),
                channel: st.channel,
                silent: true,
                initial_delay,
            }
        };
        if let Ok(tx) = self.inner.tx.lock() {
            let _ = tx.send(cmd);
        }
    }

    /// Triggers a periodic background check (e.g. from the always-running Win32 timer).
    pub fn check_background(&self) {
        self.check_silent(None);
    }

    /// Starts downloading, verifying, replacing, and relaunching the currently available
    /// update. Returns `Some(version)` when an install was newly queued, or `None` if an
    /// install is already running or no update is available.
    pub fn start_install(&self) -> Option<String> {
        let (update, version) = {
            let mut st = self.inner.state.lock().ok()?;
            if st.installing_update {
                return None;
            }
            let update = st.available_update.clone()?;
            let version = update.version.clone();
            st.installing_update = true;
            st.last_banner_pct = Some(None);
            st.phase = UpdatePhase::Downloading {
                downloaded: 0,
                total: None,
            };
            (update, version)
        };
        self.inner.emit_banner(UpdateBannerVisual::Downloading {
            version: version.clone(),
            pct: None,
        });
        self.inner.notify_ui();
        if let Ok(tx) = self.inner.tx.lock() {
            let _ = tx.send(UpdateCommand::Install(update));
        }
        Some(version)
    }

    /// Fetches live release notes for all unread releases between `since_version` and `current_version`.
    pub fn fetch_changelog(&self, since_version: Option<String>, current_version: String) {
        let repo = self
            .inner
            .state
            .lock()
            .map(|st| st.repo.trim().to_string())
            .unwrap_or_default();
        if let Ok(tx) = self.inner.tx.lock() {
            let _ = tx.send(UpdateCommand::FetchChangelog {
                repo,
                since_version,
                current_version,
            });
        }
    }

    /// Returns a point-in-time snapshot of the updater state for UI rendering.
    pub fn snapshot(&self) -> UpdateSnapshot {
        match self.inner.state.lock() {
            Ok(st) => UpdateSnapshot {
                phase: st.phase.clone(),
                available_update: st.available_update.clone(),
                installing_update: st.installing_update,
                available_generation: st.available_generation,
                failed_generation: st.failed_generation,
                changelog_generation: st.changelog_generation,
                latest_changelogs: st.latest_changelogs.clone(),
            },
            Err(_) => UpdateSnapshot {
                phase: UpdatePhase::Idle,
                available_update: None,
                installing_update: false,
                available_generation: 0,
                failed_generation: 0,
                changelog_generation: 0,
                latest_changelogs: None,
            },
        }
    }
}

fn run_command_loop(cmd_rx: Receiver<UpdateCommand>, emit: &dyn Fn(UpdateEvent) -> bool) {
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            UpdateCommand::Check {
                repo,
                channel,
                silent,
                initial_delay,
            } => {
                if let Some(delay) = initial_delay {
                    if !delay.is_zero() {
                        thread::sleep(delay);
                    }
                }
                if !emit(UpdateEvent::Checking) {
                    break;
                }
                run_check(&repo, channel, silent, emit);
            }
            UpdateCommand::Install(update) => {
                run_install(&update, emit);
            }
            UpdateCommand::FetchChangelog {
                repo,
                since_version,
                current_version,
            } => {
                run_fetch_changelog(&repo, since_version.as_deref(), &current_version, emit);
            }
        }
    }
}

#[cfg(feature = "online-updater")]
fn log_updater(msg: &str) {
    crate::log::append(&format!("updater: {msg}"));
}

/// Atomically replaces `exe_path` with `verified_new` on Windows without spawning helper
/// executables out of `%TEMP%`: stages the new file in the same directory, renames the
/// running executable aside to `<name>.old.<pid>` (cleaned up on next launch), and moves
/// the staged binary into place with full rollback if the final rename fails.
#[cfg(any(test, all(windows, feature = "online-updater")))]
pub(crate) fn replace_executable_in_place(
    exe_path: &Path,
    verified_new: &Path,
) -> Result<(), String> {
    let parent = exe_path.parent().ok_or_else(|| {
        format!(
            "Executable path has no parent directory: {}",
            exe_path.display()
        )
    })?;
    let file_name = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("PostalAce.exe");
    let pid = std::process::id();
    let staged_new = parent.join(format!("{file_name}.new.{pid}"));
    let backup_old = parent.join(format!("{file_name}.old.{pid}"));

    let _ = fs::remove_file(&staged_new);
    let _ = fs::remove_file(&backup_old);

    fs::copy(verified_new, &staged_new).map_err(|e| {
        format!(
            "Failed staging updated executable at {}: {e}",
            staged_new.display()
        )
    })?;

    let mut rename_err = None;
    for attempt in 0..6 {
        match fs::rename(exe_path, &backup_old) {
            Ok(()) => {
                rename_err = None;
                break;
            }
            Err(e) => {
                rename_err = Some(e);
                if attempt < 5 {
                    thread::sleep(Duration::from_millis(120));
                }
            }
        }
    }
    if let Some(e) = rename_err {
        let _ = fs::remove_file(&staged_new);
        return Err(format!(
            "Failed moving running executable aside ({}): {e}",
            exe_path.display()
        ));
    }

    if let Err(e) = fs::rename(&staged_new, exe_path) {
        let _ = fs::rename(&backup_old, exe_path);
        let _ = fs::remove_file(&staged_new);
        return Err(format!(
            "Failed placing updated executable at {}: {e}",
            exe_path.display()
        ));
    }

    Ok(())
}

#[cfg(feature = "online-updater")]
mod online {
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use serde::Deserialize;
    use sha2::{Digest, Sha256};

    use super::*;

    /// Emit a progress event at most once per this many downloaded bytes.
    const PROGRESS_STEP_BYTES: u64 = 64 * 1024;

    #[derive(Deserialize)]
    struct GithubRelease {
        tag_name: String,
        body: Option<String>,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
        #[serde(default)]
        assets: Vec<GithubAsset>,
    }

    #[derive(Deserialize)]
    struct GithubAsset {
        name: String,
        browser_download_url: String,
    }

    /// Lowercase hex encoding, matching the digests in `checksums.txt`.
    pub(super) fn bytes_to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Deletes the temporary download on every exit path (success included).
    struct TempFile(PathBuf);

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    enum JsonFetchError {
        NotFound(String),
        Other(String),
    }

    impl JsonFetchError {
        fn into_message(self) -> String {
            match self {
                Self::NotFound(msg) | Self::Other(msg) => msg,
            }
        }
    }

    fn http_client(timeout: Duration) -> reqwest::Result<reqwest::blocking::Client> {
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(timeout)
            .https_only(true)
            .user_agent(format!("PostalAce/{CURRENT_VERSION}"))
            .build()
    }

    pub(super) fn run_check(
        repo: &str,
        channel: UpdateChannel,
        silent: bool,
        emit: &dyn Fn(UpdateEvent) -> bool,
    ) {
        log_updater(&format!(
            "checking {repo} (channel={channel:?}, silent={silent}, current=v{CURRENT_VERSION})"
        ));
        let event = match check_latest_release(repo, channel) {
            Ok(Some(update)) => {
                log_updater(&format!(
                    "update available: v{} ({})",
                    update.version, update.asset_name
                ));
                UpdateEvent::Available(update)
            }
            Ok(None) => {
                log_updater(&format!("up to date (current=v{CURRENT_VERSION})"));
                UpdateEvent::UpToDate { silent }
            }
            Err(message) => {
                log_updater(&format!("check failed: {message}"));
                UpdateEvent::Error { message, silent }
            }
        };
        let _ = emit(event);
    }

    /// Fetches and decodes a GitHub API JSON response, preserving HTTP 404 distinction for
    /// seamless repository-rename fallback.
    fn get_json_checked<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, JsonFetchError> {
        let resp = http_client(Duration::from_secs(15))
            .map_err(|e| JsonFetchError::Other(format!("Failed to initialize HTTP client: {e}")))?
            .get(url)
            .send()
            .map_err(|e| JsonFetchError::Other(format!("Could not reach GitHub Releases: {e}")))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(JsonFetchError::NotFound(format!(
                "GitHub Releases returned HTTP {}",
                resp.status()
            )));
        }
        if !resp.status().is_success() {
            return Err(JsonFetchError::Other(format!(
                "GitHub Releases returned HTTP {}",
                resp.status()
            )));
        }
        resp.json()
            .map_err(|e| JsonFetchError::Other(format!("Invalid GitHub release payload: {e}")))
    }

    /// Returns `Some(update)` when the newest release on `channel` is newer than this build.
    ///
    /// Stable uses GitHub's "latest release", which never includes pre-releases.
    /// Test picks the highest version among recent published releases, pre-releases included.
    fn check_latest_release(
        repo: &str,
        channel: UpdateChannel,
    ) -> Result<Option<AvailableUpdate>, String> {
        let repo = normalize_repo(repo).ok_or_else(|| {
            "GitHub repository must look like owner/repo (check Settings).".to_string()
        })?;
        match check_latest_release_from(repo, channel) {
            Ok(update) => Ok(update),
            Err(JsonFetchError::NotFound(err)) => {
                if let Some(fallback) = fallback_repo_on_not_found(repo) {
                    log_updater(&format!(
                        "repo {repo} returned 404; falling back to legacy repo {fallback}"
                    ));
                    check_latest_release_from(fallback, channel)
                        .map_err(JsonFetchError::into_message)
                } else {
                    Err(err)
                }
            }
            Err(err) => Err(err.into_message()),
        }
    }

    fn check_latest_release_from(
        repo: &str,
        channel: UpdateChannel,
    ) -> Result<Option<AvailableUpdate>, JsonFetchError> {
        let api = format!("https://api.github.com/repos/{repo}/releases");

        let release: GithubRelease = match channel {
            UpdateChannel::Stable => get_json_checked(&format!("{api}/latest"))?,
            UpdateChannel::Test => {
                let releases: Vec<GithubRelease> = get_json_checked(&format!("{api}?per_page=20"))?;
                let tags = releases
                    .iter()
                    .filter(|r| !r.draft)
                    .map(|r| r.tag_name.as_str());
                let newest = newest_tag(tags)
                    .ok_or_else(|| {
                        JsonFetchError::Other("No published releases found.".to_string())
                    })?
                    .to_string();
                releases
                    .into_iter()
                    .find(|r| r.tag_name == newest)
                    .expect("newest tag comes from this list")
            }
        };

        if !is_newer_version(CURRENT_VERSION, &release.tag_name).map_err(JsonFetchError::Other)? {
            return Ok(None);
        }

        let find_asset = |name: &str| release.assets.iter().find(|a| a.name == name);
        let binary = find_asset(EXPECTED_ASSET)
            .or_else(|| find_asset(LEGACY_EXPECTED_ASSET))
            .ok_or_else(|| {
                JsonFetchError::Other(format!(
                    "Release {} does not contain an installer for {} ({EXPECTED_ASSET}).",
                    release.tag_name,
                    current_arch_label()
                ))
            })?;
        let checksums = find_asset(CHECKSUMS_ASSET).ok_or_else(|| {
            JsonFetchError::Other(format!(
                "Release {} is missing required {CHECKSUMS_ASSET} manifest.",
                release.tag_name
            ))
        })?;

        Ok(Some(AvailableUpdate {
            version: strip_v_prefix(&release.tag_name).to_string(),
            asset_name: binary.name.clone(),
            asset_url: binary.browser_download_url.clone(),
            checksums_url: checksums.browser_download_url.clone(),
            release_notes: release.body,
        }))
    }

    pub(super) fn run_install(update: &AvailableUpdate, emit: &dyn Fn(UpdateEvent) -> bool) {
        log_updater(&format!(
            "starting install of v{} ({})",
            update.version, update.asset_name
        ));
        if let Err(message) = install_update(update, emit) {
            log_updater(&format!("install failed: {message}"));
            let _ = emit(UpdateEvent::InstallFailed(message));
        }
    }

    /// Downloads, verifies SHA-256, self-replaces the binary, and relaunches it.
    fn install_update(
        update: &AvailableUpdate,
        emit: &dyn Fn(UpdateEvent) -> bool,
    ) -> Result<(), String> {
        let client = http_client(Duration::from_secs(180))
            .map_err(|e| format!("Failed to initialize download client: {e}"))?;

        // 1. Look up the expected SHA-256 for this architecture.
        log_updater(&format!("fetching checksums from {}", update.checksums_url));
        let checksums_text = client
            .get(&update.checksums_url)
            .timeout(Duration::from_secs(30))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.text())
            .map_err(|e| format!("Failed to download {CHECKSUMS_ASSET}: {e}"))?;
        let expected_hash = parse_checksum_for_asset(&checksums_text, &update.asset_name)
            .ok_or_else(|| {
                format!(
                    "Checksum for {} was not found in {CHECKSUMS_ASSET}.",
                    update.asset_name
                )
            })?;

        // 2. Stream the binary into %TEMP% while hashing it.
        let temp = TempFile(std::env::temp_dir().join(format!(
            "PostalAce-update-{}-{}.exe",
            std::process::id(),
            update.version.replace(['/', '\\', ' '], "_")
        )));
        log_updater(&format!("downloading {}", update.asset_url));
        let actual_hash = download_hashed(&client, &update.asset_url, &temp.0, emit)?;

        // 3. Verify before touching the running binary.
        let _ = emit(UpdateEvent::Verifying);
        if actual_hash != expected_hash {
            return Err(format!(
                "Update aborted: SHA-256 verification failed (expected {expected_hash}, got {actual_hash})."
            ));
        }
        log_updater("SHA-256 verified OK");

        // 4. Cache release notes, swap the executable, and relaunch.
        if let Some(notes) = update.release_notes.as_deref() {
            let _ = save_cached_changelog(&update.version, notes);
        }
        let exe_path = std::env::current_exe()
            .map_err(|e| format!("Could not locate the running executable: {e}"))?;
        log_updater(&format!("replacing executable at {}", exe_path.display()));
        #[cfg(windows)]
        replace_executable_in_place(&exe_path, &temp.0)?;
        #[cfg(not(windows))]
        if let Err(e) = self_replace::self_replace(&temp.0) {
            if !exe_path.exists() && fs::copy(&temp.0, &exe_path).is_err() {
                return Err(format!(
                    "Update failed and PostalAce could not be restored ({e}). Please reinstall it from GitHub Releases."
                ));
            }
            return Err(format!("Failed to replace running executable: {e}"));
        }
        drop(temp);
        log_updater("executable replaced cleanly");

        let mut relaunch_args: Vec<&str> = vec!["--just-updated"];
        if std::env::args()
            .any(|a| matches!(a.to_ascii_lowercase().as_str(), "--portable" | "/portable"))
        {
            relaunch_args.push("--portable");
        }
        relaunch_after_update(&exe_path, &relaunch_args).map_err(|e| {
            format!(
                "Update installed. Please close and reopen PostalAce (automatic restart failed: {e})."
            )
        })?;
        log_updater("relaunch scheduled; emitting ReadyToRestart");
        let _ = emit(UpdateEvent::ReadyToRestart);
        Ok(())
    }

    /// Streams `url` into `dest`, reporting progress, and returns the lowercase SHA-256 hex.
    fn download_hashed(
        client: &reqwest::blocking::Client,
        url: &str,
        dest: &Path,
        emit: &dyn Fn(UpdateEvent) -> bool,
    ) -> Result<String, String> {
        let mut resp = client
            .get(url)
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("Failed to download update binary: {e}"))?;
        let total = resp.content_length();
        log_updater(&format!(
            "download stream opened (content_length={total:?})"
        ));
        let _ = emit(UpdateEvent::DownloadProgress {
            downloaded: 0,
            total,
        });
        let mut file = File::create(dest)
            .map_err(|e| format!("Failed to create temporary update file: {e}"))?;

        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut last_reported: u64 = 0;
        let mut chunk = [0u8; 32 * 1024];
        loop {
            let n = match resp.read(&mut chunk) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("Download interrupted: {e}")),
            };
            if n == 0 {
                break;
            }
            file.write_all(&chunk[..n])
                .map_err(|e| format!("Failed writing update file: {e}"))?;
            hasher.update(&chunk[..n]);
            downloaded += n as u64;
            if downloaded - last_reported >= PROGRESS_STEP_BYTES
                || total.is_some_and(|t| downloaded >= t)
            {
                last_reported = downloaded;
                let _ = emit(UpdateEvent::DownloadProgress { downloaded, total });
            }
        }
        file.flush()
            .map_err(|e| format!("Failed to flush downloaded update: {e}"))?;
        log_updater(&format!("download complete ({downloaded} bytes)"));
        Ok(bytes_to_hex(&hasher.finalize()))
    }

    pub(super) fn run_fetch_changelog(
        repo: &str,
        since_version: Option<&str>,
        current_version: &str,
        emit: &dyn Fn(UpdateEvent) -> bool,
    ) {
        let current = strip_v_prefix(current_version);
        if current.is_empty() {
            return;
        }
        let Some(mut candidates) = fetch_release_notes(repo, current).filter(|c| !c.is_empty())
        else {
            return;
        };
        // Live GitHub notes come first so they win; local notes cover unpublished versions.
        candidates.extend(local_changelogs(current));
        let selected = select_unread_changelogs(since_version, current, candidates);
        if !selected.is_empty() {
            let _ = emit(UpdateEvent::ChangelogsLoaded(selected));
        }
    }

    /// Fetches non-empty release notes for the 20 most recent non-draft releases.
    ///
    /// Pre-release notes are skipped unless this build *is* that pre-release, so stable
    /// PCs never list test builds in "What's New?".
    fn fetch_release_notes(repo: &str, current: &str) -> Option<Vec<VersionChangelog>> {
        let repo = normalize_repo(repo)?;
        let releases: Vec<GithubRelease> = match get_json_checked(&format!(
            "https://api.github.com/repos/{repo}/releases?per_page=20"
        )) {
            Ok(releases) => releases,
            Err(JsonFetchError::NotFound(_)) => {
                let fallback = fallback_repo_on_not_found(repo)?;
                get_json_checked(&format!(
                    "https://api.github.com/repos/{fallback}/releases?per_page=20"
                ))
                .ok()?
            }
            Err(_) => return None,
        };
        Some(
            releases
                .into_iter()
                .filter(|r| !r.draft)
                .filter(|r| !r.prerelease || strip_v_prefix(&r.tag_name) == current)
                .filter_map(|r| {
                    let notes = r.body.as_deref()?.trim();
                    (!notes.is_empty()).then(|| VersionChangelog {
                        version: strip_v_prefix(&r.tag_name).to_string(),
                        notes: notes.to_string(),
                    })
                })
                .collect(),
        )
    }
}

#[cfg(feature = "online-updater")]
use online::{run_check, run_fetch_changelog, run_install};

#[cfg(not(feature = "online-updater"))]
fn run_check(
    _repo: &str,
    _channel: UpdateChannel,
    silent: bool,
    emit: &dyn Fn(UpdateEvent) -> bool,
) {
    let _ = emit(UpdateEvent::Error {
        message: "Online auto-updater is disabled in this build.".to_string(),
        silent,
    });
}

#[cfg(not(feature = "online-updater"))]
fn run_install(_update: &AvailableUpdate, emit: &dyn Fn(UpdateEvent) -> bool) {
    let _ = emit(UpdateEvent::InstallFailed(
        "Online auto-updater is disabled in this build.".to_string(),
    ));
}

#[cfg(not(feature = "online-updater"))]
fn run_fetch_changelog(
    _repo: &str,
    _since_version: Option<&str>,
    _current_version: &str,
    _emit: &dyn Fn(UpdateEvent) -> bool,
) {
}

/// Builds the hidden PowerShell 5.1 command that waits briefly for the exiting PostalAce
/// process to release its mutex and old binary, then launches the updated executable via
/// `-Verb RunAs` (prompting Windows UAC for Administrator privileges when executed from
/// the user's non-elevated `explorer.exe` shell token).
#[cfg(any(test, all(windows, feature = "online-updater")))]
fn build_unelevated_runas_ps_command(exe_path: &Path, args: &[&str]) -> String {
    let escaped_exe = exe_path.to_string_lossy().replace('\'', "''");
    if args.is_empty() {
        format!(
            "Start-Sleep -Milliseconds 600; Start-Process -FilePath '{escaped_exe}' -Verb RunAs"
        )
    } else {
        let escaped_args: Vec<String> = args
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "''")))
            .collect();
        format!(
            "Start-Sleep -Milliseconds 600; Start-Process -FilePath '{escaped_exe}' -ArgumentList @({}) -Verb RunAs",
            escaped_args.join(",")
        )
    }
}

/// Relaunches the newly replaced `PostalAce.exe` so Windows prompts the user for
/// Administrator privileges (UAC) again after the old instance exits.
#[cfg(all(windows, feature = "online-updater"))]
fn relaunch_after_update(exe_path: &Path, args: &[&str]) -> Result<(), String> {
    // Primary path (when currently elevated): spawn a hidden Medium-IL PowerShell helper
    // using `explorer.exe`'s non-elevated shell token so `Start-Process -Verb RunAs`
    // genuinely triggers Windows' UAC Administrator consent prompt after our process exits.
    match spawn_unelevated_runas_relaunch(exe_path, args) {
        Ok(()) => {
            log_updater("relaunch via unelevated RunAs helper succeeded");
            return Ok(());
        }
        Err(e) => {
            log_updater(&format!(
                "unelevated RunAs helper unavailable ({e}); trying ShellExecuteW(runas)"
            ));
        }
    }

    // Fallback 1 (e.g. non-elevated dev run or no Explorer shell): ShellExecuteW("runas").
    match spawn_shell_execute_runas(exe_path, args) {
        Ok(()) => {
            log_updater("relaunch via ShellExecuteW(runas) succeeded");
            return Ok(());
        }
        Err(e) => {
            log_updater(&format!(
                "ShellExecuteW(runas) failed ({e}); trying direct spawn"
            ));
        }
    }

    // Fallback 2: direct spawn.
    std::process::Command::new(exe_path)
        .args(args)
        .spawn()
        .map(|_| {
            log_updater("relaunch via direct Command::spawn succeeded");
        })
        .map_err(|e| e.to_string())
}

#[cfg(all(windows, feature = "online-updater"))]
fn spawn_unelevated_runas_relaunch(exe_path: &Path, args: &[&str]) -> Result<(), String> {
    use std::mem::{size_of, zeroed};

    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, DuplicateTokenEx, LookupPrivilegeValueW, SecurityImpersonation,
        TokenPrimary, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_DEFAULT,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
        TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{
        CreateProcessWithTokenW, GetCurrentProcess, OpenProcess, OpenProcessToken,
        CREATE_NO_WINDOW, LOGON_WITH_PROFILE, PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION,
        STARTUPINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

    use crate::wide::to_wide_null;

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    unsafe {
        // Best-effort: enable SeImpersonatePrivilege on our current token (already present on Admin).
        let mut cur_tok = HANDLE::default();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut cur_tok,
        )
        .is_ok()
        {
            let _cur_guard = HandleGuard(cur_tok);
            let priv_name = to_wide_null("SeImpersonatePrivilege");
            let mut luid = LUID::default();
            if LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(priv_name.as_ptr()), &mut luid).is_ok()
            {
                let tp = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES {
                        Luid: luid,
                        Attributes: SE_PRIVILEGE_ENABLED,
                    }],
                };
                let _ = AdjustTokenPrivileges(cur_tok, false, Some(&tp), 0, None, None);
            }
        }

        let shell_hwnd = GetShellWindow();
        if shell_hwnd.0.is_null() {
            return Err("No desktop shell window available".to_string());
        }
        let mut shell_pid: u32 = 0;
        GetWindowThreadProcessId(shell_hwnd, Some(&mut shell_pid));
        if shell_pid == 0 {
            return Err("Could not resolve shell PID".to_string());
        }

        let shell_proc = OpenProcess(PROCESS_QUERY_INFORMATION, false, shell_pid)
            .map_err(|e| format!("OpenProcess(shell) failed: {e}"))?;
        let _proc_guard = HandleGuard(shell_proc);

        let mut shell_tok = HANDLE::default();
        OpenProcessToken(shell_proc, TOKEN_DUPLICATE | TOKEN_QUERY, &mut shell_tok)
            .map_err(|e| format!("OpenProcessToken(shell) failed: {e}"))?;
        let _tok_guard = HandleGuard(shell_tok);

        let mut primary_tok = HANDLE::default();
        DuplicateTokenEx(
            shell_tok,
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary_tok,
        )
        .map_err(|e| format!("DuplicateTokenEx failed: {e}"))?;
        let _primary_guard = HandleGuard(primary_tok);

        let ps_exe = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let ps_cmd = build_unelevated_runas_ps_command(exe_path, args);
        let full_cmdline = format!(
            "\"{}\" -NoProfile -NonInteractive -WindowStyle Hidden -Command \"{}\"",
            ps_exe.display(),
            ps_cmd
        );

        let app_w = to_wide_null(ps_exe.as_os_str());
        let mut cmd_w = to_wide_null(&full_cmdline);
        let work_dir_w = exe_path.parent().map(|p| to_wide_null(p.as_os_str()));
        let work_dir_ptr = work_dir_w
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null());

        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = zeroed();

        CreateProcessWithTokenW(
            primary_tok,
            LOGON_WITH_PROFILE,
            PCWSTR(app_w.as_ptr()),
            PWSTR(cmd_w.as_mut_ptr()),
            CREATE_NO_WINDOW,
            None,
            work_dir_ptr,
            &si,
            &mut pi,
        )
        .map_err(|e| format!("CreateProcessWithTokenW failed: {e}"))?;

        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        Ok(())
    }
}

#[cfg(all(windows, feature = "online-updater"))]
fn spawn_shell_execute_runas(exe_path: &Path, args: &[&str]) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use crate::wide::to_wide_null;

    let verb_w = to_wide_null("runas");
    let exe_w = to_wide_null(exe_path.as_os_str());
    let args_joined = args.join(" ");
    let args_w = to_wide_null(&args_joined);
    let dir_w = exe_path.parent().map(|p| to_wide_null(p.as_os_str()));
    let dir_ptr = dir_w
        .as_ref()
        .map(|v| PCWSTR(v.as_ptr()))
        .unwrap_or(PCWSTR::null());

    let hinst = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(args_w.as_ptr()),
            dir_ptr,
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as isize) > 32 {
        Ok(())
    } else {
        Err(format!(
            "ShellExecuteW(runas) failed (code {})",
            hinst.0 as isize
        ))
    }
}

#[cfg(all(not(windows), feature = "online-updater"))]
fn relaunch_after_update(exe_path: &Path, args: &[&str]) -> Result<(), String> {
    std::process::Command::new(exe_path)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn selects_correct_windows_asset_per_architecture() {
        assert_eq!(ASSET_X64, "PostalAce-windows-x64.exe");
        assert_eq!(ASSET_ARM64, "PostalAce-windows-arm64.exe");
        assert_eq!(LEGACY_ASSET_X64, "PostalPro-windows-x64.exe");
        assert_eq!(LEGACY_ASSET_ARM64, "PostalPro-windows-arm64.exe");
        #[cfg(target_arch = "aarch64")]
        {
            assert_eq!(EXPECTED_ASSET, ASSET_ARM64);
            assert_eq!(LEGACY_EXPECTED_ASSET, LEGACY_ASSET_ARM64);
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            assert_eq!(EXPECTED_ASSET, ASSET_X64);
            assert_eq!(LEGACY_EXPECTED_ASSET, LEGACY_ASSET_X64);
        }
    }

    #[test]
    fn fallback_repo_on_not_found_covers_default_repo_only() {
        assert_eq!(
            fallback_repo_on_not_found("KingDomino/PostalAce"),
            Some("KingDomino/PostalPro")
        );
        assert_eq!(
            fallback_repo_on_not_found("https://github.com/kingdomino/postalace/"),
            Some("KingDomino/PostalPro")
        );
        assert_eq!(fallback_repo_on_not_found("KingDomino/PostalPro"), None);
        assert_eq!(fallback_repo_on_not_found("OtherOrg/CustomRepo"), None);
    }

    #[test]
    fn newest_embedded_changelog_matches_cargo_version() {
        // Bumping Cargo.toml without adding notes would show stale notes under a new header.
        // Test builds (`2.1.0-test.1`) share the notes of the release they lead up to.
        let mut current = Version::parse(CURRENT_VERSION).unwrap();
        current.pre = semver::Prerelease::EMPTY;
        assert_eq!(EMBEDDED_CHANGELOGS[0].0, current.to_string());
    }

    #[test]
    fn newest_tag_orders_prereleases_below_their_release() {
        let tags = ["v2.0.3", "v2.1.0-test.1", "v2.1.0-test.2", "not-a-version"];
        assert_eq!(newest_tag(tags), Some("v2.1.0-test.2"));
        assert_eq!(
            newest_tag(["v2.1.0-test.2", "v2.1.0", "v2.0.3"]),
            Some("v2.1.0")
        );
        assert_eq!(
            newest_tag(["v2.1.0-test.10", "v2.1.0-test.9"]),
            Some("v2.1.0-test.10")
        );
        assert_eq!(newest_tag([]), None);

        // A test PC moves onto the promoted release; a stable PC never sees test builds as newer.
        assert!(is_newer_version("2.1.0-test.2", "v2.1.0").unwrap());
        assert!(!is_newer_version("2.1.0-test.2", "v2.0.3").unwrap());
    }

    #[test]
    fn normalize_repo_accepts_owner_repo_and_urls_only() {
        assert_eq!(normalize_repo(" Owner/Repo/ "), Some("Owner/Repo"));
        assert_eq!(
            normalize_repo("https://github.com/KingDomino/Postal-Annex-QR-Hub"),
            Some("KingDomino/Postal-Annex-QR-Hub")
        );
        assert_eq!(normalize_repo("my.org/my_repo-2"), Some("my.org/my_repo-2"));
        for bad in [
            "",
            "owner",
            "/repo",
            "a/b/c",
            "a/b?x=1",
            "a/b#frag",
            "a b/c",
            "owner/repoAFNLFBF|RMA1",
        ] {
            assert_eq!(normalize_repo(bad), None, "{bad:?} should be rejected");
        }
        assert_eq!(
            issues_url("garbage"),
            format!("https://github.com/{DEFAULT_GITHUB_REPO}/issues")
        );
    }

    #[test]
    fn issues_url_formats_and_falls_back_to_default_repo() {
        assert_eq!(
            issues_url("Owner/Repo"),
            "https://github.com/Owner/Repo/issues"
        );
        assert_eq!(
            issues_url("  Owner/Repo///  "),
            "https://github.com/Owner/Repo/issues"
        );
        assert_eq!(
            issues_url("   "),
            format!("https://github.com/{DEFAULT_GITHUB_REPO}/issues")
        );
    }

    #[test]
    fn current_changelog_is_populated() {
        assert!(CURRENT_CHANGELOG.contains("PostalAce"));
        assert!(CHANGELOG_2_1_2.contains("Improved UNPK scanning"));
        assert!(CHANGELOG_2_1_1.contains("UI Improvements"));
        assert!(CHANGELOG_2_1_0.contains("What's New?"));
        assert!(CHANGELOG_2_0_4.contains("update channel"));
        assert!(CHANGELOG_2_0_3.contains("UPS Happy Returns"));
        assert!(CHANGELOG_2_0_3.contains("UNPK-"));
        assert!(CHANGELOG_2_0_3.contains("1Z"));
    }

    #[test]
    fn select_unread_changelogs_combines_skipped_versions_newest_first() {
        let releases = vec![
            VersionChangelog {
                version: "v2.0.3".to_string(),
                notes: "- 2.0.3 live notes".to_string(),
            },
            VersionChangelog {
                version: "2.0.3".to_string(),
                notes: "- 2.0.3 duplicate should lose".to_string(),
            },
            VersionChangelog {
                version: "2.0.2".to_string(),
                notes: "- 2.0.2 live notes".to_string(),
            },
            VersionChangelog {
                version: "2.0.1".to_string(),
                notes: "- 2.0.1 older notes".to_string(),
            },
        ];

        // Skipping v2.0.2 (2.0.1 -> 2.0.3) returns both 2.0.3 and 2.0.2 newest-first
        let skipped = select_unread_changelogs(Some("2.0.1"), "2.0.3", releases.clone());
        assert_eq!(
            skipped,
            vec![
                VersionChangelog {
                    version: "2.0.3".to_string(),
                    notes: "- 2.0.3 live notes".to_string(),
                },
                VersionChangelog {
                    version: "2.0.2".to_string(),
                    notes: "- 2.0.2 live notes".to_string(),
                },
            ]
        );

        // Missing last_seen_version (upgrading from pre-2.0.2 install) also returns 2.0.3 + 2.0.2
        let legacy = select_unread_changelogs(None, "2.0.3", releases.clone());
        assert_eq!(legacy.len(), 2);
        assert_eq!(legacy[0].version, "2.0.3");
        assert_eq!(legacy[1].version, "2.0.2");

        // Stepping 2.0.2 -> 2.0.3 shows only 2.0.3
        let single = select_unread_changelogs(Some("2.0.2"), "2.0.3", releases.clone());
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].version, "2.0.3");

        // Reopening manually on same version falls back to current version's notes
        let manual = select_unread_changelogs(Some("2.0.3"), "2.0.3", releases);
        assert_eq!(manual.len(), 1);
        assert_eq!(manual[0].version, "2.0.3");
    }

    #[test]
    fn cached_changelog_roundtrip_matches_version() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("qr_hub_changelog_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("last-update-notes.json");

        save_cached_changelog_to(&path, "v2.0.2", "  - Fixed bug\n- Added feature  ")
            .expect("save should succeed");

        assert_eq!(
            load_cached_changelog_from(&path, "2.0.2").as_deref(),
            Some("- Fixed bug\n- Added feature")
        );
        assert_eq!(
            load_cached_changelog_from(&path, "v2.0.2").as_deref(),
            Some("- Fixed bug\n- Added feature")
        );
        assert_eq!(load_cached_changelog_from(&path, "2.0.3"), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn semver_comparison_handles_v_prefix() {
        assert!(is_newer_version("0.1.0", "v0.1.1").unwrap());
        assert!(is_newer_version("0.1.0", "0.2.0").unwrap());
        assert!(is_newer_version("2.0.0", "v2.0.1").unwrap());
        assert!(is_newer_version("2.0.0", "2.1.0").unwrap());
        assert!(!is_newer_version("0.1.1", "v0.1.1").unwrap());
        assert!(!is_newer_version("2.0.0", "v2.0.0").unwrap());
        assert!(!is_newer_version("0.2.0", "v0.1.9").unwrap());
        assert!(is_newer_version("0.1.0", "not-a-semver").is_err());
    }

    #[test]
    fn checksum_parsing_and_verification_accepts_match_and_rejects_mismatch() {
        let payload = b"PostalAnnex+ test binary contents";
        let valid_hash: String = Sha256::digest(payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let other_hash = "0".repeat(64);

        let manifest = format!(
            "# release checksums\n{other_hash}  {ASSET_X64}\n{valid_hash}  {ASSET_ARM64}\n"
        );

        assert_eq!(
            parse_checksum_for_asset(&manifest, ASSET_ARM64),
            Some(valid_hash.clone())
        );
        assert_eq!(
            parse_checksum_for_asset(&manifest, ASSET_X64),
            Some(other_hash.clone())
        );
        assert_eq!(parse_checksum_for_asset(&manifest, "unknown.exe"), None);

        // A malformed line must not abort the search for later valid entries.
        let messy = format!("garbage\n{valid_hash} *./{ASSET_X64}\n");
        assert_eq!(
            parse_checksum_for_asset(&messy, ASSET_X64),
            Some(valid_hash.clone())
        );

        // Uppercase digests in the manifest are normalized to match our lowercase hex.
        let upper = format!("{}  {ASSET_X64}\n", valid_hash.to_uppercase());
        assert_eq!(
            parse_checksum_for_asset(&upper, ASSET_X64),
            Some(valid_hash.clone())
        );
    }

    #[test]
    fn unelevated_runas_ps_command_escapes_quotes_and_formats_args() {
        let cmd = build_unelevated_runas_ps_command(
            Path::new(r"C:\Users\O'Brien\AppData\Local\PostalAce\PostalAce.exe"),
            &["--just-updated"],
        );
        assert!(cmd.contains("Start-Sleep -Milliseconds 600;"));
        assert!(
            cmd.contains(r"-FilePath 'C:\Users\O''Brien\AppData\Local\PostalAce\PostalAce.exe'")
        );
        assert!(cmd.contains("-ArgumentList @('--just-updated') -Verb RunAs"));

        let multi = build_unelevated_runas_ps_command(
            Path::new(r"C:\PostalAce\PostalAce.exe"),
            &["--just-updated", "--portable"],
        );
        assert!(multi.contains("-ArgumentList @('--just-updated','--portable') -Verb RunAs"));
    }

    #[test]
    fn headless_update_controller_drives_banner_retry_and_restart_without_ui_loop() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let banners = Arc::new(Mutex::new(Vec::<UpdateBannerVisual>::new()));
        let notified = Arc::new(Mutex::new(Vec::<String>::new()));
        let restarted = Arc::new(AtomicBool::new(false));

        let b_clone = Arc::clone(&banners);
        let n_clone = Arc::clone(&notified);
        let r_clone = Arc::clone(&restarted);

        let (ctrl, cmd_rx) = UpdateController::new_for_test(
            "KingDomino/PostalAce".to_string(),
            UpdateChannel::Stable,
            true,
            UpdateHooks {
                on_banner: Some(Arc::new(move |vis| {
                    b_clone.lock().unwrap().push(vis);
                })),
                on_notify_available: Some(Arc::new(move |ver| {
                    n_clone.lock().unwrap().push(ver);
                })),
                on_ready_to_restart: Some(Arc::new(move || {
                    r_clone.store(true, Ordering::SeqCst);
                })),
                on_ui_changed: None,
            },
        );

        let update = AvailableUpdate {
            version: "0.1.4".to_string(),
            asset_name: ASSET_X64.to_string(),
            asset_url: "https://example.invalid/PostalAce.exe".to_string(),
            checksums_url: "https://example.invalid/checksums.txt".to_string(),
            release_notes: Some("Fixed updater".to_string()),
        };

        // 1. Update becomes available headlessly -> green banner + tray notification fire immediately.
        ctrl.inner
            .apply_event(UpdateEvent::Available(update.clone()));
        assert_eq!(ctrl.snapshot().phase, UpdatePhase::Available);
        assert_eq!(notified.lock().unwrap().as_slice(), &["0.1.4"]);
        assert_eq!(
            banners.lock().unwrap().last(),
            Some(&UpdateBannerVisual::Available {
                version: "0.1.4".to_string()
            })
        );

        // 2. Clicking green banner queues UpdateCommand::Install directly; duplicate clicks ignored.
        assert_eq!(ctrl.start_install().as_deref(), Some("0.1.4"));
        assert_eq!(ctrl.start_install(), None);
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(UpdateCommand::Install(u)) if u.version == "0.1.4"
        ));

        // 3. A racing background check must NOT overwrite install state.
        ctrl.inner
            .apply_event(UpdateEvent::UpToDate { silent: true });
        assert!(ctrl.snapshot().installing_update);
        assert!(matches!(
            ctrl.snapshot().phase,
            UpdatePhase::Downloading { .. }
        ));

        // 4. Download progress deduplicates identical percentages on the banner.
        ctrl.inner.apply_event(UpdateEvent::DownloadProgress {
            downloaded: 50,
            total: Some(100),
        });
        ctrl.inner.apply_event(UpdateEvent::DownloadProgress {
            downloaded: 50,
            total: Some(100),
        });
        let pct_50_count = banners
            .lock()
            .unwrap()
            .iter()
            .filter(|v| matches!(v, UpdateBannerVisual::Downloading { pct: Some(50), .. }))
            .count();
        assert_eq!(pct_50_count, 1);

        // 5. Failure flips banner to Failed and allows immediate retry.
        ctrl.inner
            .apply_event(UpdateEvent::InstallFailed("network drop".to_string()));
        assert!(!ctrl.snapshot().installing_update);
        assert_eq!(
            ctrl.snapshot().phase,
            UpdatePhase::InstallFailed("network drop".to_string())
        );
        assert_eq!(
            banners.lock().unwrap().last(),
            Some(&UpdateBannerVisual::Failed {
                version: "0.1.4".to_string()
            })
        );

        assert_eq!(ctrl.start_install().as_deref(), Some("0.1.4"));
        assert!(matches!(cmd_rx.try_recv(), Ok(UpdateCommand::Install(_))));

        // 6. Verify + ReadyToRestart fire restart hook directly off the UI thread.
        ctrl.inner.apply_event(UpdateEvent::Verifying);
        assert_eq!(
            banners.lock().unwrap().last(),
            Some(&UpdateBannerVisual::Verifying {
                version: "0.1.4".to_string()
            })
        );
        ctrl.inner.apply_event(UpdateEvent::ReadyToRestart);
        assert_eq!(ctrl.snapshot().phase, UpdatePhase::ReadyToRestart);
        assert!(restarted.load(Ordering::SeqCst));
        assert_eq!(
            banners.lock().unwrap().last(),
            Some(&UpdateBannerVisual::Restarting {
                version: "0.1.4".to_string()
            })
        );
    }

    #[test]
    fn replace_executable_in_place_swaps_atomically_and_keeps_backup() {
        let dir =
            std::env::temp_dir().join(format!("postalace_replace_exe_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target = dir.join("PostalAce.exe");
        let verified_new = dir.join("downloaded.exe");
        fs::write(&target, b"old-v0.1.3-binary").unwrap();
        fs::write(&verified_new, b"new-v0.1.4-binary").unwrap();

        replace_executable_in_place(&target, &verified_new).expect("replace should succeed");

        assert_eq!(fs::read(&target).unwrap(), b"new-v0.1.4-binary");
        let backup = dir.join(format!("PostalAce.exe.old.{}", std::process::id()));
        assert_eq!(fs::read(&backup).unwrap(), b"old-v0.1.3-binary");
        let staged = dir.join(format!("PostalAce.exe.new.{}", std::process::id()));
        assert!(!staged.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
