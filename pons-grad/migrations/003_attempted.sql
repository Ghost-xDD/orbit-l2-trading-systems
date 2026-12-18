CREATE TABLE IF NOT EXISTS attempted (
  token TEXT PRIMARY KEY,
  attempted_at INTEGER NOT NULL,
  reason TEXT
);
