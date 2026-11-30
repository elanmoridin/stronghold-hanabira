//! User-data (write) API (`/f-api/v1`) — Rust port of backend/flask modules.
//!
//! Ground truth: backend/flask/modules/*.py and tests/contract/fixtures/f_*.json.
//! Flask inter-service HTTP calls to the e-api are replaced by direct queries
//! against reference.db (we are one process now); user data lives in the app db.
//! Quirks preserved on purpose:
//! - GET /flashcard (no userId) -> 405 with flask's exact HTML body.
//! - /text-parser-words GET/DELETE ignore collectionName in the DB filter
//!   (flask only filters userId + p_tag + s_tag).
//! - combine-* endpoints match flashcards against reference rows exactly like
//!   flask ({**source, **flashcard} — flashcard doc wins, incl. its _id).

use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::{get, patch, post},
    Json, Router,
};
use chrono::{Duration, Local, NaiveDate};
use rand::seq::SliceRandom;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sqlx::SqlitePool;
use std::collections::HashMap;

#[derive(Clone)]
pub struct FApiState {
    /// App db (writes): HANABIRA_DATABASE_URL.
    pub pool: SqlitePool,
    /// reference.db (read-only): HANABIRA_REFERENCE_DB.
    pub ref_pool: SqlitePool,
}

pub fn router(state: FApiState) -> Router {
    Router::new()
        .route("/f-api/v1/submit_email", post(submit_email))
        .route(
            "/f-api/v1/clone-static-collection-kanji",
            post(clone_collection_kanji),
        )
        .route(
            "/f-api/v1/clone-static-collection-words",
            post(clone_collection_words),
        )
        .route(
            "/f-api/v1/clone-static-collection-grammars",
            post(clone_collection_grammars),
        )
        .route(
            "/f-api/v1/combine-flashcard-data-kanji",
            get(combine_kanji_get).post(combine_kanji_post),
        )
        .route(
            "/f-api/v1/combine-flashcard-data-words",
            get(combine_words_get).post(combine_words_post),
        )
        .route(
            "/f-api/v1/combine-flashcard-data-grammars",
            get(combine_grammars_get).post(combine_grammars_post),
        )
        .route(
            "/f-api/v1/flashcard",
            get(flashcard_get_405).post(store_flashcard_state),
        )
        .route("/f-api/v1/flashcard/{userId}", get(get_flashcard_states))
        .route("/f-api/v1/japanese-texts", post(create_text))
        .route(
            "/f-api/v1/japanese-texts/{id}",
            get(get_texts).delete(delete_text),
        )
        .route(
            "/f-api/v1/custom-videos",
            get(get_videos).post(create_video),
        )
        .route(
            "/f-api/v1/custom-videos/{id}",
            axum::routing::delete(delete_video),
        )
        .route("/f-api/v1/notify-login", post(notify_login))
        .route("/f-api/v1/get-logins/{userId}", get(get_logins))
        .route("/f-api/v1/streak/{userId}", get(get_streak))
        .route(
            "/f-api/v1/store-vocabulary-data",
            post(store_vocabulary_data),
        )
        .route(
            "/f-api/v1/text-parser-words",
            get(get_vocabulary)
                .post(create_vocabulary_record)
                .delete(delete_vocabulary),
        )
        .route(
            "/f-api/v1/text-parser-words/{record_id}",
            patch(update_vocabulary_record),
        )
        .route("/f-api/v1/user-vocabulary", post(add_user_vocabulary))
        .route("/f-api/v1/enhance-vocabulary", post(enhance_vocabulary))
        .with_state(state)
}

type ApiResult = Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)>;

fn err(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": msg.into() })))
}

fn db_err(e: sqlx::Error) -> (StatusCode, Json<Value>) {
    tracing::error!(error = %e, "db error");
    err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn get_str(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_string)
}

/// bson InvalidId message flask returned via str(err) on bad ObjectId input.
fn bson_invalid_id(id: &str) -> String {
    format!(
        "'{id}' is not a valid ObjectId, it must be a 12-byte input or a 24-character hex string"
    )
}

// ------------------------- email waitlist ------------------------------------

async fn submit_email(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    // flask: data.get('email') falsy -> 400
    let email = get_str(&body, "email").filter(|e| !e.is_empty());
    let Some(email) = email else {
        return Err(err(StatusCode::BAD_REQUEST, "Email is required"));
    };
    let result = sqlx::query("INSERT INTO emails (email) VALUES (?1)")
        .bind(&email)
        .execute(&s.pool)
        .await
        .map_err(db_err)?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "message": "Email submitted successfully",
            "id": result.last_insert_rowid().to_string(),
        })),
    ))
}

// ------------------------- reference.db reads (direct, replacing flask HTTP) --

/// Same mapping as e_api::lang_for_ptag (duplicated; e_api.rs is frozen).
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

#[derive(sqlx::FromRow)]
struct RefKanjiRow {
    kanji: Option<String>,
    reading: Option<String>,
    k_audio: Option<String>,
    example_word: Option<String>,
    example_reading: Option<String>,
    translation: Option<String>,
    audio: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

fn ref_kanji_json(r: &RefKanjiRow) -> Value {
    let mut m = Map::new();
    for (k, v) in [
        ("kanji", &r.kanji),
        ("reading", &r.reading),
        ("k_audio", &r.k_audio),
        ("exampleWord", &r.example_word),
        ("exampleReading", &r.example_reading),
        ("translation", &r.translation),
        ("audio", &r.audio),
        ("p_tag", &r.p_tag),
        ("s_tag", &r.s_tag),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), Value::String(v.clone()));
        }
    }
    Value::Object(m)
}

async fn fetch_ref_kanji(
    pool: &SqlitePool,
    p_tag: &str,
    s_tag: Option<&str>,
) -> Result<Vec<RefKanjiRow>, sqlx::Error> {
    match s_tag {
        Some(s_tag) => {
            sqlx::query_as::<_, RefKanjiRow>(
                "SELECT kanji, reading, k_audio, example_word, example_reading, translation, audio, p_tag, s_tag
                 FROM kanji WHERE p_tag = ?1 AND s_tag = ?2 ORDER BY id",
            )
            .bind(p_tag)
            .bind(s_tag)
            .fetch_all(pool)
            .await
        }
        None => {
            sqlx::query_as::<_, RefKanjiRow>(
                "SELECT kanji, reading, k_audio, example_word, example_reading, translation, audio, p_tag, s_tag
                 FROM kanji WHERE p_tag = ?1 ORDER BY id",
            )
            .bind(p_tag)
            .fetch_all(pool)
            .await
        }
    }
}

#[derive(sqlx::FromRow)]
struct RefWordRow {
    vocabulary_original: String,
    vocabulary_simplified: Option<String>,
    vocabulary_english: Option<String>,
    vocabulary_audio: Option<String>,
    word_type: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

#[derive(sqlx::FromRow)]
struct RefSentenceRow {
    sentence_original: String,
    sentence_simplified: Option<String>,
    sentence_romaji: Option<String>,
    sentence_english: Option<String>,
    sentence_audio: Option<String>,
    sentence_picture: Option<String>,
    key: Option<String>,
}

async fn ref_word_json(pool: &SqlitePool, r: &RefWordRow) -> Value {
    let mut m = Map::new();
    m.insert(
        "vocabulary_original".into(),
        Value::String(r.vocabulary_original.clone()),
    );
    for (k, v) in [
        ("vocabulary_simplified", &r.vocabulary_simplified),
        ("vocabulary_english", &r.vocabulary_english),
        ("vocabulary_audio", &r.vocabulary_audio),
        ("word_type", &r.word_type),
        ("p_tag", &r.p_tag),
        ("s_tag", &r.s_tag),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), Value::String(v.clone()));
        }
    }
    let sentences = sqlx::query_as::<_, RefSentenceRow>(
        "SELECT sentence_original, sentence_simplified, sentence_romaji, sentence_english, sentence_audio, sentence_picture, key
         FROM sentences WHERE key = ?1 ORDER BY id",
    )
    .bind(&r.vocabulary_original)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    if !sentences.is_empty() {
        let arr: Vec<Value> = sentences
            .iter()
            .map(|s| {
                let mut sm = Map::new();
                sm.insert(
                    "sentence_original".into(),
                    Value::String(s.sentence_original.clone()),
                );
                for (k, v) in [
                    ("sentence_simplified", &s.sentence_simplified),
                    ("sentence_romaji", &s.sentence_romaji),
                    ("sentence_english", &s.sentence_english),
                    ("sentence_audio", &s.sentence_audio),
                    ("sentence_picture", &s.sentence_picture),
                    ("key", &s.key),
                ] {
                    if let Some(v) = v {
                        sm.insert(k.into(), Value::String(v.clone()));
                    }
                }
                Value::Object(sm)
            })
            .collect();
        m.insert("sentences".into(), Value::Array(arr));
    }
    Value::Object(m)
}

async fn fetch_ref_words(
    pool: &SqlitePool,
    p_tag: &str,
    s_tag: Option<&str>,
) -> Result<Vec<RefWordRow>, sqlx::Error> {
    match s_tag {
        Some(s_tag) => {
            sqlx::query_as::<_, RefWordRow>(
                "SELECT vocabulary_original, vocabulary_simplified, vocabulary_english, vocabulary_audio, word_type, p_tag, s_tag
                 FROM words WHERE p_tag = ?1 AND s_tag = ?2 ORDER BY id",
            )
            .bind(p_tag)
            .bind(s_tag)
            .fetch_all(pool)
            .await
        }
        None => {
            sqlx::query_as::<_, RefWordRow>(
                "SELECT vocabulary_original, vocabulary_simplified, vocabulary_english, vocabulary_audio, word_type, p_tag, s_tag
                 FROM words WHERE p_tag = ?1 ORDER BY id",
            )
            .bind(p_tag)
            .fetch_all(pool)
            .await
        }
    }
}

#[derive(sqlx::FromRow)]
struct RefGrammarRow {
    title: String,
    short_explanation: Option<String>,
    long_explanation: Option<String>,
    formation: Option<String>,
    examples_json: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

fn ref_grammar_json(r: &RefGrammarRow) -> Value {
    let mut m = Map::new();
    m.insert("title".into(), Value::String(r.title.clone()));
    for (k, v) in [
        ("short_explanation", &r.short_explanation),
        ("long_explanation", &r.long_explanation),
        ("formation", &r.formation),
        ("p_tag", &r.p_tag),
        ("s_tag", &r.s_tag),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), Value::String(v.clone()));
        }
    }
    if let Some(ex) = &r.examples_json {
        if let Ok(parsed) = serde_json::from_str::<Value>(ex) {
            m.insert("examples".into(), parsed);
        }
    }
    Value::Object(m)
}

async fn fetch_ref_grammars(
    pool: &SqlitePool,
    lang: &str,
    p_tag: &str,
    s_tag: Option<&str>,
) -> Result<Vec<RefGrammarRow>, sqlx::Error> {
    match s_tag {
        Some(s_tag) => {
            sqlx::query_as::<_, RefGrammarRow>(
                "SELECT title, short_explanation, long_explanation, formation, examples_json, p_tag, s_tag
                 FROM grammar WHERE lang = ?1 AND p_tag = ?2 AND s_tag = ?3 ORDER BY id",
            )
            .bind(lang)
            .bind(p_tag)
            .bind(s_tag)
            .fetch_all(pool)
            .await
        }
        None => {
            sqlx::query_as::<_, RefGrammarRow>(
                "SELECT title, short_explanation, long_explanation, formation, examples_json, p_tag, s_tag
                 FROM grammar WHERE lang = ?1 AND p_tag = ?2 ORDER BY id",
            )
            .bind(lang)
            .bind(p_tag)
            .fetch_all(pool)
            .await
        }
    }
}

// ------------------------- flashcard_states rows -----------------------------

#[derive(sqlx::FromRow)]
struct FlashcardRow {
    id: i64,
    p_tag: Option<String>,
    s_tag: Option<String>,
    match_key: Option<String>,
    doc: String,
}

fn flashcard_doc(row: &FlashcardRow) -> Value {
    let mut doc = serde_json::from_str::<Value>(&row.doc).unwrap_or(Value::Null);
    if let Some(m) = doc.as_object_mut() {
        // flask: state["_id"] = str(state["_id"])
        m.insert("_id".into(), Value::String(row.id.to_string()));
    }
    doc
}

async fn insert_flashcard(pool: &SqlitePool, card: &NewFlashcard<'_>) -> Result<i64, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO flashcard_states (collection, userId, p_tag, s_tag, match_key, difficulty, doc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(card.collection)
    .bind(card.user_id)
    .bind(card.p_tag)
    .bind(card.s_tag)
    .bind(card.match_key)
    .bind(card.difficulty)
    .bind(serde_json::to_string(card.doc).unwrap_or_default())
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

struct NewFlashcard<'a> {
    collection: Option<&'a str>,
    user_id: Option<&'a str>,
    p_tag: Option<&'a str>,
    s_tag: Option<&'a str>,
    match_key: Option<&'a str>,
    difficulty: Option<&'a str>,
    doc: &'a Value,
}

async fn flashcard_exists(
    pool: &SqlitePool,
    collection: &str,
    user_id: &str,
    match_key: &str,
    p_tag: &str,
    s_tag: &str,
) -> Result<bool, sqlx::Error> {
    let n = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM flashcard_states
         WHERE collection = ?1 AND userId = ?2 AND match_key = ?3 AND p_tag = ?4 AND s_tag = ?5",
    )
    .bind(collection)
    .bind(user_id)
    .bind(match_key)
    .bind(p_tag)
    .bind(s_tag)
    .fetch_one(pool)
    .await?;
    Ok(n > 0)
}

/// flask combined = {**source, **flashcard}: flashcard doc wins, _id = flashcard id.
fn merge_source_flashcard(source: Value, card: &FlashcardRow) -> Value {
    let mut merged = source.as_object().cloned().unwrap_or_default();
    if let Value::Object(doc) = flashcard_doc(card) {
        for (k, v) in doc {
            merged.insert(k, v);
        }
    }
    Value::Object(merged)
}

// ------------------------- clone-static-collection-* -------------------------

fn missing_key_err(key: &str) -> (StatusCode, Json<Value>) {
    // flask: data["userId"] KeyError -> 500 {"error": "'userId'"}
    err(StatusCode::INTERNAL_SERVER_ERROR, format!("'{key}'"))
}

async fn clone_collection_kanji(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    let user_id = get_str(&body, "userId");
    let collection = get_str(&body, "collection");
    let Some(user_id) = user_id else {
        return Err(missing_key_err("userId"));
    };
    let Some(collection) = collection else {
        return Err(missing_key_err("collection"));
    };
    // flask builds f"...?p_tag={p_tag}" -> str(None) is "None" in the URL
    let p_tag = get_str(&body, "p_tag").unwrap_or_else(|| "None".into());
    let s_tag = get_str(&body, "s_tag");

    let rows = fetch_ref_kanji(&s.ref_pool, &p_tag, s_tag.as_deref())
        .await
        .map_err(db_err)?;
    // e-api /kanji 404s on empty -> flask propagates status + this error body
    if rows.is_empty() {
        return Err(err(
            StatusCode::NOT_FOUND,
            "Failed to fetch data from static data source",
        ));
    }

    let mut new_docs: Vec<Value> = Vec::new();
    for r in &rows {
        let kanji = r.kanji.clone().unwrap_or_default();
        let doc_p = r.p_tag.clone().unwrap_or_default();
        let doc_s = r.s_tag.clone().unwrap_or_default();
        if !flashcard_exists(&s.pool, &collection, &user_id, &kanji, &doc_p, &doc_s)
            .await
            .map_err(db_err)?
        {
            new_docs.push(json!({
                "userId": user_id,
                "difficulty": "unknown",
                "kanji": kanji,
                "p_tag": doc_p,
                "s_tag": doc_s,
            }));
        }
    }
    if new_docs.is_empty() {
        return Ok((
            StatusCode::OK,
            Json(json!({ "message": "No new documents to clone" })),
        ));
    }
    let n = new_docs.len();
    for doc in &new_docs {
        insert_flashcard(
            &s.pool,
            &NewFlashcard {
                collection: Some(&collection),
                user_id: Some(&user_id),
                p_tag: get_str(doc, "p_tag").as_deref(),
                s_tag: get_str(doc, "s_tag").as_deref(),
                match_key: get_str(doc, "kanji").as_deref(),
                difficulty: get_str(doc, "difficulty").as_deref(),
                doc,
            },
        )
        .await
        .map_err(db_err)?;
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "message": format!("Successfully cloned {n} new documents.") })),
    ))
}

async fn clone_collection_words(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    let user_id = get_str(&body, "userId");
    let collection = get_str(&body, "collection");
    let Some(user_id) = user_id else {
        return Err(missing_key_err("userId"));
    };
    let Some(collection) = collection else {
        return Err(missing_key_err("collection"));
    };
    let p_tag = get_str(&body, "p_tag").unwrap_or_else(|| "None".into());
    let s_tag = get_str(&body, "s_tag");

    // e-api /words always 200s (possibly with {"words": []}); no error branch.
    let rows = fetch_ref_words(&s.ref_pool, &p_tag, s_tag.as_deref())
        .await
        .map_err(db_err)?;

    let mut new_docs: Vec<Value> = Vec::new();
    for r in &rows {
        let vocab = r.vocabulary_original.clone();
        let doc_p = r.p_tag.clone().unwrap_or_default();
        let doc_s = r.s_tag.clone().unwrap_or_default();
        if !flashcard_exists(&s.pool, &collection, &user_id, &vocab, &doc_p, &doc_s)
            .await
            .map_err(db_err)?
        {
            new_docs.push(json!({
                "userId": user_id,
                "difficulty": "unknown",
                "vocabulary_original": vocab,
                "p_tag": doc_p,
                "s_tag": doc_s,
            }));
        }
    }
    if new_docs.is_empty() {
        return Ok((
            StatusCode::OK,
            Json(json!({ "message": "No new documents to clone" })),
        ));
    }
    let n = new_docs.len();
    for doc in &new_docs {
        insert_flashcard(
            &s.pool,
            &NewFlashcard {
                collection: Some(&collection),
                user_id: Some(&user_id),
                p_tag: get_str(doc, "p_tag").as_deref(),
                s_tag: get_str(doc, "s_tag").as_deref(),
                match_key: get_str(doc, "vocabulary_original").as_deref(),
                difficulty: get_str(doc, "difficulty").as_deref(),
                doc,
            },
        )
        .await
        .map_err(db_err)?;
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "message": format!("Successfully cloned {n} new documents.") })),
    ))
}

async fn clone_collection_grammars(
    State(s): State<FApiState>,
    Json(body): Json<Value>,
) -> ApiResult {
    let user_id = get_str(&body, "userId");
    let collection = get_str(&body, "collection");
    let Some(user_id) = user_id else {
        return Err(missing_key_err("userId"));
    };
    let Some(collection) = collection else {
        return Err(missing_key_err("collection"));
    };
    let p_tag = get_str(&body, "p_tag").unwrap_or_else(|| "None".into());
    let s_tag = get_str(&body, "s_tag");

    // e-api /grammars 400s when p_tag maps to no language; flask propagates it.
    let Some(lang) = lang_for_ptag(&p_tag) else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Failed to fetch data from static data source",
        ));
    };
    let rows = fetch_ref_grammars(&s.ref_pool, lang, &p_tag, s_tag.as_deref())
        .await
        .map_err(db_err)?;

    let mut new_docs: Vec<Value> = Vec::new();
    for r in &rows {
        let title = r.title.clone();
        let doc_p = r.p_tag.clone().unwrap_or_default();
        let doc_s = r.s_tag.clone().unwrap_or_default();
        if !flashcard_exists(&s.pool, &collection, &user_id, &title, &doc_p, &doc_s)
            .await
            .map_err(db_err)?
        {
            new_docs.push(json!({
                "userId": user_id,
                "difficulty": "unknown",
                "title": title,
                "p_tag": doc_p,
                "s_tag": doc_s,
            }));
        }
    }
    if new_docs.is_empty() {
        return Ok((
            StatusCode::OK,
            Json(json!({ "message": "No new grammar items to clone" })),
        ));
    }
    let n = new_docs.len();
    for doc in &new_docs {
        insert_flashcard(
            &s.pool,
            &NewFlashcard {
                collection: Some(&collection),
                user_id: Some(&user_id),
                p_tag: get_str(doc, "p_tag").as_deref(),
                s_tag: get_str(doc, "s_tag").as_deref(),
                match_key: get_str(doc, "title").as_deref(),
                difficulty: get_str(doc, "difficulty").as_deref(),
                doc,
            },
        )
        .await
        .map_err(db_err)?;
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "message": format!("Successfully cloned {n} new grammar items.") })),
    ))
}

// ------------------------- combine-flashcard-data-* --------------------------

fn params_from_query(q: &HashMap<String, String>) -> HashMap<String, String> {
    q.clone()
}

fn params_from_json(v: &Value) -> HashMap<String, String> {
    v.as_object()
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

type CombineParams = (String, String, String, String);

/// flask: `if not all([user_id, collection_name, p_tag, s_tag])` — truthiness check.
fn require_combine_params(
    m: &HashMap<String, String>,
) -> Result<CombineParams, (StatusCode, Json<Value>)> {
    let g = |k: &str| m.get(k).filter(|v| !v.is_empty()).cloned();
    match (g("userId"), g("collectionName"), g("p_tag"), g("s_tag")) {
        (Some(u), Some(c), Some(p), Some(s)) => Ok((u, c, p, s)),
        _ => Err(err(StatusCode::BAD_REQUEST, "Missing required parameters")),
    }
}

/// flask f_adjust_frequency_and_shuffle.
fn adjust_frequency_and_shuffle(items: Vec<Value>) -> Vec<Value> {
    let mut categorized: HashMap<&str, Vec<Value>> = HashMap::new();
    for item in &items {
        // flask item.get("difficulty", "unknown"); a stored JSON null would
        // KeyError in flask — we treat it as "unknown" instead.
        let difficulty = item
            .get("difficulty")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let key = match difficulty {
            "easy" => "easy",
            "medium" => "medium",
            "hard" => "hard",
            _ => "unknown",
        };
        categorized.entry(key).or_default().push(item.clone());
    }
    let frequencies: [(&str, f64); 4] = [
        ("easy", 0.2),
        ("medium", 0.4),
        ("hard", 0.6),
        ("unknown", 0.8),
    ];
    let total = items.len();
    let mut out: Vec<Value> = Vec::new();
    for (name, freq) in frequencies {
        if let Some(cat) = categorized.get(name) {
            let num = (total as f64 * freq) as usize;
            let mut picked: Vec<Value> = Vec::new();
            for _ in 0..(num / cat.len()) {
                picked.extend(cat.iter().cloned());
            }
            picked.extend(cat.iter().take(num % cat.len()).cloned());
            out.extend(picked);
        }
    }
    out.shuffle(&mut rand::rng());
    out
}

async fn combine_kanji(s: &FApiState, m: HashMap<String, String>) -> ApiResult {
    let (user_id, collection, p_tag, s_tag) = require_combine_params(&m)?;

    let cards = sqlx::query_as::<_, FlashcardRow>(
        "SELECT id, p_tag, s_tag, match_key, doc FROM flashcard_states
         WHERE collection = ?1 AND userId = ?2 AND p_tag = ?3 AND s_tag = ?4 ORDER BY id",
    )
    .bind(&collection)
    .bind(&user_id)
    .bind(&p_tag)
    .bind(&s_tag)
    .fetch_all(&s.pool)
    .await
    .map_err(db_err)?;

    // flask appends s_tag only `if s_tag:`; here s_tag is validated truthy.
    let rows = fetch_ref_kanji(&s.ref_pool, &p_tag, Some(&s_tag))
        .await
        .map_err(db_err)?;
    if rows.is_empty() {
        return Err(err(
            StatusCode::NOT_FOUND,
            "Failed to fetch data from static data source",
        ));
    }

    let mut combined: Vec<Value> = Vec::new();
    for card in &cards {
        for r in &rows {
            if card.match_key.as_deref() == r.kanji.as_deref()
                && card.p_tag == r.p_tag
                && card.s_tag == r.s_tag
            {
                combined.push(merge_source_flashcard(ref_kanji_json(r), card));
            }
        }
    }
    Ok((
        StatusCode::OK,
        Json(Value::Array(adjust_frequency_and_shuffle(combined))),
    ))
}

async fn combine_words(s: &FApiState, m: HashMap<String, String>) -> ApiResult {
    let (user_id, collection, p_tag, s_tag) = require_combine_params(&m)?;

    let cards = sqlx::query_as::<_, FlashcardRow>(
        "SELECT id, p_tag, s_tag, match_key, doc FROM flashcard_states
         WHERE collection = ?1 AND userId = ?2 AND p_tag = ?3 AND s_tag = ?4 ORDER BY id",
    )
    .bind(&collection)
    .bind(&user_id)
    .bind(&p_tag)
    .bind(&s_tag)
    .fetch_all(&s.pool)
    .await
    .map_err(db_err)?;

    let rows = fetch_ref_words(&s.ref_pool, &p_tag, Some(&s_tag))
        .await
        .map_err(db_err)?;

    let mut combined: Vec<Value> = Vec::new();
    for card in &cards {
        for r in &rows {
            if card.match_key.as_deref() == Some(r.vocabulary_original.as_str())
                && card.p_tag == r.p_tag
                && card.s_tag == r.s_tag
            {
                let source = ref_word_json(&s.ref_pool, r).await;
                combined.push(merge_source_flashcard(source, card));
            }
        }
    }
    // flask wraps the words combine response under "words"
    Ok((
        StatusCode::OK,
        Json(json!({ "words": adjust_frequency_and_shuffle(combined) })),
    ))
}

async fn combine_grammars(s: &FApiState, m: HashMap<String, String>) -> ApiResult {
    let (user_id, collection, p_tag, s_tag) = require_combine_params(&m)?;

    let all_tags = s_tag == "all";
    let cards = if all_tags {
        sqlx::query_as::<_, FlashcardRow>(
            "SELECT id, p_tag, s_tag, match_key, doc FROM flashcard_states
             WHERE collection = ?1 AND userId = ?2 AND p_tag = ?3 ORDER BY id",
        )
        .bind(&collection)
        .bind(&user_id)
        .bind(&p_tag)
        .fetch_all(&s.pool)
        .await
    } else {
        sqlx::query_as::<_, FlashcardRow>(
            "SELECT id, p_tag, s_tag, match_key, doc FROM flashcard_states
             WHERE collection = ?1 AND userId = ?2 AND p_tag = ?3 AND s_tag = ?4 ORDER BY id",
        )
        .bind(&collection)
        .bind(&user_id)
        .bind(&p_tag)
        .bind(&s_tag)
        .fetch_all(&s.pool)
        .await
    }
    .map_err(db_err)?;

    // s_tag == "all" -> no s_tag filter on the reference query either.
    let Some(lang) = lang_for_ptag(&p_tag) else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Failed to fetch data from static data source",
        ));
    };
    let rows = fetch_ref_grammars(
        &s.ref_pool,
        lang,
        &p_tag,
        if all_tags { None } else { Some(&s_tag) },
    )
    .await
    .map_err(db_err)?;

    let mut combined: Vec<Value> = Vec::new();
    for card in &cards {
        for r in &rows {
            let matches = if all_tags {
                card.match_key.as_deref() == Some(r.title.as_str()) && card.p_tag == r.p_tag
            } else {
                card.match_key.as_deref() == Some(r.title.as_str())
                    && card.p_tag == r.p_tag
                    && card.s_tag == r.s_tag
            };
            if matches {
                combined.push(merge_source_flashcard(ref_grammar_json(r), card));
            }
        }
    }
    let mut combined = adjust_frequency_and_shuffle(combined);
    combined.truncate(30);
    Ok((StatusCode::OK, Json(Value::Array(combined))))
}

macro_rules! combine_handlers {
    ($get:ident, $post:ident, $imp:ident) => {
        async fn $get(
            State(s): State<FApiState>,
            Query(q): Query<HashMap<String, String>>,
        ) -> ApiResult {
            $imp(&s, params_from_query(&q)).await
        }
        async fn $post(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
            $imp(&s, params_from_json(&body)).await
        }
    };
}
combine_handlers!(combine_kanji_get, combine_kanji_post, combine_kanji);
combine_handlers!(combine_words_get, combine_words_post, combine_words);
combine_handlers!(
    combine_grammars_get,
    combine_grammars_post,
    combine_grammars
);

// ------------------------- flashcard states ----------------------------------

const FLASHCARD_405_HTML: &str = "<!doctype html>\n<html lang=en>\n<title>405 Method Not Allowed</title>\n<h1>Method Not Allowed</h1>\n<p>The method is not allowed for the requested URL.</p>\n";

async fn flashcard_get_405() -> impl IntoResponse {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::CONTENT_TYPE, "text/html")],
        FLASHCARD_405_HTML,
    )
}

#[derive(Deserialize)]
struct FlashcardStatesQuery {
    #[serde(rename = "collectionName")]
    collection_name: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

async fn get_flashcard_states(
    State(s): State<FApiState>,
    Path(user_id): Path<String>,
    Query(q): Query<FlashcardStatesQuery>,
) -> ApiResult {
    let Some(collection) = &q.collection_name else {
        // flask: mongo db[None] raises TypeError -> 500 {"error", "details"}
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Failed to retrieve flashcard states",
                "details": "collectionName is required",
            })),
        ));
    };
    // flask: s_tag == "all" -> filter only user + p_tag. Mongo {p_tag: None}
    // matches docs missing p_tag — sqlite `IS ?` replicates that (NULL IS NULL).
    let cards = if q.s_tag.as_deref() == Some("all") {
        sqlx::query_as::<_, FlashcardRow>(
            "SELECT id, p_tag, s_tag, match_key, doc FROM flashcard_states
             WHERE collection = ?1 AND userId = ?2 AND p_tag IS ?3 ORDER BY id",
        )
        .bind(collection)
        .bind(&user_id)
        .bind(&q.p_tag)
        .fetch_all(&s.pool)
        .await
    } else {
        sqlx::query_as::<_, FlashcardRow>(
            "SELECT id, p_tag, s_tag, match_key, doc FROM flashcard_states
             WHERE collection = ?1 AND userId = ?2 AND p_tag IS ?3 AND s_tag IS ?4 ORDER BY id",
        )
        .bind(collection)
        .bind(&user_id)
        .bind(&q.p_tag)
        .bind(&q.s_tag)
        .fetch_all(&s.pool)
        .await
    }
    .map_err(db_err)?;

    if cards.is_empty() {
        return Err(err(StatusCode::NOT_FOUND, "Flashcard states not found"));
    }
    let docs: Vec<Value> = cards.iter().map(flashcard_doc).collect();
    Ok((StatusCode::OK, Json(Value::Array(docs))))
}

async fn store_flashcard_state(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    let user_id = get_str(&body, "userId");
    let collection = get_str(&body, "collectionName");
    let p_tag = get_str(&body, "p_tag");
    let s_tag = get_str(&body, "s_tag");
    let difficulty = get_str(&body, "difficulty");

    let (match_key, msg_stored, msg_updated) = match collection.as_deref() {
        Some("kanji") => (
            get_str(&body, "kanji"),
            "Flashcard state stored successfully",
            "Flashcard state updated successfully",
        ),
        Some("words") => (
            get_str(&body, "vocabulary_original"),
            "Flashcard state stored successfully",
            "Flashcard state updated successfully",
        ),
        Some("grammars") => (
            get_str(&body, "title"),
            "Grammar flashcard state stored successfully",
            "Grammar flashcard state updated successfully",
        ),
        _ => {
            return Err(err(StatusCode::NOT_FOUND, "Unknown collection name"));
        }
    };

    // flask find_one({userId, <key>, p_tag, s_tag}) — mongo None matches
    // missing fields; sqlite `IS ?` replicates.
    let existing = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM flashcard_states
         WHERE collection IS ?1 AND userId IS ?2 AND match_key IS ?3 AND p_tag IS ?4 AND s_tag IS ?5
         ORDER BY id LIMIT 1",
    )
    .bind(&collection)
    .bind(&user_id)
    .bind(&match_key)
    .bind(&p_tag)
    .bind(&s_tag)
    .fetch_optional(&s.pool)
    .await
    .map_err(db_err)?;

    match existing {
        None => {
            // flask inserts the whole payload verbatim (incl. collectionName).
            let id = insert_flashcard(
                &s.pool,
                &NewFlashcard {
                    collection: collection.as_deref(),
                    user_id: user_id.as_deref(),
                    p_tag: p_tag.as_deref(),
                    s_tag: s_tag.as_deref(),
                    match_key: match_key.as_deref(),
                    difficulty: difficulty.as_deref(),
                    doc: &body,
                },
            )
            .await
            .map_err(db_err)?;
            Ok((
                StatusCode::CREATED,
                Json(json!({ "message": msg_stored, "id": id.to_string() })),
            ))
        }
        Some(id) => {
            // flask $set only difficulty (data.get -> null if absent).
            sqlx::query("UPDATE flashcard_states SET difficulty = ?1, doc = ?2 WHERE id = ?3")
                .bind(&difficulty)
                .bind({
                    // keep doc's difficulty in sync with the extracted column
                    let mut doc = body.clone();
                    if let Some(m) = doc.as_object_mut() {
                        match &difficulty {
                            Some(d) => m.insert("difficulty".into(), Value::String(d.clone())),
                            None => m.insert("difficulty".into(), Value::Null),
                        };
                    }
                    serde_json::to_string(&doc).unwrap_or_default()
                })
                .bind(id)
                .execute(&s.pool)
                .await
                .map_err(db_err)?;
            Ok((StatusCode::OK, Json(json!({ "message": msg_updated }))))
        }
    }
}

// ------------------------- library: japanese-texts ---------------------------

#[derive(sqlx::FromRow)]
struct TextRow {
    id: i64,
    topic: Option<String>,
    #[allow(dead_code)]
    source_link: Option<String>,
    #[allow(dead_code)]
    actual_text: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
    user_id: Option<String>,
    lang: Option<String>,
}

fn text_json(r: TextRow) -> Value {
    let mut m = Map::new();
    m.insert("_id".into(), Value::String(r.id.to_string()));
    for (k, v) in [
        ("topic", r.topic),
        ("sourceLink", r.source_link),
        ("actualText", r.actual_text),
        ("p_tag", r.p_tag),
        ("s_tag", r.s_tag),
        ("userId", r.user_id),
        ("lang", r.lang),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), Value::String(v));
        }
    }
    Value::Object(m)
}

async fn get_texts(State(s): State<FApiState>, Path(user_id): Path<String>) -> ApiResult {
    let rows = sqlx::query_as::<_, TextRow>(
        "SELECT id, topic, sourceLink AS source_link, actualText AS actual_text, p_tag, s_tag, userId AS user_id, lang
         FROM texts WHERE userId = ?1 ORDER BY id",
    )
    .bind(&user_id)
    .fetch_all(&s.pool)
    .await
    .map_err(db_err)?;
    Ok((
        StatusCode::OK,
        Json(Value::Array(rows.into_iter().map(text_json).collect())),
    ))
}

/// flask: `all(field in data for field in required_fields)` — presence check.
fn require_fields(body: &Value, fields: &[&str]) -> Result<(), (StatusCode, Json<Value>)> {
    let obj = body.as_object();
    let ok = fields
        .iter()
        .all(|f| obj.is_some_and(|o| o.contains_key(*f)));
    if ok {
        Ok(())
    } else {
        Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "All fields are required" })),
        ))
    }
}

async fn create_text(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    require_fields(
        &body,
        &[
            "topic",
            "sourceLink",
            "actualText",
            "p_tag",
            "s_tag",
            "userId",
            "lang",
        ],
    )?;
    let get = |k: &str| get_str(&body, k);
    let result = sqlx::query(
        "INSERT INTO texts (topic, sourceLink, actualText, p_tag, s_tag, userId, lang)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(get("topic"))
    .bind(get("sourceLink"))
    .bind(get("actualText"))
    .bind(get("p_tag"))
    .bind(get("s_tag"))
    .bind(get("userId"))
    .bind(get("lang"))
    .execute(&s.pool)
    .await
    .map_err(db_err)?;
    let id = result.last_insert_rowid();
    let row = sqlx::query_as::<_, TextRow>(
        "SELECT id, topic, sourceLink AS source_link, actualText AS actual_text, p_tag, s_tag, userId AS user_id, lang
         FROM texts WHERE id = ?1",
    )
    .bind(id)
    .fetch_one(&s.pool)
    .await
    .map_err(db_err)?;
    Ok((StatusCode::CREATED, Json(text_json(row))))
}

async fn delete_text(State(s): State<FApiState>, Path(id): Path<String>) -> ApiResult {
    // flask: ObjectId(id) raises on bad input -> 500 {"message": "Error deleting text"}
    let Ok(id) = id.parse::<i64>() else {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": "Error deleting text" })),
        ));
    };
    let result = sqlx::query("DELETE FROM texts WHERE id = ?1")
        .bind(id)
        .execute(&s.pool)
        .await
        .map_err(db_err)?;
    if result.rows_affected() == 0 {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "Text not found" })),
        ));
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Text deleted successfully" })),
    ))
}

// ------------------------- library: custom-videos ----------------------------

#[derive(sqlx::FromRow)]
struct VideoRow {
    id: i64,
    url: Option<String>,
    #[allow(dead_code)]
    custom_title: Option<String>,
    #[allow(dead_code)]
    custom_description: Option<String>,
    user_id: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
    lang: Option<String>,
}

fn video_json(r: VideoRow) -> Value {
    let mut m = Map::new();
    m.insert("_id".into(), Value::String(r.id.to_string()));
    for (k, v) in [
        ("url", r.url),
        ("customTitle", r.custom_title),
        ("customDescription", r.custom_description),
        ("userId", r.user_id),
        ("p_tag", r.p_tag),
        ("s_tag", r.s_tag),
        ("lang", r.lang),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), Value::String(v));
        }
    }
    Value::Object(m)
}

#[derive(Deserialize)]
struct VideosQuery {
    #[serde(rename = "userId")]
    user_id: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
    lang: Option<String>,
}

async fn get_videos(State(s): State<FApiState>, Query(q): Query<VideosQuery>) -> ApiResult {
    // flask only adds a filter key when the arg is truthy.
    let mut sql = String::from(
        "SELECT id, url, customTitle AS custom_title, customDescription AS custom_description, userId AS user_id, p_tag, s_tag, lang FROM videos",
    );
    let mut conds: Vec<String> = Vec::new();
    let mut binds: Vec<String> = Vec::new();
    for (col, val) in [
        ("userId", q.user_id),
        ("p_tag", q.p_tag),
        ("s_tag", q.s_tag),
        ("lang", q.lang),
    ] {
        if let Some(v) = val.filter(|v| !v.is_empty()) {
            conds.push(format!("{col} = ?{}", binds.len() + 1));
            binds.push(v);
        }
    }
    if !conds.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conds.join(" AND "));
    }
    sql.push_str(" ORDER BY id");
    let mut query = sqlx::query_as::<_, VideoRow>(&sql);
    for b in &binds {
        query = query.bind(b);
    }
    let rows = query.fetch_all(&s.pool).await.map_err(db_err)?;
    Ok((
        StatusCode::OK,
        Json(Value::Array(rows.into_iter().map(video_json).collect())),
    ))
}

async fn create_video(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    require_fields(
        &body,
        &[
            "url",
            "customTitle",
            "customDescription",
            "userId",
            "p_tag",
            "s_tag",
            "lang",
        ],
    )?;
    let get = |k: &str| get_str(&body, k);
    let result = sqlx::query(
        "INSERT INTO videos (url, customTitle, customDescription, userId, p_tag, s_tag, lang)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(get("url"))
    .bind(get("customTitle"))
    .bind(get("customDescription"))
    .bind(get("userId"))
    .bind(get("p_tag"))
    .bind(get("s_tag"))
    .bind(get("lang"))
    .execute(&s.pool)
    .await
    .map_err(db_err)?;
    let id = result.last_insert_rowid();
    let row = sqlx::query_as::<_, VideoRow>(
        "SELECT id, url, customTitle AS custom_title, customDescription AS custom_description, userId AS user_id, p_tag, s_tag, lang
         FROM videos WHERE id = ?1",
    )
    .bind(id)
    .fetch_one(&s.pool)
    .await
    .map_err(db_err)?;
    Ok((StatusCode::CREATED, Json(video_json(row))))
}

async fn delete_video(State(s): State<FApiState>, Path(id): Path<String>) -> ApiResult {
    // flask: ObjectId(id) raises -> 500 {"message": str(err)}
    let Ok(parsed) = id.parse::<i64>() else {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": bson_invalid_id(&id) })),
        ));
    };
    let result = sqlx::query("DELETE FROM videos WHERE id = ?1")
        .bind(parsed)
        .execute(&s.pool)
        .await
        .map_err(db_err)?;
    if result.rows_affected() == 0 {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "Video not found" })),
        ));
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Video deleted successfully" })),
    ))
}

// ------------------------- login streak --------------------------------------

async fn notify_login(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    let user_id = get_str(&body, "userId").filter(|u| !u.is_empty());
    let Some(user_id) = user_id else {
        return Err(err(StatusCode::BAD_REQUEST, "userId not provided"));
    };
    let login_date = Local::now().format("%Y-%m-%d").to_string();
    // flask find_one_and_update({userId, date}, {$inc count}, upsert, AFTER)
    let existing = sqlx::query_as::<_, (i64, i64)>(
        "SELECT id, count FROM logins WHERE user_id = ?1 AND date = ?2 ORDER BY id LIMIT 1",
    )
    .bind(&user_id)
    .bind(&login_date)
    .fetch_optional(&s.pool)
    .await
    .map_err(db_err)?;
    let new_count = match existing {
        Some((id, count)) => {
            sqlx::query("UPDATE logins SET count = count + 1 WHERE id = ?1")
                .bind(id)
                .execute(&s.pool)
                .await
                .map_err(db_err)?;
            count + 1
        }
        None => {
            sqlx::query("INSERT INTO logins (user_id, date, count) VALUES (?1, ?2, 1)")
                .bind(&user_id)
                .bind(&login_date)
                .execute(&s.pool)
                .await
                .map_err(db_err)?;
            1
        }
    };
    Ok((
        StatusCode::OK,
        Json(json!({
            "message": format!("Login for {user_id} on {login_date} recorded successfully."),
            "newCount": new_count,
        })),
    ))
}

async fn get_logins(State(s): State<FApiState>, Path(user_id): Path<String>) -> ApiResult {
    let rows = sqlx::query_as::<_, (String, i64)>(
        "SELECT date, count FROM logins WHERE user_id = ?1 ORDER BY date",
    )
    .bind(&user_id)
    .fetch_all(&s.pool)
    .await
    .map_err(db_err)?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|(date, count)| json!({ "date": date, "count": count }))
        .collect();
    Ok((StatusCode::OK, Json(Value::Array(out))))
}

fn longest_streak(dates: &[NaiveDate]) -> i64 {
    let mut longest = 0;
    let mut current = 1;
    let mut prev = dates[0];
    for d in &dates[1..] {
        if *d - Duration::days(1) == prev {
            current += 1;
        } else {
            longest = longest.max(current);
            current = 1;
        }
        prev = *d;
    }
    longest.max(current)
}

async fn get_streak(State(s): State<FApiState>, Path(user_id): Path<String>) -> ApiResult {
    let rows =
        sqlx::query_scalar::<_, String>("SELECT date FROM logins WHERE user_id = ?1 ORDER BY date")
            .bind(&user_id)
            .fetch_all(&s.pool)
            .await
            .map_err(db_err)?;
    if rows.is_empty() {
        return Err(err(
            StatusCode::NOT_FOUND,
            "No login records found for the specified user",
        ));
    }
    let dates: Vec<NaiveDate> = rows
        .iter()
        .filter_map(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
        .collect();
    if dates.len() != rows.len() {
        // flask strptime would raise -> unhandled 500; we return JSON instead.
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "corrupt login date in db",
        ));
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "longest_streak": longest_streak(&dates) })),
    ))
}

// ------------------------- sentence mining (vocabulary) ----------------------

#[derive(sqlx::FromRow)]
struct VocabRow {
    id: i64,
    vocabulary_original: Option<String>,
    vocabulary_simplified: Option<String>,
    vocabulary_english: Option<String>,
    vocabulary_audio: Option<String>,
    word_type: Option<String>,
    notes: Option<String>,
    sentences: String,
}

#[derive(Deserialize)]
struct TextParserQuery {
    #[serde(rename = "userId")]
    user_id: Option<String>,
    #[serde(rename = "collectionName")]
    collection_name: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

fn missing_params() -> (StatusCode, Json<Value>) {
    err(StatusCode::BAD_REQUEST, "Missing required parameters")
}

async fn get_vocabulary(State(s): State<FApiState>, Query(q): Query<TextParserQuery>) -> ApiResult {
    let g = |v: &Option<String>| v.as_ref().filter(|v| !v.is_empty()).cloned();
    let (Some(user_id), Some(_collection), Some(p_tag), Some(s_tag)) = (
        g(&q.user_id),
        g(&q.collection_name),
        g(&q.p_tag),
        g(&q.s_tag),
    ) else {
        return Err(missing_params());
    };
    // flask: find({userId, p_tag, s_tag}) — collectionName is NOT in the filter.
    let rows = sqlx::query_as::<_, VocabRow>(
        "SELECT id, vocabulary_original, vocabulary_simplified, vocabulary_english, vocabulary_audio, word_type, notes, sentences
         FROM vocabulary WHERE userId = ?1 AND p_tag = ?2 AND s_tag = ?3 ORDER BY id",
    )
    .bind(user_id)
    .bind(p_tag)
    .bind(s_tag)
    .fetch_all(&s.pool)
    .await
    .map_err(db_err)?;

    let words: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let def = |v: Option<String>| v.unwrap_or_default();
            let sentences: Vec<Value> = serde_json::from_str::<Vec<Value>>(&r.sentences)
                .unwrap_or_default()
                .into_iter()
                .map(|s| {
                    let g = |k: &str| {
                        s.get(k)
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    };
                    json!({
                        "sentence_original": g("sentence_original"),
                        "sentence_simplified": g("sentence_simplified"),
                        "sentence_romaji": g("sentence_romaji"),
                        "sentence_english": g("sentence_english"),
                        "sentence_audio": g("sentence_audio"),
                        "sentence_picture": g("sentence_picture"),
                    })
                })
                .collect();
            json!({
                "id": r.id.to_string(),
                "vocabulary_original": def(r.vocabulary_original),
                "vocabulary_simplified": def(r.vocabulary_simplified),
                "vocabulary_english": def(r.vocabulary_english),
                "vocabulary_audio": def(r.vocabulary_audio),
                "word_type": def(r.word_type),
                "notes": def(r.notes),
                "sentences": sentences,
            })
        })
        .collect();
    Ok((StatusCode::OK, Json(json!({ "words": words }))))
}

async fn create_vocabulary_record(
    State(s): State<FApiState>,
    Json(body): Json<Value>,
) -> ApiResult {
    let get = |k: &str| get_str(&body, k);
    let required = [
        get("userId"),
        get("collectionName"),
        get("p_tag"),
        get("s_tag"),
        get("vocabulary_original"),
    ];
    if required
        .iter()
        .any(|v| v.as_ref().is_none_or(String::is_empty))
    {
        return Err(missing_params());
    }
    let [Some(user_id), Some(collection), Some(p_tag), Some(s_tag), Some(vocab)] = required else {
        return Err(missing_params());
    };
    let sentences = body
        .get("sentences")
        .cloned()
        .unwrap_or(Value::Array(vec![]));
    let result = sqlx::query(
        "INSERT INTO vocabulary
         (userId, collection_name, vocabulary_original, p_tag, s_tag, lang, difficulty,
          vocabulary_simplified, vocabulary_english, vocabulary_audio, word_type, notes, sentences)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )
    .bind(&user_id)
    .bind(&collection)
    .bind(&vocab)
    .bind(&p_tag)
    .bind(&s_tag)
    .bind(get("lang"))
    .bind(get("difficulty").unwrap_or_default())
    .bind(get("vocabulary_simplified").unwrap_or_default())
    .bind(get("vocabulary_english").unwrap_or_default())
    .bind(get("vocabulary_audio").unwrap_or_default())
    .bind(get("word_type").unwrap_or_default())
    .bind(get("notes").unwrap_or_default())
    .bind(serde_json::to_string(&sentences).unwrap_or_default())
    .execute(&s.pool)
    .await
    .map_err(db_err)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "message": "Document inserted successfully",
            "id": result.last_insert_rowid().to_string(),
        })),
    ))
}

async fn update_vocabulary_record(
    State(s): State<FApiState>,
    Path(record_id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    // flask: ObjectId(record_id) raises -> 500 {"error": str(e)}
    let Ok(id) = record_id.parse::<i64>() else {
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            bson_invalid_id(&record_id),
        ));
    };
    let exists = sqlx::query_scalar::<_, i64>("SELECT id FROM vocabulary WHERE id = ?1")
        .bind(id)
        .fetch_optional(&s.pool)
        .await
        .map_err(db_err)?;
    if exists.is_none() {
        return Err(err(StatusCode::NOT_FOUND, "Document not found"));
    }
    if let Some(difficulty) = get_str(&body, "difficulty") {
        sqlx::query("UPDATE vocabulary SET difficulty = ?1 WHERE id = ?2")
            .bind(difficulty)
            .bind(id)
            .execute(&s.pool)
            .await
            .map_err(db_err)?;
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Document updated successfully" })),
    ))
}

async fn delete_vocabulary(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    let get = |k: &str| get_str(&body, k);
    let required = [
        get("userId"),
        get("collectionName"),
        get("p_tag"),
        get("s_tag"),
        get("id"),
    ];
    if required
        .iter()
        .any(|v| v.as_ref().is_none_or(String::is_empty))
    {
        return Err(missing_params());
    }
    let [Some(user_id), Some(_collection), Some(p_tag), Some(s_tag), Some(vocab_id)] = required
    else {
        return Err(missing_params());
    };
    // flask checks params first, then ObjectId(vocab_id) raises -> 500
    let Ok(id) = vocab_id.parse::<i64>() else {
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            bson_invalid_id(&vocab_id),
        ));
    };
    // flask filter: {_id, userId, p_tag, s_tag} — collection_name NOT in filter.
    let result = sqlx::query(
        "DELETE FROM vocabulary WHERE id = ?1 AND userId = ?2 AND p_tag = ?3 AND s_tag = ?4",
    )
    .bind(id)
    .bind(&user_id)
    .bind(&p_tag)
    .bind(&s_tag)
    .execute(&s.pool)
    .await
    .map_err(db_err)?;
    if result.rows_affected() == 0 {
        return Err(err(StatusCode::NOT_FOUND, "No matching document found"));
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Vocabulary deleted successfully" })),
    ))
}

async fn store_vocabulary_data(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    if body.get("userId").is_none() {
        return Err(err(StatusCode::BAD_REQUEST, "userId is missing"));
    }
    let get = |k: &str| get_str(&body, k);
    let sentences = body
        .get("sentences")
        .cloned()
        .unwrap_or(Value::Array(vec![]));
    sqlx::query(
        "INSERT INTO vocabulary
         (userId, difficulty, p_tag, s_tag, lang, sentences, vocabulary_audio, vocabulary_english,
          vocabulary_original, vocabulary_simplified, word_type, notes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )
    .bind(get("userId"))
    .bind(get("difficulty"))
    .bind(get("p_tag"))
    .bind(get("s_tag"))
    .bind(get("lang"))
    .bind(serde_json::to_string(&sentences).unwrap_or_default())
    .bind(get("vocabulary_audio"))
    .bind(get("vocabulary_english"))
    .bind(get("vocabulary_original"))
    .bind(get("vocabulary_simplified"))
    .bind(get("word_type"))
    .bind(get("notes").unwrap_or_default())
    .execute(&s.pool)
    .await
    .map_err(db_err)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "message": "Vocabulary data stored successfully" })),
    ))
}

// ------------------------- mecab user vocabulary -----------------------------

async fn add_user_vocabulary(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    // flask: `if "userId" not in data` — presence check, not truthiness.
    if body.get("userId").is_none() {
        return Err(err(StatusCode::BAD_REQUEST, "userId is missing"));
    }
    let get = |k: &str| get_str(&body, k);
    let user_id = get("userId");
    let original = get("original");
    let dictionary = get("dictionary");
    let furigana = get("furigana");
    let status = get("status").unwrap_or_else(|| "unknown".into());

    // flask update_one({userId, original}, $set, upsert=True); `IS ?` matches
    // NULL like mongo's None-matches-missing.
    let existing = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM mecab_words WHERE userId IS ?1 AND original IS ?2 ORDER BY id LIMIT 1",
    )
    .bind(&user_id)
    .bind(&original)
    .fetch_optional(&s.pool)
    .await
    .map_err(db_err)?;
    match existing {
        Some(id) => {
            sqlx::query(
                "UPDATE mecab_words SET dictionary = ?1, furigana = ?2, status = ?3 WHERE id = ?4",
            )
            .bind(&dictionary)
            .bind(&furigana)
            .bind(&status)
            .bind(id)
            .execute(&s.pool)
            .await
            .map_err(db_err)?;
        }
        None => {
            sqlx::query(
                "INSERT INTO mecab_words (userId, original, dictionary, furigana, status)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(&user_id)
            .bind(&original)
            .bind(&dictionary)
            .bind(&furigana)
            .bind(&status)
            .execute(&s.pool)
            .await
            .map_err(db_err)?;
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({ "message": "User vocabulary data added/updated successfully" })),
    ))
}

async fn enhance_vocabulary(State(s): State<FApiState>, Json(body): Json<Value>) -> ApiResult {
    // flask: `if not userId` — falsy check.
    let user_id = get_str(&body, "userId").filter(|u| !u.is_empty());
    let Some(user_id) = user_id else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "userId is missing in the payload",
        ));
    };
    let data = body
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut enhanced: Vec<Value> = Vec::new();
    for sentence in data {
        let mut enhanced_sentence: Vec<Value> = Vec::new();
        if let Value::Array(words) = sentence {
            for word in words {
                let mut word = word;
                let status = if let Some(original) = word.get("original").and_then(Value::as_str) {
                    sqlx::query_scalar::<_, Option<String>>(
                        "SELECT status FROM mecab_words WHERE userId = ?1 AND original = ?2 ORDER BY id LIMIT 1",
                    )
                    .bind(&user_id)
                    .bind(original)
                    .fetch_optional(&s.pool)
                    .await
                    .map_err(db_err)?
                    .flatten()
                    .unwrap_or_else(|| "unknown".into())
                } else {
                    "unknown".into()
                };
                if let Value::Object(m) = &mut word {
                    m.insert("status".into(), Value::String(status));
                }
                enhanced_sentence.push(word);
            }
        }
        enhanced.push(Value::Array(enhanced_sentence));
    }
    Ok((StatusCode::OK, Json(Value::Array(enhanced))))
}

// ------------------------- tests ---------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn streak_single_login() {
        assert_eq!(longest_streak(&[d("2024-01-01")]), 1);
    }

    #[test]
    fn streak_consecutive() {
        let dates = [d("2024-01-01"), d("2024-01-02"), d("2024-01-03")];
        assert_eq!(longest_streak(&dates), 3);
    }

    #[test]
    fn streak_gap_resets() {
        let dates = [
            d("2024-01-01"),
            d("2024-01-02"),
            d("2024-01-05"),
            d("2024-01-06"),
            d("2024-01-07"),
            d("2024-01-10"),
        ];
        assert_eq!(longest_streak(&dates), 3);
    }

    #[test]
    fn streak_duplicate_days_reset_like_flask() {
        // flask: same-day duplicate breaks the chain (date - 1day != prev).
        let dates = [d("2024-01-01"), d("2024-01-01"), d("2024-01-02")];
        assert_eq!(longest_streak(&dates), 2);
    }

    #[test]
    fn adjust_frequency_empty() {
        assert_eq!(
            adjust_frequency_and_shuffle(Vec::<Value>::new()),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn adjust_frequency_counts() {
        // total 10: easy->2, medium->4, hard->6, unknown->8, but each
        // category only contributes min(pick, available*ceil).
        let mk = |difficulty: &str, n: usize| {
            (0..n)
                .map(|i| json!({ "difficulty": difficulty, "n": i }))
                .collect::<Vec<_>>()
        };
        let mut items = mk("easy", 3);
        items.extend(mk("hard", 2));
        let out = adjust_frequency_and_shuffle(items.clone());
        // easy: int(5*0.2)=1 -> 1 item; hard: int(5*0.6)=3 -> 2*1 + 1 = 3 items
        assert_eq!(out.len(), 4);
        let easy = out
            .iter()
            .filter(|v| v.get("difficulty").and_then(Value::as_str) == Some("easy"))
            .count();
        assert_eq!(easy, 1);
    }

    #[test]
    fn bson_message_shape() {
        assert!(bson_invalid_id("abc").starts_with("'abc' is not a valid ObjectId"));
    }
}
