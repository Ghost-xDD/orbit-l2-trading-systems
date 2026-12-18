CREATE TABLE IF NOT EXISTS callback_sinks (
  address TEXT PRIMARY KEY,
  enabled INTEGER NOT NULL,
  label TEXT NOT NULL
);
