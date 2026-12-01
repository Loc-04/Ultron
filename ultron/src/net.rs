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
///
/// # Why the *contents* of some tags are dropped
///
/// A tag is not only its brackets: `<script>`, `<style>` and `<noscript>`
/// carry **text that is not prose**. Stripping the brackets while keeping
/// the body would pour a whole stylesheet and a whole script into the
/// corpus, where the chunker would treat it as sentences and the search
/// would happily return CSS selectors.
///
/// So those elements are removed *entirely*, content included. Everything
/// else keeps its text.
pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut skip_depth = 0usize;
    // The name of the element whose content is currently being dropped.
    let mut dropping: Option<String> = None;
    // The depth of the nested elements inside the dropped element.
    let mut drop_depth = 0usize;

    let chars: Vec<char> = html.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];

        if ch == '<' {
            // Read the tag name, if this is a tag at all.
            let mut j = i + 1;
            // A closing tag starts with a slash, which is not part of the
            // name and has to be skipped before the name is read.
            let is_closing = j < chars.len() && chars[j] == '/';
            if is_closing {
                j += 1;
            }
            let mut name = String::new();
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '-') {
                name.push(chars[j]);
                j += 1;
            }
            let lower = name.to_ascii_lowercase();

            // Does this tag open or close an element whose content is dropped?
            let drops = matches!(lower.as_str(), "script" | "style" | "noscript");

            if dropping.is_some() {
                // Inside a dropped element: track the nesting depth.
                if drops {
                    if is_closing {
                        drop_depth = drop_depth.saturating_sub(1);
                        if drop_depth == 0 {
                            dropping = None;
                        }
                    } else {
                        drop_depth += 1;
                    }
                }
                // Skip the whole tag.
                while i < chars.len() && chars[i] != '>' {
                    i += 1;
                }
                i += 1;
                continue;
            }

            if drops && !is_closing {
                dropping = Some(lower);
                drop_depth = 1;
                while i < chars.len() && chars[i] != '>' {
                    i += 1;
                }
                i += 1;
                continue;
            }

            in_tag = true;
            skip_depth += 1;
        } else if ch == '>' {
            if in_tag {
                skip_depth = skip_depth.saturating_sub(1);
                if skip_depth == 0 {
                    in_tag = false;
                }
            }
        } else {
            if !in_tag && dropping.is_none() {
                out.push(ch);
            }
        }
        i += 1;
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

/// Remove breadcrumb / navigation trails such as `Home › Blog › Post`.
///
/// # Why the cut has to be careful
///
/// The markers are **multi-byte** characters: `›` is three bytes in UTF-8,
/// `»` and `⟩` are three as well. Slicing at `index + 1` — the byte after
/// the marker — lands *inside* the character and panics with *"not a char
/// boundary"*. A single page with a breadcrumb trail is enough to crash the
/// whole application.
///
/// The cut therefore has to be made at the *character* boundary that follows
/// the marker, not at a fixed byte offset.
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
        Some(i) => {
            // `i` is the byte index of the marker; the segment starts after
            // the *whole* character.
            let after = i + text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            squash_ws(text[after..].trim_start_matches([' ', '›', '»', '⟩']))
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_body_never_reaches_the_text() {
        // The corpus is built from this text, and the chunker treats
        // whatever it receives as prose. A stylesheet that leaks in becomes
        // a corpus unit, and a search then returns CSS selectors.
        let html = r#"
            <html>
            <head>
            <style>.mw-parser-output .skin-minerva { color: #fff; }</style>
            <script>function setVisitId(id) { window.digitalData = id; }</script>
            </head>
            <body><p>The actual article text lives here.</p></body>
            </html>
        "#;

        let text = strip_tags(html);
        assert!(text.contains("The actual article text lives here."));
        assert!(
            !text.contains("mw-parser-output"),
            "the stylesheet must not survive: {text}"
        );
        assert!(
            !text.contains("setVisitId"),
            "the script must not survive: {text}"
        );
    }

    #[test]
    fn a_nested_script_tag_is_still_dropped_entirely() {
        let html = "<script>if (a < b) { x('<p>not text</p>'); }</script><p>real</p>";
        let text = strip_tags(html);
        assert!(text.contains("real"));
        assert!(!text.contains("not text"), "{text}");
    }

    #[test]
    fn a_noscript_fallback_is_dropped() {
        let html = "<noscript>Please enable JavaScript</noscript><p>real</p>";
        let text = strip_tags(html);
        assert!(text.contains("real"));
        assert!(!text.contains("enable JavaScript"), "{text}");
    }

    #[test]
    fn ordinary_tags_keep_their_text() {
        let html = "<p>Hello <b>world</b> and <a href=\"https://x.test\">a link</a>.</p>";
        let text = strip_tags(html);
        assert!(text.contains("Hello"));
        assert!(text.contains("world"));
        assert!(text.contains("a link"));
    }

    #[test]
    fn the_word_script_inside_a_sentence_is_kept() {
        let html = "<p>The script language is designed to be small.</p>";
        let text = strip_tags(html);
        assert!(text.contains("script language"), "{text}");
    }

    #[test]
    fn a_breadcrumb_with_a_multi_byte_marker_does_not_panic() {
        // `›`, `»` and `⟩` are three bytes each. Cutting the string at
        // "the byte after the marker" lands inside the character and
        // panics — a single page with a breadcrumb trail was enough to
        // crash the application.
        for marker in ['›', '»', '⟩'] {
            let html = format!("<p>Home {marker} Blog {marker} The actual article text.</p>");
            let text = clean_text(&html);
            assert!(
                text.contains("The actual article text"),
                "the marker {marker:?} broke the text: {text}"
            );
        }
    }

    #[test]
    fn a_breadcrumb_marker_at_the_end_of_the_text_is_handled() {
        // The breadcrumb *is* the whole text here, so the result is empty.
        // What matters is that it does not panic.
        let text = clean_text("<p>Home › Blog ›</p>");
        assert_eq!(text, "");
    }

    #[test]
    fn a_long_text_ending_in_a_multi_byte_marker_is_handled() {
        let filler = "lorem ipsum dolor sit amet ".repeat(500);
        let html = format!("<p>{filler}⟩ rest of the article.</p>");
        let text = clean_text(&html);
        assert!(text.contains("rest of the article"), "{}", &text[..text.len().min(80)]);
    }
}
