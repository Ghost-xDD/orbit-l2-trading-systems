CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS senders (
  address TEXT PRIMARY KEY,
  enabled INTEGER NOT NULL,
  buy_weth REAL NOT NULL,
  gas_gwei REAL,
  exit_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS positions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  token TEXT NOT NULL,
  sender TEXT NOT NULL,
  pool_id TEXT NOT NULL,
  pool_key_json TEXT NOT NULL,
  detect_source TEXT NOT NULL,
  entry_tx TEXT,
  entry_price REAL NOT NULL,
  original_tokens REAL NOT NULL,
  remaining_tokens REAL NOT NULL,
  peak_price REAL NOT NULL,
  exit_json TEXT NOT NULL,
  legs_fired_json TEXT NOT NULL,
  opened_at TEXT NOT NULL,
  status TEXT NOT NULL,
  realized_pnl_eth REAL NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS fills (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  position_id INTEGER NOT NULL,
  side TEXT NOT NULL,
  tokens REAL NOT NULL,
  eth REAL NOT NULL,
  reason TEXT,
  tx_hash TEXT,
  at TEXT NOT NULL,
  day_utc TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS day_stats (
  day_utc TEXT PRIMARY KEY,
  realized_pnl_eth REAL NOT NULL DEFAULT 0,
  buys INTEGER NOT NULL DEFAULT 0,
  sells INTEGER NOT NULL DEFAULT 0,
  wins INTEGER NOT NULL DEFAULT 0,
  losses INTEGER NOT NULL DEFAULT 0,
  detect_misses INTEGER NOT NULL DEFAULT 0,
  buy_fails INTEGER NOT NULL DEFAULT 0
);
