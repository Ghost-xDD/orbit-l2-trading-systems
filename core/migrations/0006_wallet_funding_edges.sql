-- M2 (funding-source resolution). A wallet's *first* inbound ETH/WETH funder
-- never changes, so this cache is write-once per wallet: once we've traced a
-- wallet back to who first funded it, that edge is immutable. Keyed by wallet
-- (PRIMARY KEY) so re-resolving is a cheap ON CONFLICT DO NOTHING no-op and
-- the same edge is reused across every launch that wallet ever buys into.
CREATE TABLE wallet_funding_edges (
    wallet TEXT NOT NULL,
    funder TEXT NOT NULL,                 -- first inbound ETH/WETH source, lowercased
    resolved_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (wallet)
);

-- Reverse lookup: "which wallets did this funder seed?" — the bundle/sybil
-- query (spec §4.5). Not on the hot path, but cheap to keep current.
CREATE INDEX idx_wallet_funding_by_funder ON wallet_funding_edges(funder);
