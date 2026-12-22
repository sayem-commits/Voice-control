# VoiceControl

A standalone **Windows 10 (x64) desktop voice controller written in Rust** —
fully offline, with its own embedded speech engine and **no external
voice-assistant dependency** (no cloud, no Alexa/Google/Home Assistant, no
always-listening service). Audio is captured locally, recognized locally with
a grammar-constrained [Vosk](https://alphacephei.com/vosk) model, routed by a
deterministic command router, and executed only through a config allowlist —
with a full audit log of every decision.

```
You say "open chrome"
  → microphone paused until you press Ctrl+Alt+V   (push-to-talk gate)
  → Vosk grammar engine hears only known commands  (embedded, local)
  → confidence + cooldown checks                   (no accidental triggers)
  → router resolves to OpenApp("chrome")           (deterministic)
  → allowlist check in executor worker thread      (config must permit it)
  → enigo/Win32 launches chrome.exe                (no shell, fixed args)
  → audit log records every step                   (JSONL)
```

## Status & platform

- **Target:** Windows 10 1809+ (build 17763) x64, microphone required.
  Built and packaged for `x86_64-pc-windows-msvc`; CI
  (`.github/workflows/build.yml`, windows-2022) compiles the release binary,
  builds the Inno Setup installer, smoke-tests the installed app, and
  verifies silent uninstall.
- **Speech:** English (en-US) small Vosk model — the only model family that
  supports Vosk grammar mode. See *Limitations*.
- **Privacy:** no network activity at runtime, no telemetry, no accounts.
  The model and the Vosk native library are downloaded once at
  build/package time by the scripts in `scripts/` — they are **never in git**.

## Commands

| Say this | What happens |
|---|---|
| `open chrome` / `launch notepad` | Launch an allowlisted app (also: `open google chrome`) |
| `close chrome` | Gracefully close the app's window(s) (`WM_CLOSE`) |
| `exit chrome` / `quit chrome` | Graceful close, then force-terminate if still running after a grace period |
| `back` / `go back` | Alt+← in the focused app (browser back) |
| `forward` | Alt+→ |
| `scroll up` / `swipe up` | Scroll up 3 clicks (`scroll up a lot` = 10) |
| `scroll down` / `swipe down` | Scroll down 3 clicks (`scroll down a lot` = 10) |
| `page up` / `page down` | PageUp / PageDown key |
| `play` / `pause` | Media Play/Pause toggle key |
| `stop`, `next track`, `previous track` (`…song` also works) | Transport keys |
| `volume up` / `volume down` / `louder` / `quieter` | Volume keys |
| `mute` / `unmute` | Mute toggle key |
| `minimize window` / `maximize window` / `restore window` | Foreground window |
| `close window` | Alt+F4 on the focused window |
| `new tab` / `close tab` | Ctrl+T / Ctrl+W in the focused app |
| `switch window` | Alt+Tab |
| `what can you say` / `list commands` / `help` | Lists commands (read-only) |

Every phrase above — plus `open/close/exit/quit/launch <alias>` for each app
in **your** config — is printed by `voice-control --list-commands`, and the
exact same list generates the recognizer grammar. The recognizer *cannot*
produce text outside this list (plus `[unk]`), so no free-form speech can
ever reach the executor. Anything not allowlisted in config is denied and
audit-logged (e.g. without a `[apps.spotify]` entry, "open spotify" is not
even routable).

## Safety model (why it won't fire by accident)

1. **Gating.** Default *push-to-talk*: press `Ctrl+Alt+V` (or click the tray
   icon) → the mic stream resumes for one command (6 s window). While idle
   the capture stream is **paused** — near-zero idle CPU and immune to TV /
   conversation. Alternatives: *wake-word* ("computer, …") or *always*
   (explicit test-only opt-in). See `src/gate.rs`.
2. **Grammar-constrained local recognition.** Embedded Vosk
   (`vosk-model-small-en-us-0.15`) with a phrase grammar generated from the
   router table. Only final results act; partials are ignored.
3. **Confidence thresholds.** Mean word confidence must clear
   `min_confidence` (default 0.70); fuzzy near-miss text matches need
   `fuzzy_min_confidence` (default 0.85).
4. **Cooldowns & duplicate suppression.** The same intent can't re-fire
   inside its cooldown (default 800 ms; scroll 350 ms), and an identical
   transcript inside 1.5 s is dropped as a duplicate.
5. **Allowlist execution.** The executor worker thread re-checks config:
   the intent must be in `executor.allowed`, the app must be listed under
   `[apps.*]` with the matching `allow_launch/close/exit` flag, and launches
   run the configured `.exe` directly — **no shell, no voice-derived
   arguments**.
6. **Audit log.** Every utterance and execution attempt (including denials)
   is appended as JSONL to
   `%LOCALAPPDATA%\VoiceControl\audit.jsonl` — see `--audit-log` to override.

Details: [docs/SECURITY.md](docs/SECURITY.md) ·
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Quick start

### A. Install (Windows, recommended)

1. Get `VoiceControl-Setup-<version>.exe` from the GitHub Actions artifact
   of the `build-windows` workflow (or build it yourself, below).
2. Run it — per-user install to `%LOCALAPPDATA%\Programs\VoiceControl`,
   no admin needed. It installs the VC++ runtime if missing, creates
   Start-menu/desktop shortcuts, and (if you kept the *Speech model*
   component) the en-US model.
3. Launch **VoiceControl**, press **Ctrl+Alt+V**, say *"open chrome"*.
4. No model included? Run
   `powershell -ExecutionPolicy Bypass -File scripts\get-model.ps1` from the
   install dir (or the repo) and restart the app.

Uninstall from Windows Settings → Apps. Your `config.toml` edits in the
install dir and the audit log in `%LOCALAPPDATA%\VoiceControl` are kept on
purpose (the log is your history; delete it manually anytime).

### B. Portable bundle

Same files without an installer: `VoiceControl-portable-win-x64.zip`
(CI artifact) or `scripts\stage-bundle.ps1` output — unzip anywhere, run
`voice-control.exe` from that folder (DLLs and `config.toml` must stay
beside it; model under `models\vosk-model-small-en-us-0.15\`).

### C. Try the pipeline anywhere (no mic, no Windows needed)

The deterministic core builds dependency-free on any OS:

```bash
cargo test --no-default-features
cargo run --no-default-features -- --list-commands
cargo run --no-default-features -- --simulate-text "open chrome" --dry-run
cargo run --no-default-features -- --text-input --dry-run   # type commands, "quit" exits
```

`--simulate-text` exit codes: `0` = routed to execution, `3` = rejected
(no match / low confidence / cooldown / duplicate). `--dry-run` resolves and
audits everything (including allowlist denials) but performs no OS actions —
this is what CI smoke-tests use.

### D. Build the real thing on Windows

Prerequisites: Rust (stable, MSVC), PowerShell. One shot:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1 -WithModel
```

Or step by step:

```powershell
.\scripts\get-runtime.ps1     # libvosk + MinGW DLLs -> runtime\vosk-lib, VC++ redist -> runtime\
.\scripts\get-model.ps1       # speech model -> models\ (SHA-256 pinned)
$env:VOSK_LIB_PATH = "$PWD\runtime\vosk-lib"
cargo build --release --target x86_64-pc-windows-msvc --features windows-live
.\scripts\stage-bundle.ps1 -WithModel
# run .\staging\voice-control.exe, or compile installer\voice-control.iss with Inno Setup 6 (ISCC.exe)
```

## Configuration

`config.toml` (created from `config.example.toml` by the installer, or via
`--init-config`). Sections: `[gate]` (mode/wake word/windows),
`[recognition]` (confidence thresholds), `[cooldowns]`, `[executor]`
(`dry_run`, intent `allowed` list), and one `[apps.<id>]` per allowlisted
program (`exe`, spoken `aliases`, static `args`, `allow_launch/close/exit`,
`close_timeout_ms`). Comments in the example file explain every key. The
parser is a small documented TOML subset (see `src/config.rs`) so the
security policy file stays trivially auditable; voice input can never
modify it.

Defaults out of the box: push-to-talk, wake word `computer`, and three
allowlisted apps — Chrome (`C:\Program Files\Google\Chrome\Application\chrome.exe`),
Notepad, Calculator. Edit paths if your installs differ, then check the
audit log: a launch that fails shows up as `outcome:"failed"` with the OS
error, and a blocked one as `outcome:"denied"` with the reason.

## Audit log

`%LOCALAPPDATA%\VoiceControl\audit.jsonl`, one JSON object per line:
`decision` events (transcript, confidence, matched phrase, outcome) and
`execution` events (intent, outcome `ok|dry_run|denied|failed`, detail).
Example:

```json
{"ts":"2026-12-22T06:46:13Z","event":"decision","seq":0,"transcript":"open chrome","confidence":1.000,"outcome":"execute","intent":"open_app","app":"chrome","matched":"open chrome","fuzzy":false}
{"ts":"2026-12-22T06:46:13Z","event":"execution","seq":0,"intent":"open_app","app":"chrome","outcome":"dry_run","detail":"dry-run: launched C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"}
```

## How it works

Four threads, strictly separated so OS actions can never block audio:

```
mic ─cpal─▶ audio thread ─samples─▶ pipeline thread ─intent─▶ executor worker ─▶ enigo / Win32
tray+Ctrl+Alt+V ───────────────────▶ pipeline (gate)               │
texts (--simulate-text/--text-input) ─▶ Dispatcher (router+audit) ─┘   audit log (JSONL)
idle push-to-talk: cpal stream PAUSED (pipeline sends Pause) ─ near-zero idle CPU
```

- **`src/audio.rs`** — cpal capture, downmix + linear resample to 16 kHz mono.
- **`src/engine.rs`** — `Engine` trait; `VoskEngine` (embedded, grammar mode).
- **`src/gate.rs`** — push-to-talk / wake-word / always state machine.
- **`src/router.rs`** — normalization, exact+fuzzy matching, confidence,
  cooldowns → `Intent`.
- **`src/executor.rs`** — allowlist policy + worker thread; enigo backend
  (with a Win32 `SendInput` fallback backend).
- **`src/win32.rs`** — direct-FFI user32/kernel32 helpers: window enum by
  process image, `WM_CLOSE`, terminate, toolhelp snapshots, `SendInput`.
- **`src/tray.rs`** — tray icon + `Ctrl+Alt+V` hotkey message loop.
- **`src/pipeline.rs` / `src/audit.rs` / `src/config.rs`** — glue, JSONL log,
  config.

Full tour: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) ·
Exact runtime/DLL contents: [docs/BUNDLING.md](docs/BUNDLING.md).

### Why features flags?

The core (router/config/gate/audit/executor *policy*) has **zero
dependencies** and builds/tests anywhere with `--no-default-features`.
Native pieces are opt-in features so the safety-critical logic is always
verifiable offline:

| Feature | What it provides |
|---|---|
| `audio-cpal` | microphone capture (cpal/WASAPI) |
| `vosk-engine` | embedded Vosk recognizer (needs libvosk — `scripts/get-runtime.ps1`) |
| `enigo-exec` | synthetic input via enigo |
| `windows-live` | all three — the real Windows build |

A binary built without `windows-live` refuses live mode with build
instructions instead of silently pretending to listen; text modes always work.

## CI

- `linux-tests` — `cargo fmt --check`, clippy `-D warnings`, core tests,
  binary smoke tests (ubuntu-latest).
- `build-windows` — tests → fetch runtime/model → release build
  (`--features windows-live`) → stage bundle → Inno Setup compile →
  portable smoke tests → silent install → installed-app smoke test →
  silent uninstall verification → upload installer + portable zip artifacts.

## Limitations & honest notes

- **English (US) only**, matching the small model's language; grammar mode
  requires one of Vosk's small models.
- Push-to-talk is a **toggle** (press once to open a 6 s window, press again
  to cancel) rather than hold-to-talk — deliberate, to avoid a global
  keyboard hook. Tray click also toggles.
- The app runs as a console+tray program (status lines go to its console
  window); closing the console exits. A pure-tray window polish is future work.
- **Calculator:** `calc.exe` in `System32` is the legacy shim on some
  Windows 10 builds; if "open calculator" does nothing, point
  `[apps.calculator].exe` at the Calculator app's execution alias
  (`%LOCALAPPDATA%\Microsoft\WindowsApps\calc.exe`) — the audit log will
  tell you if the launch failed.
- No speaker authentication (by design — physical presence + gate is the
  trust model; see docs/SECURITY.md). Don't use always-listening mode in
  shared spaces.
- Swapping the engine for whisper.cpp later only requires implementing the
  `Engine` trait in `src/engine.rs`; gating/router/executor are unaffected.

## License

MIT (see `LICENSE`). Third-party components keep their own licenses:
Vosk library & model (Apache-2.0), Microsoft VC++ redistributable
(Microsoft license), Rust crates (their respective licenses).
