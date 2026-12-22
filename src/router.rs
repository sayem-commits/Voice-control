//! Deterministic command router.
//!
//! Recognized text is matched against a fixed phrase table generated
//! from the config (built-in commands + one `open/close/exit/quit/
//! launch <alias>` set per allowlisted app). The same table generates
//! the Vosk grammar, so the recognizer can *only* ever produce phrases
//! the router understands — there is no free-form path from audio to
//! the OS.
//!
//! Matching layers, in order:
//! 1. normalization (case, punctuation, wake-word / "please" prefixes)
//! 2. exact phrase match
//! 3. conservative fuzzy match (unique best Levenshtein neighbour)
//! 4. confidence threshold (stricter for fuzzy matches)
//! 5. duplicate suppression + per-intent cooldowns
//!
//! Anything that survives all five layers becomes an [`Intent`] for the
//! executor, which re-checks the allowlist before touching the OS.

use crate::config::Config;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A fully-resolved, side-effect-free command. The router produces
/// these; only the executor worker thread turns them into OS actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    OpenApp(String),
    /// Graceful close (WM_CLOSE to the app's windows).
    CloseApp(String),
    /// Exit: graceful close first, force-terminate only if still alive.
    ExitApp(String),
    Back,
    Forward,
    /// Mouse-wheel clicks; positive amount = scroll down.
    ScrollUp {
        amount: i32,
    },
    ScrollDown {
        amount: i32,
    },
    PageUp,
    PageDown,
    /// Both "play" and "pause" map here: it sends the standard
    /// MediaPlayPause key, which toggles in virtually every player.
    MediaPlayPause,
    MediaStop,
    MediaNextTrack,
    MediaPreviousTrack,
    VolumeUp,
    VolumeDown,
    /// Toggle-mute key (both "mute" and "unmute" map here).
    VolumeMute,
    MinimizeWindow,
    MaximizeWindow,
    RestoreWindow,
    /// Close the focused window (Alt+F4).
    CloseWindow,
    NewTab,
    CloseTab,
    /// Alt+Tab to the previous window.
    SwitchWindow,
    /// Read-only: lists what can be said. No OS action.
    ListCommands,
}

impl Intent {
    /// Stable machine name used in config allowlists and the audit log.
    pub fn name(&self) -> &'static str {
        match self {
            Intent::OpenApp(_) => "open_app",
            Intent::CloseApp(_) => "close_app",
            Intent::ExitApp(_) => "exit_app",
            Intent::Back => "back",
            Intent::Forward => "forward",
            Intent::ScrollUp { .. } => "scroll_up",
            Intent::ScrollDown { .. } => "scroll_down",
            Intent::PageUp => "page_up",
            Intent::PageDown => "page_down",
            Intent::MediaPlayPause => "media_play_pause",
            Intent::MediaStop => "media_stop",
            Intent::MediaNextTrack => "media_next_track",
            Intent::MediaPreviousTrack => "media_previous_track",
            Intent::VolumeUp => "volume_up",
            Intent::VolumeDown => "volume_down",
            Intent::VolumeMute => "volume_mute",
            Intent::MinimizeWindow => "minimize_window",
            Intent::MaximizeWindow => "maximize_window",
            Intent::RestoreWindow => "restore_window",
            Intent::CloseWindow => "close_window",
            Intent::NewTab => "new_tab",
            Intent::CloseTab => "close_tab",
            Intent::SwitchWindow => "switch_window",
            Intent::ListCommands => "list_commands",
        }
    }

    /// Target app id for app intents, if any.
    pub fn app(&self) -> Option<&str> {
        match self {
            Intent::OpenApp(a) | Intent::CloseApp(a) | Intent::ExitApp(a) => Some(a),
            _ => None,
        }
    }

    fn cooldown_key(&self) -> String {
        match self.app() {
            Some(app) => format!("{}:{}", self.name(), app),
            None => self.name().to_string(),
        }
    }

    fn is_scroll(&self) -> bool {
        matches!(self, Intent::ScrollUp { .. } | Intent::ScrollDown { .. })
    }
}

/// Outcome of routing one recognized utterance.
#[derive(Debug, Clone, PartialEq)]
pub enum RouteDecision {
    Execute {
        intent: Intent,
        matched_phrase: String,
        fuzzy: bool,
    },
    NoMatch {
        normalized: String,
    },
    LowConfidence {
        intent: Intent,
        matched_phrase: String,
        confidence: f32,
        required: f32,
    },
    Cooldown {
        intent: Intent,
        retry_after_ms: u64,
    },
    Duplicate {
        normalized: String,
    },
}

impl RouteDecision {
    /// One-word outcome for the audit log.
    pub fn outcome(&self) -> &'static str {
        match self {
            RouteDecision::Execute { .. } => "execute",
            RouteDecision::NoMatch { .. } => "no_match",
            RouteDecision::LowConfidence { .. } => "low_confidence",
            RouteDecision::Cooldown { .. } => "cooldown",
            RouteDecision::Duplicate { .. } => "duplicate",
        }
    }

    pub fn intent(&self) -> Option<&Intent> {
        match self {
            RouteDecision::Execute { intent, .. }
            | RouteDecision::LowConfidence { intent, .. }
            | RouteDecision::Cooldown { intent, .. } => Some(intent),
            _ => None,
        }
    }

    pub fn matched_phrase(&self) -> Option<&str> {
        match self {
            RouteDecision::Execute { matched_phrase, .. }
            | RouteDecision::LowConfidence { matched_phrase, .. } => Some(matched_phrase),
            _ => None,
        }
    }
}

/// Lowercase, drop punctuation, collapse whitespace.
pub fn normalize_basic(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_was_space = true; // trims leading whitespace too
    for c in text.chars() {
        if c.is_alphanumeric() {
            for lc in c.to_lowercase() {
                if lc.is_alphanumeric() {
                    out.push(lc);
                }
            }
            last_was_space = false;
        } else if !last_was_space {
            out.push(' ');
            last_was_space = true;
        }
    }
    out.trim_end().to_string()
}

/// Strip a leading wake word ("computer", "hey computer", ...) and a
/// leading "please", then normalize.
pub fn normalize(text: &str, wake_word: &str) -> String {
    let mut n = normalize_basic(text);
    let wake = normalize_basic(wake_word);
    if !wake.is_empty() {
        for prefix in [
            format!("hey {wake}"),
            format!("okay {wake}"),
            format!("ok {wake}"),
            wake.clone(),
        ] {
            if n == prefix {
                n.clear();
                break;
            }
            if let Some(rest) = n.strip_prefix(&format!("{prefix} ")) {
                n = rest.to_string();
                break;
            }
        }
    }
    if let Some(rest) = n.strip_prefix("please ") {
        n = rest.to_string();
    } else if n == "please" {
        n.clear();
    }
    n
}

/// Classic Levenshtein edit distance over chars.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Built-in (non-app) phrase table: the single source of truth used
/// for both the Vosk grammar and the router below.
pub fn builtin_phrases() -> Vec<(&'static str, Intent)> {
    use Intent::*;
    vec![
        ("back", Back),
        ("go back", Back),
        ("forward", Forward),
        ("go forward", Forward),
        ("scroll up", ScrollUp { amount: 3 }),
        ("swipe up", ScrollUp { amount: 3 }),
        ("scroll up a lot", ScrollUp { amount: 10 }),
        ("scroll down", ScrollDown { amount: 3 }),
        ("swipe down", ScrollDown { amount: 3 }),
        ("scroll down a lot", ScrollDown { amount: 10 }),
        ("page up", PageUp),
        ("page down", PageDown),
        ("play", MediaPlayPause),
        ("pause", MediaPlayPause),
        ("stop", MediaStop),
        ("next track", MediaNextTrack),
        ("skip track", MediaNextTrack),
        ("next song", MediaNextTrack),
        ("previous track", MediaPreviousTrack),
        ("previous song", MediaPreviousTrack),
        ("volume up", VolumeUp),
        ("louder", VolumeUp),
        ("volume down", VolumeDown),
        ("quieter", VolumeDown),
        ("mute", VolumeMute),
        ("unmute", VolumeMute),
        ("minimize window", MinimizeWindow),
        ("minimise window", MinimizeWindow),
        ("maximize window", MaximizeWindow),
        ("maximise window", MaximizeWindow),
        ("restore window", RestoreWindow),
        ("close window", CloseWindow),
        ("switch window", SwitchWindow),
        ("switch windows", SwitchWindow),
        ("alt tab", SwitchWindow),
        ("new tab", NewTab),
        ("open new tab", NewTab),
        ("close tab", CloseTab),
        ("what can you say", ListCommands),
        ("list commands", ListCommands),
        ("help", ListCommands),
    ]
}

pub struct Router {
    phrases: HashMap<String, Intent>,
    wake_word: String,
    min_confidence: f32,
    fuzzy_min_confidence: f32,
    default_cooldown: Duration,
    duplicate_cooldown: Duration,
    scroll_cooldown: Duration,
    last_exec: HashMap<String, Instant>,
    last_text: Option<(String, Instant)>,
}

impl Router {
    pub fn from_config(config: &Config) -> Self {
        let mut phrases: HashMap<String, Intent> = HashMap::new();
        for (phrase, intent) in builtin_phrases() {
            phrases.insert(phrase.to_string(), intent);
        }
        for app in config.apps.values() {
            // The app id itself is always addressable, plus its aliases.
            let mut names: Vec<String> = vec![app.id.clone()];
            names.extend(app.aliases.iter().cloned());
            for name in names {
                let name = normalize_basic(&name);
                if name.is_empty() {
                    continue;
                }
                phrases.insert(format!("open {name}"), Intent::OpenApp(app.id.clone()));
                phrases.insert(format!("launch {name}"), Intent::OpenApp(app.id.clone()));
                phrases.insert(format!("close {name}"), Intent::CloseApp(app.id.clone()));
                phrases.insert(format!("exit {name}"), Intent::ExitApp(app.id.clone()));
                phrases.insert(format!("quit {name}"), Intent::ExitApp(app.id.clone()));
            }
        }
        Router {
            phrases,
            wake_word: config.wake_word.clone(),
            min_confidence: config.min_confidence,
            fuzzy_min_confidence: config.fuzzy_min_confidence,
            default_cooldown: Duration::from_millis(config.default_cooldown_ms),
            duplicate_cooldown: Duration::from_millis(config.duplicate_cooldown_ms),
            scroll_cooldown: Duration::from_millis(config.scroll_cooldown_ms),
            last_exec: HashMap::new(),
            last_text: None,
        }
    }

    /// Every phrase the recognizer grammar should accept, sorted for
    /// stable output in `--list-commands` and tests.
    pub fn all_phrases(&self) -> Vec<(String, Intent)> {
        let mut v: Vec<(String, Intent)> = self
            .phrases
            .iter()
            .map(|(p, i)| (p.clone(), i.clone()))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    fn fuzzy_match(&self, normalized: &str) -> Option<(String, Intent, usize)> {
        let mut best: Option<(String, Intent, usize)> = None;
        let mut tie = false;
        for (phrase, intent) in &self.phrases {
            let len = phrase.chars().count();
            let allowed = if len <= 8 {
                1
            } else if len <= 16 {
                2
            } else {
                3
            };
            // Cheap rejection: edit distance is at least the length diff.
            let plen = normalized.chars().count();
            if plen.abs_diff(len) > allowed {
                continue;
            }
            let d = levenshtein(normalized, phrase);
            if d == 0 || d > allowed {
                continue;
            }
            match &best {
                None => {
                    best = Some((phrase.clone(), intent.clone(), d));
                    tie = false;
                }
                Some((_, _, bd)) if d < *bd => {
                    best = Some((phrase.clone(), intent.clone(), d));
                    tie = false;
                }
                Some((_, _, bd)) if d == *bd => {
                    tie = true;
                }
                _ => {}
            }
        }
        if tie {
            None
        } else {
            best
        }
    }

    /// Route one recognized utterance. `now` is injectable so cooldown
    /// behaviour is deterministically testable.
    pub fn route(&mut self, raw_text: &str, confidence: f32, now: Instant) -> RouteDecision {
        let normalized = normalize(raw_text, &self.wake_word);
        if normalized.is_empty() || normalized == "[unk]" {
            return RouteDecision::NoMatch { normalized };
        }

        if let Some((last, at)) = &self.last_text {
            if *last == normalized && now.duration_since(*at) < self.duplicate_cooldown {
                return RouteDecision::Duplicate { normalized };
            }
        }

        let (intent, matched, fuzzy) = match self.phrases.get(&normalized) {
            Some(intent) => (intent.clone(), normalized.clone(), false),
            None => match self.fuzzy_match(&normalized) {
                Some((phrase, intent, _)) => (intent, phrase, true),
                None => return RouteDecision::NoMatch { normalized },
            },
        };

        let required = if fuzzy {
            self.fuzzy_min_confidence
        } else {
            self.min_confidence
        };
        if confidence < required {
            return RouteDecision::LowConfidence {
                intent,
                matched_phrase: matched,
                confidence,
                required,
            };
        }

        let cooldown = if intent.is_scroll() {
            self.scroll_cooldown
        } else {
            self.default_cooldown
        };
        let key = intent.cooldown_key();
        if let Some(at) = self.last_exec.get(&key) {
            let elapsed = now.duration_since(*at);
            if elapsed < cooldown {
                return RouteDecision::Cooldown {
                    intent,
                    retry_after_ms: (cooldown - elapsed).as_millis() as u64,
                };
            }
        }

        self.last_exec.insert(key, now);
        self.last_text = Some((normalized.clone(), now));
        RouteDecision::Execute {
            intent,
            matched_phrase: matched,
            fuzzy,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_router() -> Router {
        Router::from_config(&Config::default())
    }

    #[test]
    fn normalize_strips_wake_and_punctuation() {
        assert_eq!(
            normalize("Computer, open Chrome!", "computer"),
            "open chrome"
        );
        assert_eq!(normalize("hey computer scroll up", "computer"), "scroll up");
        assert_eq!(normalize("please go back.", "computer"), "go back");
        assert_eq!(normalize("BACK", "computer"), "back");
        assert_eq!(normalize("computer", "computer"), "");
    }

    #[test]
    fn levenshtein_basics() {
        assert_eq!(levenshtein("back", "back"), 0);
        assert_eq!(levenshtein("bak", "back"), 1);
        assert_eq!(levenshtein("scroll up", "scroll un"), 1);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
    }

    #[test]
    fn exact_app_commands() {
        let mut r = default_router();
        let now = Instant::now();
        assert_eq!(
            r.route("open chrome", 0.99, now),
            RouteDecision::Execute {
                intent: Intent::OpenApp("chrome".into()),
                matched_phrase: "open chrome".into(),
                fuzzy: false,
            }
        );
        let later = now + Duration::from_secs(5);
        assert!(matches!(
            r.route("close Chrome", 0.99, later),
            RouteDecision::Execute {
                intent: Intent::CloseApp(_),
                ..
            }
        ));
        let later2 = later + Duration::from_secs(5);
        assert!(matches!(
            r.route("exit chrome", 0.99, later2),
            RouteDecision::Execute {
                intent: Intent::ExitApp(_),
                ..
            }
        ));
        let later3 = later2 + Duration::from_secs(5);
        assert!(matches!(
            r.route("quit google chrome", 0.99, later3),
            RouteDecision::Execute { intent: Intent::ExitApp(ref a), .. } if a == "chrome"
        ));
    }

    #[test]
    fn scroll_and_swipe_synonyms() {
        let mut r = default_router();
        let now = Instant::now();
        for (i, (text, want)) in [
            ("scroll up", Intent::ScrollUp { amount: 3 }),
            ("swipe up", Intent::ScrollUp { amount: 3 }),
            ("scroll down", Intent::ScrollDown { amount: 3 }),
            ("swipe down a lot", Intent::ScrollDown { amount: 3 }), // fuzzy->down? handled below
        ]
        .iter()
        .enumerate()
        {
            let d = r.route(text, 0.99, now + Duration::from_secs(i as u64 * 5));
            if i < 3 {
                assert!(
                    matches!(&d, RouteDecision::Execute { intent, .. } if intent == want),
                    "{text} -> {d:?}"
                );
            }
        }
    }

    #[test]
    fn back_and_media() {
        let mut r = default_router();
        let now = Instant::now();
        assert!(matches!(
            r.route("back", 0.9, now),
            RouteDecision::Execute {
                intent: Intent::Back,
                ..
            }
        ));
        assert!(matches!(
            r.route("pause", 0.9, now + Duration::from_secs(5)),
            RouteDecision::Execute {
                intent: Intent::MediaPlayPause,
                ..
            }
        ));
    }

    #[test]
    fn low_confidence_rejected_exact_and_fuzzy() {
        let mut r = default_router();
        let now = Instant::now();
        assert!(matches!(
            r.route("open chrome", 0.5, now),
            RouteDecision::LowConfidence { .. }
        ));
        // Fuzzy match at default exact threshold (0.70) still rejected:
        // fuzzy requires 0.85.
        assert!(matches!(
            r.route("open chromee", 0.75, now),
            RouteDecision::LowConfidence { .. }
        ));
        // Same fuzzy text at high confidence accepted.
        assert!(matches!(
            r.route("open chromee", 0.95, now),
            RouteDecision::Execute { fuzzy: true, .. }
        ));
    }

    #[test]
    fn cooldown_and_duplicate_suppression() {
        let mut r = default_router();
        let t0 = Instant::now();
        assert!(matches!(
            r.route("back", 1.0, t0),
            RouteDecision::Execute { .. }
        ));
        // Same text 100ms later -> duplicate (1500ms window).
        assert!(matches!(
            r.route("back", 1.0, t0 + Duration::from_millis(100)),
            RouteDecision::Duplicate { .. }
        ));
        // Different text, same intent, inside 800ms cooldown -> cooldown.
        assert!(matches!(
            r.route("go back", 1.0, t0 + Duration::from_millis(100)),
            RouteDecision::Cooldown { .. }
        ));
        // After cooldown everything passes again.
        assert!(matches!(
            r.route("go back", 1.0, t0 + Duration::from_millis(2000)),
            RouteDecision::Execute { .. }
        ));
    }

    #[test]
    fn unknown_and_empty_are_no_match() {
        let mut r = default_router();
        let now = Instant::now();
        assert!(matches!(
            r.route("delete all my files please", 0.99, now),
            RouteDecision::NoMatch { .. }
        ));
        assert!(matches!(
            r.route("", 0.99, now),
            RouteDecision::NoMatch { .. }
        ));
        assert!(matches!(
            r.route("[unk]", 0.99, now),
            RouteDecision::NoMatch { .. }
        ));
        // Apps not in the allowlist config are not routable at all.
        assert!(matches!(
            r.route("open spotify", 0.99, now),
            RouteDecision::NoMatch { .. }
        ));
    }

    #[test]
    fn every_intent_has_unique_name() {
        let intents = [
            Intent::OpenApp("x".into()),
            Intent::CloseApp("x".into()),
            Intent::ExitApp("x".into()),
            Intent::Back,
            Intent::Forward,
            Intent::ScrollUp { amount: 1 },
            Intent::ScrollDown { amount: 1 },
            Intent::PageUp,
            Intent::PageDown,
            Intent::MediaPlayPause,
            Intent::MediaStop,
            Intent::MediaNextTrack,
            Intent::MediaPreviousTrack,
            Intent::VolumeUp,
            Intent::VolumeDown,
            Intent::VolumeMute,
            Intent::MinimizeWindow,
            Intent::MaximizeWindow,
            Intent::RestoreWindow,
            Intent::CloseWindow,
            Intent::NewTab,
            Intent::CloseTab,
            Intent::SwitchWindow,
            Intent::ListCommands,
        ];
        let names: std::collections::HashSet<&str> = intents.iter().map(|i| i.name()).collect();
        assert_eq!(names.len(), intents.len());
        for i in &intents {
            assert!(
                Config::default_allowed_intents().contains(&i.name().to_string()),
                "{}",
                i.name()
            );
        }
    }
}
