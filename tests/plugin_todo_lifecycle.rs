//! Integration test for the todo/task lifecycle without any plugin.
//!
//! The `todo` plugin hook is gone (A5b): todos come only from providers,
//! which emit a canonical [`ProviderEvent::Todo`] (Claude's `TodoWrite`, the
//! mock's `todo` scenario, antigravity's plan events). This drives that path
//! through the shared `emit_event` seam a provider uses and checks that a
//! work item moves `Pending -> In Progress -> Done`, that each step lands as
//! a `todo` event normalized like the Claude `TodoWrite` input, and that the
//! snapshot is mirrored into the `todos` table. Plain assistant text never
//! produces a todo on its own.
//!
//! The file keeps its old name because `inventory.md` lists it among the
//! generic tests every port keeps.

use std::sync::Arc;

use peckboard::db::Db;
use peckboard::db::models::{NewFolder, NewSession};
use peckboard::provider::agent::emit_event;
use peckboard::provider::stream::ProviderEvent;
use peckboard::todo::{TodoSnapshot, TodoStatus};
use peckboard::ws::broadcaster::Broadcaster;

async fn seed_session() -> (Db, Arc<Broadcaster>) {
    let db = Db::in_memory().unwrap();
    let broadcaster = Broadcaster::new();
    let ts = chrono::Utc::now().to_rfc3339();

    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "F".into(),
        path: "/tmp".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();

    db.create_session(NewSession {
        id: "s1".into(),
        name: "S".into(),
        folder_id: "f1".into(),
        model: None,
        effort: None,
        is_worker: false,
        project_id: None,
        card_id: None,
        conversation_id: None,
        created_at: ts.clone(),
        last_activity: ts,
        ..Default::default()
    })
    .await
    .unwrap();

    (db, broadcaster)
}

/// A provider's `TodoWrite`-shaped input for one work item at a given
/// provider-native status. Snapshots are replace-all, so a single-item
/// transition is the whole list with that item's status changed.
fn todo_write_input(status: &str) -> serde_json::Value {
    serde_json::json!({
        "todos": [
            { "content": "Ship the feature", "status": status, "activeForm": "Shipping the feature" }
        ]
    })
}

/// What a provider does with its native todo input: normalize it and emit
/// one `ProviderEvent::Todo` through the shared persistence path.
async fn emit_provider_todos(db: &Db, broadcaster: &Broadcaster, input: &serde_json::Value) {
    let snapshot = TodoSnapshot::from_todo_write_input(input).expect("input carries a todos array");
    emit_event(
        db,
        broadcaster,
        "s1",
        ProviderEvent::Todo {
            todos: snapshot.todos,
        },
    )
    .await;
}

#[tokio::test]
async fn provider_todos_drive_pending_in_progress_done_lifecycle() {
    let (db, broadcaster) = seed_session().await;

    // The provider reports the same item three times as it advances. Note
    // `completed` is a provider-native token that must normalize to `done`.
    for status in ["pending", "in_progress", "completed"] {
        emit_provider_todos(&db, &broadcaster, &todo_write_input(status)).await;
    }

    let events = db.events_tail("s1", 100).await.unwrap();
    let observed: Vec<String> = events
        .iter()
        .filter(|e| e.kind == "todo")
        .map(|e| {
            let data: serde_json::Value = serde_json::from_str(&e.data).unwrap();
            data["todos"][0]["status"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(
        observed,
        vec!["pending", "in_progress", "done"],
        "one `todo` event per snapshot: {:?}",
        events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
    );

    // The latest-wins read path (what the `/todos` route serves) sees Done.
    let latest = db
        .latest_event_of_kind("s1", "todo")
        .await
        .unwrap()
        .expect("a todo event exists");
    let snapshot: TodoSnapshot =
        serde_json::from_str(&latest.data).expect("latest todo event is a TodoSnapshot");
    assert_eq!(snapshot.todos.len(), 1);
    assert_eq!(snapshot.todos[0].status, TodoStatus::Done);
    assert_eq!(snapshot.todos[0].content, "Ship the feature");
    assert_eq!(
        snapshot.todos[0].active_form.as_deref(),
        Some("Shipping the feature"),
    );
}

/// `emit_event` mirrors a provider snapshot into the dedicated `todos`
/// table that the load-time read path serves (the `/todos` routes behind
/// the sticky TodoPanel and the project todo views).
#[tokio::test]
async fn provider_snapshots_are_mirrored_into_the_todos_table() {
    let (db, broadcaster) = seed_session().await;

    for status in ["pending", "in_progress"] {
        emit_provider_todos(&db, &broadcaster, &todo_write_input(status)).await;
    }

    // Replace-all semantics: the table holds the latest snapshot, not the
    // union of every snapshot seen.
    let todos = db.list_session_todos("s1").await.unwrap();
    assert_eq!(todos.len(), 1, "latest snapshot wins: {todos:?}");
    assert_eq!(todos[0].content, "Ship the feature");
    assert_eq!(todos[0].status, TodoStatus::InProgress);

    emit_provider_todos(&db, &broadcaster, &todo_write_input("completed")).await;
    let todos = db.list_session_todos("s1").await.unwrap();
    assert_eq!(todos[0].status, TodoStatus::Done);
}

/// Assistant text is only transcript: with no todo hook, nothing turns it
/// into a todo snapshot.
#[tokio::test]
async fn assistant_text_alone_produces_no_todos() {
    let (db, broadcaster) = seed_session().await;

    emit_event(
        &db,
        &broadcaster,
        "s1",
        ProviderEvent::Text {
            text: "Working on it. Next: ship the feature.".into(),
            parent_tool_use_id: None,
        },
    )
    .await;

    assert!(
        db.latest_event_of_kind("s1", "todo")
            .await
            .unwrap()
            .is_none()
    );
    assert!(db.list_session_todos("s1").await.unwrap().is_empty());
}
