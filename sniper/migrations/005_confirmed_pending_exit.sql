ALTER TABLE positions ADD COLUMN pending_exit_confirmed_fill_tokens REAL;
ALTER TABLE positions ADD COLUMN pending_exit_confirmed_fill_eth REAL;

CREATE UNIQUE INDEX IF NOT EXISTS fills_tx_hash_unique
ON fills(tx_hash)
WHERE tx_hash IS NOT NULL;
