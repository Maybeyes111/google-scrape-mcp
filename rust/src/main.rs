//! Google Scrape MCP — port Rust. MCP stdio JSON-RPC manual (serde_json):
//! initialize, notifications/initialized, ping, tools/list, tools/call.
//! Framing newline-delimited JSON (standar MCP stdio); header
//! Content-Length juga diterima untuk kompatibilitas klien lama.

mod block;
mod client;
mod dork;
mod parsers;
mod schema;
mod tools;

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use client::{Client, Config};
use tools::State;

async fn handle(state: Arc<State>, msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id = msg.get("id").cloned();
    let is_notification = id.is_none() || method.starts_with("notifications/");

    let result: Result<Value, (i64, String)> = match method {
        "initialize" => {
            let client_version = msg
                .pointer("/params/protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05")
                .to_string();
            Ok(json!({
                "protocolVersion": client_version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "google-scrape", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Google scraping tanpa API key (port Rust). Status jujur: ok|blocked|rate_limited|limited|empty|error. Panggil google_help untuk panduan; google_dork untuk dorking terstruktur; google_multi_search untuk banyak query.",
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": schema::tool_definitions()})),
        "tools/call" => {
            let name = msg.pointer("/params/name").and_then(|v| v.as_str()).unwrap_or("");
            let args = msg.pointer("/params/arguments").cloned().unwrap_or(json!({}));
            if name.is_empty() {
                Err((-32602, "params.name wajib diisi".into()))
            } else if !schema::tool_definitions().iter().any(|t| t["name"] == name) {
                Err((-32602, format!("tool tidak dikenal: {name}")))
            } else {
                let out = tools::call_tool(state, name, &args).await;
                let is_error = out["status"] == "error";
                Ok(json!({
                    "content": [{"type": "text", "text": serde_json::to_string(&out).unwrap_or_default()}],
                    "structuredContent": out,
                    "isError": is_error,
                }))
            }
        }
        _ if is_notification => return None,
        other => Err((-32601, format!("method tidak dikenal: {other}"))),
    };

    if is_notification {
        return None;
    }
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": code, "message": message},
        }),
    })
}

#[tokio::main]
async fn main() {
    let cfg = Config::from_env();
    let client = match Client::new(cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("google-scrape-mcp: {e}");
            std::process::exit(1);
        }
    };
    let state = Arc::new(State { client });

    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = tokio::io::stdout();

    loop {
        // Baca satu pesan: baris JSON, atau header Content-Length + body.
        let mut line = String::new();
        let n = match reader.read_line(&mut line).await {
            Ok(0) => break, // EOF
            Ok(n) => n,
            Err(e) => {
                eprintln!("google-scrape-mcp: stdin error: {e}");
                break;
            }
        };
        let _ = n;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let payload: String = if trimmed.to_lowercase().starts_with("content-length:") {
            let len: usize = trimmed
                .split(':')
                .nth(1)
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            // Konsumsi header sisanya sampai baris kosong.
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).await.unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
            }
            let mut buf = vec![0u8; len];
            if reader.read_exact(&mut buf).await.is_err() {
                break;
            }
            String::from_utf8_lossy(&buf).into_owned()
        } else {
            trimmed.to_string()
        };

        let parsed: Result<Value, _> = serde_json::from_str(&payload);
        let responses: Vec<Value> = match parsed {
            Ok(Value::Array(batch)) => {
                let mut out = Vec::new();
                for msg in &batch {
                    if let Some(r) = handle(state.clone(), msg).await {
                        out.push(r);
                    }
                }
                out
            }
            Ok(msg) => match handle(state.clone(), &msg).await {
                Some(r) => vec![r],
                None => vec![],
            },
            Err(e) => vec![json!({
                "jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": format!("parse error: {e}")},
            })],
        };

        for resp in responses {
            let mut text = serde_json::to_string(&resp).unwrap_or_default();
            text.push('\n');
            if stdout.write_all(text.as_bytes()).await.is_err() {
                return;
            }
            let _ = stdout.flush().await;
        }
    }
}
