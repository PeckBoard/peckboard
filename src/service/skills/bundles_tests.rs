//! Bundles end to end: the real public hub (run in-process), a team skill
//! source (a bare git repo) and three servers — the publisher, a member of
//! the team and one that is not. Inside the crate because installing needs
//! the app state; the hub is the same dev-dependency `tests/teams_hub.rs`
//! uses.

use std::path::Path;
use std::sync::Arc;

use peckboard_skills_hub::{Config, Hub, api};

use super::bundles::{self, InstallInput, MemoryChoice, PublishInput, Share, SkillChoice};
use super::{Actor, CreateSkill, Kind, SourceInput, sources};
use crate::auth::middleware::tests::{seed_authenticated_user, test_state};
use crate::db::models::{NewFolder, SkillSourceRow, TeamRow};
use crate::service::skills::format::MemoryNote;
use crate::state::AppState;

const TEAM: &str = "0123456789abcdef0123456789abcdef";

fn admin() -> Actor {
    Actor {
        user_id: Some("u1".into()),
        is_admin: true,
    }
}

async fn start_hub() -> (String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new("skills.test", dir.path().to_path_buf());
    cfg.new_key_pow_bits = 4;
    let hub = Hub::open(cfg).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, api::router(hub)).await.unwrap();
    });
    (format!("http://{addr}"), dir)
}

fn bare_repo(dir: &Path) -> String {
    let bare = dir.join("team.git");
    let out = std::process::Command::new("git")
        .args(["init", "--quiet", "--bare", "--initial-branch=main"])
        .arg(&bare)
        .output()
        .unwrap();
    assert!(out.status.success(), "git init failed");
    format!("file://{}", bare.display())
}

/// One server: the public source is the test hub, and (for `member`) it is
/// in [`TEAM`] with the shared repo linked to it.
async fn server(
    dir: &Path,
    hub_url: &str,
    repo: &str,
    member: bool,
) -> (Arc<AppState>, Option<String>) {
    let state = test_state(dir);
    crate::provider::test_double::register_mock_provider(&state.provider_registry).await;
    seed_authenticated_user(&state, "admin").await;
    state
        .db
        .create_folder(NewFolder {
            id: "f".into(),
            name: "f".into(),
            path: dir.to_string_lossy().into_owned(),
            created_at: "now".into(),
        })
        .await
        .unwrap();
    // The hub under test is the only public source.
    state
        .db
        .delete_skill_source(sources::PUBLIC_SOURCE_ID)
        .await
        .unwrap();
    state
        .db
        .insert_skill_source(SkillSourceRow {
            id: "hub".into(),
            kind: "public".into(),
            name: "Test hub".into(),
            url: format!("{hub_url}/index.json"),
            branch: "main".into(),
            secret_ref: None,
            last_sync_at: None,
            last_error: None,
            created_at: "now".into(),
            team_id: None,
        })
        .await
        .unwrap();
    if !member {
        return (state, None);
    }
    state
        .db
        .save_team(
            TeamRow {
                id: TEAM.into(),
                name: "Hardware Guild".into(),
                state: "member".into(),
                role: Some("member".into()),
                log_len: 0,
                log_head: String::new(),
                request_id: None,
                invite_id: None,
                invite_secret: None,
                last_error: None,
                created_at: "now".into(),
                updated_at: "now".into(),
            },
            None,
        )
        .await
        .unwrap();
    let source = super::create_source(
        &state.db,
        &admin(),
        SourceInput {
            kind: "team".into(),
            name: "Guild skills".into(),
            url: repo.into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    super::set_source_team(&state.db, &admin(), &source.id, Some(TEAM.into()))
        .await
        .unwrap();
    (state, Some(source.id))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_public_bundle_installs_its_team_memory_for_members_only() {
    let (hub_url, _hub_dir) = start_hub().await;
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = bare_repo(repo_dir.path());
    let dirs: Vec<tempfile::TempDir> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();

    // The publisher: an assistant "Home" with a private skill and memory.
    let (publisher, publisher_team) = server(dirs[0].path(), &hub_url, &repo, true).await;
    let skill = super::create(
        &publisher.db,
        &admin(),
        Kind::Skill,
        CreateSkill {
            name: "home-scenes".into(),
            description: "Scenes for the house".into(),
            body: "Say the scene name and set the lights.".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let home = publisher
        .db
        .create_assistant(crate::db::crud::assistants::NewAssistant {
            name: "Home".into(),
            job: "You look after the house.".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    {
        let lock = crate::routes::voice::lock_voice_sessions().await;
        crate::routes::voice::create_assistant_session(&lock, &publisher, &home, Some("u1"), None)
            .await
            .map_err(|e| crate::routes::voice::error_text(&e))
            .unwrap();
    }
    let home = crate::service::assistants::resolve(&publisher.db, Some(&home.id))
        .await
        .unwrap()
        .unwrap();
    super::set_session_skills(
        &publisher.db,
        home.session_id(),
        vec![skill.id.clone().unwrap()],
        Vec::new(),
    )
    .await
    .unwrap();

    let input = PublishInput {
        scope: Share::Public,
        team_id: None,
        summary: "Looks after the house".into(),
        skills: vec![SkillChoice {
            id: skill.id.clone().unwrap(),
            scope: Share::Public,
            team_id: None,
        }],
        changes: Vec::new(),
        memory: Some(MemoryChoice {
            scope: Share::Team,
            team_id: Some(TEAM.into()),
            notes: vec![
                MemoryNote::new("fact", "The living room has three lamps."),
                MemoryNote::new("convention", "Ask before turning anything off at night."),
            ],
        }),
    };
    let data_dir = publisher.config.data_dir.clone();
    let out = bundles::publish(&publisher.db, &data_dir, &admin(), &home, &input)
        .await
        .map_err(|e| e.error.to_string())
        .unwrap();
    assert_eq!(out["preset"]["name"], "home");
    // Skills, then memory, then the preset.
    let order: Vec<&str> = out["published"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["kind"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["skill", "memory", "assistant"]);

    // The hub holds the preset with its parts pinned, and none of the memory.
    let doc = reqwest::get(format!("{hub_url}/assistants/home/1.0.0/ASSISTANT.md"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(doc.contains("skill home-scenes 1.0.0 hub"), "{doc}");
    assert!(
        doc.contains(&format!("memory home-memory 1.0.0 team:{TEAM}")),
        "{doc}"
    );
    assert!(!doc.contains("three lamps"));
    let skills = reqwest::get(format!("{hub_url}/index.json"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(skills.contains("home-scenes"));
    assert!(!skills.contains("home-memory"));
    assert!(!skills.to_string().contains("three lamps"));

    // Publishing the same thing again changes nothing and fails nowhere.
    let again = bundles::publish(&publisher.db, &data_dir, &admin(), &home, &input)
        .await
        .map_err(|e| e.error.to_string())
        .unwrap();
    assert_eq!(again["preset"]["version"], "1.0.0");

    let install = InstallInput {
        source_id: Some("hub".into()),
        name: "home".into(),
        ..Default::default()
    };

    // A member gets everything.
    let (member, member_team) = server(dirs[1].path(), &hub_url, &repo, true).await;
    let plan = bundles::plan(
        &member.db,
        &member.config.data_dir,
        Some("hub"),
        "home",
        None,
    )
    .await
    .unwrap();
    let statuses: Vec<(&str, &str)> = plan
        .parts
        .iter()
        .map(|p| (p.name.as_str(), p.status))
        .collect();
    assert_eq!(statuses, [("home-scenes", "new"), ("home-memory", "new")]);
    let got = bundles::install(&member, &admin(), install.clone(), false)
        .await
        .unwrap();
    assert_eq!(got["assistant_name"], "Home");
    assert_eq!(got["installed"], serde_json::json!(["home-scenes"]));
    assert_eq!(got["memory_added"], 2);
    let added = member
        .db
        .get_assistant(got["assistant_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(added.job, "You look after the house.");
    assert_eq!(added.origin_source_id.as_deref(), Some("hub"));
    assert_eq!(added.origin_slug.as_deref(), Some("home"));
    assert_eq!(added.origin_version.as_deref(), Some("1.0.0"));
    let session = added.session_id.unwrap();
    let notes = member.db.list_session_memories(&session).await.unwrap();
    assert_eq!(notes.len(), 2);
    assert!(
        notes
            .iter()
            .all(|n| n.origin.as_deref() == Some("memory:home-memory@1.0.0"))
    );
    assert_eq!(
        member.db.list_session_skills(&session).await.unwrap().len(),
        1
    );

    // A version that is no longer listed is an error, never the newest one
    // in its place; and nothing is added for it.
    let before = member.db.list_assistants().await.unwrap().len();
    let stale = bundles::install(
        &member,
        &admin(),
        InstallInput {
            source_id: Some("hub".into()),
            name: "home".into(),
            version: Some("9.9.9".into()),
            assistant_name: Some("Stale".into()),
            ..Default::default()
        },
        false,
    )
    .await;
    assert!(stale.is_err(), "an unlisted version installed something");
    assert_eq!(member.db.list_assistants().await.unwrap().len(), before);

    // Not a member: the assistant and the public skill, no memory.
    let (outsider, _) = server(dirs[2].path(), &hub_url, &repo, false).await;
    let plan = bundles::plan(
        &outsider.db,
        &outsider.config.data_dir,
        Some("hub"),
        "home",
        None,
    )
    .await
    .unwrap();
    assert_eq!(plan.parts[1].status, "not_included");
    assert!(plan.parts[1].notes.is_none());
    let got = bundles::install(&outsider, &admin(), install, false)
        .await
        .unwrap();
    assert_eq!(got["installed"], serde_json::json!(["home-scenes"]));
    assert_eq!(got["memory_added"], 0);
    assert_eq!(got["skipped"][0]["name"], "home-memory");

    // Memory for everyone goes to the hub, never with a phone number in it.
    let for_everyone = |note: &str| PublishInput {
        scope: Share::Public,
        team_id: None,
        summary: "Looks after the house".into(),
        skills: vec![SkillChoice {
            id: skill.id.clone().unwrap(),
            scope: Share::Public,
            team_id: None,
        }],
        changes: Vec::new(),
        memory: Some(MemoryChoice {
            scope: Share::Public,
            team_id: None,
            notes: vec![MemoryNote::new("fact", note)],
        }),
    };
    let refused = bundles::check(
        &publisher.db,
        &data_dir,
        &home,
        &for_everyone("Call the electrician on +49 151 2345 6789."),
    )
    .await
    .unwrap();
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["problems"][0]["findings"][0]["kind"], "phone");
    let out = bundles::publish(
        &publisher.db,
        &data_dir,
        &admin(),
        &home,
        &for_everyone("The kitchen has one lamp."),
    )
    .await
    .map_err(|e| e.error.to_string())
    .unwrap();
    assert_eq!(out["preset"]["version"], "1.0.1");
    let plan = bundles::plan(
        &outsider.db,
        &outsider.config.data_dir,
        Some("hub"),
        "home",
        None,
    )
    .await
    .unwrap();
    assert_eq!(plan.parts[1].status, "new");
    assert_eq!(plan.parts[1].notes.as_ref().map(Vec::len), Some(1));

    // A preset naming this server's own parts (`local`) that reaches a team
    // source anyway (sharing a private preset does not check its parts):
    // an installer never gets its own skill or memory attached through it.
    let private = PublishInput {
        scope: Share::Private,
        team_id: None,
        summary: "Looks after the house".into(),
        skills: vec![SkillChoice {
            id: skill.id.clone().unwrap(),
            scope: Share::Private,
            team_id: None,
        }],
        changes: Vec::new(),
        memory: None,
    };
    let out = bundles::publish(&publisher.db, &data_dir, &admin(), &home, &private)
        .await
        .map_err(|e| e.error.to_string())
        .unwrap();
    let version = out["preset"]["version"].as_str().unwrap().to_string();
    super::publish(
        &publisher.db,
        &data_dir,
        &admin(),
        Kind::Assistant,
        out["preset"]["id"].as_str().unwrap(),
        publisher_team.as_deref().unwrap(),
    )
    .await
    .unwrap();
    let plan = bundles::plan(
        &member.db,
        &member.config.data_dir,
        member_team.as_deref(),
        "home",
        Some(&version),
    )
    .await
    .unwrap();
    assert_eq!(plan.version, version);
    assert_eq!(plan.parts[0].name, "home-scenes");
    assert_eq!(plan.parts[0].status, "missing");
    assert!(plan.parts[0].text.is_none());
}
