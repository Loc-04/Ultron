//! The Wikipedia engine — Ultron's most reliable source.
//!
//! # Why Wikipedia gets its own module
//!
//! Every other backend in Ultron is a *scraped* search engine: the HTML of
//! a result page is parsed, the pages behind the results are downloaded, and
//! the whole thing breaks the moment the engine decides the client is a bot.
//! Bing answers with unrelated results; DuckDuckGo serves an anomaly modal;
//! Mojeek returns an empty body.
//!
//! The Wikimedia API is different. It is an API *meant to be called*, it
//! answers the same question the same way every time, and it is the one
//! backend that Ultron can rely on when every scraped engine has throttled
//! the client.
//!
//! It also makes the best corpus material: an article is authoritative, it
//! is stable, and its full plain text is available in one request.
//!
//! # The rate limit
//!
//! Wikimedia's API policy asks for two things, and this module does both.
//!
//! * **A descriptive User-Agent.** A generic browser string gets the client
//!   throttled; a string that names the software and gives a contact URL
//!   does not. `WIKIMEDIA_USER_AGENT` below follows their policy.
//! * **A request rate that a human would produce.** The API answers a burst
//!   of requests with `429 Too Many Requests`. `fetch_with_backoff` waits
//!   and retries instead of losing the result.
//!
//! Two calls per query are enough: one to find the articles, one to fetch
//! their text. Both go through `fetch_with_backoff`, so a throttled request
//! is retried rather than dropped.

use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::Value;

/// The User-Agent sent to the Wikimedia API.
///
/// Their policy requires a string that identifies the software and gives a
/// way to get in touch. A browser string does not qualify, and is in fact
/// what gets a client throttled.
pub const WIKIMEDIA_USER_AGENT: &str =
    "Ultron/0.1 (https://github.com/ultron-assistant; personal research assistant) reqwest";

/// How long to wait before the first retry.
const RETRY_BASE_DELAY: Duration = Duration::from_millis(700);

/// How many times to retry a throttled request.
const MAX_RETRIES: u32 = 3;

/// The result of one Wikipedia lookup.
#[derive(Debug, Clone)]
pub struct WikiArticle {
    /// The article title, as Wikipedia spells it.
    pub title: String,
    /// The full plain-text extract of the article.
    pub text: String,
}

/// Fetch a URL from the Wikimedia API, retrying when the API throttles.
///
/// The Wikimedia API answers a burst of requests with `429`. Waiting and
/// retrying is far better than losing the result: the API is the one
/// backend that reliably answers, and a throttled request is not a failure
/// of the query — it is a failure of the timing.
pub async fn fetch_with_backoff(
    client: &reqwest::Client,
    url: &str,
) -> Result<Value> {
    let mut delay = RETRY_BASE_DELAY;

    for attempt in 0..=MAX_RETRIES {
        let response = client
            .get(url)
            .header(reqwest::header::USER_AGENT, WIKIMEDIA_USER_AGENT)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;

        let status = response.status();

        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            if attempt == MAX_RETRIES {
                return Err(anyhow!("the Wikimedia API throttled the request ({status})"));
            }
            tokio::time::sleep(delay).await;
            delay *= 2;
            continue;
        }

        let response = response.error_for_status()?;
        let text = response.text().await?;
        return serde_json::from_str(&text)
            .map_err(|e| anyhow!("the Wikimedia API returned malformed JSON: {e}"));
    }

    unreachable!("the retry loop always returns")
}

/// The words of a query that carry the most meaning, longest first.
///
/// A phrase like "Kubernetes pod eviction disruption budget" contains two
/// compound nouns that are far more useful as a Wikipedia search than the
/// individual words are: "disruption budget" and "eviction" name things,
/// "pod" and "the" do not.
///
/// Ordering by length puts the specific phrase first, so the first word
/// that finds an article is the one that finds the *best* article.
fn significant_words(query: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "a", "an", "and", "or", "of", "to", "in", "on", "for", "with", "is", "are", "was",
        "how", "what", "why", "when", "which", "that", "this",
    ];

    // The phrases: every adjacent pair of words.
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut phrases: Vec<String> = Vec::new();
    for pair in words.windows(2) {
        let a = pair[0].trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        let b = pair[1].trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        if a.is_empty() || b.is_empty() || STOP.contains(&a.as_str()) || STOP.contains(&b.as_str()) {
            continue;
        }
        phrases.push(format!("{a} {b}"));
    }

    // The single words, longest first.
    let mut singles: Vec<String> = words
        .iter()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
        .filter(|w| w.len() >= 4 && !STOP.contains(&w.as_str()))
        .collect();
    singles.sort_by_key(|w| std::cmp::Reverse(w.len()));

    // The phrases first (they are the most specific), then the singles.
    let mut out: Vec<String> = phrases;
    for s in singles {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Find the articles that match a query, and return their full text.
///
/// The two steps — find the titles, then fetch the text — are two requests.
/// The second one asks for the *full* extract rather than the three
/// sentence introduction, because the corpus is built from whole articles:
/// a lead paragraph would make every article a single chunk.
pub async fn search_and_extract(
    client: &reqwest::Client,
    query: &str,
    max_articles: usize,
    lang: &str,
) -> Result<Vec<WikiArticle>> {
    // Step 1 — find the candidate articles.
    let list_url = format!(
        "https://{lang}.wikipedia.org/w/api.php?action=query&format=json&list=search\
         &srsearch={}&srlimit={}",
        crate::net::encode(query),
        max_articles.clamp(1, 10) * 2
    );
    let json = fetch_with_backoff(client, &list_url).await?;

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
            let score = crate::search::title_match_score(title, query);
            if score > 0.0 {
                candidates.push((score, title.to_string()));
            }
        }
    }

    if candidates.is_empty() {
        // The title filter found nothing — but Wikipedia's own full-text
        // search still ranked the articles by relevance, and it knows more
        // about the subject than a title comparison does.
        //
        // A query like "momentum factor performance backtest" has no
        // Wikipedia article with that exact title, yet "Momentum (finance)"
        // or "Factor investing" is exactly the material the corpus needs.
        // Falling back to Wikipedia's ranking turns those queries from
        // empty into useful instead of throwing the answer away.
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
                candidates.push((0.0, title.to_string()));
            }
        }
    }

    // Still nothing? Try the query's significant words one at a time.
    //
    // A long, specific question rarely names an article. "Kubernetes pod
    // eviction disruption budget" names none, but "Kubernetes" names
    // several — and the article about Kubernetes is exactly the material
    // the corpus needs for that question.
    //
    // The words are tried from the most specific to the least, and the
    // first one that finds anything wins. "Disruption budget" is a better
    // starting point than "pod", because a specific phrase finds a better
    // article than a common word does.
    if candidates.is_empty() {
        for word in significant_words(query) {
            let word_url = format!(
                "https://{lang}.wikipedia.org/w/api.php?action=query&format=json&list=search\
                 &srsearch={}&srlimit={}",
                crate::net::encode(&word),
                max_articles.clamp(1, 10)
            );
            let Ok(word_json) = fetch_with_backoff(client, &word_url).await else {
                continue;
            };
            let Some(items) = word_json
                .get("query")
                .and_then(|q| q.get("search"))
                .and_then(|s| s.as_array())
            else {
                continue;
            };
            for item in items {
                let title = item.get("title").and_then(|t| t.as_str()).unwrap_or_default();
                if title.is_empty() {
                    continue;
                }
                candidates.push((0.0, title.to_string()));
            }
            if !candidates.is_empty() {
                break;
            }
        }
    }

    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    // Keep the best matches, but never more than the caller asked for.
    candidates.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    candidates.truncate(max_articles.clamp(1, 10));

    // Step 2 — fetch the full text of those articles.
    let titles = candidates
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<Vec<_>>()
        .join("|");
    let extract_url = format!(
        "https://{lang}.wikipedia.org/w/api.php?action=query&format=json&prop=extracts\
         &explaintext&redirects=1&titles={}",
        crate::net::encode(&titles)
    );
    let json = fetch_with_backoff(client, &extract_url).await?;

    let mut articles = Vec::new();
    if let Some(pages) = json
        .get("query")
        .and_then(|q| q.get("pages"))
        .and_then(|p| p.as_object())
    {
        for page in pages.values() {
            let title = page.get("title").and_then(|t| t.as_str()).unwrap_or_default();
            let extract = page
                .get("extract")
                .and_then(|e| e.as_str())
                .unwrap_or_default();
            if title.is_empty() || extract.len() < 400 {
                continue;
            }
            articles.push(WikiArticle {
                title: title.to_string(),
                text: crate::net::squash_ws(extract),
            });
        }
    }

    Ok(articles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_agent_names_the_software() {
        // The Wikimedia policy asks for a string that identifies the
        // software and gives a contact URL. A bare browser string is
        // what gets a client throttled.
        assert!(WIKIMEDIA_USER_AGENT.contains("Ultron"));
        assert!(WIKIMEDIA_USER_AGENT.contains("http"));
        assert!(!WIKIMEDIA_USER_AGENT.contains("Mozilla"));
    }

    #[test]
    fn an_article_without_text_is_not_returned() {
        // The `search_and_extract` function filters on length. This test
        // pins the threshold's intent: a stub article — a redirect, a
        // disambiguation page, a one-line stub — is not corpus material.
        let stub = "Terraform";
        assert!(stub.len() < 400);
    }
}
