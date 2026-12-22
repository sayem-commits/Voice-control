//! Append-only JSONL audit log.
//!
//! Every recognized utterance produces a `decision` record (what the
//! router decided and why) and every execution attempt produces an
//! `execution` record (including allowlist denials and dry runs).
//! Lifecycle events (`startup`, `shutdown`, gate changes that matter)
//! are recorded too. The log is the forensic answer to "why did it do
//! that?" — and "why didn't it?".
//!
//! Format per line (JSON, hand-escaped — no serde dependency):
//! `{"ts":"2026-12-22T06:41:15Z","event":"decision","seq":12,...}`

use crate::router::{Intent, RouteDecision};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct AuditLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl AuditLog {
    pub fn open(path: PathBuf) -> Result<AuditLog, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("could not create log dir {}: {e}", parent.display()))?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("could not open audit log {}: {e}", path.display()))?;
        Ok(AuditLog {
            path,
            file: Mutex::new(file),
        })
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    fn write_line(&self, line: &str) {
        if let Ok(mut f) = self.file.lock() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.write_all(b"\n");
            let _ = f.flush();
        }
    }

    pub fn decision(&self, seq: u64, transcript: &str, confidence: f32, decision: &RouteDecision) {
        let intent_name = decision.intent().map(|i| i.name()).unwrap_or("");
        let app = decision
            .intent()
            .and_then(|i| i.app())
            .unwrap_or("")
            .to_string();
        let matched = decision.matched_phrase().unwrap_or("");
        let fuzzy = matches!(decision, RouteDecision::Execute { fuzzy: true, .. });
        let mut line = format!(
            "{{\"ts\":\"{}\",\"event\":\"decision\",\"seq\":{},\"transcript\":\"{}\",\"confidence\":{:.3},\"outcome\":\"{}\",\"intent\":\"{}\",\"app\":\"{}\",\"matched\":\"{}\",\"fuzzy\":{}",
            timestamp_now(),
            seq,
            json_escape(transcript),
            confidence,
            decision.outcome(),
            intent_name,
            json_escape(&app),
            json_escape(matched),
            fuzzy,
        );
        line.push('}');
        self.write_line(&line);
    }

    pub fn execution(&self, seq: u64, intent: &Intent, outcome: &str, detail: &str) {
        let app = intent.app().unwrap_or("").to_string();
        let line = format!(
            "{{\"ts\":\"{}\",\"event\":\"execution\",\"seq\":{},\"intent\":\"{}\",\"app\":\"{}\",\"outcome\":\"{}\",\"detail\":\"{}\"}}",
            timestamp_now(),
            seq,
            intent.name(),
            json_escape(&app),
            json_escape(outcome),
            json_escape(detail),
        );
        self.write_line(&line);
    }

    pub fn lifecycle(&self, event: &str, detail: &str) {
        let line = format!(
            "{{\"ts\":\"{}\",\"event\":\"{}\",\"detail\":\"{}\"}}",
            timestamp_now(),
            json_escape(event),
            json_escape(detail),
        );
        self.write_line(&line);
    }
}

/// Default audit-log location: `%LOCALAPPDATA%\VoiceControl\audit.jsonl`
/// on Windows, `$XDG_DATA_HOME`/`~/.local/share/voice-control/` elsewhere,
/// falling back to `./audit.jsonl`. The installer intentionally does not
/// delete this file on uninstall (it lives outside the install dir).
pub fn default_audit_path() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.is_empty() {
            return PathBuf::from(local)
                .join("VoiceControl")
                .join("audit.jsonl");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("voice-control").join("audit.jsonl");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".local/share/voice-control/audit.jsonl");
        }
    }
    PathBuf::from("audit.jsonl")
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Current UTC time as `YYYY-MM-DDTHH:MM:SSZ` (no chrono dependency).
pub fn timestamp_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_timestamp(secs)
}

fn format_timestamp(secs_since_epoch: i64) -> String {
    let days = secs_since_epoch.div_euclid(86_400);
    let tod = secs_since_epoch.rem_euclid(86_400);
    let (hour, minute, second) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Days since 1970-01-01 → (year, month, day).
/// Howard Hinnant's civil-from-days algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_match_known_values() {
        assert_eq!(format_timestamp(0), "1970-01-01T00:00:00Z");
        // 2026-12-22T06:41:15Z
        assert_eq!(format_timestamp(1_797_921_675), "2026-12-22T06:41:15Z");
        // Leap day: 2024-02-29T12:00:00Z = 1709208000
        assert_eq!(format_timestamp(1_709_208_000), "2024-02-29T12:00:00Z");
    }

    #[test]
    fn json_escape_basics() {
        assert_eq!(json_escape("a\"b\\c\n"), "a\\\"b\\\\c\\n");
        assert_eq!(json_escape("plain"), "plain");
    }

    #[test]
    fn audit_writes_jsonl() {
        let dir = std::env::temp_dir().join(format!("vc-audit-test-{}", std::process::id()));
        let path = dir.join("audit.jsonl");
        let _ = std::fs::remove_dir_all(&dir);
        let log = AuditLog::open(path.clone()).unwrap();
        log.lifecycle("startup", "test");
        log.execution(1, &Intent::Back, "ok", "sent Alt+Left");
        drop(log);
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"event\":\"startup\""), "{}", lines[0]);
        assert!(lines[1].contains("\"intent\":\"back\""), "{}", lines[1]);
        assert!(lines[1].contains("\"outcome\":\"ok\""));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
