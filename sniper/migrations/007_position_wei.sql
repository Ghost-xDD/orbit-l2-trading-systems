ALTER TABLE positions ADD COLUMN original_tokens_wei TEXT NOT NULL DEFAULT '0';
ALTER TABLE positions ADD COLUMN remaining_tokens_wei TEXT NOT NULL DEFAULT '0';
ALTER TABLE positions ADD COLUMN pending_exit_requested_tokens_wei TEXT;
ALTER TABLE positions ADD COLUMN pending_exit_confirmed_fill_tokens_wei TEXT;
ALTER TABLE fills ADD COLUMN tokens_wei TEXT;
