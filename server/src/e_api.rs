//! Content API (read-only `/e-api/v1`) — Rust port of backend/express/my_server.js.
//!
//! Response shapes, wrappers, status codes and error strings match the legacy
//! express app exactly; the contract fixtures in tests/contract/fixtures/e_*.json
//! are the ground truth. Notable legacy quirks preserved on purpose:
//! - /words and /tanos_words IGNORE s_tag when p_tag is absent (return all rows).
//! - /grammars without p_tag -> 400 "Invalid p_tag..." (legacy modelMapping loop
//!   never matches undefined).
//! - /kanji returns a bare JSON array (unwrapped); /reading returns the raw doc.
//! - /words embeds populated sentences (join: sentences.key = vocabulary_original).

use axum::{
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;

#[derive(Clone)]
pub struct EApiState {
    pub pool: SqlitePool,
}

pub fn router(state: EApiState) -> Router {
    Router::new()
        .route("/e-api/v1/words", get(get_words))
        .route("/e-api/v1/tanos_words", get(get_tanos_words))
        .route("/e-api/v1/grammars", get(get_grammars))
        .route("/e-api/v1/grammar-titles", get(get_grammar_titles))
        .route("/e-api/v1/grammar-details", post(grammar_details_ja))
        .route(
            "/e-api/v1/vietnamese/grammar-details",
            post(grammar_details_vn),
        )
        .route("/e-api/v1/korean/grammar-details", post(grammar_details_kr))
        .route("/e-api/v1/thai/grammar-details", post(grammar_details_th))
        .route(
            "/e-api/v1/mandarin/grammar-details",
            post(grammar_details_cn),
        )
        .route("/e-api/v1/kanji", get(get_kanji))
        .route("/e-api/v1/reading", get(get_reading))
        .with_state(state)
}

type ApiResult = Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)>;

fn err(status: StatusCode, msg: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": msg })))
}

/// modelMapping from my_server.js: substring of p_tag -> language, first
/// match wins (JLPT_ is checked first, exactly like the JS object order).
fn lang_for_ptag(p_tag: &str) -> Option<&'static str> {
    for (needle, lang) in [
        ("JLPT_", "ja"),
        ("VIET", "vn"),
        ("HSK_", "cn"),
        ("KOREAN_", "kr"),
        ("CU-TFL_", "th"),
    ] {
        if p_tag.contains(needle) {
            return Some(lang);
        }
    }
    None
}

/// JS encodeURIComponent: leaves A-Z a-z 0-9 - _ . ! ~ * ' ( ) unescaped.
fn encode_uri_component(s: &str) -> String {
    const UNRESERVED: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.!~*'()";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if UNRESERVED.contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Deserialize)]
struct TagQuery {
    p_tag: Option<String>,
    s_tag: Option<String>,
}

// ---------- words / tanos_words -------------------------------------------

#[derive(sqlx::FromRow)]
struct WordRow {
    vocabulary_original: String,
    vocabulary_simplified: Option<String>,
    vocabulary_english: Option<String>,
    vocabulary_audio: Option<String>,
    word_type: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

#[derive(sqlx::FromRow, Serialize)]
struct SentenceJson {
    sentence_original: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sentence_simplified: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sentence_romaji: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sentence_english: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sentence_audio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sentence_picture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
}

#[derive(Serialize)]
struct WordJson {
    vocabulary_original: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    vocabulary_simplified: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vocabulary_english: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vocabulary_audio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    word_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    p_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    s_tag: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sentences: Vec<SentenceJson>,
}

const WORD_COLS: &str =
    "vocabulary_original, vocabulary_simplified, vocabulary_english, vocabulary_audio, word_type, p_tag, s_tag";

/// Legacy tag filter: s_tag alone is ignored (matches the JS if/else chain).
async fn query_words(
    pool: &SqlitePool,
    table: &str,
    q: &TagQuery,
) -> Result<Vec<WordRow>, sqlx::Error> {
    let sql = match (&q.p_tag, &q.s_tag) {
        (Some(_), Some(_)) => {
            format!("SELECT {WORD_COLS} FROM {table} WHERE p_tag = ?1 AND s_tag = ?2 ORDER BY id")
        }
        (Some(_), None) => format!("SELECT {WORD_COLS} FROM {table} WHERE p_tag = ?1 ORDER BY id"),
        _ => format!("SELECT {WORD_COLS} FROM {table} ORDER BY id"),
    };
    let mut query = sqlx::query_as::<_, WordRow>(&sql);
    if let Some(p) = &q.p_tag {
        query = query.bind(p);
    }
    if let (Some(_), Some(s)) = (&q.p_tag, &q.s_tag) {
        query = query.bind(s);
    }
    query.fetch_all(pool).await
}

async fn sentences_for(pool: &SqlitePool, key: &str) -> Result<Vec<SentenceJson>, sqlx::Error> {
    sqlx::query_as::<_, SentenceJson>(
        "SELECT sentence_original, sentence_simplified, sentence_romaji, sentence_english, sentence_audio, sentence_picture, key
         FROM sentences WHERE key = ?1 ORDER BY id",
    )
    .bind(key)
    .fetch_all(pool)
    .await
}

async fn get_words(State(s): State<EApiState>, Query(q): Query<TagQuery>) -> ApiResult {
    let rows = query_words(&s.pool, "words", &q).await.map_err(|e| {
        tracing::error!(error = %e, "words query failed");
        err(StatusCode::INTERNAL_SERVER_ERROR, "db error")
    })?;
    let mut words = Vec::with_capacity(rows.len());
    for r in rows {
        let sentences = sentences_for(&s.pool, &r.vocabulary_original)
            .await
            .unwrap_or_default();
        words.push(WordJson {
            vocabulary_original: r.vocabulary_original,
            vocabulary_simplified: r.vocabulary_simplified,
            vocabulary_english: r.vocabulary_english,
            vocabulary_audio: r.vocabulary_audio,
            word_type: r.word_type,
            p_tag: r.p_tag,
            s_tag: r.s_tag,
            sentences,
        });
    }
    Ok((StatusCode::OK, Json(json!({ "words": words }))))
}

async fn get_tanos_words(State(s): State<EApiState>, Query(q): Query<TagQuery>) -> ApiResult {
    let rows = query_words(&s.pool, "words_tanos", &q).await.map_err(|e| {
        tracing::error!(error = %e, "tanos_words query failed");
        err(StatusCode::INTERNAL_SERVER_ERROR, "db error")
    })?;
    let words: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let mut v = json!({ "vocabulary_original": r.vocabulary_original });
            let m = v.as_object_mut().unwrap();
            for (k, val) in [
                ("vocabulary_simplified", r.vocabulary_simplified),
                ("vocabulary_english", r.vocabulary_english),
                ("vocabulary_audio", r.vocabulary_audio),
                ("word_type", r.word_type),
                ("p_tag", r.p_tag),
                ("s_tag", r.s_tag),
            ] {
                if let Some(val) = val {
                    m.insert(k.into(), Value::String(val));
                }
            }
            v
        })
        .collect();
    Ok((StatusCode::OK, Json(json!({ "words": words }))))
}

// ---------- grammar ---------------------------------------------------------

#[derive(sqlx::FromRow)]
struct GrammarRow {
    title: String,
    short_explanation: Option<String>,
    long_explanation: Option<String>,
    formation: Option<String>,
    examples_json: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

fn grammar_json(r: GrammarRow) -> Value {
    let mut v = json!({ "title": r.title });
    let m = v.as_object_mut().unwrap();
    for (k, val) in [
        ("short_explanation", r.short_explanation),
        ("long_explanation", r.long_explanation),
        ("formation", r.formation),
        ("p_tag", r.p_tag),
        ("s_tag", r.s_tag),
    ] {
        if let Some(val) = val {
            m.insert(k.into(), Value::String(val));
        }
    }
    if let Some(ex) = r.examples_json {
        if let Ok(parsed) = serde_json::from_str::<Value>(&ex) {
            m.insert("examples".into(), parsed);
        }
    }
    v
}

const GRAMMAR_COLS: &str =
    "title, short_explanation, long_explanation, formation, examples_json, p_tag, s_tag";

async fn get_grammars(State(s): State<EApiState>, Query(q): Query<TagQuery>) -> ApiResult {
    // legacy: no p_tag -> modelMapping loop finds nothing -> 400
    let Some(p_tag) = &q.p_tag else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid p_tag or no model available for provided p_tag",
        ));
    };
    let Some(lang) = lang_for_ptag(p_tag) else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid p_tag or no model available for provided p_tag",
        ));
    };
    let rows = match &q.s_tag {
        Some(s_tag) => {
            sqlx::query_as::<_, GrammarRow>(&format!(
                "SELECT {GRAMMAR_COLS} FROM grammar WHERE lang = ?1 AND p_tag = ?2 AND s_tag = ?3 ORDER BY id"
            ))
            .bind(lang)
            .bind(p_tag)
            .bind(s_tag)
            .fetch_all(&s.pool)
            .await
        }
        None => {
            sqlx::query_as::<_, GrammarRow>(&format!(
                "SELECT {GRAMMAR_COLS} FROM grammar WHERE lang = ?1 AND p_tag = ?2 ORDER BY id"
            ))
            .bind(lang)
            .bind(p_tag)
            .fetch_all(&s.pool)
            .await
        }
    }
    .map_err(|e| {
        tracing::error!(error = %e, "grammars query failed");
        err(StatusCode::INTERNAL_SERVER_ERROR, "db error")
    })?;
    let grammars: Vec<Value> = rows.into_iter().map(grammar_json).collect();
    Ok((StatusCode::OK, Json(json!({ "grammars": grammars }))))
}

#[derive(Deserialize)]
struct TitlesQuery {
    p_tag: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

async fn get_grammar_titles(State(s): State<EApiState>, Query(q): Query<TitlesQuery>) -> ApiResult {
    let Some(p_tag) = &q.p_tag else {
        return Err(err(StatusCode::BAD_REQUEST, "p_tag parameter is required."));
    };
    let Some(lang) = lang_for_ptag(p_tag) else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid p_tag or no model available for provided p_tag",
        ));
    };
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT title FROM grammar WHERE lang = ?1 AND p_tag = ?2 ORDER BY id",
    )
    .bind(lang)
    .bind(p_tag)
    .fetch_all(&s.pool)
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "grammar-titles query failed");
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "An error occurred while fetching grammar titles.",
        )
    })?;
    let titles: Vec<String> = match q.kind.as_deref() {
        Some("encoded") => rows.iter().map(|t| encode_uri_component(t)).collect(),
        _ => rows,
    };
    Ok((StatusCode::OK, Json(json!({ "titles": titles }))))
}

// ---------- grammar-details (5 languages) -----------------------------------

async fn grammar_details(pool: &SqlitePool, lang: &str, body: &Value) -> ApiResult {
    let title = body.get("title").and_then(Value::as_str);
    let Some(title) = title else {
        return Err(err(StatusCode::BAD_REQUEST, "Title parameter is required."));
    };
    let row = sqlx::query_as::<_, GrammarRow>(&format!(
        "SELECT {GRAMMAR_COLS} FROM grammar WHERE lang = ?1 AND title = ?2 ORDER BY id LIMIT 1"
    ))
    .bind(lang)
    .bind(title)
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "grammar-details query failed");
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "An error occurred while fetching grammar details.",
        )
    })?;
    let Some(row) = row else {
        return Err(err(StatusCode::NOT_FOUND, "Grammar not found."));
    };
    Ok((
        StatusCode::OK,
        Json(json!({ "grammar": grammar_json(row) })),
    ))
}

macro_rules! lang_grammar_details {
    ($name:ident, $lang:literal) => {
        async fn $name(State(s): State<EApiState>, body: Json<Value>) -> ApiResult {
            grammar_details(&s.pool, $lang, &body).await
        }
    };
}
lang_grammar_details!(grammar_details_ja, "ja");
lang_grammar_details!(grammar_details_vn, "vn");
lang_grammar_details!(grammar_details_kr, "kr");
lang_grammar_details!(grammar_details_th, "th");
lang_grammar_details!(grammar_details_cn, "cn");

// ---------- kanji / reading ---------------------------------------------------

#[derive(sqlx::FromRow, Serialize)]
struct KanjiJson {
    #[serde(skip_serializing_if = "Option::is_none")]
    kanji: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reading: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    k_audio: Option<String>,
    #[serde(rename = "exampleWord", skip_serializing_if = "Option::is_none")]
    example_word: Option<String>,
    #[serde(rename = "exampleReading", skip_serializing_if = "Option::is_none")]
    example_reading: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    translation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    p_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    s_tag: Option<String>,
}

async fn get_kanji(State(s): State<EApiState>, Query(q): Query<TagQuery>) -> ApiResult {
    let Some(p_tag) = &q.p_tag else {
        return Err(err(StatusCode::BAD_REQUEST, "p_tag is required"));
    };
    let rows = match &q.s_tag {
        Some(s_tag) => sqlx::query_as::<_, KanjiJson>(
            "SELECT kanji, reading, k_audio, example_word, example_reading, translation, audio, p_tag, s_tag
             FROM kanji WHERE p_tag = ?1 AND s_tag = ?2 ORDER BY id",
        )
        .bind(p_tag)
        .bind(s_tag)
        .fetch_all(&s.pool)
        .await,
        None => sqlx::query_as::<_, KanjiJson>(
            "SELECT kanji, reading, k_audio, example_word, example_reading, translation, audio, p_tag, s_tag
             FROM kanji WHERE p_tag = ?1 ORDER BY id",
        )
        .bind(p_tag)
        .fetch_all(&s.pool)
        .await,
    }
    .map_err(|e| {
        tracing::error!(error = %e, "kanji query failed");
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to retrieve Kanji data",
        )
    })?;
    if rows.is_empty() {
        return Err(err(
            StatusCode::NOT_FOUND,
            "Kanji data not found for the given parameters",
        ));
    }
    // legacy returns a bare array, unwrapped
    Ok((StatusCode::OK, Json(json!(rows))))
}

#[derive(Deserialize)]
struct ReadingQuery {
    key: Option<String>,
}

async fn get_reading(State(s): State<EApiState>, Query(q): Query<ReadingQuery>) -> ApiResult {
    let Some(key) = &q.key else {
        return Err(err(StatusCode::NOT_FOUND, "Reading not found"));
    };
    let doc = sqlx::query_scalar::<_, String>("SELECT doc FROM reading WHERE key = ?1")
        .bind(key)
        .fetch_optional(&s.pool)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "reading query failed");
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to retrieve reading",
            )
        })?;
    let Some(doc) = doc else {
        return Err(err(StatusCode::NOT_FOUND, "Reading not found"));
    };
    // legacy returns the raw mongo doc, unwrapped
    let parsed: Value = serde_json::from_str(&doc).map_err(|e| {
        tracing::error!(error = %e, "reading doc JSON corrupt");
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to retrieve reading",
        )
    })?;
    Ok((StatusCode::OK, Json(parsed)))
}
