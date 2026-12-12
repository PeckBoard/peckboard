//! `GET .../trees` (repos and worktrees, with heads read from git at
//! request time) and `GET .../changes` (changed files, or differences from
//! a base tree).

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::service::folder_files::discovery::{self, RepoInfo, TreeInfo, TreeLocation};
use crate::service::folder_files::git::{self, ChangesResponse, TreeState};
use crate::service::folder_files::{FilesError, jail::ValidatedTree};
use crate::state::AppState;

fn bad_query(e: QueryRejection) -> FilesError {
    FilesError::BadRequest(e.body_text())
}

fn json_or_error<T: Serialize>(r: Result<T, FilesError>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

// ── trees ───────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct TreesQuery {
    #[serde(default)]
    refresh: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct WorktreeRow {
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub main: bool,
    pub state: TreeState,
    pub changes: Option<usize>,
    pub last_commit_ms: Option<i64>,
    pub card_id: Option<String>,
    pub card_title: Option<String>,
    pub session_id: Option<String>,
    pub session_name: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RepoRow {
    pub path: String,
    pub name: String,
    pub outside_count: usize,
    pub worktrees: Vec<WorktreeRow>,
}

#[derive(Debug, Serialize)]
pub struct TreesResponse {
    pub repos: Vec<RepoRow>,
    pub root_is_repo: bool,
    pub truncated: bool,
}

/// One snapshot tree → its row. `inside` trees get one bounded status run
/// (cached 2 s); `missing` ones never start git.
async fn worktree_row(
    state: &AppState,
    folder_id: &str,
    info: &TreeInfo,
    sessions: &[crate::db::models::Session],
) -> WorktreeRow {
    let status = match info.location {
        TreeLocation::Missing => None,
        TreeLocation::Inside => {
            match discovery::validate_tree(state, folder_id, &info.path).await {
                Ok(tree) => Some(git::tree_status(folder_id, &tree).await),
                // Vanished since the snapshot was taken.
                Err(_) => None,
            }
        }
    };
    let card = match &info.card_id8 {
        Some(id8) => state.db.find_card_by_id_prefix(id8).await.ok().flatten(),
        None => None,
    };
    // A card's worker runs in the card's worktree (see
    // `provider::manager::card_worktree_or_folder`); sessions are ordered
    // by last activity, newest first.
    let session = card.as_ref().and_then(|c| {
        sessions
            .iter()
            .find(|s| s.card_id.as_deref() == Some(&c.id))
    });
    let (state_, branch, head, changes, last_commit_ms) = match &status {
        Some(st) => (
            st.state,
            st.branch.clone(),
            st.head.clone(),
            st.changes,
            st.last_commit_ms,
        ),
        None => (TreeState::Missing, info.branch.clone(), None, None, None),
    };
    WorktreeRow {
        path: info.path.clone(),
        branch,
        head,
        main: info.main,
        state: state_,
        changes,
        last_commit_ms,
        card_id: card.as_ref().map(|c| c.id.clone()),
        card_title: card.as_ref().map(|c| c.title.clone()),
        session_id: session.map(|s| s.id.clone()),
        session_name: session.map(|s| s.name.clone()),
    }
}

async fn repo_row(
    state: &AppState,
    folder_id: &str,
    repo: &RepoInfo,
    sessions: &[crate::db::models::Session],
) -> RepoRow {
    let rows = repo
        .trees
        .iter()
        .map(|t| worktree_row(state, folder_id, t, sessions));
    RepoRow {
        path: repo.path.clone(),
        name: repo.name.clone(),
        outside_count: repo.outside_count,
        worktrees: futures_util::future::join_all(rows).await,
    }
}

/// GET /api/folders/{id}/files/trees?refresh
pub async fn trees(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<TreesQuery>, QueryRejection>,
) -> Response {
    json_or_error(
        async {
            let Query(q) = q.map_err(bad_query)?;
            if q.refresh
                .as_deref()
                .is_some_and(|r| matches!(r, "1" | "true"))
            {
                discovery::invalidate(&id);
            }
            let snap = discovery::snapshot(&state, &id).await?;
            let sessions = if snap
                .repos
                .iter()
                .any(|r| r.trees.iter().any(|t| t.card_id8.is_some()))
            {
                state
                    .db
                    .list_sessions_by_folder(&id)
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let repos = snap
                .repos
                .iter()
                .map(|r| repo_row(&state, &id, r, &sessions));
            Ok(TreesResponse {
                repos: futures_util::future::join_all(repos).await,
                root_is_repo: snap.root_is_repo,
                truncated: snap.truncated,
            })
        }
        .await,
    )
}

// ── changes ─────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ChangesQuery {
    #[serde(default)]
    tree: String,
    #[serde(default)]
    base: Option<String>,
}

/// A request's tree after the precedence checks: usable, or a known
/// worktree that cannot be used (→ `available: false`).
enum Side {
    Usable(Box<ValidatedTree>),
    Unusable(String),
}

async fn side(
    state: &AppState,
    folder_id: &str,
    info: &TreeInfo,
    what: &str,
) -> Result<Side, FilesError> {
    if info.location == TreeLocation::Missing {
        return Ok(Side::Unusable(format!("The {what}'s directory is missing")));
    }
    Ok(Side::Usable(Box::new(
        discovery::validate_tree(state, folder_id, &info.path).await?,
    )))
}

/// Precedence, for `tree` and `base`: not a worktree in the snapshot → 404;
/// both known but of different repos → 400; a known worktree that is
/// missing, unborn, timed out or unavailable → 200 `available: false`.
async fn changes_inner(
    state: &AppState,
    folder_id: &str,
    q: ChangesQuery,
) -> Result<ChangesResponse, FilesError> {
    let tree_rel = q.tree.trim_matches('/').to_string();
    let Some(base) = q.base else {
        let snap = discovery::snapshot(state, folder_id).await?;
        if let Some((_, info)) = snap.tree(&tree_rel)
            && info.location == TreeLocation::Missing
        {
            return Ok(ChangesResponse::unavailable(
                "The worktree's directory is missing",
            ));
        }
        // `""` is always valid; a plain folder answers `available: false`.
        let tree = discovery::validate_tree(state, folder_id, &tree_rel).await?;
        return Ok(git::changes(folder_id, &tree).await);
    };
    let base_rel = base.trim_matches('/').to_string();
    let snap = discovery::snapshot(state, folder_id).await?;
    let tree_hit = snap.tree(&tree_rel);
    let base_hit = snap.tree(&base_rel);
    if base_hit.is_none() || (tree_hit.is_none() && !tree_rel.is_empty()) {
        return Err(FilesError::InvalidTree);
    }
    let (Some((tree_repo, tree_info)), Some((base_repo, base_info))) = (tree_hit, base_hit) else {
        // `tree=""` in a folder whose root is not a repo: no common repo.
        return Err(FilesError::BadRequest(
            "tree and base must be worktrees of the same repository".into(),
        ));
    };
    if tree_repo.path != base_repo.path {
        return Err(FilesError::BadRequest(
            "tree and base must be worktrees of the same repository".into(),
        ));
    }
    let tree = match side(state, folder_id, tree_info, "worktree").await? {
        Side::Usable(t) => t,
        Side::Unusable(reason) => return Ok(ChangesResponse::unavailable(reason)),
    };
    let base = match side(state, folder_id, base_info, "base worktree").await? {
        Side::Usable(t) => t,
        Side::Unusable(reason) => return Ok(ChangesResponse::unavailable(reason)),
    };
    Ok(git::compare(folder_id, &tree, &base).await)
}

/// GET /api/folders/{id}/files/changes?tree[&base]
pub async fn changes(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<ChangesQuery>, QueryRejection>,
) -> Response {
    json_or_error(
        async {
            let Query(q) = q.map_err(bad_query)?;
            changes_inner(&state, &id, q).await
        }
        .await,
    )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::time::{Duration, Instant};

    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::db::models::{NewCard, NewProject, NewSession};
    use crate::service::folder_files::git::seam;
    use crate::service::folder_files::git::test_support::{Env, git_ok, git_raw, repo, write};

    async fn get(env: &Env, route: &str, query: &str) -> (StatusCode, Value) {
        let app =
            crate::routes::folder_files::router(env.state.clone()).with_state(env.state.clone());
        let req = Request::builder()
            .uri(format!("/api/folders/{}/files/{route}?{query}", env.id))
            .header(header::AUTHORIZATION, format!("Bearer {}", env.token))
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    fn worktree<'a>(v: &'a Value, path: &str) -> &'a Value {
        v["repos"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| r["worktrees"].as_array().unwrap())
            .find(|w| w["path"] == path)
            .unwrap_or_else(|| panic!("no worktree {path}: {v}"))
    }

    /// `(path, status, old_path)` of a `changes` body, sorted.
    fn files(v: &Value) -> Vec<(String, String, Option<String>)> {
        let mut out: Vec<_> = v["files"]
            .as_array()
            .unwrap_or_else(|| panic!("no files: {v}"))
            .iter()
            .map(|f| {
                (
                    f["path"].as_str().unwrap().to_string(),
                    f["status"].as_str().unwrap().to_string(),
                    f["old_path"].as_str().map(str::to_string),
                )
            })
            .collect();
        out.sort();
        out
    }

    fn file(path: &str, status: &str, old: Option<&str>) -> (String, String, Option<String>) {
        (path.into(), status.into(), old.map(str::to_string))
    }

    /// Git marker of each entry of a `list` body.
    fn marks(v: &Value) -> std::collections::HashMap<String, Value> {
        v["entries"]
            .as_array()
            .unwrap_or_else(|| panic!("no entries: {v}"))
            .iter()
            .map(|e| (e["name"].as_str().unwrap().to_string(), e["git"].clone()))
            .collect()
    }

    async fn seed_card_session(env: &Env, card_id: &str) {
        let ts = chrono::Utc::now().to_rfc3339();
        env.state
            .db
            .create_project(NewProject {
                id: "p1".into(),
                name: "P".into(),
                context: String::new(),
                folder_id: env.id.clone(),
                worker_count: 1,
                status: "active".into(),
                workflow: "task".into(),
                model: None,
                effort: None,
                parallel_instructions: false,
                auto_notify_changes: false,
                worker_communication: false,
                created_at: ts.clone(),
                last_accessed_at: ts.clone(),
                budget_usd_cents: None,
                budget_period: None,
                worktree_isolation: true,
            })
            .await
            .unwrap();
        env.state
            .db
            .create_card(NewCard {
                id: card_id.into(),
                project_id: "p1".into(),
                title: "A card".into(),
                description: String::new(),
                step: "in_progress".into(),
                priority: 1,
                workflow: "task".into(),
                model: None,
                effort: None,
                blocked: false,
                block_reason: None,
                created_at: ts.clone(),
                updated_at: ts.clone(),
                system_prompt_name: None,
            })
            .await
            .unwrap();
        env.state
            .db
            .create_session(NewSession {
                id: "s-card".into(),
                name: "Card worker".into(),
                folder_id: env.id.clone(),
                card_id: Some(card_id.into()),
                project_id: Some("p1".into()),
                is_worker: true,
                created_at: ts.clone(),
                last_activity: ts,
                ..NewSession::default()
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn folder_files_git_trees_roster() {
        let env = Env::new().await;
        let f = env.folder.clone();
        let alpha = f.join("alpha");
        repo(&alpha, &[("a.txt", "a\n")]);
        let card_tree = "alpha/.peckboard/worktrees/abcd1234";
        let add = |path: &std::path::Path, extra: &[&str]| {
            let p = path.to_string_lossy().into_owned();
            let mut args = vec!["worktree", "add", "-q", p.as_str()];
            args.extend(extra);
            git_ok(&alpha, &args);
        };
        add(&f.join(card_tree), &["-b", "card/abcd1234"]);
        add(&f.join("wt-in"), &["-b", "feature"]);
        add(&env.outside().join("wt-out"), &["-b", "outside"]);
        add(&f.join("wt-gone"), &["-b", "gone"]);
        std::fs::remove_dir_all(f.join("wt-gone")).unwrap();
        add(&f.join("wt-det"), &["--detach"]);
        let beta = f.join("beta");
        repo(&beta, &[]);
        write(&beta.join("u.txt"), "u\n");
        let card_id = "abcd1234-0000-0000-0000-000000000000";
        seed_card_session(&env, card_id).await;

        let (s, v) = get(&env, "trees", "").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["root_is_repo"], false);
        assert_eq!(v["truncated"], false);
        let repos = v["repos"].as_array().unwrap();
        assert_eq!(repos.len(), 2, "{v}");
        assert_eq!(
            (&repos[0]["path"], &repos[0]["outside_count"]),
            (&Value::from("alpha"), &Value::from(1))
        );
        assert_eq!(
            (&repos[1]["path"], &repos[1]["outside_count"]),
            (&Value::from("beta"), &Value::from(0))
        );
        assert!(!v.to_string().contains("wt-out"), "outside path leaked");

        let head = git_ok(&alpha, &["rev-parse", "HEAD"]);
        let ct: i64 = git_ok(&alpha, &["log", "-1", "--format=%ct"])
            .parse()
            .unwrap();
        let main = worktree(&v, "alpha");
        assert_eq!(main["main"], true);
        assert_eq!(main["branch"], "main");
        assert_eq!(main["head"], head.as_str());
        assert_eq!(main["state"], "ok");
        assert_eq!(main["changes"], 0);
        assert_eq!(main["last_commit_ms"], ct * 1000);
        assert_eq!(main["card_id"], Value::Null);

        let card = worktree(&v, card_tree);
        assert_eq!(card["main"], false);
        assert_eq!(card["branch"], "card/abcd1234");
        assert_eq!(card["state"], "ok");
        assert_eq!(card["card_id"], card_id);
        assert_eq!(card["card_title"], "A card");
        assert_eq!(card["session_id"], "s-card");
        assert_eq!(card["session_name"], "Card worker");

        let inside = worktree(&v, "wt-in");
        assert_eq!(
            (&inside["branch"], &inside["state"], &inside["main"]),
            (
                &Value::from("feature"),
                &Value::from("ok"),
                &Value::from(false)
            )
        );
        assert_eq!(inside["head"], head.as_str());

        let det = worktree(&v, "wt-det");
        assert_eq!(det["branch"], Value::Null, "detached HEAD has no branch");
        assert_eq!(det["head"], head.as_str());
        assert_eq!(det["state"], "ok");

        let gone = worktree(&v, "wt-gone");
        assert_eq!(gone["state"], "missing");
        assert_eq!(gone["head"], Value::Null);
        assert_eq!(gone["changes"], Value::Null);
        assert_eq!(gone["last_commit_ms"], Value::Null);

        let unborn = worktree(&v, "beta");
        assert_eq!(unborn["state"], "unborn");
        assert_eq!(unborn["branch"], "main");
        assert_eq!(unborn["head"], Value::Null);
        assert_eq!(unborn["last_commit_ms"], Value::Null);
        assert_eq!(unborn["changes"], 1);
    }

    #[tokio::test]
    async fn folder_files_git_status_kinds_in_list_and_changes() {
        let env = Env::new().await;
        let f = env.folder.clone();
        repo(
            &f,
            &[
                ("mod.txt", "m\n"),
                ("ren.txt", "r\n"),
                ("a b\"c.txt", "q\n"),
                ("sub/keep.txt", "k\n"),
                ("sub/del.txt", "d\n"),
            ],
        );
        write(&f.join("mod.txt"), "m2\n");
        write(&f.join("new.txt"), "n\n");
        git_ok(&f, &["add", "new.txt"]);
        write(&f.join("unt.txt"), "u\n");
        write(&f.join("newdir/x.txt"), "x\n");
        git_ok(&f, &["mv", "ren.txt", "renamed.txt"]);
        git_ok(&f, &["rm", "-q", "sub/del.txt"]);
        write(&f.join("a b\"c.txt"), "q2\n");

        let (s, v) = get(&env, "list", "tree=&path=").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v.get("git_note"), None, "{v}");
        let m = marks(&v);
        assert_eq!(m["mod.txt"], "modified");
        assert_eq!(m["new.txt"], "added");
        assert_eq!(m["unt.txt"], "untracked");
        assert_eq!(m["newdir"], "changed");
        assert_eq!(m["renamed.txt"], "renamed");
        assert_eq!(m["sub"], "changed");
        assert_eq!(m["a b\"c.txt"], "modified");
        assert!(!m.contains_key("ren.txt"));

        let (s, v) = get(&env, "list", "tree=&path=sub").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let m = marks(&v);
        assert_eq!(m["keep.txt"], Value::Null);
        assert!(!m.contains_key("del.txt"), "deleted files never listed");

        let (s, v) = get(&env, "changes", "tree=").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["available"], true);
        assert_eq!(v["truncated"], false);
        assert_eq!(
            files(&v),
            vec![
                file("a b\"c.txt", "modified", None),
                file("mod.txt", "modified", None),
                file("new.txt", "added", None),
                file("newdir/x.txt", "untracked", None),
                file("renamed.txt", "renamed", Some("ren.txt")),
                file("sub/del.txt", "deleted", None),
                file("unt.txt", "untracked", None),
            ]
        );
    }

    #[tokio::test]
    async fn folder_files_git_conflicted_in_list_and_changes() {
        let env = Env::new().await;
        let f = env.folder.clone();
        repo(&f, &[("c.txt", "base\n")]);
        git_ok(&f, &["checkout", "-q", "-b", "other"]);
        write(&f.join("c.txt"), "theirs\n");
        git_ok(&f, &["commit", "-qam", "theirs"]);
        git_ok(&f, &["checkout", "-q", "main"]);
        write(&f.join("c.txt"), "ours\n");
        git_ok(&f, &["commit", "-qam", "ours"]);
        let merge = git_raw(&f, &["merge", "-q", "other"]);
        assert!(!merge.status.success(), "the merge conflicts");

        let (_, v) = get(&env, "list", "tree=").await;
        assert_eq!(marks(&v)["c.txt"], "conflicted", "{v}");
        let (_, v) = get(&env, "changes", "tree=").await;
        assert_eq!(files(&v), vec![file("c.txt", "conflicted", None)]);
    }

    #[tokio::test]
    async fn folder_files_git_changes_against_base_reads_head_now() {
        let env = Env::new().await;
        let f = env.folder.clone();
        repo(
            &f,
            &[
                ("a.txt", "a\n"),
                ("b.txt", "b\n"),
                ("c.txt", "c\n"),
                ("r.txt", "rename me\n"),
            ],
        );
        git_ok(&f, &["worktree", "add", "-q", "wt", "-b", "feature"]);
        let w = f.join("wt");
        git_ok(&w, &["mv", "r.txt", "r2.txt"]);
        git_ok(&w, &["commit", "-qm", "rename"]);
        write(&w.join("a.txt"), "a2\n");
        git_ok(&w, &["rm", "-q", "b.txt"]);
        write(&w.join("new.txt"), "n\n");

        let (s, v) = get(&env, "changes", "tree=wt&base=").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["available"], true, "{v}");
        assert_eq!(
            files(&v),
            vec![
                file("a.txt", "modified", None),
                file("b.txt", "deleted", None),
                file("new.txt", "added", None),
                file("r2.txt", "renamed", Some("r.txt")),
            ]
        );

        // Move the base branch without touching its worktree.
        let feature = git_ok(&w, &["rev-parse", "HEAD"]);
        git_ok(&f, &["update-ref", "refs/heads/main", &feature]);
        let (_, v) = get(&env, "changes", "tree=wt&base=").await;
        assert_eq!(
            files(&v),
            vec![
                file("a.txt", "modified", None),
                file("b.txt", "deleted", None),
                file("new.txt", "added", None),
            ]
        );
    }

    #[tokio::test]
    async fn folder_files_git_changes_precedence() {
        let env = Env::new().await;
        let f = env.folder.clone();
        let alpha = f.join("alpha");
        repo(&alpha, &[("a.txt", "a\n")]);
        let gone = f.join("gone").to_string_lossy().into_owned();
        git_ok(&alpha, &["worktree", "add", "-q", &gone, "-b", "gone"]);
        std::fs::remove_dir_all(&gone).unwrap();
        repo(&f.join("beta"), &[]);

        for q in ["tree=alpha&base=nope", "tree=nope&base=alpha", "tree=nope"] {
            let (s, v) = get(&env, "changes", q).await;
            assert_eq!(
                (s, v["code"].as_str()),
                (StatusCode::NOT_FOUND, Some("invalid_tree")),
                "{q}"
            );
        }
        for q in ["tree=alpha&base=beta", "tree=gone&base=beta"] {
            let (s, _) = get(&env, "changes", q).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{q}");
        }
        for q in [
            "tree=alpha&base=gone",
            "tree=gone",
            "tree=beta&base=beta",
            "tree=beta",
        ] {
            let (s, v) = get(&env, "changes", q).await;
            assert_eq!(s, StatusCode::OK, "{q}");
            assert_eq!(v["available"], false, "{q}: {v}");
            assert!(v["reason"].as_str().is_some_and(|r| !r.is_empty()), "{q}");
        }
        let (s, v) = get(&env, "changes", "tree=alpha&base=alpha").await;
        assert_eq!((s, &v["available"]), (StatusCode::OK, &Value::from(true)));
        assert_eq!(files(&v), vec![]);
    }

    #[tokio::test]
    async fn folder_files_git_plain_folder_has_no_git() {
        let env = Env::new().await;
        write(&env.folder.join("a.txt"), "a\n");
        let _seam = seam::set(seam::Seam::default());
        let (s, v) = get(&env, "trees", "").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["root_is_repo"], false);
        assert_eq!(v["repos"], Value::Array(vec![]));
        let (s, v) = get(&env, "list", "").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(marks(&v)["a.txt"], Value::Null);
        assert_eq!(v.get("git_note"), None);
        let (s, v) = get(&env, "changes", "tree=").await;
        assert_eq!((s, &v["available"]), (StatusCode::OK, &Value::from(false)));
        assert!(seam::runs().is_empty(), "{:?}", seam::runs());
    }

    #[tokio::test]
    async fn folder_files_git_subfolder_of_outer_repo_never_runs_git() {
        let env = Env::at("outer/sub").await;
        let outer = env.outside().join("outer");
        repo(&outer, &[("sub/a.txt", "a\n")]);
        write(&outer.join("sub/a.txt"), "changed\n");
        let _seam = seam::set(seam::Seam::default());
        let tree = env.tree("").await;
        assert!(matches!(
            crate::service::folder_files::git::status_for(&env.state, &env.id, &tree).await,
            crate::service::folder_files::GitStatusView::Unavailable { .. }
        ));
        let (s, v) = get(&env, "trees", "").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["repos"], Value::Array(vec![]), "{v}");
        assert_eq!(v["root_is_repo"], false);
        let (_, v) = get(&env, "list", "").await;
        assert_eq!(marks(&v)["a.txt"], Value::Null);
        let (_, v) = get(&env, "changes", "tree=").await;
        assert_eq!(v["available"], false);
        assert!(seam::runs().is_empty(), "git ran: {:?}", seam::runs());
    }

    #[tokio::test]
    async fn folder_files_git_slow_status_list_answers_within_budget() {
        let env = Env::new().await;
        repo(&env.folder, &[("a.txt", "a\n")]);
        let _seam = seam::set(seam::Seam {
            delay: Some(Duration::from_secs(4)),
            ..Default::default()
        });
        let started = Instant::now();
        let (s, v) = get(&env, "list", "").await;
        let took = started.elapsed();
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["git_note"], "Git status is still loading", "{v}");
        assert!(marks(&v).contains_key("a.txt"));
        assert!(
            took >= Duration::from_millis(2900) && took < Duration::from_millis(3900),
            "{took:?}"
        );
    }
}
