-- Live V4 positions require a verified executable route plan on the row
-- (2026-07-28 V4 live executor phase 1-2, Task 2). Paper V4 rows may keep
-- `route_plan_json` NULL; only `mode = 'live' AND route_venue = 'v4'` must
-- carry a plan.
--
-- Drops `positions_no_live_v4` (migration `0029`), which forbade live V4
-- entirely until the live executor path existed.

ALTER TABLE positions ADD COLUMN route_plan_json JSONB;

ALTER TABLE positions DROP CONSTRAINT positions_no_live_v4;

ALTER TABLE positions ADD CONSTRAINT positions_live_v4_has_plan
    CHECK (
        NOT (mode = 'live' AND route_venue = 'v4')
        OR route_plan_json IS NOT NULL
    );
