//! Offline stdin/stdout adapter for differential testing the native converter
//! against `services/node-source-converter/converter.mjs` without starting the
//! production bridge. Mirrors the Node process contract: one JSON request on
//! stdin, one JSON response on stdout, `conversion-failed\n` on stderr exit 1.

use std::io::{Read, Write};

fn main() {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        fail();
    }
    let request: serde_json::Value = match serde_json::from_str(&input) {
        Ok(value) => value,
        Err(_) => fail(),
    };
    match node_explorer_backend::ingestion::native::convert_batch(&request) {
        Ok(result) => {
            let output = result.to_string();
            if output.len() > 64 << 20 {
                fail();
            }
            print!("{output}");
        }
        Err(_) => fail(),
    }
}

fn fail() -> ! {
    let _ = std::io::stderr().write_all(b"conversion-failed\n");
    std::process::exit(1);
}