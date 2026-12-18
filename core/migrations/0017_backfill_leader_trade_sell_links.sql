-- 0016's "exclude unlinked sells" panel fix only links `position_id` on
-- sell rows recorded going forward — it never touched history. Every sell
-- row recorded before that deploy has `position_id IS NULL` regardless of
-- whether it actually mirrored a real close, so `list_leader_trades`'s new
-- filter (side <> 'sell' OR position_id IS NOT NULL) hid ALL of them,
-- including legitimate "leader sell" mirrors (2026-07-24 operator report:
-- "it's all just buys" — two closed positions with close_reason
-- 'leader_sell' had disappeared from the panel).
--
-- Backfill: for each unlinked sell, attribute it to the position that was
-- most recently opened for that (leader, token) pair at-or-before the sell
-- was observed — the same position `handle_sell`'s mirror dispatch would
-- have targeted at the time. Idempotent (only touches rows still NULL).
UPDATE leader_trades lt
SET position_id = (
    SELECT p.id
    FROM positions p
    WHERE p.entry_leader = lt.leader
      AND p.token_address = lt.token
      AND p.opened_at <= lt.created_at
    ORDER BY p.opened_at DESC
    LIMIT 1
)
WHERE lt.side = 'sell'
  AND lt.position_id IS NULL
  AND EXISTS (
      SELECT 1 FROM positions p
      WHERE p.entry_leader = lt.leader
        AND p.token_address = lt.token
        AND p.opened_at <= lt.created_at
  );
