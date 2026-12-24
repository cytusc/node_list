-- 026: panel-editable settings. Version 25 was already used by the legacy
-- production release, so this migration must start at 26.
--
-- The API and source-ingest both create this table through their idempotent
-- schema, but production rollouts may apply this migration explicitly before
-- switching binaries. Values are secrets and are never returned by the API.

BEGIN;

CREATE TABLE IF NOT EXISTS node_explorer_settings (
  key text PRIMARY KEY,
  value text NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now()
);

DO $$
BEGIN
  IF to_regclass('node_explorer_service_migrations') IS NOT NULL THEN
    INSERT INTO node_explorer_service_migrations(version) VALUES (26)
    ON CONFLICT DO NOTHING;
  END IF;
END $$;

COMMIT;
