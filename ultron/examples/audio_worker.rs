//! Local audio bridge spike: Python captures; Rust validates, resamples and runs ASR.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};
use ultron::{audio, config::Config};

#[derive(Deserialize)]
struct Header {
    sample_rate: u32,
    frames: usize,
    format: String,
}

fn receive(reader: &mut impl Read) -> Result<(Header, Vec<f32>)> {
    let mut size = [0; 4];
    reader.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!((1..=4096).contains(&size), "invalid header size");
    let mut header = vec![0; size];
    reader.read_exact(&mut header)?;
    let header: Header = serde_json::from_slice(&header)?;
    ensure!(header.format == "f32le-mono", "unsupported audio format");
    ensure!((8000..=96000).contains(&header.sample_rate), "invalid sample rate");
    ensure!(header.frames > 0 && header.frames <= header.sample_rate as usize * 60, "audio must be between 1 frame and 60 seconds");
    let mut bytes = vec![0; header.frames * 4];
    reader.read_exact(&mut bytes)?;
    let samples: Vec<f32> = bytes.chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
    ensure!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0), "invalid PCM sample");
    Ok((header, samples))
}

fn transcribe(stream: &mut TcpStream, recognizer: &mut audio::Recognizer) -> Result<serde_json::Value> {
    stream.set_read_timeout(Some(Duration::from_secs(75)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let (header, samples) = receive(stream)?;
    let rms = (samples.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt();
    let input = audio::resample(&samples, header.sample_rate, recognizer.sample_rate());
    let start = Instant::now();
    recognizer.reset();
    for chunk in input.chunks(3200) { recognizer.accept(chunk); }
    let text = recognizer.finalize();
    Ok(serde_json::json!({"ok": true, "text": text, "input_frames": header.frames,
        "input_sample_rate": header.sample_rate, "asr_frames": input.len(), "rms": rms,
        "recognition_ms": start.elapsed().as_millis(), "low_signal": rms < 0.0001}))
}

fn main() -> Result<()> {
    let address = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:4758".into());
    let config = Config::load();
    let model = |name: &str| config.resolve_model(name).with_context(|| format!("missing model {name}"));
    let mut recognizer = audio::Recognizer::new(&model("encoder.onnx")?, &model("decoder.onnx")?,
        &model("joiner.onnx")?, &model("tokens.txt")?, &model("bpe.model")?, config.asr.num_threads)?;
    let listener = TcpListener::bind(&address)?;
    println!("READY {address} — one request, maximum 60 seconds, local test only");
    std::io::stdout().flush()?;
    let (mut stream, _) = listener.accept()?;
    let response = match transcribe(&mut stream, &mut recognizer) {
        Ok(value) => value,
        Err(err) => serde_json::json!({"ok": false, "error": format!("{err:#}")}),
    };
    writeln!(stream, "{response}")?;
    println!("{response}");
    ensure!(response["ok"] == true, "audio request failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(header: serde_json::Value, samples: &[f32]) -> Vec<u8> {
        let header = serde_json::to_vec(&header).unwrap();
        let mut out = (header.len() as u32).to_be_bytes().to_vec();
        out.extend(header);
        for sample in samples { out.extend(sample.to_le_bytes()); }
        out
    }
    #[test]
    #[ignore = "requires installed local ASR models; run explicitly in the model-backed gate"]
    fn installed_recognizer_finalizes_short_tails_and_reuses_sessions() {
        let config = Config::load();
        let model = |name| config.resolve_model(name).expect("install the ASR models before running this test");
        let mut recognizer = audio::Recognizer::new(&model("encoder.onnx"), &model("decoder.onnx"), &model("joiner.onnx"), &model("tokens.txt"), &model("bpe.model"), 2).unwrap();
        for frames in [317, 3201, 97] {
            recognizer.reset();
            recognizer.accept(&vec![0.0; frames]);
            assert!(recognizer.finalize().is_empty(), "silence must not become a question");
        }
        // This checks model/stream lifecycle only, not speech accuracy.
    }

    #[test]
    fn accepts_pcm_and_preserves_samples() {
        let data = packet(serde_json::json!({"format":"f32le-mono","sample_rate":48000,"frames":2}), &[0.25,-0.5]);
        let (header, samples) = receive(&mut data.as_slice()).unwrap();
        assert_eq!(header.sample_rate, 48000);
        assert_eq!(samples, vec![0.25,-0.5]);
    }
    #[test]
    fn rejects_oversized_and_truncated_input() {
        assert!(receive(&mut u32::MAX.to_be_bytes().as_slice()).is_err());
        for (rate, frames, format) in [(0,1,"f32le-mono"),(16000,960001,"f32le-mono"),(16000,1,"pcm16"),(16000,2,"f32le-mono")] {
            let data = packet(serde_json::json!({"format":format,"sample_rate":rate,"frames":frames}), &[0.0]);
            assert!(receive(&mut data.as_slice()).is_err());
        }
    }
    #[test]
    fn rejects_nonfinite_samples() {
        let data = packet(serde_json::json!({"format":"f32le-mono","sample_rate":16000,"frames":1}), &[f32::NAN]);
        assert!(receive(&mut data.as_slice()).is_err());
    }
}
