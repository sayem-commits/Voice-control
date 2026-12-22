//! Microphone gating state machine.
//!
//! This is what keeps idle CPU near zero and prevents accidental
//! triggers from background speech:
//!
//! * `PushToTalk` — the audio stream is *paused* (no samples flow, the
//!   recognizer blocks on an empty channel) until the user presses the
//!   hotkey / clicks the tray icon, then a short capture window opens.
//! * `WakeWord` — audio flows only into a tiny wake-word grammar until
//!   the wake word is heard; only then is the full command grammar fed.
//! * `Always` — command grammar always fed (explicit opt-in, test use).
//!
//! The machine is pure (events + injected clock) so every transition is
//! unit-testable without audio hardware.

use crate::config::GateModeSetting;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatePhase {
    /// Mic paused / ignored (push-to-talk idle).
    Closed,
    /// Wake-word grammar is being fed (wake-word mode idle state).
    WakeListening,
    /// Full command grammar is being fed.
    CommandCapture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateEvent {
    /// Hotkey pressed or tray icon clicked ("toggle listening").
    Toggle,
    /// Wake word recognized by the wake grammar.
    WakeWordHeard,
    /// A final recognition result was produced (or capture cancelled).
    UtteranceFinished,
    /// Periodic clock tick used to enforce capture-window timeouts.
    Tick,
}

pub struct Gate {
    mode: GateModeSetting,
    phase: GatePhase,
    ptt_window: Duration,
    wake_window: Duration,
    opened_at: Option<Instant>,
}

impl Gate {
    pub fn new(mode: GateModeSetting, ptt_window: Duration, wake_window: Duration) -> Self {
        let phase = match mode {
            GateModeSetting::PushToTalk => GatePhase::Closed,
            GateModeSetting::WakeWord => GatePhase::WakeListening,
            GateModeSetting::Always => GatePhase::CommandCapture,
        };
        Gate {
            mode,
            phase,
            ptt_window,
            wake_window,
            opened_at: None,
        }
    }

    pub fn from_config(config: &crate::config::Config) -> Self {
        Self::new(
            config.gate_mode,
            Duration::from_secs(config.ptt_window_secs.max(1)),
            Duration::from_secs(config.wake_window_secs.max(1)),
        )
    }

    pub fn phase(&self) -> GatePhase {
        self.phase
    }

    pub fn mode(&self) -> GateModeSetting {
        self.mode
    }

    /// Should samples be flowing into a recognizer right now?
    /// In push-to-talk idle this is false, which is what lets the
    /// audio thread pause the cpal stream entirely.
    pub fn wants_audio(&self) -> bool {
        match self.mode {
            GateModeSetting::PushToTalk => self.phase == GatePhase::CommandCapture,
            GateModeSetting::WakeWord | GateModeSetting::Always => true,
        }
    }

    fn idle_phase(&self) -> GatePhase {
        match self.mode {
            GateModeSetting::PushToTalk => GatePhase::Closed,
            GateModeSetting::WakeWord => GatePhase::WakeListening,
            GateModeSetting::Always => GatePhase::CommandCapture,
        }
    }

    fn open_until(&self) -> Duration {
        if self.mode == GateModeSetting::WakeWord {
            self.wake_window
        } else {
            self.ptt_window
        }
    }

    /// Apply an event; returns the (possibly unchanged) phase.
    pub fn on_event(&mut self, event: GateEvent, now: Instant) -> GatePhase {
        match (self.mode, event) {
            (GateModeSetting::Always, _) => {
                // Nothing ever closes the gate in always mode.
                self.phase = GatePhase::CommandCapture;
            }
            (GateModeSetting::PushToTalk, GateEvent::Toggle) => {
                if self.phase == GatePhase::CommandCapture {
                    self.close();
                } else {
                    self.phase = GatePhase::CommandCapture;
                    self.opened_at = Some(now);
                }
            }
            (GateModeSetting::PushToTalk, GateEvent::UtteranceFinished) => self.close(),
            (GateModeSetting::PushToTalk, GateEvent::WakeWordHeard) => {
                // Wake words are meaningless in push-to-talk mode.
            }
            (GateModeSetting::PushToTalk, GateEvent::Tick) => self.expire_if_needed(now),
            (GateModeSetting::WakeWord, GateEvent::Toggle) => {
                // Manual override: jump straight into capture.
                if self.phase == GatePhase::CommandCapture {
                    self.phase = GatePhase::WakeListening;
                    self.opened_at = None;
                } else {
                    self.phase = GatePhase::CommandCapture;
                    self.opened_at = Some(now);
                }
            }
            (GateModeSetting::WakeWord, GateEvent::WakeWordHeard) => {
                if self.phase == GatePhase::WakeListening {
                    self.phase = GatePhase::CommandCapture;
                    self.opened_at = Some(now);
                }
            }
            (GateModeSetting::WakeWord, GateEvent::UtteranceFinished) => self.close(),
            (GateModeSetting::WakeWord, GateEvent::Tick) => self.expire_if_needed(now),
        }
        self.phase
    }

    fn close(&mut self) {
        self.phase = self.idle_phase();
        self.opened_at = None;
    }

    fn expire_if_needed(&mut self, now: Instant) {
        if self.phase == GatePhase::CommandCapture {
            if let Some(opened) = self.opened_at {
                if now.duration_since(opened) >= self.open_until() {
                    self.close();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(mode: GateModeSetting) -> Gate {
        Gate::new(mode, Duration::from_secs(6), Duration::from_secs(8))
    }

    #[test]
    fn push_to_talk_opens_on_toggle_and_closes_on_utterance() {
        let mut g = gate(GateModeSetting::PushToTalk);
        let t0 = Instant::now();
        assert_eq!(g.phase(), GatePhase::Closed);
        assert!(!g.wants_audio());
        assert_eq!(g.on_event(GateEvent::Toggle, t0), GatePhase::CommandCapture);
        assert!(g.wants_audio());
        assert_eq!(
            g.on_event(GateEvent::UtteranceFinished, t0),
            GatePhase::Closed
        );
        assert!(!g.wants_audio());
    }

    #[test]
    fn push_to_talk_toggle_cancels_and_window_expires() {
        let mut g = gate(GateModeSetting::PushToTalk);
        let t0 = Instant::now();
        g.on_event(GateEvent::Toggle, t0);
        assert_eq!(g.on_event(GateEvent::Toggle, t0), GatePhase::Closed);
        g.on_event(GateEvent::Toggle, t0);
        // Not yet expired at +3s, expired at +7s (> 6s window).
        assert_eq!(
            g.on_event(GateEvent::Tick, t0 + Duration::from_secs(3)),
            GatePhase::CommandCapture
        );
        assert_eq!(
            g.on_event(GateEvent::Tick, t0 + Duration::from_secs(7)),
            GatePhase::Closed
        );
    }

    #[test]
    fn wake_word_flow() {
        let mut g = gate(GateModeSetting::WakeWord);
        let t0 = Instant::now();
        assert_eq!(g.phase(), GatePhase::WakeListening);
        assert!(g.wants_audio());
        assert_eq!(
            g.on_event(GateEvent::WakeWordHeard, t0),
            GatePhase::CommandCapture
        );
        assert_eq!(
            g.on_event(GateEvent::UtteranceFinished, t0),
            GatePhase::WakeListening
        );
        // Timeout returns to wake listening, not silence.
        g.on_event(GateEvent::WakeWordHeard, t0);
        assert_eq!(
            g.on_event(GateEvent::Tick, t0 + Duration::from_secs(9)),
            GatePhase::WakeListening
        );
    }

    #[test]
    fn always_stays_open() {
        let mut g = gate(GateModeSetting::Always);
        let t0 = Instant::now();
        assert_eq!(g.on_event(GateEvent::Toggle, t0), GatePhase::CommandCapture);
        assert_eq!(
            g.on_event(GateEvent::UtteranceFinished, t0),
            GatePhase::CommandCapture
        );
        assert_eq!(
            g.on_event(GateEvent::Tick, t0 + Duration::from_secs(3600)),
            GatePhase::CommandCapture
        );
        assert!(g.wants_audio());
    }
}
