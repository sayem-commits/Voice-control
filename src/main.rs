//! VoiceControl entry point.
//!
//! Modes:
//! * (default) live voice control: microphone → Vosk grammar engine →
//!   router → executor worker. Needs `--features windows-live` build +
//!   speech model + libvosk (see README / docs/BUNDLING.md).
//! * `--simulate-text "open chrome"` — one-shot: route one transcript
//!   through the full safety pipeline and exit (CI smoke test).
//! * `--text-input` — type commands on stdin; same pipeline, no mic.
//! * `--list-commands` — print every recognized phrase, exit.
//! * `--init-config [path]` — write the example config, exit.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::mpsc;
use std::sync::Arc;

use voice_control::audio;
use voice_control::audit::{default_audit_path, AuditLog};
use voice_control::config::{self, Config, GateModeSetting};
use voice_control::engine;
use voice_control::executor;
use voice_control::gate::Gate;
use voice_control::pipeline::{AudioCmd, Dispatcher, PipelineMsg};
use voice_control::router::Router;
use voice_control::tray;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
VoiceControl — offline Windows 10 voice controller (Rust + Vosk)

USAGE:
  voice-control [OPTIONS]

OPTIONS:
  --config <path>          Config file (default: ./config.toml or next to the exe)
  --model-dir <path>       Vosk model dir (default: models/vosk-model-small-en-us-0.15)
  --audit-log <path>       Audit log path (default: %LOCALAPPDATA%\\VoiceControl\\audit.jsonl)
  --dry-run                Resolve/audit everything, perform no OS actions
  --simulate-text <text>   Route one transcript through the pipeline, then exit
                           (exit code 0 = routed to execution, 3 = rejected)
  --text-input             Interactive stdin mode (type commands; \"quit\" exits)
  --list-commands          Print all recognized phrases and exit
  --init-config[=path]     Write the example config (default path: config.toml) and exit
  -h, --help               Show this help
  -V, --version            Show version

LIVE MODE (default, no flags):
  Requires a build with --features windows-live, libvosk.dll next to the
  exe, and the speech model. Press Ctrl+Alt+V (or click the tray icon)
  to open the listening window, then say e.g. \"open chrome\".

EXAMPLES:
  voice-control --simulate-text \"scroll down\" --dry-run
  voice-control --text-input --dry-run
  voice-control --list-commands
";

#[derive(Debug, Default)]
struct Args {
    config: Option<PathBuf>,
    model_dir: Option<PathBuf>,
    audit_log: Option<PathBuf>,
    dry_run: bool,
    simulate_text: Option<String>,
    text_input: bool,
    list_commands: bool,
    init_config: Option<Option<PathBuf>>,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut args = Args::default();
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        let (flag, inline_val) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        macro_rules! take_value {
            () => {{
                if let Some(v) = &inline_val {
                    v.clone()
                } else {
                    i += 1;
                    match argv.get(i) {
                        Some(v) => v.clone(),
                        None => return Err(format!("{flag} requires a value")),
                    }
                }
            }};
        }
        match flag.as_str() {
            "-h" | "--help" => {
                use std::io::Write as _;
                let _ = write!(std::io::stdout(), "{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("voice-control {VERSION}");
                std::process::exit(0);
            }
            "--dry-run" => args.dry_run = true,
            "--text-input" => args.text_input = true,
            "--list-commands" => args.list_commands = true,
            "--config" => args.config = Some(PathBuf::from(take_value!())),
            "--model-dir" => args.model_dir = Some(PathBuf::from(take_value!())),
            "--audit-log" => args.audit_log = Some(PathBuf::from(take_value!())),
            "--simulate-text" => args.simulate_text = Some(take_value!()),
            "--init-config" => {
                args.init_config = Some(inline_val.map(PathBuf::from));
            }
            other => return Err(format!("unknown argument '{other}' (try --help)")),
        }
        i += 1;
    }
    Ok(args)
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|x| x.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn find_config(explicit: &Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.clone());
    }
    let cwd = PathBuf::from("config.toml");
    if cwd.exists() {
        return Some(cwd);
    }
    let beside_exe = exe_dir().join("config.toml");
    if beside_exe.exists() {
        return Some(beside_exe);
    }
    None
}

fn resolve_model_dir(explicit: &Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p.clone();
    }
    if let Ok(env) = std::env::var("VOICE_CONTROL_MODEL") {
        if !env.is_empty() {
            return PathBuf::from(env);
        }
    }
    let candidates = [
        exe_dir().join("models/vosk-model-small-en-us-0.15"),
        PathBuf::from("models/vosk-model-small-en-us-0.15"),
        exe_dir().join("vosk-model-small-en-us-0.15"),
    ];
    for c in &candidates {
        if c.join("am").join("final.mdl").exists() {
            return c.clone();
        }
    }
    candidates[0].clone()
}

fn model_missing_message(model_dir: &Path) -> String {
    format!(
        "speech model not found at {} (expected am/final.mdl inside). \
         Fetch it with scripts/get-model.ps1 (Windows PowerShell) or download \
         vosk-model-small-en-us-0.15.zip from https://alphacephei.com/vosk/models \
         and extract it there. Models are deliberately not kept in git.",
        model_dir.display()
    )
}

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("voice-control: error: {e}");
            2
        }
    };
    std::process::exit(code);
}

fn run() -> Result<i32, String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(&argv)?;

    if let Some(path_opt) = &args.init_config {
        let path = path_opt
            .clone()
            .unwrap_or_else(|| PathBuf::from("config.toml"));
        std::fs::write(&path, config::DEFAULT_CONFIG_TEXT)
            .map_err(|e| format!("could not write {}: {e}", path.display()))?;
        println!("wrote example config to {}", path.display());
        return Ok(0);
    }

    // --- configuration -------------------------------------------------
    let cfg_path = find_config(&args.config);
    let mut cfg: Config = match &cfg_path {
        Some(p) => {
            let c = config::load(p)?;
            println!("[voice-control] config: {}", p.display());
            c
        }
        None => {
            println!(
                "[voice-control] no config.toml found; using built-in defaults \
                 (run with --init-config to create one)"
            );
            Config::default()
        }
    };
    if args.dry_run {
        cfg.dry_run = true;
    }
    cfg.validate()?;

    let router = Router::from_config(&cfg);

    if args.list_commands {
        let mut out = std::io::stdout().lock();
        // Ignore write errors (e.g. pipe closed by `head`): listing is
        // informational and must not panic on EPIPE.
        let _ = writeln!(
            out,
            "Recognized commands (gate: {}):",
            cfg.gate_mode.as_str()
        );
        for (phrase, intent) in router.all_phrases() {
            match intent.app() {
                Some(app) => {
                    let _ = writeln!(out, "  {phrase:<32} -> {} [{app}]", intent.name());
                }
                None => {
                    let _ = writeln!(out, "  {phrase:<32} -> {}", intent.name());
                }
            }
        }
        return Ok(0);
    }

    // --- audit log -----------------------------------------------------
    let audit_path = args.audit_log.clone().unwrap_or_else(default_audit_path);
    let audit = Arc::new(AuditLog::open(audit_path)?);
    audit.lifecycle(
        "startup",
        &format!(
            "dry_run={} gate={} wake_word={}",
            cfg.dry_run,
            cfg.gate_mode.as_str(),
            cfg.wake_word
        ),
    );
    println!("[voice-control] audit log: {}", audit.path().display());
    if cfg.gate_mode == GateModeSetting::Always {
        eprintln!(
            "[voice-control] WARNING: gate.mode = \"always\" — the command grammar \
             listens continuously. Prefer push-to-talk for real use."
        );
    }
    if cfg.dry_run {
        println!("[voice-control] DRY RUN: commands will be routed and audited, but no OS actions will be performed.");
    }

    let seq = Arc::new(AtomicU64::new(0));

    // --- one-shot simulated transcript ---------------------------------
    if let Some(text) = &args.simulate_text {
        let (tx, handle) = executor::spawn_executor_worker(
            cfg.clone(),
            executor::make_backend(cfg.dry_run),
            audit.clone(),
        );
        let mut dispatcher = Dispatcher::new(router, tx.clone(), audit.clone(), seq);
        let decision = dispatcher.handle(text, 1.0);
        drop(dispatcher);
        drop(tx);
        let _ = handle.join();
        audit.lifecycle("shutdown", "simulate-text complete");
        return Ok(if decision.outcome() == "execute" {
            0
        } else {
            3
        });
    }

    // --- interactive text input ----------------------------------------
    if args.text_input {
        let (tx, handle) = executor::spawn_executor_worker(
            cfg.clone(),
            executor::make_backend(cfg.dry_run),
            audit.clone(),
        );
        let mut dispatcher = Dispatcher::new(router, tx.clone(), audit.clone(), seq);
        println!("[voice-control] text input mode — type a command, or \"quit\" to exit.");
        let stdin = std::io::stdin();
        let mut line = String::new();
        loop {
            print!("> ");
            let _ = std::io::stdout().flush();
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) => break, // EOF
                Ok(_) => {}
                Err(_) => break,
            }
            let text = line.trim();
            if text.eq_ignore_ascii_case("quit") || text.eq_ignore_ascii_case("exit") {
                break;
            }
            if text.is_empty() {
                continue;
            }
            let _ = dispatcher.handle(text, 1.0);
        }
        drop(dispatcher);
        drop(tx);
        let _ = handle.join();
        audit.lifecycle("shutdown", "text-input complete");
        return Ok(0);
    }

    // --- live mode -------------------------------------------------------
    if !engine::vosk_compiled_in() {
        return Err(
            "live mode needs the vosk engine, but this binary was built without it. \
             Rebuild with: cargo build --release --target x86_64-pc-windows-msvc --features windows-live \
             (requires libvosk from scripts/get-runtime.ps1; see docs/BUNDLING.md), \
             or use --text-input / --simulate-text."
                .to_string(),
        );
    }
    if !audio::audio_compiled_in() {
        return Err(
            "live mode needs microphone capture, but this binary was built without it. \
             Rebuild with --features windows-live, or use --text-input / --simulate-text."
                .to_string(),
        );
    }
    let model_dir = resolve_model_dir(&args.model_dir);
    if !model_dir.join("am").join("final.mdl").exists() {
        return Err(model_missing_message(&model_dir));
    }

    let phrases: Vec<String> = router
        .all_phrases()
        .iter()
        .map(|(p, _)| p.clone())
        .collect();
    let command_engine = engine::build_live_engine(&model_dir, &phrases)?;
    let wake_engine = if cfg.gate_mode == GateModeSetting::WakeWord {
        Some(engine::build_wake_engine(&model_dir, &cfg.wake_word)?)
    } else {
        None
    };

    let (exec_tx, exec_handle) = executor::spawn_executor_worker(
        cfg.clone(),
        executor::make_backend(cfg.dry_run),
        audit.clone(),
    );

    let dispatcher = Dispatcher::new(router, exec_tx, audit.clone(), seq);
    let gate = Gate::from_config(&cfg);

    let (pipeline_tx, pipeline_rx) = mpsc::sync_channel::<PipelineMsg>(128);
    let (audio_cmd_tx, audio_cmd_rx) = mpsc::channel::<AudioCmd>();

    let pipeline_handle = std::thread::Builder::new()
        .name("pipeline".to_string())
        .spawn(move || {
            voice_control::pipeline::run_pipeline(
                pipeline_rx,
                audio_cmd_tx,
                gate,
                command_engine,
                wake_engine,
                dispatcher,
            )
        })
        .map_err(|e| format!("could not spawn pipeline thread: {e}"))?;

    // Gate control: tray+hotkey on Windows, stdin fallback elsewhere.
    let tray_handle = tray::spawn_tray(pipeline_tx.clone());
    if tray_handle.is_none() {
        eprintln!(
            "[voice-control] no tray on this platform; type \"toggle\" + Enter on stdin \
             to open/close the listening window, \"quit\" to exit."
        );
        let stdin_tx = pipeline_tx.clone();
        std::thread::Builder::new()
            .name("stdin-gate".to_string())
            .spawn(move || stdin_gate_thread(stdin_tx))
            .map_err(|e| format!("could not spawn stdin gate thread: {e}"))?;
    }

    let audio_handle = audio::spawn_audio_thread(pipeline_tx.clone(), audio_cmd_rx);

    print_banner(&cfg, &model_dir, tray_handle.is_some());

    // Register the audit handle before blocking on the pipeline.
    let _ = pipeline_handle.join();
    let _ = audio_handle.join();
    let _ = exec_handle.join();
    audit.lifecycle("shutdown", "live mode exited");
    Ok(0)
}

/// Fallback gate control when there is no tray: read stdin lines.
fn stdin_gate_thread(tx: mpsc::SyncSender<PipelineMsg>) {
    use std::io::BufRead;
    let stdin = std::io::stdin();
    let is_term = stdin.is_terminal();
    for line in stdin.lock().lines() {
        match line {
            Ok(text) => {
                let t = text.trim();
                if t.eq_ignore_ascii_case("toggle") {
                    let _ = tx.send(PipelineMsg::GateToggle);
                } else if t.eq_ignore_ascii_case("quit") || t.eq_ignore_ascii_case("exit") {
                    let _ = tx.send(PipelineMsg::Shutdown);
                    return;
                }
            }
            Err(_) => break,
        }
    }
    // EOF: only shut down if a human was at a terminal (Ctrl+D);
    // a piped/closed stdin must not kill a live session instantly.
    if is_term {
        let _ = tx.send(PipelineMsg::Shutdown);
    }
}

fn print_banner(cfg: &Config, model_dir: &Path, has_tray: bool) {
    println!("VoiceControl {VERSION} — fully offline, local recognition only.");
    println!("  model:  {}", model_dir.display());
    match cfg.gate_mode {
        GateModeSetting::PushToTalk => {
            if has_tray {
                println!("  gate:   push-to-talk — press Ctrl+Alt+V (or click the tray icon), then speak.");
            } else {
                println!("  gate:   push-to-talk — type \"toggle\" on stdin, then speak.");
            }
            println!("          (the microphone is paused while idle — near-zero idle CPU)");
        }
        GateModeSetting::WakeWord => {
            println!(
                "  gate:   wake-word — say \"{}\" first, then the command.",
                cfg.wake_word
            );
        }
        GateModeSetting::Always => {
            println!("  gate:   always listening (test mode).");
        }
    }
    println!("  try:    \"open chrome\", \"scroll down\", \"back\", \"close chrome\"");
    println!("  run --list-commands for everything. Ctrl+C or tray Exit to quit.");
    let _ = std::io::stdout().flush();
}
