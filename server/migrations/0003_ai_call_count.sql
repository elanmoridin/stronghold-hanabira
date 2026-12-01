-- d-api: OpenAI call counter (legacy backend/dictionary/callCount.json).
CREATE TABLE IF NOT EXISTS ai_call_count (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    count INTEGER NOT NULL DEFAULT 0
);
