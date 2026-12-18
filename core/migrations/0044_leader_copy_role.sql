-- Per-leader copy role: solo traders vs cluster signal wallets on the same
-- roster (2026-07-31 cluster-fast-copy). Default 'solo' preserves today's
-- behavior for every existing row — enabled leaders remain solo-eligible.
--
-- Semantics (see docs/superpowers/specs/2026-07-31-leader-copy-role-design.md):
--   solo            — watched if enabled; solo live enter only
--   cluster_signal  — watched if enabled; cluster signal enter only (never solo)
--   both            — watched if enabled; eligible for both paths
--
-- `enabled` stays the master switch ("include this wallet at all"). Role only
-- chooses *how* an enabled wallet is used.

ALTER TABLE leaders
  ADD COLUMN copy_role TEXT NOT NULL DEFAULT 'solo';

ALTER TABLE leaders
  ADD CONSTRAINT leaders_copy_role_check
  CHECK (copy_role IN ('solo', 'cluster_signal', 'both'));
