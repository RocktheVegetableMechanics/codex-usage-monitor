use std::fs::File;
use std::io::{self, Read};
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::models::{UsageData, UsageSection};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    Missing,
    Invalid,
    Stale,
    NoGeminiQuota,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    schema_version: u32,
    exported_at: u64,
    quota: Quota,
}

#[derive(Deserialize)]
struct Quota {
    groups: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    id: String,
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bucket {
    window_kind: String,
    remaining_pct: Option<f64>,
    reset_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExporterConfig {
    poll_interval_sec: f64,
}

fn read_local_file(path: &Path) -> Result<Vec<u8>, SnapshotError> {
    const LIMIT: u64 = 64 * 1024;
    const REPARSE_POINT: u32 = 0x400;
    let meta = path.symlink_metadata().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            SnapshotError::Missing
        } else {
            SnapshotError::Invalid
        }
    })?;
    if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 || meta.len() > LIMIT {
        return Err(SnapshotError::Invalid);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(LIMIT + 1).read_to_end(&mut bytes))
        .map_err(|_| SnapshotError::Invalid)?;
    if bytes.len() as u64 > LIMIT {
        return Err(SnapshotError::Invalid);
    }
    Ok(bytes)
}

pub fn read() -> Result<UsageData, SnapshotError> {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(dirs::data_local_dir)
        .ok_or(SnapshotError::Missing)?
        .join("AGY-Gemini-Pet");
    let snapshot = read_local_file(&dir.join("snapshot.json"))?;
    let interval = read_local_file(&dir.join("exporter-config.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ExporterConfig>(&bytes).ok())
        .filter(|config| config.poll_interval_sec > 0.0)
        .map_or(60, |config| config.poll_interval_sec.round().clamp(60.0, 3600.0) as u64);
    parse(&snapshot, SystemTime::now(), interval)
}

fn parse(bytes: &[u8], now: SystemTime, interval: u64) -> Result<UsageData, SnapshotError> {
    let snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|_| SnapshotError::Invalid)?;
    let exported = epoch_ms(snapshot.exported_at).ok_or(SnapshotError::Invalid)?;
    if snapshot.schema_version != 1 || exported > now {
        return Err(SnapshotError::Invalid);
    }
    let expires = exported + Duration::from_secs(180.max(2 * interval));
    if now >= expires {
        return Err(SnapshotError::Stale);
    }
    let mut usage = UsageData::default();
    for bucket in snapshot.quota.groups.into_iter()
        .filter(|group| group.id == "gemini")
        .flat_map(|group| group.buckets)
    {
        let slot = match bucket.window_kind.as_str() {
            "5h" => &mut usage.session,
            "weekly" => &mut usage.weekly,
            _ => continue,
        };
        let Some(remaining) = bucket.remaining_pct.filter(|v| (0.0..=100.0).contains(v)) else {
            continue;
        };
        let used = 100.0 - remaining;
        if !slot.present || used > slot.percentage {
            let reset = bucket.reset_ms.and_then(epoch_ms);
            *slot = UsageSection::new(used, reset);
            slot.valid_until = Some(reset.map_or(expires, |time| time.min(expires)));
        }
    }
    if usage.session.present || usage.weekly.present {
        Ok(usage)
    } else {
        Err(SnapshotError::NoGeminiQuota)
    }
}

fn epoch_ms(ms: u64) -> Option<SystemTime> {
    (ms > 0).then(|| UNIX_EPOCH.checked_add(Duration::from_millis(ms))).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(groups: serde_json::Value, exported: u64) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "schemaVersion": 1, "exportedAt": exported, "quota": {"groups":groups}
        })).unwrap()
    }

    #[test]
    fn gemini_windows_use_real_percentages_and_keep_the_matching_reset() {
        let data = sample(json!([
            {"id":"claude","buckets":[{"windowKind":"weekly","remainingPct":1}]},
            {"id":"gemini","buckets":[
                {"windowKind":"daily","remainingPct":1},
                {"windowKind":"other","remainingPct":1},
                {"windowKind":"5h","remainingPct":100},
                {"windowKind":"weekly","remainingPct":50,"resetMs":800000},
                {"windowKind":"weekly","remainingPct":0,"resetMs":450000}
            ]}
        ]), 100000);
        let now = epoch_ms(400000).unwrap();
        let result = parse(&data, now, 300).unwrap();
        assert!(result.session.is_current(now));
        assert_eq!(result.session.percentage, 0.0);
        assert_eq!(result.session.resets_at, None);
        assert!(result.weekly.is_current(now));
        assert_eq!(result.weekly.percentage, 100.0);
        assert_eq!(result.weekly.resets_at, epoch_ms(450000));
        assert!(!result.weekly.is_current(epoch_ms(450000).unwrap()));
    }

    #[test]
    fn missing_bad_and_stale_snapshots_are_distinct_from_a_missing_window() {
        let missing = std::env::temp_dir().join(format!("codex-unused-{}-snapshot.json", std::process::id()));
        assert_eq!(read_local_file(&missing).unwrap_err(), SnapshotError::Missing);
        let now = epoch_ms(500000).unwrap();
        assert_eq!(parse(b"{", now, 300).unwrap_err(), SnapshotError::Invalid);
        let other = sample(json!([{"id":"argon","buckets":[]}]), 200000);
        assert_eq!(parse(&other, now, 300).unwrap_err(), SnapshotError::NoGeminiQuota);
        for window in ["5h", "weekly"] {
            let data = sample(json!([{"id":"gemini","buckets":[
                {"windowKind":window,"remainingPct":55}
            ]}]), 200000);
            let result = parse(&data, now, 300).unwrap();
            assert_eq!(result.session.present, window == "5h");
            assert_eq!(result.weekly.present, window == "weekly");
            assert_eq!(parse(&data, epoch_ms(800000).unwrap(), 300).unwrap_err(), SnapshotError::Stale);
        }
    }
}
