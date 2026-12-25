CREATE TABLE IF NOT EXISTS node_explorer_source_connections (
 version text NOT NULL, fingerprint text NOT NULL, canonical text NOT NULL,
 identity text NOT NULL REFERENCES node_explorer_node_registry(identity),
 PRIMARY KEY(version,fingerprint), UNIQUE(identity)
);
-- The timestamp was never read or written by the Rust pipeline.
ALTER TABLE node_explorer_source_connections DROP COLUMN IF EXISTS first_seen_at;
CREATE TABLE IF NOT EXISTS node_explorer_source_batches (
 source text NOT NULL, digest text NOT NULL,
 version text NOT NULL, status text NOT NULL CHECK(status IN ('complete','partial','rejected')),
 total integer NOT NULL, accepted integer NOT NULL, rejected integer NOT NULL,
 fetched_at timestamptz NOT NULL DEFAULT now(),
 PRIMARY KEY(source,digest)
);
-- M2.5: source_occurrences was write-only (nothing consumed its rows) and its
-- per-node INSERT + FK check amplified every import. Historical deployments
-- drop it once during the versioned schema migration.
DROP TABLE IF EXISTS node_explorer_source_occurrences;
CREATE INDEX IF NOT EXISTS node_explorer_registry_raw_config_hash
 ON node_explorer_node_registry (md5(((node->'rawConfig')-'name'-'sub_tag')::text));

