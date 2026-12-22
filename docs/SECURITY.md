# Security model

VoiceControl's job is to convert speech into a small set of OS actions.
That makes *accidental* activation the primary threat, and *unauthorized*
activation (someone else speaking) the secondary one. There is no speaker
authentication — by design, the trust model is **physical presence + an
explicitly opened gate + an allowlist you wrote yourself**. If that model
doesn't fit your environment, use push-to-talk and keep the mic in a
private space.

## Threats and mitigations

| Threat | Mitigation | Where |
|---|---|---|
| TV/conversation triggers a command | Push-to-talk default: mic stream **paused** while idle; short capture window; wake-word mode listens only for the wake grammar | `src/gate.rs`, `src/pipeline.rs`, `src/audio.rs` |
| Mis-heard word fires wrong action | Grammar-constrained recognizer (only known phrases can be output); final results only; confidence thresholds (fuzzy matches need *more* confidence); cooldowns + duplicate suppression | `src/engine.rs`, `src/router.rs` |
| One utterance fires twice (echo/double-final) | Duplicate-text suppression (1.5 s) + per-intent cooldowns | `src/router.rs` |
| Command for an app you never approved | App allowlist: `[apps.*]` with per-action flags; unlisted apps aren't even in the grammar | `src/config.rs`, `src/router.rs`, `src/executor.rs` |
| Exfiltrating behavior via config | Intent allowlist (`executor.allowed`) disables whole classes (e.g. remove `exit_app`) | `src/executor.rs` |
| Shell injection from speech | No shell ever: launches are `Command::new(configured_exe).args(config_args)`; speech contributes only the app *id* | `src/executor.rs`, `src/win32.rs` |
| Killing the wrong process | `exit` terminates only after graceful-close grace period and re-verifies the PID's image name immediately before `TerminateProcess` | `src/win32.rs` |
| Silent misbehavior / "it did WHAT?" | Append-only JSONL audit of every decision + execution (incl. denials, dry-runs) with correlation seq | `src/audit.rs` |
| Audio leaks off-device | Fully local: cpal → Vosk → router. No network code paths, no telemetry, no accounts | whole crate |
| Config tampering via voice | Impossible: no intent can write files; config is read once at startup | `src/main.rs` |

## Execution invariants

1. Only `Intent` values produced by the deterministic router reach the executor.
2. The executor worker re-checks the allowlist (defense in depth — router
   bugs or future engines can't bypass policy).
3. `dry_run` still performs *all* checks and audits; it swaps only the backend.
4. Dangerous-by-nature commands don't exist: no shell, no file deletion, no
   `shutdown`, no arbitrary URLs/arguments, no keystroke *text* injection
   (only fixed chords/volumes/scrolls).

## Residual risks (accepted, documented)

- **Anyone in earshot** can issue commands while the gate is open. Push-to-talk
  and a private room are the mitigations; `mode = "always"` removes even that.
- **Fuzzy matching** (`fuzzy_min_confidence` 0.85) trades a little safety for
  robustness; raise it (or set to 1.0 to effectively disable fuzzy) if your
  environment is noisy.
- **Config file trust**: anyone who can edit `config.toml` already controls
  the machine's user account; the file is the policy root. The installer
  preserves it across upgrades (`onlyifdoesntexist`).
- **Audit log** contains transcripts of everything the recognizer finalized
  while gated open. It lives in `%LOCALAPPDATA%\VoiceControl\audit.jsonl`
  and survives uninstall on purpose; delete it if that concerns you.
- Tray hotkey `Ctrl+Alt+V` registration can fail if another app owns it;
  the app logs a warning and the tray click still works.

## Reporting

Please open a GitHub issue on the repository. For anything resembling a
safety bypass (command execution outside the allowlist), include the
relevant audit-log lines — they are designed to make such reports precise.
