//! Spike S1 — can two ONNX Runtimes coexist in one process?
//!
//! The concern: `sherpa-onnx-sys` links Microsoft's ONNX Runtime **statically**
//! into the binary, while the `ort` crate loads it **dynamically** from
//! `onnxruntime.dll`. Two copies of the same runtime in one address space can
//! collide on symbol names and on the global allocator / thread-pool state.
//!
//! The spike loads the *same* ONNX file through both runtimes in one process:
//!   1. `sherpa_onnx::OnlineRecognizer` — the ASR runtime (static link)
//!   2. `ort::session::Session`          — the embedding runtime (dynamic)
//!
//! If both initialise and run, the embedding channel can live in-process and
//! no sidecar process is needed.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Locate the offline model directory the same way the app does.
fn models_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(home) = std::env::var("ULTRON_HOME") {
        candidates.push(PathBuf::from(home).join("models"));
    }
    candidates.push(PathBuf::from("models"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("models"));
        }
    }
    candidates.into_iter().find(|c| c.is_dir())
}

fn model_path(dir: &Path, rel: &str) -> Option<PathBuf> {
    let p = dir.join(rel);
    if p.exists() {
        Some(p)
    } else {
        None
    }
}

/// Run the spike. Returns `Ok(true)` if the two runtimes coexisted.
pub fn run() -> Result<bool> {
    let Some(dir) = models_dir() else {
        anyhow::bail!("no models directory found (set ULTRON_HOME or create ./models)");
    };

    let encoder = model_path(&dir, "asr/encoder.onnx")
        .context("models/asr/encoder.onnx missing — run `docker compose up models`")?;
    let decoder = model_path(&dir, "asr/decoder.onnx").context("models/asr/decoder.onnx missing")?;
    let joiner = model_path(&dir, "asr/joiner.onnx").context("models/asr/joiner.onnx missing")?;
    let tokens = model_path(&dir, "asr/tokens.txt").context("models/asr/tokens.txt missing")?;

    // --- Runtime A: sherpa-onnx (statically linked ONNX Runtime) -----------
    println!("[S1] loading sherpa-onnx recogniser (static ONNX Runtime)...");
    let mut config = sherpa_onnx::OnlineRecognizerConfig::default();
    config.model_config.transducer.encoder = Some(encoder.to_string_lossy().to_string());
    config.model_config.transducer.decoder = Some(decoder.to_string_lossy().to_string());
    config.model_config.transducer.joiner = Some(joiner.to_string_lossy().to_string());
    config.model_config.tokens = Some(tokens.to_string_lossy().to_string());
    config.model_config.provider = Some("cpu".into());
    config.model_config.num_threads = 1;

    let recognizer = sherpa_onnx::OnlineRecognizer::create(&config)
        .context("sherpa-onnx recogniser failed to initialise")?;
    println!("[S1] sherpa-onnx OK");

    // --- Runtime B: ort (dynamically loaded ONNX Runtime) ------------------
    println!("[S1] loading ort session (dynamic ONNX Runtime)...");
    let env = ort::init()
        .with_name("ultron-spike-s1")
        .build()
        .context("could not create the ONNX environment")?;
    let mut session = ort::session::Session::builder(&env)
        .context("ort session builder failed")?
        .commit_from_file(&encoder)
        .with_context(|| format!("ort failed to open {}", encoder.display()))?;
    let input_count = session.inputs().len();
    let output_count = session.outputs().len();
    println!("[S1] ort OK — {input_count} inputs, {output_count} outputs");

    // --- Run both together to prove they are not merely co-resident ------
    let stream = recognizer.create_stream();
    let samples = vec![0.0f32; 16000];
    stream.accept_waveform(16000, &samples);
    recognizer.decode(&stream);
    println!("[S1] sherpa-onnx decoded a silent buffer without crashing");

    // Drive a real inference through `ort` with the model's own input
    // shapes. A zero tensor of the right rank is enough to prove the two
    // runtimes coexist.
    let mut values = Vec::new();
    for input in session.inputs() {
        let shape = match input.dtype() {
            ort::value::ValueType::Tensor { shape, .. } => shape
                .iter()
                .map(|d| if *d < 0 { 1 } else { *d })
                .collect::<Vec<i64>>(),
            _ => continue,
        };
        let count: usize = shape.iter().map(|d| (*d).max(0) as usize).product();
        let data = vec![0i64; count.max(1)];
        values.push((
            input.name().to_string(),
            ort::value::Tensor::from_array((shape, data))?,
        ));
    }
    let outputs = session.run(values).context("ort inference failed")?;
    println!(
        "[S1] ort produced {} output(s) without crashing",
        outputs.len()
    );

    println!("[S1] RESULT: two ONNX Runtimes coexist in one process");
    Ok(true)
}

fn main() {
    match run() {
        Ok(true) => println!("[S1] PASS"),
        Ok(false) => {
            eprintln!("[S1] FAIL");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("[S1] ERROR: {e:#}");
            std::process::exit(2);
        }
    }
}
