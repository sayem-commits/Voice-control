//! Pipeline thread: gate → recognizer(s) → router → executor.
//!
//! Owns the gate state machine, both recognizers (command grammar and
//! optional wake-word grammar), and the [`Dispatcher`]. Audio samples
//! arrive from the capture thread; gate toggles arrive from the tray /
//! hotkey (or stdin fallback) thread. Nothing here touches the OS
//! directly — matched intents are dispatched to the executor worker.
//!
//! The same [`Dispatcher::handle`] is used by text/simulate modes, so
//! confidence/cooldown/allowlist/audit behaviour is identical no
//! matter how the transcript was produced.

use crate::audit::AuditLog;
use crate::engine::Engine;
use crate::executor::ExecutionRequest;
use crate::gate::{Gate, GateEvent, GatePhase};
use crate::router::{RouteDecision, Router};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Messages arriving at the pipeline thread.
pub enum PipelineMsg {
    /// 16 kHz mono i16 samples from the capture thread.
    Audio(Vec<i16>),
    /// Hotkey pressed / tray icon clicked / stdin "toggle".
    GateToggle,
    /// Orderly shutdown (tray Exit, stdin "quit").
    Shutdown,
}

/// Commands from the pipeline to the audio capture thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCmd {
    /// Resume the cpal stream (gate opened).
    Play,
    /// Pause the cpal stream (gate closed) — near-zero idle CPU.
    Pause,
    /// Thread exit.
    Shutdown,
}

/// Routes recognized text, audits the decision, and dispatches
/// executions. Shared by live mode and text/simulate modes.
pub struct Dispatcher {
    router: Router,
    executor_tx: Sender<ExecutionRequest>,
    audit: Arc<AuditLog>,
    seq: Arc<AtomicU64>,
}

impl Dispatcher {
    pub fn new(
        router: Router,
        executor_tx: Sender<ExecutionRequest>,
        audit: Arc<AuditLog>,
        seq: Arc<AtomicU64>,
    ) -> Self {
        Dispatcher {
            router,
            executor_tx,
            audit,
            seq,
        }
    }

    pub fn handle(&mut self, transcript: &str, confidence: f32) -> RouteDecision {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        let decision = self.router.route(transcript, confidence, Instant::now());
        self.audit.decision(seq, transcript, confidence, &decision);
        if let RouteDecision::Execute { intent, .. } = &decision {
            let req = ExecutionRequest {
                seq,
                intent: intent.clone(),
                transcript: transcript.to_string(),
                confidence,
            };
            if let Err(e) = self.executor_tx.send(req) {
                self.audit.execution(
                    seq,
                    intent,
                    "failed",
                    &format!("executor channel closed: {e}"),
                );
                eprintln!("[voice-control] WARNING: executor unavailable: {e}");
            }
        }
        println!(
            "[voice-control] heard {transcript:?} (conf {confidence:.2}) -> {}",
            describe(&decision)
        );
        decision
    }
}

fn describe(d: &RouteDecision) -> String {
    match d {
        RouteDecision::Execute {
            intent,
            matched_phrase,
            fuzzy,
        } => format!(
            "execute {} (matched {:?}{})",
            intent.name(),
            matched_phrase,
            if *fuzzy { ", fuzzy" } else { "" }
        ),
        RouteDecision::NoMatch { normalized } => format!("no match ({normalized:?})"),
        RouteDecision::LowConfidence {
            intent,
            confidence,
            required,
            ..
        } => format!(
            "rejected: low confidence for {} ({confidence:.2} < {required:.2})",
            intent.name()
        ),
        RouteDecision::Cooldown {
            intent,
            retry_after_ms,
        } => {
            format!(
                "rejected: {} in cooldown ({retry_after_ms} ms left)",
                intent.name()
            )
        }
        RouteDecision::Duplicate { .. } => "rejected: duplicate".to_string(),
    }
}

/// Run the pipeline loop until shutdown/disconnect. Blocks the calling
/// thread; spawn it.
pub fn run_pipeline(
    rx: Receiver<PipelineMsg>,
    audio_cmd_tx: Sender<AudioCmd>,
    mut gate: Gate,
    mut command_engine: Box<dyn Engine>,
    mut wake_engine: Option<Box<dyn Engine>>,
    mut dispatcher: Dispatcher,
) {
    let mut audio_playing: Option<bool> = None;
    sync_audio(&audio_cmd_tx, &gate, &mut audio_playing);
    eprintln!(
        "[voice-control] pipeline ready (gate {:?}, engine {})",
        gate.phase(),
        command_engine.name()
    );

    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(PipelineMsg::Shutdown) => {
                eprintln!("[voice-control] pipeline shutting down");
                break;
            }
            Ok(PipelineMsg::GateToggle) => {
                let before = gate.phase();
                let after = gate.on_event(GateEvent::Toggle, Instant::now());
                if after == GatePhase::CommandCapture && before != GatePhase::CommandCapture {
                    command_engine.reset();
                    eprintln!("[voice-control] listening… (say a command)");
                } else if after != GatePhase::CommandCapture {
                    eprintln!("[voice-control] gate closed");
                }
                sync_audio(&audio_cmd_tx, &gate, &mut audio_playing);
            }
            Ok(PipelineMsg::Audio(samples)) => {
                match gate.phase() {
                    GatePhase::Closed => {
                        // Audio paused in this state normally; drop any
                        // in-flight frames rather than recognizing them.
                    }
                    GatePhase::WakeListening => {
                        if let Some(wake) = wake_engine.as_mut() {
                            match wake.accept(&samples) {
                                Ok(Some(rec)) => {
                                    let heard = crate::router::normalize_basic(&rec.text);
                                    let wake_norm = heard.clone();
                                    if is_wake_utterance(&wake_norm) {
                                        gate.on_event(GateEvent::WakeWordHeard, Instant::now());
                                        command_engine.reset();
                                        eprintln!("[voice-control] wake word heard — listening…");
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => eprintln!("[voice-control] wake engine error: {e}"),
                            }
                        }
                        sync_audio(&audio_cmd_tx, &gate, &mut audio_playing);
                    }
                    GatePhase::CommandCapture => match command_engine.accept(&samples) {
                        Ok(Some(rec)) => {
                            let _decision = dispatcher.handle(&rec.text, rec.confidence);
                            command_engine.reset();
                            gate.on_event(GateEvent::UtteranceFinished, Instant::now());
                            sync_audio(&audio_cmd_tx, &gate, &mut audio_playing);
                        }
                        Ok(None) => {}
                        Err(e) => {
                            eprintln!("[voice-control] recognition error: {e}");
                            gate.on_event(GateEvent::UtteranceFinished, Instant::now());
                            sync_audio(&audio_cmd_tx, &gate, &mut audio_playing);
                        }
                    },
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let before = gate.phase();
                let after = gate.on_event(GateEvent::Tick, Instant::now());
                if before != after {
                    sync_audio(&audio_cmd_tx, &gate, &mut audio_playing);
                    eprintln!("[voice-control] gate -> {after:?}");
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                eprintln!("[voice-control] pipeline input closed; exiting");
                break;
            }
        }
    }

    let _ = audio_cmd_tx.send(AudioCmd::Shutdown);
}

fn sync_audio(tx: &Sender<AudioCmd>, gate: &Gate, playing: &mut Option<bool>) {
    let want = gate.wants_audio();
    if *playing != Some(want) {
        let _ = tx.send(if want {
            AudioCmd::Play
        } else {
            AudioCmd::Pause
        });
        *playing = Some(want);
    }
}

/// Does a wake-grammar result count as the wake word? (The grammar only
/// allows the wake word and `[unk]`, so anything that is not `[unk]`.)
fn is_wake_utterance(normalized_wake_result: &str) -> bool {
    !normalized_wake_result.is_empty() && normalized_wake_result != "[unk]"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::router::Intent;

    #[test]
    fn wake_utterance_detection() {
        assert!(is_wake_utterance("computer"));
        assert!(is_wake_utterance("hey computer"));
        assert!(!is_wake_utterance(""));
        assert!(!is_wake_utterance("[unk]"));
    }

    #[test]
    fn dispatcher_routes_audits_and_dispatches() {
        let dir = std::env::temp_dir().join(format!("vc-dispatch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let audit = Arc::new(AuditLog::open(dir.join("audit.jsonl")).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let seq = Arc::new(AtomicU64::new(0));
        let mut d = Dispatcher::new(
            Router::from_config(&Config::default()),
            tx,
            audit.clone(),
            seq,
        );
        let decision = d.handle("open chrome", 0.99);
        assert!(matches!(
            decision,
            RouteDecision::Execute {
                intent: Intent::OpenApp(_),
                ..
            }
        ));
        let req = rx.recv().expect("execution dispatched");
        assert_eq!(req.intent, Intent::OpenApp("chrome".into()));
        // No-match dispatches nothing.
        let decision = d.handle("open spotify", 0.99);
        assert!(matches!(decision, RouteDecision::NoMatch { .. }));
        assert!(rx.try_recv().is_err());
        drop(audit);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
