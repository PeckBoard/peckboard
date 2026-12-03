//! Assistant versions on one server, with private presets (no remote
//! source): the three-way update, backups, and delete with options.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};

use super::bundles::{self, InstallInput};
use super::format::{self, DepKind, DepSource, MemoryNote, PresetBody, PresetDependency};
use super::versions::{self, DeleteOptions, UpdateInput};
use super::{Actor, CreateSkill, Kind, UpdateSkill};
use crate::auth::middleware::tests::{seed_authenticated_user, test_state};
use crate::db::models::{NewFolder, NewSession, SkillRow, SkillVersionRow};
use crate::service::assistants::AssistantRef;
use crate::state::AppState;

fn admin() -> Actor {
    Actor {
        user_id: Some("u1".into()),
        is_admin: true,
    }
}

async fn server(dir: &Path) -> Arc<AppState> {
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
    state
}

async fn item(state: &AppState, kind: Kind, name: &str, body: String) -> String {
    super::create(
        &state.db,
        &admin(),
        kind,
        CreateSkill {
            name: name.into(),
            description: format!("The {name}"),
            body,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
    .unwrap()
}

async fn new_version(state: &AppState, kind: Kind, id: &str, version: &str, body: String) {
    super::update(
        &state.db,
        &admin(),
        kind,
        id,
        UpdateSkill {
            body: Some(body),
            version: Some(version.into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

fn notes(texts: &[&str]) -> String {
    format::serialize_memory_notes(
        &texts
            .iter()
            .map(|t| MemoryNote::new("fact", t))
            .collect::<Vec<_>>(),
    )
}

fn preset(job: &str, memory_version: &str) -> String {
    format::serialize_preset_body(&PresetBody {
        title: "Home".into(),
        assistant_name: "Hestia".into(),
        color: "#f59e0b".into(),
        job: job.into(),
        requires: vec![
            PresetDependency {
                kind: DepKind::Memory,
                name: "home-memory".into(),
                version: memory_version.into(),
                source: DepSource::Local,
            }
            .line(),
        ],
    })
}

async fn assistant(state: &AppState, id: &str) -> AssistantRef {
    crate::service::assistants::resolve(&state.db, Some(id))
        .await
        .unwrap()
        .unwrap()
}

async fn contents(state: &AppState, a: &AssistantRef) -> Vec<String> {
    state
        .db
        .list_session_memories(a.session_id())
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_keeps_the_local_job_edit_adds_notes_and_can_be_restored() {
    let dir = tempfile::tempdir().unwrap();
    let state = server(dir.path()).await;
    let memory = item(
        &state,
        Kind::Memory,
        "home-memory",
        notes(&["Lamp is sofa."]),
    )
    .await;
    let preset_id = item(
        &state,
        Kind::Assistant,
        "home",
        preset("Run the house.", "1.0.0"),
    )
    .await;
    let installed = bundles::install(
        &state,
        &admin(),
        InstallInput {
            name: "home".into(),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap();
    let id = installed["assistant_id"].as_str().unwrap().to_string();
    let a = assistant(&state, &id).await;
    let status = versions::status(&state.db, dir.path(), a.assistant())
        .await
        .unwrap();
    assert!(!status.edited.unwrap().any());
    assert_eq!(status.update_available, None);

    // Edited here: the job, and a learned note.
    state
        .db
        .update_assistant(
            &id,
            crate::db::crud::assistants::AssistantPatch {
                job: Some("Run the house, quietly.".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    state
        .db
        .add_session_memory(a.session_id(), "Weekends start late.")
        .await
        .unwrap();
    // A newer preset: new job, one more note.
    new_version(
        &state,
        Kind::Memory,
        &memory,
        "1.1.0",
        notes(&["Lamp is sofa.", "Sunset first."]),
    )
    .await;
    new_version(
        &state,
        Kind::Assistant,
        &preset_id,
        "1.1.0",
        preset("Run the house and check sunset.", "1.1.0"),
    )
    .await;

    let a = assistant(&state, &id).await;
    let status = versions::status(&state.db, dir.path(), a.assistant())
        .await
        .unwrap();
    let edited = status.edited.unwrap();
    assert!(edited.job && edited.notes == 1, "{edited:?}");
    assert_eq!(status.update_available.as_deref(), Some("1.1.0"));
    let plan = versions::update_plan(&state.db, dir.path(), &a, None)
        .await
        .unwrap();
    assert_eq!(plan.job.default, "mine");
    assert!(plan.job.theirs_changed);
    let new_notes: Vec<&str> = plan.notes.iter().map(|n| n.text.as_str()).collect();
    assert_eq!(new_notes, ["Sunset first."]);

    let out = versions::apply(&state, &admin(), &a, &UpdateInput::default())
        .await
        .unwrap();
    assert_eq!(out["job"], "kept");
    assert_eq!(out["memory_added"], 1);
    let a = assistant(&state, &id).await;
    assert_eq!(a.assistant().job, "Run the house, quietly.");
    assert_eq!(a.assistant().origin_version.as_deref(), Some("1.1.0"));
    let have = contents(&state, &a).await;
    for note in ["Lamp is sofa.", "Weekends start late.", "Sunset first."] {
        assert!(have.contains(&note.to_string()), "{note}: {have:?}");
    }

    // Back to how it was: version and added note go, the learned note stays.
    let backup = out["backup_id"].as_str().unwrap().to_string();
    versions::restore(&state, &admin(), &a, &backup)
        .await
        .unwrap();
    let a = assistant(&state, &id).await;
    assert_eq!(a.assistant().origin_version.as_deref(), Some("1.0.0"));
    let have = contents(&state, &a).await;
    assert!(have.contains(&"Weekends start late.".to_string()));
    assert!(!have.contains(&"Sunset first.".to_string()), "{have:?}");

    // Taking theirs this time, then restoring, brings the old job back.
    let taken = versions::apply(
        &state,
        &admin(),
        &a,
        &UpdateInput {
            job: Some("theirs".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let a = assistant(&state, &id).await;
    assert_eq!(a.assistant().job, "Run the house and check sunset.");
    versions::restore(&state, &admin(), &a, taken["backup_id"].as_str().unwrap())
        .await
        .unwrap();
    let a = assistant(&state, &id).await;
    assert_eq!(a.assistant().job, "Run the house, quietly.");
}

async fn installed_skill(state: &AppState, name: &str) -> String {
    let id = format!("skill-{name}");
    state
        .db
        .insert_skill_with_version(
            SkillRow {
                id: id.clone(),
                scope: "public".into(),
                source_id: Some(super::sources::PUBLIC_SOURCE_ID.into()),
                name: name.into(),
                description: String::new(),
                tags: "[]".into(),
                version: "1.0.0".into(),
                created_by: None,
                created_at: "now".into(),
                updated_at: "now".into(),
                kind: Kind::Skill.as_str().into(),
                enabled: true,
            },
            SkillVersionRow {
                id: format!("v-{name}"),
                skill_id: id.clone(),
                version: "1.0.0".into(),
                body: "Do it.".into(),
                sha256: String::new(),
                created_at: "now".into(),
            },
        )
        .await
        .unwrap();
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_removes_only_unshared_skills_and_keeps_the_memory() {
    let dir = tempfile::tempdir().unwrap();
    let state = server(dir.path()).await;
    state.db.default_assistant().await.unwrap();
    let row = state
        .db
        .create_assistant(crate::db::crud::assistants::NewAssistant {
            name: "Home".into(),
            job: "Run the house.".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    {
        let lock = crate::routes::voice::lock_voice_sessions().await;
        crate::routes::voice::create_assistant_session(&lock, &state, &row, Some("u1"), None)
            .await
            .map_err(|e| crate::routes::voice::error_text(&e))
            .unwrap();
    }
    let a = assistant(&state, &row.id).await;
    let only = installed_skill(&state, "only-mine").await;
    let shared = installed_skill(&state, "shared").await;
    super::set_session_skills(
        &state.db,
        a.session_id(),
        vec![only.clone(), shared.clone()],
        Vec::new(),
    )
    .await
    .unwrap();
    state
        .db
        .create_session(NewSession {
            id: "other".into(),
            name: "other".into(),
            folder_id: "f".into(),
            created_at: "now".into(),
            last_activity: "now".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    super::set_session_skills(&state.db, "other", vec![shared.clone()], Vec::new())
        .await
        .unwrap();
    state
        .db
        .add_session_memory(a.session_id(), "The bins go out on Monday.")
        .await
        .unwrap();

    let plan = versions::delete_plan(&state.db, a.assistant())
        .await
        .unwrap();
    let removing: Vec<&str> = plan.skills_remove.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(removing, ["only-mine"]);
    assert_eq!(plan.skills_stay[0]["name"], "shared");
    assert_eq!(plan.notes, 1);

    let options = DeleteOptions {
        remove_skills: true,
        keep_memory: true,
        unpublish: false,
    };
    let mut leaving = versions::before_delete(&state.db, &admin(), a.assistant(), &options)
        .await
        .unwrap();
    // Nothing is created or yanked until the assistant is really gone.
    assert!(
        state.db.list_skills(Kind::Memory).await.unwrap().is_empty(),
        "the memory item was made before the delete"
    );
    let response =
        crate::routes::assistants::remove(State(state.clone()), AxumPath(row.id.clone())).await;
    assert!(response.status().is_success());
    let removed = versions::after_delete(&state.db, dir.path(), &admin(), &mut leaving).await;
    assert_eq!(removed, ["only-mine"]);
    assert!(
        state
            .db
            .get_skill(&only, Kind::Skill)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .db
            .get_skill(&shared, Kind::Skill)
            .await
            .unwrap()
            .is_some()
    );
    let kept = leaving.memory_item.unwrap();
    let memory = state.db.find_skill(None, &kept).await.unwrap().unwrap();
    assert_eq!(memory.kind, "memory");
    assert!(state.db.get_assistant(&row.id).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_keeps_a_memory_item_the_user_installed() {
    let dir = tempfile::tempdir().unwrap();
    let state = server(dir.path()).await;
    let memory = item(
        &state,
        Kind::Memory,
        "home-memory",
        notes(&["Lamp is sofa."]),
    )
    .await;
    let preset_id = item(
        &state,
        Kind::Assistant,
        "home",
        preset("Run the house.", "1.0.0"),
    )
    .await;
    let installed = bundles::install(
        &state,
        &admin(),
        InstallInput {
            name: "home".into(),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap();
    let id = installed["assistant_id"].as_str().unwrap().to_string();
    new_version(
        &state,
        Kind::Memory,
        &memory,
        "1.1.0",
        notes(&["Lamp is sofa.", "Sunset first."]),
    )
    .await;
    new_version(
        &state,
        Kind::Assistant,
        &preset_id,
        "1.1.0",
        preset("Run the house.", "1.1.0"),
    )
    .await;
    let a = assistant(&state, &id).await;
    let out = versions::apply(&state, &admin(), &a, &UpdateInput::default())
        .await
        .unwrap();
    // A memory item of its own, installed on top, with no category.
    state
        .db
        .add_installed_memories(
            a.session_id(),
            &[(String::new(), "Bins go out on Monday.".to_string())],
            "memory:street@1.0.0",
        )
        .await
        .unwrap();

    versions::restore(&state, &admin(), &a, out["backup_id"].as_str().unwrap())
        .await
        .unwrap();
    let have = contents(&state, &a).await;
    // What the preset's update brought goes; what the user installed stays.
    assert!(!have.contains(&"Sunset first.".to_string()), "{have:?}");
    assert!(
        have.contains(&"Bins go out on Monday.".to_string()),
        "{have:?}"
    );
    let kept = state
        .db
        .list_session_memories(a.session_id())
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.content == "Bins go out on Monday.")
        .unwrap();
    assert_eq!(kept.category, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preset_name_is_never_shared_between_assistants() {
    use crate::db::crud::assistant_versions::Publication;
    use crate::db::crud::assistants::NewAssistant;
    let db = crate::db::Db::in_memory().unwrap();
    let make = |name: &'static str| NewAssistant {
        name: name.into(),
        job: "Help.".into(),
        ..Default::default()
    };
    let first = db.create_assistant(make("Hanako")).await.unwrap();
    let second = db.create_assistant(make("Taro")).await.unwrap();

    // Names with no ASCII letter have no slug of their own: one each.
    let one = bundles::preset_slug(&db, &first, "ひらがな").await.unwrap();
    let two = bundles::preset_slug(&db, &second, "日本語").await.unwrap();
    assert!(one.starts_with("assistant-") && two.starts_with("assistant-"));
    assert_ne!(one, two);
    assert_eq!(
        one,
        bundles::preset_slug(&db, &first, "ひらがな").await.unwrap(),
        "stable per assistant"
    );

    // A slug nobody published under is the plain one; once `first`
    // published under it, `second` gets its own.
    assert_eq!(
        bundles::preset_slug(&db, &second, "Helper").await.unwrap(),
        "helper"
    );
    let published = |assistant: &str| Publication {
        assistant_id: assistant.into(),
        preset_name: "helper".into(),
        version: "1.0.0".into(),
        target_source_id: String::new(),
        published_at: "2026-12-01T10:00:00Z".into(),
        unpublished_at: None,
    };
    db.add_assistant_publication(published(&first.id))
        .await
        .unwrap();
    assert_eq!(
        bundles::preset_slug(&db, &first, "Helper").await.unwrap(),
        "helper"
    );
    let other = bundles::preset_slug(&db, &second, "Helper").await.unwrap();
    assert!(other.starts_with("helper-") && other != "helper", "{other}");

    // Unpublishing twice keeps the first time.
    db.mark_assistant_unpublished("helper", "1.0.0", "")
        .await
        .unwrap();
    let at = |db: &crate::db::Db| {
        let id = first.id.clone();
        let db = db.clone();
        async move {
            db.assistant_publications(&id).await.unwrap()[0]
                .unpublished_at
                .clone()
        }
    };
    let first_time = at(&db).await;
    assert!(first_time.is_some());
    // Give the first unpublish time a distinct fixture value so an accidental
    // restamp cannot look unchanged on a coarse system clock.
    const FIRST_UNPUBLISHED: &str = "2026-12-01T11:00:00Z";
    db.with_conn(|conn| {
        use diesel::RunQueryDsl;
        diesel::sql_query(
            "UPDATE assistant_publications SET unpublished_at = ? WHERE preset_name = 'helper'",
        )
        .bind::<diesel::sql_types::Text, _>(FIRST_UNPUBLISHED)
        .execute(conn)?;
        Ok(())
    })
    .await
    .unwrap();
    db.mark_assistant_unpublished("helper", "1.0.0", "")
        .await
        .unwrap();
    assert_eq!(at(&db).await.as_deref(), Some(FIRST_UNPUBLISHED));
}
