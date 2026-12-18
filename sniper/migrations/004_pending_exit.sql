ALTER TABLE positions ADD COLUMN pending_exit_tx_hash TEXT;
ALTER TABLE positions ADD COLUMN pending_exit_nonce INTEGER;
ALTER TABLE positions ADD COLUMN pending_exit_requested_tokens REAL;
ALTER TABLE positions ADD COLUMN pending_exit_token_balance_before_wei TEXT;
ALTER TABLE positions ADD COLUMN pending_exit_native_balance_before_wei TEXT;
ALTER TABLE positions ADD COLUMN pending_exit_reason TEXT;
ALTER TABLE positions ADD COLUMN pending_exit_requested_at TEXT;
