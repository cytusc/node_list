CREATE TABLE IF NOT EXISTS node_explorer_service_migrations (
  version integer PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS node_explorer_node_registry (
  identity text PRIMARY KEY, node jsonb NOT NULL,
  available boolean NOT NULL DEFAULT false,
  digest text GENERATED ALWAYS AS (md5((node - 'rawLink' - 'generatedLink')::text)) STORED
);
CREATE TABLE IF NOT EXISTS node_explorer_connectivity (
  identity text PRIMARY KEY REFERENCES node_explorer_node_registry(identity),
  checked_at timestamptz NOT NULL, payload jsonb NOT NULL
);
CREATE TABLE IF NOT EXISTS node_explorer_exits (
  identity text PRIMARY KEY REFERENCES node_explorer_node_registry(identity),
  ip text NOT NULL, version bigint NOT NULL DEFAULT 1,
  checked_at timestamptz NOT NULL, payload jsonb NOT NULL
);
CREATE TABLE IF NOT EXISTS node_explorer_ip_attributes (
  ip text PRIMARY KEY, checked_at timestamptz NOT NULL, payload jsonb NOT NULL
);
CREATE TABLE IF NOT EXISTS node_explorer_service_status (
  service text PRIMARY KEY, updated_at timestamptz NOT NULL,
  payload jsonb NOT NULL DEFAULT '{}'
);
-- Panel-editable secrets. The API only returns metadata; values are never
-- echoed back to the browser or written to logs.
CREATE TABLE IF NOT EXISTS node_explorer_settings (
  key text PRIMARY KEY, value text NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now()
);
-- Shared by PHP workers/instances; no node facts are written by the open API.
CREATE TABLE IF NOT EXISTS node_explorer_open_api_nonces (
  app_id varchar(64) NOT NULL, nonce varchar(128) NOT NULL,
  expires_at bigint NOT NULL, PRIMARY KEY (app_id,nonce)
);
CREATE INDEX IF NOT EXISTS node_explorer_open_api_nonces_expiry
  ON node_explorer_open_api_nonces(expires_at);
CREATE INDEX IF NOT EXISTS node_explorer_connectivity_reference
  ON node_explorer_connectivity (checked_at DESC,identity)
  WHERE payload->>'reachable'='true';
CREATE INDEX IF NOT EXISTS node_explorer_exits_ip ON node_explorer_exits(ip);
CREATE INDEX IF NOT EXISTS node_explorer_registry_available ON node_explorer_node_registry(identity) WHERE available;
ALTER TABLE node_explorer_node_registry ADD COLUMN IF NOT EXISTS first_seen_at timestamptz NOT NULL DEFAULT now(), ADD COLUMN IF NOT EXISTS incarnation text NOT NULL DEFAULT md5(random()::text || clock_timestamp()::text), ADD COLUMN IF NOT EXISTS digest text GENERATED ALWAYS AS (md5((node - 'rawLink' - 'generatedLink')::text)) STORED;
ALTER TABLE node_explorer_node_registry
 ADD COLUMN IF NOT EXISTS source_managed boolean NOT NULL DEFAULT false;
CREATE TABLE IF NOT EXISTS node_explorer_source_snapshots (
 source text PRIMARY KEY, digest text NOT NULL, status text NOT NULL
 CHECK(status IN ('complete','partial','rejected')), enabled boolean NOT NULL DEFAULT true
);
ALTER TABLE node_explorer_source_snapshots ADD COLUMN IF NOT EXISTS enabled boolean NOT NULL DEFAULT true;
CREATE TABLE IF NOT EXISTS node_explorer_source_members (
 source text NOT NULL, identity text NOT NULL REFERENCES node_explorer_node_registry(identity),
 PRIMARY KEY(source,identity)
);
CREATE INDEX IF NOT EXISTS node_explorer_source_members_identity
 ON node_explorer_source_members(identity);
CREATE OR REPLACE VIEW node_explorer_active_source_members AS
 SELECT m.identity FROM node_explorer_source_members m JOIN node_explorer_source_snapshots s USING(source) WHERE s.enabled;
-- Raw current facts remain an ordinary view, so an identity restriction can
-- reach the base tables before any public node JSON is rendered.
CREATE OR REPLACE VIEW node_explorer_live_facts AS
WITH observed AS (
 SELECT n.identity,n.first_seen_at,n.node,c.payload AS connectivity,
 e.payload AS exit_payload,e.version AS exit_version,e.ip AS exit_ip,
 -- Keep one attribute copy, keyed by the exact current IP. Old native labels
 -- lack explicit evidence; the score and other fields are independent of it.
 CASE WHEN a.payload->>'ip'=e.ip THEN
   (CASE WHEN f.risk_at <= now()+interval '5 minutes' AND f.risk_at > now()-interval '7 days'
      THEN CASE WHEN a.payload->>'source'='原生IP' AND a.payload->>'sourceEvidence' IS DISTINCT FROM 'explicit-provider'
                THEN a.payload - 'source' ELSE a.payload END
      ELSE (a.payload - ARRAY['score','label','source','sourceEvidence','humanPercent','botPercent','trafficRatioStatus','asn','asnOrganization'])
          || jsonb_build_object('status','error','error','IP 纯净度待更新') END)
   - CASE WHEN f.class_at <= now()+interval '5 minutes' AND f.class_at > now()-interval '24 hours' THEN ARRAY[]::text[] ELSE ARRAY['classification','attributes'] END
 - 'country' END AS attributes,
 CASE WHEN a.payload->>'ip'=e.ip AND f.country_at <= now()+interval '5 minutes' AND f.country_at > now()-interval '7 days'
   THEN nullif(a.payload->>'country','') END AS observed_country
 FROM node_explorer_node_registry n
 LEFT JOIN node_explorer_connectivity c USING(identity)
 LEFT JOIN node_explorer_exits e USING(identity)
 LEFT JOIN node_explorer_ip_attributes a ON a.ip=e.ip
 LEFT JOIN LATERAL (
   SELECT CASE WHEN pg_input_is_valid(a.payload->>'riskQueryCheckedAt','timestamptz')
          THEN (a.payload->>'riskQueryCheckedAt')::timestamptz ELSE a.checked_at END AS risk_at,
          CASE WHEN pg_input_is_valid(a.payload->'classification'->>'checkedAt','timestamptz')
          THEN (a.payload->'classification'->>'checkedAt')::timestamptz END AS class_at,
          CASE WHEN pg_input_is_valid(a.payload->>'countryCheckedAt','timestamptz')
          THEN (a.payload->>'countryCheckedAt')::timestamptz ELSE a.checked_at END AS country_at
 ) f ON true
 -- Publishing needs three independent facts, not just the scheduling flag:
 --   available     the last probe reached the target at all;
 --   connectivity a positive verdict for the current configuration/incarnation;
 --   c.checked_at  that verdict is recent (the worker refreshes every interval);
 --   verified      the exit could actually be observed through the node.
 -- registry.available deliberately stays the scheduling signal for the exit and
 -- attribute workers, so a hidden node keeps being probed and returns to the
 -- page on its own once it recovers.
 WHERE n.available
 AND (NOT n.source_managed OR EXISTS (SELECT 1 FROM node_explorer_active_source_members m WHERE m.identity=n.identity))
 AND c.payload->>'reachable'='true'
 AND c.payload->>'incarnation'=n.incarnation
 AND c.payload->>'configDigest'=n.digest
 AND c.checked_at>now()-interval '6 hours'
 AND e.identity IS NOT NULL AND e.payload->>'verified'='true' AND e.ip<>''
 AND e.payload->>'ip'=e.ip AND coalesce(e.payload->>'error','')=''
 AND e.payload->>'incarnation'=n.incarnation
 AND e.payload->>'configDigest'=n.digest
 AND e.checked_at>now()-interval '6 hours'
)
SELECT observed.*,
 CASE WHEN observed_country ~ '^[a-zA-Z]{2}$' THEN
 CASE WHEN upper(coalesce(node->>'country',''))=upper(observed_country) THEN node->>'country'
 ELSE upper(observed_country) END END AS country,
 CASE WHEN exit_payload IS NULL THEN NULL
 WHEN exit_ip<>'' AND exit_payload->>'addressFamily'='6' THEN 'unsupported'
 ELSE coalesce(attributes->>'status','error') END AS ip_status,
 lower(coalesce(nullif(btrim(node->>'subTag'),''),'unknown')) AS source
FROM observed;

CREATE OR REPLACE VIEW node_explorer_live_nodes AS
WITH facts AS (
 SELECT f.*,
 (exit_payload - 'country') || jsonb_build_object('version',exit_version,'country',observed_country) AS exit,
 CASE WHEN exit_payload IS NULL THEN NULL
 ELSE coalesce(attributes,jsonb_build_object('status','error','ip',exit_ip,'checkedAt',exit_payload->>'checkedAt',
 'country',observed_country,'attempts',0,
 'failureStage',CASE WHEN exit_ip<>'' THEN 'ippure-query' ELSE 'exit-ip' END,
 'error',CASE WHEN exit_ip<>'' THEN 'IP 属性待查询' ELSE coalesce(exit_payload->>'error','') END))
 || jsonb_build_object('exitIPSource',exit_payload->>'source','exitIPMode','proxy-echo',
 'exitIPVersion',3,'addressFamily',exit_payload->'addressFamily',
 'country',coalesce(observed_country,''))
 || CASE WHEN exit_ip<>'' AND exit_payload->>'addressFamily'='6' THEN
 jsonb_build_object('status','unsupported','failureStage','unsupported-ipv6','error','仅 IPv6，暂无评分')
 ELSE '{}'::jsonb END END AS ippure
 FROM node_explorer_live_facts f
)
SELECT identity,country,
 node - 'rawLink' - 'generatedLink' - 'rawConfig' - 'ippure' - 'connectivity' - 'exit' - 'lifecycle' - 'country'
 || jsonb_build_object('addedAt',first_seen_at,'lifecycle',jsonb_build_object('status','active'))
 || CASE WHEN connectivity IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('connectivity',connectivity) END
 || CASE WHEN exit IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('exit',exit,'ippure',ippure) END
 || CASE WHEN country IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('country',country) END
 || CASE WHEN coalesce(node->>'country','')<>'' AND upper(node->>'country')<>upper(coalesce(country,''))
 THEN jsonb_build_object('claimedCountry',node->>'country') ELSE '{}'::jsonb END AS payload
FROM facts;
