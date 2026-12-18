ALTER TABLE positions ADD COLUMN wallet_address TEXT;
ALTER TABLE positions ADD COLUMN seatbelt_fired_at_unix INTEGER;
ALTER TABLE positions ADD COLUMN metro_peels INTEGER NOT NULL DEFAULT 0;
ALTER TABLE positions ADD COLUMN last_metro_at_unix INTEGER;
ALTER TABLE positions ADD COLUMN metro_high REAL;
