CREATE TABLE launches (
    id BIGSERIAL PRIMARY KEY,
    token_address TEXT NOT NULL UNIQUE,
    pool_address TEXT NOT NULL,
    weth_is_token0 BOOLEAN NOT NULL,
    fee_tier INT NOT NULL,
    deployer TEXT,
    detected_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    launch_block BIGINT NOT NULL
);

CREATE TABLE safety_verdicts (
    id BIGSERIAL PRIMARY KEY,
    token_address TEXT NOT NULL REFERENCES launches(token_address),
    passed BOOLEAN NOT NULL,
    reject_reason TEXT,
    haircut_bps BIGINT,
    checked_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_verdicts_token_time ON safety_verdicts(token_address, checked_at DESC);

CREATE TABLE scores (
    id BIGSERIAL PRIMARY KEY,
    token_address TEXT NOT NULL REFERENCES launches(token_address),
    score INT NOT NULL,
    buyer_count INT NOT NULL,
    funding_sources INT NOT NULL,
    top10_pct NUMERIC,
    explanation TEXT,
    scored_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_scores_token_time ON scores(token_address, scored_at DESC);

CREATE TABLE outcomes (
    token_address TEXT PRIMARY KEY REFERENCES launches(token_address),
    label TEXT,
    return_5m NUMERIC,
    return_1h NUMERIC,
    return_24h NUMERIC,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
