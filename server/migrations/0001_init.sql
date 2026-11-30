CREATE TABLE IF NOT EXISTS hanabira_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

INSERT OR IGNORE INTO hanabira_meta (key, value) VALUES ('schema_name', 'hanabira');
