use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn invoke(request: Value) -> (Value, Vec<Value>) {
    let exe = env!("CARGO_BIN_EXE_peckboard-provider-mock");
    #[allow(
        clippy::disallowed_methods,
        reason = "Launch the Cargo-built Mock provider to exercise its stdio protocol."
    )]
    let mut child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let frame = |line: String| serde_json::from_str::<Value>(&line).unwrap();
    assert_eq!(
        frame(lines.next().unwrap().unwrap()),
        json!({
            "type":"ready","protocol":1,"provider_id":"mock","version":env!("CARGO_PKG_VERSION")
        })
    );
    writeln!(input, "{}", json!({"type":"run","request":request})).unwrap();
    let mut calls = Vec::new();
    let result = loop {
        let reply = frame(lines.next().unwrap().unwrap());
        if reply["type"] == "result" {
            break reply["result"].clone();
        }
        assert_eq!(reply["type"], "host_call");
        calls.push(frame(reply["input"].as_str().unwrap().to_owned()));
        writeln!(
            input,
            "{}",
            json!({"type":"host_result","result":"{\"stop\":false}"})
        )
        .unwrap();
    };
    drop(input);
    assert!(lines.next().is_none());
    assert!(child.wait().unwrap().success());
    (result, calls)
}

#[test]
fn describes_registered_mock_and_serves_its_static_catalog() {
    let (result, calls) = invoke(json!({"type":"describe"}));
    assert!(calls.is_empty());
    assert_eq!(result["Ok"]["registration"]["id"], "mock");
    assert!(result["Ok"]["manifest"].is_object());
    assert_eq!(invoke(json!({"type":"models"})).0, json!({"Ok":null}));
}

#[test]
fn sends_using_native_host_calls() {
    let (result, calls) = invoke(json!({"type":"send","payload":{
        "session_id":"fixture","spawn_config":{"model":"mock:echo"},"message":{"text":"hello"}
    }}));
    assert_eq!(result, json!({"Ok":null}));
    assert!(calls.iter().any(|v| v["event"]["kind"] == "completed"));
    assert!(invoke(json!({"type":"send","payload":{}})).0["Err"].is_string());
}
