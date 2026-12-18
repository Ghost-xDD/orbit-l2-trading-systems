CREATE TABLE IF NOT EXISTS packs (
  id TEXT PRIMARY KEY,       -- 'pack_a' | 'pack_b' | operator id
  label TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS pack_pairs (
  pack_id TEXT NOT NULL,
  a TEXT NOT NULL,
  b TEXT NOT NULL,
  PRIMARY KEY (pack_id, a, b)
);
CREATE TABLE IF NOT EXISTS pack_wallets (
  pack_id TEXT NOT NULL,
  pubkey TEXT NOT NULL,
  role TEXT NOT NULL,        -- 'opener' | 'grind'
  PRIMARY KEY (pack_id, pubkey)
);
CREATE TABLE IF NOT EXISTS first_buy (
  pack_id TEXT NOT NULL,
  mint TEXT NOT NULL,
  PRIMARY KEY (pack_id, mint)
);
CREATE TABLE IF NOT EXISTS first_buy_wallet (
  wallet TEXT NOT NULL,
  mint TEXT NOT NULL,
  PRIMARY KEY (wallet, mint)
);
CREATE TABLE IF NOT EXISTS candidates (
  mint TEXT PRIMARY KEY,
  owner_lane TEXT NOT NULL,
  corroboration TEXT NOT NULL DEFAULT '',
  pool TEXT,
  dev TEXT,
  state TEXT NOT NULL
);
ALTER TABLE positions ADD COLUMN lane TEXT NOT NULL DEFAULT 'leftover_early';
