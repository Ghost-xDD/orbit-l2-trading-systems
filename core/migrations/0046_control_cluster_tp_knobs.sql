-- Cluster TP knobs (dashboard-editable via /control/cluster-params).
-- Snapshotted onto positions at cluster scout open as personal_tp_* / max_hold_secs.
ALTER TABLE control
    ADD COLUMN cluster_tp_mult       DOUBLE PRECISION NOT NULL DEFAULT 3.0,
    ADD COLUMN cluster_tp_pct        INT              NOT NULL DEFAULT 30,
    ADD COLUMN cluster_max_hold_secs INT              NOT NULL DEFAULT 28800;
