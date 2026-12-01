//! Dictionary / NLP API (`/d-api/v1`) — Rust port of
//! backend/dictionary/main_server.js.
//!
//! - parse, parse-json, parse-simple, parse-split: MeCab+JUMANDIC emulation on
//!   lindera's embedded jumandic (see `mecab.rs`).
//! - convert/*: kuroshiro 1.x + kuromoji emulation on lindera's embedded ipadic
//!   (see `kuroshiro.rs`, `romaji.rs`).
//! - kanji, extract-kanji, simple-vocabulary, radical-info: reference.db tables
//!   built by hanabira-build-reference (see `dict.rs`).
//! - AI endpoints (OpenAI-compatible) + deepl-translate: `ai.rs`.
//! - get-transcript: `transcript.rs`.
//!
//! Intentional divergences from legacy (all listed in the Phase 4 report):
//! - /kanji single-value reading/meaning no longer crashes (`dict.rs`).
//! - /audio/:filename rejects path traversal (404) instead of serving it.
//! - Uncaught express throws (500 + stack-trace HTML) become a short 500 HTML.

mod ai;
mod dict;
mod jumandic_patch;
mod kuroshiro;
mod mecab;
mod romaji;
mod romaji_table;
mod transcript;

use std::{path::PathBuf, sync::OnceLock};

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use lindera::{dictionary::load_dictionary, mode::Mode, segmenter::Segmenter};
use serde_json::{json, Value};
use sqlx::SqlitePool;

pub use ai::AiConfig;

#[derive(Clone)]
pub struct DApiState {
    /// reference.db (read-only): jmdict, kanjidic.
    pub ref_pool: SqlitePool,
    /// app db: AI call counter (migration 0003).
    pub pool: SqlitePool,
    pub ai: std::sync::Arc<ai::Ai>,
    pub http: reqwest::Client,
    pub audio_dir: PathBuf,
}

impl DApiState {
    /// `audio_dir` is the jitendex audio dir (config: HANABIRA_JITENDEX_AUDIO_DIR,
    /// default `<HANABIRA_AUDIO_DIR>/jitendex_audio`).
    pub fn new(
        pool: SqlitePool,
        ref_pool: SqlitePool,
        ai_config: AiConfig,
        audio_dir: PathBuf,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            // Outbound hosts are fixed (YouTube, DeepL, configured OpenAI
            // base); never follow a redirect somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client");
        Self {
            ref_pool,
            pool,
            ai: std::sync::Arc::new(ai::Ai::new(ai_config)),
            http,
            audio_dir,
        }
    }
}

pub(crate) type ApiResult = Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)>;

pub(crate) fn err(status: StatusCode, msg: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": msg })))
}

pub(crate) fn err_status(status: StatusCode, body: Value) -> (StatusCode, Json<Value>) {
    (status, Json(body))
}

// ---------- tokenizers (built once) -----------------------------------------

pub struct Tokenizers {
    /// MeCab + JUMANDIC replacement.
    pub juman: Segmenter,
    /// kuromoji (IPADIC) replacement.
    pub ipa: Segmenter,
}

static TOKENIZERS: OnceLock<Tokenizers> = OnceLock::new();

/// Load both embedded dictionaries. Called once at startup (main) so the
/// first request does not pay the cost; later calls are free.
pub fn tokenizers() -> &'static Tokenizers {
    TOKENIZERS.get_or_init(|| {
        let juman = load_dictionary("embedded://jumandic").expect("embedded jumandic");
        let ipa = load_dictionary("embedded://ipadic").expect("embedded ipadic");
        Tokenizers {
            juman: Segmenter::new(Mode::Normal, juman, None),
            ipa: Segmenter::new(Mode::Normal, ipa, None).keep_whitespace(true),
        }
    })
}

/// Run CPU-bound tokenization off the async runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("blocking task")
}

// ---------- shared response helpers -----------------------------------------

/// Stand-in for express' default error handler page (uncaught throw).
pub(crate) fn express_500() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Error</title>\n</head>\n<body>\n<pre>Internal Server Error</pre>\n</body>\n</html>\n",
    )
        .into_response()
}

pub(crate) fn text_response(status: StatusCode, body: String) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response()
}

/// express.json(): JSON content-type bodies are parsed (invalid -> 400),
/// anything else leaves req.body = {}.
#[allow(clippy::result_large_err)] // mirrors axum handler return types
pub(crate) fn parse_body(headers: &HeaderMap, bytes: &Bytes) -> Result<Value, Response> {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| ct.to_ascii_lowercase().contains("json"))
        .unwrap_or(false);
    if !is_json || bytes.is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_slice::<Value>(bytes) {
        // body-parser strict mode: only objects and arrays are accepted
        Ok(v @ (Value::Object(_) | Value::Array(_))) => Ok(v),
        _ => Err(text_response(
            StatusCode::BAD_REQUEST,
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Error</title>\n</head>\n<body>\n<pre>SyntaxError: Bad Request</pre>\n</body>\n</html>\n".into(),
        )),
    }
}

/// JS truthiness of a JSON value (`undefined` = None).
pub(crate) fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// JS `.length` for strings (UTF-16 units) and arrays; `undefined` otherwise.
pub(crate) fn js_length(v: &Value) -> Option<usize> {
    match v {
        Value::String(s) => Some(s.encode_utf16().count()),
        Value::Array(a) => Some(a.len()),
        _ => None,
    }
}

// ---------- router -------------------------------------------------------------

pub fn router(state: DApiState) -> Router {
    Router::new()
        .route("/d-api/v1/parse", post(parse))
        .route("/d-api/v1/parse-json", post(parse_json))
        .route("/d-api/v1/parse-simple", post(parse_simple))
        .route("/d-api/v1/parse-split", post(parse_split))
        .route("/d-api/v1/deepl-translate", post(ai::deepl_translate))
        .route("/d-api/v1/convert/hiragana", post(convert_hiragana))
        .route("/d-api/v1/convert/katakana", post(convert_katakana))
        .route("/d-api/v1/convert/romaji", post(convert_romaji))
        .route("/d-api/v1/convert/okurigana", post(convert_okurigana))
        .route("/d-api/v1/convert/furigana", post(convert_furigana))
        .route("/d-api/v1/convert/all", post(convert_all))
        .route("/d-api/v1/kanji/{character}", get(dict::get_kanji))
        .route("/d-api/v1/extract-kanji", get(dict::extract_kanji))
        .route(
            "/d-api/v1/simple-vocabulary/{expression}",
            get(dict::simple_vocabulary),
        )
        .route("/d-api/v1/radical-info", post(dict::radical_info))
        .route("/d-api/v1/grammar", post(ai::grammar))
        .route("/d-api/v1/translate", post(ai::translate))
        .route(
            "/d-api/v1/translate-side-by-side",
            post(ai::translate_side_by_side),
        )
        .route("/d-api/v1/summary", post(ai::summary))
        .route("/d-api/v1/sentiment", post(ai::sentiment))
        .route("/d-api/v1/verb-conjugation", post(ai::verb_conjugation))
        .route("/d-api/v1/word-similarity", post(ai::word_similarity))
        .route("/d-api/v1/synonyms", post(ai::synonyms))
        .route("/d-api/v1/antonyms", post(ai::antonyms))
        .route("/d-api/v1/hypernyms", post(ai::hypernyms))
        .route("/d-api/v1/hyponyms", post(ai::hyponyms))
        .route("/d-api/v1/collocations", post(ai::collocations))
        .route("/d-api/v1/part-of-speech", post(ai::part_of_speech))
        .route("/d-api/v1/idioms", post(ai::idioms))
        .route(
            "/d-api/v1/pronounciation-similarity",
            post(ai::pronounciation_similarity),
        )
        .route("/d-api/v1/metrics", get(ai::metrics))
        .route("/d-api/v1/parse-tree", post(ai::parse_tree))
        .route("/d-api/v1/get-transcript", get(transcript::get_transcript))
        .route("/d-api/v1/audio/{filename}", get(audio))
        .with_state(state)
}

// ---------- MeCab endpoints ------------------------------------------------------

#[derive(Clone, Copy)]
enum ParseKind {
    Words,
    Json,
    Simple,
}

async fn parse_common(headers: HeaderMap, bytes: Bytes, kind: ParseKind) -> Response {
    let body = match parse_body(&headers, &bytes) {
        Ok(b) => b,
        Err(r) => return r,
    };
    // mecab-async: String(text) is shell-quoted; objects/arrays crash it.
    let Some(text) = mecab::body_text(&body) else {
        return express_500();
    };
    let rows = blocking(move || mecab::mecab_rows(&tokenizers().juman, &text)).await;
    let payload = match kind {
        ParseKind::Words => mecab::parse_payload(&rows),
        ParseKind::Json => mecab::parse_json_payload(&rows),
        ParseKind::Simple => mecab::parse_simple_payload(&rows),
    };
    (StatusCode::OK, Json(payload)).into_response()
}

async fn parse(headers: HeaderMap, bytes: Bytes) -> Response {
    parse_common(headers, bytes, ParseKind::Words).await
}

async fn parse_json(headers: HeaderMap, bytes: Bytes) -> Response {
    parse_common(headers, bytes, ParseKind::Json).await
}

async fn parse_simple(headers: HeaderMap, bytes: Bytes) -> Response {
    parse_common(headers, bytes, ParseKind::Simple).await
}

async fn parse_split(headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match parse_body(&headers, &bytes) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let lyrics = match body.get("mode").and_then(Value::as_str) {
        Some("lyrics") => true,
        Some("book") => false,
        _ => {
            return err(
                StatusCode::BAD_REQUEST,
                "Invalid mode. Choose either 'lyrics' or 'book'.",
            )
            .into_response()
        }
    };
    // parseText*: text.length / text.split on a non-string throws -> 500.
    let Some(text) = body.get("text").and_then(Value::as_str).map(str::to_owned) else {
        return express_500();
    };
    let res = blocking(move || {
        let seg = &tokenizers().juman;
        if lyrics {
            mecab::parse_split_lyrics(seg, &text)
        } else {
            mecab::parse_split_book(seg, &text)
        }
    })
    .await;
    match res {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(()) => express_500(),
    }
}

// ---------- kuroshiro endpoints ------------------------------------------------

use kuroshiro::{ConvMode, To};

/// kuroshiro.convert(str): `str = str || ""`; a truthy non-string makes the
/// analyzer throw (`str.trim is not a function`).
fn convert_input(body: &Value) -> Result<String, String> {
    let t = body.get("text");
    if !js_truthy(t) {
        return Ok(String::new());
    }
    match t {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err("str.trim is not a function".into()),
    }
}

/// Build `{original: text, <key>: result}`; `original` is omitted when the
/// request had no `text` (JSON.stringify drops undefined).
fn convert_payload(body: &Value, pairs: Vec<(&str, String)>) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(t) = body.get("text") {
        out.insert("original".into(), t.clone());
    }
    for (k, v) in pairs {
        out.insert(k.into(), Value::String(v));
    }
    Value::Object(out)
}

async fn convert_one(
    headers: HeaderMap,
    bytes: Bytes,
    to: To,
    mode: ConvMode,
    key: &'static str,
) -> Response {
    let body = match parse_body(&headers, &bytes) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let text = match convert_input(&body) {
        Ok(t) => t,
        // unhandled promise rejection in legacy (request never answered)
        Err(_) => return express_500(),
    };
    let res = blocking(move || kuroshiro::convert(&tokenizers().ipa, &text, to, mode)).await;
    match res {
        Ok(r) => (StatusCode::OK, Json(convert_payload(&body, vec![(key, r)]))).into_response(),
        Err(_) => express_500(),
    }
}

async fn convert_hiragana(headers: HeaderMap, bytes: Bytes) -> Response {
    convert_one(headers, bytes, To::Hiragana, ConvMode::Normal, "hiragana").await
}

async fn convert_katakana(headers: HeaderMap, bytes: Bytes) -> Response {
    convert_one(headers, bytes, To::Katakana, ConvMode::Normal, "katakana").await
}

async fn convert_romaji(headers: HeaderMap, bytes: Bytes) -> Response {
    convert_one(headers, bytes, To::Romaji, ConvMode::Normal, "romaji").await
}

async fn convert_okurigana(headers: HeaderMap, bytes: Bytes) -> Response {
    convert_one(
        headers,
        bytes,
        To::Hiragana,
        ConvMode::Okurigana,
        "okurigana",
    )
    .await
}

async fn convert_furigana(headers: HeaderMap, bytes: Bytes) -> Response {
    convert_one(headers, bytes, To::Hiragana, ConvMode::Furigana, "furigana").await
}

async fn convert_all(headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match parse_body(&headers, &bytes) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let res = match convert_input(&body) {
        Err(e) => Err(e),
        Ok(text) => {
            blocking(move || -> Result<Vec<(&'static str, String)>, String> {
                let seg = &tokenizers().ipa;
                Ok(vec![
                    (
                        "hiragana",
                        kuroshiro::convert(seg, &text, To::Hiragana, ConvMode::Normal)?,
                    ),
                    (
                        "katakana",
                        kuroshiro::convert(seg, &text, To::Katakana, ConvMode::Normal)?,
                    ),
                    (
                        "romaji",
                        kuroshiro::convert(seg, &text, To::Romaji, ConvMode::Normal)?,
                    ),
                    (
                        "okurigana",
                        kuroshiro::convert(seg, &text, To::Hiragana, ConvMode::Okurigana)?,
                    ),
                    (
                        "furigana",
                        kuroshiro::convert(seg, &text, To::Hiragana, ConvMode::Furigana)?,
                    ),
                ])
            })
            .await
        }
    };
    match res {
        Ok(pairs) => (StatusCode::OK, Json(convert_payload(&body, pairs))).into_response(),
        Err(details) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Error processing your request", "details": details })),
        )
            .into_response(),
    }
}

// ---------- /audio/:filename ----------------------------------------------------

/// A plain file name only: no separators, no `..`, no NUL. Legacy used
/// path.join(dir, filename) unchecked (path traversal) — closed on purpose.
fn safe_audio_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
}

async fn audio(State(s): State<DApiState>, Path(filename): Path<String>) -> Response {
    let not_found = || err(StatusCode::NOT_FOUND, "File not found").into_response();
    if !safe_audio_name(&filename) {
        return not_found();
    }
    let path = s.audio_dir.join(&filename);
    match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_file() => {}
        _ => return not_found(),
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "audio/mpeg")],
            bytes,
        )
            .into_response(),
        Err(_) => not_found(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_names() {
        assert!(safe_audio_name("abc.mp3"));
        assert!(!safe_audio_name("../etc/passwd"));
        assert!(!safe_audio_name("a/b.mp3"));
        assert!(!safe_audio_name("a\\b.mp3"));
        assert!(!safe_audio_name(".."));
        assert!(!safe_audio_name(""));
    }

    #[test]
    fn truthiness() {
        assert!(!js_truthy(None));
        assert!(!js_truthy(Some(&json!(""))));
        assert!(!js_truthy(Some(&json!(0))));
        assert!(js_truthy(Some(&json!("a"))));
        assert!(js_truthy(Some(&json!([]))));
        assert_eq!(js_length(&json!("𠮷")), Some(2));
    }

    #[test]
    fn convert_input_rules() {
        assert_eq!(convert_input(&json!({})).unwrap(), "");
        assert_eq!(convert_input(&json!({"text": null})).unwrap(), "");
        assert!(convert_input(&json!({"text": 5})).is_err());
        assert_eq!(
            convert_payload(&json!({}), vec![("hiragana", String::new())]),
            json!({"hiragana": ""})
        );
    }
}
