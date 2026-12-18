-- Cluster strategy knobs (dashboard-editable, 2026-07-31).
ALTER TABLE control ADD COLUMN cluster_scout_weth DOUBLE PRECISION NOT NULL DEFAULT 0.03;
ALTER TABLE control ADD COLUMN cluster_confirm_weth DOUBLE PRECISION NOT NULL DEFAULT 0.07;
ALTER TABLE control ADD COLUMN cluster_window_secs INT NOT NULL DEFAULT 30;
ALTER TABLE control ADD COLUMN cluster_neo_min_buy_weth DOUBLE PRECISION NOT NULL DEFAULT 0.05;
