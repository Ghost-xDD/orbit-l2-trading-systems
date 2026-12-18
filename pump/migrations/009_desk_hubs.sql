CREATE TABLE IF NOT EXISTS hoppers (
  address TEXT PRIMARY KEY,
  via TEXT NOT NULL,
  drip_eth REAL NOT NULL,
  created_at TEXT NOT NULL
);
ALTER TABLE senders ADD COLUMN armed_at TEXT;
