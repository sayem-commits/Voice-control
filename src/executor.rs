//! Execution layer: allowlist enforcement + OS actions, on a dedicated
//! worker thread.
//!
//! The pipeline thread never touches the OS: it hands finished
//! [`Intent`]s to this worker over a channel. The worker owns the
//! input-synthesis backend (enigo / Win32 `SendInput`) and is the only
//! place processes are launched or windows are closed, so a slow or
//! hung action can never stall audio capture or recognition.
//!
//! Policy (enforced here, not in the router):
//! * the intent name must be in `executor.allowed` config, and
//! * app intents must resolve to an allowlisted app whose per-action
//!   flag (`allow_launch` / `allow_close` / `allow_exit`) is true.
//!   Denials are returned as [`ExecutionOutcome::Denied`] and audit-logged
//!   by the worker. Voice-derived strings are never interpolated into a
//!   shell command: launches use `Command::new(exe).args(static_args)`.

use crate::audit::AuditLog;
use crate::config::{AppConfig, Config};
use crate::router::Intent;
use crate::win32;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One unit of work for the executor worker thread.
#[derive(Debug, Clone)]
pub struct ExecutionRequest {
    pub seq: u64,
    pub intent: Intent,
    pub transcript: String,
    pub confidence: f32,
}

/// Abstract keyboard keys the executor can send. Backends map these to
/// enigo `Key`s or Win32 virtual-key codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimpleKey {
    Alt,
    Control,
    Shift,
    Tab,
    Escape,
    F4,
    Unicode(char),
    LeftArrow,
    RightArrow,
    PageUp,
    PageDown,
    MediaPlayPause,
    MediaStop,
    MediaNextTrack,
    MediaPreviousTrack,
    VolumeUp,
    VolumeDown,
    VolumeMute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Minimize,
    Maximize,
    Restore,
}

/// OS-action backend. Implementations: enigo (Windows), Win32 SendInput
/// (Windows fallback), recording (dry-run/tests), unsupported (other OS).
pub trait Backend: Send {
    fn launch(&mut self, app: &AppConfig) -> Result<(), String>;
    /// Graceful WM_CLOSE to the app's windows. Ok(n) = windows messaged.
    fn close_graceful(&mut self, app: &AppConfig) -> Result<usize, String>;
    /// Force-terminate the app's processes. Ok(n) = processes killed.
    fn terminate(&mut self, app: &AppConfig) -> Result<usize, String>;
    fn app_running(&mut self, app: &AppConfig) -> bool;
    /// Send a key chord: press in order, release in reverse.
    fn press_chord(&mut self, keys: &[SimpleKey]) -> Result<(), String>;
    /// Mouse-wheel scroll; positive = down (wheel clicks).
    fn scroll(&mut self, clicks: i32) -> Result<(), String>;
    fn window_action(&mut self, action: WindowAction) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionOutcome {
    Done(String),
    /// Resolved and policy-checked, but dry-run: nothing was sent.
    DryRun(String),
    Denied(String),
    Failed(String),
}

impl ExecutionOutcome {
    pub fn outcome_str(&self) -> &'static str {
        match self {
            ExecutionOutcome::Done(_) => "ok",
            ExecutionOutcome::DryRun(_) => "dry_run",
            ExecutionOutcome::Denied(_) => "denied",
            ExecutionOutcome::Failed(_) => "failed",
        }
    }
    pub fn detail(&self) -> &str {
        match self {
            ExecutionOutcome::Done(d)
            | ExecutionOutcome::DryRun(d)
            | ExecutionOutcome::Denied(d)
            | ExecutionOutcome::Failed(d) => d,
        }
    }
}

fn resolve_app<'a>(
    config: &'a Config,
    intent: &Intent,
    allowed_flag: impl Fn(&AppConfig) -> bool,
    flag_name: &str,
) -> Result<&'a AppConfig, ExecutionOutcome> {
    let name = intent.app().unwrap_or("");
    match config.resolve_app(name) {
        None => Err(ExecutionOutcome::Denied(format!(
            "app '{name}' is not in the allowlist"
        ))),
        Some(app) if !allowed_flag(app) => Err(ExecutionOutcome::Denied(format!(
            "app '{}' does not allow {} (allowlist)",
            app.id, flag_name
        ))),
        Some(app) => Ok(app),
    }
}

/// The whole execution policy + dispatch, as a pure-ish function over a
/// backend. Unit-tested with [`RecordingBackend`].
pub fn execute_intent(
    intent: &Intent,
    config: &Config,
    backend: &mut dyn Backend,
) -> ExecutionOutcome {
    use Intent::*;
    // Read-only intent: no OS effect, always permitted.
    if matches!(intent, ListCommands) {
        return ExecutionOutcome::Done("listed available voice commands".to_string());
    }
    if !config.is_intent_allowed(intent.name()) {
        return ExecutionOutcome::Denied(format!(
            "intent '{}' is not in executor.allowed",
            intent.name()
        ));
    }

    let result = match intent {
        OpenApp(_) => {
            let app = match resolve_app(config, intent, |a| a.allow_launch, "launch") {
                Ok(a) => a,
                Err(o) => return o,
            };
            backend.launch(app).map(|_| format!("launched {}", app.exe))
        }
        CloseApp(_) => {
            let app = match resolve_app(config, intent, |a| a.allow_close, "close") {
                Ok(a) => a,
                Err(o) => return o,
            };
            backend
                .close_graceful(app)
                .map(|n| format!("sent WM_CLOSE to {n} window(s) of {}", app.id))
        }
        ExitApp(_) => {
            let app = match resolve_app(config, intent, |a| a.allow_exit, "exit") {
                Ok(a) => a,
                Err(o) => return o,
            };
            // 1) Ask politely (WM_CLOSE) and give it a grace period.
            let closed = backend.close_graceful(app).unwrap_or(0);
            let deadline = Instant::now() + Duration::from_millis(app.close_timeout_ms);
            let mut terminated = 0usize;
            while Instant::now() < deadline {
                if !backend.app_running(app) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(75));
            }
            if backend.app_running(app) {
                // 2) Still alive after the grace period: force it.
                match backend.terminate(app) {
                    Ok(n) => {
                        terminated = n;
                    }
                    Err(e) => return ExecutionOutcome::Failed(e),
                }
            }
            Ok(format!(
                "exit {}: closed {closed} window(s), terminated {terminated} process(es)",
                app.id
            ))
        }
        Back => backend
            .press_chord(&[SimpleKey::Alt, SimpleKey::LeftArrow])
            .map(|_| "sent Alt+Left".to_string()),
        Forward => backend
            .press_chord(&[SimpleKey::Alt, SimpleKey::RightArrow])
            .map(|_| "sent Alt+Right".to_string()),
        ScrollUp { amount } => backend
            .scroll(-*amount)
            .map(|_| format!("scrolled up {amount} click(s)")),
        ScrollDown { amount } => backend
            .scroll(*amount)
            .map(|_| format!("scrolled down {amount} click(s)")),
        PageUp => backend
            .press_chord(&[SimpleKey::PageUp])
            .map(|_| "sent PageUp".to_string()),
        PageDown => backend
            .press_chord(&[SimpleKey::PageDown])
            .map(|_| "sent PageDown".to_string()),
        MediaPlayPause => backend
            .press_chord(&[SimpleKey::MediaPlayPause])
            .map(|_| "sent MediaPlayPause".to_string()),
        MediaStop => backend
            .press_chord(&[SimpleKey::MediaStop])
            .map(|_| "sent MediaStop".to_string()),
        MediaNextTrack => backend
            .press_chord(&[SimpleKey::MediaNextTrack])
            .map(|_| "sent MediaNextTrack".to_string()),
        MediaPreviousTrack => backend
            .press_chord(&[SimpleKey::MediaPreviousTrack])
            .map(|_| "sent MediaPrevTrack".to_string()),
        VolumeUp => backend
            .press_chord(&[SimpleKey::VolumeUp])
            .map(|_| "sent VolumeUp".to_string()),
        VolumeDown => backend
            .press_chord(&[SimpleKey::VolumeDown])
            .map(|_| "sent VolumeDown".to_string()),
        VolumeMute => backend
            .press_chord(&[SimpleKey::VolumeMute])
            .map(|_| "sent VolumeMute (toggle)".to_string()),
        MinimizeWindow => backend
            .window_action(WindowAction::Minimize)
            .map(|_| "minimized foreground window".to_string()),
        MaximizeWindow => backend
            .window_action(WindowAction::Maximize)
            .map(|_| "maximized foreground window".to_string()),
        RestoreWindow => backend
            .window_action(WindowAction::Restore)
            .map(|_| "restored foreground window".to_string()),
        CloseWindow => backend
            .press_chord(&[SimpleKey::Alt, SimpleKey::F4])
            .map(|_| "sent Alt+F4".to_string()),
        NewTab => backend
            .press_chord(&[SimpleKey::Control, SimpleKey::Unicode('t')])
            .map(|_| "sent Ctrl+T".to_string()),
        CloseTab => backend
            .press_chord(&[SimpleKey::Control, SimpleKey::Unicode('w')])
            .map(|_| "sent Ctrl+W".to_string()),
        SwitchWindow => backend
            .press_chord(&[SimpleKey::Alt, SimpleKey::Tab])
            .map(|_| "sent Alt+Tab".to_string()),
        ListCommands => unreachable!("handled above"),
    };

    match result {
        Ok(detail) => ExecutionOutcome::Done(detail),
        Err(e) => ExecutionOutcome::Failed(e),
    }
}

// ---------------------------------------------------------------------
// Backends
// ---------------------------------------------------------------------

/// Records actions instead of performing them (dry-run + tests).
#[derive(Default)]
pub struct RecordingBackend {
    pub actions: Vec<String>,
    /// Scripted running-state per app id (default: not running).
    pub running: std::collections::HashMap<String, bool>,
    /// When false, `close_graceful` does not clear running state
    /// (used to exercise the exit→terminate path in tests).
    pub close_stops_app: bool,
}

impl RecordingBackend {
    pub fn new() -> Self {
        RecordingBackend {
            actions: Vec::new(),
            running: std::collections::HashMap::new(),
            close_stops_app: true,
        }
    }
}

impl Backend for RecordingBackend {
    fn launch(&mut self, app: &AppConfig) -> Result<(), String> {
        self.actions.push(format!("launch:{}:{}", app.id, app.exe));
        self.running.insert(app.id.clone(), true);
        Ok(())
    }
    fn close_graceful(&mut self, app: &AppConfig) -> Result<usize, String> {
        self.actions.push(format!("close_graceful:{}", app.id));
        if self.close_stops_app {
            self.running.insert(app.id.clone(), false);
        }
        Ok(1)
    }
    fn terminate(&mut self, app: &AppConfig) -> Result<usize, String> {
        self.actions.push(format!("terminate:{}", app.id));
        self.running.insert(app.id.clone(), false);
        Ok(1)
    }
    fn app_running(&mut self, app: &AppConfig) -> bool {
        self.running.get(&app.id).copied().unwrap_or(false)
    }
    fn press_chord(&mut self, keys: &[SimpleKey]) -> Result<(), String> {
        self.actions.push(format!("press:{keys:?}"));
        Ok(())
    }
    fn scroll(&mut self, clicks: i32) -> Result<(), String> {
        self.actions.push(format!("scroll:{clicks}"));
        Ok(())
    }
    fn window_action(&mut self, action: WindowAction) -> Result<(), String> {
        self.actions.push(format!("window:{action:?}"));
        Ok(())
    }
}

/// Virtual-key codes for the Win32 SendInput fallback backend.
#[cfg(windows)]
fn vk_of(key: SimpleKey) -> u16 {
    match key {
        SimpleKey::Alt => 0x12,     // VK_MENU
        SimpleKey::Control => 0x11, // VK_CONTROL
        SimpleKey::Shift => 0x10,   // VK_SHIFT
        SimpleKey::Tab => 0x09,     // VK_TAB
        SimpleKey::Escape => 0x1B,  // VK_ESCAPE
        SimpleKey::F4 => 0x73,      // VK_F4
        SimpleKey::Unicode(c) => {
            // Letters/digits only are needed for our chords (Ctrl+T/W).
            let up = c.to_ascii_uppercase();
            if up.is_ascii_uppercase() || up.is_ascii_digit() {
                up as u16
            } else {
                0
            }
        }
        SimpleKey::LeftArrow => 0x25,          // VK_LEFT
        SimpleKey::RightArrow => 0x27,         // VK_RIGHT
        SimpleKey::PageUp => 0x21,             // VK_PRIOR
        SimpleKey::PageDown => 0x22,           // VK_NEXT
        SimpleKey::MediaPlayPause => 0xB3,     // VK_MEDIA_PLAY_PAUSE
        SimpleKey::MediaStop => 0xB2,          // VK_MEDIA_STOP
        SimpleKey::MediaNextTrack => 0xB0,     // VK_MEDIA_NEXT_TRACK
        SimpleKey::MediaPreviousTrack => 0xB1, // VK_MEDIA_PREV_TRACK
        SimpleKey::VolumeUp => 0xAF,           // VK_VOLUME_UP
        SimpleKey::VolumeDown => 0xAE,         // VK_VOLUME_DOWN
        SimpleKey::VolumeMute => 0xAD,         // VK_VOLUME_MUTE
    }
}

#[cfg(windows)]
fn window_command(action: WindowAction) -> i32 {
    match action {
        WindowAction::Minimize => win32::SW_MINIMIZE,
        WindowAction::Maximize => win32::SW_MAXIMIZE,
        WindowAction::Restore => win32::SW_RESTORE,
    }
}

/// Windows backend using direct Win32 calls (SendInput, window/process
/// APIs). Used when the enigo feature is disabled, and as a fallback if
/// enigo initialization fails.
#[cfg(windows)]
pub struct Win32Backend;

#[cfg(windows)]
impl Backend for Win32Backend {
    fn launch(&mut self, app: &AppConfig) -> Result<(), String> {
        win32::launch_app(&app.exe, &app.args)
    }
    fn close_graceful(&mut self, app: &AppConfig) -> Result<usize, String> {
        Ok(win32::close_windows_for_exe(&app.exe_file_name()))
    }
    fn terminate(&mut self, app: &AppConfig) -> Result<usize, String> {
        Ok(win32::terminate_processes_for_exe(&app.exe_file_name()))
    }
    fn app_running(&mut self, app: &AppConfig) -> bool {
        win32::app_running(&app.exe_file_name())
    }
    fn press_chord(&mut self, keys: &[SimpleKey]) -> Result<(), String> {
        let vks: Vec<u16> = keys.iter().map(|k| vk_of(*k)).filter(|v| *v != 0).collect();
        win32::send_chord(&vks)
    }
    fn scroll(&mut self, clicks: i32) -> Result<(), String> {
        win32::send_wheel(clicks)
    }
    fn window_action(&mut self, action: WindowAction) -> Result<(), String> {
        win32::show_foreground_window(window_command(action))
    }
}

/// Primary Windows backend: enigo for synthetic input, Win32 helpers
/// for window/process operations.
#[cfg(all(windows, feature = "enigo-exec"))]
pub struct EnigoBackend {
    enigo: enigo::Enigo,
}

#[cfg(all(windows, feature = "enigo-exec"))]
impl EnigoBackend {
    pub fn new() -> Result<Self, String> {
        use enigo::Settings;
        enigo::Enigo::new(&Settings::default())
            .map(|enigo| EnigoBackend { enigo })
            .map_err(|e| format!("enigo init failed: {e:?}"))
    }
}

#[cfg(all(windows, feature = "enigo-exec"))]
fn enigo_key(key: SimpleKey) -> enigo::Key {
    use enigo::Key;
    match key {
        SimpleKey::Alt => Key::Alt,
        SimpleKey::Control => Key::Control,
        SimpleKey::Shift => Key::Shift,
        SimpleKey::Tab => Key::Tab,
        SimpleKey::Escape => Key::Escape,
        SimpleKey::F4 => Key::F4,
        SimpleKey::Unicode(c) => Key::Unicode(c),
        SimpleKey::LeftArrow => Key::LeftArrow,
        SimpleKey::RightArrow => Key::RightArrow,
        SimpleKey::PageUp => Key::PageUp,
        SimpleKey::PageDown => Key::PageDown,
        SimpleKey::MediaPlayPause => Key::MediaPlayPause,
        SimpleKey::MediaStop => Key::MediaStop,
        SimpleKey::MediaNextTrack => Key::MediaNextTrack,
        SimpleKey::MediaPreviousTrack => Key::MediaPrevTrack,
        SimpleKey::VolumeUp => Key::VolumeUp,
        SimpleKey::VolumeDown => Key::VolumeDown,
        SimpleKey::VolumeMute => Key::VolumeMute,
    }
}

#[cfg(all(windows, feature = "enigo-exec"))]
impl Backend for EnigoBackend {
    fn launch(&mut self, app: &AppConfig) -> Result<(), String> {
        win32::launch_app(&app.exe, &app.args)
    }
    fn close_graceful(&mut self, app: &AppConfig) -> Result<usize, String> {
        Ok(win32::close_windows_for_exe(&app.exe_file_name()))
    }
    fn terminate(&mut self, app: &AppConfig) -> Result<usize, String> {
        Ok(win32::terminate_processes_for_exe(&app.exe_file_name()))
    }
    fn app_running(&mut self, app: &AppConfig) -> bool {
        win32::app_running(&app.exe_file_name())
    }
    fn press_chord(&mut self, keys: &[SimpleKey]) -> Result<(), String> {
        use enigo::{Direction, Keyboard};
        if keys.is_empty() {
            return Ok(());
        }
        // Modifiers down, final key clicked, modifiers up (reverse).
        let (mods, last) = keys.split_at(keys.len() - 1);
        for k in mods {
            self.enigo
                .key(enigo_key(*k), Direction::Press)
                .map_err(|e| format!("enigo key press failed: {e:?}"))?;
        }
        self.enigo
            .key(enigo_key(last[0]), Direction::Click)
            .map_err(|e| format!("enigo key click failed: {e:?}"))?;
        for k in mods.iter().rev() {
            let _ = self.enigo.key(enigo_key(*k), Direction::Release);
        }
        Ok(())
    }
    fn scroll(&mut self, clicks: i32) -> Result<(), String> {
        use enigo::{Axis, Mouse};
        // enigo: positive length scrolls down.
        self.enigo
            .scroll(clicks, Axis::Vertical)
            .map_err(|e| format!("enigo scroll failed: {e:?}"))
    }
    fn window_action(&mut self, action: WindowAction) -> Result<(), String> {
        win32::show_foreground_window(window_command(action))
    }
}

/// Non-Windows live backend: real launches, everything else unsupported
/// (audited as failed). The supported live platform is Windows 10 x64.
#[cfg(not(windows))]
pub struct FallbackBackend;

#[cfg(not(windows))]
impl Backend for FallbackBackend {
    fn launch(&mut self, app: &AppConfig) -> Result<(), String> {
        win32::launch_app(&app.exe, &app.args)
    }
    fn close_graceful(&mut self, _app: &AppConfig) -> Result<usize, String> {
        Err("close is only supported on Windows".to_string())
    }
    fn terminate(&mut self, _app: &AppConfig) -> Result<usize, String> {
        Err("terminate is only supported on Windows".to_string())
    }
    fn app_running(&mut self, _app: &AppConfig) -> bool {
        false
    }
    fn press_chord(&mut self, _keys: &[SimpleKey]) -> Result<(), String> {
        Err("synthetic input is only supported on Windows".to_string())
    }
    fn scroll(&mut self, _clicks: i32) -> Result<(), String> {
        Err("scroll is only supported on Windows".to_string())
    }
    fn window_action(&mut self, _action: WindowAction) -> Result<(), String> {
        Err("window actions are only supported on Windows".to_string())
    }
}

/// Pick the backend for this process. Dry-run always records.
pub fn make_backend(dry_run: bool) -> Box<dyn Backend> {
    if dry_run {
        return Box::new(RecordingBackend::new());
    }
    #[cfg(all(windows, feature = "enigo-exec"))]
    {
        match EnigoBackend::new() {
            Ok(b) => return Box::new(b),
            Err(e) => {
                eprintln!("[voice-control] WARNING: {e}; falling back to Win32 SendInput backend");
            }
        }
    }
    #[cfg(windows)]
    {
        Box::new(Win32Backend)
    }
    #[cfg(not(windows))]
    {
        Box::new(FallbackBackend)
    }
}

// ---------------------------------------------------------------------
// Worker thread
// ---------------------------------------------------------------------

/// Spawn the executor worker thread. Owns the backend + config clone;
/// audits every outcome. Returns the request sender; dropping it (after
/// the pipeline exits) ends the thread.
pub fn spawn_executor_worker(
    config: Config,
    backend: Box<dyn Backend>,
    audit: Arc<AuditLog>,
) -> (Sender<ExecutionRequest>, std::thread::JoinHandle<()>) {
    let (tx, rx) = channel::<ExecutionRequest>();
    let handle = std::thread::Builder::new()
        .name("executor".to_string())
        .spawn(move || {
            let mut backend = backend;
            while let Ok(req) = rx.recv() {
                let outcome = execute_intent(&req.intent, &config, &mut *backend);
                let outcome = if config.dry_run {
                    match &outcome {
                        ExecutionOutcome::Done(d) => {
                            ExecutionOutcome::DryRun(format!("dry-run: {d}"))
                        }
                        other => other.clone(),
                    }
                } else {
                    outcome
                };
                println!(
                    "[voice-control] seq={} intent={} app={} -> {} ({})",
                    req.seq,
                    req.intent.name(),
                    req.intent.app().unwrap_or("-"),
                    outcome.outcome_str(),
                    outcome.detail()
                );
                audit.execution(
                    req.seq,
                    &req.intent,
                    outcome.outcome_str(),
                    outcome.detail(),
                );
            }
            eprintln!("[voice-control] executor worker stopped");
        })
        .expect("spawn executor thread");
    (tx, handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_with_chrome() -> Config {
        Config::default()
    }

    #[test]
    fn open_close_exit_happy_path() {
        let cfg = cfg_with_chrome();
        let mut b = RecordingBackend::new();
        let o = execute_intent(&Intent::OpenApp("chrome".into()), &cfg, &mut b);
        assert_eq!(o.outcome_str(), "ok", "{o:?}");
        assert!(
            b.actions.iter().any(|a| a.starts_with("launch:chrome:")),
            "{:?}",
            b.actions
        );

        let o = execute_intent(&Intent::CloseApp("chrome".into()), &cfg, &mut b);
        assert_eq!(o.outcome_str(), "ok", "{o:?}");

        // Exit with close_stops_app=true: no terminate needed.
        let o = execute_intent(&Intent::ExitApp("chrome".into()), &cfg, &mut b);
        assert_eq!(o.outcome_str(), "ok", "{o:?}");
        assert!(
            !b.actions.iter().any(|a| a.starts_with("terminate:")),
            "{:?}",
            b.actions
        );
    }

    #[test]
    fn exit_escalates_to_terminate() {
        let cfg = cfg_with_chrome();
        let mut b = RecordingBackend::new();
        b.close_stops_app = false;
        b.running.insert("chrome".into(), true);
        // Shrink the grace period so the test is fast.
        let mut cfg = cfg;
        cfg.apps.get_mut("chrome").unwrap().close_timeout_ms = 150;
        let o = execute_intent(&Intent::ExitApp("chrome".into()), &cfg, &mut b);
        assert_eq!(o.outcome_str(), "ok", "{o:?}");
        assert!(
            b.actions.iter().any(|a| a.starts_with("terminate:chrome")),
            "{:?}",
            b.actions
        );
    }

    #[test]
    fn unlisted_app_is_denied() {
        let cfg = cfg_with_chrome();
        let mut b = RecordingBackend::new();
        let o = execute_intent(&Intent::OpenApp("spotify".into()), &cfg, &mut b);
        assert_eq!(o.outcome_str(), "denied", "{o:?}");
        assert!(b.actions.is_empty());
    }

    #[test]
    fn per_app_flags_enforced() {
        let mut cfg = cfg_with_chrome();
        cfg.apps.get_mut("chrome").unwrap().allow_exit = false;
        let mut b = RecordingBackend::new();
        let o = execute_intent(&Intent::ExitApp("chrome".into()), &cfg, &mut b);
        assert_eq!(o.outcome_str(), "denied", "{o:?}");
        // Close is still allowed.
        let o = execute_intent(&Intent::CloseApp("chrome".into()), &cfg, &mut b);
        assert_eq!(o.outcome_str(), "ok", "{o:?}");
    }

    #[test]
    fn intent_allowlist_enforced() {
        let mut cfg = cfg_with_chrome();
        cfg.allowed_intents.retain(|i| i != "scroll_up");
        let mut b = RecordingBackend::new();
        let o = execute_intent(&Intent::ScrollUp { amount: 3 }, &cfg, &mut b);
        assert_eq!(o.outcome_str(), "denied", "{o:?}");
        assert!(b.actions.is_empty());
        // list_commands is read-only and bypasses the allowlist.
        let o = execute_intent(&Intent::ListCommands, &cfg, &mut b);
        assert_eq!(o.outcome_str(), "ok", "{o:?}");
    }

    #[test]
    fn key_and_scroll_intents_map_to_backend() {
        let cfg = cfg_with_chrome();
        let mut b = RecordingBackend::new();
        assert_eq!(
            execute_intent(&Intent::Back, &cfg, &mut b).outcome_str(),
            "ok"
        );
        assert_eq!(
            execute_intent(&Intent::ScrollDown { amount: 3 }, &cfg, &mut b).outcome_str(),
            "ok"
        );
        assert_eq!(
            execute_intent(&Intent::ScrollUp { amount: 3 }, &cfg, &mut b).outcome_str(),
            "ok"
        );
        assert_eq!(
            execute_intent(&Intent::MediaPlayPause, &cfg, &mut b).outcome_str(),
            "ok"
        );
        assert!(b.actions.iter().any(|a| a == "scroll:3"), "{:?}", b.actions);
        assert!(
            b.actions.iter().any(|a| a == "scroll:-3"),
            "{:?}",
            b.actions
        );
        assert!(
            b.actions
                .iter()
                .any(|a| a.starts_with("press:[Alt, LeftArrow]")),
            "{:?}",
            b.actions
        );
    }
}
