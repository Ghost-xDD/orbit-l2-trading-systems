-- Audit history for the copytrade roster.
--
-- Motivation (2026-07-27): a leader (NΞO) recorded no trades between 14:08 and
-- 15:06 while every other leader kept recording normally. The most likely
-- explanation was an operator toggling `enabled` off and back on, but that was
-- unprovable after the fact: `leaders.updated_at` keeps only the most recent
-- write, so a disable followed by a re-enable is indistinguishable from no
-- change at all. Without this, any silent window in a leader's telemetry is
-- ambiguous between "we were not watching" and "we were watching and dropped
-- the trades" — which are opposite conclusions when triaging a missed copy.
--
-- Implemented as a trigger rather than instrumented Rust call sites because
-- `leaders` is written from several places (`upsert_leader`,
-- `set_leader_enabled`, `delete_leader`, the boot-time roster loader) plus
-- ad-hoc `psql`. A trigger cannot be bypassed or forgotten by a new call site.

CREATE TABLE IF NOT EXISTS leader_config_events (
    id BIGSERIAL PRIMARY KEY,
    at TIMESTAMPTZ NOT NULL DEFAULT now(),
    address TEXT NOT NULL,
    handle TEXT,
    -- 'added' | 'updated' | 'removed'
    action TEXT NOT NULL,
    -- `enabled` after the change, NULL on removal. Denormalized out of
    -- `changed` so the common "when was this leader actually being watched"
    -- question is a plain column scan.
    enabled BOOLEAN,
    -- On update: {column: [before, after]} for changed columns only.
    -- On add/remove: the whole row as it was.
    changed JSONB NOT NULL
);

CREATE INDEX IF NOT EXISTS leader_config_events_address_at_idx
    ON leader_config_events (address, at DESC);

CREATE OR REPLACE FUNCTION leaders_audit() RETURNS TRIGGER AS $$
DECLARE
    old_row JSONB;
    new_row JSONB;
    diff JSONB := '{}'::jsonb;
    col TEXT;
BEGIN
    IF TG_OP = 'DELETE' THEN
        INSERT INTO leader_config_events (address, handle, action, enabled, changed)
        VALUES (OLD.address, OLD.handle, 'removed', NULL, to_jsonb(OLD));
        RETURN OLD;
    END IF;

    IF TG_OP = 'INSERT' THEN
        INSERT INTO leader_config_events (address, handle, action, enabled, changed)
        VALUES (NEW.address, NEW.handle, 'added', NEW.enabled, to_jsonb(NEW));
        RETURN NEW;
    END IF;

    old_row := to_jsonb(OLD);
    new_row := to_jsonb(NEW);
    FOR col IN SELECT jsonb_object_keys(new_row) LOOP
        -- `updated_at` is bumped by every upsert whether or not anything else
        -- changed, so on its own it is not a change worth recording.
        IF col <> 'updated_at' AND (old_row -> col) IS DISTINCT FROM (new_row -> col) THEN
            diff := diff || jsonb_build_object(col, jsonb_build_array(old_row -> col, new_row -> col));
        END IF;
    END LOOP;

    IF diff <> '{}'::jsonb THEN
        INSERT INTO leader_config_events (address, handle, action, enabled, changed)
        VALUES (NEW.address, NEW.handle, 'updated', NEW.enabled, diff);
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS leaders_audit_trg ON leaders;
CREATE TRIGGER leaders_audit_trg
    AFTER INSERT OR UPDATE OR DELETE ON leaders
    FOR EACH ROW EXECUTE FUNCTION leaders_audit();

-- Seed one baseline row per existing leader so history has a defined starting
-- point rather than beginning mid-stream at the next edit.
INSERT INTO leader_config_events (at, address, handle, action, enabled, changed)
SELECT COALESCE(updated_at, now()), address, handle, 'added', enabled, to_jsonb(l)
FROM leaders l;
