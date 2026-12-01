//! hanabira-build-reference: builds reference.db (SQLite + FTS5) from the
//! hanabira seed JSON files. Replaces the 7 legacy Node seeding scripts
//! (backend/express/seeding_scripts/*) which inserted the same data into
//! MongoDB. The output db is an immutable, redistributable artifact that the
//! Rust server opens read-only.
//!
//! Fidelity notes (matching legacy behavior):
//! - Duplicate titles/words are kept (the mongo unique constraints were
//!   disabled in the seed scripts).
//! - `json_data/` loaders use the same prefixes as the JS loaders:
//!   grammar_<lang>_*, words_*, sentences_*, wordsTanos_*.
//!   (so backup_*, test_*, kana.json, *_TOTAL.json stay excluded)
//! - kanji/ and reading/ load every *.json file in the directory.
//! - Word<->sentence links are NOT materialized: legacy linked
//!   sentence.key == word.vocabulary_original, and the API can join on that.

mod dict;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::Parser;
use rusqlite::{params, Connection};
use serde::Deserialize;

const BUILDER_VERSION: &str = env!("CARGO_PKG_VERSION");
const GRAMMAR_LANGS: [&str; 5] = ["ja", "kr", "cn", "th", "vn"];

#[derive(Parser)]
#[command(
    name = "hanabira-build-reference",
    about = "Build reference.db (SQLite + FTS5) from hanabira seed JSON"
)]
struct Cli {
    /// Path to backend/express (the seed data root)
    #[arg(long)]
    seed_dir: PathBuf,

    /// Output path for reference.db (overwritten if it exists)
    #[arg(long)]
    out: PathBuf,

    /// Optional JMdict (yomitan term banks) zip; builds the jmdict table
    #[arg(long)]
    jmdict_zip: Option<PathBuf>,

    /// Optional kanjidic2.xml.gz; builds the kanjidic table
    #[arg(long)]
    kanjidic_gz: Option<PathBuf>,
}

#[derive(Default)]
struct Stats {
    inserted: usize,
    skipped: usize,
}

// ---------- record types (serde defaults: legacy data has missing fields) --

#[derive(Deserialize, Default)]
struct GrammarRec {
    title: Option<String>,
    short_explanation: Option<String>,
    long_explanation: Option<String>,
    formation: Option<String>,
    examples: Option<serde_json::Value>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

#[derive(Deserialize, Default)]
struct WordRec {
    vocabulary_original: Option<String>,
    vocabulary_simplified: Option<String>,
    vocabulary_english: Option<String>,
    vocabulary_audio: Option<String>,
    word_type: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

#[derive(Deserialize, Default)]
struct SentenceRec {
    sentence_original: Option<String>,
    sentence_simplified: Option<String>,
    sentence_romaji: Option<String>,
    sentence_english: Option<String>,
    sentence_audio: Option<String>,
    sentence_picture: Option<String>,
    key: Option<String>,
}

#[derive(Deserialize, Default)]
struct KanjiRec {
    kanji: Option<String>,
    reading: Option<String>,
    k_audio: Option<String>,
    #[serde(rename = "exampleWord")]
    example_word: Option<String>,
    #[serde(rename = "exampleReading")]
    example_reading: Option<String>,
    translation: Option<String>,
    audio: Option<String>,
    p_tag: Option<String>,
    s_tag: Option<String>,
}

#[derive(Deserialize, Default)]
struct KanaRec {
    char: Option<String>,
    romaji: Option<String>,
}

// ---------- helpers --------------------------------------------------------

/// List *.json files in `dir` whose name starts with `prefix` ("" = all),
/// sorted for deterministic builds.
fn json_files(dir: &Path, prefix: &str) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("reading dir {}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "json")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(prefix))
        })
        .collect();
    files.sort();
    Ok(files)
}

fn parse_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

fn opt(p: &Option<String>) -> rusqlite::types::Value {
    match p {
        Some(s) => rusqlite::types::Value::Text(s.clone()),
        None => rusqlite::types::Value::Null,
    }
}

// ---------- schema ---------------------------------------------------------

fn create_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE grammar (
            id INTEGER PRIMARY KEY,
            lang TEXT NOT NULL,
            title TEXT NOT NULL,
            short_explanation TEXT,
            long_explanation TEXT,
            formation TEXT,
            examples_json TEXT,
            p_tag TEXT,
            s_tag TEXT
        );
        CREATE INDEX idx_grammar_tags ON grammar(lang, p_tag, s_tag);
        CREATE INDEX idx_grammar_title ON grammar(lang, title);

        CREATE TABLE words (
            id INTEGER PRIMARY KEY,
            vocabulary_original TEXT NOT NULL,
            vocabulary_simplified TEXT,
            vocabulary_english TEXT,
            vocabulary_audio TEXT,
            word_type TEXT,
            p_tag TEXT,
            s_tag TEXT
        );
        CREATE INDEX idx_words_tags ON words(p_tag, s_tag);
        CREATE INDEX idx_words_original ON words(vocabulary_original);

        CREATE TABLE words_tanos (
            id INTEGER PRIMARY KEY,
            vocabulary_original TEXT NOT NULL,
            vocabulary_simplified TEXT,
            vocabulary_english TEXT,
            vocabulary_audio TEXT,
            word_type TEXT,
            p_tag TEXT,
            s_tag TEXT
        );
        CREATE INDEX idx_words_tanos_tags ON words_tanos(p_tag, s_tag);
        CREATE INDEX idx_words_tanos_original ON words_tanos(vocabulary_original);

        CREATE TABLE sentences (
            id INTEGER PRIMARY KEY,
            sentence_original TEXT NOT NULL,
            sentence_simplified TEXT,
            sentence_romaji TEXT,
            sentence_english TEXT,
            sentence_audio TEXT,
            sentence_picture TEXT,
            key TEXT
        );
        CREATE INDEX idx_sentences_key ON sentences(key);

        CREATE TABLE kanji (
            id INTEGER PRIMARY KEY,
            kanji TEXT,
            reading TEXT,
            k_audio TEXT,
            example_word TEXT,
            example_reading TEXT,
            translation TEXT,
            audio TEXT,
            p_tag TEXT,
            s_tag TEXT
        );
        CREATE INDEX idx_kanji_tags ON kanji(p_tag, s_tag);
        CREATE INDEX idx_kanji_char ON kanji(kanji);

        CREATE TABLE reading (
            id INTEGER PRIMARY KEY,
            key TEXT NOT NULL UNIQUE,
            title TEXT,
            title_romaji TEXT,
            title_jp TEXT,
            p_tag TEXT,
            s_tag TEXT,
            doc TEXT NOT NULL
        );

        CREATE TABLE kana (
            id INTEGER PRIMARY KEY,
            char TEXT,
            romaji TEXT
        );

        CREATE TABLE meta (
            key TEXT PRIMARY KEY,
            value TEXT
        );

        -- FTS5 indexes (trigram: works for CJK substrings and latin alike).
        -- External-content tables; the db is rebuilt whole, so no triggers.
        -- LIMITATION: trigram can't match queries shorter than 3 chars —
        -- the API layer must LIKE-fallback for 1–2 char CJK queries.
        CREATE VIRTUAL TABLE words_fts USING fts5(
            vocabulary_original, vocabulary_simplified, vocabulary_english,
            content='words', content_rowid='id', tokenize='trigram'
        );
        CREATE VIRTUAL TABLE words_tanos_fts USING fts5(
            vocabulary_original, vocabulary_simplified, vocabulary_english,
            content='words_tanos', content_rowid='id', tokenize='trigram'
        );
        CREATE VIRTUAL TABLE sentences_fts USING fts5(
            sentence_original, sentence_english,
            content='sentences', content_rowid='id', tokenize='trigram'
        );
        CREATE VIRTUAL TABLE grammar_fts USING fts5(
            title, short_explanation, long_explanation,
            content='grammar', content_rowid='id', tokenize='trigram'
        );
        ",
    )?;
    Ok(())
}

fn populate_fts(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        INSERT INTO words_fts(rowid, vocabulary_original, vocabulary_simplified, vocabulary_english)
            SELECT id, vocabulary_original, vocabulary_simplified, vocabulary_english FROM words;
        INSERT INTO words_tanos_fts(rowid, vocabulary_original, vocabulary_simplified, vocabulary_english)
            SELECT id, vocabulary_original, vocabulary_simplified, vocabulary_english FROM words_tanos;
        INSERT INTO sentences_fts(rowid, sentence_original, sentence_english)
            SELECT id, sentence_original, sentence_english FROM sentences;
        INSERT INTO grammar_fts(rowid, title, short_explanation, long_explanation)
            SELECT id, title, short_explanation, long_explanation FROM grammar;
        ",
    )?;
    Ok(())
}

// ---------- loaders --------------------------------------------------------

fn load_grammar(tx: &Connection, seed: &Path) -> Result<Stats> {
    let mut stats = Stats::default();
    let mut stmt = tx.prepare(
        "INSERT INTO grammar (lang, title, short_explanation, long_explanation, formation, examples_json, p_tag, s_tag)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for lang in GRAMMAR_LANGS {
        let dir = seed.join("json_data");
        for file in json_files(&dir, &format!("grammar_{lang}_"))? {
            for rec in parse_file::<GrammarRec>(&file)? {
                let Some(title) = &rec.title else {
                    stats.skipped += 1;
                    continue;
                };
                let examples = rec
                    .examples
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?;
                stmt.execute(params![
                    lang,
                    title,
                    opt(&rec.short_explanation),
                    opt(&rec.long_explanation),
                    opt(&rec.formation),
                    examples,
                    opt(&rec.p_tag),
                    opt(&rec.s_tag),
                ])?;
                stats.inserted += 1;
            }
        }
    }
    Ok(stats)
}

fn load_words_like(tx: &Connection, seed: &Path, prefix: &str, table: &str) -> Result<Stats> {
    let mut stats = Stats::default();
    let sql = format!(
        "INSERT INTO {table} (vocabulary_original, vocabulary_simplified, vocabulary_english, vocabulary_audio, word_type, p_tag, s_tag)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
    );
    let mut stmt = tx.prepare(&sql)?;
    for file in json_files(&seed.join("json_data"), prefix)? {
        for rec in parse_file::<WordRec>(&file)? {
            let Some(original) = &rec.vocabulary_original else {
                stats.skipped += 1;
                continue;
            };
            stmt.execute(params![
                original,
                opt(&rec.vocabulary_simplified),
                opt(&rec.vocabulary_english),
                opt(&rec.vocabulary_audio),
                opt(&rec.word_type),
                opt(&rec.p_tag),
                opt(&rec.s_tag),
            ])?;
            stats.inserted += 1;
        }
    }
    Ok(stats)
}

fn load_sentences(tx: &Connection, seed: &Path) -> Result<Stats> {
    let mut stats = Stats::default();
    let mut stmt = tx.prepare(
        "INSERT INTO sentences (sentence_original, sentence_simplified, sentence_romaji, sentence_english, sentence_audio, sentence_picture, key)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for file in json_files(&seed.join("json_data"), "sentences_")? {
        for rec in parse_file::<SentenceRec>(&file)? {
            let Some(original) = &rec.sentence_original else {
                stats.skipped += 1;
                continue;
            };
            stmt.execute(params![
                original,
                opt(&rec.sentence_simplified),
                opt(&rec.sentence_romaji),
                opt(&rec.sentence_english),
                opt(&rec.sentence_audio),
                opt(&rec.sentence_picture),
                opt(&rec.key),
            ])?;
            stats.inserted += 1;
        }
    }
    Ok(stats)
}

fn load_kanji(tx: &Connection, seed: &Path) -> Result<Stats> {
    let mut stats = Stats::default();
    let mut stmt = tx.prepare(
        "INSERT INTO kanji (kanji, reading, k_audio, example_word, example_reading, translation, audio, p_tag, s_tag)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    for file in json_files(&seed.join("kanji"), "")? {
        for rec in parse_file::<KanjiRec>(&file)? {
            let Some(kanji) = &rec.kanji else {
                stats.skipped += 1;
                continue;
            };
            stmt.execute(params![
                kanji,
                opt(&rec.reading),
                opt(&rec.k_audio),
                opt(&rec.example_word),
                opt(&rec.example_reading),
                opt(&rec.translation),
                opt(&rec.audio),
                opt(&rec.p_tag),
                opt(&rec.s_tag),
            ])?;
            stats.inserted += 1;
        }
    }
    Ok(stats)
}

fn load_reading(tx: &Connection, seed: &Path) -> Result<Stats> {
    let mut stats = Stats::default();
    let mut stmt = tx.prepare(
        "INSERT INTO reading (key, title, title_romaji, title_jp, p_tag, s_tag, doc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for file in json_files(&seed.join("reading"), "")? {
        // reading files are a single object per file, not an array
        let text =
            fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
        let doc: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
        let get = |k: &str| doc.get(k).and_then(|v| v.as_str()).map(String::from);
        let Some(key) = get("key") else {
            stats.skipped += 1;
            continue;
        };
        stmt.execute(params![
            key,
            get("title"),
            get("titleRomaji"),
            get("titleJp"),
            get("p_tag"),
            get("s_tag"),
            serde_json::to_string(&doc)?,
        ])?;
        stats.inserted += 1;
    }
    Ok(stats)
}

fn load_kana(tx: &Connection, seed: &Path) -> Result<Stats> {
    let mut stats = Stats::default();
    let path = seed.join("json_data").join("kana.json");
    let mut stmt = tx.prepare("INSERT INTO kana (char, romaji) VALUES (?1, ?2)")?;
    for rec in parse_file::<KanaRec>(&path)? {
        stmt.execute(params![opt(&rec.char), opt(&rec.romaji)])?;
        stats.inserted += 1;
    }
    Ok(stats)
}

// ---------- main -----------------------------------------------------------

fn main() -> Result<()> {
    let cli = Cli::parse();
    let seed = &cli.seed_dir;
    anyhow::ensure!(
        seed.join("json_data").is_dir(),
        "seed dir {} has no json_data/ — pass the backend/express directory",
        seed.display()
    );

    if cli.out.exists() {
        fs::remove_file(&cli.out)
            .with_context(|| format!("removing existing {}", cli.out.display()))?;
    }
    let mut db =
        Connection::open(&cli.out).with_context(|| format!("opening {}", cli.out.display()))?;
    db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;")?;

    create_schema(&db)?;

    let tx = db.transaction()?;
    let report: Vec<(&str, Stats)> = vec![
        ("grammar", load_grammar(&tx, seed)?),
        ("words", load_words_like(&tx, seed, "words_", "words")?),
        (
            "words_tanos",
            load_words_like(&tx, seed, "wordsTanos_", "words_tanos")?,
        ),
        ("sentences", load_sentences(&tx, seed)?),
        ("kanji", load_kanji(&tx, seed)?),
        ("reading", load_reading(&tx, seed)?),
        ("kana", load_kana(&tx, seed)?),
    ];
    populate_fts(&tx)?;

    let mut report = report;
    if cli.jmdict_zip.is_some() || cli.kanjidic_gz.is_some() {
        dict::create_schema(&tx)?;
        if let Some(zip) = &cli.jmdict_zip {
            report.push(("jmdict", dict::load_jmdict(&tx, zip)?));
        }
        if let Some(gz) = &cli.kanjidic_gz {
            report.push(("kanjidic", dict::load_kanjidic(&tx, gz)?));
        }
    }

    let built_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('builder_version', ?1), ('built_at', ?2)",
        params![BUILDER_VERSION, built_at.to_string()],
    )?;
    tx.commit()?;

    // Leave the artifact in rollback-journal mode: a WAL-mode db needs a
    // writable directory for -shm even when opened read-only, which fails in
    // the image (root-owned /app, nonroot server).
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); ANALYZE; PRAGMA journal_mode = DELETE;")?;

    println!("reference.db built at {}", cli.out.display());
    for (name, s) in &report {
        println!("  {name:<12} inserted={} skipped={}", s.inserted, s.skipped);
    }
    Ok(())
}
