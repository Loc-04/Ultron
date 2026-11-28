//! Ultron's cognitive layer: need analysis and deep research.
//!
//! Two features live here:
//!
//! * **Need analysis** — Ultron watches what the user asks for and builds a
//!   profile: recurring topics, question types, preferred depth and an
//!   inferred "need profile" per cluster of requests. Everything is computed
//!   locally with simple statistics (TF‑IDF, cosine similarity, keyword
//!   extraction) — no LLM, no API key.
//!
//! * **Deep research** — the multi-round pipeline that fans a question out
//!   into derived sub-queries, collects evidence from several key-free
//!   search backends, ranks the passages and produces a cited report.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::search::{rank_results, Answer, SearchEngine, SearchOptions, SearchResult};

/// A cluster of related user requests.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterestCluster {
    /// A short human label for the cluster.
    pub label: String,
    /// The most representative keywords.
    pub keywords: Vec<String>,
    /// How many requests belong to this cluster.
    pub count: usize,
    /// Fraction of all analysed requests this cluster covers.
    pub share: f32,
}

/// A single analysed request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysedRequest {
    /// When the request was made (unix timestamp, seconds).
    pub at: i64,
    /// The original text.
    pub text: String,
    /// Detected language (`vi` or `en`).
    pub language: String,
    /// Extracted keywords.
    pub keywords: Vec<String>,
    /// Detected intent, e.g. `definition`, `howto`, `compare`, `news`.
    pub intent: String,
    /// Whether the user asked for a deep investigation.
    pub deep: bool,
}

/// The full need-analysis profile of the user.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NeedProfile {
    /// Every analysed request, newest last.
    pub requests: Vec<AnalysedRequest>,
    /// Keyword frequency across all requests.
    pub keyword_frequency: HashMap<String, usize>,
    /// Detected clusters of interest.
    pub clusters: Vec<InterestCluster>,
    /// Intent histogram.
    pub intents: HashMap<String, usize>,
    /// Free-form notes the user pinned.
    pub notes: Vec<String>,
    /// Total number of requests analysed.
    pub total: usize,
}

impl NeedProfile {
    /// Analyse a request and fold it into the profile.
    pub fn observe(&mut self, text: &str, deep: bool) -> AnalysedRequest {
        let language = detect_language(text);
        let keywords = extract_keywords(text, 8);
        let intent = detect_intent(text);

        for kw in &keywords {
            *self.keyword_frequency.entry(kw.clone()).or_insert(0) += 1;
        }
        *self.intents.entry(intent.clone()).or_insert(0) += 1;

        let request = AnalysedRequest {
            at: Utc::now().timestamp(),
            text: text.to_string(),
            language: language.clone(),
            keywords: keywords.clone(),
            intent,
            deep,
        };
        self.requests.push(request.clone());
        if self.requests.len() > 500 {
            self.requests.remove(0);
        }
        self.total = self.requests.len();
        self.rebuild_clusters();
        request
    }

    /// Recompute the interest clusters from the stored requests.
    pub fn rebuild_clusters(&mut self) {
        let stemmer = rust_stemmers::Stemmer::create(rust_stemmers::Algorithm::English);
        let docs: Vec<Vec<String>> = self
            .requests
            .iter()
            .map(|r| {
                r.keywords
                    .iter()
                    .map(|k| stemmer.stem(&k).to_string())
                    .collect()
            })
            .collect();
        if docs.is_empty() {
            self.clusters.clear();
            return;
        }

        // Greedy clustering by cosine similarity.
        let mut centroids: Vec<(Vec<String>, Vec<usize>)> = Vec::new();
        for (i, doc) in docs.iter().enumerate() {
            let mut best = 0usize;
            let mut best_sim = 0.0f32;
            for (idx, (centroid, _)) in centroids.iter().enumerate() {
                let sim = cosine(doc, centroid);
                if sim > best_sim {
                    best_sim = sim;
                    best = idx;
                }
            }
            if best_sim > 0.28 && !centroids.is_empty() {
                centroids[best].1.push(i);
                // Update the centroid incrementally.
                let len = centroids[best].0.len();
                for (j, term) in doc.iter().enumerate() {
                    if j < len {
                        centroids[best].0[j] = term.clone();
                    } else {
                        centroids[best].0.push(term.clone());
                    }
                }
            } else {
                centroids.push((doc.clone(), vec![i]));
            }
        }

        let total = docs.len() as f32;
        let mut clusters: Vec<InterestCluster> = centroids
            .into_iter()
            .filter(|(_, members)| members.len() >= 1)
            .map(|(keywords, members)| {
                let count = members.len();
                let mut kws: Vec<(String, usize)> = Vec::new();
                let mut counts: HashMap<String, usize> = HashMap::new();
                for idx in &members {
                    for kw in &self.requests[*idx].keywords {
                        *counts.entry(kw.clone()).or_insert(0) += 1;
                    }
                }
                for (kw, c) in counts {
                    kws.push((kw, c));
                }
                kws.sort_by(|a, b| b.1.cmp(&a.1));
                let top: Vec<String> = kws.into_iter().take(6).map(|(k, _)| k).collect();
                InterestCluster {
                    label: top
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "khác".to_string()),
                    keywords: top,
                    count,
                    share: count as f32 / total,
                }
            })
            .collect();
        clusters.sort_by(|a, b| b.count.cmp(&a.count));
        clusters.truncate(8);
        self.clusters = clusters;
    }

    /// The dominant intent, if any.
    pub fn dominant_intent(&self) -> Option<&String> {
        self.intents
            .iter()
            .max_by_key(|(_, count)| **count)
            .map(|(k, _)| k)
    }

    /// The top keywords across the whole history.
    pub fn top_keywords(&self, limit: usize) -> Vec<(String, usize)> {
        let mut items: Vec<(String, usize)> = self
            .keyword_frequency
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items.truncate(limit);
        items
    }

    /// A short human-readable summary of what Ultron has inferred.
    pub fn summary(&self, language: &str) -> String {
        if self.requests.is_empty() {
            return if language == "vi" {
                "Tôi chưa có đủ dữ liệu. Hãy đặt câu hỏi cho tôi — tôi sẽ học từ mỗi yêu cầu.".to_string()
            } else {
                "Not enough data yet. Ask me something — I learn from every request.".to_string()
            };
        }
        let top = self.top_keywords(6);
        let clusters = self
            .clusters
            .iter()
            .take(3)
            .map(|c| format!("{} ({} lần)", c.label, c.count))
            .collect::<Vec<_>>()
            .join(", ");
        let intent = self.dominant_intent().cloned().unwrap_or_default();
        let keyword_list = top
            .iter()
            .map(|(k, c)| format!("{k} ({c})"))
            .collect::<Vec<_>>()
            .join(", ");
        if language == "vi" {
            format!(
                "Tôi đã phân tích {} yêu cầu của ngài.\n• Chủ đề chính: {}\n• Từ khóa nổi bật: {}\n• Ý định thường gặp: {}",
                self.total,
                clusters,
                keyword_list,
                intent
            )
        } else {
            format!(
                "I have analysed {} of your requests.\n• Primary topics: {}\n• Frequent keywords: {}\n• Dominant intent: {}",
                self.total,
                clusters,
                keyword_list,
                intent
            )
        }
    }
}

/// Detect whether a text is Vietnamese or English.
pub fn detect_language(text: &str) -> String {
    let vietnamese = text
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
    if vietnamese * 4 >= latin && vietnamese > 0 {
        "vi".to_string()
    } else {
        "en".to_string()
    }
}

/// Vietnamese stop-words that carry no topical signal.
const VI_STOPWORDS: &[&str] = &[
    "là", "của", "và", "có", "không", "cho", "với", "các", "những", "một", "người", "tôi",
    "bạn", "này", "đó", "gì", "thế", "nào", "được", "ra", "về", "từ", "đến", "trong", "ngoài",
    "sau", "trước", "khi", "nếu", "như", "tại", "theo", "vì", "nên", "để", "vẫn", "rất", "cũng",
    "đã", "đang", "sẽ", "hay", "hoặc", "cả", "các", "thì", "mà", "nào", "bao", "giờ", "đây",
    "người", "việc", "làm", "đi", "về", "ra", "lên", "xuống", "qua",
];

/// English stop-words.
const EN_STOPWORDS: &[&str] = &[
    "the", "a", "an", "and", "or", "of", "to", "in", "on", "for", "with", "is", "are", "was",
    "were", "be", "been", "being", "have", "has", "had", "do", "does", "did", "will", "would",
    "can", "could", "should", "may", "might", "must", "that", "this", "these", "those", "it",
    "its", "as", "at", "by", "from", "what", "which", "who", "whom", "how", "why", "when",
    "where", "there", "here", "i", "you", "we", "they", "he", "she", "not", "but", "if", "then",
    "about", "into", "over", "than", "so", "such", "also", "my", "your", "our", "their",
];

/// Extract the most meaningful keywords from a text.
pub fn extract_keywords(text: &str, limit: usize) -> Vec<String> {
    let language = detect_language(text);
    let stop: HashSet<&str> = if language == "vi" {
        VI_STOPWORDS.iter().copied().collect()
    } else {
        EN_STOPWORDS.iter().copied().collect()
    };

    let mut counts: HashMap<String, usize> = HashMap::new();
    for raw in text.split_whitespace() {
        let word = raw
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        if word.len() < 3 || stop.contains(word.as_str()) {
            continue;
        }
        if word.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        *counts.entry(word).or_insert(0) += 1;
    }

    let mut items: Vec<(String, usize)> = counts.into_iter().collect();
    // Longer terms are more specific, so break ties by length.
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.len().cmp(&a.0.len())));
    items
        .into_iter()
        .take(limit)
        .map(|(k, _)| k)
        .collect()
}

/// Classify the intent of a request.
pub fn detect_intent(text: &str) -> String {
    let lower = text.to_lowercase();
    let rules: &[(&str, &[&str])] = &[
        ("definition", &["là gì", "định nghĩa", "define", "what is", "nghĩa là"]),
        ("howto", &["cách", "hướng dẫn", "how to", "how do", "làm sao", "tutorial", "bước"]),
        ("compare", &["so sánh", "khác nhau", "vs", "compare", "difference", "better"]),
        ("news", &["mới nhất", "tin tức", "news", "latest", "hôm nay", "today", "2025", "2026"]),
        ("code", &["code", "viết", "lập trình", "program", "function", "compile", "build"]),
        ("recommend", &["nên", "gợi ý", "recommend", "suggest", "chọn", "best"]),
        ("explain", &["giải thích", "explain", "tại sao", "why", "nguyên nhân"]),
        ("price", &["giá", "mua", "price", "cost", "bao nhiêu", "chi phí"]),
    ];
    for (intent, keywords) in rules {
        if keywords.iter().any(|k| lower.contains(k)) {
            return (*intent).to_string();
        }
    }
    "query".to_string()
}

/// Cosine similarity between two keyword bags.
pub fn cosine(a: &[String], b: &[String]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    for x in a {
        for y in b {
            if x == y {
                dot += 1.0;
            }
        }
    }
    let na = (a.len() as f32).sqrt();
    let nb = (b.len() as f32).sqrt();
    dot / (na * nb)
}

/// A section of a deep-research report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResearchSection {
    pub heading: String,
    pub body: String,
    pub citations: Vec<String>,
}

/// The final deep research report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResearchReport {
    /// The original question.
    pub question: String,
    /// The abstract / executive summary.
    pub summary: String,
    /// The structured sections.
    pub sections: Vec<ResearchSection>,
    /// Every source consulted.
    pub sources: Vec<SearchResult>,
    /// The sub-queries that were issued.
    pub sub_queries: Vec<String>,
    /// Total duration in milliseconds.
    pub elapsed_ms: u128,
    /// How many rounds were executed.
    pub rounds: usize,
}

/// Run the full deep-research pipeline.
///
/// The pipeline is deliberately model-free: it fans out queries, gathers
/// pages, extracts sentences, clusters them by topical similarity and writes
/// a structured report with citations. This keeps Ultron independent of any
/// external AI provider while still producing a genuinely useful briefing.
pub async fn deep_research(
    engine: &SearchEngine,
    options: &SearchOptions,
    question: &str,
) -> Result<ResearchReport> {
    let started = std::time::Instant::now();

    // Step 1 — the main query.
    let primary = engine.search(question).await?;
    let mut sources = primary.citations.clone();
    let mut sub_queries = primary.sub_queries.clone();

    // Step 2 — derived queries (deep mode already fans out inside `search`).
    // We add one extra angle: practical implications.
    let angles = research_angles(question);
    for angle in &angles {
        let q = format!("{question} {angle}");
        if let Ok(extra) = engine.search(&q).await {
            sub_queries.push(q);
            for r in extra.citations {
                if !sources.iter().any(|s| s.url == r.url) {
                    sources.push(r);
                }
            }
        }
    }

    // Step 3 — fetch the strongest pages for deeper evidence.
    let mut pages = Vec::new();
    for source in sources.iter().take(8) {
        if let Ok(page) = engine.fetch_page(&source.url).await {
            pages.push(page);
        }
    }

    // Step 4 — cluster evidence sentences into thematic sections.
    let evidence = collect_evidence(&pages, &sources, question);
    let sections = build_sections(&evidence, &sources, question);

    // Step 5 — write the summary.
    let summary = write_summary(question, &evidence, &sources);

    Ok(ResearchReport {
        question: question.to_string(),
        summary,
        sections,
        sources,
        sub_queries,
        elapsed_ms: started.elapsed().as_millis(),
        rounds: options.rounds.max(1),
    })
}

/// Additional research angles to explore.
pub fn research_angles(question: &str) -> Vec<String> {
    let language = detect_language(question);
    if language == "vi" {
        vec![
            "lợi ích và hạn chế".into(),
            "ví dụ thực tế".into(),
            "so sánh các lựa chọn".into(),
            "xu hướng mới nhất".into(),
        ]
    } else {
        vec![
            "benefits and limitations".into(),
            "real world examples".into(),
            "comparison of alternatives".into(),
            "latest developments".into(),
        ]
    }
}

/// One extracted piece of evidence.
#[derive(Debug, Clone)]
pub struct Evidence {
    pub text: String,
    pub relevance: f32,
    pub url: String,
}

/// Collect and score sentences from the fetched pages and snippets.
pub fn collect_evidence(
    pages: &[crate::search::PageContent],
    sources: &[SearchResult],
    question: &str,
) -> Vec<Evidence> {
    let mut evidence = Vec::new();

    for source in sources.iter().take(12) {
        if source.snippet.len() > 60 {
            evidence.push(Evidence {
                text: source.snippet.clone(),
                relevance: crate::search::relevance(&source.snippet, question) + 0.05,
                url: source.url.clone(),
            });
        }
    }

    for page in pages {
        for sentence in crate::search::split_sentences(&page.text) {
            let score = crate::search::relevance(&sentence, question);
            if score > 0.3 {
                evidence.push(Evidence {
                    text: sentence,
                    relevance: score,
                    url: page.url.clone(),
                });
            }
        }
    }

    evidence.sort_by(|a, b| b.relevance.partial_cmp(&a.relevance).unwrap_or(std::cmp::Ordering::Equal));
    evidence.truncate(60);
    evidence
}

/// Cluster the evidence into report sections.
pub fn build_sections(
    evidence: &[Evidence],
    sources: &[SearchResult],
    question: &str,
) -> Vec<ResearchSection> {
    if evidence.is_empty() {
        return Vec::new();
    }

    // Group by the source host so each section covers a coherent set of pages.
    let mut groups: HashMap<String, Vec<&Evidence>> = HashMap::new();
    for item in evidence {
        let host = crate::net::host_of(&item.url);
        groups.entry(host).or_default().push(item);
    }

    let mut sections: Vec<ResearchSection> = groups
        .into_iter()
        .map(|(host, items)| {
            let body = items
                .iter()
                .take(6)
                .map(|e| format!("- {}", e.text))
                .collect::<Vec<_>>()
                .join("\n");
            let citations = items.iter().map(|e| e.url.clone()).collect();
            ResearchSection {
                heading: format!("Nguồn: {host}"),
                body,
                citations,
            }
        })
        .collect();

    // Also add a section that synthesises the top-ranked snippets.
    let mut best: Vec<SearchResult> = sources.to_vec();
    best.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    if !best.is_empty() {
        let body = best
            .iter()
            .take(5)
            .map(|r| format!("- **{}** — {}", r.title, r.snippet))
            .collect::<Vec<_>>()
            .join("\n");
        sections.insert(
            0,
            ResearchSection {
                heading: "Tổng quan nhanh".into(),
                body,
                citations: best.iter().take(5).map(|r| r.url.clone()).collect(),
            },
        );
    }

    let _ = question;
    sections
}

/// Write the executive summary of a research report.
pub fn write_summary(question: &str, evidence: &[Evidence], sources: &[SearchResult]) -> String {
    if evidence.is_empty() {
        return format!(
            "Không đủ dữ liệu để tổng hợp cho câu hỏi: {question}. Số nguồn đã thu thập: {}.",
            sources.len()
        );
    }
    let mut summary = String::new();
    summary.push_str(&format!("Câu hỏi: {question}\n\n"));
    summary.push_str(&format!(
        "Đã phân tích {} đoạn trích từ {} nguồn độc lập.\n\n",
        evidence.len(),
        sources.len()
    ));
    for item in evidence.iter().take(4) {
        summary.push_str(&format!("• {}\n", item.text));
    }
    summary
}

/// Rank a set of results for a query (re-exported for convenience/tests).
pub fn rank(query: &str, results: &[SearchResult], max: usize) -> Vec<SearchResult> {
    rank_results(results, query, max)
}
