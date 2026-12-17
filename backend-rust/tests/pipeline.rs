use std::process::{Child, Command, Stdio};
use std::time::Duration;

use chrono::Utc;
use node_explorer_backend::{
    ingestion::{
        convert::{CONVERTER_VERSION, Conversion, Converted, Rejection},
        repo,
    },
    liveness::{
        CheckResult, LiveConfig,
        store::{self, Candidate, Completed},
    },
    store::{self as pg, PgPool, PgSettings},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fixture(index: i32, connection: u32) -> Converted {
    let config = json!({"type":"http","server":format!("proxy-{connection}.invalid"),"port":8080});
    let canonical = json!({"config":config}).to_string();
    let mut hash = Sha256::new();
    hash.update(format!("{CONVERTER_VERSION}\0"));
    hash.update(&canonical);
    Converted {
        index,
        fingerprint: hex::encode(hash.finalize()),
        canonical,
        config,
        name: format!("fixture-{connection}"),
        raw_link: String::new(),
        generated_link: format!("http://proxy-{connection}.invalid:8080"),
    }
}

fn complete(nodes: Vec<Converted>) -> Conversion {
    Conversion {
        version: CONVERTER_VERSION.into(),
        total: nodes.len() as i64,
        nodes,
        rejected: Vec::new(),
    }
}

#[tokio::test]
async fn rust_pipeline_isolated_postgres_and_http() {
    let Ok(raw) = std::env::var("NODE_EXPLORER_TEST_PG") else {
        eprintln!("Skipping isolated PostgreSQL integration (NODE_EXPLORER_TEST_PG unset)");
        return;
    };
    let url = url::Url::parse(&raw).expect("test DSN");
    let database = url.path().trim_start_matches('/');
    assert!(matches!(url.host_str(), Some("127.0.0.1" | "localhost")));
    assert!(database.contains("test") || database.contains("isolated"));
    let schema = format!("rust_pipeline_{}", std::process::id());
    let mut settings = PgSettings {
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap_or(5432),
        database: database.into(),
        user: url.username().into(),
        password: url.password().unwrap_or("").into(),
        schema: "public".into(),
        max_connections: 2,
        statement_timeout_ms: 10_000,
    };
    let root = settings.dedicated("isolated-test-setup").await.unwrap();
    let (name, host): (String, bool) = {
        let row = root
            .query_one(
                "select current_database(),inet_server_addr()<<='127.0.0.0/8'::inet",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(name, database);
    assert!(host);
    root.batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    settings.schema = schema.clone();
    let pool = PgPool::connect(settings.clone()).await.unwrap();
    let mut client = settings.dedicated("isolated-test").await.unwrap();

    // Simulate pre-migration legacy display: current B accidentally borrows
    // A's cached attributes and country. JSON fields are synthetic only, no network contact.
    client
        .batch_execute(include_str!("../../deploy/sql/legacy/schema-go-webman.sql"))
        .await
        .unwrap();
    client.batch_execute(r#"
        INSERT INTO node_explorer_node_registry(identity,node,available)
        VALUES('legacy','{"type":"http","server":"proxy-fixture.invalid","port":"8080","country":"US","subTag":"Fmw86-http","name":"Synthetic current B"}',true);
        INSERT INTO node_explorer_connectivity(identity,checked_at,payload)
          SELECT identity,now(),jsonb_build_object('reachable',true,'error','','incarnation',incarnation,'configDigest',digest,'checkedAt',now())
          FROM node_explorer_node_registry;
        INSERT INTO node_explorer_exits(identity,ip,checked_at,payload,pinned_country,pinned_attributes)
          SELECT identity,'203.0.113.2',now(),jsonb_build_object('ip','203.0.113.2','incarnation',incarnation,'verified',true,'addressFamily',4,'country','US','checkedAt',now()),
            'US','{"ip":"203.0.113.1","status":"success","country":"US","score":4,"source":"原生IP"}'
          FROM node_explorer_node_registry
    "#).await.unwrap();
    let old: Value = client
        .query_one(
            "SELECT payload FROM node_explorer_live_nodes WHERE identity='legacy'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(old["ippure"]["ip"], "203.0.113.1");
    pg::ensure_schema(&pool).await.unwrap();
    pg::ensure_schema(&pool).await.unwrap();
    let count: i64 = client
        .query_one("SELECT count(*) FROM node_explorer_live_nodes", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        count, 0,
        "legacy exit without exact config must be rechecked"
    );

    client.batch_execute(r#"
        UPDATE node_explorer_exits e SET payload=payload || jsonb_build_object('configDigest',n.digest)
           FROM node_explorer_node_registry n WHERE n.identity=e.identity
    "#).await.unwrap();
    let noattr: Value = client
        .query_one(
            "SELECT payload FROM node_explorer_live_nodes WHERE identity='legacy'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(noattr["exit"]["ip"], "203.0.113.2");
    assert_eq!(noattr["ippure"]["ip"], "203.0.113.2");
    assert_ne!(noattr["ippure"]["status"], "success");
    assert!(noattr.get("country").is_none());
    assert_eq!(noattr["claimedCountry"], "US");

    let attrs = json!({"ip":"203.0.113.2","status":"success","source":"原生IP","riskQueryCheckedAt":Utc::now().to_rfc3339(),"country":"JP","countryCheckedAt":Utc::now().to_rfc3339(),"score":29});
    client
        .execute(
            "INSERT INTO node_explorer_ip_attributes VALUES('203.0.113.2',now(),$1)",
            &[&attrs],
        )
        .await
        .unwrap();
    let current: Value = client
        .query_one(
            "SELECT payload FROM node_explorer_live_nodes WHERE identity='legacy'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(current["country"], "JP");
    assert_eq!(current["ippure"]["score"], 29);
    assert!(current["ippure"].get("source").is_none());

    // The same unique connection may be claimed by several sources or repeated within one.
    client.batch_execute(repo::SCHEMA_SQL).await.unwrap();
    let a = fixture(0, 1);
    let dup = fixture(1, 1);
    let identity = format!("src1:{}", a.fingerprint);
    assert_eq!(
        repo::save(&mut client, "a", "d1", &complete(vec![a.clone(), dup]))
            .await
            .unwrap(),
        repo::SaveOutcome::Complete
    );
    assert_eq!(
        repo::unchanged(&client, "a", "d1").await.unwrap(),
        Some(repo::SaveOutcome::Complete)
    );
    assert_eq!(
        repo::save(&mut client, "b", "d1", &complete(vec![a.clone()]))
            .await
            .unwrap(),
        repo::SaveOutcome::Complete
    );
    let member_count = |rows: i64| assert!(rows <= 2);
    let member = "SELECT count(*) FROM node_explorer_source_members WHERE identity=$1";
    let count: i64 = client.query_one(member, &[&identity]).await.unwrap().get(0);
    member_count(count);
    assert_eq!(count, 2);

    let partial = Conversion {
        version: CONVERTER_VERSION.into(),
        nodes: vec![fixture(0, 2)],
        rejected: vec![Rejection {
            index: 1,
            code: "unsupported".into(),
        }],
        total: 2,
    };
    assert_eq!(
        repo::save(&mut client, "a", "partial", &partial)
            .await
            .unwrap(),
        repo::SaveOutcome::Partial
    );
    let count: i64 = client.query_one(member, &[&identity]).await.unwrap().get(0);
    assert_eq!(count, 2);
    assert_eq!(
        repo::save(&mut client, "b", "empty", &complete(vec![]))
            .await
            .unwrap(),
        repo::SaveOutcome::Rejected
    );
    assert_eq!(
        repo::save(&mut client, "a", "other", &complete(vec![fixture(0, 2)]))
            .await
            .unwrap(),
        repo::SaveOutcome::Complete
    );
    let count: i64 = client.query_one(member, &[&identity]).await.unwrap().get(0);
    assert_eq!(count, 1);
    repo::save(&mut client, "b", "other", &complete(vec![fixture(0, 3)]))
        .await
        .unwrap();
    let count: i64 = client.query_one(member, &[&identity]).await.unwrap().get(0);
    assert_eq!(count, 0);
    let mut writer = store::acquire(&pool).await.unwrap();
    assert!(
        !store::due(&pool, 300)
            .await
            .unwrap()
            .iter()
            .any(|c| c.identity == identity)
    );
    repo::save(&mut client, "b", "resumed", &complete(vec![a]))
        .await
        .unwrap();
    assert!(
        store::due(&pool, 300)
            .await
            .unwrap()
            .iter()
            .any(|c| c.identity == identity)
    );

    // One 300-node durable write and one negative verdict round. A changed
    // config digest between dispatch and commit does not get overwritten.
    let bulk: Vec<_> = (0..300).map(|i| fixture(i, 100 + i as u32)).collect();
    repo::save(&mut client, "bulk", "300", &complete(bulk))
        .await
        .unwrap();
    let cfg = LiveConfig::from_env();
    let mut rows: Vec<Candidate> = store::due(&pool, 500).await.unwrap();
    rows.retain(|r| r.node["subTag"] == "bulk");
    assert_eq!(rows.len(), 300);
    let changed = rows[0].identity.clone();
    client.execute("UPDATE node_explorer_node_registry SET node=node || '{\"name\":\"changed\"}'::jsonb WHERE identity=$1",&[&changed]).await.unwrap();
    let batch: Vec<_> = rows
        .into_iter()
        .map(|candidate| Completed {
            candidate,
            liveness: CheckResult {
                checked_at: Utc::now().to_rfc3339(),
                status: "reachable".into(),
                reachable: true,
                engine: "fixture".into(),
                ..Default::default()
            },
            exit: None,
        })
        .collect();
    let began = std::time::Instant::now();
    store::save_batch(&mut writer, &batch, &cfg).await.unwrap();
    eprintln!(
        "300 candidates -> 299 persisted, 1 stale discarded, transaction elapsed {:.1} ms",
        began.elapsed().as_secs_f64() * 1000.0
    );
    let count: i64 = client
        .query_one("SELECT count(*) FROM node_explorer_liveness_attempts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 299);
    let count: i64 = client
        .query_one("SELECT count(*) FROM node_explorer_connectivity", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 300); // legacy + 299 unchanged.

    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("index.html"),
        r#"<main id="root">isolated fixture</main>"#,
    )
    .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = listener.local_addr().unwrap();
    drop(listener);
    let auth = bcrypt::hash("local-fixture-only", 4).unwrap();
    let server = Server(
        Command::new(env!("CARGO_BIN_EXE_api"))
            .env("API_LISTEN", socket.to_string())
            .env("AUTH_USERNAME", "fixture")
            .env("AUTH_PASSWORD_HASH", auth)
            .env("AUTH_COOKIE_SECURE", "false")
            .env("RESULTS_CACHE_MS", "10")
            .env("PGHOST", &settings.host)
            .env("PGPORT", settings.port.to_string())
            .env("PGDATABASE", &settings.database)
            .env("PGUSER", &settings.user)
            .env("PGPASSWORD", &settings.password)
            .env("PGSCHEMA", &settings.schema)
            .env("PUBLIC_DIR", temp.path())
            .env("NODE_EXPLORER_ROOT", temp.path())
            .env("OPEN_API_APP_ID", "isolated-app")
            .env("OPEN_API_SECRET", "isolated-not-a-real-secret-0123456789")
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let endpoint = format!("http://{socket}");
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let mut ready = false;
    for _ in 0..60 {
        if let Ok(res) = http.get(format!("{endpoint}/api/health")).send().await
            && res.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ready);
    assert_eq!(
        http.get(format!("{endpoint}/api/results"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert!(
        http.get(format!("{endpoint}/"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("isolated fixture")
    );
    let logged = http
        .post(format!("{endpoint}/api/auth/login"))
        .header("X-Node-Explorer", "1")
        .json(&json!({"username":"fixture","password":"local-fixture-only"}))
        .send()
        .await
        .unwrap();
    assert_eq!(logged.status(), 200);
    let cookie = logged.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let filtered: Value = http
        .get(format!(
            "{endpoint}/api/results?page=1&limit=5&source=fmw86-http"
        ))
        .header("Cookie", cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["nodes"][0]["exit"]["ip"], "203.0.113.2");
    assert_eq!(filtered["nodes"][0]["ippure"]["ip"], "203.0.113.2");
    assert_eq!(filtered["nodes"][0]["country"], "JP");
    assert!(filtered["nodes"][0].get("rawConfig").is_none());
    assert_eq!(filtered["facets"]["source"][0]["value"], "fmw86-http");
    assert_eq!(
        http.get(format!("{endpoint}/api/open/v1/nodes?country=JP"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    // Executing the full production visibility query catches SQL syntax
    // regressions that simply checking application startup cannot detect.
    let services: Value = http
        .get(format!("{endpoint}/api/services"))
        .header("Cookie", cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(services["liveness"]["visibility"]["published"], 1);
    assert!(services["services"].as_array().is_some());
    // Authenticate the real signed API and prove durable nonce replay protection.
    use hmac::{Hmac, Mac};
    let path = "/api/open/v1/countries";
    let stamp = Utc::now().timestamp().to_string();
    let nonce = "isolated-pipeline-nonce-0001";
    let body_hash = hex::encode(Sha256::digest([]));
    let canonical = format!("GET\n{path}\n\n{body_hash}\n{stamp}\n{nonce}");
    let mut mac = Hmac::<Sha256>::new_from_slice(b"isolated-not-a-real-secret-0123456789").unwrap();
    mac.update(canonical.as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    let signed = || {
        http.get(format!("{endpoint}{path}"))
            .header("x-app-id", "isolated-app")
            .header("x-timestamp", &stamp)
            .header("x-nonce", nonce)
            .header("x-signature", &sig)
    };
    let signed_reply = signed().send().await.unwrap();
    assert_eq!(signed_reply.status(), 200);
    let signed_result: Value = signed_reply.json().await.unwrap();
    assert_eq!(signed_result["code"], "OK");
    assert_eq!(signed().send().await.unwrap().status(), 409);
    drop(server);
    drop(writer);
    drop(client);
    drop(pool);
    root.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}
