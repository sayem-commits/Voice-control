//! VoiceControl — a standalone, fully offline Windows 10 desktop voice
//! controller written in Rust.
//!
//! Architecture (see docs/ARCHITECTURE.md for the full picture):
//!
//! ```text
//! microphone ──cpal──▶ audio thread ──samples──▶ pipeline thread ──▶ executor worker thread ──▶ enigo / Win32
//! tray+hotkey ────────────────────────▶ pipeline thread (gate)          audit log (JSONL, append-only)
//! ```
//!
//! Safety layers, in order: push-to-talk / wake-word gating (the audio
//! stream is paused while gated off) → grammar-constrained local Vosk
//! recognition → confidence thresholds → deterministic router with
//! cooldowns and duplicate suppression → config allowlist (apps and
//! intents) → execution on a dedicated worker thread → audit log.
//!
//! The core modules have no external dependencies so they build and test
//! anywhere (`cargo test --no-default-features`). Native pieces are
//! feature-gated: `audio-cpal`, `enigo-exec`, `vosk-engine`
//! (bundle: `windows-live`).

pub mod audio;
pub mod audit;
pub mod config;
pub mod engine;
pub mod executor;
pub mod gate;
pub mod pipeline;
pub mod router;
pub mod tray;
pub mod win32;
