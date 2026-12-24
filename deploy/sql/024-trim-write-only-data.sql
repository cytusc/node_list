-- 024: prune write-only audit/state data.
--
-- Safe for the Rust services: none of these columns/tables are read by any
-- runtime query. The Go rollback binaries recreate the removed tables from
-- their own schema and tolerate a nullable exit_attempts.payload.
--
-- This script deletes historical rows, so run it once during a maintenance
-- window after taking a backup.

BEGIN;

DO $$
BEGIN
  -- Exit attempts only need identity/incarnation/digest/checked_at/next_at for
  -- scheduling. The full probe payload was never read.
  IF to_regclass('node_explorer_exit_attempts') IS NOT NULL THEN
    ALTER TABLE node_explorer_exit_attempts
      ALTER COLUMN payload DROP NOT NULL;
    UPDATE node_explorer_exit_attempts SET payload = NULL WHERE payload IS NOT NULL;
  END IF;

  -- Liveness attempts only need status/reason/streaks for the next scheduler
  -- pass. Probe metadata remains in node_explorer_connectivity while current.
  IF to_regclass('node_explorer_liveness_attempts') IS NOT NULL THEN
    UPDATE node_explorer_liveness_attempts
    SET payload = payload - 'targets' - 'engine' - 'probeTarget'
                         - 'latencyMs' - 'checkedAt' - 'reachable'
    WHERE payload IS NOT NULL;
  END IF;
END $$;

-- Per-batch link history, per-item rejection log and self-referential legacy
-- aliases had no readers; links already live in node_explorer_node_registry.
DROP TABLE IF EXISTS node_explorer_source_links;
DROP TABLE IF EXISTS node_explorer_source_rejections;
DROP TABLE IF EXISTS node_explorer_source_identity_aliases;

DO $$
BEGIN
  IF to_regclass('node_explorer_service_migrations') IS NOT NULL THEN
    INSERT INTO node_explorer_service_migrations(version) VALUES(24)
    ON CONFLICT DO NOTHING;
  END IF;
END $$;

COMMIT;
