use std::fs;
use std::io::{self, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;

use crate::models::{UsageData, UsageSection};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaError {
    MissingCli,
    OldCli,
    NotSignedIn,
    Unavailable,
    Invalid,
    NoGeminiQuota,
}

#[derive(Default)]
pub struct RefreshState {
    pub in_flight: bool,
    last_attempt: Option<SystemTime>,
    pub last_success: Option<(SystemTime, UsageData)>,
    pub error: Option<QuotaError>,
}

impl RefreshState {
    pub fn begin(&mut self, now: SystemTime) -> bool {
        if self.in_flight {
            return false;
        }
        self.in_flight = true;
        self.last_attempt = Some(now);
        true
    }

    pub fn reset_due(&self, now: SystemTime) -> bool {
        let (Some(quota), Some(attempt)) = (self.quota(), self.last_attempt) else {
            return false;
        };
        // A failed query or an unchanged reset time must not trigger a loop.
        !self.in_flight && [&quota.session, &quota.weekly].into_iter().any(|section| {
            section.present && section.resets_at.is_some_and(|reset| attempt < reset && reset <= now)
        })
    }

    pub fn finish(&mut self, result: Result<UsageData, QuotaError>, now: SystemTime) {
        self.in_flight = false;
        match result {
            Ok(quota) => {
                self.last_success = Some((now, quota));
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub fn quota(&self) -> Option<&UsageData> {
        self.last_success.as_ref().map(|(_, data)| data)
    }
}

pub fn query() -> Result<UsageData, QuotaError> {
    let cli = find_cli().ok_or(QuotaError::MissingCli)?;
    let version = run_command(&cli, &["--version"], Duration::from_secs(5))?;
    if !version.status.success() {
        return Err(QuotaError::Unavailable);
    }
    require_supported_version(&version.stdout)?;
    let result = run_command(&cli, &["usage", "--json"], Duration::from_secs(30))?;
    if !result.status.success() {
        return Err(command_error(&result.stdout, &result.stderr));
    }
    parse(&result.stdout)
}

fn find_cli() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let from_path = std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("agy.exe"))
        .find(|file| file.is_file());
    from_path
        .or_else(|| {
            let file = dirs::data_local_dir()?.join("agy/bin/agy.exe");
            file.is_file().then_some(file)
        })
        .or_else(|| {
            let file = dirs::home_dir()?.join(".gemini/bin/agy.exe");
            file.is_file().then_some(file)
        })
}

fn require_supported_version(bytes: &[u8]) -> Result<(), QuotaError> {
    let text = std::str::from_utf8(bytes).map_err(|_| QuotaError::Invalid)?;
    let version = text.split_whitespace().find_map(|part| {
        let part = part.trim_start_matches('v').split('+').next()?;
        let core = part.split('-').next()?;
        let components = core.split('.').map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>().ok()?;
        let version: [u32; 3] = components.try_into().ok()?;
        Some((version, part.contains('-')))
    }).ok_or(QuotaError::Invalid)?;
    if version.0 < [1, 5, 22] || version == ([1, 5, 22], true) {
        Err(QuotaError::OldCli)
    } else {
        Ok(())
    }
}

struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn read_pipe(pipe: impl Read + Send + 'static) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    const MAX_OUTPUT: u64 = 256 * 1024;
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe.take(MAX_OUTPUT + 1).read_to_end(&mut bytes).and_then(|len| {
            if len as u64 > MAX_OUTPUT {
                Err(io::Error::new(io::ErrorKind::InvalidData, "quota output too large"))
            } else {
                Ok(bytes)
            }
        });
        let _ = send.send(result);
    });
    receive
}

fn run_command(cli: &Path, args: &[&str], timeout: Duration) -> Result<Output, QuotaError> {
    let mut child = Command::new(cli)
        .args(args)
        .current_dir(std::env::temp_dir())
        // The CLI's detached updater can open its own console on Windows.
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| QuotaError::Unavailable)?;
    let stdout = read_pipe(child.stdout.take().expect("piped stdout"));
    let stderr = read_pipe(child.stderr.take().expect("piped stderr"));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(QuotaError::Unavailable);
            }
        }
    };
    let receive = |pipe: mpsc::Receiver<io::Result<Vec<u8>>>| {
        pipe.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| QuotaError::Unavailable)?
            .map_err(|_| QuotaError::Invalid)
    };
    Ok(Output { status, stdout: receive(stdout)?, stderr: receive(stderr)? })
}

fn command_error(stdout: &[u8], stderr: &[u8]) -> QuotaError {
    let auth_message = |bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
        ["not logged in", "not signed in", "not authenticated", "please log in",
         "please sign in", "authentication required", "login required", "sign-in required",
         "no credentials", "no authentication", "unauthenticated", "run agy to sign in"]
            .iter().any(|reason| text.contains(reason))
    };
    if auth_message(stdout) || auth_message(stderr) {
        QuotaError::NotSignedIn
    } else {
        QuotaError::Unavailable
    }
}

#[derive(Deserialize)]
struct Response {
    status: String,
    command: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct UsageCommand {
    name: String,
    data: Quota,
}

#[derive(Deserialize)]
struct Quota {
    groups: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
struct Bucket {
    id: String,
    window: String,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

fn parse(bytes: &[u8]) -> Result<UsageData, QuotaError> {
    let response: Response = serde_json::from_slice(bytes).map_err(|_| QuotaError::Invalid)?;
    if response.status != "SUCCESS" {
        return Err(command_error(bytes, b""));
    }
    let cmd: UsageCommand = serde_json::from_value(response.command.ok_or(QuotaError::Invalid)?)
        .map_err(|_| QuotaError::Invalid)?;
    if cmd.name != "usage" {
        return Err(QuotaError::Invalid);
    }
    let mut usage = UsageData::default();
    for bucket in cmd.data.groups.into_iter().flat_map(|group| group.buckets) {
        if bucket.disabled || !bucket.id.starts_with("gemini-") {
            continue;
        }
        let slot = match bucket.window.as_str() {
            "5h" => &mut usage.session,
            "weekly" => &mut usage.weekly,
            _ => continue,
        };
        let Some(remaining) = bucket.remaining_fraction.filter(|v| (0.0..=1.0).contains(v)) else {
            continue;
        };
        let used = (1.0 - remaining) * 100.0;
        if !slot.present || used > slot.percentage {
            let reset = bucket.reset_time.as_deref().and_then(parse_reset_time);
            *slot = UsageSection::new(used, reset);
            slot.valid_until = reset;
        }
    }
    if usage.session.present || usage.weekly.present {
        Ok(usage)
    } else {
        Err(QuotaError::NoGeminiQuota)
    }
}

fn parse_reset_time(value: &str) -> Option<SystemTime> {
    let (_, clock) = value.split_once('T')?;
    let Some(index) = clock.find(['+', '-']) else {
        return crate::poller::parse_iso8601(Some(value));
    };
    let (base, offset) = value.split_at(value.len() - clock.len() + index);
    let (hours, minutes) = offset[1..].split_once(':')?;
    let hours: u64 = hours.parse().ok().filter(|&hours| hours < 24)?;
    let minutes: u64 = minutes.parse().ok().filter(|&minutes| minutes < 60)?;
    let adjustment = Duration::from_secs(hours * 3600 + minutes * 60);
    let local = crate::poller::parse_iso8601(Some(base))?;
    if offset.starts_with('+') {
        local.checked_sub(adjustment)
    } else {
        local.checked_add(adjustment)
    }
}

/// Only the known manifest created by this same installation is retired.
pub fn remove_owned_sidecar_manifest() -> io::Result<()> {
    let Some(home) = dirs::home_dir() else { return Ok(()) };
    let path = home.join(".gemini/config/sidecars/codex-usage-quota/sidecar.json");
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !meta.is_file() || meta.len() > 4096 {
        return Ok(());
    }
    let executable = std::env::current_exe()?;
    if owns_legacy_manifest(&fs::read(&path)?, &executable) {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn owns_legacy_manifest(bytes: &[u8], executable: &Path) -> bool {
    let expected = serde_json::json!({
        "display_name": "Codex Usage Quota",
        "description": "Reads Gemini quota for the Codex Usage taskbar widget.",
        "command": executable,
        "args": ["--antigravity-sidecar"],
        "restart_policy": "on-failure",
        "has_web_ui": false
    });
    serde_json::from_slice::<serde_json::Value>(bytes).is_ok_and(|manifest| manifest == expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::UNIX_EPOCH;

    fn sample(buckets: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "status": "SUCCESS", "command": {"name":"usage","data":{"groups":[{"buckets":buckets}]}}
        })).unwrap()
    }

    #[test]
    fn reads_actual_windows_and_keeps_full_and_zero_quota_distinct_from_absence() {
        let weekly = json!({"id":"gemini-weekly","window":"weekly","remaining_fraction":0,
            "reset_time":"2026-12-13T11:49:57+08:00"});
        let week_only = parse(&sample(json!([weekly]))).unwrap();
        assert!(!week_only.session.present && week_only.weekly.present);
        assert_eq!(week_only.weekly.percentage, 100.0);
        assert_eq!(week_only.weekly.resets_at, Some(UNIX_EPOCH + Duration::from_secs(1797133797)));
        let both = parse(&sample(json!([
            weekly,
            {"id":"3p-weekly","window":"weekly","remaining_fraction":0.1},
            {"id":"gemini-day","window":"daily","remaining_fraction":0},
            {"id":"gemini-5h","window":"5h","remaining_fraction":1}
        ]))).unwrap();
        assert!(both.session.present && both.weekly.present);
        assert_eq!(both.session.percentage, 0.0);
        assert_eq!(both.weekly.percentage, 100.0);
    }

    #[test]
    fn concurrent_refreshes_share_one_request_and_failure_preserves_the_last_sample() {
        let now = UNIX_EPOCH + Duration::from_secs(100);
        let mut state = RefreshState::default();
        assert!(state.begin(now));
        assert!(!state.begin(now));
        let quota = parse(&sample(json!([{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.5}]))).unwrap();
        state.finish(Ok(quota), now);
        assert!(state.begin(now));
        assert!(!state.begin(now));
        state.finish(Err(QuotaError::Unavailable), now + Duration::from_secs(60));
        assert_eq!(state.last_success.as_ref().unwrap().0, now);
        assert_eq!(state.quota().unwrap().weekly.percentage, 50.0);
        assert_eq!(state.error, Some(QuotaError::Unavailable));
        assert!(state.begin(now + Duration::from_secs(61)));
    }

    #[test]
    fn reset_refresh_fires_once_per_boundary_even_after_failure_or_sleep() {
        let start = UNIX_EPOCH;
        let short = start + Duration::from_secs(5 * 3600);
        let week = start + Duration::from_secs(7 * 86400);
        let mut state = RefreshState::default();
        assert!(!state.reset_due(start));
        assert!(state.begin(start));
        let quota = UsageData {
            session: UsageSection::new(40.0, Some(short)),
            weekly: UsageSection::new(20.0, Some(week)),
        };
        state.finish(Ok(quota), start);
        assert!(!state.reset_due(short - Duration::from_secs(1)));
        assert!(state.reset_due(short));
        assert!(state.begin(short));
        state.finish(Err(QuotaError::Unavailable), short);
        assert!(!state.reset_due(short + Duration::from_secs(60)));
        let wake = week + Duration::from_secs(300);
        assert!(state.reset_due(wake));
        assert!(state.begin(wake));
        state.finish(Ok(state.quota().unwrap().clone()), wake);
        assert!(!state.reset_due(wake));
    }

    #[test]
    fn simultaneous_resets_share_an_in_flight_query_and_follow_the_next_window() {
        let start = UNIX_EPOCH;
        let reset = start + Duration::from_secs(60);
        let next = reset + Duration::from_secs(86400);
        let mut state = RefreshState::default();
        assert!(state.begin(start));
        let both = UsageSection::new(75.0, Some(reset));
        state.finish(Ok(UsageData { session: both.clone(), weekly: both }), start);
        assert!(state.reset_due(reset));
        assert!(state.begin(reset));
        assert!(!state.reset_due(reset));
        state.finish(Ok(UsageData {
            weekly: UsageSection::new(0.0, Some(next)),
            ..UsageData::default()
        }), reset);
        assert!(!state.reset_due(reset));
        assert!(state.reset_due(next));
    }

    #[test]
    fn classifies_unsupported_cli_and_auth_failure_without_logging_output() {
        assert_eq!(require_supported_version(b"1.5.20\r\n"), Err(QuotaError::OldCli));
        assert_eq!(require_supported_version(b"1.5.22"), Ok(()));
        assert_eq!(require_supported_version(b"agy v1.5.26"), Ok(()));
        assert_eq!(parse(br#"{"status":"ERROR","response":"Please sign in","command":{"name":"usage","data":null}}"#)
            .unwrap_err(), QuotaError::NotSignedIn);
        assert_eq!(parse(b"{").unwrap_err(), QuotaError::Invalid);
        assert_eq!(command_error(b"", b"network timeout"), QuotaError::Unavailable);
    }

    #[test]
    fn unrelated_or_modified_sidecar_manifests_are_left_alone() {
        let executable = Path::new(r"C:\Apps\codex-usage.exe");
        let mut own = json!({
            "display_name": "Codex Usage Quota",
            "description": "Reads Gemini quota for the Codex Usage taskbar widget.",
            "command": executable,
            "args": ["--antigravity-sidecar"],
            "restart_policy": "on-failure",
            "has_web_ui": false
        });
        assert!(owns_legacy_manifest(&serde_json::to_vec(&own).unwrap(), executable));
        own["command"] = json!(r"C:\Other\app.exe");
        assert!(!owns_legacy_manifest(&serde_json::to_vec(&own).unwrap(), executable));
    }
}
