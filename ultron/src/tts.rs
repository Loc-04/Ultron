//! Offline neural text-to-speech.
//!
//! Ultron speaks with two Piper VITS voices:
//!   * `vi_VN-vais1000-medium` — Vietnamese
//!   * `en_US-amy-low`        — English
//!
//! Text is phonemised with `piper-phonemize` (a bundled espeak-ng) and the
//! resulting IPA codepoints are fed to the VITS model, so no cloud service
//! and no API key is involved.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Which voice to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Voice {
    /// Vietnamese voice.
    Vietnamese,
    /// English voice.
    English,
}

impl Voice {
    /// The espeak-ng language code for this voice.
    pub fn espeak_lang(&self) -> &'static str {
        match self {
            Voice::Vietnamese => "vi",
            Voice::English => "en-us",
        }
    }

    /// Pick a voice based on the language of the text.
    pub fn detect(text: &str) -> Voice {
        let viet_chars = text
            .chars()
            .filter(|c| {
                matches!(
                    c,
                    'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư'
                        | 'à' | 'á' | 'ả' | 'ã' | 'ạ'
                        | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ'
                        | 'ầ' | 'ấ' | 'ẩ' | 'ẫ' | 'ậ'
                        | 'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ'
                        | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ'
                        | 'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị'
                        | 'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ'
                        | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ'
                        | 'ờ' | 'ớ' | 'ở' | 'ỡ' | 'ợ'
                        | 'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ'
                        | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự'
                        | 'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ị'
                )
            })
            .count();
        let latin = text.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if viet_chars * 4 >= latin && viet_chars > 0 {
            Voice::Vietnamese
        } else {
            Voice::English
        }
    }
}

/// The speech synthesiser.
pub struct Speaker {
    vi: Option<sherpa_onnx::OfflineTts>,
    en: Option<sherpa_onnx::OfflineTts>,
    vi_tokens: Option<PathBuf>,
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
    /// Build a speaker, loading whichever voices are present on disk.
    pub fn new(
        vi_model: Option<&Path>,
        vi_tokens: Option<&Path>,
        en_model: Option<&Path>,
        en_tokens: Option<&Path>,
        speed: f32,
        num_threads: i32,
    ) -> Self {
        let vi = vi_model.and_then(|m| {
            let mut config = sherpa_onnx::OfflineTtsConfig::default();
            config.model.vits.model = Some(m.to_string_lossy().to_string());
            config.model.vits.tokens = vi_tokens.map(|t| t.to_string_lossy().to_string());
            config.model.vits.noise_scale = 0.667;
            config.model.vits.noise_scale_w = 0.8;
            config.model.vits.length_scale = 1.0;
            config.model.num_threads = num_threads;
            config.model.provider = Some("cpu".into());
            sherpa_onnx::OfflineTts::create(&config)
        });

        let en = en_model.and_then(|m| {
            let mut config = sherpa_onnx::OfflineTtsConfig::default();
            config.model.vits.model = Some(m.to_string_lossy().to_string());
            config.model.vits.tokens = en_tokens.map(|t| t.to_string_lossy().to_string());
            config.model.vits.noise_scale = 0.667;
            config.model.vits.noise_scale_w = 0.8;
            config.model.vits.length_scale = 1.0;
            config.model.num_threads = num_threads;
            config.model.provider = Some("cpu".into());
            sherpa_onnx::OfflineTts::create(&config)
        });

        Self {
            vi,
            en,
            vi_tokens: vi_tokens.map(|p| p.to_path_buf()),
            en_tokens: en_tokens.map(|p| p.to_path_buf()),
            speed,
            num_threads,
        }
    }

    /// Whether at least one voice is usable.
    pub fn is_available(&self) -> bool {
        self.vi.is_some() || self.en.is_some()
    }

    /// The available voices.
    pub fn available_voices(&self) -> Vec<Voice> {
        let mut voices = Vec::new();
        if self.vi.is_some() {
            voices.push(Voice::Vietnamese);
        }
        if self.en.is_some() {
            voices.push(Voice::English);
        }
        voices
    }

    /// Synthesise `text`, auto-detecting the language.
    pub fn speak(&self, text: &str) -> Result<Speech> {
        let voice = Voice::detect(text);
        self.speak_with(text, voice)
    }

    /// Synthesise `text` with an explicit voice.
    pub fn speak_with(&self, text: &str, voice: Voice) -> Result<Speech> {
        let clean = normalise_for_speech(text);
        if clean.is_empty() {
            anyhow::bail!("nothing to say");
        }

        let tts = match voice {
            Voice::Vietnamese => self.vi.as_ref(),
            Voice::English => self.en.as_ref(),
        }
        .context("the requested voice is not installed")?;

        // Phonemise with espeak-ng (bundled inside piper-phonemize).
        let phonemized = piper_phonemize::phonemize(&clean, voice.espeak_lang())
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

    /// The token paths (used by the UI diagnostics panel).
    pub fn token_paths(&self) -> (Option<&PathBuf>, Option<&PathBuf>) {
        (self.vi_tokens.as_ref(), self.en_tokens.as_ref())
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
