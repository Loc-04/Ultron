//! Offline neural text-to-speech.
//!
//! Ultron speaks with a single offline Piper VITS voice:
//!   * `en_US-amy-low` — English
//!
//! Text is phonemised with `piper-phonemize` (a bundled espeak-ng) and the
//! resulting IPA codepoints are fed to the VITS model, so no cloud service
//! and no API key is involved.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// The speech synthesiser.
pub struct Speaker {
    en: Option<sherpa_onnx::OfflineTts>,
    en_tokens: Option<PathBuf>,
    speed: f32,
    num_threads: i32,
}

/// The result of a synthesis request.
pub struct Speech {
    /// Mono samples in `[-1, 1]`.
    pub samples: Vec<f32>,
    /// Sample rate of `samples`.
    pub sample_rate: u32,
}

impl Speaker {
    /// Build a speaker, loading the English voice if it is present on disk.
    pub fn new(
        model: Option<&Path>,
        tokens: Option<&Path>,
        speed: f32,
        num_threads: i32,
    ) -> Self {
        let en = model.and_then(|m| {
            let mut config = sherpa_onnx::OfflineTtsConfig::default();
            config.model.vits.model = Some(m.to_string_lossy().to_string());
            config.model.vits.tokens = tokens.map(|t| t.to_string_lossy().to_string());
            config.model.vits.noise_scale = 0.667;
            config.model.vits.noise_scale_w = 0.8;
            config.model.vits.length_scale = 1.0;
            config.model.num_threads = num_threads;
            config.model.provider = Some("cpu".into());
            sherpa_onnx::OfflineTts::create(&config)
        });

        Self {
            en,
            en_tokens: tokens.map(|p| p.to_path_buf()),
            speed,
            num_threads,
        }
    }

    /// Whether the voice is usable.
    pub fn is_available(&self) -> bool {
        self.en.is_some()
    }

    /// Synthesise `text` with the English voice.
    pub fn speak(&self, text: &str) -> Result<Speech> {
        let clean = normalise_for_speech(text);
        if clean.is_empty() {
            anyhow::bail!("nothing to say");
        }

        let tts = self.en.as_ref().context("the English voice is not installed")?;

        // Phonemise with espeak-ng (bundled inside piper-phonemize).
        let phonemized = piper_phonemize::phonemize(&clean, "en-us")
            .context("phonemization failed")?;
        let mut phoneme_codepoints: Vec<Vec<i32>> = Vec::new();
        for i in 0..phonemized.num_sentences() {
            let phonemes = phonemized.get_phonemes(i).unwrap_or_default();
            if phonemes.is_empty() {
                continue;
            }
            phoneme_codepoints.push(phonemes.into_iter().map(|c| c as i32).collect::<Vec<i32>>());
        }
        if phoneme_codepoints.is_empty() {
            anyhow::bail!("no phonemes produced");
        }

        let config = sherpa_onnx::GenerationConfig {
            sid: 0,
            speed: self.speed,
            phoneme_codepoints: Some(phoneme_codepoints),
            ..Default::default()
        };

        let audio = tts
            .generate_with_config("", &config, None::<fn(&[f32], f32) -> bool>)
            .context("speech synthesis failed")?;

        Ok(Speech {
            samples: audio.samples().to_vec(),
            sample_rate: audio.sample_rate() as u32,
        })
    }

    /// The token path (used by the UI diagnostics panel).
    pub fn token_paths(&self) -> Option<&PathBuf> {
        self.en_tokens.as_ref()
    }

    /// Number of synthesis threads.
    pub fn num_threads(&self) -> i32 {
        self.num_threads
    }
}

/// Strip markdown and code from a reply so the TTS reads it naturally.
pub fn normalise_for_speech(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' => continue,
            '*' | '#' | '>' | '_' => continue,
            '[' => {
                // Markdown link: keep the label, drop the URL part.
                let mut label = String::new();
                for n in chars.by_ref() {
                    if n == ']' {
                        break;
                    }
                    label.push(n);
                }
                // Skip the "(url)" target if present.
                if chars.peek() == Some(&'(') {
                    chars.next();
                    while let Some(&n) = chars.peek() {
                        chars.next();
                        if n == ')' {
                            break;
                        }
                    }
                }
                out.push_str(&label);
                continue;
            }
            ']' => continue,
            '(' => {
                // Skip a bare URL target.
                let mut skipped = false;
                while let Some(&n) = chars.peek() {
                    if n == ')' || n.is_whitespace() {
                        break;
                    }
                    chars.next();
                    skipped = true;
                }
                if skipped {
                    continue;
                }
            }
            '\n' => {
                out.push_str(". ");
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    // Collapse repeated punctuation and spaces.
    let mut result = String::with_capacity(out.len());
    let mut last_space = false;
    for c in out.chars() {
        if c.is_whitespace() {
            if !last_space {
                result.push(' ');
                last_space = true;
            }
        } else {
            result.push(c);
            last_space = false;
        }
    }
    result.trim().to_string()
}
