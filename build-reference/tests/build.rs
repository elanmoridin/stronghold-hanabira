//! Integration test: build reference.db from the real repo seed data and
//! verify counts + spot values + FTS5 behavior.

use std::path::PathBuf;
use std::process::Command;

use rusqlite::Connection;

fn seed_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../backend/express")
}

fn build_db() -> PathBuf {
    let out = std::env::temp_dir().join(format!("hanabira-test-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&out);
    let status = Command::new(env!("CARGO_BIN_EXE_hanabira-build-reference"))
        .arg("--seed-dir")
        .arg(seed_dir())
        .arg("--out")
        .arg(&out)
        .status()
        .expect("run builder");
    assert!(status.success(), "builder exited non-zero");
    out
}

fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn builds_full_reference_db() {
    let path = build_db();
    let db = Connection::open(&path).unwrap();

    // grammar counts per lang — cross-checked against the Phase 3 static
    // params manifest (frontend-next/src/lib/static-params.json), which was
    // mined from the same seed files. The manifest counted DISTINCT titles
    // (for generateStaticParams); the seed data has duplicate rows and the
    // legacy mongo seed kept them, so we keep them too.
    for (lang, rows, distinct) in [
        ("ja", 828, 806),
        ("kr", 744, 697),
        ("cn", 739, 570),
        ("th", 600, 564),
        ("vn", 433, 427),
    ] {
        let n = count(
            &db,
            &format!("SELECT COUNT(*) FROM grammar WHERE lang = '{lang}'"),
        );
        assert_eq!(n, rows, "grammar rows for {lang}");
        let n = count(
            &db,
            &format!("SELECT COUNT(DISTINCT title) FROM grammar WHERE lang = '{lang}'"),
        );
        assert_eq!(n, distinct, "grammar distinct titles for {lang}");
    }

    // other collections are present
    assert!(count(&db, "SELECT COUNT(*) FROM words") > 0);
    assert!(count(&db, "SELECT COUNT(*) FROM words_tanos") > 0);
    assert!(count(&db, "SELECT COUNT(*) FROM sentences") > 0);
    assert!(count(&db, "SELECT COUNT(*) FROM kanji") > 0);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM reading"), 10);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM kana"), 142);

    // spot values
    let romaji: String = db
        .query_row("SELECT romaji FROM kana WHERE char = 'あ'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(romaji, "a");

    let title: String = db
        .query_row(
            "SELECT title FROM grammar WHERE lang='ja' AND title LIKE '決して%' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(title.contains("kesshite"));

    // grammar examples survived as JSON
    let examples: String = db
        .query_row(
            "SELECT examples_json FROM grammar WHERE lang='ja' AND examples_json IS NOT NULL LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&examples).unwrap();
    assert!(parsed.is_array());

    // reading doc is intact JSON with the array fields
    let doc: String = db
        .query_row(
            "SELECT doc FROM reading WHERE key = 'jlpt_n3_reading_01'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&doc).unwrap();
    assert!(parsed["japaneseText"].is_array());

    // FTS5 trigram search: latin substring on words
    let n = count(
        &db,
        "SELECT COUNT(*) FROM words_fts WHERE vocabulary_english MATCH 'suppress'",
    );
    assert!(n > 0, "FTS should find 'suppress' in words_fts");

    // FTS5 trigram search: CJK substring on sentences. NOTE: trigram needs
    // >= 3 chars, so 1–2 char CJK queries must use a LIKE fallback in the
    // API layer (trigram FTS can't index them).
    let n = count(
        &db,
        "SELECT COUNT(*) FROM sentences_fts WHERE sentence_original MATCH '学校が'",
    );
    assert!(n > 0, "FTS should find '学校が' in sentences_fts");

    // the LIKE fallback path for short queries
    let n = count(
        &db,
        "SELECT COUNT(*) FROM sentences WHERE sentence_original LIKE '%学校%'",
    );
    assert!(n > 0, "LIKE fallback should find '学校' in sentences");

    // meta table
    let v: String = db
        .query_row(
            "SELECT value FROM meta WHERE key = 'builder_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!v.is_empty());

    let _ = std::fs::remove_file(&path);
}
