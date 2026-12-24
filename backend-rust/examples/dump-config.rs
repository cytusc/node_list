//! Writes one Xray batch config and one Mihomo batch config for `-test` runs.
//! Usage: cargo run --example dump-config -- <out-dir>

use std::path::PathBuf;

use node_explorer_backend::domain::Proxy;
use node_explorer_backend::kernel::{self, BatchItem, Engine};
use serde_json::json;

fn item(identity: &str, value: serde_json::Value) -> BatchItem {
    let proxy: Proxy = value.as_object().expect("object").clone();
    BatchItem {
        identity: identity.into(),
        proxy,
    }
}

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&dir).expect("dir");
    let items = vec![
        item(
            "vless",
            json!({
                "type": "vless", "server": "example.com", "port": 443,
                "uuid": "11111111-2222-3333-4444-555555555555",
                "tls": true, "servername": "example.com", "network": "ws",
                "ws-opts": {"path": "/ws", "headers": {"Host": "example.com"}}
            }),
        ),
        item(
            "trojan",
            json!({
                "type": "trojan", "server": "example.com", "port": 443,
                "password": "secret", "sni": "example.com", "skip-cert-verify": true
            }),
        ),
        item(
            "http",
            json!({
                "type": "http", "server": "1.2.3.4", "port": 8080,
                "username": "u", "password": "p", "tls": false
            }),
        ),
        item(
            "ss",
            json!({
                "type": "ss", "server": "5.6.7.8", "port": 8388,
                "cipher": "aes-256-gcm", "password": "secret"
            }),
        ),
    ];
    let ports = [19001u16, 19002, 19003, 19004];
    let xray_items: Vec<BatchItem> = items
        .iter()
        .filter(|item| kernel::xray_supported(&item.proxy))
        .cloned()
        .collect();
    let xray_ports: Vec<u16> = ports.iter().take(xray_items.len()).copied().collect();
    if xray_items.is_empty() {
        println!("no Xray-expressible nodes in this fixture");
        return;
    }
    let xray = kernel::xray_config(&xray_items, &xray_ports, "test-token").expect("xray config");
    std::fs::write(
        dir.join("xray.json"),
        serde_json::to_vec_pretty(&xray).unwrap(),
    )
    .expect("write xray");
    let mihomo = kernel::mihomo_config(&items, &ports).expect("mihomo config");
    std::fs::write(dir.join("mihomo.yaml"), mihomo).expect("write mihomo");
    println!("engine hint: {:?}", Engine::Mihomo);
    println!(
        "wrote {} bytes of xray config",
        std::fs::metadata(dir.join("xray.json")).unwrap().len()
    );
}
