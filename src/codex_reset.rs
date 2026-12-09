use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use windows::Win32::System::Com::CoCreateGuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Reset,
    NoCredit,
    NotExhausted,
    Unavailable,
    Unknown,
}

struct AppServer {
    child: Child,
    input: ChildStdin,
    output: Receiver<Value>,
}

impl AppServer {
    fn start() -> Option<Self> {
        // Use the installed native Codex CLI. It owns its login and transport.
        let mut child = Command::new(find_cli()?)
            .args(["app-server", "--listen", "stdio://"])
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn().ok()?;
        let input = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let (send, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(message) = serde_json::from_str::<Value>(&line) {
                    if message.get("id").is_some() && send.send(message).is_err() {
                        break;
                    }
                }
            }
        });
        let mut server = Self { child, input, output };
        server.call(1, "initialize", json!({
            "clientInfo": {"name":"codex_usage_monitor","version":env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi":true}
        }))?;
        server.send(&json!({"method":"initialized","params":{}}))?;
        Some(server)
    }

    fn send(&mut self, message: &Value) -> Option<()> {
        writeln!(self.input, "{message}").ok()?;
        self.input.flush().ok()
    }

    fn call(&mut self, id: u64, method: &str, params: Value) -> Option<Value> {
        self.send(&json!({"id": id, "method":method, "params":params}))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let response = self.output.recv_timeout(
                deadline.checked_duration_since(std::time::Instant::now())?
            ).ok()?;
            if response["id"].as_u64() == Some(id) {
                return response.get("result").cloned();
            }
        }
    }
}

fn find_cli() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        if let Some(cli) = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("codex.exe"))
            .find(|candidate| candidate.is_file())
        {
            return Some(cli);
        }
    }
    // npm installs a command wrapper on PATH, with the native binary beneath it.
    // Launch the binary directly so Windows Task Scheduler and Explorer need no shell.
    let (package, triple) = match std::env::consts::ARCH {
        "x86_64" => ("codex-win32-x64", "x86_64-pc-windows-msvc"),
        "aarch64" => ("codex-win32-arm64", "aarch64-pc-windows-msvc"),
        _ => return None,
    };
    let cli = dirs::config_dir()?.join("npm/node_modules/@openai/codex/node_modules/@openai")
        .join(package).join("vendor").join(triple).join("bin/codex.exe");
    cli.is_file().then_some(cli)
}

impl Drop for AppServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn redeem(mut call: impl FnMut(u64, &str, Value) -> Option<Value>, key: &str, now: u64) -> Outcome {
    let Some(data) = call(2, "account/rateLimits/read", json!({})) else {
        return Outcome::Unavailable;
    };
    let limits = data["rateLimitsByLimitId"].get("codex").unwrap_or(&data["rateLimits"]);
    let exhausted = limits["limitId"].as_str() == Some("codex")
        && ["primary", "secondary"].iter().any(|key| {
            let window = &limits[*key];
            window["windowDurationMins"].as_u64() == Some(7 * 24 * 60)
                && window["usedPercent"].as_f64().is_some_and(|v| v >= 100.0)
                && window["resetsAt"].as_u64().is_none_or(|time| time > now)
        });
    if !exhausted {
        return Outcome::NotExhausted;
    }
    let Some(count) = data["rateLimitResetCredits"]["availableCount"].as_u64() else {
        return Outcome::Unavailable;
    };
    if count == 0 {
        return Outcome::NoCredit;
    }
    match call(3, "account/rateLimitResetCredit/consume", json!({"idempotencyKey":key}))
        .as_ref().and_then(|value| value["outcome"].as_str())
    {
        Some("reset" | "alreadyRedeemed") => Outcome::Reset,
        Some("noCredit") => Outcome::NoCredit,
        Some("nothingToReset") => Outcome::NotExhausted,
        _ => Outcome::Unknown,
    }
}

pub fn redeem_one() -> Outcome {
    let Ok(guid) = (unsafe { CoCreateGuid() }) else {
        return Outcome::Unavailable;
    };
    let key = format!("{guid:?}").to_ascii_lowercase();
    let Some(mut server) = AppServer::start() else {
        return Outcome::Unavailable;
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let outcome = redeem(|id, method, params| server.call(id, method, params), &key, now);
    if outcome == Outcome::Reset {
        let _ = server.call(4, "account/rateLimits/read", json!({}));
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_exhausted_current_codex_week_can_redeem_once() {
        let key = "8ae96ff3-3425-4f4c-8772-b6fd61502868";
        for (used, mins, count, reset, response, expected) in [
            (100.0, 10080, 1, 200, Some("reset"), Outcome::Reset),
            (99.9, 10080, 1, 200, Some("reset"), Outcome::NotExhausted),
            (100.0, 300, 1, 200, Some("reset"), Outcome::NotExhausted),
            (100.0, 10080, 0, 200, Some("reset"), Outcome::NoCredit),
            (100.0, 10080, 1, 90, Some("reset"), Outcome::NotExhausted),
            (100.0, 10080, 1, 200, None, Outcome::Unknown),
        ] {
            let mut consumes = 0;
            let result = redeem(|id, method, params| match id {
                2 => {
                    assert_eq!(method, "account/rateLimits/read");
                    Some(json!({
                        "rateLimits": {"limitId":"codex","primary":{
                            "usedPercent":used,"windowDurationMins":mins,"resetsAt":reset
                        }},
                        "rateLimitResetCredits":{"availableCount":count}
                    }))
                }
                3 => {
                    consumes += 1;
                    assert_eq!(method, "account/rateLimitResetCredit/consume");
                    assert_eq!(params["idempotencyKey"], key);
                    response.map(|outcome| json!({"outcome": outcome}))
                }
                _ => unreachable!(),
            }, key, 100);
            assert_eq!(result, expected);
            assert_eq!(consumes, usize::from(matches!(expected, Outcome::Reset | Outcome::Unknown)));
        }
    }
}
