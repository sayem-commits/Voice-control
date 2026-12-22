//! Speech-engine abstraction.
//!
//! [`Engine`] consumes 16 kHz mono i16 samples and yields *final*
//! recognitions only (partials never reach the router — one more guard
//! against acting on a half-heard word). The production engine is
//! [`VoskEngine`] (feature `vosk-engine`): an embedded, fully local
//! Vosk recognizer constrained to the command grammar. A
//! [`StubEngine`] is used when the feature is disabled so the rest of
//! the app (router, executor, text mode) still builds and tests.
//!
//! Swapping in whisper.cpp later means implementing this one trait;
//! nothing else in the pipeline cares which engine produced the text.

use std::path::Path;

/// One finalized utterance.
#[derive(Debug, Clone, PartialEq)]
pub struct Recognition {
    pub text: String,
    /// Mean per-word confidence reported by the engine, 0.0..=1.0.
    pub confidence: f32,
}

/// Streaming recognizer interface. `accept` returns `Some` exactly once
/// per utterance, when the engine finalizes it (silence detected).
pub trait Engine: Send {
    fn accept(&mut self, samples: &[i16]) -> Result<Option<Recognition>, String>;
    fn reset(&mut self);
    fn name(&self) -> &str;
}

/// Phrases for the wake-word grammar recognizer.
pub fn wake_phrases(wake_word: &str) -> Vec<String> {
    let wake = wake_word.trim().to_ascii_lowercase();
    vec![
        wake.clone(),
        format!("hey {wake}"),
        format!("okay {wake}"),
        "[unk]".to_string(),
    ]
}

/// Silence-only engine used when the `vosk-engine` feature is off.
/// Live mode refuses to start with this engine (see main.rs); it exists
/// so `--text-input`, `--simulate-text`, and the whole test suite work
/// in a plain `cargo build`.
pub struct StubEngine;

impl Engine for StubEngine {
    fn accept(&mut self, _samples: &[i16]) -> Result<Option<Recognition>, String> {
        Ok(None)
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "stub (built without the vosk-engine feature)"
    }
}

// ---------------------------------------------------------------------
// Vosk (embedded local engine, grammar-constrained)
// ---------------------------------------------------------------------

#[cfg(feature = "vosk-engine")]
pub struct VoskEngine {
    recognizer: vosk::Recognizer,
}

#[cfg(feature = "vosk-engine")]
impl VoskEngine {
    /// Create a grammar-constrained recognizer over the model at
    /// `model_dir`. `phrases` is the exact phrase list the engine may
    /// output (plus the implicit `[unk]` for anything else).
    pub fn new(model_dir: &Path, phrases: &[String]) -> Result<Self, String> {
        let model_path = model_dir
            .to_str()
            .ok_or_else(|| format!("model path {} is not valid UTF-8", model_dir.display()))?
            .to_string();
        let model = vosk::Model::new(model_path)
            .ok_or_else(|| format!("failed to load Vosk model from {}", model_dir.display()))?;

        let mut grammar: Vec<&str> = phrases.iter().map(|s| s.as_str()).collect();
        grammar.push("[unk]");

        let mut recognizer = vosk::Recognizer::new_with_grammar(&model, 16_000.0, &grammar)
            .ok_or_else(|| "failed to create grammar recognizer (model may not support grammar mode; use vosk-model-small-en-us-0.15)".to_string())?;
        // Per-word confidences in final results.
        recognizer.set_words(true);
        Ok(VoskEngine { recognizer })
    }
}

#[cfg(feature = "vosk-engine")]
impl Engine for VoskEngine {
    fn accept(&mut self, samples: &[i16]) -> Result<Option<Recognition>, String> {
        match self.recognizer.accept_waveform(samples) {
            Ok(vosk::DecodingState::Finalized) => {
                let (text, confidence) = match self.recognizer.result() {
                    vosk::CompleteResult::Single(single) => {
                        let text = single.text.trim().to_string();
                        let confidence = if single.result.is_empty() {
                            // No word metadata: treat a grammar-constrained
                            // final result as fairly confident. The router's
                            // thresholds still apply on top of this.
                            0.9
                        } else {
                            let sum: f32 = single.result.iter().map(|w| w.conf).sum();
                            sum / single.result.len() as f32
                        };
                        (text, confidence)
                    }
                    vosk::CompleteResult::Multiple(_) => (String::new(), 0.0),
                };
                self.recognizer.reset();
                if text.is_empty() || text == "[unk]" {
                    Ok(None)
                } else {
                    Ok(Some(Recognition { text, confidence }))
                }
            }
            Ok(_) => Ok(None),
            Err(e) => Err(format!("vosk accept_waveform failed: {e:?}")),
        }
    }

    fn reset(&mut self) {
        self.recognizer.reset();
    }

    fn name(&self) -> &str {
        "vosk (local, grammar-constrained)"
    }
}

/// Whether this binary was compiled with the real Vosk engine.
pub fn vosk_compiled_in() -> bool {
    cfg!(feature = "vosk-engine")
}

/// Build the engine for live mode, or explain why that is impossible.
pub fn build_live_engine(model_dir: &Path, phrases: &[String]) -> Result<Box<dyn Engine>, String> {
    #[cfg(feature = "vosk-engine")]
    {
        let _ = phrases;
        match VoskEngine::new(model_dir, phrases) {
            Ok(engine) => Ok(Box::new(engine) as Box<dyn Engine>),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(feature = "vosk-engine"))]
    {
        let _ = (model_dir, phrases);
        Err(
            "this binary was built without the vosk-engine feature; rebuild with \
             `cargo build --release --features windows-live` (see README), \
             or run with --text-input / --simulate-text"
                .to_string(),
        )
    }
}

/// Build a wake-word grammar engine (only used in wake-word gate mode).
pub fn build_wake_engine(model_dir: &Path, wake_word: &str) -> Result<Box<dyn Engine>, String> {
    build_live_engine(model_dir, &wake_phrases(wake_word))
        .map_err(|e| format!("wake-word engine: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_phrases_include_unk() {
        let phrases = wake_phrases("computer");
        assert!(phrases.iter().any(|p| p == "computer"));
        assert!(phrases.iter().any(|p| p == "[unk]"));
    }

    #[test]
    fn stub_engine_never_recognizes() {
        let mut e = StubEngine;
        assert!(e.accept(&[0i16; 1600]).unwrap().is_none());
    }
}
