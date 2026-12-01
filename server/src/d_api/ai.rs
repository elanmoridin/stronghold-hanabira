//! OpenAI-backed endpoints (handleOpenAIRequest) + /deepl-translate.
//!
//! Faithful port: prompts verbatim, validation order/messages, max lengths,
//! MAX_CALLS counter (persisted in the app db, migration 0003 — legacy used
//! callCount.json), 1h in-memory cache keyed `${type}-sha256(prompt+type)`.
//! Without HANABIRA_OPENAI_API_KEY every call fails like the legacy dummy key:
//! 400 {error: "An error occurred while calling the OpenAI API."}.
//! Keys are never logged.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{err, js_length, js_truthy, parse_body, DApiState};

#[derive(Clone, Default)]
pub struct AiConfig {
    pub openai_api_key: Option<String>,
    pub openai_base_url: String,
    pub model_basic: String,
    pub model_advanced: String,
    pub deepl_api_key: Option<String>,
}

impl std::fmt::Debug for AiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiConfig")
            .field(
                "openai_api_key",
                &self.openai_api_key.as_ref().map(|_| "<set>"),
            )
            .field("openai_base_url", &self.openai_base_url)
            .field("model_basic", &self.model_basic)
            .field("model_advanced", &self.model_advanced)
            .field(
                "deepl_api_key",
                &self.deepl_api_key.as_ref().map(|_| "<set>"),
            )
            .finish()
    }
}

impl AiConfig {
    pub fn from_env() -> Self {
        let nonempty = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Self {
            openai_api_key: nonempty("HANABIRA_OPENAI_API_KEY"),
            openai_base_url: nonempty("HANABIRA_OPENAI_BASE_URL")
                .unwrap_or_else(|| "https://api.openai.com/v1".into()),
            model_basic: nonempty("HANABIRA_OPENAI_MODEL_BASIC")
                .unwrap_or_else(|| GPT_MODEL_BASIC.into()),
            model_advanced: nonempty("HANABIRA_OPENAI_MODEL_ADVANCED")
                .unwrap_or_else(|| GPT_MODEL_ADVANCED.into()),
            deepl_api_key: nonempty("HANABIRA_DEEPL_API_KEY"),
        }
    }
}

const GPT_MODEL_BASIC: &str = "gpt-4o-mini";
const GPT_MODEL_ADVANCED: &str = "gpt-4o";
const MAX_PROMPT_LENGTH: usize = 200;
const MAX_TRANSLATION_PROMPT_LENGTH: usize = 4000;
const MAX_SENTENCE_PROMPT_LENGTH: usize = 100;
const MAX_CALLS: i64 = 2000;
const CACHE_TTL: Duration = Duration::from_secs(60 * 60);

// ---- prompts (verbatim from main_server.js, incl. trailing spaces) ----------

const SYSTEM_PROMPT: &str = "You are a teacher of Japanese and Korean language. Explain grammar of provided Japanese or Korean sentence in detail, explanation is in English. Return answer in Markdown format with Markdown formatting so the output is readable.";
const TRANSLATION_PROMPT: &str = "You are a translator. Translate the provided Japanese or Korean text to English. Return answer in Markdown format with Markdown formatting so the output is readable.";
const TRANSLATION_SBS_PROMPT: &str = "You are a translator. Translate the provided Japanese or Korean text to English. Translate side by side. Translate side by side in Markdown. Create side by side Markdown table. Ensure proper Markdown spacing, so it can be rendered correctly. Make it nicely formatted. Return answer in Markdown format with Markdown formatting so the output is readable.";
const SUMMARY_PROMPT: &str = "You are a summarizer. Summarize the provided text in a concise manner. But be also rather detailed in your text summary. Return the summary in Markdown format with Markdown formatting so the output is readable.";
const SENTIMENT_PROMPT: &str = "You are a sentiment analyzer. Analyze the sentiment of the provided text in very detailed way. Use example sentences from original text. Return the result in Markdown format with Markdown formatting so the output is readable.";
const PARSE_TREE_PROMPT: &str = "You are a parse tree linguistic analyzer, analyze phrases and parts of speech. Analyze provided sentence and return its parse tree in JSON format. If the input sentece is in English, add descriptions in Japanese. Keys will be: type, value, translation, children. Return parse tree in JSON format, return only JSON structure, nothing else.";

const PAYLOAD_STRUCTURE: &str = r#"

Incoming word will be Japanese or Korean.
Logical hierarchical breakdown is required.
Provide 3 levels of hierarchy where possible.
Provide the results as a hierarchical JSON array of objects.
Returned data is in the following JSON format only. 
Ensure no additional text or explanations, just the JSON.
Data under "usage" key will be in English.
Data under "example" key will be in target language (and in English in brackets),
So for example Japanese sentence and English translation or Korean sentence and English translation.
Objects should have child objects where possible to show hierarchy, very important.
You must have 3 hierarchy levels where possible.
Output is supposed to teach students.
Provide long JSON so we have complex nested structure.
Provide as complex JSON as possible. 

Example output format:

{
  word: "",
  meaning: "",
  readings: [""],
  usage: "",
  children: [
    {
      word: "",
      meaning: "",
      example: "",
      readings: [""],
      usage: "",
      children: []
    },
    {
      word: "",
      meaning: "",
      example: "",
      readings: [""],
      usage: "",
      children: [
        {
          word: "",
          meaning: "",
          example: "",
          readings: [""],
          usage: ""
        }
      ]
    },
    {
      word: "",
      meaning: "",
      example: "",
      readings: [""],
      usage: "",
      children: [
        {
          word: "",
          meaning: "",
          example: "",
          readings: [""],
          usage: ""
        }
      ]
    },
    {
      word: "",
      meaning: "",
      example: "",
      readings: [""],
      usage: "",
      children: []
    },
    {
      word: "",
      meaning: "",
      example: "",
      readings: [""],
      usage: "",
      children: []
    },
    {
      word: "",
      meaning: "",
      example: "",
      readings: [""],
      usage: "",
      children: []
    },
    {
      word: "",
      meaning: "",
      example: "",
      readings: [""],
      usage: "",
      children: []
    }
  ]
}"#;

fn word_prompt(head: &str) -> String {
    format!("{head}\n{PAYLOAD_STRUCTURE}")
}

/// (system prompt, max length) per legacy promptType.
fn prompt_for(kind: &str) -> Option<(String, usize)> {
    Some(match kind {
        "grammar" => (SYSTEM_PROMPT.into(), MAX_PROMPT_LENGTH),
        "translation" => (TRANSLATION_PROMPT.into(), MAX_TRANSLATION_PROMPT_LENGTH),
        "translation-sbs" => (TRANSLATION_SBS_PROMPT.into(), MAX_TRANSLATION_PROMPT_LENGTH),
        "summary" => (SUMMARY_PROMPT.into(), MAX_TRANSLATION_PROMPT_LENGTH),
        "sentiment" => (SENTIMENT_PROMPT.into(), MAX_TRANSLATION_PROMPT_LENGTH),
        "parse-tree" => (PARSE_TREE_PROMPT.into(), MAX_SENTENCE_PROMPT_LENGTH),
        "verb-conjugation" => (
            word_prompt("You are an expert in Japanese and Korean verb conjugation. \nFor the given word, return a hierarchical breakdown of its conjugation. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "word-similarity" => (
            word_prompt("You are an expert linguist in Japanese and Korean. \nFor the given word, identify words with related meanings or that share contextual usage. \nEach object includes the similar word and a brief description of the relationship. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "synonyms" => (
            word_prompt("You are a synonym expert in Japanese, and Korean. \nFor the given word, provide a JSON of synonyms, hierarchy rank by relevance. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "antonyms" => (
            word_prompt("You are a linguistic expert in Japanese and Korean. \nFor the given word, provide a JSON  of antonyms, hierarchy rank by relevance. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "hypernyms" => (
            word_prompt("You are an expert in lexical hierarchies in Japanese and Korean. \nFor the given word, identify its hypernyms (more general terms that encompass the word). \nProvide the results as a JSON of hypernyms. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "hyponyms" => (
            word_prompt("You are an expert in lexical hierarchies in Japanese and Korean. \nFor the given word, identify its hyponyms (more specific terms under the word's category). \nProvide the results as a hierarchycal JSON of hyponyms. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "collocations" => (
            word_prompt("You are an expert in collocations and phraseology in Japanese and Korean. \nFor the given word, provide a JSON of common collocations where this word appears. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "part-of-speech" => (
            word_prompt("You are an expert linguist in Japanese and Korean. \nFor the given word, provide its possible parts of speech and corresponding examples in a JSON format. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "idioms" => (
            word_prompt("You are an expert in idiomatic expressions and phrasal verbs in Japanese and Korean. \nFor the given word, provide a JSON of idioms or phrasal verbs where this word appears. \nEach object should include the expression and its meaning. "),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        "pronounciation-similarity" => (
            word_prompt("You are an expert in phonetics and linguistics in Japanese and Korean. \nFor the given word, provide a JSON of words that are phonetically similar or share similar syllable structures. \nSo provide words that sound similar and can confuse students. So show words that typically cause confusion.\nProvide words that have similar Kanji, that can be confusing (when given Japanese word)."),
            MAX_SENTENCE_PROMPT_LENGTH,
        ),
        _ => return None,
    })
}

pub struct Ai {
    pub config: AiConfig,
    cache: Mutex<HashMap<String, (Instant, Value)>>,
}

impl Ai {
    pub fn new(config: AiConfig) -> Self {
        Self {
            config,
            cache: Mutex::new(HashMap::new()),
        }
    }
}

/// JS `String(v)` for the cache key concatenation (userPrompt + promptType).
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        Value::Null => "null".into(),
        other => super::mecab::js_stringify(other).unwrap_or_default(),
    }
}

fn cache_key(user_prompt: &Value, kind: &str) -> String {
    let mut h = Sha256::new();
    h.update(js_string(user_prompt).as_bytes());
    h.update(kind.as_bytes());
    format!("{kind}-{:x}", h.finalize())
}

async fn read_call_count(s: &DApiState) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT count FROM ai_call_count WHERE id = 1")
        .fetch_optional(&s.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or(0)
}

async fn increment_call_count(s: &DApiState) {
    if let Err(e) = sqlx::query(
        "INSERT INTO ai_call_count (id, count) VALUES (1, 1)
         ON CONFLICT(id) DO UPDATE SET count = count + 1",
    )
    .execute(&s.pool)
    .await
    {
        tracing::error!(error = %e, "Error writing call count");
    }
}

/// handleOpenAIRequest. Err = the thrown Error message.
async fn handle_openai_request(
    s: &DApiState,
    user_prompt: Option<&Value>,
    kind: &str,
    advanced: bool,
) -> Result<Value, String> {
    let Some((prompt, max_length)) = prompt_for(kind) else {
        return Err("Invalid prompt type.".into());
    };
    if !js_truthy(user_prompt) {
        return Err("userPrompt is required.".into());
    }
    let user_prompt = user_prompt.expect("truthy");
    if js_length(user_prompt).is_some_and(|l| l > max_length) {
        return Err(format!(
            "userPrompt exceeds maximum length of {max_length} characters."
        ));
    }
    if read_call_count(s).await >= MAX_CALLS {
        return Err("API call limit exceeded. Please try again later.".into());
    }
    let key = cache_key(user_prompt, kind);
    {
        let cache = s.ai.cache.lock().expect("cache lock");
        if let Some((at, resp)) = cache.get(&key) {
            if at.elapsed() < CACHE_TTL {
                return Ok(resp.clone());
            }
        }
    }

    const API_ERR: &str = "An error occurred while calling the OpenAI API.";
    let Some(api_key) = s.ai.config.openai_api_key.as_deref() else {
        return Err(API_ERR.into());
    };
    let model = if advanced {
        &s.ai.config.model_advanced
    } else {
        &s.ai.config.model_basic
    };
    let url = format!(
        "{}/chat/completions",
        s.ai.config.openai_base_url.trim_end_matches('/')
    );
    let req = json!({
        "model": model,
        "messages": [
            { "role": "system", "content": prompt },
            { "role": "user", "content": user_prompt },
        ],
    });
    let resp = s
        .http
        .post(url)
        .bearer_auth(api_key)
        .json(&req)
        .send()
        .await
        .map_err(|e| {
            tracing::error!(error = %e.without_url(), "Error calling OpenAI API");
            API_ERR.to_string()
        })?;
    if !resp.status().is_success() {
        tracing::error!(status = %resp.status(), "Error calling OpenAI API");
        return Err(API_ERR.into());
    }
    let body: Value = resp.json().await.map_err(|_| API_ERR.to_string())?;

    increment_call_count(s).await;
    s.ai.cache
        .lock()
        .expect("cache lock")
        .insert(key, (Instant::now(), body.clone()));
    Ok(body)
}

fn bad_request(msg: &str) -> Response {
    err(StatusCode::BAD_REQUEST, msg).into_response()
}

async fn ai_endpoint(
    s: DApiState,
    headers: HeaderMap,
    bytes: Bytes,
    kind: &'static str,
    advanced: bool,
) -> Response {
    let body = match parse_body(&headers, &bytes) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match handle_openai_request(&s, body.get("userPrompt"), kind, advanced).await {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(m) => bad_request(&m),
    }
}

macro_rules! ai_handlers {
    ($($name:ident => ($kind:literal, $adv:expr)),* $(,)?) => {
        $(
            pub async fn $name(State(s): State<DApiState>, headers: HeaderMap, bytes: Bytes) -> Response {
                ai_endpoint(s, headers, bytes, $kind, $adv).await
            }
        )*
    };
}

ai_handlers! {
    grammar => ("grammar", false),
    translate => ("translation", false),
    translate_side_by_side => ("translation-sbs", false),
    summary => ("summary", false),
    sentiment => ("sentiment", false),
    verb_conjugation => ("verb-conjugation", true),
    word_similarity => ("word-similarity", true),
    synonyms => ("synonyms", true),
    antonyms => ("antonyms", true),
    hypernyms => ("hypernyms", true),
    hyponyms => ("hyponyms", true),
    collocations => ("collocations", true),
    part_of_speech => ("part-of-speech", true),
    idioms => ("idioms", true),
    pronounciation_similarity => ("pronounciation-similarity", true),
}

pub async fn metrics(State(s): State<DApiState>) -> Response {
    let count = read_call_count(&s).await;
    let cost = format!("{:.2}", count as f64 * 0.002);
    (
        StatusCode::OK,
        Json(json!({ "callCount": count, "estimatedCost": format!("${cost}") })),
    )
        .into_response()
}

pub async fn parse_tree(State(s): State<DApiState>, headers: HeaderMap, bytes: Bytes) -> Response {
    let body = match parse_body(&headers, &bytes) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let sentence = body.get("sentence");
    if !js_truthy(sentence) {
        return bad_request("Sentence is required.");
    }
    let resp = match handle_openai_request(&s, sentence, "parse-tree", true).await {
        Ok(v) => v,
        Err(m) => return bad_request(&m),
    };
    let Some(content) = resp
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
    else {
        return bad_request("Cannot read properties of undefined (reading 'message')");
    };
    let parse_tree = content.replace("```json", "").replace("```", "");
    let mut out = serde_json::Map::new();
    out.insert("parseTree".into(), Value::String(parse_tree));
    if let Some(m) = resp.get("model") {
        out.insert("model".into(), m.clone());
    }
    if let Some(t) = resp.pointer("/usage/total_tokens") {
        out.insert("tokensUsed".into(), t.clone());
    }
    out.insert(
        "callTimestamp".into(),
        Value::String(
            chrono::Utc::now()
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string(),
        ),
    );
    (StatusCode::OK, Json(Value::Object(out))).into_response()
}

// ---------- /deepl-translate -----------------------------------------------------

pub async fn deepl_translate(
    State(s): State<DApiState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match parse_body(&headers, &bytes) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let text = body.get("japaneseText");
    if !js_truthy(text) {
        return bad_request("No text provided");
    }
    let text = text.expect("truthy");
    if js_length(text).is_some_and(|l| l > 10000) {
        return bad_request("Text exceeds the maximum allowed length of 10,000 characters");
    }
    let failed = || {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Translation failed" })),
        )
            .into_response()
    };
    let Some(key) = s.ai.config.deepl_api_key.as_deref() else {
        return failed();
    };
    let Value::String(text) = text else {
        return failed();
    };
    let host = if key.ends_with(":fx") {
        "https://api-free.deepl.com"
    } else {
        "https://api.deepl.com"
    };
    let res = s
        .http
        .post(format!("{host}/v2/translate"))
        .header("Authorization", format!("DeepL-Auth-Key {key}"))
        .json(&json!({ "text": [text], "source_lang": "JA", "target_lang": "EN-US" }))
        .send()
        .await;
    let v: Value = match res {
        Ok(r) if r.status().is_success() => match r.json().await {
            Ok(v) => v,
            Err(_) => return failed(),
        },
        Ok(r) => {
            tracing::error!(status = %r.status(), "Translation error");
            return failed();
        }
        Err(e) => {
            tracing::error!(error = %e.without_url(), "Translation error");
            return failed();
        }
    };
    match v.pointer("/translations/0/text") {
        Some(t) => (StatusCode::OK, Json(json!({ "translatedText": t }))).into_response(),
        None => failed(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_table() {
        assert_eq!(prompt_for("grammar").unwrap().1, 200);
        assert_eq!(prompt_for("summary").unwrap().1, 4000);
        assert_eq!(prompt_for("idioms").unwrap().1, 100);
        assert!(prompt_for("nope").is_none());
        let syn = prompt_for("synonyms").unwrap().0;
        assert!(syn.starts_with("You are a synonym expert in Japanese, and Korean. \n"));
        assert!(syn.contains("\n\n\nIncoming word will be Japanese or Korean."));
        assert!(syn.ends_with("      children: []\n    }\n  ]\n}"));
    }

    #[test]
    fn cache_key_format() {
        let k = cache_key(&json!("abc"), "grammar");
        assert!(k.starts_with("grammar-"));
        assert_eq!(k.len(), "grammar-".len() + 64);
    }
}
