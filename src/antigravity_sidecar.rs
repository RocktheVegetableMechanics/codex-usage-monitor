use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{json, Value};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};

const ID: &str = "codex-usage-quota";
const POLL_SECONDS: u64 = 60;
const SUMMARY_RPC: &str = "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";

pub(crate) fn cache_dir() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("CodexUsage").join("antigravity"))
}

fn config_dir() -> io::Result<PathBuf> {
    Ok(dirs::home_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home folder"))?
        .join(".gemini").join("config"))
}

/// Enable just this worker through Antigravity's documented global Sidecar setting.
pub(crate) fn register() -> io::Result<()> {
    let config = config_dir()?;
    let path = config.join("config.json");
    let mut settings: Value = match fs::read_to_string(&path) {
        Ok(value) => serde_json::from_str(value.trim_start_matches('\u{feff}'))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error),
    };
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Antigravity configuration is not an object");
    let root = settings.as_object_mut().ok_or_else(invalid)?;
    let sidecars = root.entry("sidecars").or_insert_with(|| json!({}))
        .as_object_mut().ok_or_else(invalid)?;
    let entry = sidecars.entry(ID).or_insert_with(|| json!({}))
        .as_object_mut().ok_or_else(invalid)?;
    entry.insert("enabled".into(), json!(true));
    let dir = config.join("sidecars").join(ID);
    fs::create_dir_all(&dir)?;
    let executable = std::env::current_exe()?;
    let manifest = json!({
        "display_name": "Codex Usage Quota",
        "description": "Reads Gemini quota for the Codex Usage taskbar widget.",
        "command": executable,
        "args": ["--antigravity-sidecar"],
        "restart_policy": "on-failure",
        "has_web_ui": false
    });
    write_json(&dir.join("sidecar.json"), &manifest)?;
    write_json(&path, &settings)
}

fn loopback_url(address: &str) -> Option<String> {
    let address = address.trim();
    let authority = address.strip_prefix("http://").unwrap_or(address).trim_end_matches('/');
    let (host, port) = authority.rsplit_once(':')?;
    let host = match host {
        "localhost" | "127.0.0.1" => "127.0.0.1",
        "[::1]" => "[::1]",
        _ => return None,
    };
    let port: u16 = port.parse().ok().filter(|port| *port > 0)?;
    Some(format!("http://{host}:{port}{SUMMARY_RPC}"))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SummaryResponse {
    Wrapped { response: Summary },
    Direct(Summary),
}

#[derive(Deserialize)]
struct Summary {
    #[serde(default)]
    groups: Vec<Group>,
    #[serde(default)]
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    display_name: Option<String>,
    label: Option<String>,
    #[serde(default)]
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bucket {
    bucket_id: Option<String>,
    id: Option<String>,
    window: Option<String>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

fn select_gemini(summary: Summary) -> Vec<Value> {
    let grouped = summary.groups.into_iter().flat_map(|group| {
        let gemini = group.display_name.as_deref().or(group.label.as_deref()).is_some_and(|label| {
            let label = label.to_ascii_lowercase();
            label.contains("gemini") && !label.contains("argon")
        });
        group.buckets.into_iter().map(move |bucket| (gemini, bucket))
    });
    grouped.chain(summary.buckets.into_iter().map(|bucket| (false, bucket)))
        .filter_map(|(gemini, bucket)| {
            let id = bucket.bucket_id.as_deref().or(bucket.id.as_deref()).unwrap_or_default();
            if bucket.disabled || (!gemini && !id.starts_with("gemini-")) {
                return None;
            }
            let period = match bucket.window.as_deref() {
                Some("weekly" | "7d" | "168h") => "weekly",
                Some("5h") => "5h",
                _ if id == "gemini-weekly" => "weekly",
                _ if id == "gemini-5h" => "5h",
                _ => return None,
            };
            let remaining = bucket.remaining_fraction.filter(|fraction| (0.0..=1.0).contains(fraction))?;
            let reset_ms = bucket.reset_time.as_deref()
                .filter(|value| value.ends_with('Z') || value.ends_with("+00:00"))
                .and_then(|value| crate::poller::parse_iso8601(Some(value)))
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis() as u64);
            Some(json!({"windowKind": period, "remainingPct": remaining * 100.0, "resetMs": reset_ms}))
        })
        .collect()
}

fn fetch(agent: &ureq::Agent, url: &str, token: &str) -> Option<Vec<Value>> {
    let response = agent.post(url)
        .set("Connect-Protocol-Version", "1")
        .set("x-codeium-csrf-token", token)
        .send_json(json!({})).ok()?;
    if response.status() != 200 {
        return None;
    }
    let mut bytes = Vec::new();
    response.into_reader().take(64 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let summary = match serde_json::from_slice(&bytes).ok()? {
        SummaryResponse::Wrapped { response } => response,
        SummaryResponse::Direct(summary) => summary,
    };
    Some(select_gemini(summary))
}

fn save(dir: &std::path::Path, buckets: Vec<Value>) -> io::Result<()> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?.as_millis() as u64;
    let snapshot = json!({
        "schemaVersion": 1, "exportedAt": timestamp,
        "quota": {"groups": [{"id": "gemini", "buckets": buckets}]}
    });
    write_json(&dir.join("quota.json"), &snapshot)
}

fn write_json(destination: &std::path::Path, value: &Value) -> io::Result<()> {
    let pending = destination.with_extension(format!("{}.tmp", std::process::id()));
    {
        let mut file = fs::File::create(&pending)?;
        file.write_all(&serde_json::to_vec_pretty(value)?)?;
    }
    let pending = crate::native_interop::wide_str(&pending.to_string_lossy());
    let destination = crate::native_interop::wide_str(&destination.to_string_lossy());
    unsafe { MoveFileExW(PCWSTR(pending.as_ptr()), PCWSTR(destination.as_ptr()), MOVEFILE_REPLACE_EXISTING) }
        .map_err(io::Error::other)
}

pub(crate) fn run() -> i32 {
    let Some(url) = std::env::var("ANTIGRAVITY_LS_ADDRESS").ok()
        .as_deref().and_then(loopback_url) else { return 2 };
    let Ok(token) = std::env::var("ANTIGRAVITY_CSRF_TOKEN") else { return 2 };
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return 2;
    }
    let Some(dir) = cache_dir() else { return 2 };
    if fs::create_dir_all(&dir).is_err() {
        return 2;
    }
    let agent = ureq::AgentBuilder::new().try_proxy_from_env(false)
        .redirects(0).timeout(Duration::from_secs(5)).build();
    loop {
        if let Some(buckets) = fetch(&agent, &url, &token) {
            let _ = save(&dir, buckets);
        }
        std::thread::sleep(Duration::from_secs(POLL_SECONDS));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_worker_accepts_only_an_explicit_loopback_port() {
        assert!(loopback_url("http://localhost:4321").unwrap().ends_with(SUMMARY_RPC));
        assert!(loopback_url("[::1]:4321").is_some());
        for invalid in ["http://example.com:4321", "http://user@127.0.0.1:4321",
                        "http://127.0.0.1:4321/other", "127.0.0.1:0", "127.0.0.1:4321?x=1"] {
            assert!(loopback_url(invalid).is_none());
        }
    }

    #[test]
    fn worker_keeps_only_gemini_quota_windows_and_excludes_other_response_fields() {
        let summary = serde_json::from_value(json!({"groups": [
            {"displayName":"Gemini Models","buckets":[
                {"bucketId":"gemini-weekly","window":"weekly","remainingFraction":0.6},
                {"bucketId":"gemini-5h","window":"5h","remainingFraction":1.0},
                {"bucketId":"gemini-daily","window":"daily","remainingFraction":0.7}]},
            {"displayName":"Claude and GPT","buckets":[
                {"bucketId":"3p-weekly","window":"weekly","remainingFraction":0.1}]}
        ], "profile":"ignored"})).unwrap();
        let quota = select_gemini(summary);
        assert_eq!(quota, [
            json!({"windowKind":"weekly","remainingPct":60.0,"resetMs":null}),
            json!({"windowKind":"5h","remainingPct":100.0,"resetMs":null})
        ]);
    }
}
