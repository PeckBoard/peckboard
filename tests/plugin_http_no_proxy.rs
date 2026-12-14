//! A plugin's brokered `http-request` never goes through the system proxy
//! of the server's environment (`HTTP_PROXY` / `ALL_PROXY`): the guard
//! checked and pinned the target's addresses, and a proxy would connect
//! somewhere else.
//!
//! Its own test binary: the proxy variables are process-wide, so no other
//! test may run beside it.

#[path = "common/echo_fixture.rs"]
mod echo_fixture;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use peckboard::db::Db;
use peckboard::plugin::manager::PluginManager;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A local HTTP server answering every request with `status` and a short
/// JSON body; counts the connections it accepted.
async fn server(status: &'static str, hits: Arc<AtomicUsize>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hits.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{{\"ok\":true}}"
                );
                let _ = s.write_all(reply.as_bytes()).await;
            });
        }
    });
    port
}

#[tokio::test]
async fn plugin_http_ignores_the_system_proxy() {
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let target_hits = Arc::new(AtomicUsize::new(0));
    let proxy_port = server("502 Bad Gateway", proxy_hits.clone()).await;
    let target_port = server("200 OK", target_hits.clone()).await;
    let proxy = format!("http://127.0.0.1:{proxy_port}");
    // SAFETY: this test binary has a single test, and the variables are set
    // before any client is built.
    unsafe {
        for name in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            std::env::set_var(name, &proxy);
        }
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");
    }

    let tmp = tempfile::tempdir().unwrap();
    let plugins = PluginManager::new(tmp.path(), Db::in_memory().unwrap());
    let wasm = echo_fixture::echo_with(|m| {
        m.network.hosts = vec![format!("127.0.0.1:{target_port}")];
    });
    echo_fixture::install_granted(&plugins, &wasm).await;

    let input = json!({ "url": format!("http://127.0.0.1:{target_port}/x"), "method": "GET" });
    let reply: Value = plugins
        .invoke_mcp_tool(
            "echo",
            json!({ "op": "call", "iface": "http", "func": "http-request", "input": input.to_string() }),
            json!({}),
        )
        .await
        .expect("fixture serves tool 'echo'")
        .expect("request allowed");
    assert_eq!(reply["status"], 200, "{reply}");
    assert_eq!(target_hits.load(Ordering::SeqCst), 1, "direct connection");
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 0, "proxy never used");
}
