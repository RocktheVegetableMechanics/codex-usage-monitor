use std::time::SystemTime;

#[derive(Clone, Debug, Default)]
pub struct UsageSection {
    pub percentage: f64,
    pub resets_at: Option<SystemTime>,
    pub present: bool,
    pub valid_until: Option<SystemTime>,
}

impl UsageSection {
    pub fn new(percentage: f64, resets_at: Option<SystemTime>) -> Self {
        Self { percentage, resets_at, present: true, valid_until: None }
    }

    pub fn is_current(&self, now: SystemTime) -> bool {
        self.present && self.valid_until.is_none_or(|until| now < until)
    }
}

#[derive(Clone, Debug, Default)]
pub struct UsageData {
    pub session: UsageSection,
    pub weekly: UsageSection,
}

#[derive(Clone, Debug, Default)]
pub struct AppUsageData {
    pub claude_code: Option<UsageData>,
    pub codex: Option<UsageData>,
    pub antigravity: Option<UsageData>,
    pub antigravity_error: Option<crate::antigravity::SnapshotError>,
}
