\set ON_ERROR_STOP on
-- Manual cleanup only. Do not run on startup or as part of an image release.
-- psql -v ON_ERROR_STOP=1 -v expected_db=... -v expected_schema=... \
--   -v confirm_retired_storage=YES -f .../028-remove-retired-storage.sql
\if :{?expected_db}
\else
  DO $$ BEGIN RAISE EXCEPTION 'Must explicitly set expected_db.'; END $$;
\endif
\if :{?expected_schema}
\else
  DO $$ BEGIN RAISE EXCEPTION 'Must explicitly set expected_schema.'; END $$;
\endif
\if :{?confirm_retired_storage}
\else
  DO $$ BEGIN RAISE EXCEPTION 'Missing confirm_retired_storage.'; END $$;
\endif
SELECT current_database()=:'expected_db' AND current_schema()=:'expected_schema'
 AND :'confirm_retired_storage'='YES' AS safe_target \gset
\if :safe_target
\else
  DO $$ BEGIN RAISE EXCEPTION 'Target confirmation mismatch.'; END $$;
\endif
BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '60s';
SELECT pg_advisory_xact_lock(hashtext(current_schema()),hashtext('node-explorer-schema'));
DO $$ BEGIN
 IF NOT EXISTS(SELECT 1 FROM node_explorer_service_migrations WHERE version=27) THEN
   RAISE EXCEPTION 'the Rust schema has not been applied';
 END IF;
END $$;
ALTER TABLE IF EXISTS node_explorer_exits
 DROP COLUMN IF EXISTS pinned_attributes, DROP COLUMN IF EXISTS pinned_country;
ALTER TABLE IF EXISTS node_explorer_exit_attempts
 DROP COLUMN IF EXISTS payload, DROP COLUMN IF EXISTS checked_at;
ALTER TABLE IF EXISTS node_explorer_attribute_attempts DROP COLUMN IF EXISTS checked_at;
ALTER TABLE IF EXISTS node_explorer_node_registry DROP COLUMN IF EXISTS last_available_at;
DROP TABLE IF EXISTS node_explorer_source_occurrences;
DROP TABLE IF EXISTS node_explorer_source_batches;
INSERT INTO node_explorer_service_migrations(version) VALUES(28) ON CONFLICT DO NOTHING;
COMMIT;
