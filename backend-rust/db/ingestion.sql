CREATE TABLE IF NOT EXISTS node_explorer_source_connections (
 version text NOT NULL, fingerprint text NOT NULL, canonical text NOT NULL,
 identity text NOT NULL REFERENCES node_explorer_node_registry(identity),
 first_seen_at timestamptz NOT NULL DEFAULT now(),
 PRIMARY KEY(version,fingerprint), UNIQUE(identity)
);
CREATE TABLE IF NOT EXISTS node_explorer_source_batches (
 source text NOT NULL, digest text NOT NULL,
 version text NOT NULL, status text NOT NULL CHECK(status IN ('complete','partial','rejected')),
 total integer NOT NULL, accepted integer NOT NULL, rejected integer NOT NULL,
 fetched_at timestamptz NOT NULL DEFAULT now(),
 PRIMARY KEY(source,digest)
);
CREATE TABLE IF NOT EXISTS node_explorer_source_occurrences (
 source text NOT NULL, digest text NOT NULL, position integer NOT NULL,
 identity text NOT NULL REFERENCES node_explorer_node_registry(identity),
 name text NOT NULL, current boolean NOT NULL DEFAULT true,
 PRIMARY KEY(source,digest,position),
 FOREIGN KEY(source,digest) REFERENCES node_explorer_source_batches(source,digest)
);
CREATE INDEX IF NOT EXISTS node_explorer_source_current ON node_explorer_source_occurrences(source) WHERE current;
CREATE INDEX IF NOT EXISTS node_explorer_registry_raw_config_hash
 ON node_explorer_node_registry (md5(((node->'rawConfig')-'name'-'sub_tag')::text));

