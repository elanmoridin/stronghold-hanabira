//! /d-api/v1 dictionary endpoints: kanji (KANJIDIC), extract-kanji,
//! simple-vocabulary (JMdict), radical-info (kradfile + wikipedia radicals).
//!
//! Intentional divergence from legacy (documented in the Phase 4 report):
//! legacy crashes with an express 500 HTML page when a kanji's reading or
//! meaning list is a single value (xmltodict scalar) — `.filter is not a
//! function`. We instead treat a single value as a one-element list.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{err, err_status};
use super::{ApiResult, DApiState};

// ---------- /kanji/:character ----------------------------------------------

fn get_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// xmltodict scalar-or-list -> list (the legacy crash fix).
fn as_list(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Null => vec![],
        other => vec![other.clone()],
    }
}

/// formatKanjiData from main_server.js. Undefined-valued keys are omitted
/// (JSON.stringify semantics).
fn format_kanji_data(kanji: &Value) -> Result<Value, StatusCode> {
    let rmgroup = kanji
        .get("reading_meaning")
        .and_then(|rm| rm.get("rmgroup"));

    // legacy crashes (500) when reading/meaning exist but are not arrays;
    // single values are treated as one-element lists instead (documented
    // divergence: fixes the /kanji/娃-class crashes).
    let readings: Vec<Value> = match rmgroup.and_then(|g| g.get("reading")) {
        Some(reading) => as_list(reading)
            .iter()
            .filter(|r| {
                let t = get_str(r, "@r_type").unwrap_or("");
                t == "ja_on" || t == "ja_kun"
            })
            .map(|r| {
                json!({
                    "type": get_str(r, "@r_type").unwrap_or(""),
                    "value": get_str(r, "#text").unwrap_or(""),
                })
            })
            .collect(),
        None => vec![],
    };
    let meanings: Vec<Value> = match rmgroup.and_then(|g| g.get("meaning")) {
        Some(meaning) => as_list(meaning)
            .iter()
            .filter(|m| m.is_string())
            .cloned()
            .collect(),
        None => vec![],
    };

    // radicals: legacy maps over [rad_value] even when missing and crashes;
    // treat missing radical info as empty (same documented divergence).
    let radicals: Vec<Value> = match kanji.get("radical").and_then(|r| r.get("rad_value")) {
        Some(rad_value) => as_list(rad_value)
            .iter()
            .map(|rad| {
                json!({
                    "type": get_str(rad, "@rad_type").unwrap_or(""),
                    "value": get_str(rad, "#text").unwrap_or(""),
                })
            })
            .collect(),
        None => vec![],
    };

    let mut out = Map::new();
    out.insert(
        "literal".into(),
        kanji.get("literal").cloned().unwrap_or(Value::Null),
    );
    out.insert("readings".into(), Value::Array(readings));
    out.insert("meanings".into(), Value::Array(meanings));
    out.insert("radicals".into(), Value::Array(radicals));

    let misc = kanji.get("misc").cloned().unwrap_or(Value::Null);
    for (src, dst) in [
        ("stroke_count", "stroke_count"),
        ("grade", "grade"),
        ("jlpt", "jlpt_level"),
        ("freq", "frequency"),
    ] {
        if let Some(v) = misc.get(src) {
            if !v.is_null() {
                out.insert(dst.into(), v.clone());
            }
        }
    }

    let ucs = kanji
        .get("codepoint")
        .and_then(|c| c.get("cp_value"))
        .map(as_list)
        .and_then(|cps| {
            cps.iter()
                .find(|v| get_str(v, "@cp_type") == Some("ucs"))
                .and_then(|v| v.get("#text").cloned())
        });
    match ucs {
        Some(u) => {
            out.insert("unicode".into(), u);
        }
        None => {
            // legacy: cp_value.find(...)["#text"] on undefined -> TypeError -> 500
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    Ok(Value::Object(out))
}

pub async fn get_kanji(State(s): State<DApiState>, Path(character): Path<String>) -> ApiResult {
    // kanjiData.find(k => k.literal === character) — first row in doc order.
    let mut doc = kanji_doc(&s, &character).await?;
    if doc.is_none() && character.contains('%') {
        // legacy falls back to decodeURIComponent(character)
        if let Some(decoded) = percent_decode(&character) {
            doc = kanji_doc(&s, &decoded).await?;
        }
    }
    let Some(doc) = doc else {
        return Err(err_status(
            StatusCode::NOT_FOUND,
            json!({ "message": "Kanji not found" }),
        ));
    };
    match format_kanji_data(&doc) {
        Ok(v) => Ok((StatusCode::OK, Json(v))),
        Err(status) => Err(err_status(
            status,
            json!("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Error</title>\n</head>\n<body>\n<pre>Internal Server Error</pre>\n</body>\n</html>"),
        )),
    }
}

async fn kanji_doc(
    s: &DApiState,
    literal: &str,
) -> Result<Option<Value>, (StatusCode, Json<Value>)> {
    let doc = sqlx::query_scalar::<_, String>(
        "SELECT doc FROM kanjidic WHERE literal = ?1 ORDER BY id LIMIT 1",
    )
    .bind(literal)
    .fetch_optional(&s.ref_pool)
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "kanjidic query failed");
        err(StatusCode::INTERNAL_SERVER_ERROR, "db error")
    })?;
    match doc {
        None => Ok(None),
        Some(d) => Ok(serde_json::from_str(&d).ok()),
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let h = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16).ok()?;
            out.push(h);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_is_kanji_string_compare() {
        assert!(js_is_kanji("猫"));
        assert!(js_is_kanji("厚い"));
        assert!(!js_is_kanji("a"));
        assert!(!js_is_kanji("々"));
        assert!(!js_is_kanji("𠮷"));
        assert!(!js_is_kanji(""));
    }

    #[test]
    fn decode_uri_component() {
        assert_eq!(percent_decode("%E7%8C%AB").as_deref(), Some("猫"));
        assert_eq!(percent_decode("abc").as_deref(), Some("abc"));
        assert!(percent_decode("%E7%8C").is_none());
        assert!(percent_decode("%zz").is_none());
    }
}

// ---------- /extract-kanji --------------------------------------------------

#[derive(Deserialize)]
pub struct ExtractKanjiQuery {
    word: Option<String>,
}

fn is_extract_kanji(c: char) -> bool {
    ('\u{4e00}'..='\u{9faf}').contains(&c) || ('\u{3400}'..='\u{4dbf}').contains(&c)
}

pub async fn extract_kanji(
    State(_s): State<DApiState>,
    Query(q): Query<ExtractKanjiQuery>,
) -> ApiResult {
    let Some(word) = q.word else {
        return Err(err(StatusCode::BAD_REQUEST, "No word provided"));
    };
    if word.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "No word provided"));
    }
    let kanji: Vec<String> = word
        .chars()
        .filter(|&c| is_extract_kanji(c))
        .map(|c| c.to_string())
        .collect();
    Ok((StatusCode::OK, Json(json!({ "kanji": kanji }))))
}

// ---------- /simple-vocabulary/:expression ---------------------------------

pub async fn simple_vocabulary(
    State(s): State<DApiState>,
    Path(expression): Path<String>,
) -> ApiResult {
    // express already decoded the path param once; the handler calls
    // decodeURIComponent() again (outside its try -> URIError -> express 500).
    let expression = if expression.contains('%') {
        match percent_decode(&expression) {
            Some(d) => d,
            None => {
                return Err(err_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Error</title>\n</head>\n<body>\n<pre>URIError: URI malformed</pre>\n</body>\n</html>"),
                ));
            }
        }
    } else {
        expression
    };
    // JS slice(0, -1) works on UTF-16 code units.
    let mut units: Vec<u16> = expression.encode_utf16().collect();
    loop {
        let expr = String::from_utf16_lossy(&units);
        let row = sqlx::query_as::<_, (String, Option<String>, String)>(
            "SELECT expression, reading, meanings_json FROM jmdict WHERE expression = ?1 ORDER BY id LIMIT 1",
        )
        .bind(&expr)
        .fetch_optional(&s.ref_pool)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "jmdict query failed");
            err_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "message": "Internal Server Error" }),
            )
        })?;
        if let Some((expression, reading, meanings_json)) = row {
            let meanings: Value =
                serde_json::from_str(&meanings_json).unwrap_or(Value::Array(vec![]));
            return Ok((
                StatusCode::OK,
                Json(json!({
                    "englishTranslations": meanings,
                    "hiragana": reading.unwrap_or_default(),
                    "original": expression,
                })),
            ));
        }
        if units.is_empty() {
            return Err(err_status(
                StatusCode::NOT_FOUND,
                json!({ "message": "Word not found" }),
            ));
        }
        units.pop();
    }
}

// ---------- /radical-info ---------------------------------------------------

static KRADFILE: &str =
    include_str!("../../../backend/dictionary/radicals/kradfile_decoded_euc_jp.json");
static RADICALS_WIKIPEDIA: &str =
    include_str!("../../../backend/dictionary/radicals/radicals_wikipedia.json");

fn kradfile() -> &'static Map<String, Value> {
    use std::sync::OnceLock;
    static MAP: OnceLock<Map<String, Value>> = OnceLock::new();
    MAP.get_or_init(|| {
        serde_json::from_str::<Value>(KRADFILE)
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    })
}

fn radicals_wikipedia() -> &'static Map<String, Value> {
    use std::sync::OnceLock;
    static MAP: OnceLock<Map<String, Value>> = OnceLock::new();
    MAP.get_or_init(|| {
        serde_json::from_str::<Value>(RADICALS_WIKIPEDIA)
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    })
}

/// Legacy `isKanji(char)` compares whole JS strings lexicographically by
/// UTF-16 code units: `(s >= "\u4e00" && s <= "\u9faf") || (s >= "\u3400"
/// && s <= "\u4dbf")`. Multi-character strings such as "厚い" therefore pass
/// when their first unit is in range and the rest sorts below the bound.
fn js_is_kanji(s: &str) -> bool {
    let u: Vec<u16> = s.encode_utf16().collect();
    let between =
        |lo: u16, hi: u16| u.as_slice() >= [lo].as_slice() && u.as_slice() <= [hi].as_slice();
    between(0x4e00, 0x9faf) || between(0x3400, 0x4dbf)
}

pub async fn radical_info(State(_s): State<DApiState>, body: Json<Value>) -> ApiResult {
    let kanji_list = body.get("kanjiList").cloned().unwrap_or(Value::Null);
    let items: Vec<Value> = match &kanji_list {
        Value::String(s) => s.chars().map(|c| json!(c.to_string())).collect(),
        Value::Array(a) => a.clone(),
        _ => vec![],
    };
    if items.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "A non-empty array or string of kanji characters is required",
        ));
    }

    let krad = kradfile();
    let wiki = radicals_wikipedia();
    let response: Vec<Value> = items
        .iter()
        .map(|kanji| {
            let k = kanji.as_str().unwrap_or("");
            if !js_is_kanji(k) {
                return json!({ "kanji": kanji, "error": "Invalid kanji character" });
            }
            let Some(radicals) = krad.get(k).and_then(Value::as_array) else {
                return json!({ "kanji": kanji, "error": "Kanji not found" });
            };
            let details: Vec<Value> = radicals
                .iter()
                .map(|r| {
                    let r = r.as_str().unwrap_or("");
                    json!({
                        "meaning": wiki.get(r).cloned().unwrap_or(json!("Meaning not found")),
                        "radical": r,
                    })
                })
                .collect();
            json!({ "kanji": kanji, "radicals": details })
        })
        .collect();
    Ok((StatusCode::OK, Json(Value::Array(response))))
}
