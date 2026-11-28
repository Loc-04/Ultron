//! Shared HTTP plumbing.
//!
//! Ultron must work as a *standalone* search engine: no API key, no paid
//! provider, no cloud AI agent. Everything below talks to public endpoints
//! that anybody may query, and every request is issued with a plain
//! user-agent so the servers treat Ultron as an ordinary browser.

use anyhow::{Context, Result};
use std::time::Duration;

/// Build the shared HTTP client used by every subsystem.
pub fn build_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(8))
        .pool_max_idle_per_host(8)
        .gzip(true)
        .brotli(true)
        .build()
        .context("failed to build HTTP client")
}

/// The user agent Ultron identifies itself with.
pub const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
     Chrome/126.0.0.0 Safari/537.36 Ultron/0.1 (personal assistant)";

/// Percent-encode a query string for use inside a URL path or query value.
pub fn encode(text: &str) -> String {
    urlencoding::encode(text).into_owned()
}

/// Decode HTML entities (`&amp;`, `&quot;`, `&#39;`, `&nbsp;`, numeric refs).
pub fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '&' {
            if let Some(end) = bytes[i..].iter().position(|c| *c == ';') {
                let entity: String = bytes[i + 1..i + end].iter().collect();
                let replacement = match entity.as_str() {
                    "amp" => Some("&".to_string()),
                    "lt" => Some("<".to_string()),
                    "gt" => Some(">".to_string()),
                    "quot" => Some("\"".to_string()),
                    "apos" => Some("'".to_string()),
                    "nbsp" => Some(" ".to_string()),
                    "hellip" => Some("…".to_string()),
                    "mdash" => Some("—".to_string()),
                    "ndash" => Some("–".to_string()),
                    "rsquo" => Some("’".to_string()),
                    "lsquo" => Some("‘".to_string()),
                    "ldquo" => Some("“".to_string()),
                    "rdquo" => Some("”".to_string()),
                    other => {
                        if let Some(hex) = other
                            .strip_prefix("#x")
                            .or_else(|| other.strip_prefix("#X"))
                        {
                            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                        } else {
                            other
                                .strip_prefix('#')
                                .and_then(|d| d.parse::<u32>().ok())
                                .and_then(char::from_u32)
                        }
                        .map(|c| c.to_string())
                    }
                };
                if let Some(rep) = replacement {
                    out.push_str(&rep);
                    i += end + 1;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Strip HTML tags from a fragment, turning it into plain text.
pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut skip_depth = 0usize;
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                skip_depth += 1;
            }
            '>' => {
                if in_tag {
                    skip_depth = skip_depth.saturating_sub(1);
                    if skip_depth == 0 {
                        in_tag = false;
                    }
                }
            }
            _ => {
                if !in_tag {
                    out.push(ch);
                }
            }
        }
    }
    decode_entities(&out)
}

/// Normalise whitespace in a plain-text string.
pub fn squash_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_string()
}

/// Turn arbitrary text into clean plain text suitable for display.
///
/// Search-engine snippets often carry structured-data residue (JSON-LD
/// blobs, breadcrumb trails, "translated by…" markers). Those fragments are
/// stripped here so the synthesiser never reads them out loud.
pub fn clean_text(html: &str) -> String {
    let stripped = strip_tags(html);
    let trimmed = squash_ws(&stripped);
    let trimmed = drop_json_residue(&trimmed);
    let trimmed = unescape_json(&trimmed);
    // The unescaping may reveal raw markup again — strip it a second time.
    let trimmed = squash_ws(&strip_tags(&trimmed));
    drop_breadcrumbs(&trimmed)
}

/// Decode `\uXXXX` / `\n` style escapes that survive HTML decoding.
fn unescape_json(text: &str) -> String {
    if !text.contains('\\') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('u') => {
                chars.next();
                let hex: String = chars.by_ref().take(4).collect();
                match u32::from_str_radix(&hex, 16) {
                    Ok(code) => {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    Err(_) => out.push_str(&format!("\\u{hex}")),
                }
            }
            Some('n') => {
                chars.next();
                out.push('\n');
            }
            Some('r') => {
                chars.next();
                out.push('\r');
            }
            Some('t') => {
                chars.next();
                out.push('\t');
            }
            Some('"') => {
                chars.next();
                out.push('"');
            }
            Some('\\') => {
                chars.next();
                out.push('\\');
            }
            _ => out.push('\\'),
        }
    }
    out
}

/// Remove breadcrumb / navigation trails such as `Trang chủ›Blog›Bài viết`.
fn drop_breadcrumbs(text: &str) -> String {
    const MARKERS: [char; 4] = ['›', '»', '⟩', '|'];
    let has_marker = MARKERS.iter().any(|m| text.contains(*m));
    if !has_marker {
        return text.to_string();
    }
    // Keep only the segment after the last marker.
    let cut = text
        .char_indices()
        .filter(|(_, c)| MARKERS.contains(c))
        .map(|(i, _)| i)
        .next_back();
    match cut {
        Some(i) => squash_ws(text[i + 1..].trim_start_matches([' ', '›', '»', '⟩'])),
        None => text.to_string(),
    }
}

/// Remove JSON-LD / structured-data fragments that leak into snippets.
fn drop_json_residue(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0i32;
    let mut in_json = false;
    for ch in text.chars() {
        if !in_json {
            if ch == '{' {
                in_json = true;
                depth = 1;
                continue;
            }
            out.push(ch);
        } else {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        in_json = false;
                    }
                }
                _ => {}
            }
        }
    }
    squash_ws(&out)
}

/// Extract the host name from a URL for display purposes.
pub fn host_of(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .trim_start_matches("www.")
        .to_string()
}
