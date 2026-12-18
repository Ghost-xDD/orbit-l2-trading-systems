CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS pointers (
  role TEXT PRIMARY KEY,          -- treasury | operator | helper
  address TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS hoppers (
  address TEXT PRIMARY KEY,
  enabled INTEGER NOT NULL,
  buy_weth REAL NOT NULL,
  gas_gwei REAL,
  exit_json TEXT NOT NULL,
  mode TEXT NOT NULL DEFAULT 'hybrid',
  source TEXT NOT NULL DEFAULT 'native',
  last_seen_unix INTEGER NOT NULL DEFAULT 0,
  last_launch TEXT,
  chain TEXT NOT NULL DEFAULT 'rh'
);

CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at TEXT NOT NULL,
  kind TEXT NOT NULL,
  message TEXT NOT NULL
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
  last_mark_price REAL NOT NULL,
  exit_json TEXT NOT NULL,
  legs_fired_json TEXT NOT NULL,
  opened_at TEXT NOT NULL,
  status TEXT NOT NULL,
  realized_pnl_eth REAL NOT NULL DEFAULT 0,
  manual_flat_requested INTEGER NOT NULL DEFAULT 0,
  venue TEXT NOT NULL,
  added INTEGER NOT NULL DEFAULT 0,
  pending_exit_tx_hash TEXT,
  pending_exit_nonce INTEGER,
  pending_exit_requested_tokens REAL,
  pending_exit_token_balance_before_wei TEXT,
  pending_exit_native_balance_before_wei TEXT,
  pending_exit_weth_balance_before_wei TEXT,
  pending_exit_confirmed_fill_tokens REAL,
  pending_exit_confirmed_fill_eth REAL,
  pending_exit_reason TEXT,
  pending_exit_requested_at TEXT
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

CREATE UNIQUE INDEX IF NOT EXISTS fills_tx_hash_unique
ON fills(tx_hash)
WHERE tx_hash IS NOT NULL;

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
