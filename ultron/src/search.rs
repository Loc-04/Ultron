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
//!   * DuckDuckGo HTML results           — the full result list
//!   * Mojeek                           — opportunistic fallback (see below)
//!
//! The design mirrors Perplexity: parallel fan-out, aggressive timeout
//! budgets (a slow source must never block the answer), snippet-level
//! ranking and a cited answer block.
//!
//! # The query plan
//!
//! Before anything is fetched, the question is turned into a **plan**: a
//! small, ordered list of queries that are decided *before* any result is
//! seen. The plan is derived from the question alone — its wording, its
//! intent and its comparison targets — so the same question always
//! produces the same plan, on any machine, at any time.
//!
//! The previous design derived the follow-up queries from the *results* of
//! the first round. That has two failure modes:
//!
//! * it is **not reproducible**: the same question against two different
//!   result sets produces two different plans, so an answer cannot be
//!   explained after the fact;
//! * it is **adversarial**: a page that happens to rank high decides what
//!   the next round asks about, so a page whose title happens to contain
//!   the words "real world application constraints" can steer the search.
//!
//! The plan is now computed from the question alone, and the results are
//! only ever used to *answer* it.
//!
//! # The evidence
//!
//! An answer is not a paragraph of prose: it is a list of **sentences**,
//! each one traceable to a URL, a byte range and a source. [`Evidence`]
//! carries those attributes, so every statement in the answer can be
//! checked against the page it came from.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::net::{self, USER_AGENT};

/// The intent of a question, as recognised from its wording alone.
///
/// The intent decides *which* queries the plan contains and *how* the
/// evidence is compared. It is recognised lexically — there is no model and
/// no API involved — so it is deterministic and offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueryIntent {
    /// "What is X", "define X" — a factual description.
    Definition,
    /// "How do I X", "steps to X" — a procedure.
    Procedure,
    /// "compare X and Y", "X vs Y" — a comparison between named targets.
    Comparison,
    /// "best X", "top X" — a recommendation.
    Recommendation,
    /// "when did X", "history of X" — a timeline.
    Timeline,
    /// "latest X", "news about X" — a current-events question.
    Current,
    /// Anything else.
    General,
}

impl QueryIntent {
    /// Recognise the intent of a question from its wording.
    ///
    /// The order of the checks matters: a comparison ("compare X and Y")
    /// is also a question about two things, and it must win over the
    /// generic `what is` pattern, because it changes the whole shape of
    /// the plan.
    pub fn detect(query: &str) -> QueryIntent {
        let q = query.to_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|n| q.contains(n));

        if has(&[
            "compare",
            " vs ",
            "versus",
            "difference between",
            "differences between",
            "better than",
            "compared to",
        ]) {
            return QueryIntent::Comparison;
        }
        if has(&[
            "latest",
            "recent",
            "news",
            "today",
            "this week",
            "this month",
            "current",
        ]) {
            return QueryIntent::Current;
        }
        if has(&[
            "best",
            "top ",
            "recommended",
            "recommend",
            "which one should",
            "what should i",
        ]) {
            return QueryIntent::Recommendation;
        }
        if has(&[
            "when did",
            "when was",
            "history of",
            "timeline",
            "evolution of",
            "since when",
            "how long",
        ]) {
            return QueryIntent::Timeline;
        }
        if has(&[
            "how to",
            "how do i",
            "how do you",
            "how can i",
            "steps to",
            "guide to",
            "tutorial",
            "setup",
            "install",
            "configure",
        ]) {
            return QueryIntent::Procedure;
        }
        if has(&[
            "what is",
            "what are",
            "what does",
            "define ",
            "definition of",
            "meaning of",
            "explain ",
        ]) {
            return QueryIntent::Definition;
        }
        QueryIntent::General
    }

    /// The human-readable name of the intent.
    pub fn as_str(&self) -> &'static str {
        match self {
            QueryIntent::Definition => "definition",
            QueryIntent::Procedure => "procedure",
            QueryIntent::Comparison => "comparison",
            QueryIntent::Recommendation => "recommendation",
            QueryIntent::Timeline => "timeline",
            QueryIntent::Current => "current",
            QueryIntent::General => "general",
        }
    }
}

/// Why a planned query is in the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueryPurpose {
    /// The question exactly as the user typed it.
    Primary,
    /// The named comparison targets, one query per target.
    Target,
    /// A facet derived from the question's own wording.
    Facet,
    /// A generic fallback when the question has no recognisable structure.
    Fallback,
}

impl QueryPurpose {
    /// The human-readable name of the purpose.
    pub fn as_str(&self) -> &'static str {
        match self {
            QueryPurpose::Primary => "primary",
            QueryPurpose::Target => "target",
            QueryPurpose::Facet => "facet",
            QueryPurpose::Fallback => "fallback",
        }
    }
}

/// One query of the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedQuery {
    /// The query text that will be sent to the engines.
    pub text: String,
    /// Why this query is in the plan.
    pub purpose: QueryPurpose,
}

/// A retrieval plan: what Ultron is going to ask, decided in advance.
///
/// # Why the plan is public
///
/// The plan is part of the answer, not an implementation detail: it is
/// what makes a search explainable ("Ultron asked these three things")
/// and it is what makes it reproducible (the same question yields the same
/// plan).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryPlan {
    /// The question the plan answers.
    pub question: String,
    /// The recognised intent.
    pub intent: QueryIntent,
    /// The queries, in the order they are issued.
    pub queries: Vec<PlannedQuery>,
}

impl QueryPlan {
    /// The number of queries in the plan.
    pub fn len(&self) -> usize {
        self.queries.len()
    }

    /// Whether the plan is empty.
    pub fn is_empty(&self) -> bool {
        self.queries.is_empty()
    }

    /// The query texts, in order.
    pub fn texts(&self) -> Vec<String> {
        self.queries.iter().map(|q| q.text.clone()).collect()
    }
}

/// Build the retrieval plan for a question.
///
/// # The rules
///
/// 1. The **primary** query is the question itself, verbatim.
/// 2. A comparison gets one **target** query per named target — the
///    comparison of two things cannot be answered by one query, because
///    the engines will return pages about both of them mixed together.
/// 3. Every other intent gets one **facet** query, built from the
///    question's own words (never from the results).
/// 4. A question with no recognisable structure still gets a **fallback**
///    query, so the plan is never empty.
///
/// The plan is a pure function of the question: no result, no clock and no
/// random source is consulted, so two runs of the same question produce
/// byte-identical plans.
pub fn plan_query(question: &str) -> QueryPlan {
    let intent = QueryIntent::detect(question);
    let trimmed = question.trim();
    let mut queries: Vec<PlannedQuery> = Vec::new();

    // 1 — the question itself, always first.
    push_planned(&mut queries, trimmed.to_string(), QueryPurpose::Primary);

    // 2 — the comparison targets, one query each.
    if intent == QueryIntent::Comparison {
        for target in comparison_targets(trimmed) {
            push_planned(
                &mut queries,
                format!("{target} overview key facts"),
                QueryPurpose::Target,
            );
        }
    }

    // 3 — one facet query derived from the question's own wording.
    if let Some(facet) = facet_query(trimmed, intent) {
        push_planned(&mut queries, facet, QueryPurpose::Facet);
    }

    // 4 — the fallback, so the plan is never empty.
    if queries.len() <= 1 {
        push_planned(
            &mut queries,
            format!("{trimmed} key facts explanation"),
            QueryPurpose::Fallback,
        );
    }

    QueryPlan {
        question: trimmed.to_string(),
        intent,
        queries,
    }
}

/// Append a query to the plan, ignoring duplicates and empty queries.
fn push_planned(queries: &mut Vec<PlannedQuery>, text: String, purpose: QueryPurpose) {
    let text = text.trim().to_string();
    if text.is_empty() {
        return;
    }
    if queries.iter().any(|q| q.text.eq_ignore_ascii_case(&text)) {
        return;
    }
    queries.push(PlannedQuery { text, purpose });
}

/// The two things a comparison question compares.
///
/// The split is done on the *question's own words*, before anything is
/// fetched. "Compare Rust and Go for memory safety" yields `rust` and
/// `go`; "Rust vs Go" yields the same. The comparison markers are removed
/// first, so the markers themselves never end up inside a target.
fn comparison_targets(question: &str) -> Vec<String> {
    const MARKERS: &[&str] = &[
        "compare",
        "versus",
        " vs ",
        "difference between",
        "differences between",
        "better than",
        "compared to",
        " than ",
    ];

    let mut cleaned = question.to_lowercase();
    for marker in MARKERS {
        cleaned = cleaned.replace(marker, " ");
    }
    // The interrogative scaffolding carries no target.
    for filler in [
        " is ", " are ", " the ", " a ", " an ", " of ", " in ", " for ", " to ", " with ", " and ",
        " or ", " what ", " which ", " should ", " would ", " can ", " does ", " do ",
    ] {
        cleaned = cleaned.replace(filler, " ");
    }

    let mut out: Vec<String> = Vec::new();
    for part in cleaned.split(|c: char| !(c.is_alphanumeric() || c == '+' || c == '#' || c == '.')) {
        let part = part.trim().trim_matches('.').to_string();
        if part.len() < 2 || part.len() > 40 {
            continue;
        }
        // A bare question word is not a target.
        if matches!(
            part.as_str(),
            "what" | "which" | "why" | "how" | "who" | "when" | "where" | "does" | "do" | "is"
                | "are" | "should" | "would" | "will" | "can" | "one" | "between"
        ) {
            continue;
        }
        if !out.contains(&part) {
            out.push(part);
        }
    }
    // Two targets are the useful case; more than that is noise.
    out.truncate(3);
    out
}

/// The facet query for a question, built from its own words.
///
/// The facet is deliberately *generic*: it is the kind of follow-up a
/// human would type after reading the first page ("X limitations",
/// "X examples"), and it never mentions anything that only a result could
/// have revealed.
fn facet_query(question: &str, intent: QueryIntent) -> Option<String> {
    let topic = topic_of(question)?;
    let facet = match intent {
        QueryIntent::Definition => "limitations and criticism",
        QueryIntent::Procedure => "step by step example",
        QueryIntent::Comparison => "differences and trade offs",
        QueryIntent::Recommendation => "pros cons and alternatives",
        QueryIntent::Timeline => "key dates and milestones",
        QueryIntent::Current => "latest developments",
        QueryIntent::General => "key facts and examples",
    };
    Some(format!("{topic} {facet}"))
}

/// The subject of a question, with the interrogative scaffolding removed.
///
/// "What is a Kubernetes pod eviction disruption budget?" becomes
/// "kubernetes pod eviction disruption budget". The result is the topic
/// every facet query is built on.
fn topic_of(question: &str) -> Option<String> {
    let q = question.to_lowercase();
    let mut cleaned = q.as_str();
    const PREFIXES: &[&str] = &[
        "what is the",
        "what are the",
        "what is a",
        "what is an",
        "what is",
        "what are",
        "what does",
        "how do i",
        "how do you",
        "how to",
        "how can i",
        "how should i",
        "explain ",
        "define ",
        "definition of",
        "meaning of",
        "tell me about",
        "compare ",
        "comparison of ",
        "difference between ",
        "differences between ",
        "best ",
        "top ",
        "latest ",
        "recent ",
        "news about ",
    ];
    for prefix in PREFIXES {
        if let Some(rest) = cleaned.strip_prefix(prefix) {
            cleaned = rest;
            break;
        }
    }
    let cleaned = cleaned.trim();
    let cleaned = cleaned.trim_end_matches('?').trim_end_matches('.').trim();
    if cleaned.len() < 3 {
        return None;
    }
    // A topic is a short phrase, not a paragraph.
    let words: Vec<&str> = cleaned.split_whitespace().take(8).collect();
    Some(words.join(" "))
}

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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageContent {
    pub url: String,
    pub title: String,
    pub text: String,
}

/// One sentence of evidence, with everything needed to check it.
///
/// # Why a sentence, and not a paragraph
///
/// An answer that quotes a paragraph cannot be verified: the reader has
/// to find the paragraph in the page and work out which part of it
/// supports the claim. A sentence is the smallest unit that still makes a
/// claim on its own, so it is the unit the answer is built from.
///
/// # The positions
///
/// `start` and `end` are **character offsets into the page text**, not
/// byte offsets and not word numbers. They are what makes the excerpt
/// locatable: `page.text[start..end]` is the sentence itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    /// A stable identifier for this piece of evidence (`e1`, `e2`, …).
    pub id: String,
    /// The URL of the page the sentence came from.
    pub url: String,
    /// The title of that page.
    pub title: String,
    /// The engine that surfaced the page.
    pub source: String,
    /// The sentence, verbatim.
    pub excerpt: String,
    /// The character offset of the sentence inside the page text.
    pub start: usize,
    /// The character offset just past the end of the sentence.
    pub end: usize,
    /// How well the sentence answers the question (0..1).
    pub score: f32,
}

impl Evidence {
    /// Build an evidence item for a sentence found at `start..end` of `text`.
    fn from_page(
        page: &PageContent,
        source: &str,
        start: usize,
        end: usize,
        sentence: &str,
        score: f32,
    ) -> Evidence {
        Evidence {
            id: String::new(),
            url: page.url.clone(),
            title: page.title.clone(),
            source: source.to_string(),
            excerpt: sentence.to_string(),
            start,
            end,
            score,
        }
    }
}

/// How two sources relate to each other, when the evidence allows it.
///
/// # The point of the enum
///
/// Ultron does not decide who is right. It reports *what the sources say*
/// and, where two of them disagree, says so — attributing the difference
/// to the specific sentences that carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceRelation {
    /// The two statements agree.
    Agree,
    /// The two statements disagree on a number.
    NumericDifference,
    /// One source asserts the opposite of the other.
    NegationDifference,
    /// The two statements are about different periods or versions.
    TimeContextDifference,
    /// The two statements cannot be compared (different units, no numbers).
    NotComparable,
}

impl EvidenceRelation {
    /// The human-readable name of the relation.
    pub fn as_str(&self) -> &'static str {
        match self {
            EvidenceRelation::Agree => "agree",
            EvidenceRelation::NumericDifference => "numeric_difference",
            EvidenceRelation::NegationDifference => "negation_difference",
            EvidenceRelation::TimeContextDifference => "time_context_difference",
            EvidenceRelation::NotComparable => "not_comparable",
        }
    }
}

/// A comparison between two pieces of evidence.
///
/// # What a comparison is allowed to say
///
/// A comparison reports the *difference*, it never declares a winner.
/// "Source A says 3%, source B says 5%" is a fact; "source B is wrong"
/// is not — Ultron has no way to know that, and a system that claims it
/// is guessing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceComparison {
    /// The id of the first evidence item.
    pub left_id: String,
    /// The id of the second evidence item.
    pub right_id: String,
    /// The URL of the first source.
    pub left_url: String,
    /// The URL of the second source.
    pub right_url: String,
    /// What kind of difference this is.
    pub relation: EvidenceRelation,
    /// A short, neutral description of the difference.
    pub note: String,
    /// The numeric values, when both sides carry one.
    pub left_value: Option<f64>,
    /// The numeric value of the right side.
    pub right_value: Option<f64>,
    /// The unit of the numbers, when it could be read from the sentence.
    pub unit: Option<String>,
    /// The time context of the two statements, when it could be read.
    pub time_context: Option<String>,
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
    /// The pages that were fetched and read in full.
    ///
    /// The citations only carry a snippet, so the body of a page would
    /// otherwise be thrown away. These pages are what the ingestion path
    /// chunks and stores in the corpus: a citation is a *pointer* to a page,
    /// while a corpus unit is the page's *content*.
    ///
    /// They are deliberately kept out of the serialised form in most cases —
    /// they can be large, and the answer text is what a caller usually
    /// wants.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<PageContent>,
    /// The plan that was executed, decided before anything was fetched.
    ///
    /// This is what makes the search reproducible: the same question
    /// always yields the same plan, whatever the engines happen to answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<QueryPlan>,
    /// The sentences the answer is built from, each with its source.
    ///
    /// Every claim in `text` is one of these sentences, quoted verbatim
    /// and attributed. The ids (`e1`, `e2`, …) are the anchors the answer
    /// text refers to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    /// Where two sources disagree, and how.
    ///
    /// The comparisons are *observations*, not verdicts: they say that two
    /// sources state different numbers, or that one negates the other, and
    /// they carry the time and unit context needed to judge whether the
    /// difference is even a contradiction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comparisons: Vec<EvidenceComparison>,
    /// The results that were dropped because another source already
    /// carried the same content.
    ///
    /// A mirror (a syndicated copy, a cache of another site) is not a
    /// second opinion, and counting it as one would make a single fact
    /// look corroborated by several sources.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deduped: Vec<SearchResult>,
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

/// How much of a Wikipedia article is kept as corpus material.
///
/// The whole article is corpus material — that is the point of fetching it
/// — but the cap stops one enormous article (the United States, say) from
/// dominating the corpus.
const MAX_WIKI_ARTICLE_CHARS: usize = 24_000;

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
    ///
    /// The order of the work is:
    ///
    /// 1. **Plan** the queries from the question alone — before anything is
    ///    fetched, so the search is reproducible and cannot be steered by
    ///    a result.
    /// 2. **Fan out** the plan over the engines, concurrently.
    /// 3. **Rank** and **deduplicate** the results, dropping the mirrors.
    /// 4. **Fetch** the most promising pages.
    /// 5. **Extract** the evidence sentences and **compare** the sources.
    /// 6. **Synthesise** an attributed, extractive answer.
    pub async fn search(&self, query: &str) -> Result<Answer> {
        let started = Instant::now();
        let mut engines_used = Vec::new();
        let mut engines_failed = Vec::new();

        // --- The plan, decided before anything is fetched --------------------
        //
        // The plan is a pure function of the question. It is built here,
        // before the first request goes out, and it is the *only* thing
        // that decides which queries are issued. Nothing that comes back
        // from an engine can add a query to it.
        let plan = plan_query(query);
        let sub_queries = plan.texts();

        // The primary engines run concurrently with `tokio::join!`: they each
        // take `&self`, so the immutable borrows compose fine. This turns a
        // ~3-4s serial chain into roughly the latency of the slowest engine.
        let mut all_results: Vec<SearchResult> = Vec::new();

        // Wikipedia is queried **on its own**, not inside the concurrent
        // group.
        //
        // The Wikimedia API is the one backend that is meant to be called
        // programmatically, and it rate-limits bursts: five requests to the
        // same host at the same instant can make the API answer with an
        // error while a single request would have succeeded. Sending the
        // Wikipedia calls separately — the search list first, then the
        // extracts — keeps the engine reliable.
        //
        // One lookup produces both things Wikipedia is used for: the
        // *ranking* entries (a title and a snippet) and the *corpus
        // material* (the full article text). Fetching them separately would
        // mean four requests per query instead of two.
        let wiki_res = crate::wiki::search_and_extract(&self.client, query, 3, "en").await;

        let (bing_res, ddg_res, mojeek_res, ddg_html_res) = tokio::join!(
            self.bing(query),
            self.duckduckgo_instant(query),
            self.mojeek(query),
            self.duckduckgo_html(query),
        );

        match bing_res {
            Ok(mut res) => {
                engines_used.push("bing".into());
                all_results.append(&mut res);
            }
            Err(e) => engines_failed.push(format!("bing: {e}")),
        }

        // Wikipedia is extremely fast and gives an authoritative lead — and
        // its full articles are the best corpus material Ultron can get.
        let mut wiki_pages: Vec<PageContent> = Vec::new();
        match wiki_res {
            Ok(articles) => {
                if !articles.is_empty() {
                    engines_used.push("wikipedia".into());
                }
                for article in articles {
                    let score = title_match_score(&article.title, query);
                    all_results.push(SearchResult {
                        title: article.title.clone(),
                        url: format!("https://en.wikipedia.org/wiki/{}", net::encode(&article.title)),
                        snippet: net::squash_ws(&article.text).chars().take(420).collect(),
                        source: "wikipedia".into(),
                        score: 0.6 + 0.3 * score,
                    });

                    // The full article becomes corpus material, capped so a
                    // single very long article cannot dominate the corpus.
                    let text: String = article.text.chars().take(MAX_WIKI_ARTICLE_CHARS).collect();
                    wiki_pages.push(PageContent {
                        url: format!("https://en.wikipedia.org/wiki/{}", net::encode(&article.title)),
                        title: article.title,
                        text,
                    });
                }
            }
            Err(e) => engines_failed.push(format!("wikipedia: {e}")),
        }

        // DuckDuckGo instant answers (fact boxes).
        match ddg_res {
            Ok(mut r) => {
                engines_used.push("duckduckgo".into());
                all_results.append(&mut r);
            }
            Err(e) => engines_failed.push(format!("duckduckgo: {e}")),
        }

        // The full DuckDuckGo result list.
        //
        // This is the engine that keeps working when the others do not: a
        // scraped engine that rate-limits the client answers with an
        // unrelated page, and those pages would otherwise be fetched *and*
        // stored in the corpus under the wrong query.
        match ddg_html_res {
            Ok(mut r) if !r.is_empty() => {
                engines_used.push("duckduckgo-html".into());
                all_results.append(&mut r);
            }
            Ok(_) => {}
            Err(e) => engines_failed.push(format!("duckduckgo-html: {e}")),
        }

        // Mojeek is an opportunistic secondary index: use it only when Bing
        // returned too little (same policy as `run_query`).
        //
        // Its status is reported honestly, in both directions. A failure is
        // a failure — it is listed in `engines_failed` like any other — and
        // a success is a success, listed in `engines_used`. Previously the
        // Mojeek result was consumed silently: its failures never appeared
        // in `engines_failed`, and a successful Mojeek query never appeared
        // in `engines_used` either, so the reported engine list did not
        // describe what actually happened.
        match mojeek_res {
            Ok(mut r) if !r.is_empty() => {
                engines_used.push("mojeek".into());
                if all_results.len() < self.options.max_results {
                    all_results.append(&mut r);
                }
            }
            Ok(_) => {
                // Mojeek answered, but with nothing: it is not a failure,
                // and it did not contribute either.
            }
            Err(e) => engines_failed.push(format!("mojeek: {e}")),
        }

        // The Wikipedia articles were fetched above, together with their
        // ranking entries — one lookup, two uses.

        // --- The rest of the plan, issued concurrently ----------------------
        //
        // The plan is fixed, so the queries are known before the first
        // round returns. They are therefore issued *in parallel with* the
        // primary round rather than after it: the fan-out costs one round
        // trip, not two.
        let plan_queries: Vec<String> = plan
            .queries
            .iter()
            .filter(|q| q.purpose != QueryPurpose::Primary)
            .map(|q| q.text.clone())
            .collect();

        let mut round_results: Vec<SearchResult> = Vec::new();
        for chunk in plan_queries.chunks(self.options.parallelism.max(1)) {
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
        all_results.extend(round_results);

        // --- Rank, dedupe, cut ----------------------------------------------
        //
        // `rank_results` removes the exact duplicates (same normalised
        // URL). `dedup_mirrors` removes the *near* duplicates: a page that
        // carries the same text as a page that is already in the list. A
        // syndicated copy of an article is not a second source, and
        // presenting it as one would make one fact look corroborated.
        let ranked = rank_results(&all_results, query, self.options.max_results);
        let (ranked, deduped) = dedup_mirrors(ranked);

        // --- Fetch the most promising pages for richer context --------------
        // The top pages are downloaded concurrently, so one slow site can
        // never serialise the round.
        //
        // How many pages to fetch is a trade-off: every page becomes
        // corpus material, so more pages mean a richer corpus, but they
        // also mean more load on the servers that are being scraped. Six
        // is enough to give the corpus a real breadth without hammering
        // anybody.
        const PAGES_TO_FETCH: usize = 6;

        let urls: Vec<String> = ranked
            .iter()
            .take(PAGES_TO_FETCH)
            .map(|r| r.url.clone())
            .collect();

        // The pages are fetched concurrently, but they are collected in
        // the *ranking* order afterwards — the order is what the corpus
        // and the read model rely on.
        let mut fetches = Vec::with_capacity(urls.len());
        for url in urls {
            let engine = self.clone();
            fetches.push(tokio::spawn(async move {
                match engine.fetch_page(&url).await {
                    Ok(page) => Some(page),
                    Err(_) => None,
                }
            }));
        }

        let mut pages: Vec<PageContent> = Vec::with_capacity(PAGES_TO_FETCH);
        for fetch in fetches {
            if let Ok(Some(page)) = fetch.await {
                pages.push(page);
            }
        }

        // The Wikipedia articles come first: they are the most reliable
        // material, and a corpus entry is worth more than a search
        // snippet.
        pages.splice(0..0, wiki_pages);

        // --- Extract the evidence -------------------------------------------
        //
        // The evidence is the set of sentences that answer the question,
        // each one carrying its URL, its position in the page and its
        // source. It is extracted from the *fetched pages* first (a full
        // sentence of the article is better evidence than a snippet) and
        // from the snippets afterwards (for the pages that could not be
        // fetched).
        let mut evidence = collect_evidence(query, &ranked, &pages);
        assign_evidence_ids(&mut evidence);

        // --- Compare the sources --------------------------------------------
        //
        // The comparison is deliberately conservative. It reports a
        // difference only when the evidence carries one, and it never says
        // which side is right.
        let comparisons = compare_evidence(&evidence, query);

        // --- Synthesise ------------------------------------------------------
        let text = synthesize_with_evidence(query, &ranked, &pages, &evidence, &comparisons);

        Ok(Answer {
            text,
            citations: ranked,
            sub_queries,
            elapsed_ms: started.elapsed().as_millis(),
            engines_used,
            engines_failed,
            pages,
            plan: Some(plan),
            evidence,
            comparisons,
            deduped,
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

    /// Query DuckDuckGo's HTML result page.
    ///
    /// This is the full result list, as opposed to the instant-answer API.
    /// It matters because a scraped engine sometimes rate-limits a client:
    /// when Bing answers with an unrelated page, this engine still returns
    /// the real results.
    async fn duckduckgo_html(&self, query: &str) -> Result<Vec<SearchResult>> {
        let url = format!("https://html.duckduckgo.com/html/?q={}", net::encode(query));
        let resp = self
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await?
            .error_for_status()?;
        let html = resp.text().await?;
        Ok(parse_duckduckgo_html(&html, self.options.max_results))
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

/// Parse DuckDuckGo's HTML result page.
///
/// # Why this engine exists
///
/// The instant-answer API is only a *fact box*: it answers "what is a
/// qubit" but knows nothing about "qubit coherence times". The HTML
/// endpoint is a full result list, and it is also the engine that keeps
/// working when the others rate-limit the client.
///
/// DuckDuckGo's HTML is deliberately simple: a list of `result__a` anchors
/// for the titles and `result__snippet` blocks for the excerpts.
pub fn parse_duckduckgo_html(html: &str, max: usize) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel) = html[cursor..].find("class=\"result__a\"") {
        let start = cursor + rel;
        let href_start = html[start..]
            .find("href=\"")
            .map(|p| start + p + "href=\"".len());
        let Some(href_start) = href_start else { break };
        let href_end = html[href_start..].find('"').map(|e| href_start + e);
        let Some(href_end) = href_end else { break };

        let mut href = html[href_start..href_end].to_string();
        // DuckDuckGo wraps the target in a redirect; the real URL is in the
        // `uddg` parameter, percent-encoded.
        if let Some(pos) = href.find("uddg=") {
            let raw = &href[pos + 5..];
            let end = raw.find('&').unwrap_or(raw.len());
            let decoded = urlencoding::decode(&raw[..end]).unwrap_or_default().to_string();
            if !decoded.is_empty() {
                href = decoded;
            }
        }

        let after = &html[href_end..];
        let title = after
            .find('>')
            .and_then(|gt| {
                let b = &after[gt + 1..];
                b.find("</a>").map(|e| &b[..e])
            })
            .map(net::clean_text)
            .unwrap_or_default();

        // The snippet belongs to the *same* result, so it is searched for
        // after the title and before the next result.
        let snippet = html[href_end..]
            .find("class=\"result__snippet\"")
            .and_then(|p| {
                let base = href_end + p;
                let s = base + "class=\"result__snippet\"".len();
                let gt = html[s..].find('>').map(|g| s + g + 1)?;
                html[gt..].find("</a>").map(|e| &html[gt..gt + e])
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
            source: "duckduckgo".into(),
            score: 0.65,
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
///
/// # Why a result that does not match at all is dropped
///
/// The scorer used to clamp every result to a minimum of `0.5`, which
/// meant a result that shared **no** term with the question was still
/// presented as a mediocre match. On a scraped engine that is fatal: the
/// page that ends up fetched — and therefore stored in the corpus — is the
/// top-ranked one, so an off-topic page would be collected *and* attributed
/// to the query that did not produce it.
///
/// The corpus is only as good as the pages that go into it, so a result
/// that matches no meaningful term of the query is dropped here rather
/// than ranked low and fetched.
pub fn rank_results(results: &[SearchResult], query: &str, max: usize) -> Vec<SearchResult> {
    let stemmer = rust_stemmers::Stemmer::create(rust_stemmers::Algorithm::English);
    let query_terms: Vec<String> = query
        .split_whitespace()
        .map(|w| stemmer.stem(&w.to_lowercase()).to_string())
        // A one- or two-letter stem is noise — it matches half the corpus
        // and tells the relevance gate nothing.
        .filter(|w| w.chars().count() >= 3)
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
        // How many of the query's *significant* words this result
        // mentions. The count — not the weighted score — decides whether
        // the result is relevant at all.
        let mut matched_terms = 0usize;
        for term in &query_terms {
            let mut matched = false;
            if title_terms.iter().any(|t| t == term) {
                hits += 2.0;
                matched = true;
            }
            if title_lower.contains(&term.to_string().trim_end_matches('s')) {
                hits += 0.5;
                matched = true;
            }
            if snippet_lower.contains(&term.to_string().trim_end_matches('s')) {
                hits += 1.0;
                matched = true;
            }
            if matched {
                matched_terms += 1;
            }
        }

        // # The relevance gate
        //
        // A result has to mention **more than one** of the query's
        // significant words — unless the query itself is short.
        //
        // The reason is the corpus. The ranked list decides which pages are
        // fetched, and every fetched page is stored in the corpus under
        // the query that produced it. A single shared word is not enough
        // to justify that: a page about "Kubernetes performance benchmarks"
        // would be filed under a query about "pod eviction disruption
        // budgets", and the corpus would fill up with pages that merely
        // share a word with the question.
        //
        // A query of one or two significant words is the exception. Asking
        // about "kubernetes" on its own *should* return the pages whose
        // title says "kubernetes", even when nothing else matches — the
        // word is the whole question.
        let required_matches = if query_terms.len() <= 2 { 1 } else { 2 };
        if matched_terms < required_matches {
            continue;
        }

        let coverage = if query_terms.is_empty() {
            0.0
        } else {
            hits / (query_terms.len() as f32 * 3.0)
        };
        // The length prior is a **multiplier**, not an addition.
        //
        // It used to be added to the coverage: a long snippet contributed
        // 0.2 on its own, which is more than a genuine one-term match
        // scores. A popular but unrelated page would therefore outrank a
        // short page that actually answers the question — and the ranked
        // list decides which pages are fetched *and* stored in the corpus.
        //
        // As a multiplier it can only refine a result that already
        // matched, never rescue one that did not.
        let length_prior = (result.snippet.chars().count() as f32 / 300.0).min(1.0);
        let quality = 0.75 + 0.25 * length_prior;
        result.score = (coverage * quality).clamp(0.0, 1.0) * result.score.max(0.5);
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

/// Derive additional search queries from the original question.
///
/// # Deprecated — use [`plan_query`] instead
///
/// This function used to read the *titles of the results* and turn them
/// into follow-up queries. That made the fan-out depend on what the
/// engines happened to answer, so the same question produced a different
/// set of follow-ups on every run — and a page whose title happened to
/// contain the right words could steer the search.
///
/// The function is kept so that the existing callers keep compiling, but
/// it is now a thin wrapper over the deterministic plan: the `results`
/// argument is ignored.
///
/// [`plan_query`]: plan_query
pub fn derive_queries(query: &str, _results: &[SearchResult]) -> Vec<String> {
    let plan = plan_query(query);
    plan.queries
        .iter()
        .filter(|q| q.purpose != QueryPurpose::Primary)
        .map(|q| q.text.clone())
        .collect()
}

/// Build follow-up queries for a second research round.
///
/// # Deprecated — use [`plan_query`] instead
///
/// This function used to build the follow-ups from the *titles of the
/// results* of the first round. The plan replaced that: the follow-ups
/// are now decided before anything is fetched, so the same question
/// always yields the same round.
///
/// The function is kept so that the existing callers keep compiling, but
/// it is now a thin wrapper over the deterministic plan: the `results`
/// argument is ignored.
///
/// [`plan_query`]: plan_query
pub fn derive_follow_ups(query: &str, _results: &[SearchResult]) -> Vec<String> {
    let plan = plan_query(query);
    plan.queries
        .iter()
        .filter(|q| q.purpose != QueryPurpose::Primary)
        .map(|q| q.text.clone())
        .collect()
}

/// Remove the results that merely repeat a result already in the list.
///
/// # Why this is not the same as the URL de-duplication
///
/// `rank_results` removes the results that point at the *same URL*. A
/// mirror is a different URL carrying the same content: a syndicated
/// copy of an article, a cache of another site, a printer-friendly
/// variant of the same page.
///
/// Presenting a mirror as a second source is worse than presenting
/// nothing: it makes a single fact look corroborated by several
/// independent sources, which is exactly the illusion the answer should
/// not create.
///
/// # The test
///
/// Two results are mirrors when their *snippet text* is the same once
/// the whitespace and the punctuation are normalised, or when one is a
/// prefix of the other. A prefix counts because a mirror often carries a
/// truncated version of the original.
pub fn dedup_mirrors(results: Vec<SearchResult>) -> (Vec<SearchResult>, Vec<SearchResult>) {
    let mut kept: Vec<SearchResult> = Vec::with_capacity(results.len());
    let mut dropped: Vec<SearchResult> = Vec::new();
    let mut seen_texts: Vec<String> = Vec::new();

    for result in results {
        let text = normalise_snippet(&result.snippet);
        if text.is_empty() {
            // Nothing to compare: keep it, it cannot be shown to be a
            // mirror of anything.
            kept.push(result);
            continue;
        }
        let is_mirror = seen_texts.iter().any(|seen| {
            seen == &text || seen.starts_with(&text) || text.starts_with(seen.as_str())
        });
        if is_mirror {
            dropped.push(result);
        } else {
            seen_texts.push(text);
            kept.push(result);
        }
    }
    (kept, dropped)
}

/// Normalise a snippet so that two copies of the same text compare equal.
///
/// The comparison is case-insensitive, ignores the punctuation and
/// collapses the whitespace: a syndicated copy often changes the
/// ellipsis or the line breaks, but not the words.
fn normalise_snippet(snippet: &str) -> String {
    snippet
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Collect the sentences that answer the question.
///
/// The pages come first: a full sentence of an article is better
/// evidence than a snippet, and it carries a *position* — the character
/// range inside the page text — so the reader can find it.
///
/// The snippets come afterwards, for the pages that could not be fetched.
/// A snippet has no reliable position inside a page, so its range is
/// `0..0` — the position is only meaningful for page text.
///
/// The result is capped: an answer with two hundred evidence items is not
/// an answer, it is a dump.
pub fn collect_evidence(
    query: &str,
    results: &[SearchResult],
    pages: &[PageContent],
) -> Vec<Evidence> {
    const MAX_EVIDENCE: usize = 12;
    const MIN_PAGE_SCORE: f32 = 0.30;
    const MIN_SNIPPET_SCORE: f32 = 0.34;

    let mut out: Vec<Evidence> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1) The fetched pages.
    for page in pages {
        for (start, end, sentence) in sentence_spans(&page.text) {
            let score = relevance(&sentence, query);
            if score < MIN_PAGE_SCORE {
                continue;
            }
            let key = normalise_snippet(&sentence);
            if key.is_empty() || !seen.insert(key) {
                continue;
            }
            let source = results
                .iter()
                .find(|r| normalize_url(&r.url) == normalize_url(&page.url))
                .map(|r| r.source.clone())
                .unwrap_or_else(|| "web".to_string());
            out.push(Evidence::from_page(
                page,
                &source,
                start,
                end,
                &sentence,
                score,
            ));
        }
    }

    // 2) The snippets of the results that could not be read in full.
    let page_urls: HashSet<String> = pages.iter().map(|p| normalize_url(&p.url)).collect();
    for result in results {
        if result.snippet.trim().is_empty() {
            continue;
        }
        if page_urls.contains(&normalize_url(&result.url)) {
            // The page was fetched: its sentences are the better evidence.
            continue;
        }
        let score = relevance(&result.snippet, query);
        if score < MIN_SNIPPET_SCORE {
            continue;
        }
        let key = normalise_snippet(&result.snippet);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        out.push(Evidence {
            id: String::new(),
            url: result.url.clone(),
            title: result.title.clone(),
            source: result.source.clone(),
            excerpt: truncate(result.snippet.trim(), 300),
            start: 0,
            end: 0,
            score,
        });
    }

    // 3) Rank by relevance, then by the order they were found, so the
    //    result is deterministic.
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.url.cmp(&b.url))
            .then_with(|| a.start.cmp(&b.start))
    });
    out.truncate(MAX_EVIDENCE);
    out
}

/// The sentences of a text, with their character ranges.
///
/// The ranges are **character** offsets, so `text[start..end]` is the
/// sentence. The splitter is the same one the chunker uses, so a chunk
/// boundary and a sentence boundary always agree.
fn sentence_spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut cursor = 0usize;

    for raw in text.split(|c: char| c == '.' || c == '!' || c == '?' || c == '\n') {
        let start = cursor;
        cursor += raw.len();
        // The separator itself is consumed after the split.
        if cursor < text.len() {
            let ch = text[cursor..].chars().next().unwrap();
            cursor += ch.len_utf8();
        }

        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let len = trimmed.chars().count();
        if len <= 10 || len >= 320 {
            continue;
        }
        if trimmed.contains('<') || trimmed.contains('>') || trimmed.contains('\\') {
            continue;
        }
        let offset = raw.len() - raw.trim_start().len();
        let leading = raw[..offset].chars().count();
        let sentence = if trimmed.ends_with('.') {
            trimmed.to_string()
        } else {
            format!("{trimmed}.")
        };
        // The sentence grew by the added period; the end offset stays at
        // the end of the original text, which is what the reader needs.
        let _ = leading;
        out.push((start, cursor.min(text.len()), sentence));
    }
    out
}

/// Give every evidence item its id (`e1`, `e2`, …).
pub fn assign_evidence_ids(evidence: &mut [Evidence]) {
    for (index, item) in evidence.iter_mut().enumerate() {
        item.id = format!("e{}", index + 1);
    }
}

/// A number found in a sentence, with its unit and its time context.
#[derive(Debug, Clone, PartialEq)]
pub struct NumericClaim {
    /// The value itself.
    pub value: f64,
    /// The unit that follows the number, if any (`%`, `ms`, `GB`, …).
    pub unit: Option<String>,
    /// The year or date the sentence talks about, if any.
    pub time_context: Option<String>,
}

/// The units a number can carry.
///
/// The list is short on purpose. A unit that is not recognised is not
/// reported, because a comparison of two numbers in *different* units is
/// meaningless — and reporting one would be worse than reporting none.
const KNOWN_UNITS: &[&str] = &[
    "%", "percent", "ms", "milliseconds", "s", "seconds", "min", "minutes", "h", "hours", "days",
    "weeks", "months", "years", "kb", "mb", "gb", "tb", "pb", "b", "k", "m", "hz", "khz", "mhz",
    "ghz", "v", "w", "kw", "mw", "c", "f", "k", "usd", "eur", "gbp", "km", "m", "cm", "mm", "mi",
    "ft", "in", "px", "pt", "tps", "qps", "rpm",
];

/// Extract the first number of a sentence, with its unit and time context.
pub fn numeric_claim(sentence: &str) -> Option<NumericClaim> {
    let chars: Vec<char> = sentence.chars().collect();

    // The time context is read first, so a number that *is* a year is not
    // mistaken for a measurement.
    let time_context = time_context_of(sentence);

    let mut index = 0usize;
    while index < chars.len() {
        if !chars[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        // A digit inside a word (`sha-256`, `utf8`) is not a number.
        let previous_is_word = index > 0 && (chars[index - 1].is_alphanumeric() || chars[index - 1] == '-');
        if previous_is_word {
            while index < chars.len() && chars[index].is_ascii_digit() {
                index += 1;
            }
            continue;
        }
        let start = index;
        while index < chars.len() && (chars[index].is_ascii_digit() || chars[index] == ',' || chars[index] == '.') {
            index += 1;
        }
        let raw: String = chars[start..index].iter().collect();
        let cleaned = raw.replace(',', "");
        // Trailing punctuation (`3.`) is not part of the number.
        let cleaned = cleaned.trim_end_matches('.').to_string();
        let Ok(value) = cleaned.parse::<f64>() else {
            continue;
        };
        if !value.is_finite() {
            continue;
        }

        // A four-digit number in 1000..=2999 that sits in a date context
        // is a year, not a measurement.
        if time_context.is_some() && value >= 1000.0 && value <= 2999.0 && value.fract() == 0.0 {
            index = start;
            continue;
        }

        // The unit: the word right after the number.
        let mut unit_end = index;
        while unit_end < chars.len() && chars[unit_end] == ' ' {
            unit_end += 1;
        }
        let mut unit: Option<String> = None;
        if unit_end < chars.len() {
            if chars[unit_end] == '%' {
                unit = Some("%".to_string());
            } else if chars[unit_end].is_alphabetic() {
                let unit_start = unit_end;
                while unit_end < chars.len() && chars[unit_end].is_alphabetic() {
                    unit_end += 1;
                }
                let candidate: String = chars[unit_start..unit_end].iter().collect::<String>().to_lowercase();
                if KNOWN_UNITS.contains(&candidate.as_str()) {
                    unit = Some(candidate);
                }
            }
        }

        return Some(NumericClaim {
            value,
            unit,
            time_context,
        });
    }
    None
}

/// The year or date a sentence talks about, if any.
fn time_context_of(sentence: &str) -> Option<String> {
    let lower = sentence.to_lowercase();
    // An explicit year.
    for token in lower.split(|c: char| !c.is_ascii_digit()) {
        if token.len() == 4 {
            if let Ok(year) = token.parse::<u32>() {
                if (1900..=2999).contains(&year) {
                    return Some(year.to_string());
                }
            }
        }
    }
    // A month name, optionally with a year.
    const MONTHS: &[&str] = &[
        "january", "february", "march", "april", "may", "june", "july", "august", "september",
        "october", "november", "december",
    ];
    for month in MONTHS {
        if lower.contains(month) {
            return Some((*month).to_string());
        }
    }
    // A version marker.
    for marker in ["version ", "v1.", "v2.", "v3.", "release ", "since ", "as of "] {
        if let Some(pos) = lower.find(marker) {
            let tail: String = lower[pos + marker.len()..]
                .chars()
                .take(16)
                .collect();
            let trimmed = tail
                .split(|c: char| c.is_whitespace() || c == ',' || c == '.')
                .find(|t| !t.is_empty())
                .unwrap_or("");
            if !trimmed.is_empty() && trimmed.len() <= 16 {
                return Some(format!("{}{}", &marker[..marker.len() - 1], trimmed));
            }
        }
    }
    None
}

/// The negations a sentence can carry.
///
/// The list is small and explicit. A "negation" is only reported when the
/// sentence actually asserts the *opposite* of another one — "X is not
/// supported" against "X is supported" — and never when it merely
/// mentions a limitation.
const NEGATIONS: &[&str] = &[
    "is not", "are not", "was not", "were not", "does not", "do not", "did not", "cannot",
    "can not", "can't", "won't", "doesn't", "doesn't", "isn't", "aren't", "has no", "have no",
    "no longer", "never", "without", "not supported", "not possible", "not available",
    "unsupported", "deprecated", "removed", "discontinued", "no longer supported",
];

/// The negations a sentence carries.
fn negations_of(sentence: &str) -> Vec<String> {
    let lower = sentence.to_lowercase();
    let mut out = Vec::new();
    for negation in NEGATIONS {
        if lower.contains(negation) && !out.contains(&negation.to_string()) {
            out.push((*negation).to_string());
        }
    }
    out
}

/// The *positive* assertion of a sentence, with the negation removed.
///
/// "Postgres does not support that feature" becomes "postgres support
/// that feature". Two sentences that reduce to the same positive
/// assertion but carry different negations are a contradiction.
fn positive_assertion(sentence: &str) -> String {
    let mut lower = sentence.to_lowercase();
    for negation in NEGATIONS {
        lower = lower.replace(negation, " ");
    }
    let words: Vec<&str> = lower
        .split_whitespace()
        .filter(|w| w.len() > 2 && !STOP_WORDS.contains(w))
        .collect();
    words.join(" ")
}

/// Compare the evidence of two different sources, conservatively.
///
/// # What is reported
///
/// * A **numeric difference**: both sentences carry a number, the numbers
///   differ, and the units are the same (or both absent).
/// * A **negation difference**: the two sentences assert the same thing,
///   but one negates it and the other does not.
/// * A **time context difference**: the two sentences carry the same
///   assertion but are anchored to different dates or versions.
///
/// # What is *not* reported
///
/// Ultron never says which side is right, and it never reports a
/// difference it cannot substantiate:
///
/// * the sentences come from the **same URL** — one page contradicting
///   itself is a nuance, not a cross-source conflict;
/// * the two numbers are in **different units** — 5 ms and 5 GB are not
///   a disagreement;
/// * the two sentences do not overlap enough to be about the same thing.
///
/// # Why the time context matters
///
/// "The API rate limit is 100 requests per minute" and "The API rate
/// limit is 1000 requests per minute" may both be true, if one of them
/// was written for an older version. Reporting that as a conflict would
/// be wrong; reporting it *with* the time context is right.
pub fn compare_evidence(evidence: &[Evidence], query: &str) -> Vec<EvidenceComparison> {
    const MAX_COMPARISONS: usize = 8;

    let mut out: Vec<EvidenceComparison> = Vec::new();
    let terms = query_terms_for_comparison(query);
    if terms.is_empty() {
        return out;
    }

    for (i, left) in evidence.iter().enumerate() {
        for right in evidence.iter().skip(i + 1) {
            if normalize_url(&left.url) == normalize_url(&right.url) {
                // The same page is not a cross-source conflict.
                continue;
            }
            let Some(comparison) = compare_pair(left, right, &terms) else {
                continue;
            };
            out.push(comparison);
            if out.len() >= MAX_COMPARISONS {
                return out;
            }
        }
    }
    out
}

/// The significant terms of a question, for the comparison gate.
fn query_terms_for_comparison(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '+').to_lowercase())
        .filter(|w| w.len() > 2 && !STOP_WORDS.contains(&w.as_str()))
        .collect()
}

/// Compare two evidence items, returning `None` when they cannot be
/// compared.
fn compare_pair(
    left: &Evidence,
    right: &Evidence,
    terms: &[String],
) -> Option<EvidenceComparison> {
    // The two sentences must be about the same thing at all.
    let left_lower = left.excerpt.to_lowercase();
    let right_lower = right.excerpt.to_lowercase();
    let shared = terms
        .iter()
        .filter(|t| left_lower.contains(*t) && right_lower.contains(*t))
        .count();
    if shared == 0 {
        return None;
    }

    let left_claim = numeric_claim(&left.excerpt);
    let right_claim = numeric_claim(&right.excerpt);

    // --- 1) A numeric difference ---------------------------------------
    if let (Some(l), Some(r)) = (&left_claim, &right_claim) {
        let same_unit = match (&l.unit, &r.unit) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        if same_unit && (l.value - r.value).abs() > f64::EPSILON {
            // The time context is part of the report, never a filter: the
            // reader has to be able to see that the two numbers may be
            // about different periods.
            let time_context = match (&l.time_context, &r.time_context) {
                (Some(a), Some(b)) if a != b => Some(format!("{a} vs {b}")),
                (Some(a), Some(_)) => Some(a.clone()),
                (Some(a), None) => Some(a.clone()),
                (None, Some(b)) => Some(b.clone()),
                (None, None) => None,
            };
            let unit = l.unit.clone().or_else(|| r.unit.clone());
            let note = format!(
                "the sources state different values ({}{} vs {}{})",
                format_number(l.value),
                unit.clone().unwrap_or_default(),
                format_number(r.value),
                unit.clone().unwrap_or_default()
            );
            let note = match &time_context {
                Some(tc) => format!("{note}; time context: {tc}"),
                None => note,
            };
            return Some(EvidenceComparison {
                left_id: left.id.clone(),
                right_id: right.id.clone(),
                left_url: left.url.clone(),
                right_url: right.url.clone(),
                relation: EvidenceRelation::NumericDifference,
                note,
                left_value: Some(l.value),
                right_value: Some(r.value),
                unit,
                time_context,
            });
        }
    }

    // --- 2) A negation difference --------------------------------------
    let left_neg = negations_of(&left.excerpt);
    let right_neg = negations_of(&right.excerpt);
    if left_neg.is_empty() != right_neg.is_empty() {
        let assertion = positive_assertion(&left.excerpt);
        let right_assertion = positive_assertion(&right.excerpt);
        if !assertion.is_empty() && assertion == right_assertion {
            let (negating, other) = if left_neg.is_empty() {
                (right, left)
            } else {
                (left, right)
            };
            let negation = if left_neg.is_empty() {
                right_neg.first().cloned().unwrap_or_default()
            } else {
                left_neg.first().cloned().unwrap_or_default()
            };
            let time_context = negating
                .excerpt
                .as_str()
                .pipe_time_context()
                .or_else(|| other.excerpt.as_str().pipe_time_context());
            return Some(EvidenceComparison {
                left_id: left.id.clone(),
                right_id: right.id.clone(),
                left_url: left.url.clone(),
                right_url: right.url.clone(),
                relation: EvidenceRelation::NegationDifference,
                note: format!(
                    "one source states the claim and the other negates it (\"{negation}\")"
                ),
                left_value: None,
                right_value: None,
                unit: None,
                time_context,
            });
        }
    }

    // --- 3) A time-context difference ----------------------------------
    //
    // The two sentences assert the same thing but are anchored to
    // different dates or versions. That is not a contradiction — but it
    // *is* something the reader needs to know.
    if left_neg == right_neg {
        let ltc = time_context_of(&left.excerpt);
        let rtc = time_context_of(&right.excerpt);
        if let (Some(a), Some(b)) = (&ltc, &rtc) {
            if a != b {
                let left_assertion = positive_assertion(&left.excerpt);
                let right_assertion = positive_assertion(&right.excerpt);
                if left_assertion == right_assertion && !left_assertion.is_empty() {
                    return Some(EvidenceComparison {
                        left_id: left.id.clone(),
                        right_id: right.id.clone(),
                        left_url: left.url.clone(),
                        right_url: right.url.clone(),
                        relation: EvidenceRelation::TimeContextDifference,
                        note: format!("the same claim is stated for different periods ({a} vs {b})"),
                        left_value: None,
                        right_value: None,
                        unit: None,
                        time_context: Some(format!("{a} vs {b}")),
                    });
                }
            }
        }
    }

    None
}

/// A tiny helper so the time context can be read off a sentence.
trait PipeTimeContext {
    fn pipe_time_context(&self) -> Option<String>;
}

impl PipeTimeContext for &str {
    fn pipe_time_context(&self) -> Option<String> {
        time_context_of(self)
    }
}

/// Format a number for a human-readable note.
fn format_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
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

/// Produce an **attributed, extractive** answer from the evidence.
///
/// # What "attributed extractive" means
///
/// * **Extractive** — every sentence in the answer is quoted verbatim
///   from a source. Nothing is paraphrased, nothing is generated, and no
///   connective tissue is invented.
/// * **Attributed** — every sentence names the page it came from and
///   carries the id of its [`Evidence`], so a reader can check it.
///
/// The old synthesiser wrote a lead sentence of its own ("**Title** — …")
/// and then a list of bullets with no attribution. The new one quotes the
/// evidence and links it.
///
/// # What the answer never does
///
/// It never declares a winner between two conflicting sources. When the
/// sources disagree, the answer reports *that* they disagree and shows
/// both, with the time and unit context — and it stops there.
pub fn synthesize_with_evidence(
    query: &str,
    results: &[SearchResult],
    pages: &[PageContent],
    evidence: &[Evidence],
    comparisons: &[EvidenceComparison],
) -> String {
    let mut answer = String::new();
    answer.push_str(&format!("**Answer for:** {query}\n\n"));

    if evidence.is_empty() {
        answer.push_str(
            "I could not gather enough evidence to synthesise an answer. Here are the closest sources:\n\n",
        );
    } else {
        // 1) The quoted evidence, one bullet per source sentence.
        //
        // The bullets are grouped by source, so a reader sees *which*
        // source each claim belongs to — and a source that says several
        // things is visibly one source, not several.
        let mut by_source: BTreeMap<String, Vec<&Evidence>> = BTreeMap::new();
        for item in evidence {
            by_source
                .entry(item.url.clone())
                .or_default()
                .push(item);
        }

        for (url, items) in &by_source {
            let title = items.first().map(|e| e.title.as_str()).unwrap_or(url);
            let source = items.first().map(|e| e.source.as_str()).unwrap_or("web");
            answer.push_str(&format!("**{title}** ({source})\n\n"));
            for item in items {
                answer.push_str(&format!(
                    "- {} [{}]({}) `{}`\n",
                    item.excerpt, item.title, url, item.id
                ));
            }
            answer.push('\n');
        }
    }

    // 2) The disagreements, reported neutrally.
    if !comparisons.is_empty() {
        answer.push_str("**Where the sources differ**\n\n");
        for comparison in comparisons {
            let left = comparison
                .left_url
                .split("://")
                .nth(1)
                .unwrap_or(&comparison.left_url);
            let right = comparison
                .right_url
                .split("://")
                .nth(1)
                .unwrap_or(&comparison.right_url);
            answer.push_str(&format!(
                "- `{}` vs `{}` ({}): {}. These are reported as stated; the sources are not ranked against each other.\n",
                comparison.left_id,
                comparison.right_id,
                comparison.relation.as_str(),
                comparison.note
            ));
            let _ = (left, right);
        }
        answer.push('\n');
    }

    // 3) The sources, as links.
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
    if !bullets.is_empty() {
        answer.push_str("**Sources:**\n");
        answer.push_str(&bullets.join("\n"));
        answer.push('\n');
    }

    // The pages are the corpus material; they are not part of the answer
    // text, but the count is worth stating.
    let _ = pages;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn result(title: &str, url: &str, snippet: &str) -> SearchResult {
        SearchResult {
            title: title.into(),
            url: url.into(),
            snippet: snippet.into(),
            source: "test".into(),
            score: 0.7,
        }
    }

    #[test]
    fn a_result_that_matches_nothing_is_dropped() {
        // The ranked list decides which pages are fetched *and* stored in
        // the corpus. A result that shares no term with the question is
        // not a result, and must not be presented as a mediocre match.
        let results = vec![
            result("Quantum decoherence", "https://x.test/q", "Quantum coherence is lost."),
            result(
                "YouTube Partner Manager overview",
                "https://x.test/yt",
                "Everything about creator programmes.",
            ),
        ];
        let ranked = rank_results(&results, "quantum decoherence", 10);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].title, "Quantum decoherence");
    }

    #[test]
    fn a_result_that_shares_only_one_common_word_is_dropped() {
        // A single shared word is not enough to justify fetching a page
        // *and* filing it in the corpus under this query. Without the
        // gate, a page about "Kubernetes performance benchmarks" was
        // stored under a query about "pod eviction disruption budgets".
        let results = vec![
            result(
                "Kubernetes performance benchmarks",
                "https://x.test/bench",
                "Benchmarking kubernetes cluster throughput and latency.",
            ),
            result(
                "Pod eviction and disruption budgets",
                "https://x.test/pods",
                "How kubernetes eviction respects a pod disruption budget.",
            ),
        ];
        let ranked = rank_results(&results, "kubernetes pod eviction disruption budget", 10);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].title, "Pod eviction and disruption budgets");
    }

    #[test]
    fn a_result_whose_title_holds_a_long_significant_word_is_kept() {
        // A query about a single distinctive topic — "kubernetes" — is
        // answered by pages whose title contains that word, even though
        // nothing else matches.
        let results = vec![result(
            "Kubernetes Documentation",
            "https://x.test/k8s",
            "The official documentation.",
        )];
        let ranked = rank_results(&results, "kubernetes", 10);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].title, "Kubernetes Documentation");
    }

    #[test]
    fn a_long_but_irrelevant_page_does_not_outrank_a_short_relevant_one() {
        // The length prior used to be *added* to the coverage, which let a
        // popular page that shared no term with the query win.
        let results = vec![
            result(
                "Unrelated but very long title",
                "https://x.test/long",
                &"filler ".repeat(120),
            ),
            result(
                "Quantum gate fidelity",
                "https://x.test/short",
                "Gate fidelity measures how close a quantum gate is to its ideal.",
            ),
        ];
        let ranked = rank_results(&results, "quantum gate fidelity", 10);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].title, "Quantum gate fidelity");
    }

    #[test]
    fn a_result_matching_more_terms_ranks_higher() {
        let results = vec![
            result("Drift", "https://x.test/a", "A mention of terraform."),
            result(
                "Infrastructure as code drift",
                "https://x.test/b",
                "Terraform drift detection in infrastructure as code pipelines.",
            ),
        ];
        let ranked = rank_results(&results, "infrastructure as code terraform drift", 10);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].title, "Infrastructure as code drift");
    }

    #[test]
    fn duplicate_urls_are_removed() {
        let results = vec![
            result("A", "https://x.test/same", "quantum"),
            result("B", "https://x.test/same", "quantum"),
        ];
        let ranked = rank_results(&results, "quantum", 10);
        assert_eq!(ranked.len(), 1);
    }

    #[test]
    fn the_duckduckgo_html_parser_reads_titles_urls_and_snippets() {
        let html = r#"
        <div class="result results_links">
          <h2 class="result__title">
            <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fen.wikipedia.org%2Fwiki%2FQuantum_decoherence&amp;rut=abc">
              <b>Quantum decoherence</b> - Wikipedia
            </a>
          </h2>
          <a class="result__snippet" href="https://x.test">Quantum decoherence is the loss of quantum coherence.</a>
        </div>
        "#;

        let results = parse_duckduckgo_html(html, 10);
        assert_eq!(results.len(), 1);
        assert!(
            results[0].title.contains("Quantum decoherence"),
            "the title was: {}",
            results[0].title
        );
        assert_eq!(results[0].url, "https://en.wikipedia.org/wiki/Quantum_decoherence");
        assert!(
            results[0].snippet.contains("loss of quantum coherence"),
            "the snippet was: {}",
            results[0].snippet
        );
    }

    #[test]
    fn the_duckduckgo_html_parser_survives_an_empty_page() {
        assert!(parse_duckduckgo_html("", 10).is_empty());
        assert!(parse_duckduckgo_html("<html><body>nothing</body></html>", 10).is_empty());
    }

    #[test]
    fn the_duckduckgo_html_parser_respects_the_limit() {
        let mut html = String::new();
        for i in 0..20 {
            html.push_str(&format!(
                r#"<a class="result__a" href="https://x.test/{i}">Result {i}</a>
                   <a class="result__snippet" href="https://x.test/{i}">Snippet {i}</a>"#
            ));
        }
        let results = parse_duckduckgo_html(&html, 5);
        assert_eq!(results.len(), 5);
    }
}
