-- Confirm mode (Milestone 4, Task 4.4). In `confirm` ExecMode, a qualifying
-- entry signal doesn't auto-send: it's parked here for a human to
-- approve/reject (Telegram one-tap → REST). `size_weth` is informational only
-- (display in the Telegram message) — the actual fill size at approval time is
-- decided by the live `scout_entry_wei` config, not by this stored value, so a
-- config change between proposal and approval is honored, not stale-captured.
CREATE TABLE pending_entries (
    id BIGSERIAL PRIMARY KEY,
    token_address TEXT NOT NULL REFERENCES launches(token_address),
    score INT,
    funding_sources INT,
    size_weth NUMERIC NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending', -- 'pending' | 'approved' | 'rejected'
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at TIMESTAMPTZ
);

CREATE INDEX idx_pending_entries_status ON pending_entries (status);
