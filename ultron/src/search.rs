//! Ultron's independent search engine.
//!
//! Ultron is a *self-hosted* answer engine: it does not call any LLM API,
//! does not need an API key and does not depend on an external AI agent.
//! Instead it queries several public web-search endpoints concurrently,
//! parses the raw HTML/JSON itself, and then synthesises an answer locally
//! with extractive summarisation plus a citation list.
//!
//! Sources (all key-free):
//!   * Bing web results (HTML)          — general web
//!   * Wikipedia REST/action API         — encyclopaedic answers (en)
//!   * DuckDuckGo Instant Answer API    — fact boxes
//!   * Startpage / Mojeek / Brave        — opportunistic fallbacks
//!
//! The design mirrors Perplexity: parallel fan-out, aggressive timeout
//! budgets (a slow source must never block the answer), snippet-level
//! ranking and a cited answer block.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::net::{self, USER_AGENT};

/// A single web search result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    /// Title of the page.
    pub title: String,
    /// Target URL.
    pub url: String,
    /// Short snippet / description.
    pub snippet: String,
    /// Which engine produced this result.
    pub source: String,
    /// Relevance score in 0..1.
    pub score: f32,
}

impl SearchResult {
    /// The host name of the result, for compact display.
    pub fn host(&self) -> String {
        net::host_of(&self.url)
    }
}

/// A fetched web page, reduced to plain text.
#[derive(Debug, Clone)]
pub struct PageContent {
    pub url: String,
    pub title: String,
    pub text: String,
}

/// The final answer produced by the engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Answer {
    /// The synthesised answer text.
    pub text: String,
    /// Sources that support the answer.
    pub citations: Vec<SearchResult>,
    /// Sub-queries that were issued (deep research).
    pub sub_queries: Vec<String>,
    /// Total wall-clock duration of the search.
    pub elapsed_ms: u128,
    /// Engines that answered successfully.
    pub engines_used: Vec<String>,
    /// Engines that failed.
    pub engines_failed: Vec<String>,
}

/// Options controlling a search.
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// Maximum results per query.
    pub max_results: usize,
    /// Timeout for one HTTP request.
    pub timeout: Duration,
    /// Whether to run the deep-research fan-out.
    pub deep: bool,
    /// Number of parallel sub-queries in deep mode.
    pub parallelism: usize,
    /// Number of research rounds.
    pub rounds: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            max_results: 8,
            timeout: Duration::from_secs(12),
            deep: false,
            parallelism: 3,
            rounds: 2,
        }
    }
}

/// The search engine facade.
#[derive(Clone)]
pub struct SearchEngine {
    client: reqwest::Client,
    options: SearchOptions,
}

impl SearchEngine {
    /// Create an engine with the given options.
    pub fn new(options: SearchOptions) -> Result<Self> {
        let client = net::build_client(options.timeout.as_secs().max(3))?;
        Ok(Self { client, options })
    }

    /// Replace the options (used when the user changes settings).
    pub fn set_options(&mut self, options: SearchOptions) {
        self.options = options;
    }

    /// The current options.
    pub fn options(&self) -> SearchOptions {
        self.options.clone()
    }

    /// Run a complete search and synthesise an answer.
    pub async fn search(&self, query: &str) -> Result<Answer> {
        let started = Instant::now();
        let mut engines_used = Vec::new();
        let mut engines_failed = Vec::new();

        // --- Round 0: the user's own query -----------------------------------
        // The primary engines run concurrently with `tokio::join!`: they each
        // take `&self`, so the immutable borrows compose fine. This turns a
        // ~3-4s serial chain into roughly the latency of the slowest engine.
        let mut all_results: Vec<SearchResult> = Vec::new();
        let mut sub_queries = vec![query.to_string()];

        let (bing_res, wiki_res, ddg_res, mojeek_res) = tokio::join!(
            self.bing(query),
            self.wikipedia(query),
            self.duckduckgo_instant(query),
            self.mojeek(query),
        );

        match bing_res {
            Ok(mut res) => {
                engines_used.push("bing".into());
                all_results.append(&mut res);
            }
            Err(e) => engines_failed.push(format!("bing: {e}")),
        }

        // Wikipedia is extremely fast and gives an authoritative lead.
        match wiki_res {
            Ok(w) => {
                engines_used.push("wikipedia".into());
                all_results.extend(w);
            }
            Err(_) => engines_failed.push("wikipedia".into()),
        }

        // DuckDuckGo instant answers (fact boxes).
        match ddg_res {
            Ok(mut r) => {
                engines_used.push("duckduckgo".into());
                all_results.append(&mut r);
            }
            Err(e) => engines_failed.push(format!("duckduckgo: {e}")),
        }

        // Mojeek is an opportunistic secondary index: use it only when Bing
        // returned too little (same policy as `run_query`).
        if all_results.len() < self.options.max_results {
            if let Ok(mut r) = mojeek_res {
                all_results.append(&mut r);
            }
        }

        // --- Deep research: fan out into derived queries ---------------------
        if self.options.deep {
            let derived = derive_queries(query, &all_results);
            let mut round_results = Vec::new();
            for chunk in derived.chunks(self.options.parallelism.max(1)) {
                let mut handles = Vec::new();
                for q in chunk {
                    let engine = self.clone();
                    let q = q.clone();
                    handles.push(tokio::spawn(async move { engine.run_query(&q).await }));
                }
                for handle in handles {
                    if let Ok(Ok(mut r)) = handle.await {
                        round_results.append(&mut r);
                    }
                }
            }
            for q in &derived {
                if !sub_queries.contains(q) {
                    sub_queries.push(q.clone());
                }
            }
            all_results.extend(round_results);
            if self.options.rounds > 1 {
                // Second round: follow-up queries built from what we learned.
                let follow_up = derive_follow_ups(query, &all_results);
                let mut extra = Vec::new();
                for chunk in follow_up.chunks(self.options.parallelism.max(1)) {
                    let mut handles = Vec::new();
                    for q in chunk {
                        let engine = self.clone();
                        let q = q.clone();
                        handles.push(tokio::spawn(async move { engine.run_query(&q).await }));
                    }
                    for handle in handles {
                        if let Ok(Ok(mut r)) = handle.await {
                            extra.append(&mut r);
                        }
                    }
                }
                for q in &follow_up {
                    if !sub_queries.contains(q) {
                        sub_queries.push(q.clone());
                    }
                }
                all_results.extend(extra);
            }
        }

        // --- Rank, dedupe, cut ----------------------------------------------
        let ranked = rank_results(&all_results, query, self.options.max_results);

        // --- Fetch the most promising pages for richer context --------------
        // The up-to-4 top pages are downloaded concurrently with
        // `tokio::join!` so one slow site can no longer serialise the round.
        let urls: Vec<String> = ranked.iter().take(4).map(|r| r.url.clone()).collect();
        let u0 = urls.first().cloned();
        let u1 = urls.get(1).cloned();
        let u2 = urls.get(2).cloned();
        let u3 = urls.get(3).cloned();
        let (p0, p1, p2, p3) = tokio::join!(
            async {
                match u0 {
                    Some(u) => self.fetch_page(&u).await,
                    None => Err(anyhow::anyhow!("no_page")),
                }
            },
            async {
                match u1 {
                    Some(u) => self.fetch_page(&u).await,
                    None => Err(anyhow::anyhow!("no_page")),
                }
            },
            async {
                match u2 {
                    Some(u) => self.fetch_page(&u).await,
                    None => Err(anyhow::anyhow!("no_page")),
                }
            },
            async {
                match u3 {
                    Some(u) => self.fetch_page(&u).await,
                    None => Err(anyhow::anyhow!("no_page")),
                }
            },
        );
        // Only successfully fetched pages, in their original ranking order.
        let pages: Vec<PageContent> = [p0, p1, p2, p3]
            .into_iter()
            .filter_map(|p| p.ok())
            .collect();

        let text = synthesize(query, &ranked, &pages);

        Ok(Answer {
            text,
            citations: ranked,
            sub_queries,
            elapsed_ms: started.elapsed().as_millis(),
            engines_used,
            engines_failed,
        })
    }

    /// Query a single engine set for one query string.
    async fn run_query(&self, query: &str) -> Result<Vec<SearchResult>> {
        let mut out = Vec::new();

        // Bing is the workhorse.
        if let Ok(mut r) = self.bing(query).await {
            out.append(&mut r);
        }
        // Opportunistic secondary engines (best effort, never fatal).
        if out.len() < self.options.max_results {
            if let Ok(mut r) = self.mojeek(query).await {
                out.append(&mut r);
            }
        }
        Ok(out)
    }

    /// Parse Bing's HTML result page.
    async fn bing(&self, query: &str) -> Result<Vec<SearchResult>> {
        let url = format!(
            "https://www.bing.com/search?q={}&count={}&setlang=en&mkt=en-US",
            net::encode(query),
            self.options.max_results.clamp(5, 20),
        );
        let resp = self
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await?
            .error_for_status()?;
        let html = resp.text().await?;
        Ok(parse_bing(&html, self.options.max_results))
    }

    /// Parse Mojeek's HTML result page (a smaller, captcha-free index).
    async fn mojeek(&self, query: &str) -> Result<Vec<SearchResult>> {
        let url = format!("https://www.mojeek.com/search?q={}", net::encode(query));
        let resp = self
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await?;
        let html = resp.text().await?;
        Ok(parse_mojeek(&html, self.options.max_results))
    }

    /// Query the English Wikipedia action API.
    async fn wikipedia(&self, query: &str) -> Result<Vec<SearchResult>> {
        let lang = "en";
        // Use the plain search list (cheap) first so we can pick the article
        // whose title actually matches the query, then fetch its extract.
        let list_url = format!(
            "https://{lang}.wikipedia.org/w/api.php?action=query&format=json&list=search\
             &srsearch={}&srlimit={}",
            net::encode(query),
            self.options.max_results.clamp(1, 10) * 2
        );
        let resp = self
            .client
            .get(&list_url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .await?
            .error_for_status()?;
        let json: serde_json::Value = resp.json().await?;

        // Rank the article titles by how well they match the query.
        let mut candidates: Vec<(f32, String)> = Vec::new();
        if let Some(items) = json
            .get("query")
            .and_then(|q| q.get("search"))
            .and_then(|s| s.as_array())
        {
            for item in items {
                let title = item.get("title").and_then(|t| t.as_str()).unwrap_or_default();
                if title.is_empty() {
                    continue;
                }
                let score = title_match_score(title, query);
                if score > 0.0 {
                    candidates.push((score, title.to_string()));
                }
            }
        }
        candidates.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        candidates.truncate(self.options.max_results.min(3).max(1));

        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        // Fetch the extracts of the best-matching articles.
        let titles = candidates
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join("|");
        let url = format!(
            "https://{lang}.wikipedia.org/w/api.php?action=query&format=json&prop=extracts\
             &exintro&explaintext&redirects=1&titles={}&exsentences=3",
            net::encode(&titles)
        );
        let resp = self
            .client
            .get(&url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .await?
            .error_for_status()?;
        let json: serde_json::Value = resp.json().await?;
        let pages = json.get("query").and_then(|q| q.get("pages")).and_then(|p| p.as_object());
        let mut out = Vec::new();
        if let Some(pages) = pages {
            for page in pages.values() {
                let title = page.get("title").and_then(|t| t.as_str()).unwrap_or_default();
                let extract = page
                    .get("extract")
                    .and_then(|e| e.as_str())
                    .unwrap_or_default();
                if title.is_empty() || extract.is_empty() {
                    continue;
                }
                let score = title_match_score(title, query);
                out.push(SearchResult {
                    title: title.to_string(),
                    url: format!("https://{lang}.wikipedia.org/wiki/{}", net::encode(title)),
                    snippet: net::squash_ws(extract).chars().take(420).collect(),
                    source: "wikipedia".into(),
                    score: 0.6 + 0.3 * score,
                });
            }
        }
        Ok(out)
    }

    /// DuckDuckGo instant answer API (abstract / related topics).
    async fn duckduckgo_instant(&self, query: &str) -> Result<Vec<SearchResult>> {
        let url = format!(
            "https://api.duckduckgo.com/?q={}&format=json&no_html=1&no_redirect=1&skip_disambig=1",
            net::encode(query)
        );
        let resp = self.client.get(&url).send().await?.error_for_status()?;
        let json: serde_json::Value = resp.json().await?;
        let mut out = Vec::new();

        if let Some(text) = json.get("AbstractText").and_then(|v| v.as_str()) {
            if !text.trim().is_empty() {
                let source = json
                    .get("AbstractSource")
                    .and_then(|v| v.as_str())
                    .unwrap_or("DuckDuckGo");
                let url = json
                    .get("AbstractURL")
                    .and_then(|v| v.as_str())
                    .unwrap_or("https://duckduckgo.com");
                out.push(SearchResult {
                    title: format!("{source} — instant answer"),
                    url: url.to_string(),
                    snippet: net::squash_ws(text).chars().take(420).collect(),
                    source: "duckduckgo".into(),
                    score: 0.85,
                });
            }
        }

        if let Some(topics) = json.get("RelatedTopics").and_then(|v| v.as_array()) {
            for topic in topics.iter().take(6) {
                let text = topic.get("Text").and_then(|v| v.as_str()).unwrap_or_default();
                let url = topic.get("FirstURL").and_then(|v| v.as_str()).unwrap_or_default();
                if text.trim().is_empty() {
                    continue;
                }
                out.push(SearchResult {
                    title: text.chars().take(80).collect(),
                    url: url.to_string(),
                    snippet: net::squash_ws(text).chars().take(300).collect(),
                    source: "duckduckgo".into(),
                    score: 0.6,
                });
            }
        }
        Ok(out)
    }

    /// Download a page and reduce it to readable plain text.
    ///
    /// The download is hard-capped at 2 MB and uses a shorter (8s) timeout
    /// than the general client, so a huge or slow page can never stall the
    /// answer.
    pub async fn fetch_page(&self, url: &str) -> Result<PageContent> {
        const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
        const PAGE_TIMEOUT: Duration = Duration::from_secs(8);

        let resp = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .timeout(PAGE_TIMEOUT)
            .send()
            .await?
            .error_for_status()?;
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if content_type.contains("application/pdf") {
            // Ultron does not ship a PDF parser; fall back to the snippet.
            return Err(anyhow::anyhow!("pdf_not_supported"));
        }
        // Reject oversized pages before buffering them entirely.
        if let Some(len) = resp.content_length() {
            if len as usize > MAX_PAGE_BYTES {
                return Err(anyhow::anyhow!("page_too_large"));
            }
        }
        let bytes = resp.bytes().await?;
        if bytes.len() > MAX_PAGE_BYTES {
            return Err(anyhow::anyhow!("page_too_large"));
        }
        let (text, _, _) = encoding_rs::UTF_8.decode(&bytes);
        let title = extract_title(&text);
        let cleaned = net::clean_text(&text);
        Ok(PageContent {
            url: url.to_string(),
            title,
            text: cleaned,
        })
    }
}

/// Extract the text inside the `<h2>` heading of a result block.
pub fn extract_h2_text(block: &str) -> String {
    let Some(h) = block.find("<h2") else {
        return String::new();
    };
    let Some(gt) = block[h..].find('>') else {
        return String::new();
    };
    let body = &block[h + gt + 1..];
    match body.find("</h2>") {
        Some(e) => net::clean_text(&body[..e]),
        None => String::new(),
    }
}

/// Extract the `href` of the `<h2>` anchor of a result block.
pub fn extract_h2_href(block: &str) -> Option<String> {
    let h = block.find("<h2")?;
    let after = &block[h..];
    let marker = after.find("href=\"")?;
    let start = h + marker + 6;
    let end = block[start..].find('"')? + start;
    Some(block[start..end].to_string())
}

/// Extract the `<title>` of an HTML document.
pub fn extract_title(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if let Some(start) = lower.find("<title") {
        if let Some(gt) = html[start..].find('>') {
            let body_start = start + gt + 1;
            if let Some(end) = html[body_start..].to_ascii_lowercase().find("</title>") {
                return net::clean_text(&html[body_start..body_start + end]);
            }
        }
    }
    String::new()
}

/// Decode a Bing redirect URL (`/ck/a?...&u=a1<base64>`) into the real URL.
pub fn decode_bing_redirect(href: &str) -> Option<String> {
    if !href.contains("/ck/a") {
        return Some(href.to_string());
    }
    let idx = href.find("u=a1")?;
    let encoded = &href[idx + 4..];
    let end = encoded
        .find(|c: char| c == '&')
        .unwrap_or(encoded.len());
    let mut b64 = encoded[..end].to_string();
    b64 = b64.replace('-', "+").replace('_', "/");
    while b64.len() % 4 != 0 {
        b64.push('=');
    }
    let bytes = base64::decode(b64.as_bytes()).ok()?;
    String::from_utf8(bytes).ok()
}

/// Minimal base64 decoder (avoids pulling in another dependency).
mod base64 {
    /// Decode standard base64 with padding.
    pub fn decode(input: &[u8]) -> Result<Vec<u8>, ()> {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut lookup = [255u8; 256];
        for (i, c) in TABLE.iter().enumerate() {
            lookup[*c as usize] = i as u8;
        }
        let mut out = Vec::new();
        let mut acc: u32 = 0;
        let mut bits = 0u32;
        for &b in input {
            if b == b'=' || b == b'\n' || b == b'\r' {
                continue;
            }
            let v = lookup[b as usize];
            if v == 255 {
                return Err(());
            }
            acc = (acc << 6) | v as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        Ok(out)
    }
}

/// Parse Bing's SERP into structured results.
pub fn parse_bing(html: &str, max: usize) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel) = html[cursor..].find("<li class=\"b_algo\"") {
        let start = cursor + rel;
        let block_end = html[start..]
            .find("</li>")
            .map(|p| start + p)
            .unwrap_or(html.len());
        let block = &html[start..block_end];
        cursor = block_end;

        let title = extract_h2_text(block);
        let href = extract_h2_href(block)
            .map(|s| s.replace("&amp;", "&"))
            .and_then(|s| decode_bing_redirect(&s))
            .unwrap_or_default();

        let snippet = block
            .find("<p class=\"b_lineclamp")
            .and_then(|p| {
                let s = block[p..].find('>').map(|gt| p + gt + 1)?;
                block[s..].find("</p>").map(|e| &block[s..s + e])
            })
            .map(net::clean_text)
            .unwrap_or_default();

        if title.is_empty() || href.is_empty() {
            continue;
        }
        out.push(SearchResult {
            title,
            url: href,
            snippet,
            source: "bing".into(),
            score: 0.7,
        });
        if out.len() >= max {
            break;
        }
    }
    out
}

/// Parse Mojeek's SERP into structured results.
pub fn parse_mojeek(html: &str, max: usize) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = html[cursor..].find("class=\"title\"><a href=\"") {
        let start = cursor + rel;
        let href_start = start + "class=\"title\"><a href=\"".len();
        let href_end = html[href_start..].find('"').map(|e| href_start + e);
        let Some(href_end) = href_end else { break };
        let href = html[href_start..href_end].to_string();
        let after = &html[href_end..];
        let title = after
            .find('>')
            .and_then(|gt| {
                let b = &after[gt + 1..];
                b.find("</a>").map(|e| &b[..e])
            })
            .map(net::clean_text)
            .unwrap_or_default();
        let snippet = after
            .find("class=\"s\">")
            .and_then(|p| {
                let s = p + "class=\"s\">".len();
                let base = href_end + s;
                html[base..].find("</p>").map(|e| &html[base..base + e])
            })
            .map(net::clean_text)
            .unwrap_or_default();
        cursor = href_end;
        if title.is_empty() || href.is_empty() {
            continue;
        }
        out.push(SearchResult {
            title,
            url: href,
            snippet,
            source: "mojeek".into(),
            score: 0.55,
        });
        if out.len() >= max {
            break;
        }
    }
    out
}

/// How well an article title matches a free-text query (0.0 – 1.0).
///
/// Only the *significant* words of the query count, so "compare Rust and C++"
/// is judged on "Rust" and "C++" rather than on the stop-words.
pub fn title_match_score(title: &str, query: &str) -> f32 {
    let stemmer = rust_stemmers::Stemmer::create(rust_stemmers::Algorithm::English);
    let title_stems: Vec<String> = title
        .split_whitespace()
        .map(|w| stemmer.stem(&w.to_lowercase()).to_string())
        .collect();
    let title_lower = title.to_lowercase();

    let terms: Vec<String> = query
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '+'))
        .filter(|w| w.len() > 2 && !STOP_WORDS.contains(&w.to_lowercase().as_str()))
        .map(|w| stemmer.stem(&w.to_lowercase()).to_string())
        .collect();
    if terms.is_empty() {
        return 0.0;
    }
    let mut hits = 0.0;
    for term in &terms {
        if title_stems.iter().any(|t| t == term) {
            hits += 1.0;
        } else if title_lower.contains(term) {
            hits += 0.6;
        }
    }
    (hits / terms.len() as f32).min(1.0)
}

/// English stop words ignored during matching.
const STOP_WORDS: [&str; 24] = [
    "the", "a", "an", "and", "or", "of", "to", "in", "on", "for", "with", "is", "are", "was",
    "were", "be", "been", "have", "has", "had", "do", "does", "did", "how",
];

/// Score and deduplicate results against the query.
pub fn rank_results(results: &[SearchResult], query: &str, max: usize) -> Vec<SearchResult> {
    let stemmer = rust_stemmers::Stemmer::create(rust_stemmers::Algorithm::English);
    let query_terms: Vec<String> = query
        .split_whitespace()
        .map(|w| stemmer.stem(&w.to_lowercase()).to_string())
        .filter(|w| w.len() > 1)
        .collect();

    let mut seen = HashMap::new();
    let mut scored: Vec<SearchResult> = Vec::new();

    for mut result in results.to_vec() {
        let key = normalize_url(&result.url);
        if seen.contains_key(&key) {
            continue;
        }
        seen.insert(key, ());
        // Drop obviously unsafe / off-topic results before they reach the UI.
        if is_blocked(&result.title, &result.snippet, &result.url) {
            continue;
        }

        let title_terms: Vec<String> = result
            .title
            .split_whitespace()
            .map(|w| stemmer.stem(&w.to_lowercase()).to_string())
            .collect();
        let snippet_lower = result.snippet.to_lowercase();
        let title_lower = result.title.to_lowercase();

        let mut hits = 0.0;
        for term in &query_terms {
            if title_terms.iter().any(|t| t == term) {
                hits += 2.0;
            }
            if title_lower.contains(&term.to_string().trim_end_matches('s')) {
                hits += 0.5;
            }
            if snippet_lower.contains(&term.to_string().trim_end_matches('s')) {
                hits += 1.0;
            }
        }
        let coverage = if query_terms.is_empty() {
            0.0
        } else {
            hits / (query_terms.len() as f32 * 3.0)
        };
        // Length prior: substantive snippets are more useful.
        let length_bonus = (result.snippet.chars().count() as f32 / 300.0).min(1.0) * 0.2;
        result.score = (coverage + length_bonus).clamp(0.0, 1.0) * result.score.max(0.5);
        scored.push(result);
    }

    scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(max);
    scored
}

/// Normalise a URL for deduplication.
/// Blocked hosts and keywords — used to keep adult/unsafe material and
/// obvious junk out of the answer.
const BLOCKED_HOSTS: [&str; 6] = [
    "xxx",
    "porn",
    "sex",
    "nsfw",
    "hentai",
    "webcam",
];

const BLOCKED_KEYWORDS: [&str; 14] = [
    "porn",
    "xxx",
    "hentai",
    "sex video",
    "nude",
    "naked",
    "cam girl",
    "onlyfans",
    "escort",
    "strip club",
    "hookup",
    "nsfw",
    "explicit video",
    "japanese massage",
];

/// Decide whether a search result should be discarded.
pub fn is_blocked(title: &str, snippet: &str, url: &str) -> bool {
    let host = url.to_lowercase();
    if BLOCKED_HOSTS.iter().any(|h| host.contains(h)) {
        return true;
    }
    let text = format!("{title} {snippet}").to_lowercase();
    BLOCKED_KEYWORDS.iter().any(|k| text.contains(k))
}

/// Normalise a URL for deduplication.
pub fn normalize_url(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let without_www = without_scheme.strip_prefix("www.").unwrap_or(without_scheme);
    let no_fragment = without_www.split('#').next().unwrap_or(without_www);
    let no_query = no_fragment.split('?').next().unwrap_or(no_fragment);
    let trimmed = no_query.trim_end_matches('/');
    trimmed.to_lowercase()
}

/// Derive additional search queries from the original question and results.
pub fn derive_queries(query: &str, results: &[SearchResult]) -> Vec<String> {
    let mut derived = Vec::new();
    let question_words = [
        "define", "what is", "how to", "compare", "vs", "benefits", "tutorial", "guide",
    ];

    for word in question_words {
        if query.to_lowercase().contains(word) {
            // Strip the question marker to get the bare topic.
            let topic = query
                .to_lowercase()
                .replace(word, "")
                .trim()
                .to_string();
            if topic.len() > 2 {
                derived.push(topic);
            }
        }
    }

    // Use the titles of high-scoring results to explore related facets — but
    // only those that are actually about the query, otherwise the fan-out
    // drifts into unrelated territory.
    for result in results.iter().take(8) {
        if title_match_score(&result.title, query) < 0.5 {
            continue;
        }
        let words: Vec<&str> = result.title.split_whitespace().take(5).collect();
        let phrase = words.join(" ");
        if phrase.len() > 8 && !derived.contains(&phrase) {
            derived.push(phrase);
        }
    }

    derived.retain(|q| !q.is_empty() && q != query);
    derived.truncate(6);
    derived
}

/// Build follow-up queries from what the first round revealed.
pub fn derive_follow_ups(query: &str, results: &[SearchResult]) -> Vec<String> {
    let mut out = Vec::new();
    for result in results.iter().skip(4).take(8) {
        let host = result.host();
        if host.contains("wikipedia") {
            continue;
        }
        // Only follow up on sources that are genuinely about the query.
        if title_match_score(&result.title, query) < 0.45 {
            continue;
        }
        let title = result.title.trim();
        if title.len() > 12 && !out.contains(&title.to_string()) {
            out.push(title.to_string());
        }
    }
    if out.is_empty() && !query.is_empty() {
        out.push(format!("{query} real world application constraints"));
    }
    out.truncate(4);
    out
}

/// Produce a local, extractive answer from the gathered evidence.
pub fn synthesize(query: &str, results: &[SearchResult], pages: &[PageContent]) -> String {
    let mut parts: Vec<String> = Vec::new();

    // 1) Lead with the strongest snippet/encyclopaedic extract.
    let lead = results
        .iter()
        .find(|r| r.source == "wikipedia" && r.snippet.len() > 80)
        .or_else(|| results.iter().find(|r| r.snippet.len() > 80));
    if let Some(lead) = lead {
        let mut text = format!("**{}** — {}", lead.title, lead.snippet);
        if !text.ends_with('.') {
            text.push('.');
        }
        parts.push(text);
    }

    // 2) Add supporting points from the fetched pages.
    let mut supporting = Vec::new();
    for page in pages {
        let sentences = split_sentences(&page.text);
        for sentence in sentences {
            let score = relevance(&sentence, query);
            if score > 0.34 {
                supporting.push((score, sentence));
            }
        }
    }
    supporting.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    for (_, sentence) in supporting.iter().take(5) {
        if !parts.iter().any(|p| p.contains(sentence)) {
            parts.push(format!("- {sentence}"));
        }
    }

    // 3) Bullet list of the most relevant links with their snippets.
    let mut bullets = Vec::new();
    for result in results.iter().take(5) {
        if result.snippet.is_empty() {
            continue;
        }
        bullets.push(format!(
            "• [{}]({}) — {}",
            result.title,
            result.url,
            truncate(&result.snippet, 180)
        ));
    }

    let mut answer = String::new();
    answer.push_str(&format!("**Answer for:** {query}\n\n"));
    if parts.is_empty() {
        answer.push_str(
            "I could not gather enough evidence to synthesise an answer. Here are the closest sources:\n\n",
        );
    } else {
        answer.push_str(&parts.join("\n\n"));
        answer.push('\n');
    }
    if !bullets.is_empty() {
        answer.push_str("\n**Sources:**\n");
        answer.push_str(&bullets.join("\n"));
    }
    answer
}

/// Score how relevant a sentence is to the query.
pub fn relevance(sentence: &str, query: &str) -> f32 {
    let lower = sentence.to_lowercase();
    let terms: Vec<&str> = query
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '+'))
        .filter(|w| w.len() > 2)
        .filter(|w| !STOP_WORDS.contains(&w.to_lowercase().as_str()))
        .collect();
    if terms.is_empty() {
        return 0.0;
    }
    let hits = terms.iter().filter(|t| lower.contains(*t)).count();
    let base = hits as f32 / terms.len() as f32;
    // Penalise very short or very long sentences.
    let len = sentence.chars().count() as f32;
    let length_factor = if len < 40.0 {
        0.5
    } else if len > 320.0 {
        0.7
    } else {
        1.0
    };
    base * length_factor
}

/// Split a block of text into sentences.
pub fn split_sentences(text: &str) -> Vec<String> {
    text.split(|c| c == '.' || c == '!' || c == '?' || c == '\n')
        .map(|s| s.trim())
        .filter(|s| s.chars().count() > 10 && s.chars().count() < 320)
        .filter(|s| !s.contains('<') && !s.contains('>') && !s.contains('\\'))
        .map(|s| {
            if s.ends_with('.') {
                s.to_string()
            } else {
                format!("{s}.")
            }
        })
        .collect()
}

/// Truncate a string to `max` characters on a word boundary.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    match cut.rfind(' ') {
        Some(pos) => format!("{}…", &cut[..pos]),
        None => format!("{cut}…"),
    }
}

/// A timestamped entry in the research log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResearchLogEntry {
    /// Unix timestamp of the event.
    pub at: i64,
    pub query: String,
    pub engine: String,
    pub results: usize,
    pub duration_ms: u128,
}

/// Simple ring buffer of search activity, shown in the UI.
#[derive(Debug, Default)]
pub struct SearchLog {
    entries: Vec<ResearchLogEntry>,
}

impl SearchLog {
    /// Record a search.
    pub fn push(&mut self, query: &str, engine: &str, results: usize, duration_ms: u128) {
        self.entries.push(ResearchLogEntry {
            at: Utc::now().timestamp(),
            query: query.to_string(),
            engine: engine.to_string(),
            results,
            duration_ms,
        });
        if self.entries.len() > 200 {
            self.entries.remove(0);
        }
    }

    /// All entries, newest last.
    pub fn entries(&self) -> &[ResearchLogEntry] {
        &self.entries
    }

    /// Number of recorded searches.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the log is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
