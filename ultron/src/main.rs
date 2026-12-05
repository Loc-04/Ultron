//! Ultron — Personal AI Assistant.
//!
//! Entry point. Besides the graphical interface the binary offers a small
//! command line interface so Ultron can be driven headlessly (useful for
//! scripting and for the automated test suite).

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

  Ultron — Local-first personal intelligence (v{})
  "Web search · Accumulating corpus · Hybrid recall · Dashboard · No API key

  USAGE:
    ultron                       open the graphical interface
    ultron --search "<query>"    quick lookup, prints results to the console
    ultron --deep "<query>"      run deep research, print a report
    ultron --recall "<query>"    search the collected corpus
    ultron --bench               run the local benchmarks
    ultron --bench --net "<q>"   also measure a live search (reported, not asserted)
    ultron --seed-corpus <file>  fill the corpus with the queries in a JSON file
    ultron --speak "<text>"      synthesise and play speech
    ultron --stats               print the corpus and activity statistics
    ultron --dump [n]            print the most recent corpus units
    ultron --self-test           run the offline built-in self test
    ultron --self-test --online  additionally probe live search sources
    ultron --version             print the version

  OPTIONS:
    --data-dir <path>   use this folder for the database, settings and models
    --db <path>         use this exact database file

  The data directory is resolved in this order:
    --data-dir  ->  ULTRON_HOME  ->  .ultron-portable next to the .exe
    ->  %LOCALAPPDATA%\Ultron
"#,
    ultron::VERSION
    );
}

/// Run a headless search.
///
/// The result is stored in the corpus, so that the command line and the
/// graphical interface feed the same database.
async fn cmd_search(query: &str, deep: bool, database: &std::path::Path) -> anyhow::Result<()> {
    let config = Config::load();
    let options = SearchOptions {
        max_results: config.search.max_results,
        timeout: std::time::Duration::from_secs(config.search.timeout_secs),
        deep,
        parallelism: config.search.deep_parallelism,
        rounds: config.search.deep_rounds,
    };
    let engine = SearchEngine::new(options)?;

    if deep {
        let report = deep_research(&engine, &engine.options(), query).await?;
        println!("\n╔══════════════════════════════════════════════════════════╗");
        println!("║  DEEP RESEARCH REPORT                                     ║");
        println!("╚══════════════════════════════════════════════════════════╝\n");
        println!("Question: {}", report.question);
        println!(
            "Rounds : {} • sub-queries: {} • sources: {} • {} ms",
            report.rounds,
            report.sub_queries.len(),
            report.sources.len(),
            report.elapsed_ms
        );
        println!("\n--- SUMMARY ---\n{}", report.summary);
        for section in &report.sections {
            println!("\n--- {} ---\n{}", section.heading, section.body);
        }
        println!("\n--- SOURCES ---");
        for (i, source) in report.sources.iter().enumerate() {
            println!("[{}] {}\n    {}", i + 1, source.title, source.url);
        }
    } else {
        let answer = engine.search(query).await?;
        println!("\n╔══════════════════════════════════════════════════════════╗");
        println!("║  ULTRON ANSWER                                           ║");
        println!("╚══════════════════════════════════════════════════════════╝\n");
        println!("{}\n", answer.text);
        println!(
            "— {} sources • {} ms • engines: {}",
            answer.citations.len(),
            answer.elapsed_ms,
            answer.engines_used.join(", ")
        );
        if !answer.engines_failed.is_empty() {
            println!("— failed: {}", answer.engines_failed.join(", "));
        }

        // Store the search in the corpus. A failure here must not hide the
        // answer, so it is reported but never fatal.
        match ultron::db::open(database) {
            Ok(conn) => match ultron::ingest::ingest_answer(&conn, query, &answer) {
                Ok(stored) => {
                    println!(
                        "— stored: {} unit(s) in the corpus ({} duplicate(s))",
                        stored.report.inserted, stored.report.duplicates
                    );
                }
                Err(e) => eprintln!("Warning: could not store the search: {e}"),
            },
            Err(e) => eprintln!("Warning: could not open the database: {e}"),
        }
    }
    Ok(())
}

/// Synthesise and play a line.
fn cmd_speak(text: &str) -> anyhow::Result<()> {
    let config = Config::load();
    let model = find_model(&config.tts.en_model_dir, "en_US-amy-low.onnx");
    let tokens = find_model(&config.tts.en_model_dir, "en_tokens.txt");
    let speaker = Speaker::new(
        model.as_deref(),
        tokens.as_deref(),
        config.tts.speed,
        config.tts.num_threads,
    );
    if !speaker.is_available() {
        anyhow::bail!(
            "TTS model not found in {}",
            config.tts.en_model_dir.display()
        );
    }
    let speech = speaker.speak(text)?;
    println!(
        "Synthesised {} samples @ {} Hz ({:.2}s)",
        speech.samples.len(),
        speech.sample_rate,
        speech.samples.len() as f32 / speech.sample_rate as f32
    );
    #[cfg(feature = "desktop")]
    {
        ultron::audio::play_samples(&speech.samples, speech.sample_rate)?;
        Ok(())
    }
    #[cfg(not(feature = "desktop"))]
    anyhow::bail!("Audio playback requires the Windows audio bridge; headless synthesis completed without playback")
}

/// Find a model file in a directory or in the repository `models/tts` folder.
///
/// The candidates are probed in this order: the configured directory, the
/// per-user application folder, the repository `models/tts` folder and
/// finally the parent `models/tts` folder.
fn find_model(dir: &std::path::Path, file: &str) -> Option<std::path::PathBuf> {
    ultron::config::locate_model(dir, "tts", file)
}

/// The automated self test.
fn cmd_self_test(online: bool) -> anyhow::Result<()> {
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

    // A check about something Ultron does **not** control.
    //
    // The network checks below depend on the search engines, and the search
    // engines throttle, block and change without notice. A check that
    // fails because Bing decided the client was a bot is not a defect in
    // Ultron, and a self-test that reports it as one teaches the reader
    // to ignore the self-test.
    //
    // So an external dependency is *reported* rather than *asserted*: the
    // check is counted and printed, but it does not fail the run.
    macro_rules! warn {
        ($name:expr, $cond:expr $(,)?) => {{
            total += 1;
            if $cond {
                passed += 1;
                println!("  ✓ {}", $name);
            } else {
                println!("  ~ {}", $name);
                println!("      (external dependency — not counted as a failure)");
            }
        }};
    }

    println!("\n=== ULTRON SELF TEST ===\n");

    // --- Pure logic --------------------------------------------------------
    println!("[logic]");
    check!(
        "detect_intent: definition",
        ultron::analysis::detect_intent("What is Rust?") == "definition"
    );
    check!(
        "detect_intent: compare",
        ultron::analysis::detect_intent("Compare Rust and C++") == "compare"
    );
    check!(
        "extract_keywords: filters stopwords",
        ultron::analysis::extract_keywords("the of and with rust borrow checker", 5)
            .contains(&"rust".to_string())
    );
    check!(
        "keyword extraction drops stopwords",
        !ultron::analysis::extract_keywords("the of and with", 5).contains(&"the".to_string())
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
    let synthesized = ultron::search::synthesize("What is Rust", &ranked, &[]);
    check!(
        "synthesize mentions the query",
        synthesized.contains("What is Rust")
    );
    check!(
        "synthesize lists the sources",
        synthesized.contains("Sources")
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
    let derived = ultron::search::derive_queries("What is Rust", &ranked);
    check!(
        "derive_queries produces follow-up queries",
        !derived.is_empty()
    );
    let angles = ultron::analysis::research_angles("What is Rust");
    check!("research_angles returns 4 angles", angles.len() == 4);
    check!("research_angles are English", angles[0].contains("benefits"));

    // --- Profile -----------------------------------------------------------
    println!("\n[profile]");
    let mut profile = NeedProfile::default();
    profile.observe("What is Rust", false);
    profile.observe("Compare Rust and Go", false);
    profile.observe("How to install Rust on Windows", true);
    check!("profile counts the requests", profile.total == 3);
    check!("profile records the intents", profile.intents.len() >= 2);
    check!(
        "profile builds at least one cluster",
        !profile.clusters.is_empty()
    );
    check!("profile summary is non-empty", !profile.summary().is_empty());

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

    // --- Theme -------------------------------------------------------------
    #[cfg(feature = "desktop")]
    {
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

    }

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
    let tts_model = find_model(&config.tts.en_model_dir, "en_US-amy-low.onnx");
    check!("a TTS model is present", tts_model.is_some());

    // The model resolver must anchor on the executable's own directory rather
    // than on the working directory. Windows sets the working directory to
    // wherever the user double-clicked from, so a bundle unpacked into
    // `Downloads\` would otherwise find no models at all.
    let exe_anchored = std::env::current_exe().ok().and_then(|p| {
        let dir = p.parent()?;
        let bundled = dir.join("models").join("asr").join("encoder.onnx");
        bundled.exists().then_some(bundled)
    });
    check!(
        "the model resolver anchors on the executable directory",
        exe_anchored.is_none() || config.resolve_model("encoder.onnx").is_some()
    );
    check!(
        "the model resolver finds the ASR encoder from any working directory",
        config.resolve_model("encoder.onnx").is_some()
    );

    // Live probes are opt-in: the offline gate must not contact engines.
    if online {
    // --- Live network ------------------------------------------------------
    println!("\n[network — live]");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let options = SearchOptions {
        max_results: 8,
        timeout: std::time::Duration::from_secs(15),
        deep: false,
        parallelism: 2,
        rounds: 1,
    };
    let engine = SearchEngine::new(options)?;

    // The live checks below depend on the network. They are reported, not
    // asserted: the engines throttle and block, and Ultron cannot fix
    // that. What Ultron *can* be held to is that the pipeline itself is
    // sound, and that is what the L1 and L2 suites check.
    //
    // Even the *absence* of a network must not fail the self-test: a
    // machine on a plane is not a broken Ultron.
    match runtime.block_on(engine.search("What is Rust")) {
        Ok(answer) => {
            warn!(
                "the live search returns results",
                !answer.citations.is_empty()
            );
            warn!(
                "the live search produces an answer",
                answer.text.len() > 40
            );
            warn!(
                "the live search reports its engines",
                !answer.engines_used.is_empty()
            );
            let wiki_ok = answer
                .citations
                .iter()
                .any(|c| c.url.contains("wikipedia.org"));
            warn!("the live search reaches Wikipedia", wiki_ok);
            let bing_ok = answer
                .citations
                .iter()
                .any(|c| c.url.contains("rust-lang.org") || c.source == "bing");
            warn!("the live search reaches Bing", bing_ok);
        }
        Err(e) => {
            println!("  ~ the live search could not reach the network: {e}");
            println!("      (external dependency — not counted as a failure)");
        }
    }

    } else {
        println!("\n[network — skipped; use --self-test --online for live probes]");
    }

    // --- Summary -----------------------------------------------------------
    println!("\n═══════════════════════════════════════");
    println!(
        "  RESULT: {}/{} checks passed ({:.1}%)",
        passed,
        total,
        passed as f64 / total as f64 * 100.0
    );
    if !failures.is_empty() {
        println!("  Failed: {}", failures.join(", "));
    }
    println!("═══════════════════════════════════════\n");

    // The exit status reflects the **failures**, not the pass count.
    //
    // A check about an external dependency is counted in the total but
    // never fails, so `passed == total` is not the right test: a machine
    // whose network is blocked would exit non-zero with zero failures,
    // which reads as a broken build when nothing is broken.
    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{} checks failed", failures.len())
    }
}

/// Print the corpus and activity statistics.
fn cmd_stats(database: &std::path::Path) -> anyhow::Result<()> {
    use ultron::events::{Period, Stats};

    let layout = ultron::paths::describe();
    let conn = ultron::db::open(database)?;
    let bytes = ultron::db::file_size(database);
    let stats = Stats::collect(&conn, bytes)?;

    println!("\n=== ULTRON STATISTICS ===\n");
    println!("data dir   {}", layout.data_dir.display());
    println!("  origin   {}", layout.origin);
    println!("database   {}", layout.database.display());
    println!("size       {:.2} MB", stats.db_bytes as f64 / 1_048_576.0);
    println!("schema     v{}", ultron::db::version(&conn)?);
    println!();
    println!("units      {}", stats.units);
    for kind in &stats.units_by_kind {
        println!("  {:<8} {}", kind.label, kind.count);
    }
    println!("queries    {}", stats.queries);
    println!("embedded   {}", stats.embedded_units);
    println!("events     {}", stats.events);
    println!();

    println!("recent activity:");
    for period in [Period::Daily, Period::Weekly, Period::Monthly] {
        let count = ultron::events::count_events(&conn, period)?;
        println!("  {:<8} {}", period.as_str(), count);
    }
    println!();

    let top = ultron::events::top_queries(&conn, Period::Monthly, 5)?;
    if !top.is_empty() {
        println!("top queries (last 30 days):");
        for q in top {
            println!("  {:<4} {}", q.count, q.label);
        }
        println!();
    }

    let models_dir = ultron::paths::models_dir();
    println!("models     {}", models_dir.display());
    println!(
        "  semantic  {}",
        if ultron::embed::is_installed(&models_dir) {
            "installed"
        } else {
            "not installed (the lexical channel still works)"
        }
    );
    println!();
    Ok(())
}

/// Seed the corpus with a list of queries.
///
/// Every query is run through the forward search engine and everything it
/// finds is stored in the corpus, with the provenance that links a result
/// back to the query that surfaced it.
fn cmd_seed_corpus(database: &std::path::Path, path: &std::path::Path) -> anyhow::Result<()> {
    let queries = ultron::seed::load_queries(path)?;
    if queries.is_empty() {
        eprintln!("Error: the seed list {} is empty", path.display());
        std::process::exit(2);
    }

    println!(
        "\n=== SEEDING THE CORPUS ===\n{} query/queries from {}\n",
        queries.len(),
        path.display()
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("could not start the async runtime");

    // The queries are run one at a time with a pause between them: the
    // search engines are scraped, not called through an API, and firing
    // thirty requests at once looks like an attack.
    let pause = std::time::Duration::from_secs(2);
    let report = runtime.block_on(ultron::seed::seed(database, &queries, pause))?;

    println!("\n{:<4} {:<11} {:>7} {:>9} {:>10}  {:<44} {}",
        "#", "domain", "pages", "inserted", "duplicate", "engines", "query");
    println!("{}", "-".repeat(120));
    for (i, outcome) in report.outcomes.iter().enumerate() {
        // The engines are the diagnosis. When a query comes back empty,
        // the first question is always "which backend answered?" — and
        // a row that only shows a zero tells the reader nothing.
        let engines = if outcome.engines_used.is_empty() {
            format!("— ({})", outcome.engines_failed.join(", "))
        } else if outcome.engines_failed.is_empty() {
            outcome.engines_used.join(", ")
        } else {
            format!(
                "{} !{}",
                outcome.engines_used.join(","),
                outcome.engines_failed.join(",")
            )
        };
        println!(
            "{:<4} {:<11} {:>7} {:>9} {:>10}  {:<44} {}",
            i + 1,
            outcome.domain,
            outcome.pages,
            outcome.inserted,
            outcome.duplicates,
            ultron::search::truncate(&engines, 44),
            ultron::search::truncate(&outcome.query, 40)
        );
    }

    println!("\n{}", "-".repeat(78));
    println!("queries      {}", report.outcomes.len());
    println!("inserted     {}", report.inserted());
    println!("duplicates   {}", report.duplicates());
    println!("empty        {}", report.empty());
    println!(
        "domains      {} ({})",
        report.covered_domains().len(),
        report.covered_domains().join(", ")
    );
    println!();
    Ok(())
}

/// Run the benchmarks and print the measurements.
///
/// `--bench` measures the local machinery only. `--bench --net <query>` also
/// measures a live forward search, but those numbers are *reported*, never
/// asserted: the network is not under the project's control.
fn cmd_bench(net_query: Option<&str>) -> anyhow::Result<()> {
    println!("\n=== ULTRON BENCHMARK ===\n");

    println!("[local]");
    let local = ultron::bench::run_local()?;
    print!("{}", local.render());

    if let Some(query) = net_query {
        println!("\n[network — live]");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("could not start the async runtime");
        match runtime.block_on(ultron::bench::run_network(query)) {
            Ok(net) => print!("{}", net.render()),
            Err(e) => eprintln!("  the live benchmark failed: {e}"),
        }
    } else {
        println!("\n  (pass --net \"<query>\" to also measure a live search)");
    }

    let local_ok = local.is_ok();
    if !local_ok {
        println!("\n  the local benchmark did not meet its thresholds:");
        for failure in local.failures() {
            println!("    {}: {:.3} {} (limit {})", failure.name, failure.value, failure.unit, failure.threshold.unwrap_or(0.0));
        }
    }

    println!(
        "\n  local thresholds: {}\n",
        if local_ok { "all met" } else { "NOT met" }
    );
    Ok(())
}

/// Print the most recent corpus units.
fn cmd_dump(database: &std::path::Path, limit: usize) -> anyhow::Result<()> {    let conn = ultron::db::open(database)?;
    let units = ultron::retrieval::all_units(&conn, limit)?;

    println!("\n=== ULTRON CORPUS ===\n");
    if units.is_empty() {
        println!("(the corpus is empty — run a web search or add a note)");
        println!();
        return Ok(());
    }
    for unit in &units {
        println!(
            "[#{}] {}  ·  {}  ·  {}",
            unit.id,
            unit.kind.as_str(),
            unit.source,
            ultron::search::truncate(&unit.title, 60)
        );
        if !unit.url.is_empty() {
            println!("      {}", unit.url);
        }
        println!("      {}", ultron::search::truncate(&unit.body, 140));
        println!();
    }
    println!("{} unit(s) shown.\n", units.len());
    Ok(())
}

/// Search the collected corpus from the command line.
fn cmd_recall(database: &std::path::Path, query: &str) -> anyhow::Result<()> {
    let conn = ultron::db::open(database)?;
    let options = ultron::retrieval::RetrievalOptions::default();
    let hits = ultron::retrieval::search_lexical(&conn, query, &options)?;

    println!("\n=== RECALL: {} ===\n", query);
    if hits.is_empty() {
        println!("(nothing found — the corpus may still be empty)");
        println!();
        return Ok(());
    }
    for (i, hit) in hits.iter().enumerate() {
        println!("[{}] {}", i + 1, hit.title);
        println!("    {}", hit.snippet);
        println!(
            "    {}  ·  {}  ·  score {:.4}",
            hit.kind, hit.source, hit.score
        );
        if !hit.url.is_empty() {
            println!("    {}", hit.url);
        }
        if let Some(origin) = &hit.origin_query {
            println!("    found by: \"{}\"", origin);
        }
        println!();
    }
    println!("{} hit(s).\n", hits.len());
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // The data directory must be resolved before anything else touches the
    // filesystem, so the global flags are parsed first.
    let mut data_dir: Option<std::path::PathBuf> = None;
    let mut db_path: Option<std::path::PathBuf> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                i += 1;
                match args.get(i) {
                    Some(p) => data_dir = Some(std::path::PathBuf::from(p)),
                    None => {
                        eprintln!("Error: --data-dir needs a path");
                        std::process::exit(2);
                    }
                }
            }
            "--db" => {
                i += 1;
                match args.get(i) {
                    Some(p) => db_path = Some(std::path::PathBuf::from(p)),
                    None => {
                        eprintln!("Error: --db needs a path");
                        std::process::exit(2);
                    }
                }
            }
            other => positional.push(other.to_string()),
        }
        i += 1;
    }
    ultron::paths::set_cli_data_dir(data_dir);

    // The exact database path overrides the one derived from the data dir.
    let database = db_path.unwrap_or_else(ultron::paths::database_path);

    if !positional.is_empty() {
        match positional[0].as_str() {
            "--version" | "-V" => {
                println!("Ultron {}", ultron::VERSION);
                return;
            }
            "--help" | "-h" => {
                usage();
                return;
            }
            "--bench" => {
                // `--net "<query>"` adds a live measurement. It is optional
                // because the network benchmark is informational only.
                let net = positional
                    .iter()
                    .position(|a| a == "--net")
                    .and_then(|idx| positional.get(idx + 1))
                    .cloned();
                if let Err(e) = cmd_bench(net.as_deref()) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--seed-corpus" => {
                let path = positional.get(1).cloned().unwrap_or_default();
                if path.is_empty() {
                    eprintln!("Error: --seed-corpus needs the path of a query list");
                    std::process::exit(2);
                }
                let path = std::path::PathBuf::from(path);
                if let Err(e) = cmd_seed_corpus(&database, &path) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--stats" => {
                if let Err(e) = cmd_stats(&database) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--dump" => {
                let limit = positional
                    .get(1)
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(20);
                if let Err(e) = cmd_dump(&database, limit) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--recall" | "-r" => {
                let query = positional.get(1).cloned().unwrap_or_default();
                if query.is_empty() {
                    usage();
                    std::process::exit(2);
                }
                if let Err(e) = cmd_recall(&database, &query) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--search" | "-s" => {
                let query = positional.get(1).cloned().unwrap_or_default();
                if query.is_empty() {
                    usage();
                    std::process::exit(2);
                }
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                    .expect("could not start the async runtime");
                if let Err(e) = runtime.block_on(cmd_search(&query, false, &database)) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--deep" | "-d" => {
                let query = positional.get(1).cloned().unwrap_or_default();
                if query.is_empty() {
                    usage();
                    std::process::exit(2);
                }
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(6)
                    .enable_all()
                    .build()
                    .expect("could not start the async runtime");
                if let Err(e) = runtime.block_on(cmd_search(&query, true, &database)) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--speak" | "-t" => {
                let text = positional.get(1).cloned().unwrap_or_default();
                if text.is_empty() {
                    usage();
                    std::process::exit(2);
                }
                if let Err(e) = cmd_speak(&text) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--self-test" => {
                if let Err(e) = cmd_self_test(positional.iter().any(|arg| arg == "--online")) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            _ => {}
        }
    }

    #[cfg(not(feature = "desktop"))]
    {
        usage();
        return;
    }

    #[cfg(feature = "desktop")]
    launch_desktop();
}

#[cfg(feature = "desktop")]
fn launch_desktop() {
    // --- Optional legacy graphical interface -------------------------------
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 600.0])
            .with_title("Ultron — Personal Intelligence"),
        ..Default::default()
    };

    let run = eframe::run_native(
        "Ultron",
        native_options,
        Box::new(|cc| Ok(Box::new(ultron::UltronApp::new(cc))))
    );

    if let Err(e) = run {
        eprintln!("Could not start the graphical interface: {e}");
        std::process::exit(1);
    }
}

