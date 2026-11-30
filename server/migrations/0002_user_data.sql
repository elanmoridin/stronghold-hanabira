-- Phase 4.4: user-data (write) API, port of backend/flask MongoDB collections.
-- Mongo natural order maps to `ORDER BY id`; no unique constraints (flask had none).

-- flask email_db.emails
CREATE TABLE IF NOT EXISTS emails (
    id    INTEGER PRIMARY KEY AUTOINCREMENT,
    email TEXT NOT NULL
);

-- flask login_db.logins
CREATE TABLE IF NOT EXISTS logins (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL,
    date    TEXT NOT NULL, -- %Y-%m-%d
    count   INTEGER NOT NULL DEFAULT 1
);

-- flask library.texts
CREATE TABLE IF NOT EXISTS texts (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    topic      TEXT,
    sourceLink TEXT,
    actualText TEXT,
    p_tag      TEXT,
    s_tag      TEXT,
    userId     TEXT,
    lang       TEXT
);

-- flask library.videos
CREATE TABLE IF NOT EXISTS videos (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    url               TEXT,
    customTitle       TEXT,
    customDescription TEXT,
    userId            TEXT,
    p_tag             TEXT,
    s_tag             TEXT,
    lang              TEXT
);

-- flask mecabWords.mecab_words
CREATE TABLE IF NOT EXISTS mecab_words (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    userId     TEXT,
    original   TEXT,
    dictionary TEXT,
    furigana   TEXT,
    status     TEXT
);

-- flask sentenceMining.vocabulary (text-parser-words + store-vocabulary-data)
CREATE TABLE IF NOT EXISTS vocabulary (
    id                    INTEGER PRIMARY KEY AUTOINCREMENT,
    userId                TEXT,
    collection_name       TEXT,
    difficulty            TEXT,
    p_tag                 TEXT,
    s_tag                 TEXT,
    lang                  TEXT,
    vocabulary_original   TEXT,
    vocabulary_simplified TEXT,
    vocabulary_english    TEXT,
    vocabulary_audio      TEXT,
    word_type             TEXT,
    notes                 TEXT,
    sentences             TEXT NOT NULL DEFAULT '[]' -- JSON array text
);

-- flask flaskFlashcardDB.{kanji,words,grammars,...}: one row per user flashcard
-- state. `doc` is the full payload JSON (mongo doc verbatim, incl. arbitrary
-- extra fields from POST /flashcard); the other columns are extracted for queries.
CREATE TABLE IF NOT EXISTS flashcard_states (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    collection TEXT,
    userId     TEXT,
    p_tag      TEXT,
    s_tag      TEXT,
    match_key  TEXT, -- kanji | vocabulary_original | title depending on collection
    difficulty TEXT,
    doc        TEXT NOT NULL
);
