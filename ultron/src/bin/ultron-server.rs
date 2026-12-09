//! `ultron-server` — the Ultron service.
//!
//! The service exposes the HTTP + WebSocket API of `ultron::server` over the
//! existing crates: the forward search, the corpus recall, the maintenance
//! pipeline and the voice bridge.
//!
//! # The environment
//!
//! | Variable | Required | Meaning |
//! |---|---|---|
//! | `ULTRON_TOKEN` | yes | the API token; at least 32 characters |
//! | `ULTRON_HOME` | no | the data directory (database, models, settings) |
//! | `ULTRON_PORT` | no | the listening port (default 4760) |
//!
//! The token is never logged. The service refuses to start without a valid
//! one, because an unauthenticated service that exposes a search engine and
//! a microphone is not a service, it is a leak.
//!
//! # The bind address
//!
//! The server binds `0.0.0.0` by default, because in a container that is
//! how the service becomes reachable from the host. **The host must then
//! publish the port to the loopback interface only** — a container that
//! publishes `0.0.0.0:4760` exposes an authenticated API to the network.
//!
//! `--bind` overrides the address, so a native run can use `127.0.0.1`.

use std::sync::Arc;

use ultron::server::{self, AppState, ServiceConfig};

fn usage() {
    println!(
        r#"
  Ultron Server — the HTTP + WebSocket service

  USAGE:
    ultron-server [--bind <address>] [--port <port>]

  OPTIONS:
    --bind <address>   the address to listen on (default 0.0.0.0)
    --port <port>      the port to listen on (default 4760, or $ULTRON_PORT)
    --help             print this message

  ENVIRONMENT:
    ULTRON_TOKEN   required, at least 32 characters
    ULTRON_HOME    optional, the data directory
    ULTRON_WEB_DIR optional, the built Web client directory
    ULTRON_PORT    optional, the listening port
"#,
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let mut bind: Option<std::net::IpAddr> = None;
    let mut port: Option<u16> = None;

    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--help" | "-h" => {
                usage();
                return;
            }
            "--bind" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("Error: --bind needs an address");
                    std::process::exit(2);
                };
                match value.parse() {
                    Ok(parsed) => bind = Some(parsed),
                    Err(_) => {
                        eprintln!("Error: `{value}` is not a valid IP address");
                        std::process::exit(2);
                    }
                }
            }
            "--port" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("Error: --port needs a number");
                    std::process::exit(2);
                };
                match value.parse() {
                    Ok(parsed) => port = Some(parsed),
                    Err(_) => {
                        eprintln!("Error: `{value}` is not a valid port");
                        std::process::exit(2);
                    }
                }
            }
            other => {
                eprintln!("Error: unknown argument `{other}`");
                usage();
                std::process::exit(2);
            }
        }
        index += 1;
    }

    // The configuration comes from the environment, and the flags override
    // it.
    let mut config = match ServiceConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            // The message never contains the token itself — only the
            // environment variable's name.
            eprintln!("Error: {error}");
            std::process::exit(2);
        }
    };
    if let Some(bind) = bind {
        config = config.with_bind(bind);
    }
    if let Some(port) = port {
        config.port = port;
    }

    // The data directory is resolved before the state is built, so every
    // subsystem agrees on where the database lives.
    ultron::paths::set_cli_data_dir(Some(config.home.clone()));

    let state: Arc<AppState> = match AppState::new(config) {
        Ok(state) => state,
        Err(error) => {
            eprintln!("Error: the service could not start: {error}");
            std::process::exit(1);
        }
    };

    // The voice models are loaded lazily and in the background: a missing
    // model must not stop the service, it must only make the *voice*
    // unavailable, and the readiness probe says so.
    {
        let voice_state = state.clone();
        tokio::spawn(async move {
            load_voice_models(voice_state).await;
        });
    }

    if let Err(error) = server::serve(state).await {
        eprintln!("Error: the service stopped: {error}");
        std::process::exit(1);
    }
}

/// Load the ASR and the TTS models and record their readiness.
///
/// # Why this is not fatal
///
/// The service has three jobs that do not need a voice model: the forward
/// search, the corpus recall and the dashboard. A missing model therefore
/// degrades the service rather than stopping it, and `/api/ready` reports
/// the degraded state so a supervisor can see it.
async fn load_voice_models(state: Arc<AppState>) {
    let settings = state.settings.read().await.clone();

    // The ASR model is checked by loading it — the check is the load.
    let asr_ready = tokio::task::spawn_blocking({
        let settings = settings.clone();
        move || {
            let encoder = settings.resolve_model("encoder.onnx");
            let decoder = settings.resolve_model("decoder.onnx");
            let joiner = settings.resolve_model("joiner.onnx");
            let tokens = settings.resolve_model("tokens.txt");
            match (encoder, decoder, joiner, tokens) {
                (Some(encoder), Some(decoder), Some(joiner), Some(tokens)) => {
                    let bpe = settings.resolve_model("bpe.model");
                    match crate_voice_recognizer(
                        &encoder,
                        &decoder,
                        &joiner,
                        &tokens,
                        bpe.as_deref(),
                        settings.asr.num_threads,
                    ) {
                        Ok(_) => (true, None),
                        Err(error) => (false, Some(error)),
                    }
                }
                _ => (
                    false,
                    Some("the ASR models are not installed".to_string()),
                ),
            }
        }
    })
    .await;

    let tts_ready = tokio::task::spawn_blocking({
        let settings = settings.clone();
        move || {
            let model = settings.resolve_tts_model("en_US-amy-low.onnx");
            let tokens = settings.resolve_tts_model("en_tokens.txt");
            match (model, tokens) {
                (Some(model), Some(tokens)) => {
                    let speaker = ultron::tts::Speaker::new(
                        Some(&model),
                        Some(&tokens),
                        settings.tts.speed,
                        settings.tts.num_threads,
                    );
                    if speaker.is_available() {
                        (true, None)
                    } else {
                        (
                            false,
                            Some("the TTS model could not be loaded".to_string()),
                        )
                    }
                }
                _ => (
                    false,
                    Some("the TTS models are not installed".to_string()),
                ),
            }
        }
    })
    .await;

    let (asr_ready, asr_error) = asr_ready.unwrap_or((
        false,
        Some("the ASR check task failed".to_string()),
    ));
    let (tts_ready, tts_error) = tts_ready.unwrap_or((
        false,
        Some("the TTS check task failed".to_string()),
    ));

    let mut voice = state.voice.write().await;
    voice.asr_ready = asr_ready;
    voice.asr_error = asr_error;
    voice.tts_ready = tts_ready;
    voice.tts_error = tts_error;
    drop(voice);

    if asr_ready && tts_ready {
        println!("voice models are ready");
    } else {
        println!("voice models are not ready — the service runs without a voice");
    }
}

/// Build a recogniser, to check whether the ASR model can be loaded.
fn crate_voice_recognizer(
    encoder: &std::path::Path,
    decoder: &std::path::Path,
    joiner: &std::path::Path,
    tokens: &std::path::Path,
    bpe: Option<&std::path::Path>,
    num_threads: i32,
) -> Result<(), String> {
    ultron::audio::Recognizer::new(
        encoder,
        decoder,
        joiner,
        tokens,
        bpe.unwrap_or_else(|| std::path::Path::new("")),
        num_threads,
    )
    .map(|_| ())
    .map_err(|error| format!("the recogniser could not be loaded: {error}"))
}
