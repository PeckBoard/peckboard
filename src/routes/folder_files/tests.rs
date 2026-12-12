//! Route-level tests (`oneshot`), Linux only.
#![cfg(target_os = "linux")]

use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Body,
    extract::{MatchedPath, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::auth::middleware::tests::{seed_authenticated_user, test_state};
use crate::db::models::{NewAuthSession, NewFolder, UpdateUser};
use crate::service::folder_files::grants::{self, Disposition, Grant};
use crate::state::AppState;

struct Fixture {
    _data: tempfile::TempDir,
    dir: tempfile::TempDir,
    state: Arc<AppState>,
    token: String,
    id: String,
}

impl Fixture {
    async fn new(role: &str) -> Self {
        let data = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(data.path());
        let token = seed_authenticated_user(&state, role).await;
        let id = uuid::Uuid::new_v4().to_string();
        state
            .db
            .create_folder(NewFolder {
                id: id.clone(),
                name: "f".into(),
                path: dir.path().to_string_lossy().into_owned(),
                created_at: chrono::Utc::now().to_rfc3339(),
            })
            .await
            .unwrap();
        Self {
            _data: data,
            dir,
            state,
            token,
            id,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn app(&self) -> Router {
        super::router(self.state.clone()).with_state(self.state.clone())
    }

    fn url(&self, route: &str, query: &str) -> String {
        format!("/api/folders/{}/files/{route}?{query}", self.id)
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
        let resp = self.app().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        (status, headers, body)
    }

    async fn get(&self, uri: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
        self.send(
            Request::builder()
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    async fn get_json(&self, uri: &str) -> (StatusCode, Value) {
        let (s, _, b) = self.get(uri).await;
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn post_json(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        let (s, _, b) = self
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn raw(&self, url: &str, range: Option<&str>) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut b = Request::builder().uri(url);
        if let Some(r) = range {
            b = b.header(header::RANGE, r);
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    /// Grant one item through the API; returns its URL.
    async fn grant(&self, path: &str, disposition: &str) -> String {
        let (s, v) = self
            .post_json(
                &self.url("grants", ""),
                json!({"tree": "", "items": [{"path": path, "disposition": disposition}]}),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["grants"][0]["url"]
            .as_str()
            .unwrap_or_else(|| panic!("no url: {v}"))
            .to_string()
    }
}

fn grant_id(url: &str) -> &str {
    url.rsplit('/').next().unwrap()
}

// ── Access and stubs ────────────────────────────────────────────────────

#[tokio::test]
async fn folder_files_route_invalid_tree_is_404_on_every_route() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join("a.txt"), "hello").unwrap();
    for route in ["list", "stat", "text", "hex", "archive"] {
        let (s, v) = f.get_json(&f.url(route, "tree=nope&path=a.txt")).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{route}");
        assert_eq!(v["code"], "invalid_tree", "{route}");
    }
    let (s, v) = f.get_json(&f.url("search", "tree=nope&q=a")).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("invalid_tree"))
    );
    let (s, v) = f
        .post_json(
            &f.url("grants", ""),
            json!({"tree": "nope", "items": [{"path": "a.txt"}]}),
        )
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("invalid_tree"))
    );
}

#[tokio::test]
async fn folder_files_route_stubs_answer_501() {
    let f = Fixture::new("admin").await;
    for uri in [f.url("trees", ""), f.url("changes", "tree=")] {
        let (s, _, _) = f.get(&uri).await;
        assert_eq!(s, StatusCode::NOT_IMPLEMENTED, "{uri}");
    }
    let (s, _) = f
        .post_json(
            &f.url("watch", ""),
            json!({"epoch": 0, "tree": "", "dirs": []}),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_IMPLEMENTED);
    let (s, _, _) = f
        .send(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/folders/{}/files/watch/abc", f.id))
                .header(header::AUTHORIZATION, format!("Bearer {}", f.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn folder_files_route_non_admin_gets_403_everywhere() {
    let f = Fixture::new("user").await;
    std::fs::write(f.path().join("a.txt"), "hello").unwrap();
    for (method, uri) in [
        (Method::GET, f.url("list", "")),
        (Method::GET, f.url("stat", "path=a.txt")),
        (Method::GET, f.url("text", "path=a.txt")),
        (Method::GET, f.url("hex", "path=a.txt")),
        (Method::GET, f.url("archive", "path=a.txt")),
        (Method::GET, f.url("search", "q=a")),
        (Method::POST, f.url("grants", "")),
        (Method::GET, f.url("trees", "")),
        (Method::GET, f.url("changes", "")),
        (Method::POST, f.url("watch", "")),
        (
            Method::DELETE,
            format!("/api/folders/{}/files/watch/x", f.id),
        ),
    ] {
        let (s, _, b) = f
            .send(
                Request::builder()
                    .method(method.clone())
                    .uri(&uri)
                    .header(header::AUTHORIZATION, format!("Bearer {}", f.token))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"tree":"","items":[]}"#))
                    .unwrap(),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{method} {uri}");
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["code"], "forbidden");
    }
}

// ── Reserved names, symlinks, listing ───────────────────────────────────

#[tokio::test]
async fn folder_files_route_git_paths_are_404() {
    let f = Fixture::new("admin").await;
    std::fs::create_dir_all(f.path().join(".git")).unwrap();
    std::fs::write(f.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(f.path().join(".git/config"), "[core]").unwrap();
    for (route, path) in [
        ("list", ".git"),
        ("stat", ".git/config"),
        ("text", ".git/config"),
        ("hex", ".git/config"),
        ("archive", ".git/config"),
        ("stat", ".GIT/config"),
    ] {
        let (s, v) = f.get_json(&f.url(route, &format!("path={path}"))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{route} {path}");
        assert_eq!(v["code"], "not_found", "{route} {path}");
    }
    let (s, v) = f
        .post_json(
            &f.url("grants", ""),
            json!({"tree": "", "items": [{"path": ".git/config"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["grants"][0]["error"].is_string(), "{v}");
    assert!(v["grants"][0].get("url").is_none());
    // The listing omits `.git`.
    let (_, v) = f.get_json(&f.url("list", "path=")).await;
    assert!(v["entries"].as_array().unwrap().is_empty(), "{v}");
}

#[tokio::test]
async fn folder_files_route_error_codes() {
    let f = Fixture::new("admin").await;
    let (s, v) = f.get_json(&f.url("stat", "tree=nope&path=x")).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("invalid_tree"))
    );
    let (s, v) = f.get_json(&f.url("stat", "path=missing.txt")).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    let (s, v) = f.get_json(&f.url("stat", "path=.git")).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    assert!(v["error"].is_string());
    let (s, v) = f.get_json(&f.url("list", "path=../x")).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );
}

#[tokio::test]
async fn folder_files_route_search_skips_git_and_symlinks() {
    let f = Fixture::new("admin").await;
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("match-out.txt"), "x").unwrap();
    std::fs::create_dir_all(f.path().join(".git")).unwrap();
    std::fs::write(f.path().join(".git/match-git.txt"), "x").unwrap();
    std::fs::create_dir_all(f.path().join("real")).unwrap();
    std::fs::write(f.path().join("real/match-in.txt"), "x").unwrap();
    std::os::unix::fs::symlink(f.path().join("real"), f.path().join("linkdir")).unwrap();
    std::os::unix::fs::symlink(outside.path(), f.path().join("outlink")).unwrap();
    let (s, v) = f.get_json(&f.url("search", "q=match")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let paths: Vec<&str> = v["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["real/match-in.txt"]);
}

#[tokio::test]
async fn folder_files_route_search_skips_non_utf8_paths() {
    let f = Fixture::new("admin").await;
    let p = f.path();
    std::fs::write(p.join(std::ffi::OsStr::from_bytes(b"report\xff.txt")), "x").unwrap();
    std::fs::write(p.join(std::ffi::OsStr::from_bytes(b"report\xfe.txt")), "x").unwrap();
    let odd = p.join(std::ffi::OsStr::from_bytes(b"dir\xfd"));
    std::fs::create_dir_all(&odd).unwrap();
    std::fs::write(odd.join("report.txt"), "x").unwrap();
    std::fs::write(p.join("report-ok.txt"), "x").unwrap();
    let (s, v) = f.get_json(&f.url("search", "q=report")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let paths: Vec<&str> = v["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["report-ok.txt"]);
    assert_eq!(v["skipped_names"], 3);
}

#[tokio::test]
async fn folder_files_route_dot_files_are_hidden() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join(".env"), "A=1").unwrap();
    std::fs::write(f.path().join("seen.txt"), "x").unwrap();
    let (_, v) = f.get_json(&f.url("list", "")).await;
    let entries = v["entries"].as_array().unwrap();
    let hidden: Vec<(&str, bool)> = entries
        .iter()
        .map(|e| (e["name"].as_str().unwrap(), e["hidden"].as_bool().unwrap()))
        .collect();
    assert!(hidden.contains(&(".env", true)), "{v}");
    assert!(hidden.contains(&("seen.txt", false)), "{v}");
}

#[tokio::test]
async fn folder_files_route_list_truncates_at_5000() {
    let f = Fixture::new("admin").await;
    std::fs::create_dir(f.path().join("big")).unwrap();
    for i in 0..5001 {
        std::fs::write(f.path().join(format!("big/f{i}")), "").unwrap();
    }
    let (s, v) = f.get_json(&f.url("list", "path=big")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["truncated"], true);
    assert_eq!(v["entries"].as_array().unwrap().len(), 5000);
}

#[tokio::test]
async fn folder_files_route_keys_are_distinct_and_stable() {
    let f = Fixture::new("admin").await;
    let p = f.path();
    std::fs::write(p.join("b:ff"), "1").unwrap();
    std::fs::write(p.join("~ff"), "2").unwrap();
    std::fs::write(p.join(std::ffi::OsStr::from_bytes(b"\xff")), "3").unwrap();
    let keys = |v: &Value| -> Vec<String> {
        let mut k: Vec<String> = v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["key"].as_str().unwrap().to_string())
            .collect();
        k.sort();
        k
    };
    let (_, a) = f.get_json(&f.url("list", "")).await;
    let (_, b) = f.get_json(&f.url("list", "")).await;
    let ka = keys(&a);
    assert_eq!(ka, vec!["b:ff", "u:b:ff", "u:~ff"]);
    assert_eq!(ka, keys(&b));
    let odd = a["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == "b:ff")
        .unwrap();
    assert_eq!(odd["unsupported"], true);
}

// ── Text and hex ────────────────────────────────────────────────────────

#[tokio::test]
async fn folder_files_route_text_rules() {
    let f = Fixture::new("admin").await;
    // A multi-byte character straddling the 8 KiB sniff boundary.
    let mut straddle = vec![b'a'; 8191];
    straddle.extend_from_slice("é".as_bytes());
    straddle.extend_from_slice(b"tail");
    std::fs::write(f.path().join("straddle.txt"), &straddle).unwrap();
    let (s, v) = f.get_json(&f.url("stat", "path=straddle.txt")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["text"], true, "{v}");
    assert_eq!(v["class"], "text");
    // `offset` inside a character moves forward.
    let (s, v) = f
        .get_json(&f.url("text", "path=straddle.txt&offset=8192&limit=1024"))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["offset"], 8193);
    assert_eq!(v["text"], "tail");
    assert_eq!(v["next_offset"], Value::Null);
    // limit below the minimum.
    let (s, v) = f
        .get_json(&f.url("text", "path=straddle.txt&limit=512"))
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );
    // Invalid bytes later in the file → U+FFFD and lossy.
    let mut later = vec![b'a'; 9000];
    later.push(0xff);
    later.push(b'b');
    std::fs::write(f.path().join("later.txt"), &later).unwrap();
    let (_, v) = f.get_json(&f.url("stat", "path=later.txt")).await;
    assert_eq!(v["text"], true);
    let (s, v) = f
        .get_json(&f.url("text", "path=later.txt&offset=8990&limit=1024"))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["lossy"], true);
    assert!(v["text"].as_str().unwrap().contains('\u{FFFD}'));
    // A binary file.
    std::fs::write(f.path().join("bin.dat"), [0u8, 1, 2, 3, 0]).unwrap();
    let (_, v) = f.get_json(&f.url("stat", "path=bin.dat")).await;
    assert_eq!(
        (v["text"].as_bool(), v["class"].as_str()),
        (Some(false), Some("binary"))
    );
    let (s, v) = f.get_json(&f.url("text", "path=bin.dat")).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::UNSUPPORTED_MEDIA_TYPE, Some("not_text"))
    );
}

#[tokio::test]
async fn folder_files_route_text_pages_a_3mib_line() {
    let f = Fixture::new("admin").await;
    let line = "é".repeat(3 * 1024 * 1024 / 2) + "z";
    std::fs::write(f.path().join("long.txt"), &line).unwrap();
    let mut offset = 0u64;
    let mut out = String::new();
    let mut pages = 0;
    loop {
        let (s, v) = f
            .get_json(&f.url(
                "text",
                &format!("path=long.txt&offset={offset}&limit=1048576"),
            ))
            .await;
        assert_eq!(s, StatusCode::OK);
        out.push_str(v["text"].as_str().unwrap());
        pages += 1;
        match v["next_offset"].as_u64() {
            Some(n) => {
                assert!(n > offset);
                offset = n;
            }
            None => break,
        }
    }
    assert!(pages >= 3);
    assert_eq!(out, line);
}

#[tokio::test]
async fn folder_files_route_stale_generation_is_409() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join("g.txt"), "aaaa bbbb").unwrap();
    let (_, v) = f.get_json(&f.url("stat", "path=g.txt")).await;
    let generation = v["generation"].as_str().unwrap().to_string();
    let (s, h, b) = f
        .get(&f.url("hex", &format!("path=g.txt&generation={generation}")))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b, b"aaaa bbbb");
    assert_eq!(h["x-file-generation"], generation.as_str());
    assert_eq!(h["x-file-size"], "9");
    // In-place, same-size rewrite (timestamps need a tick to move).
    std::thread::sleep(std::time::Duration::from_millis(30));
    {
        use std::io::{Seek, Write};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(f.path().join("g.txt"))
            .unwrap();
        file.seek(std::io::SeekFrom::Start(0)).unwrap();
        file.write_all(b"cccc dddd").unwrap();
    }
    for route in ["text", "hex"] {
        let (s, v) = f
            .get_json(&f.url(route, &format!("path=g.txt&generation={generation}")))
            .await;
        assert_eq!(
            (s, v["code"].as_str()),
            (StatusCode::CONFLICT, Some("changed")),
            "{route}"
        );
    }
}

// ── Grants and the raw route ────────────────────────────────────────────

#[tokio::test]
async fn folder_files_route_raw_range() {
    let f = Fixture::new("admin").await;
    let bytes: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(f.path().join("data.bin"), &bytes).unwrap();
    let url = f.grant("data.bin", "inline").await;
    let (s, h, b) = f.raw(&url, Some("bytes=0-99")).await;
    assert_eq!(s, StatusCode::PARTIAL_CONTENT);
    assert_eq!(b, &bytes[..100]);
    assert_eq!(h[header::CONTENT_RANGE], "bytes 0-99/1000");
    let (s, _, b) = f.raw(&url, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b, bytes);
    let (s, _, _) = f.raw(&url, Some("bytes=5000-")).await;
    assert_eq!(s, StatusCode::RANGE_NOT_SATISFIABLE);
}

#[tokio::test]
async fn folder_files_route_grant_refusals() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join("a.png"), "png").unwrap();
    // Unknown id.
    let (s, _, _) = f
        .raw(&grants::url("0123456789abcdef0123456789abcdef"), None)
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Expired.
    let url = f.grant("a.png", "inline").await;
    grants::force_expire(grant_id(&url));
    assert_eq!(f.raw(&url, None).await.0, StatusCode::FORBIDDEN);
    // Auth session row present but past its expiry.
    f.state
        .db
        .create_auth_session(NewAuthSession {
            id: "as-old".into(),
            user_id: "u1".into(),
            token_hash: "old-hash".into(),
            created_at: 0,
            expires_at: 1,
            user_agent: None,
            ip_address: None,
        })
        .await
        .unwrap();
    let (_, v) = f.get_json(&f.url("stat", "path=a.png")).await;
    let id = grants::issue(Grant {
        folder_id: f.id.clone(),
        tree: String::new(),
        path: "a.png".into(),
        auth_session_id: "as-old".into(),
        generation: v["generation"].as_str().unwrap().into(),
        disposition: Disposition::Inline,
        expires_ms: grants::now_ms() + 60_000,
    });
    assert_eq!(
        f.raw(&grants::url(&id), None).await.0,
        StatusCode::FORBIDDEN
    );
    // Works before demotion, refused after.
    let url = f.grant("a.png", "inline").await;
    assert_eq!(f.raw(&url, None).await.0, StatusCode::OK);
    f.state
        .db
        .update_user(
            "u1",
            UpdateUser {
                role: Some("user".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(f.raw(&url, None).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn folder_files_route_grant_dies_with_its_auth_session() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join("a.png"), "png").unwrap();
    let url = f.grant("a.png", "inline").await;
    assert_eq!(f.raw(&url, None).await.0, StatusCode::OK);
    f.state.db.delete_auth_session("as1").await.unwrap();
    assert_eq!(f.raw(&url, None).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn folder_files_route_replaced_file_is_409() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join("v.mp4"), vec![1u8; 500]).unwrap();
    let url = f.grant("v.mp4", "inline").await;
    assert_eq!(
        f.raw(&url, Some("bytes=0-9")).await.0,
        StatusCode::PARTIAL_CONTENT
    );
    std::fs::write(f.path().join("v.new"), vec![2u8; 500]).unwrap();
    std::fs::rename(f.path().join("v.new"), f.path().join("v.mp4")).unwrap();
    assert_eq!(f.raw(&url, None).await.0, StatusCode::CONFLICT);
    assert_eq!(f.raw(&url, Some("bytes=0-9")).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn folder_files_route_disposition_comes_from_the_grant() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join("a.png"), "png").unwrap();
    std::fs::write(f.path().join("x.svg"), "<svg/>").unwrap();
    std::fs::write(f.path().join("x.html"), "<p>").unwrap();
    let (_, h, _) = f.raw(&f.grant("a.png", "inline").await, None).await;
    assert_eq!(h[header::CONTENT_TYPE], "image/png");
    assert!(h.get(header::CONTENT_DISPOSITION).is_none());
    let (_, h, _) = f.raw(&f.grant("a.png", "attachment").await, None).await;
    assert_eq!(h[header::CONTENT_TYPE], "application/octet-stream");
    assert!(
        h[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    for name in ["x.svg", "x.html"] {
        let (_, h, _) = f.raw(&f.grant(name, "inline").await, None).await;
        assert_eq!(
            h[header::CONTENT_TYPE],
            "application/octet-stream",
            "{name}"
        );
        assert!(
            h[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("attachment"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn folder_files_route_grants_batch_rules() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join("a.png"), "png").unwrap();
    std::fs::create_dir(f.path().join("d")).unwrap();
    let (s, v) = f
        .post_json(
            &f.url("grants", ""),
            json!({"tree": "", "items": [
                {"path": "a.png", "disposition": "inline"},
                {"path": "missing.png"},
                {"path": "d"},
                {"path": "../x"},
            ]}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let g = v["grants"].as_array().unwrap();
    assert!(
        g[0]["url"]
            .as_str()
            .unwrap()
            .starts_with(grants::RAW_PREFIX)
    );
    assert!(g[0]["generation"].is_string());
    for item in &g[1..] {
        assert!(item["error"].is_string(), "{item}");
    }
    assert!(v["expires_ms"].as_i64().unwrap() <= grants::now_ms() + grants::GRANT_TTL_MS);
    let items: Vec<Value> = (0..101).map(|_| json!({"path": "a.png"})).collect();
    let (s, _) = f
        .post_json(&f.url("grants", ""), json!({"tree": "", "items": items}))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

/// `io::Write` into a shared buffer, for capturing trace output.
#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn capture_route(
    State(sink): State<Arc<Mutex<Vec<String>>>>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(p) = req.extensions().get::<MatchedPath>() {
        sink.lock().unwrap().push(p.as_str().to_string());
    }
    next.run(req).await
}

#[tokio::test]
async fn folder_files_route_raw_headers_and_logs_hide_the_grant() {
    let f = Fixture::new("admin").await;
    std::fs::write(f.path().join("a.png"), "png").unwrap();
    let url = f.grant("a.png", "inline").await;
    let id = grant_id(&url).to_string();

    // The production layer stack around the router.
    let routes = Arc::new(Mutex::new(Vec::new()));
    let app = super::router(f.state.clone())
        .layer(middleware::from_fn_with_state(
            routes.clone(),
            capture_route,
        ))
        .layer(middleware::from_fn(crate::impact_log::record_route))
        .layer(middleware::from_fn(crate::security::security_headers))
        .layer(super::http_trace_layer())
        .with_state(f.state.clone());

    let buf = Arc::new(Mutex::new(Vec::new()));
    let writer = Capture(buf.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::FULL)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let resp = app
        .oneshot(Request::builder().uri(&url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let _ = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
    drop(guard);

    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("no-store")
    );
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let log = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    assert!(
        log.contains(grants::RAW_ROUTE),
        "the request span must be recorded: {log}"
    );
    assert!(
        !log.contains(&id),
        "trace output leaked the grant id: {log}"
    );
    // The request logger (impact_log) records the matched route template.
    let seen = routes.lock().unwrap().clone();
    assert_eq!(seen, vec![grants::RAW_ROUTE.to_string()]);
    assert!(seen.iter().all(|r| !r.contains(&id)));
}
