-- Independent execution mode toggles (2026-07-31 cluster + fast-copy).
-- copy_solo_enabled: gates solo-copy live entries (existing flow). Default on.
-- copy_cluster_enabled: gates cluster mode entries (new strategy). Default off.
-- copy_fast_path: enables decode-and-broadcast-before-receipt on feed path. Default off.
ALTER TABLE control ADD COLUMN copy_solo_enabled BOOL NOT NULL DEFAULT true;
ALTER TABLE control ADD COLUMN copy_cluster_enabled BOOL NOT NULL DEFAULT false;
ALTER TABLE control ADD COLUMN copy_fast_path BOOL NOT NULL DEFAULT false;
