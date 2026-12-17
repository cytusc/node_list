\set ON_ERROR_STOP on
BEGIN;
DO $$ BEGIN
 IF current_database() <> 'node_glisse_isolated' OR NOT (inet_server_addr() <<= '127.0.0.0/8'::inet) THEN
   RAISE EXCEPTION 'refusing Glisse browser fixture outside the dedicated loopback test database';
 END IF;
END $$;
INSERT INTO node_explorer_node_registry(identity,node,available)
SELECT 'glisse-fixture-'||i,jsonb_build_object(
 'name',CASE i WHEN 1 THEN '隔离样本 · 京都' WHEN 2 THEN '隔离样本 · 温哥华' WHEN 3 THEN '隔离样本 · 等待属性' ELSE '隔离样本 · 节点 '||lpad(i::text,2,'0') END,
 'type',CASE i%3 WHEN 0 THEN 'vless' WHEN 1 THEN 'trojan' ELSE 'http' END,
 'server','proxy-'||i||'.invalid','port','443','network',CASE i%2 WHEN 0 THEN 'tcp' ELSE 'ws' END,
 'subTag',CASE WHEN i%2=0 THEN 'fixture-net' ELSE 'subs-check-yaml' END,
 'tls',true,'udp',i%2=0,'speed',i*37,'speedTest',true,'mediaCheck',false,
 'rawLink','fixture+test://local-node-'||i,'details',jsonb_build_array(jsonb_build_object('k','alpn','v','h2'))
),true FROM generate_series(1,43) i;
INSERT INTO node_explorer_connectivity(identity,checked_at,payload)
SELECT identity,now(),jsonb_build_object('reachable',true,'error','','incarnation',incarnation,'configDigest',digest,'checkedAt',now()) FROM node_explorer_node_registry;
INSERT INTO node_explorer_exits(identity,ip,version,checked_at,payload)
SELECT n.identity,ip,1,now(),jsonb_build_object('ip',ip,'incarnation',incarnation,'configDigest',digest,'verified',true,'addressFamily',CASE WHEN i=2 THEN 6 ELSE 4 END,'checkedAt',now(),'source','echo')
FROM generate_series(1,43) i JOIN node_explorer_node_registry n ON n.identity='glisse-fixture-'||i
CROSS JOIN LATERAL (SELECT CASE WHEN i=2 THEN '2001:db8::2' ELSE '203.0.113.'||(i+10)::text END AS ip) e;
INSERT INTO node_explorer_ip_attributes(ip,checked_at,payload)
SELECT e.ip,now(),jsonb_build_object(
 'ip',e.ip,'status',CASE WHEN i=2 THEN 'unsupported' ELSE 'success' END,
 'source',CASE WHEN i%3=0 THEN '广播IP' ELSE '原生IP' END,'sourceEvidence','explicit-provider',
 'country',CASE i%4 WHEN 0 THEN 'KR' WHEN 1 THEN 'JP' WHEN 2 THEN 'CA' ELSE 'US' END,
 'checkedAt',now(),'riskQueryCheckedAt',now(),'countryCheckedAt',now(),
 'score',CASE WHEN i=2 THEN NULL ELSE (i*7)%61 END,
 'label',CASE WHEN i=2 THEN NULL WHEN (i*7)%61<=15 THEN '极度纯净' WHEN (i*7)%61<=25 THEN '纯净' WHEN (i*7)%61<=40 THEN '中性' WHEN (i*7)%61<=50 THEN '轻度风险' ELSE '中度风险' END,
 'attributes',jsonb_build_array(CASE WHEN i%3=0 THEN '机房IP' ELSE '住宅IP' END),
 'asn','AS64496','asnOrganization','Fixture network','humanPercent',80,'botPercent',20,
 'classification',jsonb_build_object('version',9,'ip',e.ip,'checkedAt',now(),'state',CASE WHEN i%3=0 THEN 'datacenter' ELSE 'residential' END,
   'types',jsonb_build_array(jsonb_build_object('provider','ipinfo','usageType',CASE WHEN i%3=0 THEN '机房IP' ELSE '住宅IP' END)))
) FROM generate_series(1,43) i JOIN node_explorer_exits e ON e.identity='glisse-fixture-'||i WHERE i<>3;
INSERT INTO node_explorer_service_status(service,updated_at,payload) VALUES
 ('source-ingest',now(),'{"running":true,"error":""}'),
 ('node-liveness',now(),jsonb_build_object('running',true,'error','','xrayQueued',3,'mihomoQueued',2,'inFlight',4,
   'kernelStarts',2,'kernelFailures',0,'lastDurationSeconds',7,'lastCompletedAt',now(),'peakRssMb',72,'pgWaitMs',3,
   'counts',jsonb_build_object('xray:reachable',33,'mihomo:unreachable',4,'mihomo:config_error',1))),
 ('exit-provision',now(),'{"running":true,"error":""}'),
 ('exit-attributes',now(),'{"running":true,"error":""}');
COMMIT;
