//! Configuration: loading, the (small, documented) TOML-subset parser,
//! defaults, validation, and the application allowlist.
//!
//! The parser is hand-rolled on purpose: the whole program's safety
//! policy lives in this file, so it should be small enough to audit in
//! one sitting and the offline core stays dependency-free. It supports
//! exactly what `config.example.toml` uses: `[sections]`, `key = value`,
//! double-quoted strings (with `\"`, `\\`, `\n` escapes), booleans,
//! integers, floats, and arrays of strings. `#` comments are honoured
//! outside of strings.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// The shipped example config, embedded so `--init-config` can write it
/// and the built-in defaults never drift from the documented format.
pub const DEFAULT_CONFIG_TEXT: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateModeSetting {
    PushToTalk,
    WakeWord,
    Always,
}

impl GateModeSetting {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "push-to-talk" | "push_to_talk" | "ptt" => Ok(GateModeSetting::PushToTalk),
            "wake-word" | "wake_word" | "wake" => Ok(GateModeSetting::WakeWord),
            "always" => Ok(GateModeSetting::Always),
            other => Err(format!(
                "unknown gate mode '{other}' (expected \"push-to-talk\", \"wake-word\" or \"always\")"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            GateModeSetting::PushToTalk => "push-to-talk",
            GateModeSetting::WakeWord => "wake-word",
            GateModeSetting::Always => "always",
        }
    }
}

/// One allowlisted application. Voice can only ever reach these fixed
/// entries; executable path and arguments come from this file alone.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// Stable lowercase identifier used in intents/audit (`chrome`).
    pub id: String,
    /// Absolute path to the executable.
    pub exe: String,
    /// Spoken names that resolve to this app (`google chrome`).
    pub aliases: Vec<String>,
    /// Static arguments from config — never derived from speech.
    pub args: Vec<String>,
    pub allow_launch: bool,
    pub allow_close: bool,
    pub allow_exit: bool,
    /// Grace period between "exit" (graceful close) and force-terminate.
    pub close_timeout_ms: u64,
}

impl AppConfig {
    /// File name component of `exe` (`chrome.exe`), used to match
    /// windows/processes by image name on Windows.
    pub fn exe_file_name(&self) -> String {
        let p = self.exe.replace('\\', "/");
        match p.rsplit('/').next() {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => self.exe.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub gate_mode: GateModeSetting,
    pub wake_word: String,
    pub ptt_window_secs: u64,
    pub wake_window_secs: u64,
    pub min_confidence: f32,
    pub fuzzy_min_confidence: f32,
    pub default_cooldown_ms: u64,
    pub duplicate_cooldown_ms: u64,
    pub scroll_cooldown_ms: u64,
    pub dry_run: bool,
    /// Intent-level allowlist (see `Intent::name` in router.rs).
    pub allowed_intents: Vec<String>,
    /// App allowlist keyed by app id.
    pub apps: BTreeMap<String, AppConfig>,
}

impl Config {
    /// Intents enabled when no `allowed` key is present in the file.
    /// (`list_commands` is read-only and is always permitted by the
    /// executor; it is listed here for completeness.)
    pub fn default_allowed_intents() -> Vec<String> {
        [
            "open_app",
            "close_app",
            "exit_app",
            "back",
            "forward",
            "scroll_up",
            "scroll_down",
            "page_up",
            "page_down",
            "media_play_pause",
            "media_stop",
            "media_next_track",
            "media_previous_track",
            "volume_up",
            "volume_down",
            "volume_mute",
            "minimize_window",
            "maximize_window",
            "restore_window",
            "close_window",
            "new_tab",
            "close_tab",
            "switch_window",
            "list_commands",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    fn default_app(id: &str, exe: &str, aliases: &[&str]) -> AppConfig {
        AppConfig {
            id: id.to_string(),
            exe: exe.to_string(),
            aliases: aliases.iter().map(|s| s.to_string()).collect(),
            args: Vec::new(),
            allow_launch: true,
            allow_close: true,
            allow_exit: true,
            close_timeout_ms: 1500,
        }
    }

    /// Look an app up by id or by any spoken alias (case-insensitive).
    pub fn resolve_app(&self, name: &str) -> Option<&AppConfig> {
        let needle = name.trim().to_ascii_lowercase();
        if let Some(app) = self.apps.get(&needle) {
            return Some(app);
        }
        self.apps.values().find(|app| {
            app.aliases
                .iter()
                .any(|a| a.trim().to_ascii_lowercase() == needle)
        })
    }

    pub fn is_intent_allowed(&self, intent_name: &str) -> bool {
        self.allowed_intents.iter().any(|i| i == intent_name)
    }

    /// Sanity checks that would otherwise fail silently (or, worse,
    /// ambiguously) at runtime. Returns the first problem found.
    pub fn validate(&self) -> Result<(), String> {
        if !(0.0..=1.0).contains(&self.min_confidence) {
            return Err(format!(
                "min_confidence {} is outside 0.0..=1.0",
                self.min_confidence
            ));
        }
        if !(0.0..=1.0).contains(&self.fuzzy_min_confidence) {
            return Err(format!(
                "fuzzy_min_confidence {} is outside 0.0..=1.0",
                self.fuzzy_min_confidence
            ));
        }
        if self.gate_mode == GateModeSetting::WakeWord && self.wake_word.trim().is_empty() {
            return Err("wake_word must not be empty in wake-word gate mode".to_string());
        }
        let mut seen_alias: HashMap<String, String> = HashMap::new();
        for app in self.apps.values() {
            if app.exe.trim().is_empty() {
                return Err(format!("app '{}' has an empty exe path", app.id));
            }
            if app.aliases.is_empty() {
                return Err(format!("app '{}' has no aliases", app.id));
            }
            for alias in &app.aliases {
                let key = alias.trim().to_ascii_lowercase();
                if key.is_empty() {
                    return Err(format!("app '{}' has an empty alias", app.id));
                }
                if let Some(other) = seen_alias.insert(key.clone(), app.id.clone()) {
                    if other != app.id {
                        return Err(format!(
                            "alias '{alias}' is claimed by both '{other}' and '{}'",
                            app.id
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

impl Default for Config {
    /// Built-in defaults (used when no config file exists). These mirror
    /// `config.example.toml` and only allowlist the three default apps.
    fn default() -> Self {
        let mut apps = BTreeMap::new();
        for app in [
            Self::default_app(
                "chrome",
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                &["chrome", "google chrome"],
            ),
            Self::default_app("notepad", r"C:\Windows\System32\notepad.exe", &["notepad"]),
            Self::default_app(
                "calculator",
                r"C:\Windows\System32\calc.exe",
                &["calculator", "calc"],
            ),
        ] {
            apps.insert(app.id.clone(), app);
        }
        Config {
            gate_mode: GateModeSetting::PushToTalk,
            wake_word: "computer".to_string(),
            ptt_window_secs: 6,
            wake_window_secs: 8,
            min_confidence: 0.70,
            fuzzy_min_confidence: 0.85,
            default_cooldown_ms: 800,
            duplicate_cooldown_ms: 1500,
            scroll_cooldown_ms: 350,
            dry_run: false,
            allowed_intents: Self::default_allowed_intents(),
            apps,
        }
    }
}

/// Load and parse a config file.
pub fn load(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read config {}: {e}", path.display()))?;
    parse(&text)
}

// ---------------------------------------------------------------------
// Minimal TOML-subset parser (sections / scalars / string arrays).
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Str(String),
    Bool(bool),
    Int(i64),
    Float(f64),
    StrArray(Vec<String>),
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_str && c == '\\' {
            escaped = true;
            continue;
        }
        if c == '"' {
            in_str = !in_str;
            continue;
        }
        if c == '#' && !in_str {
            return &line[..i];
        }
    }
    line
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_value(raw: &str, line_no: usize) -> Result<Value, String> {
    let v = raw.trim();
    if v.starts_with('"') {
        // Find the closing quote (escapes honoured), ignore anything after.
        let mut escaped = false;
        let bytes: Vec<char> = v.chars().collect();
        let mut end = None;
        for (i, c) in bytes.iter().enumerate().skip(1) {
            if escaped {
                escaped = false;
                continue;
            }
            if *c == '\\' {
                escaped = true;
            } else if *c == '"' {
                end = Some(i);
                break;
            }
        }
        match end {
            Some(i) => Ok(Value::Str(unescape(
                &bytes[1..i].iter().collect::<String>(),
            ))),
            None => Err(format!("line {line_no}: unterminated string")),
        }
    } else if v.starts_with('[') {
        if !v.ends_with(']') {
            return Err(format!("line {line_no}: unterminated array"));
        }
        let inner = &v[1..v.len() - 1];
        let mut items = Vec::new();
        let mut cur = String::new();
        let mut in_str = false;
        let mut escaped = false;
        let push_item = |cur: &mut String, items: &mut Vec<String>| {
            let t = cur.trim();
            if !t.is_empty() {
                items.push(unescape(t.trim_matches('"')));
            }
            cur.clear();
        };
        for c in inner.chars() {
            if escaped {
                cur.push('\\');
                cur.push(c);
                escaped = false;
                continue;
            }
            if in_str && c == '\\' {
                escaped = true;
                continue;
            }
            if c == '"' {
                in_str = !in_str;
                cur.push(c);
                continue;
            }
            if c == ',' && !in_str {
                push_item(&mut cur, &mut items);
            } else {
                cur.push(c);
            }
        }
        push_item(&mut cur, &mut items);
        Ok(Value::StrArray(items))
    } else if v == "true" {
        Ok(Value::Bool(true))
    } else if v == "false" {
        Ok(Value::Bool(false))
    } else if let Ok(i) = v.parse::<i64>() {
        Ok(Value::Int(i))
    } else if let Ok(f) = v.parse::<f64>() {
        Ok(Value::Float(f))
    } else {
        Ok(Value::Str(v.to_string()))
    }
}

type Sections = HashMap<String, HashMap<String, Value>>;

fn parse_sections(text: &str) -> Result<Sections, String> {
    let mut sections: Sections = HashMap::new();
    let mut current = String::new(); // "" = root
    sections.insert(current.clone(), HashMap::new());
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(format!("line {line_no}: malformed section header"));
            }
            current = line[1..line.len() - 1].trim().to_string();
            sections.entry(current.clone()).or_default();
            continue;
        }
        let eq = line
            .find('=')
            .ok_or_else(|| format!("line {line_no}: expected `key = value`"))?;
        let key = line[..eq].trim().to_string();
        let value = parse_value(&line[eq + 1..], line_no)?;
        sections
            .entry(current.clone())
            .or_default()
            .insert(key, value);
    }
    Ok(sections)
}

fn get<'a>(sections: &'a Sections, section: &str, key: &str) -> Option<&'a Value> {
    sections.get(section).and_then(|m| m.get(key))
}

fn as_string(v: &Value, ctx: &str) -> Result<String, String> {
    match v {
        Value::Str(s) => Ok(s.clone()),
        other => Err(format!("{ctx}: expected a string, got {other:?}")),
    }
}

fn as_bool(v: &Value, ctx: &str) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        other => Err(format!("{ctx}: expected true/false, got {other:?}")),
    }
}

fn as_u64(v: &Value, ctx: &str) -> Result<u64, String> {
    match v {
        Value::Int(i) if *i >= 0 => Ok(*i as u64),
        Value::Float(f) if *f >= 0.0 => Ok(*f as u64),
        other => Err(format!(
            "{ctx}: expected a non-negative number, got {other:?}"
        )),
    }
}

fn as_f32(v: &Value, ctx: &str) -> Result<f32, String> {
    match v {
        Value::Float(f) => Ok(*f as f32),
        Value::Int(i) => Ok(*i as f32),
        other => Err(format!("{ctx}: expected a number, got {other:?}")),
    }
}

fn as_string_array(v: &Value, ctx: &str) -> Result<Vec<String>, String> {
    match v {
        Value::StrArray(a) => Ok(a.clone()),
        Value::Str(s) => Ok(vec![s.clone()]),
        other => Err(format!(
            "{ctx}: expected an array of strings, got {other:?}"
        )),
    }
}

/// Parse config text into a [`Config`], starting from the built-in
/// defaults so a partial file only overrides what it mentions.
pub fn parse(text: &str) -> Result<Config, String> {
    let sections = parse_sections(text)?;
    let mut cfg = Config::default();

    if let Some(v) = get(&sections, "gate", "mode") {
        cfg.gate_mode = GateModeSetting::parse(&as_string(v, "gate.mode")?)?;
    }
    if let Some(v) = get(&sections, "gate", "wake_word") {
        cfg.wake_word = as_string(v, "gate.wake_word")?;
    }
    if let Some(v) = get(&sections, "gate", "ptt_window_secs") {
        cfg.ptt_window_secs = as_u64(v, "gate.ptt_window_secs")?;
    }
    if let Some(v) = get(&sections, "gate", "wake_window_secs") {
        cfg.wake_window_secs = as_u64(v, "gate.wake_window_secs")?;
    }
    if let Some(v) = get(&sections, "recognition", "min_confidence") {
        cfg.min_confidence = as_f32(v, "recognition.min_confidence")?;
    }
    if let Some(v) = get(&sections, "recognition", "fuzzy_min_confidence") {
        cfg.fuzzy_min_confidence = as_f32(v, "recognition.fuzzy_min_confidence")?;
    }
    if let Some(v) = get(&sections, "cooldowns", "default_ms") {
        cfg.default_cooldown_ms = as_u64(v, "cooldowns.default_ms")?;
    }
    if let Some(v) = get(&sections, "cooldowns", "duplicate_ms") {
        cfg.duplicate_cooldown_ms = as_u64(v, "cooldowns.duplicate_ms")?;
    }
    if let Some(v) = get(&sections, "cooldowns", "scroll_ms") {
        cfg.scroll_cooldown_ms = as_u64(v, "cooldowns.scroll_ms")?;
    }
    if let Some(v) = get(&sections, "executor", "dry_run") {
        cfg.dry_run = as_bool(v, "executor.dry_run")?;
    }
    if let Some(v) = get(&sections, "executor", "allowed") {
        cfg.allowed_intents = as_string_array(v, "executor.allowed")?;
    }

    // Apps: a file that defines any [apps.*] section replaces the
    // default app set wholesale (so deleting Chrome from the file
    // really removes it from the allowlist).
    let mut file_apps: BTreeMap<String, AppConfig> = BTreeMap::new();
    for (section, kv) in &sections {
        let Some(id) = section.strip_prefix("apps.") else {
            continue;
        };
        let id = id.trim().to_ascii_lowercase();
        if id.is_empty() {
            continue;
        }
        let getk = |key: &str| kv.get(key);
        let ctx = format!("apps.{id}");
        let mut app = AppConfig {
            id: id.clone(),
            exe: match getk("exe") {
                Some(v) => as_string(v, &format!("{ctx}.exe"))?,
                None => return Err(format!("{ctx}: missing required key `exe`")),
            },
            aliases: match getk("aliases") {
                Some(v) => as_string_array(v, &format!("{ctx}.aliases"))?,
                None => vec![id.clone()],
            },
            args: match getk("args") {
                Some(v) => as_string_array(v, &format!("{ctx}.args"))?,
                None => Vec::new(),
            },
            allow_launch: match getk("allow_launch") {
                Some(v) => as_bool(v, &format!("{ctx}.allow_launch"))?,
                None => true,
            },
            allow_close: match getk("allow_close") {
                Some(v) => as_bool(v, &format!("{ctx}.allow_close"))?,
                None => true,
            },
            allow_exit: match getk("allow_exit") {
                Some(v) => as_bool(v, &format!("{ctx}.allow_exit"))?,
                None => true,
            },
            close_timeout_ms: match getk("close_timeout_ms") {
                Some(v) => as_u64(v, &format!("{ctx}.close_timeout_ms"))?,
                None => 1500,
            },
        };
        if app.aliases.is_empty() {
            app.aliases.push(id.clone());
        }
        file_apps.insert(id, app);
    }
    if !file_apps.is_empty() {
        cfg.apps = file_apps;
    }

    cfg.validate()?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse_and_validate() {
        let cfg = Config::default();
        cfg.validate().unwrap();
        assert!(cfg.resolve_app("google chrome").is_some());
        assert!(cfg.resolve_app("CHROME").is_some());
        assert_eq!(
            cfg.resolve_app("chrome").unwrap().exe_file_name(),
            "chrome.exe"
        );
    }

    #[test]
    fn example_config_parses() {
        let cfg = parse(DEFAULT_CONFIG_TEXT).expect("bundled example config must parse");
        assert_eq!(cfg.gate_mode, GateModeSetting::PushToTalk);
        assert_eq!(cfg.wake_word, "computer");
        let chrome = cfg.resolve_app("chrome").expect("chrome allowlisted");
        assert!(chrome.exe.contains("chrome.exe"), "{}", chrome.exe);
        assert!(chrome.exe.contains("Program Files"), "{}", chrome.exe);
        assert!(cfg.is_intent_allowed("scroll_up"));
        assert!(cfg.is_intent_allowed("exit_app"));
    }

    #[test]
    fn file_apps_replace_defaults() {
        let text = "[apps.myapp]\nexe = \"C:\\\\Apps\\\\myapp.exe\"\naliases = [\"my app\"]\nallow_exit = false\n";
        let cfg = parse(text).unwrap();
        assert!(cfg.resolve_app("chrome").is_none(), "defaults replaced");
        let app = cfg.resolve_app("my app").unwrap();
        assert!(!app.allow_exit);
        assert_eq!(app.exe, r"C:\Apps\myapp.exe");
    }

    #[test]
    fn duplicate_alias_rejected() {
        let text = "[apps.a]\nexe=\"C:\\\\a.exe\"\naliases=[\"x\"]\n[apps.b]\nexe=\"C:\\\\b.exe\"\naliases=[\"X\"]\n";
        assert!(parse(text).is_err());
    }

    #[test]
    fn comment_inside_string_kept() {
        let text = "[gate]\nwake_word = \"comp#uter\"\nmode = \"wake-word\" # trailing comment\n";
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.wake_word, "comp#uter");
        assert_eq!(cfg.gate_mode, GateModeSetting::WakeWord);
    }

    #[test]
    fn bad_mode_rejected() {
        assert!(parse("[gate]\nmode = \"loud\"\n").is_err());
    }

    #[test]
    fn missing_exe_rejected() {
        assert!(parse("[apps.x]\naliases=[\"x\"]\n").is_err());
    }
}
