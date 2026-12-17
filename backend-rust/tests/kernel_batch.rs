//! End-to-end kernel batch test.
//!
//! Requires real `xray`/`mihomo` binaries:
//!   XRAY_BIN=... MIHOMO_BIN=... cargo test --test kernel_batch -- --ignored
//!
//! Topology: probe client -> batch listener -> local HTTP proxy node -> local
//! target server. This exercises config generation, process startup, readiness,
//! per-inbound routing and the HTTP client used by the probes.

use std::time::Duration;

use node_explorer_backend::domain::Proxy;
use node_explorer_backend::kernel::{self, Batch, BatchItem, Engine};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

async fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    listener.local_addr().expect("addr").port()
}

async fn target_server(listener: TcpListener) {
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(async move {
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        });
    }
}

async fn proxy_server(listener: TcpListener) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(async move {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).await.is_err() {
                return;
            }
            let mut host = String::new();
            let mut method = String::new();
            let mut path = String::new();
            for (index, token) in line.split_whitespace().enumerate() {
                match index {
                    0 => method = token.to_string(),
                    1 => {
                        if let Some(rest) = token.strip_prefix("http://") {
                            let (authority, suffix) = rest.split_once('/').unwrap_or((rest, ""));
                            host = authority.to_string();
                            path = format!("/{suffix}");
                        } else {
                            path = token.to_string();
                        }
                    }
                    _ => {}
                }
            }
            let mut header = String::new();
            loop {
                header.clear();
                if reader.read_line(&mut header).await.is_err() {
                    return;
                }
                if header == "\r\n" || header == "\n" || header.is_empty() {
                    break;
                }
                if let Some(value) = header.strip_prefix("Host:") {
                    if host.is_empty() {
                        host = value.trim().to_string();
                    }
                }
            }
            if method.is_empty() || host.is_empty() {
                eprintln!("proxy: bad request line={line:?} host={host:?}");
                return;
            }
            let Ok(mut upstream) = TcpStream::connect(&host).await else {
                eprintln!("proxy: connect failed {host}");
                return;
            };
            if method.eq_ignore_ascii_case("CONNECT") {
                if reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(reader.get_mut(), &mut upstream).await;
                return;
            }
            let request =
                format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            if upstream.write_all(request.as_bytes()).await.is_err() {
                return;
            }
        });
    }
}

fn http_node(port: u16) -> BatchItem {
    let proxy: Proxy = json!({
        "type": "http", "server": "127.0.0.1", "port": port
    })
    .as_object()
    .expect("object")
    .clone();
    BatchItem {
        identity: "local-http".into(),
        proxy,
    }
}

#[tokio::test]
#[ignore = "requires XRAY_BIN and a reachable local proxy node"]
async fn routes_one_batch_inbound_to_its_own_node() {
    exercise(Engine::Xray).await;
}

#[tokio::test]
#[ignore = "requires MIHOMO_BIN and a reachable local proxy node"]
async fn mihomo_routes_one_batch_inbound_to_its_own_node() {
    exercise(Engine::Mihomo).await;
}

async fn exercise(engine: Engine) {
    let target_port = free_port().await;
    let proxy_target_port = free_port().await;
    let batch_port = free_port().await;
    let target = TcpListener::bind(("127.0.0.1", target_port))
        .await
        .expect("target");
    let proxy_target = TcpListener::bind(("127.0.0.1", proxy_target_port))
        .await
        .expect("proxy target");
    tokio::spawn(target_server(target));
    tokio::spawn(proxy_server(proxy_target));

    let batch = Batch::start(vec![http_node(proxy_target_port)], batch_port, Some(engine))
        .await
        .expect("batch start");
    let url = batch.proxy_url(0).expect("proxy url");
    let client = kernel::build_client(&url, Duration::from_secs(5))
        .await
        .expect("client");
    let response = client
        .get(format!("http://127.0.0.1:{target_port}/health"))
        .send()
        .await
        .expect("probe request");
    let status = response.status().as_u16();
    if status != 204 {
        println!("kernel log:\n{}", batch.log_tail());
        panic!("unexpected status {status}");
    }
}
