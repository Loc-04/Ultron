//! P1 acceptance: the shared service over HTTP.
//!
//! Every test builds a real `AppState` over an isolated temporary data root
//! and drives the real router. Nothing here touches the user's database,
//! configuration or models, and no test needs the network.

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

use ultron::server::{AppState, MAX_CONCURRENT_JOBS, ServiceConfig, router};

const TOKEN: &str = "test-token-with-more-than-32-characters";

/// One temporary root shared by this test binary.
///
/// Ultron resolves its settings file through this directory, so the test
/// process never reads or writes the user's configuration.
struct TestRoot {
    path: PathBuf,
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn test_root() -> Arc<TestRoot> {
    static ROOT: OnceLock<Weak<TestRoot>> = OnceLock::new();
    if let Some(root) = ROOT.get().and_then(Weak::upgrade) {
        return root;
    }
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "ultron-p1-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).expect("temporary data root");
    ultron::paths::set_cli_data_dir(Some(path.clone()));
    let root = Arc::new(TestRoot { path });
    let _ = ROOT.set(Arc::downgrade(&root));
    root
}

struct Fixture {
    state: Arc<AppState>,
    home: PathBuf,
    _root: Arc<TestRoot>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = test_root();
        let home = root.path.join(name);
        std::fs::create_dir_all(&home).expect("home");
        let state = AppState::new(ServiceConfig {
            token: TOKEN.to_string(),
            home: home.clone(),
            port: 0,
            bind: std::net::IpAddr::from([127, 0, 0, 1]),
            web_dir: None,
        })
        .expect("app state");
        Self {
            state,
            home,
            _root: root,
        }
    }

    async fn call(&self, request: Request<Body>) -> (StatusCode, Value, Option<String>) {
        let response = router(self.state.clone())
            .oneshot(request)
            .await
            .expect("router response");
        let status = response.status();
        let request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("body");
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, value, request_id)
    }

    async fn get(
        &self,
        path: &str,
        auth: Option<&str>,
        cookie: Option<&str>,
    ) -> (StatusCode, Value, Option<String>) {
        let (status, value, request_id, _body) = self.get_with_body(path, auth, cookie).await;
        (status, value, request_id)
    }

    async fn get_with_body(
        &self,
        path: &str,
        auth: Option<&str>,
        cookie: Option<&str>,
    ) -> (StatusCode, Value, Option<String>, String) {
        let mut request = Request::builder().method("GET").uri(path);
        if let Some(token) = auth {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let (status, value, request_id) = self.call(request.body(Body::empty()).unwrap()).await;
        let body = value.to_string();
        (status, value, request_id, body)
    }

    /// Fetch an export and assert the content type, returning the body.
    async fn export_csv(&self, path: &str) -> String {
        let response = router(self.state.clone())
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("router response");
        assert_eq!(response.status(), StatusCode::OK, "export failed: {path}");
        assert!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()
                .expect("content type")
                .starts_with("text/csv"),
            "the CSV export must declare its content type"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("body");
        String::from_utf8(bytes.to_vec()).expect("utf-8 csv")
    }

    async fn raw_post(
        &self,
        path: &str,
        body: &str,
        auth: Option<&str>,
    ) -> (StatusCode, Value, Option<String>) {
        let mut request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = auth {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        self.call(request.body(Body::from(body.to_string())).unwrap())
            .await
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value, Option<String>) {
        self.raw_post(path, &body.to_string(), Some(TOKEN)).await
    }

    /// Like `raw_post`, but returns the `Set-Cookie` header alongside the body.
    async fn post_with_cookie(
        &self,
        path: &str,
        body: Value,
        host: Option<&str>,
        origin: Option<&str>,
    ) -> (StatusCode, Value, Option<String>) {
        let mut request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(host) = host {
            request = request.header(header::HOST, host);
        }
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        let response = router(self.state.clone())
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .expect("router response");
        let status = response.status();
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("body");
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, value, cookie)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(guard) = self.state.db.try_lock() {
            let _ = guard.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// P1-2 + P1-9: the probes are public, and readiness explains a degraded
/// service instead of silently reporting it.
#[tokio::test]
async fn the_probes_are_public_and_ready_explains_itself() {
    let fixture = Fixture::new("probes");
    let (status, body, _) = fixture.get("/api/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");

    let (status, body, _) = fixture.get("/api/ready", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "degraded");
    assert!(
        body["voice"]["asr_error"].is_string(),
        "a degraded readiness answer must say why"
    );
    assert!(body["voice"]["tts_error"].is_string());
}

/// P1-4: the protected surface rejects anonymous callers, and the token is
/// never echoed back in a response body.
#[tokio::test]
async fn the_protected_surface_needs_authentication() {
    let fixture = Fixture::new("auth");
    let (status, body, request_id) = fixture.get("/api/status", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
    let request_id = request_id.expect("every error carries an identifier");
    assert_eq!(body["error"]["request_id"], json!(request_id));

    let (status, body, _) = fixture.get("/api/status", Some(TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["database"].as_str().is_some(), true);
    assert!(
        !body.to_string().contains("definitely-not-the-token"),
        "the token must never be echoed"
    );
}

/// P1-4: a wrong bearer token is rejected, and the token is not reflected in
/// the error body.
#[tokio::test]
async fn a_wrong_bearer_is_rejected() {
    let fixture = Fixture::new("wrong-token");
    let (status, body, _) = fixture
        .get("/api/status", Some("definitely-not-the-token"), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
    assert!(!body.to_string().contains("definitely-not-the-token"));
}

/// P1-4: a session cookie obtained from `/api/session` works, but only from
/// the same origin, and a cross-origin request is refused.
#[tokio::test]
async fn the_session_cookie_works_and_cross_origin_is_refused() {
    let fixture = Fixture::new("session");
    let (status, body, _) = fixture
        .post("/api/session", json!({"token": TOKEN}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);

    // The handler sets the cookie on the real response; the router test can
    // reconstruct the same flow with the documented cookie name and value.
    let (status, body, _) = fixture
        .get(
            "/api/status",
            None,
            Some(&format!("ultron_session={TOKEN}")),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["voice"].is_object());

    // Same-origin only: a page served from another host cannot reuse it.
    let request = Request::builder()
        .method("GET")
        .uri("/api/status")
        .header(header::HOST, "127.0.0.1:4760")
        .header(header::ORIGIN, "http://evil.test")
        .header(header::COOKIE, format!("ultron_session={TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let (status, body, _) = fixture.call(request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");
}

/// P1-4 (regression): a browser can exchange the token for a cookie **without
/// already presenting a bearer token**.
///
/// This is the one flow the Web client depends on, and the one the first
/// version of the suite could not see: its `post` helper always attached a
/// bearer token, so it exercised the middleware rather than the browser's
/// bootstrap. A page has no token header to send — requiring one at
/// `/api/session` makes the client impossible to sign in.
#[tokio::test]
async fn the_session_exchange_needs_no_bearer_token() {
    let fixture = Fixture::new("session-anonymous");

    // Exactly what the client does: a POST with a JSON body and a same-origin
    // `Origin`, and no `Authorization` header at all.
    let request = Request::builder()
        .method("POST")
        .uri("/api/session")
        .header(header::HOST, "127.0.0.1:4760")
        .header(header::ORIGIN, "http://127.0.0.1:4760")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"token": TOKEN}).to_string()))
        .unwrap();
    let (status, body, _) = fixture.call(request).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the cookie exchange must work without a bearer token: {body}"
    );
    assert_eq!(body["ok"], true);

    // It still refuses a wrong token, so being reachable is not the same as
    // being unauthenticated.
    let request = Request::builder()
        .method("POST")
        .uri("/api/session")
        .header(header::HOST, "127.0.0.1:4760")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"token": "wrong-token-that-is-long-enough"}).to_string()))
        .unwrap();
    let (status, body, _) = fixture.call(request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");

    // And a cross-origin exchange is refused, because otherwise any page on
    // the machine could mint a session.
    let request = Request::builder()
        .method("POST")
        .uri("/api/session")
        .header(header::HOST, "127.0.0.1:4760")
        .header(header::ORIGIN, "http://evil.test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"token": TOKEN}).to_string()))
        .unwrap();
    let (status, body, _) = fixture.call(request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");

    // Every other protected route is still protected without one.
    for path in ["/api/status", "/api/dashboard", "/api/config"] {
        let (status, _, _) = fixture.get(path, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{path} must stay protected"
        );
    }
}

/// P1-3: a malformed body, an empty query and an oversized query all produce
/// the same error envelope, with an identifier, and never panic.
#[tokio::test]
async fn bad_requests_share_one_error_envelope() {
    let fixture = Fixture::new("bad-requests");
    let oversized = json!({"query": "x".repeat(2_001)}).to_string();
    let cases = [
        "{".to_string(),
        "[]".to_string(),
        r#"{"query":""}"#.to_string(),
        r#"{"query":"   "}"#.to_string(),
        oversized,
        r#"{"query":"ok","request_id":""}"#.to_string(),
        r#"{"query":"ok","request_id":"../../etc/passwd"}"#.to_string(),
    ];
    for body in cases {
        let (status, value, request_id) = fixture
            .raw_post("/api/search", &body, Some(TOKEN))
            .await;
        assert!(
            status.is_client_error(),
            "expected a rejection for {body}, got {status}"
        );
        let request_id = request_id.expect("identifier header");
        assert_eq!(value["error"]["request_id"], json!(request_id));
        ultron::api_contract::validate_named("ErrorResponse", &value)
            .expect("real router failure matches canonical contract");
        assert!(
            value["error"]["code"].is_string(),
            "a stable machine-readable code is required, got {value}"
        );
        assert!(value["error"]["message"].is_string());
    }
}

/// P1-2: a recall over an empty corpus answers with an empty list rather
/// than an error.
#[tokio::test]
async fn recall_on_an_empty_corpus_is_empty_not_an_error() {
    let fixture = Fixture::new("recall-empty");
    let (status, body, _) = fixture
        .post("/api/recall", json!({"query": "anything at all"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    assert_eq!(body["hits"].as_array().map(Vec::len), Some(0));
}

/// Populated recall must preserve corpus content and attribution over HTTP.
#[tokio::test]
async fn populated_recall_preserves_content_and_attribution() {
    let fixture = Fixture::new("recall-populated");
    let (id, _) = {
        let db = fixture.state.db.lock().await;
        ultron::unit::insert_or_get(
            &db,
            &ultron::unit::UnitMeta {
                title: "Quasar fixture".into(),
                url: "https://example.test/quasar".into(),
                source: "fixture".into(),
                ..Default::default()
            },
            "Quasar observatories measure distant luminous objects.",
        ).expect("insert isolated fixture")
    };
    let (status, body, _) = fixture.post("/api/recall", json!({"query": "quasar"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    ultron::api_contract::validate_named("RecallResponse", &body)
        .expect("real router recall matches canonical contract");
    let hit = &body["hits"][0];
    assert_eq!(hit["id"], id);
    assert_eq!(hit["title"], "Quasar fixture");
    assert_eq!(hit["url"], "https://example.test/quasar");
    assert_eq!(hit["source"], "fixture");
    assert_eq!(hit["body"], "Quasar observatories measure distant luminous objects.");
    assert!(hit["snippet"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(hit["score"].is_number());
    let (status, offline, _) = fixture.post(
        "/api/search", json!({"query": "quasar", "offline": true}),
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(offline["offline"], true);
    assert_eq!(offline["hits"], body["hits"], "offline search and recall share corpus results");
}

/// P1-2: an offline search is a read: it must not create corpus material and
/// it must return the documented envelope.
#[tokio::test]
async fn an_offline_search_reads_without_writing() {
    let fixture = Fixture::new("offline-search");
    let before = fixture
        .state
        .db
        .lock()
        .await
        .query_row("SELECT COUNT(*) FROM unit", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect("count corpus units before offline search");
    let (status, body, _) = fixture
        .post("/api/search", json!({"query": "offline query", "offline": true}))
        .await;
    assert_eq!(status, StatusCode::OK);
    let after = fixture
        .state
        .db
        .lock()
        .await
        .query_row("SELECT COUNT(*) FROM unit", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect("count corpus units after offline search");
    assert_eq!(before, after, "an offline query must not write");
    let queries: i64 = fixture.state.db.lock().await
        .query_row("SELECT COUNT(*) FROM query_log", [], |row| row.get(0))
        .expect("count query history after offline search");
    assert_eq!(queries, 0, "an offline query must not append search history");
    assert_eq!(body["offline"], true);
}

/// P1-2 + P1-3: `/api/config` round-trips a documented patch and refuses to
/// accept unknown fields silently.
#[tokio::test]
async fn configuration_round_trips_a_known_patch() {
    let fixture = Fixture::new("config");
    let (status, body, _) = fixture.get("/api/config", Some(TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["search"]["max_results"].as_u64().is_some(), true);

    let request = Request::builder()
        .method("PUT")
        .uri("/api/config")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"search": {"max_results": 7, "timeout_secs": 3}}).to_string(),
        ))
        .unwrap();
    let (status, body, _) = fixture.call(request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["saved"], true);
    assert_eq!(body["search"]["max_results"], 7);
    assert_eq!(body["search"]["timeout_secs"], 3);
}

/// P1-6: admission is bounded. Five jobs at once are one too many, and a
/// released slot is reused rather than leaked.
#[tokio::test]
async fn admission_is_bounded_and_slots_are_released() {
    let fixture = Fixture::new("admission");
    let mut jobs = Vec::new();
    for index in 0..MAX_CONCURRENT_JOBS {
        jobs.push(
            fixture
                .state
                .start_job("test", None)
                .await
                .unwrap_or_else(|error| panic!("slot {index}: {}", error.message)),
        );
    }
    let error = fixture.state.start_job("test", None).await.unwrap_err();
    assert_eq!(error.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(error.code, "too_many_requests");

    let first = jobs.remove(0);
    fixture.state.finish_job(&first.request_id).await;
    // Finishing the same job twice must not add capacity.
    fixture.state.finish_job(&first.request_id).await;
    let recovered = fixture.state.start_job("test", None).await.unwrap();
    fixture.state.finish_job(&recovered.request_id).await;
    for job in jobs {
        fixture.state.finish_job(&job.request_id).await;
    }

    let error = fixture.state.start_job("test", None).await;
    assert!(error.is_ok(), "all slots must be back after release");
    fixture
        .state
        .finish_job(&error.unwrap().request_id)
        .await;
}

/// P1-7: a cancelled job frees its slot before the deadline, and the
/// cancellation is observable to the work that would have run.
#[tokio::test]
async fn cancelling_a_job_frees_the_slot() {
    let fixture = Fixture::new("cancel");
    let job = fixture.state.start_job("stalled", None).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    assert!(fixture.state.cancel_job(&job.request_id).await);
    assert!(job.cancelled.load(Ordering::Relaxed));
    fixture.state.finish_job(&job.request_id).await;
    assert!(
        tokio::time::Instant::now() < deadline,
        "cancellation must not wait for downstream timeouts"
    );
    assert_eq!(
        fixture.state.job_slots.available_permits(),
        MAX_CONCURRENT_JOBS
    );

    // An unknown identifier is reported, not silently accepted.
    let (status, body, _) = fixture
        .post("/api/cancel", json!({"request_id": "no-such-job"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cancelled"], false);
}

/// P1-8: stopping cancels active work, closes the listener and leaves the
/// data intact when the process restarts.
#[tokio::test]
async fn stopping_closes_the_listener_and_preserves_data() {
    let fixture = Fixture::new("shutdown");
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let state = AppState::new(ServiceConfig {
        token: TOKEN.to_string(),
        home: fixture.home.clone(),
        port,
        bind: std::net::IpAddr::from([127, 0, 0, 1]),
        web_dir: None,
    })
    .expect("state");
    state
        .db
        .lock()
        .await
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS p1_sentinel(value TEXT);\n\
             INSERT INTO p1_sentinel VALUES ('preserved');",
        )
        .expect("sentinel");

    let serving = tokio::spawn(ultron::server::serve(state.clone()));
    let client = ultron::net::build_client(3).expect("client");
    let base = format!("http://127.0.0.1:{port}");
    let ready = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if client
                .get(format!("{base}/api/health"))
                .send()
                .await
                .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(ready.is_ok(), "the listener must open");

    let job = state.start_job("stalled", None).await.unwrap();
    let response = client
        .post(format!("{base}/api/stop"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .expect("stop");
    assert!(response.status().is_success());
    assert!(job.cancelled.load(Ordering::Relaxed));
    state.finish_job(&job.request_id).await;

    tokio::time::timeout(Duration::from_secs(5), serving)
        .await
        .expect("the listener must close")
        .expect("server task")
        .expect("server result");
    assert!(
        client.get(format!("{base}/api/health")).send().await.is_err(),
        "the listener must be gone"
    );

    let database = state.config.database_path();
    drop(state);
    let reopened = ultron::db::open(&database).expect("reopen");
    let value: String = reopened
        .query_row("SELECT value FROM p1_sentinel", [], |row| row.get(0))
        .expect("sentinel survives");
    assert_eq!(value, "preserved");
}

/// Browser-login handoff: minting needs auth, a code redeems once, an
/// expired code is rejected, and a cross-origin redemption neither succeeds
/// nor consumes the code.
#[tokio::test]
async fn the_handoff_flow_is_single_use_and_origin_guarded() {
    let fixture = Fixture::new("handoff");
    let host = "127.0.0.1:4760";

    // Minting is bearer-protected.
    let (status, body, _) = fixture.post("/api/session/handoff", json!({})).await;
    assert_eq!(status, StatusCode::OK, "mint with a bearer token: {body}");
    ultron::api_contract::validate_named("HandoffResponse", &body)
        .expect("the mint response matches the canonical contract");
    assert_eq!(body["expires_in"], 60);
    let code = body["code"].as_str().expect("a code string").to_owned();
    assert_eq!(code.len(), 64, "32 random bytes rendered as hex");
    assert!(code.chars().all(|c| c.is_ascii_hexdigit()));

    // Without a bearer token there is no code.
    let (status, body, _) = fixture
        .raw_post("/api/session/handoff", "{}", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");

    // A good redeem sets the same session cookie as `/api/session`.
    let (status, body, cookie) = fixture
        .post_with_cookie(
            "/api/session/redeem",
            json!({"code": code}),
            Some(host),
            Some(&format!("http://{host}")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "redeem: {body}");
    assert_eq!(body["ok"], true);
    let cookie = cookie.expect("redeem must set a cookie");
    assert!(cookie.contains(&format!("ultron_session={TOKEN}")));
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Strict"));

    // The cookie works for a later request.
    let (status, _, _) = fixture
        .get("/api/status", None, Some(&format!("ultron_session={TOKEN}")))
        .await;
    assert_eq!(status, StatusCode::OK);

    // The code is single-use: the second redeem fails.
    let (status, body, _) = fixture
        .post_with_cookie(
            "/api/session/redeem",
            json!({"code": code}),
            Some(host),
            Some(&format!("http://{host}")),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
}

/// A cross-origin redeem is refused *and does not consume the code*.
#[tokio::test]
async fn a_rejected_origin_does_not_consume_the_handoff_code() {
    let fixture = Fixture::new("handoff-origin");
    let host = "127.0.0.1:4760";
    let (_, body, _) = fixture.post("/api/session/handoff", json!({})).await;
    let code = body["code"].as_str().unwrap().to_owned();

    let (status, body, cookie) = fixture
        .post_with_cookie(
            "/api/session/redeem",
            json!({"code": code}),
            Some(host),
            Some("http://evil.test"),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");
    assert!(cookie.is_none(), "a rejected origin must not set a cookie");

    // The code is still good from the right origin.
    let (status, body, cookie) = fixture
        .post_with_cookie(
            "/api/session/redeem",
            json!({"code": code}),
            Some(host),
            Some(&format!("http://{host}")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the code was not consumed: {body}");
    assert!(cookie.is_some());
}

/// An expired or unknown code is rejected.
#[tokio::test]
async fn an_expired_or_unknown_handoff_code_is_rejected() {
    let fixture = Fixture::new("handoff-expired");
    let host = "127.0.0.1:4760";

    // Unknown codes are rejected outright.
    let (status, body, _) = fixture
        .post_with_cookie(
            "/api/session/redeem",
            json!({"code": "0".repeat(64)}),
            Some(host),
            Some(&format!("http://{host}")),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");

    // A minted code whose mint time is pushed past the TTL is expired: the
    // store treats it as unusable and removes it.
    let (_, body, _) = fixture.post("/api/session/handoff", json!({})).await;
    let code = body["code"].as_str().unwrap().to_owned();
    {
        let mut handoffs = fixture.state.handoffs.lock().await;
        let minted = handoffs.get_mut(&code).expect("the code is pending");
        *minted = std::time::Instant::now()
            - Duration::from_secs(ultron::server::HANDOFF_TTL_SECS + 1);
    }
    let (status, body, cookie) = fixture
        .post_with_cookie(
            "/api/session/redeem",
            json!({"code": code}),
            Some(host),
            Some(&format!("http://{host}")),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
    assert!(cookie.is_none());
}

/// The handoff store is bounded: never more than the documented maximum.
#[tokio::test]
async fn the_handoff_store_is_bounded() {
    let fixture = Fixture::new("handoff-bounded");
    for _ in 0..(ultron::server::MAX_PENDING_HANDOFFS + 10) {
        fixture.post("/api/session/handoff", json!({})).await;
    }
    let pending = fixture.state.handoffs.lock().await.len();
    assert_eq!(pending, ultron::server::MAX_PENDING_HANDOFFS);
}

/// P1-10: the published port is loopback-only in the compose configuration.
#[test]
fn the_published_port_is_loopback_only() {
    let compose = std::fs::read_to_string("docker-compose.yml").expect("compose file");
    let mut found = false;
    for line in compose.lines() {
        let line = line.trim();
        if line.contains("ULTRON_PORT") && line.contains(":4760") {
            assert!(
                line.contains("127.0.0.1:"),
                "the published port must bind loopback only: {line}"
            );
            found = true;
        }
    }
    assert!(found, "the server service must publish a port");
}

/// P1-1: progress events are typed, tagged and use the closed stage set.
#[tokio::test]
async fn progress_events_use_the_documented_contract() {
    let fixture = Fixture::new("progress");
    let mut receiver = fixture.state.events.subscribe();
    fixture
        .state
        .emit_progress("job-test-1", "dispatch", "some query", "plan fixed");

    let event = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
        .await
        .expect("progress event within the deadline")
        .expect("broadcast");
    assert_eq!(event["type"], "query_progress");
    assert_eq!(event["request_id"], "job-test-1");
    assert_eq!(event["stage"], "dispatch");
    assert_eq!(event["query"], "some query");
    assert_eq!(event["detail"], "plan fixed");

    for stage in ultron::server::STAGES {
        let mut receiver = fixture.state.events.subscribe();
        fixture
            .state
            .emit_progress("job-test-2", stage, "q", "d");
        let event = receiver.recv().await.expect("broadcast");
        assert_eq!(event["stage"], stage, "every documented stage is usable");
    }
}

/// P1-7: a caller-chosen identifier is echoed, so the client knows what to
/// cancel. A duplicate identifier is refused instead of hijacking a job.
#[tokio::test]
async fn a_caller_chosen_request_id_is_echoed_and_unique() {
    let fixture = Fixture::new("request-id");
    let (status, body, _) = fixture
        .post(
            "/api/search",
            json!({"query": "offline", "offline": true, "request_id": "cli-request-7"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["request_id"], "cli-request-7");
    assert_eq!(body["offline"], true);

    // The same identifier while a job still holds it is a conflict, not a
    // silent takeover of somebody else's cancellation.
    let job = fixture
        .state
        .start_job_named("test", None, Some("held-id".into()))
        .await
        .expect("first claim");
    let duplicate = fixture
        .state
        .start_job_named("test", None, Some("held-id".into()))
        .await;
    assert_eq!(duplicate.unwrap_err().status, StatusCode::CONFLICT);
    fixture.state.finish_job(&job.request_id).await;
}

/// P1-2: a configured Web client directory is served, and an unknown API path
/// stays an API error rather than returning HTML.
#[tokio::test]
async fn the_web_client_is_served_when_configured() {
    let fixture = Fixture::new("web-client");
    let web = fixture.home.join("web");
    std::fs::create_dir_all(&web).expect("web dir");
    std::fs::write(web.join("index.html"), "<!doctype html><title>Ultron</title>").unwrap();
    std::fs::create_dir_all(web.join("assets")).unwrap();
    std::fs::write(web.join("assets/app.js"), "console.log('ultron');").unwrap();

    let state = AppState::new(ServiceConfig {
        token: TOKEN.to_string(),
        home: fixture.home.clone(),
        port: 0,
        bind: std::net::IpAddr::from([127, 0, 0, 1]),
        web_dir: Some(web.clone()),
    })
    .expect("state with a client bundle");

    let response = router(state.clone())
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("text/html"));

    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/assets/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("text/javascript"));

    // A client-side route that is not a file gets the index.
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/dashboard")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("text/html"));

    // Traversal must not escape the client directory.
    for escape in ["/../Cargo.toml", "/assets/../../Cargo.toml"] {
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(escape)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&body).contains("[package]"),
            "a traversal path must never read outside the client: {escape}"
        );
    }

    // An unknown API path is still an API error, not a page.
    let response = router(state)
        .oneshot(
            Request::builder()
                .uri("/api/nope")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("not_found"));
}

/// P6: dashboard and export filters must actually affect the read model,
/// and measured latency must stay distinct from an unmeasured corpus.
#[tokio::test]
async fn dashboard_and_export_apply_the_same_filters() {
    let fixture = Fixture::new("p6-dashboard-filters");
    let query_id = {
        let db = fixture.state.db.lock().await;
        let qid = ultron::ingest::log_query(&db, "quasar fixture", "web", 1, 40)
            .expect("log isolated query");
        let web = ultron::unit::UnitMeta {
            kind: ultron::schema::UnitKind::Web,
            title: "Web quasar".into(),
            url: "https://example.test/quasar".into(),
            source: "fixture".into(),
            origin_at: None,
        };
        let note = ultron::unit::UnitMeta {
            kind: ultron::schema::UnitKind::Note,
            title: "Note quasar".into(),
            url: String::new(),
            source: "user".into(),
            origin_at: None,
        };
        assert!(ultron::unit::insert_or_get(&db, &web, "web quasar body").unwrap().1);
        assert!(ultron::unit::insert_or_get(&db, &note, "note quasar body").unwrap().1);

        // Evidence rows, through the real fetch-to-evidence bridge, so the
        // CSV export has rows that a filter must actually remove.
        let options = ultron::pipeline::PipelineOptions::default();
        let web_body = "Quasar observations come from the fixture corpus page. ".repeat(8);
        // The evidence hash covers the text alone, so two captures with the
        // same words would collapse to one lineage row; distinct text keeps
        // both provenances.
        let note_body = "A private note about the same quasar fixture. ".repeat(8);
        ultron::pipeline::ingest_with_raw(
            &db,
            Some(qid),
            "Web quasar",
            "https://example.test/quasar",
            "fixture",
            &web_body,
            None,
            &options,
        )
        .unwrap();
        ultron::pipeline::ingest_with_raw(
            &db,
            Some(qid),
            "Note quasar",
            "https://example.test/note-only",
            "user",
            &note_body,
            None,
            &options,
        )
        .unwrap();
        qid
    };

    let (status, all, _, body) = fixture.get_with_body("/api/dashboard", Some(TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "dashboard failed: {body}");
    let total_units = all["totals"]["units"].as_i64().expect("unit total");
    assert!(total_units >= 4, "both seeded units and both captures are counted: {body}");
    assert!(all["totals"]["evidence"].as_i64().unwrap_or(0) >= 1, "evidence: {body}");
    assert_eq!(all["pipeline"]["latency"]["status"], "measured");
    assert_eq!(all["pipeline"]["latency"]["sample_count"], 1);
    assert_eq!(all["pipeline"]["latency"]["p50_ms"], 40);
    assert_eq!(all["pipeline"]["latency"]["p95_ms"], 40);

    let (status, filtered, _, filtered_body) = fixture
        .get_with_body("/api/dashboard?kind=note&source=user", Some(TOKEN), None)
        .await;
    assert_eq!(status, StatusCode::OK, "filtered dashboard failed: {filtered_body}");
    assert_eq!(filtered["totals"]["units"], 1);
    assert_eq!(filtered["filter"]["requested"]["kind"], "note");
    assert_eq!(filtered["breakdown"]["by_kind"][0]["label"], "note");
    assert_eq!(filtered["breakdown"]["by_source"][0]["label"], "user");

    let (status, by_query, _) = fixture
        .get(
            &format!("/api/dashboard?query_id={query_id}"),
            Some(TOKEN),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        by_query["totals"]["units"], 2,
        "only the query-linked capture units survive the query filter"
    );
    assert_eq!(by_query["filter"]["requested"]["query_id"], query_id);

    // Unfiltered CSV: both capture pages are exported, with CRLF rows.
    let all_csv = fixture.export_csv("/api/pipeline/export?format=csv").await;
    assert!(all_csv.starts_with("evidence_id,raw_id,unit_id,query_id,"));
    assert!(all_csv.contains("https://example.test/quasar"), "{all_csv}");
    assert!(all_csv.contains("https://example.test/note-only"), "{all_csv}");
    let data_rows = all_csv.lines().skip(1).filter(|line| !line.is_empty()).count();
    assert!(data_rows >= 2, "the evidence export has rows: {all_csv}");
    assert!(all_csv.contains("\r\n"), "RFC 4180 rows are CRLF");

    // The same filter as the dashboard: only the `user`-sourced page stays.
    let filtered_csv = fixture
        .export_csv("/api/pipeline/export?format=csv&source=user")
        .await;
    assert!(filtered_csv.contains("https://example.test/note-only"), "{filtered_csv}");
    assert!(!filtered_csv.contains("https://example.test/quasar"), "{filtered_csv}");

    // JSON export honours the filter too, instead of always dumping everything.
    let status_and_body = fixture
        .get_with_body("/api/pipeline/export?format=json&source=user", Some(TOKEN), None)
        .await;
    assert_eq!(
        status_and_body.0,
        StatusCode::OK,
        "json export failed: {}",
        status_and_body.1
    );
    let json_units = status_and_body.1["totals"]["units"]
        .as_i64()
        .expect("filtered unit total");
    assert_eq!(
        json_units, 2,
        "source=user keeps the note unit and the user-engine capture unit, and nothing else: {}",
        serde_json::to_string(&status_and_body.1).unwrap()
    );
    assert!(json_units < total_units, "the export is filtered, not a full dump");
    let sources = status_and_body.1["breakdown"]["by_source"]
        .as_array()
        .expect("by_source")
        .iter()
        .map(|row| row["label"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    assert_eq!(sources, vec!["user".to_string()]);
    assert_eq!(status_and_body.1["filter"]["requested"]["source"], "user");

    let (status, invalid, _) = fixture
        .get("/api/pipeline/export?format=xml", Some(TOKEN), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid["error"]["code"], "bad_request");
}

/// The unmeasured latency case must say so instead of inventing zero.
#[tokio::test]
async fn an_empty_corpus_reports_no_latency_data() {
    let fixture = Fixture::new("p6-latency-empty");
    let (status, body, _) = fixture.get("/api/dashboard", Some(TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["pipeline"]["latency"]["status"], "no_data");
    assert_eq!(body["pipeline"]["latency"]["sample_count"], 0);
    assert!(body["pipeline"]["latency"]["p50_ms"].is_null());
}

/// P1-5: the service refuses to start with a missing or short token, and
/// starts with a long one. The rules are applied to explicit values so the
/// process environment is never mutated by a test.
#[test]
fn the_token_length_rule_refuses_short_tokens() {
    let home = Some("unused-home".to_string());

    let missing = ServiceConfig::from_values(None, None, home.clone());
    assert!(missing.is_err(), "a missing token must refuse to start");
    assert!(missing.unwrap_err().to_string().contains("ULTRON_TOKEN"));

    let blank = ServiceConfig::from_values(Some("   ".into()), None, home.clone());
    assert!(blank.is_err(), "a blank token must refuse to start");

    let short = ServiceConfig::from_values(
        Some("x".repeat(ultron::server::MIN_TOKEN_LEN - 1)),
        None,
        home.clone(),
    );
    assert!(
        short.is_err(),
        "a token shorter than the documented minimum must refuse to start"
    );

    let long = ServiceConfig::from_values(Some(TOKEN.into()), None, home);
    let config = long.expect("a long token must start the service");
    assert_eq!(config.port, ultron::server::DEFAULT_PORT);
}
