//! /get-transcript — port of youtube-transcript 1.2.1 fetchTranscript +
//! he.decode on each text. Best effort: YouTube changes its page often; the
//! live legacy oracle currently returns an empty transcript list.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::OnceLock;

use super::{text_response, DApiState};

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_4) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/85.0.4183.83 Safari/537.36,gzip(gfe)";

#[derive(Deserialize)]
pub struct TranscriptQuery {
    url: Option<String>,
    lang: Option<String>,
}

fn re_youtube() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:youtube\.com/(?:[^/]+/.+/|(?:v|e(?:mbed)?)/|.*[?&]v=)|youtu\.be/)([^"&?/\s]{11})"#)
            .expect("regex")
    })
}

fn re_xml() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"<text start="([^"]*)" dur="([^"]*)">([^<]*)</text>"#).expect("regex")
    })
}

/// YouTube video ids are exactly 11 of `[A-Za-z0-9_-]`.
fn valid_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// retrieveVideoId: 11 UTF-16 units -> as-is, else regex capture.
/// Hardened vs legacy: the id must be `[A-Za-z0-9_-]{11}` so nothing a caller
/// sends can alter the fixed `https://www.youtube.com/watch?v=` request.
fn video_id(v: &str) -> Option<String> {
    let id = if v.encode_utf16().count() == 11 {
        v.to_string()
    } else {
        re_youtube().captures(v)?.get(1)?.as_str().to_string()
    };
    valid_id(&id).then_some(id)
}

/// SSRF guard: the caption track URL comes from YouTube's page; only follow it
/// if it is https on youtube.com (no userinfo tricks, no other hosts).
fn caption_url_ok(u: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(u) else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(url.host_str(), Some(h) if h == "youtube.com" || h.ends_with(".youtube.com"))
}

/// Minimal `he.decode`: numeric references + the named entities YouTube emits.
pub fn html_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let Some(semi) = tail[..tail.len().min(12)].find(';') else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..semi];
        let decoded = if let Some(num) = ent.strip_prefix('#') {
            let cp = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                num.parse::<u32>().ok()
            };
            cp.map(|c| char::from_u32(c).unwrap_or('\u{fffd}'))
        } else {
            match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => None,
            }
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// JS parseFloat -> JSON number (NaN -> null, as JSON.stringify does).
fn js_float(s: &str) -> Value {
    s.trim()
        .parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

async fn fetch_transcript(s: &DApiState, url: &str, lang: &str) -> Result<Vec<Value>, ()> {
    let id = video_id(url).ok_or(())?;
    let page = s
        .http
        .get(format!("https://www.youtube.com/watch?v={id}"))
        .header("Accept-Language", lang)
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|_| ())?
        .text()
        .await
        .map_err(|_| ())?;
    let mut parts = page.splitn(2, "\"captions\":");
    let _ = parts.next();
    let after = parts.next().ok_or(())?;
    let json_part = after
        .split(",\"videoDetails")
        .next()
        .unwrap_or("")
        .replacen('\n', "", 1);
    let captions: Value = serde_json::from_str(&json_part).map_err(|_| ())?;
    let tracks = captions
        .get("playerCaptionsTracklistRenderer")
        .and_then(|c| c.get("captionTracks"))
        .and_then(Value::as_array)
        .ok_or(())?;
    let track = tracks
        .iter()
        .find(|t| t.get("languageCode").and_then(Value::as_str) == Some(lang))
        .ok_or(())?;
    let base = track.get("baseUrl").and_then(Value::as_str).ok_or(())?;
    if !caption_url_ok(base) {
        return Err(());
    }
    let resp = s
        .http
        .get(base)
        .header("Accept-Language", lang)
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|_| ())?;
    if !resp.status().is_success() {
        return Err(());
    }
    let body = resp.text().await.map_err(|_| ())?;
    Ok(re_xml()
        .captures_iter(&body)
        .map(|c| {
            json!({
                "text": html_decode(&c[3]),
                "duration": js_float(&c[2]),
                "offset": js_float(&c[1]),
                "lang": lang,
            })
        })
        .collect())
}

pub async fn get_transcript(
    State(s): State<DApiState>,
    Query(q): Query<TranscriptQuery>,
) -> Response {
    let url = match q.url {
        Some(u) if !u.is_empty() => u,
        _ => {
            return text_response(
                StatusCode::BAD_REQUEST,
                "Missing video URL parameter".into(),
            )
        }
    };
    let lang = q
        .lang
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "ja".into());
    match fetch_transcript(&s, &url, &lang).await {
        Ok(t) => (
            StatusCode::OK,
            Json(json!({ "status": "success", "transcript": t })),
        )
            .into_response(),
        Err(()) => text_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Error fetching transcript".into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(video_id("mjzZ5i9i2rY").as_deref(), Some("mjzZ5i9i2rY"));
        assert_eq!(
            video_id("https://www.youtube.com/watch?v=mjzZ5i9i2rY").as_deref(),
            Some("mjzZ5i9i2rY")
        );
        assert_eq!(
            video_id("https://youtu.be/mjzZ5i9i2rY").as_deref(),
            Some("mjzZ5i9i2rY")
        );
        assert!(video_id("nope").is_none());
        // 11 chars but not an id: rejected (could otherwise inject into the URL)
        assert!(video_id("a#@evil.com").is_none());
        assert!(video_id("../../x?y=1").is_none());
        assert!(video_id("ab&list=xyz").is_none());
    }

    #[test]
    fn caption_url_guard() {
        assert!(caption_url_ok(
            "https://www.youtube.com/api/timedtext?v=x&lang=ja"
        ));
        assert!(caption_url_ok("https://youtube.com/api/timedtext"));
        assert!(!caption_url_ok("http://www.youtube.com/api/timedtext"));
        assert!(!caption_url_ok("https://evil.com/?youtube.com"));
        assert!(!caption_url_ok("https://www.youtube.com.evil.com/x"));
        assert!(!caption_url_ok("https://www.youtube.com@169.254.169.254/x"));
        assert!(!caption_url_ok("https://www.youtube.com:8443/x"));
        assert!(!caption_url_ok("https://127.0.0.1/x"));
        assert!(!caption_url_ok("file:///etc/passwd"));
    }

    #[test]
    fn decode() {
        assert_eq!(html_decode("It&amp;#39;s"), "It&#39;s");
        assert_eq!(html_decode("I&#39;m &lt;b&gt; &#x41; & x"), "I'm <b> A & x");
    }
}
