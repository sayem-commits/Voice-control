# Architecture

## Thread model

Four long-lived threads plus short-lived helpers. The hard rule:
**the audio path never waits on the OS-action path.**

```
                        ┌────────────────────────────────────────────────────────┐
 tray thread            │  pipeline thread                                       │
 (Win32 msg loop: ─────▶│  gate state machine ──▶ recognizer(s) ──▶ Dispatcher   │
  Ctrl+Alt+V, tray)     │        ▲   │                       │            │       │
 stdin gate (fallback)  │        │   └─ Play/Pause ──────────┼──┐         │       │
                        │  Audio(Vec<i16>)                  │  │         │       │
                        └───────▲───────────────────────────┘  │         ▼       │
                                │ samples (bounded ch,        │    executor      │
                        ┌───────┴───────────────┐             │    worker thread │
                        │  audio thread (cpal)  │◀────────────┘    enigo/Win32   │
                        │  pause()/play() here  │                      │          │
                        └───────────────────────┘                      ▼          │
                                                              OS actions + audit│
 audit log (JSONL) ◀── decision events (pipeline) ◀──────────────────────────────┘
                   ◀── execution events (executor worker)
```

| Thread | Owns | Never does |
|---|---|---|
| audio (`audio-capture`) | cpal stream, resampler | recognition, OS actions; callback only converts + `try_send` (drops if pipeline behind) |
| pipeline | `Gate`, command + wake recognizers, `Router`, `Dispatcher` | OS actions (sends `ExecutionRequest` over a channel) |
| executor (`executor`) | backend (enigo/SendInput), `Config` clone | audio/recognition; blocks here freely (grace-period sleeps for `exit`) |
| tray (`tray`, Windows) | hidden window, hotkey, tray icon | anything except forwarding `GateToggle`/`Shutdown` |
| stdin gate (non-Windows fallback) | stdin lines → `GateToggle`/`Shutdown` | — |

Text modes (`--simulate-text`, `--text-input`) reuse the same
`Dispatcher` → executor worker path, minus mic/gate/recognizer, so CI
exercises the real routing, allowlist, and audit code.

## Data flow (one command)

1. Gate opens (hotkey toggle / wake word) → pipeline sends `AudioCmd::Play`.
2. cpal callback downmixes to mono and the stateful linear resampler
   (`src/audio.rs`) emits 16 kHz i16 frames → pipeline channel.
3. Pipeline feeds frames to the active engine. In wake-word mode that's
   the *wake* grammar until the wake word finalizes; then the command engine.
4. Engine finalizes an utterance → `Recognition { text, confidence }`
   (mean per-word `conf`; `[unk]`/empty suppressed).
5. `Router::route` (below) → `RouteDecision`. Audit `decision` event.
6. On `Execute`, pipeline dispatches `ExecutionRequest { seq, intent, .. }`.
7. Executor worker: allowlist checks → backend action → audit `execution`
   event → stdout status line.
8. Gate closes (`UtteranceFinished`) → pipeline sends `AudioCmd::Pause`.

## Gate state machine (`src/gate.rs`)

| Mode | Idle | Open trigger | Close trigger | Audio while idle |
|---|---|---|---|---|
| push-to-talk (default) | `Closed` | hotkey/tray toggle | utterance final, toggle again, or 6 s timeout | **stream paused** |
| wake-word | `WakeListening` | wake grammar hears wake word (or manual toggle) | utterance final or 8 s timeout → back to wake listening | stream on, wake grammar only |
| always | `CommandCapture` | — | never | stream on, command grammar |

Timeouts are driven by a 200 ms `recv_timeout` tick in the pipeline loop.

## Router (`src/router.rs`)

Deterministic — same input + timestamps ⇒ same decision, no ML anywhere
in routing. Phrase table = built-ins + per-app generated phrases; that
table *is* the Vosk grammar (single source of truth).

1. **Normalize**: lowercase, punctuation→space, collapse; strip leading
   wake word (`computer`, `hey computer`, …) and `please`.
2. **Exact match** in the phrase map.
3. **Fuzzy match**: unique-best Levenshtein neighbour within a
   length-scaled budget (≤1 edit ≤8 chars, ≤2 ≤16, ≤3 above); ties reject.
4. **Confidence**: exact ≥ `min_confidence` (0.70), fuzzy ≥
   `fuzzy_min_confidence` (0.85).
5. **Duplicate/cooldown**: identical normalized text within
   `duplicate_ms` (1.5 s) dropped; same intent+app within its cooldown
   (800 ms default, 350 ms scroll) rejected with remaining time.

Outcomes: `execute | no_match | low_confidence | cooldown | duplicate`
(all audit-logged).

## Executor policy (`src/executor.rs`)

`execute_intent(intent, config, backend)` is a pure function over the
backend trait — unit-tested with `RecordingBackend`.

* `list_commands` → no-op success (read-only).
* Intent name must be in `executor.allowed`, else `Denied`.
* `open/close/exit <app>` must resolve in `[apps.*]` and pass the
  per-action flag, else `Denied`.
* `exit` = `close_graceful` (WM_CLOSE) → poll `app_running` until
  `close_timeout_ms` → `terminate` (TerminateProcess, identity
  re-verified by image name immediately before killing, guarding
  against PID reuse).
* Launches: `Command::new(exe).args(config_args)` + `CREATE_NEW_PROCESS_GROUP`.
  No shell anywhere; speech never contributes arguments.
* Backends: `EnigoBackend` (primary, `enigo-exec`), `Win32Backend`
  (SendInput fallback), `RecordingBackend` (dry-run/tests),
  `FallbackBackend` (non-Windows: launch works, rest audited failures).

Window/process helpers (`src/win32.rs`) are direct FFI
(user32/kernel32): `EnumWindows` + `QueryFullProcessImageNameW` to find
windows by process image, toolhelp snapshot (`Process32First/NextW`)
for running-state and windowless processes, `PostMessageW(WM_CLOSE)`,
`OpenProcess/TerminateProcess`, `SendInput` (keys + wheel),
`GetForegroundWindow/ShowWindow` for minimize/maximize/restore.

## Audit (`src/audit.rs`)

Append-only JSONL, `Mutex<File>`, flushed per line. `decision` events
from pipeline/dispatcher (seq, transcript, confidence, outcome, intent,
app, matched phrase, fuzzy), `execution` events from the worker
(outcome `ok|dry_run|denied|failed` + detail), `lifecycle` events at
startup/shutdown. One monotonic `seq` correlates the pair.

## Error handling philosophy

* Audio/recognition failures log and keep the loop alive (gate closes).
* Executor failures are `Failed` outcomes with the OS error in the audit.
* Startup misconfiguration (missing model, missing feature build,
  invalid config) fails fast with an actionable message and exit code 2 —
  never silently pretends to listen.
* Panics anywhere in a worker thread lose that thread; the audit
  `lifecycle` trail plus stdout make this diagnosable. (No `panic=abort`
  in the release profile on purpose.)

## Extension points

* **whisper.cpp engine**: implement `engine::Engine` (feed 16 kHz f32
  frames converted from i16), select it in `main.rs`. Router/gate/executor
  unchanged. Grammar constraint would become router-side only (Whisper has
  no phrase grammar) — keep fuzzy/confidence layers.
* **New intent**: add variant + `name()` → phrase table → executor mapping
  → config default list → README table. `every_intent_has_unique_name`
  test enforces the config-list sync.
* **New app**: config-only change (`[apps.*]`).
