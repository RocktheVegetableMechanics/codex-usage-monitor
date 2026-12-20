use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::Accessibility::HWINEVENTHOOK;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::diagnose;
use crate::localization::{self, LanguageId, Strings};
use crate::models::AppUsageData;
use crate::native_interop::{
    self, Color, TIMER_COUNTDOWN, TIMER_POLL, TIMER_RESET_POLL, TIMER_UPDATE_CHECK, WM_APP_TRAY,
    WM_APP_USAGE_UPDATED,
};
use crate::poller;
use crate::theme;
use crate::tray_icon;
use crate::updater::{self, InstallChannel, ReleaseDescriptor, UpdateCheckResult};

/// Wrapper to make HWND sendable across threads (safe for PostMessage usage)
#[derive(Clone, Copy)]
struct SendHwnd(isize);

unsafe impl Send for SendHwnd {}

impl SendHwnd {
    fn from_hwnd(hwnd: HWND) -> Self {
        Self(hwnd.0 as isize)
    }
    fn to_hwnd(self) -> HWND {
        HWND(self.0 as *mut _)
    }
}

/// Shared application state
struct AppState {
    hwnd: SendHwnd,
    taskbar_hwnd: Option<HWND>,
    tray_notify_hwnd: Option<HWND>,
    clock_refresh: SyncSender<()>,
    clock_positions: Vec<(HWND, i32)>,
    win_event_hook: Option<HWINEVENTHOOK>,
    is_dark: bool,
    embedded: bool,
    language_override: Option<LanguageId>,
    language: LanguageId,
    display_mode: DisplayMode,
    stretch_single_row: bool,
    accent_color: AccentColor,
    antigravity_color: AntigravityColor,
    reset_in_progress: bool,
    install_channel: InstallChannel,

    session_percent: f64,
    session_text: String,
    weekly_percent: f64,
    weekly_text: String,
    codex_session_percent: f64,
    codex_session_text: String,
    codex_weekly_percent: f64,
    codex_weekly_text: String,
    antigravity_session_percent: f64,
    antigravity_session_text: String,
    antigravity_weekly_percent: f64,
    antigravity_weekly_text: String,
    claude_code_available: bool,
    show_claude_code: bool,
    show_codex: bool,
    show_antigravity: bool,
    antigravity_auto_refresh: bool,
    antigravity_refresh_on_reset: bool,
    antigravity_refresh: crate::antigravity::RefreshState,
    show_session_window: bool,
    show_codex_session: bool,
    show_antigravity_session: bool,
    show_weekly_window: bool,
    alert_threshold_percent: u8,
    notified_quota_windows: BTreeSet<String>,

    data: Option<AppUsageData>,

    poll_interval_ms: u32,
    retry_count: u32,
    force_notify_auth_error: bool,
    auth_error_paused_polling: bool,
    auth_watch_mode: poller::CredentialWatchMode,
    auth_watch_snapshot: poller::CredentialWatchSnapshot,
    last_poll_ok: bool,
    update_status: UpdateStatus,
    last_update_check_unix: Option<u64>,

    taskbar_index: usize,
    taskbar_device: Option<String>,
    tray_offset: i32,
    dragging: bool,
    drag_start_mouse_x: i32,
    drag_start_client_x: i32,
    drag_start_offset: i32,

    widget_visible: bool,
}

#[derive(Clone, Debug)]
enum UpdateStatus {
    Idle,
    Checking,
    Applying,
    UpToDate,
    Available(ReleaseDescriptor),
}

const RETRY_BASE_MS: u32 = 30_000; // 30 seconds

const POLL_1_MIN: u32 = 60_000;
const POLL_5_MIN: u32 = 300_000;
const POLL_15_MIN: u32 = 900_000;
const POLL_1_HOUR: u32 = 3_600_000;

// Menu item IDs for update frequency
const IDM_FREQ_1MIN: u16 = 10;
const IDM_FREQ_5MIN: u16 = 11;
const IDM_FREQ_15MIN: u16 = 12;
const IDM_FREQ_1HOUR: u16 = 13;
const IDM_START_WITH_WINDOWS: u16 = 20;
const IDM_RESET_POSITION: u16 = 30;
const IDM_VERSION_ACTION: u16 = 31;
const IDM_LANG_SYSTEM: u16 = 40;
const IDM_LANG_ENGLISH: u16 = 41;
const IDM_LANG_DUTCH: u16 = 42;
const IDM_LANG_SPANISH: u16 = 43;
const IDM_LANG_FRENCH: u16 = 44;
const IDM_LANG_GERMAN: u16 = 45;
const IDM_LANG_JAPANESE: u16 = 46;
const IDM_LANG_KOREAN: u16 = 47;
const IDM_LANG_TRADITIONAL_CHINESE: u16 = 48;
const IDM_LANG_RUSSIAN: u16 = 49;
const IDM_LANG_PORTUGUESE_BRAZIL: u16 = 50;
const IDM_LANG_SIMPLIFIED_CHINESE: u16 = 51;
const IDM_MODEL_CLAUDE_CODE: u16 = 60;
const IDM_MODEL_CODEX: u16 = 61;
const IDM_MODEL_ANTIGRAVITY: u16 = 62;
const IDM_REFRESH_ANTIGRAVITY: u16 = 63;
const IDM_AUTO_REFRESH_ANTIGRAVITY: u16 = 64;
const IDM_REFRESH_ANTIGRAVITY_ON_RESET: u16 = 65;
const TIMER_ANTIGRAVITY: usize = 5;
const IDM_SHOW_SESSION_WINDOW: u16 = 71;
const IDM_SHOW_WEEKLY_WINDOW: u16 = 72;
const IDM_SHOW_CODEX_SESSION: u16 = 73;
const IDM_SHOW_ANTIGRAVITY_SESSION: u16 = 74;
const IDM_ALERT_OFF: u16 = 80;
const IDM_ALERT_10: u16 = 81;
const IDM_ALERT_20: u16 = 82;
const IDM_ALERT_30: u16 = 83;
const IDM_DISPLAY_SEGMENTED_COUNTDOWN: u16 = 90;
const IDM_DISPLAY_CONTINUOUS_COUNTDOWN: u16 = 91;
const IDM_DISPLAY_SEGMENTED_RESET: u16 = 92;
const IDM_DISPLAY_CONTINUOUS_RESET: u16 = 93;
const IDM_SINGLE_ROW_NORMAL: u16 = 94;
const IDM_SINGLE_ROW_STRETCH: u16 = 95;
const IDM_COLOR_THEME: u16 = 100;
const IDM_COLOR_ORANGE: u16 = 101;
const IDM_COLOR_BLUE: u16 = 102;
const IDM_COLOR_GREEN: u16 = 103;
const IDM_BANKED_RESET: u16 = 107;
const IDM_TASKBAR_BASE: u16 = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AntigravityColor {
    #[default]
    Blue,
    Violet,
    Rainbow,
}

impl AntigravityColor {
    const OPTIONS: [(Self, u16, &'static str, &'static str); 3] = [
        (Self::Blue, 104, "蓝色", "Blue"),
        (Self::Violet, 105, "蓝紫", "Blue violet"),
        (Self::Rainbow, 106, "彩虹", "Rainbow"),
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AccentColor {
    #[default]
    Theme,
    Orange,
    Blue,
    Green,
}

impl AccentColor {
    const ALL: [Self; 4] = [Self::Theme, Self::Orange, Self::Blue, Self::Green];

    fn menu_id(self) -> u16 {
        match self {
            Self::Theme => IDM_COLOR_THEME,
            Self::Orange => IDM_COLOR_ORANGE,
            Self::Blue => IDM_COLOR_BLUE,
            Self::Green => IDM_COLOR_GREEN,
        }
    }

    fn label(self, chinese: bool) -> &'static str {
        match (self, chinese) {
            (Self::Theme, true) => "默认",
            (Self::Orange, true) => "橙色",
            (Self::Blue, true) => "蓝色",
            (Self::Green, true) => "绿色",
            (Self::Theme, false) => "Default",
            (Self::Orange, false) => "Orange",
            (Self::Blue, false) => "Blue",
            (Self::Green, false) => "Green",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DisplayMode {
    #[default]
    SegmentedCountdown,
    ContinuousCountdown,
    SegmentedResetTime,
    ContinuousResetTime,
}

impl DisplayMode {
    const ALL: [Self; 4] = [
        Self::SegmentedCountdown,
        Self::ContinuousCountdown,
        Self::SegmentedResetTime,
        Self::ContinuousResetTime,
    ];

    fn segmented(self) -> bool {
        matches!(self, Self::SegmentedCountdown | Self::SegmentedResetTime)
    }

    fn reset_time(self) -> bool {
        matches!(self, Self::SegmentedResetTime | Self::ContinuousResetTime)
    }

    fn menu_id(self) -> u16 {
        match self {
            Self::SegmentedCountdown => IDM_DISPLAY_SEGMENTED_COUNTDOWN,
            Self::ContinuousCountdown => IDM_DISPLAY_CONTINUOUS_COUNTDOWN,
            Self::SegmentedResetTime => IDM_DISPLAY_SEGMENTED_RESET,
            Self::ContinuousResetTime => IDM_DISPLAY_CONTINUOUS_RESET,
        }
    }

    fn label(self, chinese: bool) -> &'static str {
        match (self, chinese) {
            (Self::SegmentedCountdown, true) => "分段条 · 倒计时",
            (Self::ContinuousCountdown, true) => "连续条 · 倒计时",
            (Self::SegmentedResetTime, true) => "分段条 · 重置时间",
            (Self::ContinuousResetTime, true) => "连续条 · 重置时间",
            (Self::SegmentedCountdown, false) => "Segmented bar · Countdown",
            (Self::ContinuousCountdown, false) => "Continuous bar · Countdown",
            (Self::SegmentedResetTime, false) => "Segmented bar · Reset time",
            (Self::ContinuousResetTime, false) => "Continuous bar · Reset time",
        }
    }
}

const WM_DPICHANGED_MSG: u32 = 0x02E0;
const WM_APP_UPDATE_CHECK_COMPLETE: u32 = WM_APP + 2;
const WM_APP_TASKBAR_RECOVERY: u32 = WM_APP + 4;
const WM_APP_BANKED_RESET_COMPLETE: u32 = WM_APP + 5;
const WM_APP_CLOCK_CHANGED: u32 = WM_APP + 6;
const TRAY_ICON_UPDATE_REPOSITION_SUPPRESS_MS: u64 = 750;

/// How often the watchdog thread polls for an explorer.exe restart (which
/// recreates the taskbar and wipes our tray-icon registration).
const TASKBAR_WATCH_INTERVAL_SECS: u64 = 2;

static SUPPRESS_TRAY_REPOSITION_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// DPI of the selected taskbar (96 = 100%, 144 = 150%, 192 = 200%).
static CURRENT_DPI: AtomicU32 = AtomicU32::new(96);

/// Scale a base pixel value (designed at 96 DPI) to the current DPI.
fn sc(px: i32) -> i32 {
    let dpi = CURRENT_DPI.load(Ordering::Relaxed);
    (px as f64 * dpi as f64 / 96.0).round() as i32
}

/// A reparented child can retain the DPI of the monitor where it was created.
/// Use the host taskbar's DPI so drawing and positioning use the target scale.
fn refresh_dpi() {
    let hwnd = {
        let state = lock_state();
        state.as_ref().map(|s| s.taskbar_hwnd.unwrap_or(s.hwnd.to_hwnd()))
    };
    if let Some(hwnd) = hwnd {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi > 0 {
            CURRENT_DPI.store(dpi, Ordering::Relaxed);
        }
    }
}

/// Spacing below which two relaunches are treated as a storm (e.g. explorer.exe
/// crash-looping); when detected we back off instead of spawning in a tight loop.
const RELAUNCH_THROTTLE_SECS: u64 = 10;
const RELAUNCH_BACKOFF_SECS: u64 = 30;
/// Environment flag set on a relaunched child so it waits for the previous
/// instance's single-instance mutex instead of exiting immediately.
const ENV_RELAUNCH: &str = "CODEX_USAGE_RELAUNCH";
/// Unix timestamp (seconds) of the relaunch that spawned this process, passed to
/// the child so it can detect a relaunch storm.
const ENV_LAST_RELAUNCH_UNIX: &str = "CODEX_USAGE_LAST_RELAUNCH_UNIX";

/// Relaunch the widget as a fresh process after explorer.exe has restarted.
///
/// When the shell restarts it destroys our embedded child window outright (the
/// window is gone, not merely orphaned - `IsWindow` returns false) and leaves
/// the UI thread parked in `GetMessage` with no window to recreate in place.
/// Spawning a clean new process - which re-embeds into the freshly created
/// taskbar - and exiting this one is the robust recovery. The child is flagged
/// via `ENV_RELAUNCH` so it waits for this instance's single-instance mutex to
/// be released before taking over (see the guard in `run`).
fn relaunch_self() {
    // Back off if we are relaunching very soon after the relaunch that spawned
    // us: that signals the shell is crash-looping, not a one-off restart.
    let now = now_unix_secs();
    let last = std::env::var(ENV_LAST_RELAUNCH_UNIX)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if last != 0 && now.saturating_sub(last) < RELAUNCH_THROTTLE_SECS {
        diagnose::log("relaunch storm detected; backing off before relaunching");
        std::thread::sleep(Duration::from_secs(RELAUNCH_BACKOFF_SECS));
    }

    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            diagnose::log_error("watchdog: unable to resolve current executable", error);
            return;
        }
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    match std::process::Command::new(exe)
        .args(&args)
        .env(ENV_RELAUNCH, "1")
        .env(ENV_LAST_RELAUNCH_UNIX, now.to_string())
        .spawn()
    {
        Ok(_) => {
            diagnose::log("watchdog: relaunched fresh instance, exiting old one");
            std::process::exit(0);
        }
        Err(error) => {
            diagnose::log_error("watchdog: unable to spawn relaunched instance", error);
        }
    }
}

/// Detect explorer.exe restarts and recover from them.
///
/// Once explorer destroys the taskbar, our embedded child window is destroyed
/// and the UI message loop is dead, so recovery cannot happen in-process. This
/// dedicated thread relaunches a destroyed widget, or asks the UI thread to
/// restore a live widget to the selected display when its attachment changes.
fn spawn_taskbar_watchdog() {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(TASKBAR_WATCH_INTERVAL_SECS));
        let stored = {
            let state = lock_state();
            state.as_ref().map(|s| (
                s.hwnd.to_hwnd(), s.taskbar_hwnd, s.taskbar_index, s.taskbar_device.clone(),
            ))
        };
        let Some((hwnd, current, index, preferred_device)) = stored else {
            continue;
        };
        let taskbars = native_interop::find_taskbars();
        if taskbars.is_empty() {
            continue;
        }
        if !unsafe { IsWindow(hwnd) }.as_bool() {
            diagnose::log("watchdog: embedded window destroyed -> relaunching");
            relaunch_self();
            continue;
        }
        if let Some(index) = recovery_taskbar_index(&taskbars, current, index, preferred_device.as_deref()) {
            if taskbar_attachment_changed(hwnd, current, taskbars[index].hwnd) {
                // Reparent on the UI thread, and re-check there in case the user
                // selected another display while this snapshot was being taken.
                unsafe { let _ = PostMessageW(hwnd, WM_APP_TASKBAR_RECOVERY, WPARAM(0), LPARAM(0)); }
            }
        }
    });
}

fn load_embedded_app_icons() -> (HICON, HICON) {
    unsafe {
        let mut exe_buf = [0u16; 260];
        let len = GetModuleFileNameW(None, &mut exe_buf) as usize;
        if len == 0 {
            return (HICON::default(), HICON::default());
        }

        let mut large_icon = HICON::default();
        let mut small_icon = HICON::default();
        let extracted = ExtractIconExW(
            PCWSTR::from_raw(exe_buf.as_ptr()),
            0,
            Some(&mut large_icon),
            Some(&mut small_icon),
            1,
        );

        if extracted == 0 {
            (HICON::default(), HICON::default())
        } else {
            (large_icon, small_icon)
        }
    }
}

unsafe impl Send for AppState {}

static STATE: Mutex<Option<AppState>> = Mutex::new(None);

/// Lock STATE safely, recovering from poisoned mutex
fn lock_state() -> MutexGuard<'static, Option<AppState>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

const SETTINGS_DIR: &str = "CodexUsage";
const LEGACY_SETTINGS_DIR: &str = "ClaudeCodeUsageMonitor";

fn appdata_path(directory: &str) -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(appdata).join(directory).join("settings.json")
}

fn settings_path() -> PathBuf {
    appdata_path(SETTINGS_DIR)
}

fn legacy_settings_path() -> PathBuf {
    appdata_path(LEGACY_SETTINGS_DIR)
}

#[derive(Debug, Serialize, Deserialize)]
struct SettingsFile {
    #[serde(default)]
    tray_offset: i32,
    #[serde(default)]
    taskbar_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    taskbar_device: Option<String>,
    #[serde(default = "default_poll_interval")]
    poll_interval_ms: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(default)]
    display_mode: DisplayMode,
    #[serde(default)]
    stretch_single_row: bool,
    #[serde(default)]
    accent_color: AccentColor,
    #[serde(default)]
    antigravity_color: AntigravityColor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_update_check_unix: Option<u64>,
    #[serde(default = "default_widget_visible")]
    widget_visible: bool,
    #[serde(default = "default_show_claude_code")]
    show_claude_code: bool,
    #[serde(default = "default_show_codex")]
    show_codex: bool,
    #[serde(default = "default_show_antigravity")]
    show_antigravity: bool,
    #[serde(default)]
    antigravity_auto_refresh: bool,
    #[serde(default)]
    antigravity_refresh_on_reset: bool,
    #[serde(default = "default_show_usage_window")]
    show_session_window: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    show_codex_session: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    show_antigravity_session: Option<bool>,
    #[serde(default = "default_show_usage_window")]
    show_weekly_window: bool,
    #[serde(default)]
    alert_threshold_percent: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    notified_quota_windows: Vec<String>,
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self {
            tray_offset: 0,
            taskbar_index: 0,
            taskbar_device: None,
            poll_interval_ms: default_poll_interval(),
            language: None,
            display_mode: DisplayMode::default(),
            stretch_single_row: false,
            accent_color: AccentColor::default(),
            antigravity_color: AntigravityColor::default(),
            last_update_check_unix: None,
            widget_visible: true,
            show_claude_code: false,
            show_codex: true,
            show_antigravity: false,
            antigravity_auto_refresh: false,
            antigravity_refresh_on_reset: false,
            show_session_window: true,
            show_codex_session: None,
            show_antigravity_session: None,
            show_weekly_window: true,
            alert_threshold_percent: 0,
            notified_quota_windows: Vec::new(),
        }
    }
}

fn default_poll_interval() -> u32 {
    POLL_15_MIN
}

fn default_widget_visible() -> bool {
    true
}

fn default_show_claude_code() -> bool {
    false
}

fn default_show_codex() -> bool {
    true
}

fn default_show_antigravity() -> bool {
    false
}

fn default_show_usage_window() -> bool {
    true
}

fn load_settings(claude_code_available: bool) -> SettingsFile {
    let current_path = settings_path();
    let legacy_path = legacy_settings_path();
    let (settings, migrated) = load_settings_from_paths(&current_path, &legacy_path)
        .unwrap_or_else(|| (SettingsFile::default(), false));
    let settings = normalize_settings(settings);
    let (settings, claude_auto_disabled) =
        apply_claude_code_availability(settings, claude_code_available);
    if migrated || claude_auto_disabled {
        save_settings(&settings);
        if migrated {
            diagnose::log(format!(
                "migrated settings from {} to {}",
                legacy_path.display(),
                current_path.display()
            ));
        }
        if claude_auto_disabled {
            diagnose::log(
                "disabled Claude Code monitoring because no CLI credentials are available",
            );
        }
    }
    settings
}

fn apply_claude_code_availability(
    mut settings: SettingsFile,
    claude_code_available: bool,
) -> (SettingsFile, bool) {
    let disabled = settings.show_claude_code && !claude_code_available;
    if disabled {
        settings.show_claude_code = false;
        settings = normalize_settings(settings);
    }
    (settings, disabled)
}

fn load_settings_from_paths(
    current_path: &std::path::Path,
    legacy_path: &std::path::Path,
) -> Option<(SettingsFile, bool)> {
    if let Ok(content) = std::fs::read_to_string(current_path) {
        return serde_json::from_str(&content)
            .ok()
            .map(|settings| (settings, false));
    }

    let content = std::fs::read_to_string(legacy_path).ok()?;
    serde_json::from_str(&content)
        .ok()
        .map(|settings| (settings, true))
}

fn normalize_settings(mut settings: SettingsFile) -> SettingsFile {
    if !settings.show_claude_code && !settings.show_codex && !settings.show_antigravity {
        settings.show_codex = true;
    }
    let codex_session = settings.show_codex_session.get_or_insert(settings.show_session_window);
    let antigravity_session = settings.show_antigravity_session.get_or_insert(settings.show_session_window);
    if !settings.show_weekly_window
        && !(settings.show_claude_code && settings.show_session_window
            || settings.show_codex && *codex_session
            || settings.show_antigravity && *antigravity_session)
    {
        if settings.show_claude_code {
            settings.show_session_window = true;
        } else if settings.show_codex {
            *codex_session = true;
        } else {
            *antigravity_session = true;
        }
    }
    if !matches!(settings.alert_threshold_percent, 0 | 10 | 20 | 30) {
        settings.alert_threshold_percent = 0;
    }
    settings.notified_quota_windows.sort();
    settings.notified_quota_windows.dedup();
    settings
}

fn save_settings(settings: &SettingsFile) {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = std::fs::write(path, json);
    }
}

fn save_state_settings() {
    let state = lock_state();
    if let Some(s) = state.as_ref() {
        save_settings(&SettingsFile {
            tray_offset: s.tray_offset,
            taskbar_index: s.taskbar_index,
            taskbar_device: s.taskbar_device.clone(),
            poll_interval_ms: s.poll_interval_ms,
            language: s
                .language_override
                .map(|language| language.code().to_string()),
            display_mode: s.display_mode,
            stretch_single_row: s.stretch_single_row,
            accent_color: s.accent_color,
            antigravity_color: s.antigravity_color,
            last_update_check_unix: s.last_update_check_unix,
            widget_visible: s.widget_visible,
            show_claude_code: s.show_claude_code,
            show_codex: s.show_codex,
            show_antigravity: s.show_antigravity,
            antigravity_auto_refresh: s.antigravity_auto_refresh,
            antigravity_refresh_on_reset: s.antigravity_refresh_on_reset,
            show_session_window: s.show_session_window,
            show_codex_session: Some(s.show_codex_session),
            show_antigravity_session: Some(s.show_antigravity_session),
            show_weekly_window: s.show_weekly_window,
            alert_threshold_percent: s.alert_threshold_percent,
            notified_quota_windows: s.notified_quota_windows.iter().cloned().collect(),
        });
    }
}

fn format_precise_reset_time(resets_at: Option<SystemTime>) -> Option<String> {
    let local = native_interop::system_time_to_local(resets_at?)?;
    Some(format_local_system_time(local))
}

fn format_local_system_time(local: SYSTEMTIME) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}

fn service_tooltip(
    service: &str,
    session_text: &str,
    weekly_text: &str,
    show_session_window: bool,
    show_weekly_window: bool,
) -> String {
    let mut parts = Vec::new();
    if show_session_window {
        parts.push(format!("5h {session_text}"));
    }
    if show_weekly_window {
        parts.push(format!("7d {weekly_text}"));
    }
    if parts.is_empty() {
        return String::new();
    }
    format!("{service}: {}", parts.join(" | "))
}

fn short_rows(enabled: [bool; 3], preferred: [bool; 3], present: [bool; 3]) -> [bool; 3] {
    std::array::from_fn(|i| enabled[i] && preferred[i] && present[i])
}

impl AppState {
    fn enabled_services(&self) -> [bool; 3] {
        [self.show_claude_code, self.show_codex, self.show_antigravity]
    }

    fn short_preferences(&self) -> [bool; 3] {
        [self.show_session_window, self.show_codex_session, self.show_antigravity_session]
    }

    fn usage_rows(&self) -> [[bool; 3]; 2] {
        let enabled = self.enabled_services();
        let data = self.data.as_ref().filter(|_| self.last_poll_ok);
        let providers = [
            data.and_then(|data| data.claude_code.as_ref()),
            data.and_then(|data| data.codex.as_ref()),
            self.antigravity_refresh.quota(),
        ];
        let mut short = short_rows(enabled, self.short_preferences(), providers.map(|usage|
            usage.map_or(!self.show_weekly_window, |usage| usage.session.present)
        ));
        let weekly = std::array::from_fn(|i| enabled[i] && self.show_weekly_window
            && providers[i].map_or(true, |usage| usage.weekly.present));
        // Keep a status line when the chosen periods are absent for every service.
        if !short.into_iter().chain(weekly).any(|visible| visible) {
            let mut fallback = enabled;
            // A successful CLI response gives us the actual Antigravity periods.
            fallback[2] &= providers[2].is_none();
            if self.show_weekly_window {
                return [short, fallback];
            }
            short = short_rows(fallback, self.short_preferences(), [true; 3]);
        }
        [short, weekly]
    }

    fn keep_one_period(&mut self) {
        if !self.show_weekly_window && !short_rows(
            self.enabled_services(), self.short_preferences(), [true; 3]
        ).into_iter().any(|enabled| enabled) {
            self.show_weekly_window = true;
        }
    }

    fn can_redeem_codex_reset(&self) -> bool {
        self.show_codex && self.last_poll_ok && !self.reset_in_progress
            && self.data.as_ref().and_then(|data| data.codex.as_ref()).is_some_and(|usage| {
                let weekly = &usage.weekly;
                weekly.present && weekly.percentage >= 100.0
                    && weekly.resets_at.is_none_or(|time| time > SystemTime::now())
            })
    }
}

fn claude_code_menu_label(
    strings: Strings,
    language: LanguageId,
    claude_code_available: bool,
) -> String {
    if claude_code_available {
        strings.claude_code_model.to_string()
    } else if language == LanguageId::SimplifiedChinese {
        "Claude Code（需登录 CLI）".to_string()
    } else {
        "Claude Code (CLI login required)".to_string()
    }
}

struct QuotaAlert {
    kind: tray_icon::TrayIconKind,
    title: String,
    message: String,
}

fn collect_low_quota_alerts(state: &mut AppState, data: &AppUsageData) -> Vec<QuotaAlert> {
    let threshold = state.alert_threshold_percent;
    if threshold == 0 {
        return Vec::new();
    }

    let strings = state.language.strings();
    let mut alerts = Vec::new();
    if state.show_claude_code {
        if let Some(usage) = data.claude_code.as_ref() {
            append_provider_alerts(
                &mut alerts,
                &mut state.notified_quota_windows,
                threshold,
                state.language,
                tray_icon::TrayIconKind::Claude,
                "claude",
                strings.claude_code_model,
                usage,
                strings,
            );
        }
    }
    if state.show_codex {
        if let Some(usage) = data.codex.as_ref() {
            append_provider_alerts(
                &mut alerts,
                &mut state.notified_quota_windows,
                threshold,
                state.language,
                tray_icon::TrayIconKind::Codex,
                "codex",
                strings.codex_model,
                usage,
                strings,
            );
        }
    }
    alerts
}

#[allow(clippy::too_many_arguments)]
fn append_provider_alerts(
    alerts: &mut Vec<QuotaAlert>,
    notified: &mut BTreeSet<String>,
    threshold: u8,
    language: LanguageId,
    kind: tray_icon::TrayIconKind,
    provider_key: &str,
    provider_label: &str,
    usage: &crate::models::UsageData,
    strings: Strings,
) {
    append_quota_alert(
        alerts,
        notified,
        threshold,
        language,
        kind,
        provider_key,
        provider_label,
        "session",
        strings.session_window,
        &usage.session,
    );
    append_quota_alert(
        alerts,
        notified,
        threshold,
        language,
        kind,
        provider_key,
        provider_label,
        "weekly",
        strings.weekly_window,
        &usage.weekly,
    );
}

#[allow(clippy::too_many_arguments)]
fn append_quota_alert(
    alerts: &mut Vec<QuotaAlert>,
    notified: &mut BTreeSet<String>,
    threshold: u8,
    language: LanguageId,
    kind: tray_icon::TrayIconKind,
    provider_key: &str,
    provider_label: &str,
    window_key: &str,
    window_label: &str,
    section: &crate::models::UsageSection,
) {
    if !section.is_current(SystemTime::now()) {
        return;
    }
    let prefix = format!("{provider_key}:{window_key}:");
    let reset_key = section
        .resets_at
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|value| value.as_secs().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let key = format!("{prefix}{reset_key}");
    notified.retain(|existing| !existing.starts_with(&prefix) || existing == &key);

    let remaining = poller::remaining_percentage(section.percentage).round() as u8;
    if remaining > threshold || !notified.insert(key) {
        return;
    }

    let reset = format_precise_reset_time(section.resets_at);
    let (title, message) = if language == LanguageId::SimplifiedChinese {
        (
            format!("{provider_label} 额度提醒"),
            format!(
                "{window_label}额度仅剩 {remaining}%，重置时间：{}",
                reset.unwrap_or_else(|| "未知".to_string())
            ),
        )
    } else {
        (
            format!("{provider_label} quota alert"),
            format!(
                "{window_label} quota has {remaining}% remaining. Reset: {}",
                reset.unwrap_or_else(|| "unknown".to_string())
            ),
        )
    };
    alerts.push(QuotaAlert {
        kind,
        title,
        message,
    });
}

fn tray_icon_data_from_state() -> Option<tray_icon::TrayIconData> {
    let state = lock_state();
    match state.as_ref() {
        Some(s) if s.last_poll_ok || s.show_antigravity => {
            let mut services = Vec::new();
            let strings = s.language.strings();
            let [short, weekly] = s.usage_rows();
            if s.show_claude_code && s.last_poll_ok {
                services.push(service_tooltip(
                    strings.claude_code_model,
                    &s.session_text,
                    &s.weekly_text,
                    short[0],
                    weekly[0],
                ));
            }
            if s.show_codex && s.last_poll_ok {
                services.push(service_tooltip(
                    strings.codex_model,
                    &s.codex_session_text,
                    &s.codex_weekly_text,
                    short[1],
                    weekly[1],
                ));
            }
            if s.show_antigravity {
                let tooltip = antigravity_tooltip(s, short[2], weekly[2]);
                if s.antigravity_refresh.error.is_some() {
                    services.insert(0, tooltip);
                } else {
                    services.push(tooltip);
                }
            }
            services.retain(|line| !line.is_empty());
            Some(tray_icon::TrayIconData {
                tooltip: if services.is_empty() {
                    strings.window_title.to_string()
                } else {
                    services.join("\n")
                },
            })
        }
        Some(s) => {
            let strings = s.language.strings();
            let tooltip = match (s.show_claude_code, s.show_codex, s.show_antigravity) {
                (false, true, false) => strings.codex_window_title,
                (false, false, true) => strings.antigravity_window_title,
                _ => strings.window_title,
            };
            Some(tray_icon::TrayIconData {
                tooltip: tooltip.to_string(),
            })
        }
        None => None,
    }
}

fn sync_tray_icons(hwnd: HWND) {
    let icon = tray_icon_data_from_state();
    tray_icon::sync(hwnd, icon.as_ref());
}

fn toggle_widget_visibility(hwnd: HWND) {
    let new_visible = {
        let mut state = lock_state();
        if let Some(s) = state.as_mut() {
            s.widget_visible = !s.widget_visible;
            s.widget_visible
        } else {
            return;
        }
    };
    save_state_settings();
    unsafe {
        if new_visible {
            position_at_taskbar();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            render_layered();
        } else {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn recovery_taskbar_index(
    taskbars: &[native_interop::TaskbarWindow],
    current: Option<HWND>,
    requested_index: usize,
    preferred_device: Option<&str>,
) -> Option<usize> {
    if taskbars.is_empty() {
        return None;
    }
    preferred_device
        .and_then(|device| taskbars.iter().position(|taskbar| {
            native_interop::monitor_device(taskbar.hwnd).as_deref() == Some(device)
        }))
        .or_else(|| taskbars.iter().position(|taskbar| Some(taskbar.hwnd) == current))
        .or(Some(requested_index.min(taskbars.len() - 1)))
}

fn taskbar_attachment_changed(hwnd: HWND, current: Option<HWND>, target: HWND) -> bool {
    current != Some(target) || unsafe { GetParent(hwnd).ok() } != Some(target)
}

fn recover_taskbar_attachment() {
    let (hwnd, current, index, preferred_device) = {
        let state = lock_state();
        let Some(s) = state.as_ref() else { return; };
        if s.dragging { return; }
        (s.hwnd.to_hwnd(), s.taskbar_hwnd, s.taskbar_index, s.taskbar_device.clone())
    };
    let taskbars = native_interop::find_taskbars();
    let Some(index) = recovery_taskbar_index(&taskbars, current, index, preferred_device.as_deref()) else {
        return;
    };
    if taskbar_attachment_changed(hwnd, current, taskbars[index].hwnd) {
        diagnose::log(format!(
            "recovering taskbar attachment: current={current:?} target={:?} preferred={preferred_device:?}",
            taskbars[index].hwnd,
        ));
        if attach_to_taskbar(hwnd, index, preferred_device.as_deref()) {
            position_at_taskbar();
            render_layered();
            sync_tray_icons(hwnd);
        }
    }
}

fn attach_to_taskbar(hwnd: HWND, requested_index: usize, preferred_device: Option<&str>) -> bool {
    let taskbars = native_interop::find_taskbars();
    let Some(index) = recovery_taskbar_index(&taskbars, None, requested_index, preferred_device) else {
        diagnose::log("taskbar not found; using fallback popup window");
        return false;
    };
    let taskbar = taskbars[index];
    diagnose::log(format!(
        "taskbar selected index={index} count={} hwnd={:?} rect=({}, {}, {}, {})",
        taskbars.len(),
        taskbar.hwnd,
        taskbar.rect.left,
        taskbar.rect.top,
        taskbar.rect.right,
        taskbar.rect.bottom
    ));

    let old_hook = {
        let mut state = lock_state();
        state.as_mut().and_then(|s| s.win_event_hook.take())
    };
    if let Some(hook) = old_hook {
        native_interop::unhook_win_event(hook);
    }

    native_interop::embed_in_taskbar(hwnd, taskbar.hwnd);

    let tray_notify = native_interop::find_child_window(taskbar.hwnd, "TrayNotifyWnd");
    if tray_notify.is_some() {
        diagnose::log("TrayNotifyWnd found");
    } else {
        diagnose::log("TrayNotifyWnd not found");
    }

    let hook_hwnd = tray_notify.unwrap_or(taskbar.hwnd);
    let hook = native_interop::set_tray_event_hook(
        native_interop::get_window_thread_id(hook_hwnd),
        on_tray_location_changed,
    );
    if hook.is_some() {
        diagnose::log("tray event hook installed");
    } else {
        diagnose::log("tray event hook could not be installed");
    }

    let mut state = lock_state();
    if let Some(s) = state.as_mut() {
        s.taskbar_hwnd = Some(taskbar.hwnd);
        s.tray_notify_hwnd = tray_notify;
        let _ = s.clock_refresh.try_send(());
        s.win_event_hook = hook;
        s.taskbar_index = index;
        // A temporary fallback must not replace the user's selected display.
        s.taskbar_device = preferred_device.map(str::to_owned)
            .or_else(|| native_interop::monitor_device(taskbar.hwnd));
        s.embedded = true;
    }
    drop(state);
    refresh_dpi();
    true
}

fn taskbar_display_label(taskbar: &native_interop::TaskbarWindow, index: usize, chinese: bool) -> String {
    let device = native_interop::monitor_device(taskbar.hwnd).unwrap_or_default();
    let number = device.strip_prefix(r"\\.\DISPLAY").unwrap_or("");
    let number = if number.is_empty() { (index + 1).to_string() } else { number.to_string() };
    let primary = native_interop::monitor_info(taskbar.hwnd)
        .map(|info| info.monitorInfo.dwFlags & 1 != 0)
        .unwrap_or(false);
    let scale = unsafe { GetDpiForWindow(taskbar.hwnd) } * 100 / 96;
    let display = if chinese { "显示屏" } else { "Display" };
    let primary_label = if primary {
        if chinese { " · 主屏" } else { " · Primary" }
    } else {
        ""
    };
    format!("{display} {number}{primary_label} · {scale}%")
}

fn taskbar_at_point(pt: POINT) -> Option<(usize, native_interop::TaskbarWindow)> {
    native_interop::find_taskbars()
        .into_iter()
        .enumerate()
        .find(|(_, taskbar)| {
            pt.x >= taskbar.rect.left
                && pt.x < taskbar.rect.right
                && pt.y >= taskbar.rect.top
                && pt.y < taskbar.rect.bottom
        })
}

// Keep UI Automation off both the embedded window thread and the watchdog.
// One pending refresh covers all layout events during a slow Explorer query.
fn spawn_clock_worker(mut refresh: impl FnMut() -> bool + Send + 'static) -> SyncSender<()> {
    let (tx, rx) = sync_channel(1);
    std::thread::spawn(move || {
        if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
            diagnose::log("clock worker: COM initialization failed");
            return;
        }
        while rx.recv().is_ok() {
            // A freshly created taskbar may not have a clock yet. Bound the
            // retries because Windows can also be configured to hide it.
            for attempt in 0..4 {
                if attempt > 0 {
                    std::thread::sleep(Duration::from_secs(TASKBAR_WATCH_INTERVAL_SECS));
                }
                if refresh() { break; }
            }
        }
        unsafe { CoUninitialize(); }
    });
    tx
}

fn refresh_clock_positions(widget: SendHwnd) -> bool {
    // Include other displays so a cross-monitor drop has its anchor ready.
    let mut positions = Vec::new();
    let mut ready = true;
    for bar in native_interop::find_taskbars() {
        if native_interop::find_child_window(bar.hwnd, "TrayNotifyWnd").is_some() {
            continue;
        }
        match native_interop::xaml_clock_left(bar.hwnd) {
            Some(left) if bar.rect.left < left && left < bar.rect.right => {
                positions.push((bar.hwnd, left));
            }
            _ => ready = false,
        }
    }
    let changed = {
        let mut state = lock_state();
        let Some(s) = state.as_mut() else { return true; };
        let changed = s.clock_positions != positions;
        s.clock_positions = positions;
        changed
    };
    if changed {
        unsafe {
            let _ = PostMessageW(widget.to_hwnd(), WM_APP_CLOCK_CHANGED, WPARAM(0), LPARAM(0));
        }
    }
    ready
}

fn taskbar_tray_left(hwnd: HWND) -> Option<i32> {
    if let Some(tray) = native_interop::find_child_window(hwnd, "TrayNotifyWnd") {
        return native_interop::get_window_rect_safe(tray).map(|rect| rect.left);
    }
    let state = lock_state();
    state.as_ref()?.clock_positions.iter()
        .find_map(|&(bar, left)| (bar == hwnd).then_some(left))
}

fn tray_left_for_taskbar(taskbar_hwnd: HWND, taskbar_rect: RECT) -> i32 {
    taskbar_tray_left(taskbar_hwnd).unwrap_or(taskbar_rect.right)
}

fn clamp_offset_for_taskbar(taskbar_hwnd: HWND, taskbar_rect: RECT, offset: i32) -> i32 {
    let tray_left = tray_left_for_taskbar(taskbar_hwnd, taskbar_rect);
    let max_offset = (tray_left - taskbar_rect.left - total_widget_width()).max(0);
    offset.clamp(0, max_offset)
}

fn offset_for_drop_point(
    taskbar_hwnd: HWND,
    taskbar_rect: RECT,
    pt: POINT,
    drag_start_client_x: i32,
) -> i32 {
    let tray_left = tray_left_for_taskbar(taskbar_hwnd, taskbar_rect);
    let desired_left = pt.x - taskbar_rect.left - drag_start_client_x;
    let offset = tray_left - taskbar_rect.left - total_widget_width() - desired_left;
    clamp_offset_for_taskbar(taskbar_hwnd, taskbar_rect, offset)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn update_check_interval() -> Duration {
    Duration::from_secs(24 * 60 * 60)
}

fn auto_update_check_due(last_update_check_unix: Option<u64>) -> bool {
    let Some(last_update_check_unix) = last_update_check_unix else {
        return true;
    };

    now_unix_secs().saturating_sub(last_update_check_unix) >= update_check_interval().as_secs()
}

fn schedule_auto_update_check(hwnd: HWND) {
    let delay_ms = {
        let state = lock_state();
        let Some(s) = state.as_ref() else {
            return;
        };

        if auto_update_check_due(s.last_update_check_unix) {
            None
        } else {
            let elapsed = now_unix_secs().saturating_sub(s.last_update_check_unix.unwrap_or(0));
            let remaining_secs = update_check_interval().as_secs().saturating_sub(elapsed);
            Some((remaining_secs.saturating_mul(1000)).min(u32::MAX as u64) as u32)
        }
    };

    unsafe {
        let _ = KillTimer(hwnd, TIMER_UPDATE_CHECK);
        if let Some(delay_ms) = delay_ms {
            SetTimer(hwnd, TIMER_UPDATE_CHECK, delay_ms.max(1), None);
        }
    }
}

fn antigravity_status(error: crate::antigravity::QuotaError, chinese: bool) -> (&'static str, &'static str) {
    use crate::antigravity::QuotaError::*;
    match (error, chinese) {
        (MissingCli, true) => ("缺少 CLI", "请安装 Antigravity CLI 1.5.22 或更新版本。"),
        (MissingCli, false) => ("No CLI", "Install Antigravity CLI 1.5.22 or later."),
        (OldCli, true) => ("CLI 版本低", "请更新 Antigravity CLI 至 1.5.22 或更新版本。"),
        (OldCli, false) => ("Old CLI", "Update Antigravity CLI to 1.5.22 or later."),
        (NotSignedIn, true) => ("未登录", "请在 Antigravity CLI 中登录。"),
        (NotSignedIn, false) => ("Sign in", "Sign in through Antigravity CLI."),
        (Unavailable, true) => ("查询失败", "Antigravity 额度查询失败。"),
        (Unavailable, false) => ("Query failed", "Antigravity quota query failed."),
        (Invalid, true) => ("读取失败", "无法读取 Antigravity CLI 的额度。"),
        (Invalid, false) => ("Read error", "Could not read Antigravity CLI quota."),
        (NoGeminiQuota, true) => ("无额度", "CLI 未返回 Gemini 的 5 小时或每周额度。"),
        (NoGeminiQuota, false) => ("No quota", "The CLI returned no Gemini 5-hour or weekly quota."),
    }
}

fn antigravity_tooltip(state: &AppState, show_short: bool, show_weekly: bool) -> String {
    let chinese = state.language == LanguageId::SimplifiedChinese;
    let refresh = &state.antigravity_refresh;
    let status = match refresh.error {
        Some(error) => antigravity_status(error, chinese).1,
        None if refresh.in_flight && chinese => "正在刷新 Antigravity",
        None if refresh.in_flight => "Refreshing Antigravity",
        None if refresh.quota().is_none() && chinese => "右键刷新 Antigravity 额度",
        None if refresh.quota().is_none() => "Right-click to refresh Antigravity quota",
        None => "",
    };
    let summary = service_tooltip("Antigravity", &state.antigravity_session_text,
        &state.antigravity_weekly_text, show_short, show_weekly);
    let timestamp = refresh.last_success.as_ref().filter(|_| refresh.error.is_some())
        .and_then(|(time, _)| format_precise_reset_time(Some(*time)))
        .map(|time| format!("{}: {time}", if chinese { "额度更新" } else { "Quota updated" }));
    [status, timestamp.as_deref().unwrap_or(""), &summary]
        .into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}

fn refresh_antigravity_texts(state: &mut AppState) {
    let strings = state.language.strings();
    let chinese = state.language == LanguageId::SimplifiedChinese;
    let reset_time = state.display_mode.reset_time();
    let refresh = &state.antigravity_refresh;
    let now = SystemTime::now();
    let format = |section: &crate::models::UsageSection, kind| {
        if !section.present {
            return (100.0, "--".to_string());
        }
        if !section.is_current(now) {
            return (100.0, if chinese { "待更新" } else { "Waiting" }.to_string());
        }
        let line = poller::format_line(section, strings, chinese, reset_time, kind);
        let line = if refresh.error.is_some() { format!("~{line}") } else { line };
        (section.percentage, line)
    };
    if let Some(quota) = refresh.quota() {
        (state.antigravity_session_percent, state.antigravity_session_text) =
            format(&quota.session, poller::UsageWindowKind::Session);
        (state.antigravity_weekly_percent, state.antigravity_weekly_text) =
            format(&quota.weekly, poller::UsageWindowKind::Weekly);
    } else {
        let label = match refresh.error {
            Some(error) => antigravity_status(error, chinese).0,
            None if refresh.in_flight => "...",
            None if chinese => "待刷新",
            None => "Refresh",
        };
        state.antigravity_session_percent = 100.0;
        state.antigravity_weekly_percent = 100.0;
        state.antigravity_session_text = label.to_string();
        state.antigravity_weekly_text = label.to_string();
    }
}

fn refresh_antigravity(hwnd: HWND) {
    let start = {
        let mut lock = lock_state();
        lock.as_mut().is_some_and(|state| {
            if !state.show_antigravity || !state.antigravity_refresh.begin(SystemTime::now()) {
                return false;
            }
            refresh_antigravity_texts(state);
            true
        })
    };
    if !start {
        return;
    }
    render_layered();
    sync_tray_icons(hwnd);
    let target = SendHwnd::from_hwnd(hwnd);
    std::thread::spawn(move || {
        let result = crate::antigravity::query();
        if let Err(error) = &result {
            diagnose::log(format!("Antigravity CLI query: {error:?}"));
        }
        let alerts = {
            let mut lock = lock_state();
            let mut alerts = Vec::new();
            if let Some(state) = lock.as_mut() {
                state.antigravity_refresh.finish(result, SystemTime::now());
                append_antigravity_alerts(state, &mut alerts);
                refresh_antigravity_texts(state);
            }
            alerts
        };
        let hwnd = target.to_hwnd();
        for alert in &alerts {
            tray_icon::notify_balloon(hwnd, alert.kind, &alert.title, &alert.message);
        }
        if !alerts.is_empty() {
            save_state_settings();
        }
        unsafe { let _ = PostMessageW(hwnd, WM_APP_USAGE_UPDATED, WPARAM(0), LPARAM(0)); }
    });
}

fn append_antigravity_alerts(state: &mut AppState, alerts: &mut Vec<QuotaAlert>) {
    if !state.show_antigravity || state.alert_threshold_percent == 0
        || state.antigravity_refresh.error.is_some()
    {
        return;
    }
    if let Some(quota) = state.antigravity_refresh.quota() {
        let strings = state.language.strings();
        append_provider_alerts(
            alerts, &mut state.notified_quota_windows, state.alert_threshold_percent,
            state.language, tray_icon::TrayIconKind::Antigravity, "antigravity",
            strings.antigravity_model, quota, strings,
        );
    }
}

fn schedule_antigravity_refresh(hwnd: HWND) {
    let interval = lock_state().as_ref()
        .filter(|state| state.show_antigravity && state.antigravity_auto_refresh)
        .map(|state| state.poll_interval_ms);
    unsafe {
        let _ = KillTimer(hwnd, TIMER_ANTIGRAVITY);
        if let Some(interval) = interval {
            SetTimer(hwnd, TIMER_ANTIGRAVITY, interval, None);
        }
    }
}

fn refresh_usage_texts(state: &mut AppState) {
    refresh_antigravity_texts(state);
    if !state.last_poll_ok {
        return;
    }

    let strings = state.language.strings();
    let chinese = state.language == LanguageId::SimplifiedChinese;
    let show_reset_time = state.display_mode.reset_time();
    let Some(data) = state.data.as_ref() else {
        return;
    };

    let format = |section: &crate::models::UsageSection, kind| {
        if section.present {
            (section.percentage, poller::format_line(section, strings, chinese, show_reset_time, kind))
        } else {
            (100.0, "--".to_string())
        }
    };
    if let Some(claude_code) = data.claude_code.as_ref() {
        (state.session_percent, state.session_text) =
            format(&claude_code.session, poller::UsageWindowKind::Session);
        (state.weekly_percent, state.weekly_text) =
            format(&claude_code.weekly, poller::UsageWindowKind::Weekly);
    } else if state.show_claude_code {
        (state.session_percent, state.session_text) = (100.0, "!".to_string());
        (state.weekly_percent, state.weekly_text) = (100.0, "!".to_string());
    }

    if let Some(codex) = data.codex.as_ref() {
        (state.codex_session_percent, state.codex_session_text) =
            format(&codex.session, poller::UsageWindowKind::Session);
        (state.codex_weekly_percent, state.codex_weekly_text) =
            format(&codex.weekly, poller::UsageWindowKind::Weekly);
    } else if state.show_codex {
        (state.codex_session_percent, state.codex_session_text) = (100.0, "!".to_string());
        (state.codex_weekly_percent, state.codex_weekly_text) = (100.0, "!".to_string());
    }

}

fn set_window_title(hwnd: HWND, strings: Strings) {
    unsafe {
        let title = native_interop::wide_str(strings.window_title);
        let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(title.as_ptr()));
    }
}

fn show_info_message(hwnd: HWND, title: &str, message: &str) {
    unsafe {
        let title_wide = native_interop::wide_str(title);
        let message_wide = native_interop::wide_str(message);
        let _ = MessageBoxW(
            hwnd,
            PCWSTR::from_raw(message_wide.as_ptr()),
            PCWSTR::from_raw(title_wide.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

fn show_error_message(hwnd: HWND, title: &str, message: &str) {
    unsafe {
        let title_wide = native_interop::wide_str(title);
        let message_wide = native_interop::wide_str(message);
        let _ = MessageBoxW(
            hwnd,
            PCWSTR::from_raw(message_wide.as_ptr()),
            PCWSTR::from_raw(title_wide.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn show_update_prompt(hwnd: HWND, strings: Strings, release: &ReleaseDescriptor) -> bool {
    let message = strings
        .update_prompt_now
        .replace("{version}", &release.latest_version);

    unsafe {
        let title_wide = native_interop::wide_str(strings.update_available);
        let message_wide = native_interop::wide_str(&message);
        MessageBoxW(
            hwnd,
            PCWSTR::from_raw(message_wide.as_ptr()),
            PCWSTR::from_raw(title_wide.as_ptr()),
            MB_YESNO | MB_ICONQUESTION,
        ) == IDYES
    }
}

fn begin_banked_reset(hwnd: HWND) {
    let chinese = {
        let mut state = lock_state();
        let Some(s) = state.as_mut().filter(|s| s.can_redeem_codex_reset()) else {
            return;
        };
        s.reset_in_progress = true;
        s.language == LanguageId::SimplifiedChinese
    };
    let title = native_interop::wide_str("Codex");
    let message = native_interop::wide_str(if chinese {
        "Codex 每周额度已耗尽。使用一次储备重置？重置可能调整下一次额度刷新时间。"
    } else {
        "Your Codex weekly quota is exhausted. Use one banked reset? This may change the next reset time."
    });
    let confirmed = unsafe {
        MessageBoxW(
            hwnd, PCWSTR::from_raw(message.as_ptr()), PCWSTR::from_raw(title.as_ptr()),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
        ) == IDYES
    };
    if !confirmed {
        if let Some(s) = lock_state().as_mut() {
            s.reset_in_progress = false;
        }
        return;
    }
    let hwnd = SendHwnd::from_hwnd(hwnd);
    std::thread::spawn(move || {
        use crate::codex_reset::Outcome;
        let code = match crate::codex_reset::redeem_one() {
            Outcome::Reset => 0,
            Outcome::NoCredit => 1,
            Outcome::NotExhausted => 2,
            Outcome::Unavailable => 3,
            Outcome::Unknown => 4,
        };
        unsafe {
            let _ = PostMessageW(hwnd.to_hwnd(), WM_APP_BANKED_RESET_COMPLETE, WPARAM(code), LPARAM(0));
        }
    });
}

fn finish_banked_reset(hwnd: HWND, code: usize) {
    let chinese = lock_state().as_ref().is_some_and(|s| s.language == LanguageId::SimplifiedChinese);
    let text = match (code, chinese) {
        (0, true) => "已使用一次储备重置，正在刷新 Codex 额度。",
        (0, false) => "One banked reset was used. Refreshing Codex quota.",
        (1, true) => "此账号没有可用的储备重置。",
        (1, false) => "This account has no banked resets available.",
        (2, true) => "Codex 当前每周额度尚未耗尽。",
        (2, false) => "The current Codex weekly quota is not exhausted.",
        (3, true) => "无法通过 Codex CLI 查询储备重置。请在 Codex 的用量设置中查看。",
        (3, false) => "Could not check banked resets through Codex CLI. Check Codex Usage settings.",
        (_, true) => "本次兑换结果未知。请先在 Codex 用量设置中查看重置记录，再决定是否重试。",
        (_, false) => "The reset result is unknown. Check Codex reset history before trying again.",
    };
    if code == 0 || code == 4 {
        let sh = SendHwnd::from_hwnd(hwnd);
        std::thread::spawn(move || do_poll(sh));
    }
    show_info_message(hwnd, "Codex", text);
    if let Some(s) = lock_state().as_mut() {
        s.reset_in_progress = false;
    }
}

fn apply_language_to_state(state: &mut AppState, language_override: Option<LanguageId>) {
    state.language_override = language_override;
    state.language = localization::resolve_language(language_override);
    set_window_title(state.hwnd.to_hwnd(), state.language.strings());
    refresh_usage_texts(state);
}

fn update_language_change() -> bool {
    let mut state = lock_state();
    let Some(app_state) = state.as_mut() else {
        return false;
    };

    if app_state.language_override.is_some() {
        return false;
    }

    let new_language = localization::detect_system_language();
    if new_language == app_state.language {
        return false;
    }

    apply_language_to_state(app_state, None);
    true
}

fn version_action_label(
    strings: Strings,
    language: LanguageId,
    install_channel: InstallChannel,
    status: &UpdateStatus,
) -> String {
    let current = env!("CARGO_PKG_VERSION");
    match status {
        UpdateStatus::Idle => format!("v{current} - {}", strings.check_for_updates),
        UpdateStatus::Checking => format!("v{current} - {}", strings.checking_for_updates),
        UpdateStatus::Applying => format!("v{current} - {}", strings.applying_update),
        UpdateStatus::UpToDate => format!("v{current} - {}", strings.up_to_date_short),
        UpdateStatus::Available(release) => match install_channel {
            InstallChannel::Portable => {
                format!(
                    "v{current} - {} v{}",
                    strings.update_to, release.latest_version
                )
            }
            InstallChannel::Winget => format!(
                "v{current} - {} v{}",
                localization::update_via_winget(language),
                release.latest_version
            ),
        },
    }
}

fn begin_update_check(hwnd: HWND, interactive: bool) {
    let send_hwnd = SendHwnd::from_hwnd(hwnd);
    let (strings, install_channel) = {
        let mut state = lock_state();
        let Some(app_state) = state.as_mut() else {
            return;
        };

        if matches!(
            app_state.update_status,
            UpdateStatus::Checking | UpdateStatus::Applying
        ) {
            if interactive {
                show_info_message(
                    hwnd,
                    app_state.language.strings().updates,
                    app_state.language.strings().update_in_progress,
                );
            }
            return;
        }

        app_state.update_status = UpdateStatus::Checking;
        (app_state.language.strings(), app_state.install_channel)
    };

    std::thread::spawn(move || {
        let hwnd = send_hwnd.to_hwnd();
        let checked_at = now_unix_secs();
        match updater::check_for_updates() {
            Ok(UpdateCheckResult::UpToDate) => {
                {
                    let mut state = lock_state();
                    if let Some(s) = state.as_mut() {
                        s.update_status = UpdateStatus::UpToDate;
                        s.last_update_check_unix = Some(checked_at);
                    }
                }
                save_state_settings();
                if interactive {
                    show_info_message(hwnd, strings.updates, strings.up_to_date);
                }
                unsafe {
                    let _ = PostMessageW(hwnd, WM_APP_UPDATE_CHECK_COMPLETE, WPARAM(0), LPARAM(0));
                }
            }
            Ok(UpdateCheckResult::Available(release)) => {
                {
                    let mut state = lock_state();
                    if let Some(s) = state.as_mut() {
                        s.update_status = UpdateStatus::Available(release.clone());
                        s.last_update_check_unix = Some(checked_at);
                    }
                }
                save_state_settings();
                if interactive && show_update_prompt(hwnd, strings, &release) {
                    match install_channel {
                        InstallChannel::Portable => begin_update_apply(hwnd, release),
                        InstallChannel::Winget => begin_winget_update(hwnd),
                    }
                }
                unsafe {
                    let _ = PostMessageW(hwnd, WM_APP_UPDATE_CHECK_COMPLETE, WPARAM(0), LPARAM(0));
                }
            }
            Err(error) => {
                {
                    let mut state = lock_state();
                    if let Some(s) = state.as_mut() {
                        s.update_status = UpdateStatus::Idle;
                        s.last_update_check_unix = Some(checked_at);
                    }
                }
                save_state_settings();
                if interactive {
                    let message = format!("{}.\n\n{}", strings.update_failed, error);
                    show_error_message(hwnd, strings.updates, &message);
                }
                unsafe {
                    let _ = PostMessageW(hwnd, WM_APP_UPDATE_CHECK_COMPLETE, WPARAM(0), LPARAM(0));
                }
            }
        }
    });
}

fn begin_update_apply(hwnd: HWND, release: ReleaseDescriptor) {
    let send_hwnd = SendHwnd::from_hwnd(hwnd);
    let strings = {
        let mut state = lock_state();
        let Some(app_state) = state.as_mut() else {
            return;
        };

        if matches!(
            app_state.update_status,
            UpdateStatus::Checking | UpdateStatus::Applying
        ) {
            show_info_message(
                hwnd,
                app_state.language.strings().updates,
                app_state.language.strings().update_in_progress,
            );
            return;
        }

        app_state.update_status = UpdateStatus::Applying;
        app_state.language.strings()
    };

    std::thread::spawn(move || {
        let hwnd = send_hwnd.to_hwnd();
        match updater::begin_self_update(&release) {
            Ok(()) => unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            Err(error) => {
                {
                    let mut state = lock_state();
                    if let Some(s) = state.as_mut() {
                        s.update_status = UpdateStatus::Available(release);
                    }
                }
                let message = format!("{}.\n\n{}", strings.update_failed, error);
                show_error_message(hwnd, strings.updates, &message);
                unsafe {
                    let _ = PostMessageW(hwnd, WM_APP_UPDATE_CHECK_COMPLETE, WPARAM(0), LPARAM(0));
                }
            }
        }
    });
}

fn begin_winget_update(hwnd: HWND) {
    let strings = {
        let state = lock_state();
        state.as_ref().map(|s| s.language.strings())
    }
    .unwrap_or(LanguageId::English.strings());

    match updater::begin_winget_update() {
        Ok(()) => unsafe {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        Err(error) => {
            let message = format!("{}.\n\n{}", strings.update_failed, error);
            show_error_message(hwnd, strings.updates, &message);
        }
    }
}

const STARTUP_REGISTRY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_REGISTRY_KEY: &str = "CodexUsage";
const LEGACY_STARTUP_REGISTRY_KEY: &str = "ClaudeCodeUsageMonitor";

/// Returns true only if the startup registry value points to this executable.
fn is_startup_enabled() -> bool {
    let Some(reg_value) = read_startup_value(STARTUP_REGISTRY_KEY) else {
        return false;
    };
    let Some(current_exe) = current_exe_path_string() else {
        return false;
    };
    reg_value.eq_ignore_ascii_case(&current_exe)
}

fn current_exe_path_string() -> Option<String> {
    unsafe {
        let mut exe_buf = [0u16; 260];
        let len = GetModuleFileNameW(None, &mut exe_buf) as usize;
        (len > 0).then(|| String::from_utf16_lossy(&exe_buf[..len]))
    }
}

fn read_startup_value(key: &str) -> Option<String> {
    unsafe {
        let path = native_interop::wide_str(STARTUP_REGISTRY_PATH);
        let key_name = native_interop::wide_str(key);

        let mut hkey = HKEY::default();
        let result = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(path.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        );
        if result.is_err() {
            return None;
        }

        // Query the size of the value
        let mut data_size: u32 = 0;
        let result = RegQueryValueExW(
            hkey,
            PCWSTR::from_raw(key_name.as_ptr()),
            None,
            None,
            None,
            Some(&mut data_size),
        );
        if result.is_err() || data_size == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }

        // Read the value
        let mut buf = vec![0u8; data_size as usize];
        let result = RegQueryValueExW(
            hkey,
            PCWSTR::from_raw(key_name.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut data_size),
        );
        let _ = RegCloseKey(hkey);
        if result.is_err() {
            return None;
        }

        // Convert the registry value (UTF-16) to a string
        let wide_slice =
            std::slice::from_raw_parts(buf.as_ptr() as *const u16, data_size as usize / 2);
        Some(
            String::from_utf16_lossy(wide_slice)
                .trim_end_matches('\0')
                .to_string(),
        )
    }
}

fn delete_startup_value(key: &str) {
    unsafe {
        let path = native_interop::wide_str(STARTUP_REGISTRY_PATH);
        let key_name = native_interop::wide_str(key);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(path.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR::from_raw(key_name.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
}

fn migrate_legacy_startup_entry() {
    let legacy_exists = read_startup_value(LEGACY_STARTUP_REGISTRY_KEY).is_some();
    let current_exists = read_startup_value(STARTUP_REGISTRY_KEY).is_some();
    if !legacy_exists {
        return;
    }

    if should_write_migrated_startup(legacy_exists, current_exists) {
        set_startup_enabled(true);
    }

    if read_startup_value(STARTUP_REGISTRY_KEY).is_some() {
        delete_startup_value(LEGACY_STARTUP_REGISTRY_KEY);
        diagnose::log("migrated legacy startup registry entry to CodexUsage");
    }
}

fn should_write_migrated_startup(legacy_exists: bool, current_exists: bool) -> bool {
    legacy_exists && !current_exists
}

fn set_startup_enabled(enable: bool) {
    unsafe {
        let path = native_interop::wide_str(STARTUP_REGISTRY_PATH);

        let mut hkey = HKEY::default();
        let result = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(path.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if result.is_err() {
            return;
        }

        let key_name = native_interop::wide_str(STARTUP_REGISTRY_KEY);

        if enable {
            let mut exe_buf = [0u16; 260];
            let len = GetModuleFileNameW(None, &mut exe_buf) as usize;
            if len > 0 {
                // Write the wide string including null terminator
                let byte_len = ((len + 1) * 2) as u32;
                let _ = RegSetValueExW(
                    hkey,
                    PCWSTR::from_raw(key_name.as_ptr()),
                    0,
                    REG_SZ,
                    Some(std::slice::from_raw_parts(
                        exe_buf.as_ptr() as *const u8,
                        byte_len as usize,
                    )),
                );
            }
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR::from_raw(key_name.as_ptr()));
            let legacy_key_name = native_interop::wide_str(LEGACY_STARTUP_REGISTRY_KEY);
            let _ = RegDeleteValueW(hkey, PCWSTR::from_raw(legacy_key_name.as_ptr()));
        }

        let _ = RegCloseKey(hkey);
    }
}

// Dimensions matching the C# version
const SEGMENT_W: i32 = 10;
const SEGMENT_H: i32 = 13;
const STRETCHED_SEGMENT_H: i32 = 23;
const SEGMENT_GAP: i32 = 1;
const SEGMENT_COUNT: i32 = 10;
const CORNER_RADIUS: i32 = 2;

const LEFT_DIVIDER_W: i32 = 3;
const DIVIDER_RIGHT_MARGIN: i32 = 10;
const LABEL_WIDTH: i32 = 18;
const LABEL_RIGHT_MARGIN: i32 = 10;
const BAR_RIGHT_MARGIN: i32 = 4;
const TEXT_WIDTH: i32 = 62;
const SIMPLIFIED_CHINESE_LABEL_WIDTH: i32 = 20;
const SIMPLIFIED_CHINESE_TEXT_WIDTH: i32 = 126;
const MODEL_RIGHT_MARGIN: i32 = 3;
const RIGHT_MARGIN: i32 = 1;
const WIDGET_HEIGHT: i32 = 46;

fn is_drag_handle_point(client_x: i32, client_y: i32) -> bool {
    let divider_h = sc(25);
    let divider_top = (sc(WIDGET_HEIGHT) - divider_h) / 2;
    client_x >= 0
        && client_x < sc(LEFT_DIVIDER_W)
        && client_y >= divider_top
        && client_y < divider_top + divider_h
}

fn cursor_is_on_drag_handle(hwnd: HWND) -> bool {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() || !ScreenToClient(hwnd, &mut pt).as_bool() {
            return false;
        }
        is_drag_handle_point(pt.x, pt.y)
    }
}

fn active_model_count(show_claude_code: bool, show_codex: bool, show_antigravity: bool) -> i32 {
    (show_claude_code as i32 + show_codex as i32 + show_antigravity as i32).max(1)
}

fn row_bar_segment_count(active_models: i32) -> i32 {
    match active_models {
        1 => SEGMENT_COUNT,
        2 => 5,
        _ => 4,
    }
}

fn usage_layout_widths(language: LanguageId, display_mode: DisplayMode) -> (i32, i32) {
    if language == LanguageId::SimplifiedChinese {
        (
            SIMPLIFIED_CHINESE_LABEL_WIDTH,
            SIMPLIFIED_CHINESE_TEXT_WIDTH,
        )
    } else {
        (
            LABEL_WIDTH,
            if display_mode.reset_time() { 104 } else { TEXT_WIDTH },
        )
    }
}

fn usage_percent_for_display(used_percentage: f64) -> f64 {
    poller::remaining_percentage(used_percentage)
}

fn total_widget_width_for(
    active_models: i32,
    language: LanguageId,
    display_mode: DisplayMode,
) -> i32 {
    let bar_segments = row_bar_segment_count(active_models);
    let (label_width, text_width) = usage_layout_widths(language, display_mode);
    let model_width = (sc(SEGMENT_W) + sc(SEGMENT_GAP)) * bar_segments - sc(SEGMENT_GAP)
        + sc(BAR_RIGHT_MARGIN)
        + sc(text_width);

    sc(LEFT_DIVIDER_W)
        + sc(DIVIDER_RIGHT_MARGIN)
        + sc(label_width)
        + sc(LABEL_RIGHT_MARGIN)
        + model_width * active_models
        + sc(MODEL_RIGHT_MARGIN) * (active_models - 1)
        + sc(RIGHT_MARGIN)
}

fn total_widget_width_for_state(state: &AppState) -> i32 {
    total_widget_width_for(
        active_model_count(
            state.show_claude_code,
            state.show_codex,
            state.show_antigravity,
        ),
        state.language,
        state.display_mode,
    )
}

fn total_widget_width() -> i32 {
    let (active_models, language, display_mode) = {
        let state = lock_state();
        state
            .as_ref()
            .map(|s| {
                (
                    active_model_count(s.show_claude_code, s.show_codex, s.show_antigravity),
                    s.language,
                    s.display_mode,
                )
            })
            .unwrap_or((1, LanguageId::English, DisplayMode::default()))
    };
    total_widget_width_for(active_models, language, display_mode)
}

fn claude_accent_color() -> Color {
    Color::from_hex("#D97757")
}

fn codex_accent_color(is_dark: bool, color: AccentColor) -> Color {
    match color {
        AccentColor::Orange => claude_accent_color(),
        AccentColor::Blue => Color::from_hex("#4285F4"),
        AccentColor::Green => Color::from_hex("#467A63"),
        AccentColor::Theme if is_dark => Color::from_hex("#F5F5F5"),
        AccentColor::Theme => Color::from_hex("#1F1F1F"),
    }
}

fn antigravity_bar_color(color: AntigravityColor) -> Color {
    match color {
        AntigravityColor::Violet => Color::from_hex("#8B6BE8"),
        AntigravityColor::Blue => Color::from_hex("#93A9D1"),
        AntigravityColor::Rainbow => Color::from_hex("#4285F4"),
    }
}

fn claude_usage_text_color(is_dark: bool) -> Color {
    if is_dark {
        Color::from_hex("#F09A7A")
    } else {
        Color::from_hex("#A94F32")
    }
}

fn codex_usage_text_color(is_dark: bool, color: AccentColor) -> Color {
    match color {
        AccentColor::Orange => claude_usage_text_color(is_dark),
        AccentColor::Blue if is_dark => Color::from_hex("#8AB4F8"),
        AccentColor::Blue => Color::from_hex("#1967D2"),
        AccentColor::Green if is_dark => Color::from_hex("#A0C2B4"),
        AccentColor::Green => codex_accent_color(is_dark, color),
        AccentColor::Theme => codex_accent_color(is_dark, color),
    }
}

fn antigravity_usage_text_color(is_dark: bool) -> Color {
    if is_dark {
        Color::from_hex("#93A9D1")
    } else {
        Color::from_hex("#465A80")
    }
}

pub fn run() {
    // Enable Per-Monitor DPI Awareness V2 for crisp rendering at any scale factor
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CURRENT_DPI.store(GetDpiForSystem(), Ordering::Relaxed);
    }
    diagnose::log("window::run started");

    // Single-instance guard: silently exit if another instance is running.
    // Exception: when relaunched after an explorer restart (ENV_RELAUNCH set),
    // wait for the previous instance to release the mutex, then take over.
    let is_relaunch = std::env::var(ENV_RELAUNCH).is_ok();
    let mutex_name = native_interop::wide_str("Global\\CodexUsage");
    let _mutex = unsafe {
        let handle = CreateMutexW(None, true, PCWSTR::from_raw(mutex_name.as_ptr()));
        match handle {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    if is_relaunch {
                        diagnose::log("relaunch: waiting for previous instance to exit");
                        let wait_result = WaitForSingleObject(h, 10_000);
                        if wait_result != WAIT_OBJECT_0 && wait_result != WAIT_ABANDONED {
                            diagnose::log(format!(
                                "startup aborted: previous instance did not exit cleanly ({wait_result:?})"
                            ));
                            return;
                        }
                    } else {
                        diagnose::log("startup aborted: another instance is already running");
                        return;
                    }
                }
                h
            }
            Err(error) => {
                diagnose::log_error(
                    "startup aborted: unable to create single-instance mutex",
                    error,
                );
                return;
            }
        }
    };

    migrate_legacy_startup_entry();

    let class_name = native_interop::wide_str("CodexUsage");

    unsafe {
        let com_initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let hinstance = GetModuleHandleW(PCWSTR::null()).unwrap();
        let (large_icon, small_icon) = load_embedded_app_icons();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(hinstance.0),
            hIcon: large_icon,
            hIconSm: small_icon,
            hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
            ..Default::default()
        };

        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            diagnose::log("RegisterClassExW returned 0");
        }

        let claude_code_available = poller::claude_code_credentials_available();
        let settings = load_settings(claude_code_available);
        let language_override = settings.language.as_deref().and_then(LanguageId::from_code);
        let language = localization::resolve_language(language_override);
        let install_channel = updater::current_install_channel();

        // Create as layered popup (will be reparented into taskbar)
        let title = native_interop::wide_str(language.strings().window_title);
        let initial_model_count = active_model_count(
            settings.show_claude_code,
            settings.show_codex,
            settings.show_antigravity,
        );
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            total_widget_width_for(initial_model_count, language, settings.display_mode),
            sc(WIDGET_HEIGHT),
            HWND::default(),
            HMENU::default(),
            hinstance,
            None,
        )
        .unwrap();

        if !large_icon.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(large_icon.0 as isize),
            );
        }
        if !small_icon.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(small_icon.0 as isize),
            );
        }

        diagnose::log(format!("main window created hwnd={:?}", hwnd));

        let is_dark = theme::is_dark_mode();
        let mut embedded = false;

        {
            let widget = SendHwnd::from_hwnd(hwnd);
            let mut state = lock_state();
            *state = Some(AppState {
                hwnd: widget,
                taskbar_hwnd: None,
                tray_notify_hwnd: None,
                clock_refresh: spawn_clock_worker(move || refresh_clock_positions(widget)),
                clock_positions: Vec::new(),
                win_event_hook: None,
                is_dark,
                embedded: false,
                language_override,
                language,
                display_mode: settings.display_mode,
                stretch_single_row: settings.stretch_single_row,
                accent_color: settings.accent_color,
                antigravity_color: settings.antigravity_color,
                reset_in_progress: false,
                install_channel,
                session_percent: 100.0,
                session_text: "--".to_string(),
                weekly_percent: 100.0,
                weekly_text: "--".to_string(),
                codex_session_percent: 100.0,
                codex_session_text: "--".to_string(),
                codex_weekly_percent: 100.0,
                codex_weekly_text: "--".to_string(),
                antigravity_session_percent: 100.0,
                antigravity_session_text: "--".to_string(),
                antigravity_weekly_percent: 100.0,
                antigravity_weekly_text: "--".to_string(),
                claude_code_available,
                show_claude_code: settings.show_claude_code,
                show_codex: settings.show_codex,
                show_antigravity: settings.show_antigravity,
                antigravity_auto_refresh: settings.antigravity_auto_refresh,
                antigravity_refresh_on_reset: settings.antigravity_refresh_on_reset,
                antigravity_refresh: crate::antigravity::RefreshState::default(),
                show_session_window: settings.show_session_window,
                show_codex_session: settings.show_codex_session.unwrap_or(settings.show_session_window),
                show_antigravity_session: settings.show_antigravity_session.unwrap_or(settings.show_session_window),
                show_weekly_window: settings.show_weekly_window,
                alert_threshold_percent: settings.alert_threshold_percent,
                notified_quota_windows: settings.notified_quota_windows.into_iter().collect(),
                data: None,
                poll_interval_ms: settings.poll_interval_ms,
                retry_count: 0,
                force_notify_auth_error: false,
                auth_error_paused_polling: false,
                auth_watch_mode: poller::CredentialWatchMode::ActiveSource,
                auth_watch_snapshot: Vec::new(),
                last_poll_ok: false,
                update_status: UpdateStatus::Idle,
                last_update_check_unix: settings.last_update_check_unix,
                taskbar_index: settings.taskbar_index,
                taskbar_device: settings.taskbar_device.clone(),
                tray_offset: settings.tray_offset,
                dragging: false,
                drag_start_mouse_x: 0,
                drag_start_client_x: 0,
                drag_start_offset: 0,
                widget_visible: settings.widget_visible,
            });
        }

        // Try to embed in taskbar
        if attach_to_taskbar(hwnd, settings.taskbar_index, settings.taskbar_device.as_deref()) {
            embedded = true;
        }

        // If not embedded, fall back to topmost popup with SetLayeredWindowAttributes
        if !embedded {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }

        if let Some(state) = lock_state().as_mut() {
            refresh_antigravity_texts(state);
        }

        // Register system tray icon(s)
        sync_tray_icons(hwnd);

        // Position and show (only if widget_visible preference is true)
        position_at_taskbar();
        if settings.widget_visible {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        diagnose::log("window shown");

        // Initial render via UpdateLayeredWindow (for embedded) or InvalidateRect (fallback)
        render_layered();

        // Poll timer: 15 minutes
        let initial_poll_ms = {
            let state = lock_state();
            state
                .as_ref()
                .map(|s| s.poll_interval_ms)
                .unwrap_or(POLL_15_MIN)
        };
        SetTimer(hwnd, TIMER_POLL, initial_poll_ms, None);
        schedule_antigravity_refresh(hwnd);
        if settings.show_antigravity
            && (settings.antigravity_auto_refresh || settings.antigravity_refresh_on_reset)
        {
            refresh_antigravity(hwnd);
        }

        // Watch for explorer.exe restarts so we can re-embed and re-add the tray
        // icon (the shell discards tray registrations when it restarts). This
        // runs on a dedicated thread, NOT a window timer: once explorer destroys
        // the taskbar, our embedded child window stops receiving all messages
        // (WM_TIMER included), so a timer would never fire again.
        spawn_taskbar_watchdog();

        // Initial poll
        let send_hwnd = SendHwnd::from_hwnd(hwnd);
        std::thread::spawn(move || {
            diagnose::log("initial poll thread started");
            do_poll(send_hwnd);
        });

        schedule_auto_update_check(hwnd);
        let should_check_updates = {
            let state = lock_state();
            state
                .as_ref()
                .map(|s| auto_update_check_due(s.last_update_check_unix))
                .unwrap_or(false)
        };
        if should_check_updates {
            begin_update_check(hwnd, false);
        }

        // Initial theme check
        check_theme_change();

        // Message loop
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if com_initialized {
            CoUninitialize();
        }
    }
}

/// Render widget content and push to the layered window via UpdateLayeredWindow.
/// Renders fully opaque with the actual taskbar background colour so that
/// ClearType sub-pixel font rendering can be used for crisp, OS-native text.
fn render_layered() {
    refresh_dpi();
    let (
        hwnd_val,
        is_dark,
        embedded,
        language,
        display_mode,
        stretch_single_row,
        accent_color,
        antigravity_color,
        strings,
        session_pct,
        session_text,
        weekly_pct,
        weekly_text,
        codex_session_pct,
        codex_session_text,
        codex_weekly_pct,
        codex_weekly_text,
        antigravity_session_pct,
        antigravity_session_text,
        antigravity_weekly_pct,
        antigravity_weekly_text,
        show_claude_code,
        show_codex,
        show_antigravity,
        usage_rows,
    ) = {
        let state = lock_state();
        match state.as_ref() {
            Some(s) => (
                s.hwnd,
                s.is_dark,
                s.embedded,
                s.language,
                s.display_mode,
                s.stretch_single_row,
                s.accent_color,
                s.antigravity_color,
                s.language.strings(),
                s.session_percent,
                s.session_text.clone(),
                s.weekly_percent,
                s.weekly_text.clone(),
                s.codex_session_percent,
                s.codex_session_text.clone(),
                s.codex_weekly_percent,
                s.codex_weekly_text.clone(),
                s.antigravity_session_percent,
                s.antigravity_session_text.clone(),
                s.antigravity_weekly_percent,
                s.antigravity_weekly_text.clone(),
                s.show_claude_code,
                s.show_codex,
                s.show_antigravity,
                s.usage_rows(),
            ),
            None => return,
        }
    };

    let hwnd = hwnd_val.to_hwnd();

    // For non-embedded fallback, just invalidate and let WM_PAINT handle it
    if !embedded {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    let width = total_widget_width();
    let height = sc(WIDGET_HEIGHT);

    let accent = claude_accent_color();
    let codex_accent = codex_accent_color(is_dark, accent_color);
    let antigravity_accent = antigravity_bar_color(antigravity_color);
    let track = if is_dark {
        Color::from_hex("#444444")
    } else {
        Color::from_hex("#AAAAAA")
    };
    let text_color = if is_dark {
        Color::from_hex("#888888")
    } else {
        Color::from_hex("#404040")
    };
    let bg_color = if is_dark {
        Color::from_hex("#1C1C1C")
    } else {
        Color::from_hex("#F3F3F3")
    };

    unsafe {
        let screen_dc = GetDC(hwnd);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0, // BI_RGB
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let mem_dc = CreateCompatibleDC(screen_dc);
        let dib =
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();

        if dib.is_invalid() || bits.is_null() {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(hwnd, screen_dc);
            return;
        }

        let old_bmp = SelectObject(mem_dc, dib);
        let pixel_count = (width * height) as usize;

        // Render once with the actual taskbar background colour.
        // Using an opaque background lets us use CLEARTYPE_QUALITY for
        // sub-pixel font rendering that matches the rest of the OS.
        paint_content(
            mem_dc,
            width,
            height,
            is_dark,
            &bg_color,
            &text_color,
            &accent,
            &track,
            language,
            display_mode,
            stretch_single_row,
            accent_color,
            strings,
            session_pct,
            &session_text,
            weekly_pct,
            &weekly_text,
            codex_session_pct,
            &codex_session_text,
            codex_weekly_pct,
            &codex_weekly_text,
            antigravity_session_pct,
            &antigravity_session_text,
            antigravity_weekly_pct,
            &antigravity_weekly_text,
            show_claude_code,
            show_codex,
            show_antigravity,
            usage_rows,
            &codex_accent,
            &antigravity_accent,
            antigravity_color,
        );

        // Background pixels → alpha 1 (nearly invisible but still hittable for right-click).
        // Content pixels → fully opaque (preserves ClearType sub-pixel rendering).
        let bg_bgr = bg_color.to_colorref();
        let pixel_data = std::slice::from_raw_parts_mut(bits as *mut u32, pixel_count);
        for px in pixel_data.iter_mut() {
            let rgb = *px & 0x00FFFFFF;
            if rgb == bg_bgr {
                *px = 0x01000000;
            } else {
                *px = rgb | 0xFF000000;
            }
        }

        // Push to window via UpdateLayeredWindow
        let pt_src = POINT { x: 0, y: 0 };
        let sz = SIZE {
            cx: width,
            cy: height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: 0, // AC_SRC_OVER
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1, // AC_SRC_ALPHA
        };

        let _ = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            None,
            Some(&sz),
            mem_dc,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        // Cleanup
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(hwnd, screen_dc);
    }
}

/// Paint all widget content onto a DC with a given background color.
fn paint_content(
    hdc: HDC,
    width: i32,
    height: i32,
    is_dark: bool,
    bg: &Color,
    text_color: &Color,
    accent: &Color,
    track: &Color,
    language: LanguageId,
    display_mode: DisplayMode,
    stretch_single_row: bool,
    accent_color: AccentColor,
    strings: Strings,
    session_pct: f64,
    session_text: &str,
    weekly_pct: f64,
    weekly_text: &str,
    codex_session_pct: f64,
    codex_session_text: &str,
    codex_weekly_pct: f64,
    codex_weekly_text: &str,
    antigravity_session_pct: f64,
    antigravity_session_text: &str,
    antigravity_weekly_pct: f64,
    antigravity_weekly_text: &str,
    show_claude_code: bool,
    show_codex: bool,
    show_antigravity: bool,
    usage_rows: [[bool; 3]; 2],
    codex_accent: &Color,
    antigravity_accent: &Color,
    antigravity_color: AntigravityColor,
) {
    unsafe {
        let session_pct = usage_percent_for_display(session_pct);
        let weekly_pct = usage_percent_for_display(weekly_pct);
        let codex_session_pct = usage_percent_for_display(codex_session_pct);
        let codex_weekly_pct = usage_percent_for_display(codex_weekly_pct);
        let antigravity_session_pct = usage_percent_for_display(antigravity_session_pct);
        let antigravity_weekly_pct = usage_percent_for_display(antigravity_weekly_pct);
        let (label_width, text_width) = usage_layout_widths(language, display_mode);

        let client_rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };

        let bg_brush = CreateSolidBrush(COLORREF(bg.to_colorref()));
        FillRect(hdc, &client_rect, bg_brush);
        let _ = DeleteObject(bg_brush);

        // Left divider
        let divider_h = sc(25);
        let divider_top = (height - divider_h) / 2;
        let divider_bottom = divider_top + divider_h;

        let (div_left, div_right) = if is_dark {
            ((80, 80, 80), (40, 40, 40))
        } else {
            ((160, 160, 160), (230, 230, 230))
        };

        let left_brush = CreateSolidBrush(COLORREF(native_interop::colorref(
            div_left.0, div_left.1, div_left.2,
        )));
        let left_rect = RECT {
            left: 0,
            top: divider_top,
            right: sc(2),
            bottom: divider_bottom,
        };
        FillRect(hdc, &left_rect, left_brush);
        let _ = DeleteObject(left_brush);

        let right_brush = CreateSolidBrush(COLORREF(native_interop::colorref(
            div_right.0,
            div_right.1,
            div_right.2,
        )));
        let right_rect = RECT {
            left: sc(2),
            top: divider_top,
            right: sc(3),
            bottom: divider_bottom,
        };
        FillRect(hdc, &right_rect, right_brush);
        let _ = DeleteObject(right_brush);

        let content_x = sc(LEFT_DIVIDER_W) + sc(DIVIDER_RIGHT_MARGIN);
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, COLORREF(text_color.to_colorref()));

        let font_name = native_interop::wide_str("Segoe UI");
        let font = CreateFontW(
            sc(-12),
            0,
            0,
            0,
            FW_MEDIUM.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_TT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR::from_raw(font_name.as_ptr()),
        );
        let old_font = SelectObject(hdc, font);

        let services = [
            (show_claude_code, [(session_pct, session_text), (weekly_pct, weekly_text)],
                *accent, claude_usage_text_color(is_dark), false),
            (show_codex, [(codex_session_pct, codex_session_text), (codex_weekly_pct, codex_weekly_text)],
                *codex_accent, codex_usage_text_color(is_dark, accent_color), false),
            (show_antigravity, [(antigravity_session_pct, antigravity_session_text),
                (antigravity_weekly_pct, antigravity_weekly_text)], *antigravity_accent,
                match antigravity_color {
                    AntigravityColor::Violet if is_dark => Color::from_hex("#B8A5FF"),
                    AntigravityColor::Violet => Color::from_hex("#5938A0"),
                    AntigravityColor::Blue => antigravity_usage_text_color(is_dark),
                    AntigravityColor::Rainbow => *text_color,
                }, antigravity_color == AntigravityColor::Rainbow),
        ];
        let active_models = active_model_count(show_claude_code, show_codex, show_antigravity);
        let visible_periods: [[bool; 2]; 3] =
            std::array::from_fn(|i| [usage_rows[0][i], usage_rows[1][i]]);
        let shared_periods = shared_period_labels(services.map(|service| service.0), visible_periods);
        let labels = [strings.session_window, strings.weekly_window];
        if let Some(periods) = shared_periods {
            for row in 0..2 {
                if periods[row] {
                    let (y, bar_height) = quota_row_rect(height, periods, row, stretch_single_row);
                    draw_quota_period(hdc, content_x, y, sc(label_width), bar_height, labels[row], text_color);
                }
            }
        }
        let segment_count = row_bar_segment_count(active_models);
        let gap = sc(MODEL_RIGHT_MARGIN);
        let shared_label_width = shared_periods.map_or(0, |_| sc(label_width) + sc(LABEL_RIGHT_MARGIN));
        let local_label_width = if shared_periods.is_none() {
            sc(if language == LanguageId::Korean { 29 } else { label_width }) + sc(3)
        } else {
            0
        };
        let bar_width = (sc(SEGMENT_W) + sc(SEGMENT_GAP)) * segment_count - sc(SEGMENT_GAP);
        let available = width - sc(RIGHT_MARGIN) - content_x - shared_label_width
            - gap * (active_models - 1);
        let mut model_x = content_x + shared_label_width;
        let mut columns_left = active_models;
        let mut pixels_left = available;
        for (i, (enabled, quotas, accent, value_color, rainbow)) in services.into_iter().enumerate() {
            if !enabled {
                continue;
            }
            let column_width = pixels_left / columns_left;
            let value_width = if shared_periods.is_some() {
                sc(text_width)
            } else {
                (column_width - local_label_width - bar_width - sc(BAR_RIGHT_MARGIN)).max(0)
            };
            let value_color = match i {
                0 if active_models == 1 => *text_color,
                1 if active_models == 1 && accent_color == AccentColor::Theme => *text_color,
                2 if active_models == 1 && antigravity_color == AntigravityColor::Blue => *text_color,
                _ => value_color,
            };
            for (row, (percent, text)) in quotas.into_iter().enumerate() {
                if !visible_periods[i][row] {
                    continue;
                }
                let (y, bar_height) = quota_row_rect(height, visible_periods[i], row, stretch_single_row);
                if local_label_width > 0 {
                    draw_quota_period(hdc, model_x, y, local_label_width - sc(3),
                        bar_height, labels[row], text_color);
                }
                draw_usage_bar(hdc, model_x + local_label_width, y, bar_height, segment_count,
                    percent, text, &accent, track, &value_color, value_width,
                    display_mode.segmented(), rainbow);
            }
            model_x += column_width + gap;
            pixels_left -= column_width;
            columns_left -= 1;
        }

        SelectObject(hdc, old_font);
        let _ = DeleteObject(font);
    }
}

fn poll_error_display_label(error: poller::PollError, language: LanguageId) -> &'static str {
    match error {
        poller::PollError::AuthRequired
        | poller::PollError::NoCredentials
        | poller::PollError::TokenExpired => "!",
        poller::PollError::NetworkUnavailable => {
            if language == LanguageId::SimplifiedChinese {
                "网络"
            } else {
                "NET"
            }
        }
        poller::PollError::RateLimited => {
            if language == LanguageId::SimplifiedChinese {
                "限流"
            } else {
                "429"
            }
        }
        poller::PollError::ServerError => {
            if language == LanguageId::SimplifiedChinese {
                "服务"
            } else {
                "5XX"
            }
        }
        poller::PollError::RequestFailed => {
            if language == LanguageId::SimplifiedChinese {
                "错误"
            } else {
                "ERR"
            }
        }
    }
}

fn do_poll(send_hwnd: SendHwnd) {
    let hwnd = send_hwnd.to_hwnd();
    let (show_claude_code, show_codex) = {
        let state = lock_state();
        state
            .as_ref()
            .map(|s| (s.show_claude_code, s.show_codex))
            .unwrap_or((true, false))
    };

    match poller::poll(show_claude_code, show_codex) {
        Ok(data) => {
            let mut state = lock_state();
            let mut quota_alerts = Vec::new();
            if let Some(s) = state.as_mut() {
                // Stop fast-poll if reset data is now fresh
                if !poller::app_is_past_reset(&data) {
                    unsafe {
                        let _ = KillTimer(hwnd, TIMER_RESET_POLL);
                    }
                }

                quota_alerts = collect_low_quota_alerts(s, &data);
                s.data = Some(data);
                s.last_poll_ok = true;
                refresh_usage_texts(s);

                // Recovered from errors — restore normal poll interval
                if s.retry_count > 0 {
                    s.retry_count = 0;
                    let interval = s.poll_interval_ms;
                    unsafe {
                        SetTimer(hwnd, TIMER_POLL, interval, None);
                    }
                }
                s.force_notify_auth_error = false;
                s.auth_error_paused_polling = false;
                s.auth_watch_mode = poller::CredentialWatchMode::ActiveSource;
                s.auth_watch_snapshot.clear();
            }
            drop(state);

            for alert in &quota_alerts {
                tray_icon::notify_balloon(hwnd, alert.kind, &alert.title, &alert.message);
                diagnose::log(format!(
                    "low quota alert emitted title={} message={}",
                    alert.title, alert.message
                ));
            }
            if !quota_alerts.is_empty() {
                save_state_settings();
            }

            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_USAGE_UPDATED, WPARAM(0), LPARAM(0));
            }
        }
        Err(e) => {
            let auth_watch = match e {
                poller::PollError::AuthRequired | poller::PollError::TokenExpired => Some((
                    poller::CredentialWatchMode::ActiveSource,
                    poller::credential_watch_snapshot(poller::CredentialWatchMode::ActiveSource),
                )),
                poller::PollError::NoCredentials => Some((
                    poller::CredentialWatchMode::AllSources,
                    poller::credential_watch_snapshot(poller::CredentialWatchMode::AllSources),
                )),
                poller::PollError::NetworkUnavailable
                | poller::PollError::RateLimited
                | poller::PollError::ServerError
                | poller::PollError::RequestFailed => None,
            };
            // Distinguish auth-required errors from transient errors.
            let notify_auth_error = {
                let mut state = lock_state();
                let mut should_notify = false;
                if let Some(s) = state.as_mut() {
                    s.last_poll_ok = false;
                    s.session_percent = 100.0;
                    s.weekly_percent = 100.0;
                    s.codex_session_percent = 100.0;
                    s.codex_weekly_percent = 100.0;
                    match auth_watch {
                        Some((watch_mode, watch_snapshot)) => {
                            // Only show the balloon on the first failure so it doesn't spam.
                            if s.retry_count == 0 || s.force_notify_auth_error {
                                should_notify = true;
                            }
                            s.force_notify_auth_error = false;
                            s.auth_error_paused_polling = true;
                            s.auth_watch_mode = watch_mode;
                            s.auth_watch_snapshot = watch_snapshot;
                            s.session_text = "!".to_string();
                            s.weekly_text = "!".to_string();
                            s.codex_session_text = "!".to_string();
                            s.codex_weekly_text = "!".to_string();
                            s.retry_count = s.retry_count.saturating_add(1);
                            unsafe {
                                let _ = KillTimer(hwnd, TIMER_POLL);
                                let _ = KillTimer(hwnd, TIMER_RESET_POLL);
                                let _ = KillTimer(hwnd, TIMER_COUNTDOWN);
                                SetTimer(hwnd, TIMER_POLL, s.poll_interval_ms, None);
                            }
                        }
                        _ => {
                            // Transient network, rate-limit, server, or response errors: exponential backoff.
                            s.force_notify_auth_error = false;
                            s.auth_error_paused_polling = false;
                            s.auth_watch_mode = poller::CredentialWatchMode::ActiveSource;
                            s.auth_watch_snapshot.clear();
                            let label = poll_error_display_label(e, s.language).to_string();
                            s.session_text = label.clone();
                            s.weekly_text = label.clone();
                            s.codex_session_text = label.clone();
                            s.codex_weekly_text = label.clone();
                            s.retry_count = s.retry_count.saturating_add(1);
                            let backoff = RETRY_BASE_MS.saturating_mul(
                                1u32.checked_shl(s.retry_count - 1).unwrap_or(u32::MAX),
                            );
                            let retry_ms = backoff.min(s.poll_interval_ms);
                            diagnose::log(format!(
                                "usage poll failed category={} retry={} retry_ms={retry_ms}",
                                e.category(),
                                s.retry_count
                            ));
                            unsafe {
                                let _ = KillTimer(hwnd, TIMER_RESET_POLL);
                                SetTimer(hwnd, TIMER_POLL, retry_ms, None);
                            }
                        }
                    }
                }
                should_notify
            };

            if notify_auth_error {
                let balloon = {
                    let state = lock_state();
                    state.as_ref().map(|s| {
                        if s.show_claude_code {
                            (
                                s.language.strings(),
                                tray_icon::TrayIconKind::Claude,
                                s.language.strings().token_expired_title,
                                s.language.strings().token_expired_body,
                            )
                        } else if s.show_codex {
                            (
                                s.language.strings(),
                                tray_icon::TrayIconKind::Codex,
                                s.language.strings().codex_token_expired_title,
                                s.language.strings().codex_token_expired_body,
                            )
                        } else {
                            (
                                s.language.strings(),
                                tray_icon::TrayIconKind::Antigravity,
                                s.language.strings().antigravity_token_expired_title,
                                s.language.strings().antigravity_token_expired_body,
                            )
                        }
                    })
                };
                if let Some((_strings, kind, title, body)) = balloon {
                    tray_icon::notify_balloon(hwnd, kind, title, body);
                }
            }

            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_USAGE_UPDATED, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn schedule_countdown_timer() {
    let state = lock_state();
    let s = match state.as_ref() {
        Some(s) => s,
        None => return,
    };

    let hwnd = s.hwnd.to_hwnd();
    let data = s.data.as_ref().filter(|_| s.last_poll_ok);
    if data.is_some_and(poller::app_is_past_reset) {
        unsafe { SetTimer(hwnd, TIMER_RESET_POLL, 5_000, None); }
    } else {
        unsafe { let _ = KillTimer(hwnd, TIMER_RESET_POLL); }
    }
    let now = SystemTime::now();
    let min_delay = [
        data.and_then(|data| data.claude_code.as_ref()),
        data.and_then(|data| data.codex.as_ref()),
        s.show_antigravity.then(|| s.antigravity_refresh.quota()).flatten(),
    ].into_iter().flatten().flat_map(|quota| [&quota.session, &quota.weekly])
        .filter(|section| section.is_current(now))
        .filter_map(|section| poller::time_until_display_change(section.resets_at)).min();

    let mut delay = min_delay.unwrap_or(Duration::from_secs(60));
    let watch_resets = s.show_antigravity && s.antigravity_refresh_on_reset;
    if watch_resets {
        // Recheck the wall clock after sleep even when only a weekly row is present.
        delay = delay.min(Duration::from_secs(60));
    }
    let refresh_due = watch_resets && s.antigravity_refresh.reset_due(now);
    drop(state);

    unsafe {
        SetTimer(hwnd, TIMER_COUNTDOWN, delay.as_millis().max(1000) as u32, None);
    }
    if refresh_due {
        refresh_antigravity(hwnd);
    }
}

fn check_theme_change() {
    let new_dark = theme::is_dark_mode();
    let changed = {
        let mut state = lock_state();
        if let Some(s) = state.as_mut() {
            if s.is_dark != new_dark {
                s.is_dark = new_dark;
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if changed {
        render_layered();
    }
}

fn check_language_change() {
    if update_language_change() {
        render_layered();
    }
}

fn update_display() {
    let mut state = lock_state();
    let s = match state.as_mut() {
        Some(s) => s,
        None => return,
    };

    refresh_usage_texts(s);
}

fn suppress_tray_reposition_for(duration: Duration) {
    let mut until = SUPPRESS_TRAY_REPOSITION_UNTIL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *until = Some(Instant::now() + duration);
}

fn tray_reposition_is_suppressed() -> bool {
    let now = Instant::now();
    let mut until = SUPPRESS_TRAY_REPOSITION_UNTIL
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    match *until {
        Some(deadline) if now < deadline => true,
        Some(_) => {
            *until = None;
            false
        }
        None => false,
    }
}

fn position_at_taskbar() {
    refresh_dpi();
    // Drop the app-state lock before any Win32 call that may synchronously
    // re-enter our window procedure.
    let (hwnd, embedded, tray_offset, taskbar_hwnd) = {
        let state = lock_state();
        let s = match state.as_ref() {
            Some(s) => s,
            None => return,
        };

        // Don't fight the user's drag
        if s.dragging {
            return;
        }

        let taskbar_hwnd = match s.taskbar_hwnd {
            Some(h) => h,
            None => {
                diagnose::log("position_at_taskbar skipped: no taskbar handle");
                return;
            }
        };

        (s.hwnd.to_hwnd(), s.embedded, s.tray_offset, taskbar_hwnd)
    };

    let taskbar_rect = match native_interop::get_taskbar_rect(taskbar_hwnd) {
        Some(r) => r,
        None => {
            diagnose::log("position_at_taskbar skipped: unable to query taskbar rect");
            return;
        }
    };

    let taskbar_height = taskbar_rect.bottom - taskbar_rect.top;
    let tray_left = tray_left_for_taskbar(taskbar_hwnd, taskbar_rect);
    let anchor_top = taskbar_rect.top;
    let anchor_height = taskbar_height;

    let widget_width = total_widget_width();
    let max_offset = (tray_left - taskbar_rect.left - widget_width).max(0);
    let tray_offset = tray_offset.clamp(0, max_offset);
    let offset_changed = {
        let mut state = lock_state();
        if let Some(s) = state.as_mut() {
            if s.tray_offset != tray_offset {
                s.tray_offset = tray_offset;
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if offset_changed {
        save_state_settings();
    }

    let widget_height = sc(WIDGET_HEIGHT);
    let y = compute_anchor_y(anchor_top, anchor_height, widget_height);
    if embedded {
        // Child window: coordinates relative to parent (taskbar)
        let x = tray_left - taskbar_rect.left - widget_width - tray_offset;
        native_interop::move_window(hwnd, x, y - taskbar_rect.top, widget_width, widget_height);
        diagnose::log(format!(
            "positioned embedded widget at x={x} y={} w={widget_width} h={widget_height}",
            y - taskbar_rect.top
        ));
    } else {
        // Topmost popup: screen coordinates
        let x = tray_left - widget_width - tray_offset;
        native_interop::move_window(hwnd, x, y, widget_width, widget_height);
        diagnose::log(format!(
            "positioned fallback widget at x={x} y={y} w={widget_width} h={widget_height}"
        ));
    }
}

fn compute_anchor_y(anchor_top: i32, anchor_height: i32, widget_height: i32) -> i32 {
    let anchor_bottom = anchor_top + anchor_height;
    (anchor_bottom - widget_height).max(anchor_top)
}

/// WinEvent callback for tray icon location changes
unsafe extern "system" fn on_tray_location_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    static LAST_REPOSITION: Mutex<Option<std::time::Instant>> = Mutex::new(None);

    let is_tray = {
        let state = lock_state();
        state
            .as_ref()
            .map(|s| s.tray_notify_hwnd == Some(hwnd) || s.taskbar_hwnd == Some(hwnd))
            .unwrap_or(false)
    };

    if is_tray {
        if tray_reposition_is_suppressed() {
            return;
        }

        let should_reposition = {
            let mut last = LAST_REPOSITION.lock().unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            if last
                .map(|t| now.duration_since(t).as_millis() > 500)
                .unwrap_or(true)
            {
                *last = Some(now);
                true
            } else {
                false
            }
        };
        if should_reposition {
            if let Some(s) = lock_state().as_ref() {
                let _ = s.clock_refresh.try_send(());
            }
            position_at_taskbar();
            render_layered();
        }
    }
}

/// Main window procedure
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            // For non-embedded fallback, paint normally
            let embedded = {
                let state = lock_state();
                state.as_ref().map(|s| s.embedded).unwrap_or(false)
            };
            if embedded {
                // Layered windows don't use WM_PAINT; just validate the region
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            } else {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint(hdc, hwnd);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_APP_TASKBAR_RECOVERY => {
            recover_taskbar_attachment();
            LRESULT(0)
        }
        WM_APP_CLOCK_CHANGED => {
            position_at_taskbar();
            render_layered();
            LRESULT(0)
        }
        WM_APP_BANKED_RESET_COMPLETE => {
            finish_banked_reset(hwnd, wparam.0);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED_MSG | WM_DPICHANGED_AFTERPARENT | WM_SETTINGCHANGE => {
            if let Some(s) = lock_state().as_ref() {
                let _ = s.clock_refresh.try_send(());
            }
            if msg == WM_DPICHANGED_MSG {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                CURRENT_DPI.store(new_dpi, Ordering::Relaxed);
            }
            if msg == WM_SETTINGCHANGE {
                check_theme_change();
                check_language_change();
            }
            refresh_dpi();
            position_at_taskbar();
            render_layered();
            LRESULT(0)
        }
        WM_TIMER => {
            let timer_id = wparam.0;
            match timer_id {
                TIMER_POLL => {
                    let auth_watch = {
                        let state = lock_state();
                        state.as_ref().map(|s| {
                            (
                                s.auth_error_paused_polling,
                                s.auth_watch_mode,
                                s.auth_watch_snapshot.clone(),
                            )
                        })
                    };
                    match auth_watch {
                        Some((true, watch_mode, previous_snapshot)) => {
                            let current_snapshot = poller::credential_watch_snapshot(watch_mode);
                            if current_snapshot != previous_snapshot {
                                let mut state = lock_state();
                                if let Some(s) = state.as_mut() {
                                    if s.auth_error_paused_polling
                                        && s.auth_watch_mode == watch_mode
                                    {
                                        s.auth_watch_snapshot = current_snapshot;
                                    }
                                }
                                drop(state);
                                let sh = SendHwnd::from_hwnd(hwnd);
                                std::thread::spawn(move || {
                                    do_poll(sh);
                                });
                            }
                        }
                        Some((false, _, _)) => {
                            let sh = SendHwnd::from_hwnd(hwnd);
                            std::thread::spawn(move || {
                                do_poll(sh);
                            });
                        }
                        None => {}
                    }
                }
                TIMER_ANTIGRAVITY => {
                    if lock_state().as_ref().is_some_and(|s| s.antigravity_auto_refresh) {
                        refresh_antigravity(hwnd);
                    }
                }
                TIMER_COUNTDOWN => {
                    update_display();
                    render_layered();
                    schedule_countdown_timer();
                    if lock_state().as_ref().is_some_and(|s| s.show_antigravity) {
                        sync_tray_icons(hwnd);
                    }
                }
                TIMER_RESET_POLL => {
                    let should_poll = {
                        let state = lock_state();
                        state
                            .as_ref()
                            .map(|s| !s.auth_error_paused_polling)
                            .unwrap_or(false)
                    };
                    if should_poll {
                        let sh = SendHwnd::from_hwnd(hwnd);
                        std::thread::spawn(move || {
                            do_poll(sh);
                        });
                    }
                }
                TIMER_UPDATE_CHECK => {
                    begin_update_check(hwnd, false);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_USAGE_UPDATED => {
            check_theme_change();
            check_language_change();
            render_layered();
            schedule_countdown_timer();
            suppress_tray_reposition_for(Duration::from_millis(
                TRAY_ICON_UPDATE_REPOSITION_SUPPRESS_MS,
            ));
            sync_tray_icons(hwnd);
            LRESULT(0)
        }
        WM_APP_UPDATE_CHECK_COMPLETE => {
            schedule_auto_update_check(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let is_dragging = {
                let state = lock_state();
                state.as_ref().map(|s| s.dragging).unwrap_or(false)
            };
            if is_dragging {
                let cursor = LoadCursorW(HINSTANCE::default(), IDC_SIZEWE).unwrap_or_default();
                SetCursor(cursor);
                return LRESULT(1);
            }
            if cursor_is_on_drag_handle(hwnd) {
                let cursor = LoadCursorW(HINSTANCE::default(), IDC_SIZEWE).unwrap_or_default();
                SetCursor(cursor);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let client_x = (lparam.0 & 0xFFFF) as i16 as i32;
            let client_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if !is_drag_handle_point(client_x, client_y) {
                return LRESULT(0);
            }

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut state = lock_state();
            if let Some(s) = state.as_mut() {
                s.dragging = true;
                s.drag_start_mouse_x = pt.x;
                s.drag_start_client_x = client_x;
                s.drag_start_offset = s.tray_offset;
            }
            SetCapture(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let is_dragging = {
                let state = lock_state();
                state.as_ref().map(|s| s.dragging).unwrap_or(false)
            };
            if is_dragging {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                // Read the cached clock bounds before taking the app-state lock.
                let taskbar_hwnd = {
                    let state = lock_state();
                    state.as_ref().and_then(|s| s.taskbar_hwnd)
                };
                let tray_left = taskbar_hwnd.and_then(taskbar_tray_left);
                let move_target = {
                    let mut state = lock_state();
                    let s = match state.as_mut() {
                        Some(s) => s,
                        None => return LRESULT(0),
                    };

                    // Moving mouse left = positive delta = larger offset (further left)
                    let delta = s.drag_start_mouse_x - pt.x;
                    let mut new_offset = s.drag_start_offset + delta;

                    // Clamp: offset >= 0 (can't go right of default)
                    if new_offset < 0 {
                        new_offset = 0;
                    }

                    let taskbar_hwnd = s.taskbar_hwnd;
                    let embedded = s.embedded;
                    let hwnd_val = s.hwnd.to_hwnd();

                    // Clamp: don't go past left edge of taskbar
                    if let Some(taskbar_hwnd) = taskbar_hwnd {
                        if let Some(taskbar_rect) = native_interop::get_taskbar_rect(taskbar_hwnd) {
                            let tray_left = tray_left.unwrap_or(taskbar_rect.right);
                            let widget_width = total_widget_width_for_state(s);
                            let max_offset = (tray_left - taskbar_rect.left - widget_width).max(0);
                            if new_offset > max_offset {
                                new_offset = max_offset;
                            }

                            s.tray_offset = new_offset;

                            let taskbar_height = taskbar_rect.bottom - taskbar_rect.top;
                            let anchor_top = taskbar_rect.top;
                            let anchor_height = taskbar_height;
                            let widget_height = sc(WIDGET_HEIGHT);
                            let y = compute_anchor_y(anchor_top, anchor_height, widget_height);
                            let x = if embedded {
                                tray_left - taskbar_rect.left - widget_width - new_offset
                            } else {
                                tray_left - widget_width - new_offset
                            };
                            Some((
                                hwnd_val,
                                embedded,
                                x,
                                y,
                                taskbar_rect.top,
                                widget_width,
                                widget_height,
                            ))
                        } else {
                            s.tray_offset = new_offset;
                            None
                        }
                    } else {
                        s.tray_offset = new_offset;
                        None
                    }
                };

                if let Some((hwnd_val, embedded, x, y, taskbar_top, widget_width, widget_height)) =
                    move_target
                {
                    if embedded {
                        native_interop::move_window(
                            hwnd_val,
                            x,
                            y - taskbar_top,
                            widget_width,
                            widget_height,
                        );
                    } else {
                        native_interop::move_window(hwnd_val, x, y, widget_width, widget_height);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let drag_result = {
                let mut state = lock_state();
                if let Some(s) = state.as_mut() {
                    if s.dragging {
                        s.dragging = false;
                        Some((s.taskbar_hwnd, s.drag_start_client_x))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((current_taskbar_hwnd, drag_start_client_x)) = drag_result {
                let _ = ReleaseCapture();
                if let Some((target_index, target_taskbar)) = taskbar_at_point(pt) {
                    if current_taskbar_hwnd != Some(target_taskbar.hwnd) {
                        let old_dpi = CURRENT_DPI.load(Ordering::Relaxed);
                        if !attach_to_taskbar(hwnd, target_index, None) {
                            return LRESULT(0);
                        }
                        let drag_start_client_x = (drag_start_client_x as f64
                            * CURRENT_DPI.load(Ordering::Relaxed) as f64 / old_dpi as f64)
                            .round() as i32;
                        let new_offset = offset_for_drop_point(
                            target_taskbar.hwnd,
                            target_taskbar.rect,
                            pt,
                            drag_start_client_x,
                        );
                        {
                            let mut state = lock_state();
                            if let Some(s) = state.as_mut() {
                                s.tray_offset = new_offset;
                            }
                        }
                        position_at_taskbar();
                        render_layered();
                    }
                }
                save_state_settings();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_context_menu(hwnd);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 as u16;
            match id {
                1 => {
                    {
                        let mut state = lock_state();
                        if let Some(s) = state.as_mut() {
                            s.session_text = "...".to_string();
                            s.weekly_text = "...".to_string();
                            s.codex_session_text = "...".to_string();
                            s.codex_weekly_text = "...".to_string();
                            s.force_notify_auth_error = true;
                        }
                    }
                    refresh_antigravity(hwnd);
                    render_layered();
                    let sh = SendHwnd::from_hwnd(hwnd);
                    std::thread::spawn(move || {
                        do_poll(sh);
                    });
                }
                IDM_VERSION_ACTION => {
                    let (install_channel, release) = {
                        let state = lock_state();
                        match state.as_ref() {
                            Some(s) => (
                                s.install_channel,
                                match &s.update_status {
                                    UpdateStatus::Available(release) => Some(release.clone()),
                                    _ => None,
                                },
                            ),
                            None => (InstallChannel::Portable, None),
                        }
                    };

                    match install_channel {
                        InstallChannel::Winget => {
                            if release.is_some() {
                                begin_winget_update(hwnd);
                            } else {
                                begin_update_check(hwnd, true);
                            }
                        }
                        InstallChannel::Portable => {
                            if let Some(release) = release {
                                begin_update_apply(hwnd, release);
                            } else {
                                begin_update_check(hwnd, true);
                            }
                        }
                    }
                }
                2 => {
                    let hook = {
                        let state = lock_state();
                        state.as_ref().and_then(|s| s.win_event_hook)
                    };
                    if let Some(h) = hook {
                        native_interop::unhook_win_event(h);
                    }
                    PostQuitMessage(0);
                }
                IDM_RESET_POSITION => {
                    {
                        let mut state = lock_state();
                        if let Some(s) = state.as_mut() {
                            s.tray_offset = 0;
                        }
                    }
                    save_state_settings();
                    position_at_taskbar();
                }
                IDM_START_WITH_WINDOWS => {
                    set_startup_enabled(!is_startup_enabled());
                }
                IDM_FREQ_1MIN | IDM_FREQ_5MIN | IDM_FREQ_15MIN | IDM_FREQ_1HOUR => {
                    let new_interval = match id {
                        IDM_FREQ_1MIN => POLL_1_MIN,
                        IDM_FREQ_5MIN => POLL_5_MIN,
                        IDM_FREQ_15MIN => POLL_15_MIN,
                        IDM_FREQ_1HOUR => POLL_1_HOUR,
                        _ => POLL_15_MIN,
                    };
                    {
                        let mut state = lock_state();
                        if let Some(s) = state.as_mut() {
                            s.poll_interval_ms = new_interval;
                        }
                    }
                    save_state_settings();
                    // Reset the poll timer with the new interval
                    SetTimer(hwnd, TIMER_POLL, new_interval, None);
                    schedule_antigravity_refresh(hwnd);
                }
                IDM_SHOW_SESSION_WINDOW | IDM_SHOW_CODEX_SESSION | IDM_SHOW_ANTIGRAVITY_SESSION
                | IDM_SHOW_WEEKLY_WINDOW => {
                    if let Some(s) = lock_state().as_mut() {
                        let previous = s.short_preferences();
                        let previous_weekly = s.show_weekly_window;
                        match id {
                            IDM_SHOW_SESSION_WINDOW => s.show_session_window = !s.show_session_window,
                            IDM_SHOW_CODEX_SESSION => s.show_codex_session = !s.show_codex_session,
                            IDM_SHOW_ANTIGRAVITY_SESSION => s.show_antigravity_session = !s.show_antigravity_session,
                            _ => s.show_weekly_window = !s.show_weekly_window,
                        }
                        if !s.show_weekly_window && !short_rows(
                            s.enabled_services(), s.short_preferences(), [true; 3]
                        ).into_iter().any(|enabled| enabled) {
                            [s.show_session_window, s.show_codex_session, s.show_antigravity_session] = previous;
                            s.show_weekly_window = previous_weekly;
                        }
                    }
                    save_state_settings();
                    render_layered();
                    sync_tray_icons(hwnd);
                }
                IDM_DISPLAY_SEGMENTED_COUNTDOWN
                | IDM_DISPLAY_CONTINUOUS_COUNTDOWN
                | IDM_DISPLAY_SEGMENTED_RESET
                | IDM_DISPLAY_CONTINUOUS_RESET => {
                    {
                        let mut state = lock_state();
                        if let Some(s) = state.as_mut() {
                            s.display_mode = DisplayMode::ALL
                                .into_iter()
                                .find(|mode| mode.menu_id() == id)
                                .unwrap_or_default();
                            refresh_usage_texts(s);
                        }
                    }
                    save_state_settings();
                    position_at_taskbar();
                    render_layered();
                    sync_tray_icons(hwnd);
                }
                IDM_SINGLE_ROW_NORMAL | IDM_SINGLE_ROW_STRETCH => {
                    if let Some(state) = lock_state().as_mut() {
                        state.stretch_single_row = id == IDM_SINGLE_ROW_STRETCH;
                    }
                    save_state_settings();
                    render_layered();
                }
                IDM_COLOR_THEME | IDM_COLOR_ORANGE | IDM_COLOR_BLUE | IDM_COLOR_GREEN => {
                    {
                        let mut state = lock_state();
                        if let Some(s) = state.as_mut() {
                            s.accent_color = AccentColor::ALL
                                .into_iter()
                                .find(|color| color.menu_id() == id)
                                .unwrap_or_default();
                        }
                    }
                    save_state_settings();
                    render_layered();
                }
                IDM_BANKED_RESET => begin_banked_reset(hwnd),
                id if AntigravityColor::OPTIONS.iter().any(|entry| entry.1 == id) => {
                    if let Some(s) = lock_state().as_mut() {
                        if let Some(&(color, ..)) = AntigravityColor::OPTIONS.iter().find(|entry| entry.1 == id) {
                            s.antigravity_color = color;
                        }
                    }
                    save_state_settings();
                    render_layered();
                }
                IDM_ALERT_OFF | IDM_ALERT_10 | IDM_ALERT_20 | IDM_ALERT_30 => {
                    let threshold = match id {
                        IDM_ALERT_10 => 10,
                        IDM_ALERT_20 => 20,
                        IDM_ALERT_30 => 30,
                        _ => 0,
                    };
                    let alerts = {
                        let mut state = lock_state();
                        if let Some(s) = state.as_mut() {
                            s.alert_threshold_percent = threshold;
                            if threshold == 0 {
                                s.notified_quota_windows.clear();
                                Vec::new()
                            } else {
                                let mut alerts = s.data.clone().map_or_else(Vec::new, |data| {
                                    collect_low_quota_alerts(s, &data)
                                });
                                append_antigravity_alerts(s, &mut alerts);
                                alerts
                            }
                        } else {
                            Vec::new()
                        }
                    };
                    for alert in &alerts {
                        tray_icon::notify_balloon(hwnd, alert.kind, &alert.title, &alert.message);
                    }
                    save_state_settings();
                }
                IDM_REFRESH_ANTIGRAVITY => refresh_antigravity(hwnd),
                IDM_AUTO_REFRESH_ANTIGRAVITY | IDM_REFRESH_ANTIGRAVITY_ON_RESET => {
                    let enabled = lock_state().as_mut().is_some_and(|state| {
                        let option = if id == IDM_AUTO_REFRESH_ANTIGRAVITY {
                            &mut state.antigravity_auto_refresh
                        } else {
                            &mut state.antigravity_refresh_on_reset
                        };
                        *option = !*option;
                        *option && state.show_antigravity
                    });
                    save_state_settings();
                    if id == IDM_AUTO_REFRESH_ANTIGRAVITY {
                        schedule_antigravity_refresh(hwnd);
                    }
                    if enabled {
                        refresh_antigravity(hwnd);
                    }
                }
                IDM_MODEL_CLAUDE_CODE | IDM_MODEL_CODEX | IDM_MODEL_ANTIGRAVITY => {
                    {
                        let mut state = lock_state();
                        if let Some(s) = state.as_mut() {
                            match id {
                                IDM_MODEL_CLAUDE_CODE => {
                                    if s.claude_code_available
                                        && (s.show_codex
                                            || s.show_antigravity
                                            || !s.show_claude_code)
                                    {
                                        s.show_claude_code = !s.show_claude_code;
                                    }
                                }
                                IDM_MODEL_CODEX => {
                                    if s.show_claude_code || s.show_antigravity || !s.show_codex {
                                        s.show_codex = !s.show_codex;
                                    }
                                }
                                IDM_MODEL_ANTIGRAVITY => {
                                    if s.show_claude_code || s.show_codex || !s.show_antigravity {
                                        s.show_antigravity = !s.show_antigravity;
                                    }
                                }
                                _ => {}
                            }
                            s.keep_one_period();
                            s.session_text = "...".to_string();
                            s.weekly_text = "...".to_string();
                            s.codex_session_text = "...".to_string();
                            s.codex_weekly_text = "...".to_string();
                        }
                    }
                    save_state_settings();
                    schedule_antigravity_refresh(hwnd);
                    if id == IDM_MODEL_ANTIGRAVITY && lock_state().as_ref()
                        .is_some_and(|s| s.show_antigravity
                            && (s.antigravity_auto_refresh || s.antigravity_refresh_on_reset))
                    {
                        refresh_antigravity(hwnd);
                    }
                    position_at_taskbar();
                    render_layered();
                    sync_tray_icons(hwnd);
                    let sh = SendHwnd::from_hwnd(hwnd);
                    std::thread::spawn(move || {
                        do_poll(sh);
                    });
                }
                IDM_LANG_SYSTEM
                | IDM_LANG_ENGLISH
                | IDM_LANG_DUTCH
                | IDM_LANG_SPANISH
                | IDM_LANG_FRENCH
                | IDM_LANG_GERMAN
                | IDM_LANG_JAPANESE
                | IDM_LANG_KOREAN
                | IDM_LANG_SIMPLIFIED_CHINESE
                | IDM_LANG_TRADITIONAL_CHINESE
                | IDM_LANG_RUSSIAN
                | IDM_LANG_PORTUGUESE_BRAZIL => {
                    let language_override = match id {
                        IDM_LANG_SYSTEM => None,
                        IDM_LANG_ENGLISH => Some(LanguageId::English),
                        IDM_LANG_DUTCH => Some(LanguageId::Dutch),
                        IDM_LANG_SPANISH => Some(LanguageId::Spanish),
                        IDM_LANG_FRENCH => Some(LanguageId::French),
                        IDM_LANG_GERMAN => Some(LanguageId::German),
                        IDM_LANG_JAPANESE => Some(LanguageId::Japanese),
                        IDM_LANG_KOREAN => Some(LanguageId::Korean),
                        IDM_LANG_SIMPLIFIED_CHINESE => Some(LanguageId::SimplifiedChinese),
                        IDM_LANG_TRADITIONAL_CHINESE => Some(LanguageId::TraditionalChinese),
                        IDM_LANG_RUSSIAN => Some(LanguageId::Russian),
                        IDM_LANG_PORTUGUESE_BRAZIL => Some(LanguageId::PortugueseBrazil),
                        _ => None,
                    };
                    {
                        let mut state = lock_state();
                        if let Some(s) = state.as_mut() {
                            apply_language_to_state(s, language_override);
                        }
                    }
                    save_state_settings();
                    render_layered();
                }
                id if (IDM_TASKBAR_BASE..IDM_TASKBAR_BASE + 100).contains(&id) => {
                    if attach_to_taskbar(hwnd, (id - IDM_TASKBAR_BASE) as usize, None) {
                        {
                            let mut state = lock_state();
                            if let Some(s) = state.as_mut() {
                                s.tray_offset = 0;
                            }
                        }
                        position_at_taskbar();
                        render_layered();
                        save_state_settings();
                    }
                }
                id if id == tray_icon::IDM_TOGGLE_WIDGET => {
                    toggle_widget_visibility(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        _ if msg == WM_APP_TRAY => {
            match tray_icon::handle_message(lparam) {
                tray_icon::TrayAction::ToggleWidget => {
                    toggle_widget_visibility(hwnd);
                }
                tray_icon::TrayAction::ShowContextMenu => {
                    show_context_menu(hwnd);
                }
                tray_icon::TrayAction::None => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let hook = {
                let state = lock_state();
                state.as_ref().and_then(|s| s.win_event_hook)
            };
            if let Some(h) = hook {
                native_interop::unhook_win_event(h);
            }
            tray_icon::remove_all(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn show_context_menu(hwnd: HWND) {
    unsafe {
        let (
            current_interval,
            strings,
            language,
            language_override,
            install_channel,
            update_status,
            widget_visible,
            show_claude_code,
            claude_code_available,
            show_codex,
            show_antigravity,
            short_preferences,
            antigravity_color,
            can_redeem,
            show_weekly_window,
            alert_threshold_percent,
            display_mode,
            stretch_single_row,
            accent_color,
            taskbar_hwnd,
        ) = {
            let state = lock_state();
            match state.as_ref() {
                Some(s) => (
                    s.poll_interval_ms,
                    s.language.strings(),
                    s.language,
                    s.language_override,
                    s.install_channel,
                    s.update_status.clone(),
                    s.widget_visible,
                    s.show_claude_code,
                    s.claude_code_available,
                    s.show_codex,
                    s.show_antigravity,
                    s.short_preferences(),
                    s.antigravity_color,
                    s.can_redeem_codex_reset(),
                    s.show_weekly_window,
                    s.alert_threshold_percent,
                    s.display_mode,
                    s.stretch_single_row,
                    s.accent_color,
                    s.taskbar_hwnd,
                ),
                None => (
                    POLL_15_MIN,
                    LanguageId::English.strings(),
                    LanguageId::English,
                    None,
                    InstallChannel::Portable,
                    UpdateStatus::Idle,
                    true,
                    true,
                    false,
                    false,
                    false,
                    [true; 3],
                    AntigravityColor::default(),
                    false,
                    true,
                    0,
                    DisplayMode::default(),
                    false,
                    AccentColor::default(),
                    None,
                ),
            }
        };

        let menu = CreatePopupMenu().unwrap();

        let refresh_str = native_interop::wide_str(strings.refresh);
        let _ = AppendMenuW(
            menu,
            MENU_ITEM_FLAGS(0),
            1,
            PCWSTR::from_raw(refresh_str.as_ptr()),
        );

        // Update Frequency submenu
        let freq_menu = CreatePopupMenu().unwrap();
        let freq_items: [(u16, u32, &str); 4] = [
            (IDM_FREQ_1MIN, POLL_1_MIN, strings.one_minute),
            (IDM_FREQ_5MIN, POLL_5_MIN, strings.five_minutes),
            (IDM_FREQ_15MIN, POLL_15_MIN, strings.fifteen_minutes),
            (IDM_FREQ_1HOUR, POLL_1_HOUR, strings.one_hour),
        ];
        for (id, interval, label) in freq_items {
            let label_str = native_interop::wide_str(label);
            let flags = if interval == current_interval {
                MF_CHECKED
            } else {
                MENU_ITEM_FLAGS(0)
            };
            let _ = AppendMenuW(
                freq_menu,
                flags,
                id as usize,
                PCWSTR::from_raw(label_str.as_ptr()),
            );
        }

        let freq_label = native_interop::wide_str(strings.update_frequency);
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            freq_menu.0 as usize,
            PCWSTR::from_raw(freq_label.as_ptr()),
        );

        let taskbar_menu = CreatePopupMenu().unwrap();
        for (index, taskbar) in native_interop::find_taskbars().iter().enumerate() {
            let label = native_interop::wide_str(&taskbar_display_label(
                taskbar, index, language == LanguageId::SimplifiedChinese,
            ));
            let flags = if taskbar_hwnd == Some(taskbar.hwnd) { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
            let _ = AppendMenuW(
                taskbar_menu, flags, IDM_TASKBAR_BASE as usize + index,
                PCWSTR::from_raw(label.as_ptr()),
            );
        }
        let taskbar_label = native_interop::wide_str(if language == LanguageId::SimplifiedChinese {
            "显示屏任务栏"
        } else {
            "Taskbar display"
        });
        let _ = AppendMenuW(menu, MF_POPUP, taskbar_menu.0 as usize, PCWSTR::from_raw(taskbar_label.as_ptr()));

        // Models submenu
        let models_menu = CreatePopupMenu().unwrap();
        let claude_label = claude_code_menu_label(strings, language, claude_code_available);
        let claude_model = native_interop::wide_str(&claude_label);
        let claude_flags = if !claude_code_available {
            MF_GRAYED
        } else if show_claude_code {
            MF_CHECKED
        } else {
            MENU_ITEM_FLAGS(0)
        };
        let _ = AppendMenuW(
            models_menu,
            claude_flags,
            IDM_MODEL_CLAUDE_CODE as usize,
            PCWSTR::from_raw(claude_model.as_ptr()),
        );

        let codex_model = native_interop::wide_str(strings.codex_model);
        let codex_flags = if show_codex {
            MF_CHECKED
        } else {
            MENU_ITEM_FLAGS(0)
        };
        let _ = AppendMenuW(
            models_menu,
            codex_flags,
            IDM_MODEL_CODEX as usize,
            PCWSTR::from_raw(codex_model.as_ptr()),
        );

        let antigravity_model = native_interop::wide_str(strings.antigravity_model);
        let antigravity_flags = if show_antigravity {
            MF_CHECKED
        } else {
            MENU_ITEM_FLAGS(0)
        };
        let _ = AppendMenuW(
            models_menu,
            antigravity_flags,
            IDM_MODEL_ANTIGRAVITY as usize,
            PCWSTR::from_raw(antigravity_model.as_ptr()),
        );

        let (auto_refresh, on_reset, refreshing) = lock_state().as_ref()
            .map(|s| (s.antigravity_auto_refresh, s.antigravity_refresh_on_reset, s.antigravity_refresh.in_flight))
            .unwrap_or_default();
        let chinese = language == LanguageId::SimplifiedChinese;
        let refresh_menu = CreatePopupMenu().unwrap();
        let refresh_label = native_interop::wide_str(if chinese { "立即刷新" } else { "Refresh now" });
        let refresh_flags = if show_antigravity && !refreshing { MENU_ITEM_FLAGS(0) } else { MF_GRAYED };
        let _ = AppendMenuW(refresh_menu, refresh_flags, IDM_REFRESH_ANTIGRAVITY as usize,
            PCWSTR::from_raw(refresh_label.as_ptr()));
        let auto_label = native_interop::wide_str(if chinese { "定时刷新" } else { "Automatic refresh" });
        let auto_flags = if auto_refresh { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
        let _ = AppendMenuW(refresh_menu, auto_flags, IDM_AUTO_REFRESH_ANTIGRAVITY as usize,
            PCWSTR::from_raw(auto_label.as_ptr()));
        let reset_label = native_interop::wide_str(if chinese { "额度重置时自动刷新" } else { "Refresh on quota reset" });
        let reset_flags = if on_reset { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
        let _ = AppendMenuW(refresh_menu, reset_flags, IDM_REFRESH_ANTIGRAVITY_ON_RESET as usize,
            PCWSTR::from_raw(reset_label.as_ptr()));
        let refresh_title = native_interop::wide_str(if chinese { "Antigravity 刷新" } else { "Antigravity refresh" });
        let _ = AppendMenuW(models_menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(models_menu, MF_POPUP, refresh_menu.0 as usize,
            PCWSTR::from_raw(refresh_title.as_ptr()));
        let models_label = native_interop::wide_str(strings.models);
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            models_menu.0 as usize,
            PCWSTR::from_raw(models_label.as_ptr()),
        );

        // Display style is independent of the interface language.
        let display_menu = CreatePopupMenu().unwrap();
        for mode in DisplayMode::ALL {
            let label = native_interop::wide_str(
                mode.label(language == LanguageId::SimplifiedChinese),
            );
            let flags = if display_mode == mode { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
            let _ = AppendMenuW(
                display_menu,
                flags,
                mode.menu_id() as usize,
                PCWSTR::from_raw(label.as_ptr()),
            );
        }
        let chinese = language == LanguageId::SimplifiedChinese;
        let row_height_menu = CreatePopupMenu().unwrap();
        for (id, selected, zh, en) in [
            (IDM_SINGLE_ROW_NORMAL, !stretch_single_row, "原始高度", "Original height"),
            (IDM_SINGLE_ROW_STRETCH, stretch_single_row, "拉伸", "Stretch"),
        ] {
            let label = native_interop::wide_str(if chinese { zh } else { en });
            let flags = if selected { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
            let _ = AppendMenuW(row_height_menu, flags, id as usize, PCWSTR::from_raw(label.as_ptr()));
        }
        let row_height_label = native_interop::wide_str(if chinese { "单行条高" } else { "Single-row bar height" });
        let _ = AppendMenuW(display_menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(display_menu, MF_POPUP, row_height_menu.0 as usize,
            PCWSTR::from_raw(row_height_label.as_ptr()));
        let display_label = native_interop::wide_str(if language == LanguageId::SimplifiedChinese {
            "显示模式"
        } else {
            "Display mode"
        });
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            display_menu.0 as usize,
            PCWSTR::from_raw(display_label.as_ptr()),
        );

        let color_menu = CreatePopupMenu().unwrap();
        let codex_colors = CreatePopupMenu().unwrap();
        let antigravity_colors = CreatePopupMenu().unwrap();
        for color in AccentColor::ALL {
            let label = native_interop::wide_str(
                color.label(language == LanguageId::SimplifiedChinese),
            );
            let flags = if accent_color == color { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
            let _ = AppendMenuW(
                codex_colors,
                flags,
                color.menu_id() as usize,
                PCWSTR::from_raw(label.as_ptr()),
            );
        }
        for (color, id, zh, en) in AntigravityColor::OPTIONS {
            let label = native_interop::wide_str(if language == LanguageId::SimplifiedChinese { zh } else { en });
            let flags = if antigravity_color == color { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
            let _ = AppendMenuW(antigravity_colors, flags, id as usize, PCWSTR::from_raw(label.as_ptr()));
        }
        let codex_label = native_interop::wide_str(strings.codex_model);
        let ag_label = native_interop::wide_str(strings.antigravity_model);
        let _ = AppendMenuW(color_menu, MF_POPUP, codex_colors.0 as usize, PCWSTR::from_raw(codex_label.as_ptr()));
        let _ = AppendMenuW(color_menu, MF_POPUP, antigravity_colors.0 as usize, PCWSTR::from_raw(ag_label.as_ptr()));
        let color_label = native_interop::wide_str(if language == LanguageId::SimplifiedChinese {
            "颜色"
        } else {
            "Color"
        });
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            color_menu.0 as usize,
            PCWSTR::from_raw(color_label.as_ptr()),
        );

        // Usage window visibility submenu. Keep at least one window enabled.
        let usage_menu = CreatePopupMenu().unwrap();
        let session_label =
            native_interop::wide_str(if language == LanguageId::SimplifiedChinese {
                "5 小时额度"
            } else {
                "5-hour quota"
            });
        let session_menu = CreatePopupMenu().unwrap();
        for ((id, name), checked) in [
            (IDM_SHOW_CODEX_SESSION, strings.codex_model),
            (IDM_SHOW_ANTIGRAVITY_SESSION, strings.antigravity_model),
            (IDM_SHOW_SESSION_WINDOW, strings.claude_code_model),
        ].into_iter().zip([short_preferences[1], short_preferences[2], short_preferences[0]]) {
            let label = native_interop::wide_str(name);
            let flags = if checked { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
            let _ = AppendMenuW(session_menu, flags, id as usize, PCWSTR::from_raw(label.as_ptr()));
        }
        let _ = AppendMenuW(
            usage_menu,
            MF_POPUP,
            session_menu.0 as usize,
            PCWSTR::from_raw(session_label.as_ptr()),
        );
        let weekly_label = native_interop::wide_str(if language == LanguageId::SimplifiedChinese {
            "每周额度"
        } else {
            "Weekly quota"
        });
        let weekly_flags = if show_weekly_window {
            MF_CHECKED
        } else {
            MENU_ITEM_FLAGS(0)
        };
        let _ = AppendMenuW(
            usage_menu,
            weekly_flags,
            IDM_SHOW_WEEKLY_WINDOW as usize,
            PCWSTR::from_raw(weekly_label.as_ptr()),
        );
        if can_redeem {
            let label = native_interop::wide_str(if language == LanguageId::SimplifiedChinese {
                "使用一次 Codex 储备重置…"
            } else {
                "Use one Codex banked reset…"
            });
            let _ = AppendMenuW(usage_menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(usage_menu, MENU_ITEM_FLAGS(0), IDM_BANKED_RESET as usize, PCWSTR::from_raw(label.as_ptr()));
        }
        let usage_label = native_interop::wide_str(if language == LanguageId::SimplifiedChinese {
            "显示额度"
        } else {
            "Usage display"
        });
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            usage_menu.0 as usize,
            PCWSTR::from_raw(usage_label.as_ptr()),
        );

        // Low-quota alert threshold submenu. Zero means opt-out.
        let alert_menu = CreatePopupMenu().unwrap();
        let alert_items = [
            (
                IDM_ALERT_OFF,
                0u8,
                if language == LanguageId::SimplifiedChinese {
                    "关闭"
                } else {
                    "Off"
                },
            ),
            (
                IDM_ALERT_10,
                10u8,
                if language == LanguageId::SimplifiedChinese {
                    "剩余 10%"
                } else {
                    "10% remaining"
                },
            ),
            (
                IDM_ALERT_20,
                20u8,
                if language == LanguageId::SimplifiedChinese {
                    "剩余 20%"
                } else {
                    "20% remaining"
                },
            ),
            (
                IDM_ALERT_30,
                30u8,
                if language == LanguageId::SimplifiedChinese {
                    "剩余 30%"
                } else {
                    "30% remaining"
                },
            ),
        ];
        for (id, threshold, label) in alert_items {
            let label = native_interop::wide_str(label);
            let flags = if alert_threshold_percent == threshold {
                MF_CHECKED
            } else {
                MENU_ITEM_FLAGS(0)
            };
            let _ = AppendMenuW(
                alert_menu,
                flags,
                id as usize,
                PCWSTR::from_raw(label.as_ptr()),
            );
        }
        let alert_label = native_interop::wide_str(if language == LanguageId::SimplifiedChinese {
            "额度提醒"
        } else {
            "Quota alerts"
        });
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            alert_menu.0 as usize,
            PCWSTR::from_raw(alert_label.as_ptr()),
        );

        // Settings submenu
        let settings_menu = CreatePopupMenu().unwrap();

        let startup_str = native_interop::wide_str(strings.start_with_windows);
        let startup_flags = if is_startup_enabled() {
            MF_CHECKED
        } else {
            MENU_ITEM_FLAGS(0)
        };
        let _ = AppendMenuW(
            settings_menu,
            startup_flags,
            IDM_START_WITH_WINDOWS as usize,
            PCWSTR::from_raw(startup_str.as_ptr()),
        );

        let reset_pos_str = native_interop::wide_str(strings.reset_position);
        let _ = AppendMenuW(
            settings_menu,
            MENU_ITEM_FLAGS(0),
            IDM_RESET_POSITION as usize,
            PCWSTR::from_raw(reset_pos_str.as_ptr()),
        );

        let language_menu = CreatePopupMenu().unwrap();
        let system_label = native_interop::wide_str(strings.system_default);
        let system_flags = if language_override.is_none() {
            MF_CHECKED
        } else {
            MENU_ITEM_FLAGS(0)
        };
        let _ = AppendMenuW(
            language_menu,
            system_flags,
            IDM_LANG_SYSTEM as usize,
            PCWSTR::from_raw(system_label.as_ptr()),
        );

        for language in LanguageId::ALL {
            let id = match language {
                LanguageId::English => IDM_LANG_ENGLISH,
                LanguageId::Dutch => IDM_LANG_DUTCH,
                LanguageId::Spanish => IDM_LANG_SPANISH,
                LanguageId::French => IDM_LANG_FRENCH,
                LanguageId::German => IDM_LANG_GERMAN,
                LanguageId::Japanese => IDM_LANG_JAPANESE,
                LanguageId::Korean => IDM_LANG_KOREAN,
                LanguageId::SimplifiedChinese => IDM_LANG_SIMPLIFIED_CHINESE,
                LanguageId::TraditionalChinese => IDM_LANG_TRADITIONAL_CHINESE,
                LanguageId::Russian => IDM_LANG_RUSSIAN,
                LanguageId::PortugueseBrazil => IDM_LANG_PORTUGUESE_BRAZIL,
            };
            let label_str = native_interop::wide_str(language.native_name());
            let flags = if language_override == Some(language) {
                MF_CHECKED
            } else {
                MENU_ITEM_FLAGS(0)
            };
            let _ = AppendMenuW(
                language_menu,
                flags,
                id as usize,
                PCWSTR::from_raw(label_str.as_ptr()),
            );
        }

        let language_label = native_interop::wide_str(strings.language);
        let _ = AppendMenuW(
            settings_menu,
            MF_POPUP,
            language_menu.0 as usize,
            PCWSTR::from_raw(language_label.as_ptr()),
        );

        let _ = AppendMenuW(settings_menu, MF_SEPARATOR, 0, PCWSTR::null());

        let version_label =
            version_action_label(strings, language, install_channel, &update_status);
        let version_str = native_interop::wide_str(&version_label);
        let version_flags = if matches!(
            update_status,
            UpdateStatus::Checking | UpdateStatus::Applying
        ) {
            MF_GRAYED
        } else {
            MENU_ITEM_FLAGS(0)
        };
        let _ = AppendMenuW(
            settings_menu,
            version_flags,
            IDM_VERSION_ACTION as usize,
            PCWSTR::from_raw(version_str.as_ptr()),
        );

        let settings_label = native_interop::wide_str(strings.settings);
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            settings_menu.0 as usize,
            PCWSTR::from_raw(settings_label.as_ptr()),
        );

        let widget_label = native_interop::wide_str(strings.show_widget);
        let widget_flags = if widget_visible {
            MF_CHECKED
        } else {
            MENU_ITEM_FLAGS(0)
        };
        let _ = AppendMenuW(
            menu,
            widget_flags,
            tray_icon::IDM_TOGGLE_WIDGET as usize,
            PCWSTR::from_raw(widget_label.as_ptr()),
        );

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let exit_str = native_interop::wide_str(strings.exit);
        let _ = AppendMenuW(
            menu,
            MENU_ITEM_FLAGS(0),
            2,
            PCWSTR::from_raw(exit_str.as_ptr()),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

/// Paint for non-embedded fallback (normal WM_PAINT path)
fn paint(hdc: HDC, hwnd: HWND) {
    let (
        is_dark,
        language,
        display_mode,
        stretch_single_row,
        accent_color,
        antigravity_color,
        strings,
        session_pct,
        session_text,
        weekly_pct,
        weekly_text,
        codex_session_pct,
        codex_session_text,
        codex_weekly_pct,
        codex_weekly_text,
        antigravity_session_pct,
        antigravity_session_text,
        antigravity_weekly_pct,
        antigravity_weekly_text,
        show_claude_code,
        show_codex,
        show_antigravity,
        usage_rows,
    ) = {
        let state = lock_state();
        match state.as_ref() {
            Some(s) => (
                s.is_dark,
                s.language,
                s.display_mode,
                s.stretch_single_row,
                s.accent_color,
                s.antigravity_color,
                s.language.strings(),
                s.session_percent,
                s.session_text.clone(),
                s.weekly_percent,
                s.weekly_text.clone(),
                s.codex_session_percent,
                s.codex_session_text.clone(),
                s.codex_weekly_percent,
                s.codex_weekly_text.clone(),
                s.antigravity_session_percent,
                s.antigravity_session_text.clone(),
                s.antigravity_weekly_percent,
                s.antigravity_weekly_text.clone(),
                s.show_claude_code,
                s.show_codex,
                s.show_antigravity,
                s.usage_rows(),
            ),
            None => return,
        }
    };

    let accent = claude_accent_color();
    let codex_accent = codex_accent_color(is_dark, accent_color);
    let antigravity_accent = antigravity_bar_color(antigravity_color);
    let track = if is_dark {
        Color::from_hex("#444444")
    } else {
        Color::from_hex("#AAAAAA")
    };
    let text_color = if is_dark {
        Color::from_hex("#888888")
    } else {
        Color::from_hex("#404040")
    };
    let bg_color = if is_dark {
        Color::from_hex("#1C1C1C")
    } else {
        Color::from_hex("#F3F3F3")
    };

    unsafe {
        let mut client_rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut client_rect);
        let width = client_rect.right - client_rect.left;
        let height = client_rect.bottom - client_rect.top;

        if width <= 0 || height <= 0 {
            return;
        }

        let mem_dc = CreateCompatibleDC(hdc);
        let mem_bmp = CreateCompatibleBitmap(hdc, width, height);
        let old_bmp = SelectObject(mem_dc, mem_bmp);

        paint_content(
            mem_dc,
            width,
            height,
            is_dark,
            &bg_color,
            &text_color,
            &accent,
            &track,
            language,
            display_mode,
            stretch_single_row,
            accent_color,
            strings,
            session_pct,
            &session_text,
            weekly_pct,
            &weekly_text,
            codex_session_pct,
            &codex_session_text,
            codex_weekly_pct,
            &codex_weekly_text,
            antigravity_session_pct,
            &antigravity_session_text,
            antigravity_weekly_pct,
            &antigravity_weekly_text,
            show_claude_code,
            show_codex,
            show_antigravity,
            usage_rows,
            &codex_accent,
            &antigravity_accent,
            antigravity_color,
        );

        let _ = BitBlt(hdc, 0, 0, width, height, mem_dc, 0, 0, SRCCOPY);

        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(mem_bmp);
        let _ = DeleteDC(mem_dc);
    }
}

/// A common gutter works when each visible service has the same periods.
fn shared_period_labels(enabled: [bool; 3], periods: [[bool; 2]; 3]) -> Option<[bool; 2]> {
    let mut visible = periods.into_iter().zip(enabled)
        .filter_map(|(periods, enabled)| (enabled && periods != [false; 2]).then_some(periods));
    let first = visible.next()?;
    visible.all(|periods| periods == first).then_some(first)
}

fn quota_row_rect(height: i32, periods: [bool; 2], row: usize, stretch: bool) -> (i32, i32) {
    let regular_height = sc(SEGMENT_H);
    if periods == [true; 2] {
        let weekly_y = height - sc(5) - regular_height;
        let y = if row == 0 { weekly_y - sc(10) - regular_height } else { weekly_y };
        (y, regular_height)
    } else {
        let bar_height = if stretch { sc(STRETCHED_SEGMENT_H) } else { regular_height };
        ((height - bar_height) / 2, bar_height)
    }
}

fn draw_quota_period(hdc: HDC, x: i32, y: i32, width: i32, height: i32, label: &str, color: &Color) {
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut rect = RECT { left: x, top: y, right: x + width, bottom: y + height };
    unsafe {
        let _ = SetTextColor(hdc, COLORREF(color.to_colorref()));
        let _ = DrawTextW(hdc, &mut text, &mut rect, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    }
}

fn paint_rainbow_fill(hdc: HDC, bounds: RECT, width: i32, radius: i32, bar_x: i32, bar_width: i32) {
    if width <= 0 {
        return;
    }
    const COLORS: [[i32; 3]; 4] = [[234, 67, 53], [251, 188, 5], [52, 168, 83], [66, 133, 244]];
    unsafe {
        let region = CreateRoundRectRgn(
            bounds.left, bounds.top, bounds.right + 1, bounds.bottom + 1, radius * 2, radius * 2,
        );
        let _ = SelectClipRgn(hdc, region);
        for x in bounds.left..bounds.left + width {
            let pos = (x - bar_x) as f64 * 3.0 / (bar_width - 1).max(1) as f64;
            let i = (pos as usize).min(2);
            let mix = |channel: usize| {
                let a = COLORS[i][channel];
                let b = COLORS[i + 1][channel];
                (a as f64 + (b - a) as f64 * (pos - i as f64)).round() as u32
            };
            let brush = CreateSolidBrush(COLORREF(mix(0) | mix(1) << 8 | mix(2) << 16));
            FillRect(hdc, &RECT { left: x, right: x + 1, ..bounds }, brush);
            let _ = DeleteObject(brush);
        }
        let _ = SelectClipRgn(hdc, HRGN::default());
        let _ = DeleteObject(region);
    }
}

fn draw_usage_bar(
    hdc: HDC,
    bar_x: i32,
    y: i32,
    bar_height: i32,
    segment_count: i32,
    percent: f64,
    text: &str,
    accent: &Color,
    track: &Color,
    text_color: &Color,
    text_width: i32,
    segmented: bool,
    rainbow: bool,
) {
    let seg_w = sc(SEGMENT_W);
    let seg_gap = sc(SEGMENT_GAP);
    let corner_r = sc(CORNER_RADIUS);

    unsafe {
        let percent_clamped = percent.clamp(0.0, 100.0);
        let segment_percent = 100.0 / segment_count as f64;
        let bar_width = segment_count * (seg_w + seg_gap) - seg_gap;

        if segmented {
            for i in 0..segment_count {
                let seg_x = bar_x + i * (seg_w + seg_gap);
                let seg_start = (i as f64) * segment_percent;
                let seg_end = seg_start + segment_percent;

                let seg_rect = RECT {
                    left: seg_x,
                    top: y,
                    right: seg_x + seg_w,
                    bottom: y + bar_height,
                };

                if rainbow {
                    draw_rounded_rect(hdc, &seg_rect, track, corner_r);
                    let fraction = ((percent_clamped - seg_start) / segment_percent).clamp(0.0, 1.0);
                    let fill = if percent_clamped >= seg_end { seg_w } else { (seg_w as f64 * fraction) as i32 };
                    paint_rainbow_fill(hdc, seg_rect, fill, corner_r, bar_x, bar_width);
                } else if percent_clamped >= seg_end {
                    draw_rounded_rect(hdc, &seg_rect, accent, corner_r);
                } else if percent_clamped <= seg_start {
                    draw_rounded_rect(hdc, &seg_rect, track, corner_r);
                } else {
                    draw_rounded_rect(hdc, &seg_rect, track, corner_r);
                    let fraction = (percent_clamped - seg_start) / segment_percent;
                    let fill_width = (seg_w as f64 * fraction) as i32;
                    if fill_width > 0 {
                        let fill_rect = RECT {
                            left: seg_x,
                            top: y,
                            right: seg_x + fill_width,
                            bottom: y + bar_height,
                        };
                        let rgn = CreateRoundRectRgn(
                            seg_rect.left,
                            seg_rect.top,
                            seg_rect.right + 1,
                            seg_rect.bottom + 1,
                            corner_r * 2,
                            corner_r * 2,
                        );
                        let _ = SelectClipRgn(hdc, rgn);
                        let brush = CreateSolidBrush(COLORREF(accent.to_colorref()));
                        FillRect(hdc, &fill_rect, brush);
                        let _ = DeleteObject(brush);
                        let _ = SelectClipRgn(hdc, HRGN::default());
                        let _ = DeleteObject(rgn);
                    }
                }
            }
        } else {
            let bar_rect = RECT {
                left: bar_x,
                top: y,
                right: bar_x + segment_count * (seg_w + seg_gap) - seg_gap,
                bottom: y + bar_height,
            };
            draw_rounded_rect(hdc, &bar_rect, track, bar_height / 2);
            let fill_width = ((bar_rect.right - bar_x) as f64 * percent_clamped / 100.0).round() as i32;
            if rainbow {
                paint_rainbow_fill(hdc, bar_rect, fill_width, bar_height / 2, bar_x, bar_width);
            } else if fill_width > 0 {
                let fill_rect = RECT {
                    right: bar_x + fill_width,
                    ..bar_rect
                };
                let rgn = CreateRoundRectRgn(
                    bar_rect.left,
                    bar_rect.top,
                    bar_rect.right + 1,
                    bar_rect.bottom + 1,
                    bar_height,
                    bar_height,
                );
                let _ = SelectClipRgn(hdc, rgn);
                let brush = CreateSolidBrush(COLORREF(accent.to_colorref()));
                FillRect(hdc, &fill_rect, brush);
                let _ = DeleteObject(brush);
                let _ = SelectClipRgn(hdc, HRGN::default());
                let _ = DeleteObject(rgn);
            }
        }

        let text_x = bar_x + segment_count * (seg_w + seg_gap) - seg_gap + sc(BAR_RIGHT_MARGIN);
        let mut text_wide: Vec<u16> = text.encode_utf16().collect();
        let mut text_rect = RECT {
            left: text_x,
            top: y,
            right: text_x + sc(text_width),
            bottom: y + bar_height,
        };
        let _ = SetTextColor(hdc, COLORREF(text_color.to_colorref()));
        let _ = DrawTextW(
            hdc,
            &mut text_wide,
            &mut text_rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
    }
}

fn draw_rounded_rect(hdc: HDC, rect: &RECT, color: &Color, radius: i32) {
    unsafe {
        let brush = CreateSolidBrush(COLORREF(color.to_colorref()));
        let rgn = CreateRoundRectRgn(
            rect.left,
            rect.top,
            rect.right + 1,
            rect.bottom + 1,
            radius * 2,
            radius * 2,
        );
        let _ = FillRgn(hdc, rgn, brush);
        let _ = DeleteObject(rgn);
        let _ = DeleteObject(brush);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_periods_use_local_labels_and_single_rows_stay_centered() {
        let week_only = [false, true];
        let short_only = [true, false];
        let both = [true; 2];
        let hidden = [false; 2];
        let enabled = [true, true, false];
        assert_eq!(shared_period_labels(enabled, [week_only, both, hidden]), None);
        assert_eq!(shared_period_labels(enabled, [short_only, week_only, hidden]), None);
        assert_eq!(shared_period_labels(enabled, [week_only; 3]), Some(week_only));
        assert_eq!(shared_period_labels(enabled, [both; 3]), Some(both));

        let height = sc(WIDGET_HEIGHT);
        for (periods, row) in [(week_only, 1), (short_only, 0)] {
            let original = quota_row_rect(height, periods, row, false);
            let stretched = quota_row_rect(height, periods, row, true);
            assert_eq!(original.1, sc(SEGMENT_H));
            assert_eq!(stretched.1, sc(STRETCHED_SEGMENT_H));
            assert!(stretched.1 > original.1);
            for (top, bar_height) in [original, stretched] {
                assert!((2 * top + bar_height - height).abs() <= 1);
            }
        }
        assert_eq!(quota_row_rect(height, both, 0, true), quota_row_rect(height, both, 0, false));
        assert_eq!(quota_row_rect(height, both, 1, true), quota_row_rect(height, both, 1, false));
    }

    #[test]
    fn antigravity_blue_is_independent_from_codex_blue() {
        assert_eq!(antigravity_bar_color(AntigravityColor::Blue).to_colorref(),
            Color::from_hex("#93A9D1").to_colorref());
        for (dark, text) in [(true, "#8AB4F8"), (false, "#1967D2")] {
            assert_eq!(codex_accent_color(dark, AccentColor::Blue).to_colorref(),
                Color::from_hex("#4285F4").to_colorref());
            assert_eq!(codex_usage_text_color(dark, AccentColor::Blue).to_colorref(),
                Color::from_hex(text).to_colorref());
        }
    }

    #[test]
    fn service_short_windows_follow_independent_preferences_and_availability() {
        let enabled = [false, true, true];
        for codex in [false, true] {
            for antigravity in [false, true] {
                let preferred = [false, codex, antigravity];
                assert_eq!(short_rows(enabled, preferred, [true; 3]), preferred);
                assert_eq!(short_rows(enabled, preferred, [true, false, true]), [false, false, antigravity]);
                assert_eq!(short_rows(enabled, preferred, [true, true, false]), [false, codex, false]);
            }
        }
        let settings = normalize_settings(SettingsFile {
            show_session_window: false,
            ..SettingsFile::default()
        });
        assert_eq!(settings.show_codex_session, Some(false));
        assert_eq!(settings.show_antigravity_session, Some(false));
        let changed = SettingsFile {
            show_antigravity_session: Some(true),
            antigravity_color: AntigravityColor::Rainbow,
            ..settings
        };
        let reloaded = normalize_settings(serde_json::from_str(
            &serde_json::to_string(&changed).unwrap()
        ).unwrap());
        assert_eq!(reloaded.show_codex_session, Some(false));
        assert_eq!(reloaded.show_antigravity_session, Some(true));
        assert_eq!(reloaded.antigravity_color, AntigravityColor::Rainbow);
    }

    #[test]
    fn slow_clock_lookup_does_not_block_layout_and_retries_missing_clock() {
        use std::sync::mpsc::{channel, TrySendError};
        let (started, calls) = channel();
        let (release, blocked) = channel();
        let mut count = 0;
        let refresh = spawn_clock_worker(move || {
            count += 1;
            started.send((count, std::thread::current().id())).unwrap();
            if count == 1 {
                blocked.recv().unwrap();
                return false;
            }
            true
        });
        let timeout = Duration::from_secs(5);
        refresh.try_send(()).unwrap();
        let (first, worker) = calls.recv_timeout(timeout).unwrap();
        assert_eq!(first, 1);
        assert_ne!(worker, std::thread::current().id());
        refresh.try_send(()).unwrap();
        assert!(matches!(refresh.try_send(()), Err(TrySendError::Full(()))));
        release.send(()).unwrap();
        assert_eq!(calls.recv_timeout(timeout).unwrap(), (2, worker)); // retry
        assert_eq!(calls.recv_timeout(timeout).unwrap(), (3, worker)); // queued event
    }

    #[test]
    fn taskbar_recovery_detects_parent_drift_and_preserves_a_temporary_fallback() {
        unsafe {
            let class = native_interop::wide_str("STATIC");
            let create = |parent: HWND| CreateWindowExW(
                WINDOW_EX_STYLE(0), PCWSTR::from_raw(class.as_ptr()), PCWSTR::null(),
                if parent == HWND::default() { WS_POPUP } else { WS_CHILD },
                0, 0, 10, 10, parent, HMENU::default(), HINSTANCE::default(), None,
            ).unwrap();
            let original = create(HWND::default());
            let other = create(HWND::default());
            let child = create(original);
            let unchanged = taskbar_attachment_changed(child, Some(original), original);
            let _ = SetParent(child, other);
            let drifted = taskbar_attachment_changed(child, Some(original), original);
            let original_still_exists = IsWindow(original).as_bool();
            let preferred_changed = taskbar_attachment_changed(child, Some(other), original);
            let taskbars = [other, original].map(|hwnd| native_interop::TaskbarWindow {
                hwnd, rect: RECT::default(),
            });
            let fallback = recovery_taskbar_index(
                &taskbars, Some(original), 0, Some(r"\\.\DISPLAY_NOT_CONNECTED"),
            );
            let _ = SetParent(child, original);
            let restored = taskbar_attachment_changed(child, Some(original), original);
            let _ = DestroyWindow(child);
            let _ = DestroyWindow(original);
            let _ = DestroyWindow(other);

            assert!(!unchanged);
            assert!(original_still_exists && drifted);
            assert!(preferred_changed);
            assert_eq!(fallback, Some(1));
            assert_eq!(recovery_taskbar_index(&[], None, 0, None), None);
            assert!(!restored);
        }
    }

    #[test]
    fn display_mode_survives_settings_reload_without_changing_language_or_visible_rows() {
        let mut settings: SettingsFile = serde_json::from_str(&test_settings_json("zh-CN")).unwrap();
        assert_eq!(settings.display_mode, DisplayMode::SegmentedCountdown);
        assert_eq!(settings.accent_color, AccentColor::Theme);
        assert_eq!(settings.taskbar_device, None);
        settings.taskbar_device = Some(r"\\.\DISPLAY5".to_string());
        for mode in DisplayMode::ALL {
            settings.display_mode = mode;
            settings.show_session_window = false;
            for color in AccentColor::ALL {
                settings.accent_color = color;
                let saved = serde_json::to_string(&settings).unwrap();
                let restored: SettingsFile = serde_json::from_str(&saved).unwrap();
                assert_eq!(restored.display_mode, mode);
                assert_eq!(restored.accent_color, color);
                assert_eq!(restored.taskbar_device.as_deref(), Some(r"\\.\DISPLAY5"));
                assert_eq!(restored.language.as_deref(), Some("zh-CN"));
                assert!(!restored.show_session_window);
                assert!(restored.show_weekly_window);
            }
        }
    }

    #[test]
    fn bar_balance_decreases_as_usage_increases() {
        assert_eq!(usage_percent_for_display(0.0), 100.0);
        assert_eq!(usage_percent_for_display(25.0), 75.0);
        assert_eq!(usage_percent_for_display(100.0), 0.0);
    }

    #[test]
    fn service_tooltip_combines_visible_quota_rows() {
        assert_eq!(
            service_tooltip(
                "Codex",
                "剩余13% 19:04重置",
                "剩余86% 07/18重置",
                true,
                true
            ),
            "Codex: 5h 剩余13% 19:04重置 | 7d 剩余86% 07/18重置"
        );
        assert_eq!(
            service_tooltip("Claude Code", "13%", "86%", false, true),
            "Claude Code: 7d 86%"
        );
    }

    #[test]
    fn unavailable_claude_cli_has_an_explicit_menu_label() {
        assert_eq!(
            claude_code_menu_label(
                LanguageId::SimplifiedChinese.strings(),
                LanguageId::SimplifiedChinese,
                false,
            ),
            "Claude Code（需登录 CLI）"
        );
        assert_eq!(
            claude_code_menu_label(LanguageId::English.strings(), LanguageId::English, true),
            "Claude Code"
        );
    }

    fn test_settings_json(language: &str) -> String {
        format!(
            r#"{{
  "tray_offset": 321,
  "taskbar_index": 1,
  "poll_interval_ms": 60000,
  "language": "{language}",
  "widget_visible": true,
  "show_claude_code": false,
  "show_codex": true,
  "show_antigravity": false
}}"#
        )
    }

    #[test]
    fn antigravity_reset_refresh_is_opt_in_and_independent_of_periodic_refresh() {
        let mut settings: SettingsFile = serde_json::from_str(&test_settings_json("zh-CN")).unwrap();
        assert!(!settings.antigravity_refresh_on_reset);
        for periodic in [false, true] {
            settings.antigravity_auto_refresh = periodic;
            settings.antigravity_refresh_on_reset = true;
            let saved = serde_json::to_string(&settings).unwrap();
            let loaded: SettingsFile = serde_json::from_str(&saved).unwrap();
            assert!(loaded.antigravity_refresh_on_reset);
            assert_eq!(loaded.antigravity_auto_refresh, periodic);
        }
    }

    #[test]
    fn loads_legacy_settings_when_new_path_is_missing() {
        let base = std::env::temp_dir().join(format!(
            "codex-usage-settings-test-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        let current = base.join("CodexUsage").join("settings.json");
        let legacy = base.join("ClaudeCodeUsageMonitor").join("settings.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, test_settings_json("zh-CN")).unwrap();

        let (settings, migrated) = load_settings_from_paths(&current, &legacy).unwrap();

        assert!(migrated);
        assert_eq!(settings.tray_offset, 321);
        assert_eq!(settings.poll_interval_ms, 60_000);
        assert_eq!(settings.language.as_deref(), Some("zh-CN"));
        assert!(settings.show_codex);
        assert!(!settings.show_claude_code);
        assert!(settings.show_session_window);
        assert!(settings.show_weekly_window);
        assert_eq!(settings.alert_threshold_percent, 0);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn new_settings_take_precedence_over_legacy_settings() {
        let base = std::env::temp_dir().join(format!(
            "codex-usage-settings-precedence-test-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        let current = base.join("CodexUsage").join("settings.json");
        let legacy = base.join("ClaudeCodeUsageMonitor").join("settings.json");
        std::fs::create_dir_all(current.parent().unwrap()).unwrap();
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&current, test_settings_json("en")).unwrap();
        std::fs::write(&legacy, test_settings_json("zh-CN")).unwrap();

        let (settings, migrated) = load_settings_from_paths(&current, &legacy).unwrap();

        assert!(!migrated);
        assert_eq!(settings.language.as_deref(), Some("en"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn startup_migration_only_writes_when_legacy_exists_without_current_entry() {
        assert!(should_write_migrated_startup(true, false));
        assert!(!should_write_migrated_startup(false, false));
        assert!(!should_write_migrated_startup(true, true));
        assert!(!should_write_migrated_startup(false, true));
    }

    #[test]
    fn displays_distinct_transient_error_categories() {
        assert_eq!(
            poll_error_display_label(
                poller::PollError::NetworkUnavailable,
                LanguageId::SimplifiedChinese,
            ),
            "网络"
        );
        assert_eq!(
            poll_error_display_label(
                poller::PollError::RateLimited,
                LanguageId::SimplifiedChinese,
            ),
            "限流"
        );
        assert_eq!(
            poll_error_display_label(poller::PollError::ServerError, LanguageId::English),
            "5XX"
        );
        assert_eq!(
            poll_error_display_label(poller::PollError::RequestFailed, LanguageId::English),
            "ERR"
        );
    }

    #[test]
    fn normalizes_usage_display_and_alert_settings() {
        let settings = normalize_settings(SettingsFile {
            show_session_window: false,
            show_weekly_window: false,
            alert_threshold_percent: 17,
            notified_quota_windows: vec!["codex:weekly:1".into(), "codex:weekly:1".into()],
            ..SettingsFile::default()
        });

        assert_eq!(settings.show_codex_session, Some(true));
        assert!(!settings.show_weekly_window);
        assert_eq!(settings.alert_threshold_percent, 0);
        assert_eq!(settings.notified_quota_windows.len(), 1);
    }

    #[test]
    fn unavailable_claude_cli_is_disabled_without_disabling_codex() {
        let settings = SettingsFile {
            show_claude_code: true,
            show_codex: false,
            show_antigravity: false,
            ..SettingsFile::default()
        };

        let (settings, changed) = apply_claude_code_availability(settings, false);

        assert!(changed);
        assert!(!settings.show_claude_code);
        assert!(settings.show_codex);
    }

    #[test]
    fn formats_precise_local_reset_time() {
        let local = SYSTEMTIME {
            wYear: 2026,
            wMonth: 7,
            wDay: 17,
            wHour: 18,
            wMinute: 30,
            ..Default::default()
        };
        assert_eq!(format_local_system_time(local), "2026-07-17 18:30");
        assert_eq!(format_precise_reset_time(None), None);
    }

    #[test]
    fn low_quota_alert_is_deduplicated_until_reset_window_changes() {
        let mut alerts = Vec::new();
        let mut notified = BTreeSet::new();
        let first_reset = UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        let first = crate::models::UsageSection {
            percentage: 85.0,
            resets_at: Some(first_reset),
            ..crate::models::UsageSection::new(0.0, None)
        };

        append_quota_alert(
            &mut alerts,
            &mut notified,
            20,
            LanguageId::SimplifiedChinese,
            tray_icon::TrayIconKind::Codex,
            "codex",
            "Codex",
            "session",
            "5小时",
            &first,
        );
        append_quota_alert(
            &mut alerts,
            &mut notified,
            20,
            LanguageId::SimplifiedChinese,
            tray_icon::TrayIconKind::Codex,
            "codex",
            "Codex",
            "session",
            "5小时",
            &first,
        );
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].message.contains("仅剩 15%"));

        let next = crate::models::UsageSection {
            percentage: 90.0,
            resets_at: Some(first_reset + Duration::from_secs(18_000)),
            ..crate::models::UsageSection::new(0.0, None)
        };
        append_quota_alert(
            &mut alerts,
            &mut notified,
            20,
            LanguageId::SimplifiedChinese,
            tray_icon::TrayIconKind::Codex,
            "codex",
            "Codex",
            "session",
            "5小时",
            &next,
        );
        assert_eq!(alerts.len(), 2);
        assert_eq!(notified.len(), 1);
    }
}
