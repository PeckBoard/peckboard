use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

fn acp_fixture() {
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(
        cwd.parent(),
        Some(std::env::temp_dir().canonicalize().unwrap().as_path())
    );
    for line in std::io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let result = match request["method"].as_str().unwrap() {
            "initialize" => json!({"protocolVersion":1}),
            "session/new" => {
                assert_eq!(request["params"]["cwd"], json!(cwd));
                json!({"sessionId":"fixture","models":{"availableModels":[{"modelId":"fixture-model","name":"Fixture"}]}})
            }
            method => panic!("unexpected ACP method {method}"),
        };
        println!(
            "{}",
            json!({"jsonrpc":"2.0","id":request["id"],"result":result})
        );
        std::io::stdout().flush().unwrap();
    }
}

fn refresh(executable: &std::path::Path, replies: &[Value]) -> Vec<Value> {
    let scoped = tempfile::tempdir().unwrap();
    #[allow(
        clippy::disallowed_methods,
        reason = "Exercise the Cargo-built provider with this test executable as its ACP fixture."
    )]
    let mut runner = Command::new(env!("CARGO_BIN_EXE_peckboard-provider-antigravity"))
        .env("TMPDIR", scoped.path())
        .env("TMP", scoped.path())
        .env("TEMP", scoped.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = runner.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        json!({"type":"run","request":{"type":"models"}})
    )
    .unwrap();
    for reply in std::iter::once(&json!({"value":executable})).chain(replies) {
        writeln!(
            input,
            "{}",
            json!({"type":"host_result","result":reply.to_string()})
        )
        .unwrap();
    }
    drop(input);
    let output = runner.wait_with_output().unwrap();
    assert!(output.status.success());
    output
        .stdout
        .as_slice()
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect()
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("acp") {
        return acp_fixture();
    }
    let executable = std::env::current_exe().unwrap();
    let frames = refresh(&executable, &[json!({}), json!({}), json!({})]);
    assert_eq!(frames[0]["type"], "ready");
    assert_eq!(frames[1]["name"], "peckboard_get_plugin_setting");
    assert_eq!(
        frames[2]["name"],
        "peckboard_provider_antigravity_probe_cache_get"
    );
    assert_eq!(
        serde_json::from_str::<Value>(frames[2]["input"].as_str().unwrap()).unwrap()["executable"],
        json!(executable)
    );
    assert_eq!(
        frames[3]["name"],
        "peckboard_provider_antigravity_probe_cache_put"
    );
    let cached: Value = serde_json::from_str(frames[3]["input"].as_str().unwrap()).unwrap();
    assert_eq!(cached["session"]["sessionId"], "fixture");
    assert_eq!(frames[4]["name"], "peckboard_store_put");
    assert_eq!(frames[5]["result"]["Ok"][1]["id"], "fixture-model");

    let unavailable = executable.with_file_name("missing-acp-fixture");
    let hit = refresh(&unavailable, &[cached, json!({})]);
    assert_eq!(hit[3]["name"], "peckboard_store_put");
    assert_eq!(hit[4]["result"]["Ok"][1]["id"], "fixture-model");

    let failed_probe = refresh(&unavailable, &[json!({}), json!({}), json!({})]);
    assert_eq!(
        failed_probe[3]["name"],
        "peckboard_provider_antigravity_probe_cache_put"
    );
    let empty: Value = serde_json::from_str(failed_probe[3]["input"].as_str().unwrap()).unwrap();
    assert_eq!(empty.get("session"), Some(&Value::Null));
    assert_eq!(failed_probe[4]["name"], "peckboard_store_get");
    for id in ["fresh-one", "fresh-two"] {
        let negative = refresh(
            &unavailable,
            &[json!({"session":null}), json!({"value":[{"id":id}]})],
        );
        assert_eq!(negative[3]["name"], "peckboard_store_get");
        assert_eq!(negative[4]["result"]["Ok"][1]["id"], id);
    }
}
