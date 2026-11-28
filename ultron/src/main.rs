//! Ultron — Personal AI Assistant.
//!
//! Entry point. Besides the graphical interface the binary offers a small
//! command line interface so Ultron can be driven headlessly (useful for
//! scripting and for the automated test suite).

use std::time::Instant;

use ultron::analysis::{deep_research, NeedProfile};
use ultron::config::Config;
use ultron::search::{SearchEngine, SearchOptions};
use ultron::tts::Speaker;

/// Print the usage banner.
fn usage() {
    println!(
        r#"
  ██╗   ██╗██╗     ████████╗██████╗  ██████╗ ███╗   ██╗
  ██║   ██║██║     ╚══██╔══╝██╔══██╗██╔═══██╗████╗  ██║
  ██║   ██║██║        ██║   ██████╔╝██╔══██║██╔██╗ ██║
  ╚██╗ ██╔╝██║        ██║   ██╔══██╗██╔═══██║██║╚██╗██║
   ╚████╔╝ ███████╗   ██║   ██║  ██║██║  ██║██║ ╚████║
    ╚═══╝  ╚══════╝   ╚═╝   ╚═╝  ╚═╝╚═╝  ╚═╝╚═╝  ╚═══╝

  Ultron — Personal AI Assistant (v{})
  "Independent search engine · Offline VI/EN speech · Deep research · No API key

  USAGE:
    ultron                       mở giao diện đồ họa
    ultron --search "<query>"    tra cứu nhanh, in kết quả ra console
    ultron --deep "<query>"      chạy deep research, in báo cáo
    ultron --speak "<text>"      tổng hợp và phát giọng nói
    ultron --self-test           chạy bộ tự kiểm tra
    ultron --version             in phiên bản

  LƯU Ý: file .exe nằm ở target\release\ultron.exe
  Model nằm ở thư mục models\ (asr\, tts\) hoặc %LOCALAPPDATA%\Ultron\models
"#,
    ultron::VERSION
    );
}

/// Run a headless search.
async fn cmd_search(query: &str, deep: bool) -> anyhow::Result<()> {
    let config = Config::load();
    let options = SearchOptions {
        language: config.search.language.clone(),
        max_results: config.search.max_results,
        timeout: std::time::Duration::from_secs(config.search.timeout_secs),
        deep,
        parallelism: config.search.deep_parallelism,
        rounds: config.search.deep_rounds,
    };
    let engine = SearchEngine::new(options)?;

    if deep {
        let started = Instant::now();
        let report = deep_research(&engine, &engine.options(), query).await?;
        println!("\n╔══════════════════════════════════════════════════════════╗");
        println!("║  DEEP RESEARCH REPORT                                     ║");
        println!("╚══════════════════════════════════════════════════════════╝\n");
        println!("Câu hỏi : {}", report.question);
        println!(
            "Vòng   : {} • truy vấn phụ: {} • nguồn: {} • {} ms",
            report.rounds,
            report.sub_queries.len(),
            report.sources.len(),
            report.elapsed_ms
        );
        println!("\n--- TÓM TẮT ---\n{}", report.summary);
        for section in &report.sections {
            println!("\n--- {} ---\n{}", section.heading, section.body);
        }
        println!("\n--- NGUỒN ---");
        for (i, source) in report.sources.iter().enumerate() {
            println!("[{}] {}\n    {}", i + 1, source.title, source.url);
        }
        let _ = started;
    } else {
        let answer = engine.search(query).await?;
        println!("\n╔══════════════════════════════════════════════════════════╗");
        println!("║  ULTRON ANSWER                                           ║");
        println!("╚══════════════════════════════════════════════════════════╝\n");
        println!("{}\n", answer.text);
        println!(
            "— {} nguồn • {} ms • engines: {}",
            answer.citations.len(),
            answer.elapsed_ms,
            answer.engines_used.join(", ")
        );
        if !answer.engines_failed.is_empty() {
            println!("— thất bại: {}", answer.engines_failed.join(", "));
        }
    }
    Ok(())
}

/// Synthesise and play a line.
fn cmd_speak(text: &str) -> anyhow::Result<()> {
    let config = Config::load();
    let vi = find_model(&config.tts.vi_model_dir, "vi_VN-vais1000-medium.onnx")
        .or_else(|| find_model(&config.tts.en_model_dir, "en_US-amy-low.onnx"));
    let tokens = find_model(&config.tts.vi_model_dir, "tokens.txt")
        .or_else(|| find_model(&config.tts.en_model_dir, "en_tokens.txt"));
    let speaker = Speaker::new(
        vi.as_deref(),
        tokens.as_deref(),
        None,
        None,
        config.tts.speed,
        config.tts.num_threads,
    );
    if !speaker.is_available() {
        anyhow::bail!("Không tìm thấy model TTS trong {}", config.tts.vi_model_dir.display());
    }
    let speech = speaker.speak(text)?;
    println!(
        "Tổng hợp {} mẫu @ {} Hz ({:.2}s)",
        speech.samples.len(),
        speech.sample_rate,
        speech.samples.len() as f32 / speech.sample_rate as f32
    );
    ultron::audio::play_samples(&speech.samples, speech.sample_rate)?;
    Ok(())
}

/// Find a model file in a directory or in the repository `models/tts` folder.
fn find_model(dir: &std::path::Path, file: &str) -> Option<std::path::PathBuf> {
    let candidates = [
        dir.join(file),
        std::path::Path::new("models").join("tts").join(file),
        std::path::Path::new("..").join("models").join("tts").join(file),
    ];
    candidates.into_iter().find(|p| p.exists())
}

/// The automated self test.
fn cmd_self_test() -> anyhow::Result<()> {
    let mut passed = 0usize;
    let mut total = 0usize;
    let mut failures: Vec<String> = Vec::new();

    macro_rules! check {
        ($name:expr, $cond:expr $(,)?) => {{
            total += 1;
            if $cond {
                passed += 1;
                println!("  ✓ {}", $name);
            } else {
                println!("  ✗ {}", $name);
                failures.push($name.to_string());
            }
        }};
    }

    println!("\n=== ULTRON SELF TEST ===\n");

    // --- Pure logic --------------------------------------------------------
    println!("[logic]");
check!(
        "detect_language: tiếng Việt",
        ultron::analysis::detect_language("Xin chào, tôi cần trợ giúp về Rust") == "vi"
    );
    check!(
        "detect_language: English",
        ultron::analysis::detect_language("Hello, I need help with Rust") == "en"
    );
    check!(
        "detect_intent: definition",
        ultron::analysis::detect_intent("Rust là gì?") == "definition"
    );
    check!(
        "detect_intent: compare",
        ultron::analysis::detect_intent("So sánh Rust và C++") == "compare"
    );
    check!(
        "extract_keywords: filters stopwords",
        ultron::analysis::extract_keywords("của là và với rust borrow checker", 5)
            .contains(&"rust".to_string())
    );
    check!(
        "keyword extraction drops Vietnamese stopwords",
        !ultron::analysis::extract_keywords("của là và với", 5).contains(&"của".to_string())
    );
    check!(
        "cosine similarity is 1 for identical bags",
        (ultron::analysis::cosine(
            &["a".to_string(), "b".to_string()],
            &["a".to_string(), "b".to_string()]
        ) - 1.0)
            .abs()
            < 0.001
    );

    // --- HTML parsing -----------------------------------------------------
    println!("\n[parsers]");
    let bing_html = r#"<li class="b_algo"><h2><a href="https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9ydXN0LWxhbmcub3JnLw">Rust</a></h2><p class="b_lineclamp2">Rust is fast.</p></li>"#;
    let parsed = ultron::search::parse_bing(bing_html, 5);
    check!("parse_bing returns one result", parsed.len() == 1);
    check!(
        "parse_bing decodes the redirect URL",
        parsed.first().map(|r| r.url.as_str()) == Some("https://rust-lang.org/")
    );
    check!(
        "parse_bing extracts the snippet",
        parsed.first().map(|r| r.snippet.as_str()) == Some("Rust is fast.")
    );
    check!(
        "decode_bing_redirect leaves plain URLs untouched",
        ultron::search::decode_bing_redirect("https://example.com") == Some("https://example.com".into())
    );
    check!(
        "extract_title reads the <title> element",
        ultron::search::extract_title("<html><head><title>Hello World</title></head></html>")
            == "Hello World"
    );
    check!(
        "net::decode_entities handles named entities",
        ultron::net::decode_entities("A &amp; B &lt;tag&gt;") == "A & B <tag>"
    );
    check!(
        "net::decode_entities handles numeric entities",
        ultron::net::decode_entities("&#65;&#66;") == "AB"
    );
    check!(
        "net::strip_tags removes markup",
        ultron::net::strip_tags("<p>Hello <b>world</b></p>") == "Hello world"
    );
    check!(
        "net::host_of strips the scheme and www",
        ultron::net::host_of("https://www.rust-lang.org/learn") == "rust-lang.org"
    );

    // --- Ranking -----------------------------------------------------------
    println!("\n[ranking]");
    let results = vec![
        ultron::search::SearchResult {
            title: "Rust Programming Language".into(),
            url: "https://rust-lang.org/".into(),
            snippet: "Rust is a fast systems programming language with memory safety.".into(),
            source: "bing".into(),
            score: 0.7,
        },
        ultron::search::SearchResult {
            title: "Unrelated cooking blog".into(),
            url: "https://example.com/recipes".into(),
            snippet: "How to bake a very nice sourdough bread at home today.".into(),
            source: "bing".into(),
            score: 0.7,
        },
    ];
    let ranked = ultron::search::rank_results(&results, "rust programming language", 5);
    check!(
        "rank_results puts the relevant result first",
        ranked.first().map(|r| r.url.as_str()) == Some("https://rust-lang.org/")
    );
    check!(
        "rank_results deduplicates identical URLs",
        ultron::search::rank_results(
            &[results[0].clone(), results[0].clone()],
            "rust",
            5
        )
        .len()
            == 1
    );
    check!(
        "normalize_url removes trailing slashes and query strings",
        ultron::search::normalize_url("https://www.Example.com/a/?b=1#c") == "example.com/a"
    );

    // --- Synthesiser -------------------------------------------------------
    println!("\n[synthesiser]");
    let synthesized = ultron::search::synthesize(
        "Rust là gì",
        &ranked,
        &[],
        "vi"
    );
check!(
        "synthesize mentions the query",
        synthesized.contains("Rust là gì")
    );
    check!(
        "synthesize lists the sources",
        synthesized.contains("Nguồn")
    );
    check!(
        "split_sentences finds sentences",
        ultron::search::split_sentences("This is a fairly long sentence that should be detected. Another one here.")
            .len()
            >= 2
    );
    check!(
        "truncate respects the word boundary",
        ultron::search::truncate("alpha beta gamma delta", 12).ends_with('…')
    );

    // --- Derivation --------------------------------------------------------
    println!("\n[research]");
    let derived = ultron::search::derive_queries("Rust là gì", &ranked);
    check!(
        "derive_queries produces follow-up queries",
        !derived.is_empty()
    );
    let angles = ultron::analysis::research_angles("Rust là gì");
    check!("research_angles returns 4 angles", angles.len() == 4);
    check!(
        "research_angles are Vietnamese for a Vietnamese question",
        angles[0].contains("lợi ích")
    );

    // --- Profile -----------------------------------------------------------
    println!("\n[profile]");
    let mut profile = NeedProfile::default();
    profile.observe("Rust là gì", false);
    profile.observe("So sánh Rust và Go", false);
    profile.observe("Cách cài đặt Rust trên Windows", true);
    check!("profile counts the requests", profile.total == 3);
    check!("profile records the intents", profile.intents.len() >= 2);
    check!(
        "profile builds at least one cluster",
        !profile.clusters.is_empty()
    );
    check!(
        "profile summary is non-empty",
        !profile.summary("vi").is_empty()
    );

    // --- Clap detector -----------------------------------------------------
    println!("\n[clap detector]");
    use ultron::audio::ClapDetector;
    let mut detector = ClapDetector::new(0.15, 800, 20);
    let rate = 16000u32;
    let loud = vec![0.8f32; 1600]; // 100 ms
    let silence = vec![0.0f32; 1600];
    let mut fired = false;
    for _ in 0..2 {
        fired |= detector.process(&loud, rate);
        // The clap is confirmed on the frame where the burst decays.
        fired |= detector.process(&silence, rate);
    }
    check!("two claps trigger the wake event", fired);
    let mut detector = ClapDetector::new(0.15, 800, 20);
    let mut fired = false;
    fired |= detector.process(&loud, rate);
    fired |= detector.process(&silence, rate);
    check!(
        "a single clap does not trigger the wake event",
        !fired
    );
    let mut detector = ClapDetector::new(0.15, 800, 20);
    let quiet = vec![0.001f32; 16000];
    let mut fired = false;
    for _ in 0..20 {
        fired |= detector.process(&quiet, rate);
    }
    check!("background noise never triggers the wake event", !fired);

    // --- Resampling --------------------------------------------------------
    println!("\n[audio]");
    let resampled = ultron::audio::resample(&[0.0, 1.0, 0.0, 1.0], 16000, 8000);
    check!("resample halves the length", resampled.len() == 2);
    check!(
        "to_mono_f32 averages the channels",
        ultron::audio::to_mono_f32(&[1.0, 3.0, 0.0, 2.0], 2) == vec![2.0, 1.0]
    );

    // --- TTS text normalisation -------------------------------------------
    println!("\n[tts]");
    let spoken = ultron::tts::normalise_for_speech("**Bold** and [link](https://x.com)\n- item");
    check!(
        "normalise_for_speech strips markdown",
        !spoken.contains('*') && !spoken.contains("https://x.com")
    );
    check!(
        "Voice::detect picks Vietnamese for Vietnamese text",
        ultron::tts::Voice::detect("Xin chào, bạn khỏe không?") == ultron::tts::Voice::Vietnamese
    );
    check!(
        "Voice::detect picks English for English text",
        ultron::tts::Voice::detect("Hello there, how are you?") == ultron::tts::Voice::English
    );

    // --- Theme -------------------------------------------------------------
    println!("\n[theme]");
    let palette = ultron::theme::UltronPalette::default_dark();
    check!(
        "palette accent is reddish",
        palette.accent.r() > palette.accent.b()
    );
    check!(
        "hsv_to_rgb maps pure red",
        ultron::theme::hsv_to_rgb(0.0, 1.0, 1.0) == egui::Color32::from_rgb(255, 0, 0)
    );

    // --- Models on disk ----------------------------------------------------
    println!("\n[models]");
    let config = Config::load();
    check!(
        "ASR encoder is present",
        config.resolve_model("encoder.onnx").is_some()
    );
    check!(
        "ASR decoder is present",
        config.resolve_model("decoder.onnx").is_some()
    );
    check!(
        "ASR joiner is present",
        config.resolve_model("joiner.onnx").is_some()
    );
    check!(
        "ASR tokens are present",
        config.resolve_model("tokens.txt").is_some()
    );
    let vi = find_model(&config.tts.vi_model_dir, "vi_VN-vais1000-medium.onnx")
        .or_else(|| find_model(&config.tts.en_model_dir, "en_US-amy-low.onnx"));
    check!("a TTS model is present", vi.is_some());

    // --- Live network ------------------------------------------------------
    println!("\n[network — live]");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let options = SearchOptions {
        language: "vi".into(),
        max_results: 8,
        timeout: std::time::Duration::from_secs(15),
        deep: false,
        parallelism: 2,
        rounds: 1,
    };
    let engine = SearchEngine::new(options)?;
    let answer = runtime.block_on(engine.search("Rust là gì"))?;
    check!(
        "the live search returns results",
        !answer.citations.is_empty()
    );
check!(
        "the live search produces an answer",
        answer.text.len() > 40
    );
    check!(
        "the live search reports its engines",
        !answer.engines_used.is_empty()
    );
    let wiki_ok = answer
        .citations
        .iter()
        .any(|c| c.url.contains("wikipedia.org"));
    check!("the live search reaches Wikipedia", wiki_ok);
    let bing_ok = answer
        .citations
        .iter()
        .any(|c| c.url.contains("rust-lang.org") || c.source == "bing");
    check!("the live search reaches Bing", bing_ok);

    // --- Summary -----------------------------------------------------------
    println!("\n═══════════════════════════════════════");
    println!(
        "  KẾT QUẢ: {}/{} kiểm tra đạt ({:.1}%)",
        passed,
        total,
        passed as f64 / total as f64 * 100.0
    );
    if !failures.is_empty() {
        println!("  Thất bại: {}", failures.join(", "));
    }
    println!("═══════════════════════════════════════\n");

    if passed == total {
        Ok(())
    } else {
        anyhow::bail!("{} kiểm tra thất bại", failures.len())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.len() > 1 {
        match args[1].as_str() {
            "--version" | "-V" => {
                println!("Ultron {}", ultron::VERSION);
                return;
            }
            "--help" | "-h" => {
                usage();
                return;
            }
            "--search" | "-s" => {
                let query = args.get(2).cloned().unwrap_or_default();
                if query.is_empty() {
                    usage();
                    std::process::exit(2);
                }
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                    .expect("could not start the async runtime");
                if let Err(e) = runtime.block_on(cmd_search(&query, false)) {
                    eprintln!("Lỗi: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--deep" | "-d" => {
                let query = args.get(2).cloned().unwrap_or_default();
                if query.is_empty() {
                    usage();
                    std::process::exit(2);
                }
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(6)
                    .enable_all()
                    .build()
                    .expect("could not start the async runtime");
                if let Err(e) = runtime.block_on(cmd_search(&query, true)) {
                    eprintln!("Lỗi: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--speak" | "-t" => {
                let text = args.get(2).cloned().unwrap_or_default();
                if text.is_empty() {
                    usage();
                    std::process::exit(2);
                }
                if let Err(e) = cmd_speak(&text) {
                    eprintln!("Lỗi: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--self-test" => {
                if let Err(e) = cmd_self_test() {
                    eprintln!("Lỗi: {e}");
                    std::process::exit(1);
                }
                return;
            }
            _ => {}
        }
    }

    // --- Graphical interface ----------------------------------------------
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 600.0])
            .with_title("Ultron — Personal AI Assistant"),
        ..Default::default()
    };

    let run = eframe::run_native(
        "Ultron",
        native_options,
        Box::new(|cc| Ok(Box::new(ultron::UltronApp::new(cc))))
    );

    if let Err(e) = run {
        eprintln!("Không khởi động được giao diện: {e}");
        std::process::exit(1);
    }
}

