#[cfg(test)]
mod tests {
    use crate::db::Db;
    use crate::db::models::*;

    fn now() -> String {
        chrono::Utc::now().to_rfc3339()
    }

    fn test_db() -> Db {
        Db::in_memory().expect("failed to create test db")
    }

    // ── Folders ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_folder_crud() {
        let db = test_db();
        let ts = now();

        let folder = db
            .create_folder(NewFolder {
                id: "f1".into(),
                name: "Test Folder".into(),
                path: "/tmp/test".into(),
                created_at: ts.clone(),
            })
            .await
            .unwrap();

        assert_eq!(folder.name, "Test Folder");
        assert_eq!(folder.path, "/tmp/test");

        let found = db.get_folder("f1").await.unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "Test Folder");

        let all = db.list_folders().await.unwrap();
        assert_eq!(all.len(), 1);

        assert!(db.delete_folder("f1").await.unwrap());
        assert!(db.get_folder("f1").await.unwrap().is_none());
    }

    // ── Sessions ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_session_crud() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();

        let session = db
            .create_session(NewSession {
                id: "s1".into(),
                name: "Session 1".into(),
                folder_id: "f1".into(),
                model: Some("opus".into()),
                effort: None,
                is_worker: false,
                project_id: None,
                card_id: None,
                conversation_id: None,
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(session.name, "Session 1");
        assert_eq!(session.model, Some("opus".into()));

        let updated = db
            .update_session(
                "s1",
                UpdateSession {
                    name: Some("Renamed".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.unwrap().name, "Renamed");

        let by_folder = db.list_sessions_by_folder("f1").await.unwrap();
        assert_eq!(by_folder.len(), 1);

        assert!(db.delete_session("s1").await.unwrap());
    }

    #[tokio::test]
    async fn test_expert_sessions() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();

        db.create_project(NewProject {
            id: "p1".into(),
            name: "Project".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        // A plain session — must never show up in expert lists.
        db.create_session(NewSession {
            id: "plain".into(),
            name: "Chat".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        // A project-scoped knowledge expert.
        let expert = db
            .create_session(NewSession {
                id: "exp-p1".into(),
                name: "Auth expert".into(),
                folder_id: "f1".into(),
                project_id: Some("p1".into()),
                is_expert: true,
                expert_kind: Some("knowledge".into()),
                knowledge_summary: Some("Knows the auth layer".into()),
                knowledge_area: Some("authentication".into()),
                scope_path: Some("src/auth".into()),
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();

        // All new fields round-trip.
        assert!(expert.is_expert);
        assert_eq!(expert.expert_kind.as_deref(), Some("knowledge"));
        assert_eq!(
            expert.knowledge_summary.as_deref(),
            Some("Knows the auth layer")
        );
        assert_eq!(expert.knowledge_area.as_deref(), Some("authentication"));
        assert_eq!(expert.scope_path.as_deref(), Some("src/auth"));
        assert!(!expert.is_permanent);

        // A global (project_id NULL) permanent question-expert.
        db.create_session(NewSession {
            id: "exp-global".into(),
            name: "Question expert".into(),
            folder_id: "f1".into(),
            project_id: None,
            is_expert: true,
            expert_kind: Some("question".into()),
            is_permanent: true,
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        // Plain list excludes both experts.
        let plain = db.list_plain_sessions().await.unwrap();
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].id, "plain");
        let plain_by_folder = db.list_plain_sessions_by_folder("f1").await.unwrap();
        assert_eq!(plain_by_folder.len(), 1);
        assert_eq!(plain_by_folder[0].id, "plain");
    }

    // ── Projects ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_project_crud() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();

        let project = db
            .create_project(NewProject {
                id: "p1".into(),
                name: "My Project".into(),
                context: "context".into(),
                folder_id: "f1".into(),
                worker_count: 2,
                status: "active".into(),
                workflow: "task".into(),
                model: None,
                effort: None,
                parallel_instructions: false,
                auto_notify_changes: true,
                worker_communication: false,
                created_at: ts.clone(),
                last_accessed_at: ts.clone(),
                budget_usd_cents: None,
                budget_period: None,
                worktree_isolation: false,
            })
            .await
            .unwrap();

        assert_eq!(project.name, "My Project");
        assert_eq!(project.worker_count, 2);

        let updated = db
            .update_project(
                "p1",
                UpdateProject {
                    status: Some("archived".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.unwrap().status, "archived");

        let by_folder = db.list_projects_by_folder("f1").await.unwrap();
        assert_eq!(by_folder.len(), 1);

        assert!(db.delete_project("p1").await.unwrap());
    }

    // ── Cards ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_card_crud() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();

        db.create_project(NewProject {
            id: "p1".into(),
            name: "Project".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        let card = db
            .create_card(NewCard {
                id: "c1".into(),
                project_id: "p1".into(),
                title: "Fix bug".into(),
                description: "It's broken".into(),
                step: "backlog".into(),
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

        assert_eq!(card.title, "Fix bug");
        assert_eq!(card.step, "backlog");

        let updated = db
            .update_card(
                "c1",
                UpdateCard {
                    step: Some("in_progress".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.unwrap().step, "in_progress");

        let by_project = db.list_cards_by_project("p1").await.unwrap();
        assert_eq!(by_project.len(), 1);

        assert!(db.delete_card("c1").await.unwrap());
    }

    /// The worker-claim must be atomic: only one of two competing claims
    /// can land, and a claim on an already-assigned card must fail. This
    /// is the guard that prevents the orchestrator's concurrent spawn
    /// paths from assigning two workers to one card.
    #[tokio::test]
    async fn test_claim_card_for_worker_is_exclusive() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "Project".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
        for wid in ["w1", "w2", "w3"] {
            db.create_session(NewSession {
                id: wid.into(),
                name: format!("worker {wid}"),
                folder_id: "f1".into(),
                is_worker: true,
                project_id: Some("p1".into()),
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        }

        db.create_card(NewCard {
            id: "c1".into(),
            project_id: "p1".into(),
            title: "Race me".into(),
            description: "".into(),
            step: "backlog".into(),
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

        // First claim wins and applies the step advance.
        let first = db
            .claim_card_for_worker("c1", "w1", None, Some("in_progress".into()), &ts)
            .await
            .unwrap();
        assert!(first);
        let card = db.get_card("c1").await.unwrap().unwrap();
        assert_eq!(card.worker_session_id.as_deref(), Some("w1"));
        assert_eq!(card.last_worker_session_id.as_deref(), Some("w1"));
        assert_eq!(card.step, "in_progress");

        // Second claim loses and changes nothing.
        let second = db
            .claim_card_for_worker("c1", "w2", None, Some("research".into()), &ts)
            .await
            .unwrap();
        assert!(!second);
        let card = db.get_card("c1").await.unwrap().unwrap();
        assert_eq!(card.worker_session_id.as_deref(), Some("w1"));
        assert_eq!(card.step, "in_progress");

        // After release (worker done / spawn rollback), the card is
        // claimable again.
        db.update_card(
            "c1",
            UpdateCard {
                worker_session_id: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        // A claim decided from a stale snapshot (the card has left the step
        // the caller saw) loses and must not move the card back.
        let stale = db
            .claim_card_for_worker("c1", "w3", Some("research"), Some("research".into()), &ts)
            .await
            .unwrap();
        assert!(!stale);
        let card = db.get_card("c1").await.unwrap().unwrap();
        assert_eq!(card.step, "in_progress");
        assert_eq!(card.worker_session_id, None);
        let reclaimed = db
            .claim_card_for_worker("c1", "w3", Some("in_progress"), None, &ts)
            .await
            .unwrap();
        assert!(reclaimed);
    }

    // ── Card dependencies ────────────────────────────────────────────

    #[tokio::test]
    async fn test_card_dependencies() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "Project".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        let mk = |id: &str| NewCard {
            id: id.into(),
            project_id: "p1".into(),
            title: id.into(),
            description: "".into(),
            step: "backlog".into(),
            priority: 1,
            workflow: "task".into(),
            model: None,
            effort: None,
            blocked: false,
            block_reason: None,
            created_at: ts.clone(),
            updated_at: ts.clone(),
            system_prompt_name: None,
        };
        db.create_card(mk("a")).await.unwrap();
        db.create_card(mk("b")).await.unwrap();
        db.create_card(mk("c")).await.unwrap();

        // c depends on a and b; self-edge is dropped.
        db.set_card_dependencies("c", vec!["a".into(), "b".into(), "c".into()])
            .await
            .unwrap();
        let mut deps = db.list_card_dependencies("c").await.unwrap();
        deps.sort();
        assert_eq!(deps, vec!["a".to_string(), "b".to_string()]);

        // Replacing the set removes the old edges.
        db.set_card_dependencies("c", vec!["a".into()])
            .await
            .unwrap();
        assert_eq!(db.list_card_dependencies("c").await.unwrap(), vec!["a"]);

        // Project-wide edge listing.
        let edges = db.list_dependencies_by_project("p1").await.unwrap();
        assert_eq!(edges, vec![("c".to_string(), "a".to_string())]);

        // Deleting a prerequisite cascades its edges away (FK ON DELETE
        // CASCADE), so the dependent is no longer stranded.
        assert!(db.delete_card("a").await.unwrap());
        assert!(db.list_card_dependencies("c").await.unwrap().is_empty());
        assert!(
            db.list_dependencies_by_project("p1")
                .await
                .unwrap()
                .is_empty()
        );
    }

    // ── Events ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_event_crud() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();

        db.create_session(NewSession {
            id: "s1".into(),
            name: "Session".into(),
            folder_id: "f1".into(),
            model: None,
            effort: None,
            is_worker: false,
            project_id: None,
            card_id: None,
            conversation_id: None,
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        db.create_event(NewEvent {
            id: "e1".into(),
            session_id: "s1".into(),
            seq: 1,
            ts: 1000,
            kind: "message".into(),
            data: r#"{"text":"hello"}"#.into(),
        })
        .await
        .unwrap();

        db.create_event(NewEvent {
            id: "e2".into(),
            session_id: "s1".into(),
            seq: 2,
            ts: 2000,
            kind: "tool_use".into(),
            data: "{}".into(),
        })
        .await
        .unwrap();

        let all = db.list_events_by_session("s1", None).await.unwrap();
        assert_eq!(all.len(), 2);

        let after = db.list_events_by_session("s1", Some(1)).await.unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].seq, 2);

        let deleted = db.delete_events_by_session("s1").await.unwrap();
        assert_eq!(deleted, 2);
    }

    // ── Users ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_user_crud() {
        let db = test_db();
        let ts = now();

        let user = db
            .create_user(NewUser {
                id: "u1".into(),
                username: "admin".into(),
                email: Some("admin@test.com".into()),
                password_hash: "hash123".into(),
                role: "admin".into(),
                created_at: ts.clone(),
                updated_at: ts.clone(),
            })
            .await
            .unwrap();

        assert_eq!(user.username, "admin");

        let by_name = db.get_user_by_username("admin").await.unwrap();
        assert!(by_name.is_some());

        let updated = db
            .update_user(
                "u1",
                UpdateUser {
                    email: Some(Some("new@test.com".into())),
                    updated_at: Some(now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.unwrap().email, Some("new@test.com".into()));

        let count = db.count_users().await.unwrap();
        assert_eq!(count, 1);

        let all = db.list_users().await.unwrap();
        assert_eq!(all.len(), 1);

        db.create_auth_session(NewAuthSession {
            id: "as1".into(),
            user_id: "u1".into(),
            token_hash: "th1".into(),
            created_at: 0,
            expires_at: i64::MAX,
            user_agent: None,
            ip_address: None,
        })
        .await
        .unwrap();
        db.upsert_user_tab("u1", "report", "r1").await.unwrap();

        assert!(db.delete_user("u1").await.unwrap());
        assert_eq!(db.count_users().await.unwrap(), 0);
        assert!(db.get_auth_session("as1").await.unwrap().is_none());
        assert!(db.list_user_tabs("u1").await.unwrap().is_empty());
    }

    // ── Env Vars ─────────────────────────────────────────────────────

    fn plain_env_var(id: &str, name: &str, value: &str, folder_id: Option<&str>) -> NewEnvVar {
        NewEnvVar {
            id: id.into(),
            name: name.into(),
            value: Some(value.into()),
            ciphertext: None,
            nonce: None,
            kdf_salt: None,
            encrypted: false,
            encrypted_by: None,
            folder_id: folder_id.map(Into::into),
            created_at: now(),
            updated_at: now(),
        }
    }

    async fn make_folder(db: &Db, id: &str) {
        db.create_folder(NewFolder {
            id: id.into(),
            name: format!("Folder {id}"),
            path: format!("/tmp/{id}"),
            created_at: now(),
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_env_var_crud() {
        let db = test_db();
        let ts = now();

        // Insert a plaintext var.
        let plain = db
            .upsert_env_var(NewEnvVar {
                id: "e1".into(),
                name: "API_HOST".into(),
                value: Some("example.com".into()),
                ciphertext: None,
                nonce: None,
                kdf_salt: None,
                encrypted: false,
                encrypted_by: None,
                folder_id: None,
                created_at: ts.clone(),
                updated_at: ts.clone(),
            })
            .await
            .unwrap();
        assert_eq!(plain.value.as_deref(), Some("example.com"));
        assert!(!plain.encrypted);

        // Upsert by name flips it to encrypted in place (same id/created_at).
        let enc = db
            .upsert_env_var(NewEnvVar {
                id: "ignored".into(),
                name: "API_HOST".into(),
                value: None,
                ciphertext: Some("ct".into()),
                nonce: Some("nn".into()),
                kdf_salt: Some("ss".into()),
                encrypted: true,
                encrypted_by: Some("u1".into()),
                folder_id: None,
                created_at: now(),
                updated_at: now(),
            })
            .await
            .unwrap();
        assert_eq!(enc.id, "e1");
        assert_eq!(enc.created_at, ts);
        assert!(enc.encrypted);
        assert!(enc.value.is_none());
        assert_eq!(enc.encrypted_by.as_deref(), Some("u1"));

        // A second, distinct var.
        db.upsert_env_var(NewEnvVar {
            id: "e2".into(),
            name: "TOKEN".into(),
            value: None,
            ciphertext: Some("ct2".into()),
            nonce: Some("nn2".into()),
            kdf_salt: Some("ss2".into()),
            encrypted: true,
            encrypted_by: Some("u1".into()),
            folder_id: None,
            created_at: now(),
            updated_at: now(),
        })
        .await
        .unwrap();

        let all = db.list_env_vars().await.unwrap();
        assert_eq!(all.len(), 2);
        // Ordered by name: API_HOST, TOKEN.
        assert_eq!(all[0].name, "API_HOST");
        assert_eq!(all[1].name, "TOKEN");

        assert!(db.get_env_var("TOKEN", None).await.unwrap().is_some());
        assert!(db.get_env_var("MISSING", None).await.unwrap().is_none());

        let mine = db.list_env_vars_encrypted_by("u1").await.unwrap();
        assert_eq!(mine.len(), 2);
        assert!(
            db.list_env_vars_encrypted_by("u2")
                .await
                .unwrap()
                .is_empty()
        );

        // Rotate ciphertext by id.
        assert!(
            db.update_env_var_ciphertext("e2", "ct2b", "nn2b", "ss2b")
                .await
                .unwrap()
        );
        let rotated = db.get_env_var("TOKEN", None).await.unwrap().unwrap();
        assert_eq!(rotated.ciphertext.as_deref(), Some("ct2b"));
        assert_eq!(rotated.nonce.as_deref(), Some("nn2b"));
        assert!(
            !db.update_env_var_ciphertext("missing", "x", "y", "z")
                .await
                .unwrap()
        );

        // Delete is by id (name alone is only unique per scope).
        assert!(db.delete_env_var("e1").await.unwrap());
        assert!(!db.delete_env_var("e1").await.unwrap());
        assert_eq!(db.list_env_vars().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_env_var_folder_scope() {
        let db = test_db();
        make_folder(&db, "f1").await;

        // Same name in global and folder scope are distinct rows.
        db.upsert_env_var(plain_env_var("g1", "API_HOST", "global.example", None))
            .await
            .unwrap();
        let scoped = db
            .upsert_env_var(plain_env_var(
                "s1",
                "API_HOST",
                "folder.example",
                Some("f1"),
            ))
            .await
            .unwrap();
        assert_eq!(scoped.folder_id.as_deref(), Some("f1"));
        assert_eq!(db.list_env_vars().await.unwrap().len(), 2);

        // Upsert within the folder scope updates in place.
        let again = db
            .upsert_env_var(plain_env_var(
                "other",
                "API_HOST",
                "folder2.example",
                Some("f1"),
            ))
            .await
            .unwrap();
        assert_eq!(again.id, "s1");
        assert_eq!(again.value.as_deref(), Some("folder2.example"));
        assert_eq!(db.list_env_vars().await.unwrap().len(), 2);

        // Scope-aware lookup.
        let global = db.get_env_var("API_HOST", None).await.unwrap().unwrap();
        assert_eq!(global.value.as_deref(), Some("global.example"));
        let folder = db
            .get_env_var("API_HOST", Some("f1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(folder.value.as_deref(), Some("folder2.example"));

        // Folder cleanup drops scoped rows only.
        assert_eq!(db.delete_env_vars_for_folder("f1").await.unwrap(), 1);
        let left = db.list_env_vars().await.unwrap();
        assert_eq!(left.len(), 1);
        assert!(left[0].folder_id.is_none());
    }

    // ── SSH Keys ──────────────────────────────────────

    fn new_ssh_key(id: &str, name: &str) -> NewSshKey {
        NewSshKey {
            id: id.into(),
            name: name.into(),
            key_type: "ed25519".into(),
            public_key: "ssh-ed25519 AAAA...test".into(),
            fingerprint: "SHA256:abc123".into(),
            private_key_ciphertext: "ct".into(),
            private_key_nonce: "nonce".into(),
            passphrase_ciphertext: None,
            passphrase_nonce: None,
            created_at: now(),
            updated_at: now(),
            created_by: Some("u1".into()),
        }
    }

    #[tokio::test]
    async fn test_ssh_key_crud_roundtrip() {
        let db = test_db();

        let inserted = db
            .insert_ssh_key(new_ssh_key("k1", "deploy-key"))
            .await
            .unwrap();
        assert_eq!(inserted.name, "deploy-key");

        let by_id = db.get_ssh_key("k1").await.unwrap().unwrap();
        assert_eq!(by_id.fingerprint, "SHA256:abc123");
        let by_name = db.get_ssh_key_by_name("deploy-key").await.unwrap().unwrap();
        assert_eq!(by_name.id, "k1");
        assert!(db.get_ssh_key("missing").await.unwrap().is_none());

        db.insert_ssh_key(new_ssh_key("k2", "other-key"))
            .await
            .unwrap();
        let all = db.list_ssh_keys().await.unwrap();
        assert_eq!(all.len(), 2);
        // Ordered by name: deploy-key, other-key.
        assert_eq!(all[0].name, "deploy-key");
        assert_eq!(all[1].name, "other-key");

        assert!(db.rename_ssh_key("k1", "renamed-key").await.unwrap());
        assert!(!db.rename_ssh_key("missing", "x").await.unwrap());
        let renamed = db.get_ssh_key("k1").await.unwrap().unwrap();
        assert_eq!(renamed.name, "renamed-key");

        assert!(db.delete_ssh_key("k1").await.unwrap());
        assert!(!db.delete_ssh_key("k1").await.unwrap());
        assert_eq!(db.list_ssh_keys().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_ssh_key_name_is_unique() {
        let db = test_db();
        db.insert_ssh_key(new_ssh_key("k1", "dup")).await.unwrap();
        assert!(db.insert_ssh_key(new_ssh_key("k2", "dup")).await.is_err());
    }

    // ── Agent Vars ───────────────────────────────────────────────────

    fn agent_var(id: &str, name: &str, value: &str, folder_id: Option<&str>) -> NewAgentVar {
        NewAgentVar {
            id: id.into(),
            name: name.into(),
            value: value.into(),
            folder_id: folder_id.map(Into::into),
            created_at: now(),
            updated_at: now(),
        }
    }

    #[tokio::test]
    async fn test_agent_var_crud_and_scope() {
        let db = test_db();
        make_folder(&db, "f1").await;
        make_folder(&db, "f2").await;

        let created = db
            .upsert_agent_var(agent_var("a1", "GREETING", "hello", None))
            .await
            .unwrap();
        assert_eq!(created.value, "hello");
        db.upsert_agent_var(agent_var("a2", "GREETING", "bonjour", Some("f1")))
            .await
            .unwrap();
        db.upsert_agent_var(agent_var("a3", "TARGET", "prod", Some("f1")))
            .await
            .unwrap();

        // Upsert by (name, scope) updates in place, keeping id/created_at.
        let updated = db
            .upsert_agent_var(agent_var("ignored", "GREETING", "salut", Some("f1")))
            .await
            .unwrap();
        assert_eq!(updated.id, "a2");
        assert_eq!(updated.value, "salut");

        assert_eq!(db.list_agent_vars().await.unwrap().len(), 3);

        // Folder view: globals plus that folder's vars; f2 sees only globals.
        let f1_vars = db.list_agent_vars_for_folder("f1").await.unwrap();
        assert_eq!(f1_vars.len(), 3);
        let f2_vars = db.list_agent_vars_for_folder("f2").await.unwrap();
        assert_eq!(f2_vars.len(), 1);
        assert!(f2_vars[0].folder_id.is_none());

        // Scoped delete removes only the addressed row.
        assert!(db.delete_agent_var("GREETING", Some("f1")).await.unwrap());
        assert!(!db.delete_agent_var("GREETING", Some("f1")).await.unwrap());
        let remaining = db.list_agent_vars().await.unwrap();
        assert!(
            remaining
                .iter()
                .any(|v| v.name == "GREETING" && v.folder_id.is_none())
        );
        assert_eq!(db.list_agent_vars().await.unwrap().len(), 2);

        // Delete by id (Settings UI path).
        assert!(db.delete_agent_var_by_id("a3").await.unwrap());
        assert!(!db.delete_agent_var_by_id("a3").await.unwrap());

        // Global delete via scope None.
        assert!(db.delete_agent_var("GREETING", None).await.unwrap());
        assert!(db.list_agent_vars().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_folder_delete_cleans_scoped_vars() {
        let db = test_db();
        make_folder(&db, "f1").await;

        db.upsert_env_var(plain_env_var("g1", "KEEP", "1", None))
            .await
            .unwrap();
        db.upsert_env_var(plain_env_var("s1", "DROP", "1", Some("f1")))
            .await
            .unwrap();
        db.upsert_agent_var(agent_var("a1", "KEEP", "1", None))
            .await
            .unwrap();
        db.upsert_agent_var(agent_var("a2", "DROP", "1", Some("f1")))
            .await
            .unwrap();

        use crate::db::crud::FolderEmptyDelete;
        assert_eq!(
            db.delete_folder_if_empty("f1").await.unwrap(),
            FolderEmptyDelete::Deleted
        );

        let env_left = db.list_env_vars().await.unwrap();
        assert_eq!(env_left.len(), 1);
        assert_eq!(env_left[0].name, "KEEP");
        let agent_left = db.list_agent_vars().await.unwrap();
        assert_eq!(agent_left.len(), 1);
        assert_eq!(agent_left[0].name, "KEEP");
    }

    // ── Auth Sessions ────────────────────────────────────────────────

    #[tokio::test]
    async fn test_auth_session_crud() {
        let db = test_db();
        let ts = now();

        db.create_user(NewUser {
            id: "u1".into(),
            username: "user".into(),
            email: None,
            password_hash: "hash".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();

        let auth = db
            .create_auth_session(NewAuthSession {
                id: "as1".into(),
                user_id: "u1".into(),
                token_hash: "tokenhash".into(),
                created_at: 1000,
                expires_at: 9999,
                user_agent: Some("test-agent".into()),
                ip_address: None,
            })
            .await
            .unwrap();

        assert_eq!(auth.user_id, "u1");
        assert!(auth.last_used_at.is_none());

        assert!(db.update_auth_session_last_used("as1", 5000).await.unwrap());

        let found = db.get_auth_session("as1").await.unwrap().unwrap();
        assert_eq!(found.last_used_at, Some(5000));

        // Test expiry cleanup
        let expired_count = db.delete_expired_auth_sessions(10000).await.unwrap();
        assert_eq!(expired_count, 1);
        assert!(db.get_auth_session("as1").await.unwrap().is_none());
    }

    // ── Push Subscriptions ───────────────────────────────────────────

    #[tokio::test]
    async fn test_push_subscription_crud() {
        let db = test_db();
        let ts = now();

        db.create_push_subscription(NewPushSubscription {
            endpoint: "https://push.example.com/sub1".into(),
            p256dh: "key1".into(),
            auth_key: "auth1".into(),
            created_at: ts,
        })
        .await
        .unwrap();

        let all = db.list_push_subscriptions().await.unwrap();
        assert_eq!(all.len(), 1);

        assert!(
            db.delete_push_subscription("https://push.example.com/sub1")
                .await
                .unwrap()
        );
        assert_eq!(db.list_push_subscriptions().await.unwrap().len(), 0);
    }

    // ── Queued Messages ──────────────────────────────────────────────

    #[tokio::test]
    async fn test_queued_message_crud() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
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
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        db.enqueue_message(NewQueuedMessage {
            session_id: "s1".into(),
            text: "hello".into(),
            queued_at: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        let msg = db.next_queued_message("s1").await.unwrap().unwrap();
        assert_eq!(msg.text, "hello");

        // A second enqueue appends (FIFO) — it must NOT overwrite.
        let second = db
            .enqueue_message(NewQueuedMessage {
                session_id: "s1".into(),
                text: "updated".into(),
                queued_at: now(),
                model: Some("mock:echo".into()),
                effort: Some("medium".into()),
                ..Default::default()
            })
            .await
            .unwrap();

        let all = db.list_queued_messages("s1").await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].text, "hello", "oldest first");
        assert_eq!(all[1].text, "updated");
        assert_eq!(all[1].model.as_deref(), Some("mock:echo"));
        assert_eq!(all[1].effort.as_deref(), Some("medium"));

        // next_queued_message keeps returning the head until it's removed.
        let head = db.next_queued_message("s1").await.unwrap().unwrap();
        assert_eq!(head.text, "hello");
        assert!(db.delete_queued_message_by_id("s1", head.id).await.unwrap());
        let head = db.next_queued_message("s1").await.unwrap().unwrap();
        assert_eq!(head.text, "updated");
        assert_eq!(head.id, second.id);

        // By-id fetch is session-scoped.
        assert!(
            db.get_queued_message_by_id("other", head.id)
                .await
                .unwrap()
                .is_none()
        );

        assert_eq!(db.clear_queued_messages("s1").await.unwrap(), 1);
        assert!(db.next_queued_message("s1").await.unwrap().is_none());
    }

    /// Bulk-delete every queued message belonging to a worker on the
    /// given project. Used by the pause flow to ensure a cancel's
    /// completion listener can't drain a buffered message into a fresh
    /// agent run on a paused project.
    #[tokio::test]
    async fn test_delete_queued_messages_for_project_scopes_correctly() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        for pid in ["p1", "p2"] {
            db.create_project(NewProject {
                id: pid.into(),
                name: pid.into(),
                context: "".into(),
                folder_id: "f1".into(),
                worker_count: 1,
                status: "active".into(),
                workflow: "task".into(),
                model: None,
                effort: None,
                parallel_instructions: false,
                auto_notify_changes: true,
                worker_communication: false,
                created_at: ts.clone(),
                last_accessed_at: ts.clone(),
                budget_usd_cents: None,
                budget_period: None,
                worktree_isolation: false,
            })
            .await
            .unwrap();
        }

        // Workers on p1 (target) and p2 (kept), plus a plain
        // non-worker session (also kept — pause only affects worker
        // queues).
        let seed = |id: &str, project: Option<&str>, is_worker: bool| {
            let id = id.to_string();
            let project = project.map(|s| s.to_string());
            let ts2 = ts.clone();
            let db_ref = &db;
            async move {
                db_ref
                    .create_session(NewSession {
                        id: id.clone(),
                        name: id.clone(),
                        folder_id: "f1".into(),
                        model: None,
                        effort: None,
                        is_worker,
                        project_id: project,
                        card_id: None,
                        conversation_id: None,
                        created_at: ts2.clone(),
                        last_activity: ts2.clone(),
                        ..Default::default()
                    })
                    .await
                    .unwrap();
                db_ref
                    .enqueue_message(NewQueuedMessage {
                        session_id: id,
                        text: "msg".into(),
                        queued_at: ts2,
                        ..Default::default()
                    })
                    .await
                    .unwrap();
            }
        };
        seed("w1", Some("p1"), true).await;
        seed("w2", Some("p1"), true).await;
        seed("w3", Some("p2"), true).await;
        seed("plain", None, false).await;

        let deleted = db.delete_queued_messages_for_project("p1").await.unwrap();
        assert_eq!(deleted, 2, "should delete both p1-worker queues");

        assert!(db.next_queued_message("w1").await.unwrap().is_none());
        assert!(db.next_queued_message("w2").await.unwrap().is_none());
        assert!(
            db.next_queued_message("w3").await.unwrap().is_some(),
            "p2 worker preserved"
        );
        assert!(
            db.next_queued_message("plain").await.unwrap().is_some(),
            "plain session preserved"
        );
    }

    /// `clear_card_worker_if_matches` must be a no-op when the card's
    /// worker_session_id doesn't match — that's the load-bearing race
    /// guard: a stale completion listener firing after the orchestrator
    /// already reassigned must NOT clobber the new assignment.
    #[tokio::test]
    async fn test_clear_card_worker_if_matches_is_conditional() {
        let db = test_db();
        let ts = now();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "P".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
        db.create_card(NewCard {
            id: "c1".into(),
            project_id: "p1".into(),
            title: "T".into(),
            description: "".into(),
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
        // FK target: the card's worker_session_id REFERENCES sessions(id),
        // so the replacement-worker row must exist before we point the
        // card at it.
        db.create_session(NewSession {
            id: "new-worker".into(),
            name: "new-worker".into(),
            folder_id: "f1".into(),
            model: None,
            effort: None,
            is_worker: true,
            project_id: Some("p1".into()),
            card_id: Some("c1".into()),
            conversation_id: None,
            created_at: ts.clone(),
            last_activity: ts,
            ..Default::default()
        })
        .await
        .unwrap();
        db.update_card(
            "c1",
            UpdateCard {
                worker_session_id: Some(Some("new-worker".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Stale completion handler firing for old-worker must NOT clear
        // the new-worker assignment.
        let result = db
            .clear_card_worker_if_matches("c1", "old-worker")
            .await
            .unwrap();
        assert!(result.is_none(), "non-matching clear must be a no-op");
        let card = db.get_card("c1").await.unwrap().unwrap();
        assert_eq!(card.worker_session_id.as_deref(), Some("new-worker"));

        // Matching clear DOES wipe the ref.
        let result = db
            .clear_card_worker_if_matches("c1", "new-worker")
            .await
            .unwrap();
        assert!(result.is_some(), "matching clear must return updated card");
        let card = db.get_card("c1").await.unwrap().unwrap();
        assert!(card.worker_session_id.is_none());
        // And stamps last_worker_session_id for crash-count joins.
        assert_eq!(card.last_worker_session_id.as_deref(), Some("new-worker"));
    }

    // ── Announcements ────────────────────────────────────────────────

    #[tokio::test]
    async fn test_announcement_crud() {
        let db = test_db();
        let ts = now();

        db.create_announcement(NewAnnouncement {
            id: "a1".into(),
            kind: "info".into(),
            title: "Test".into(),
            message: "Hello world".into(),
            detail: None,
            created_at: ts,
        })
        .await
        .unwrap();

        let all = db.list_announcements().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title, "Test");

        assert!(db.delete_announcement("a1").await.unwrap());
        assert_eq!(db.list_announcements().await.unwrap().len(), 0);
    }

    // ── worker-session tabs are first-class ────────────────────────

    #[tokio::test]
    async fn test_user_tabs_includes_worker_sessions() {
        // Worker sessions (`is_worker=true`) are excluded from
        // `list_plain_sessions` (powers GET /api/sessions), but the
        // tab strip still needs to reach them — the user gets to a
        // worker session by clicking "Details" on a kanban card. The
        // tabs API/store must therefore treat worker sessions as
        // legitimate tab targets. Regression test for the bug where
        // the frontend's "drop tabs not in the sessions list"
        // cleanup loop closed worker-session tabs the moment the
        // plain-sessions list loaded.
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "worker-s".into(),
            name: "Worker for card A".into(),
            folder_id: "f".into(),
            model: None,
            effort: None,
            is_worker: true,
            project_id: None,
            card_id: None,
            conversation_id: None,
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        // The upsert must accept a worker session (it's a real row
        // in `sessions`; the `is_worker` filter is purely on the
        // listing endpoint).
        let tab = db
            .upsert_user_tab("u", "session", "worker-s")
            .await
            .unwrap();
        assert!(tab.is_some(), "worker-session tab should be accepted");

        // And the underlying session must still be retrievable by id —
        // that's how `GET /api/me/tabs` resolves the denormalized name.
        let session = db.get_session("worker-s").await.unwrap();
        assert_eq!(
            session.map(|s| s.name).as_deref(),
            Some("Worker for card A"),
            "worker session should be reachable by id so /api/me/tabs can render its label"
        );

        // Sanity-check: `list_plain_sessions` excludes the worker (this
        // is the listing the SessionList view uses), but the tab list
        // is independent and still surfaces it.
        assert!(
            db.list_plain_sessions().await.unwrap().is_empty(),
            "worker session must NOT appear in the plain sessions list"
        );
        assert_eq!(
            db.list_user_tabs("u").await.unwrap().len(),
            1,
            "worker-session tab must survive even though plain-sessions list is empty"
        );
    }

    // ── delete_session cascades to user_tabs ──────────────────────

    #[tokio::test]
    async fn test_delete_session_clears_user_tabs() {
        // Tabs are polymorphic (item_type + item_id) so there is no FK
        // cascade. Without an explicit cleanup the frontend tab strip
        // renders an orphan chip labelled "Session" — guard against
        // regression here at the DB layer.
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s".into(),
            name: "S".into(),
            folder_id: "f".into(),
            model: None,
            effort: None,
            is_worker: false,
            project_id: None,
            card_id: None,
            conversation_id: None,
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        db.upsert_user_tab("u", "session", "s").await.unwrap();
        assert_eq!(db.list_user_tabs("u").await.unwrap().len(), 1);

        assert!(db.delete_session("s").await.unwrap());
        assert!(
            db.list_user_tabs("u").await.unwrap().is_empty(),
            "user_tabs row for the deleted session should be gone"
        );
    }

    // ── temp sessions ────────────────────────────────────────────

    #[tokio::test]
    async fn test_count_user_tabs_for_item_counts_across_users() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        for u in ["u1", "u2"] {
            db.create_user(NewUser {
                id: u.into(),
                username: u.into(),
                email: None,
                password_hash: "h".into(),
                role: "user".into(),
                created_at: ts.clone(),
                updated_at: ts.clone(),
            })
            .await
            .unwrap();
        }
        db.create_session(NewSession {
            id: "s".into(),
            name: "S".into(),
            folder_id: "f".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            is_temp: true,
            ..Default::default()
        })
        .await
        .unwrap();

        assert_eq!(
            db.count_user_tabs_for_item("session", "s").await.unwrap(),
            0
        );
        db.upsert_user_tab("u1", "session", "s").await.unwrap();
        db.upsert_user_tab("u2", "session", "s").await.unwrap();
        assert_eq!(
            db.count_user_tabs_for_item("session", "s").await.unwrap(),
            2
        );

        // Closing one user's tab leaves the other's counted — the temp
        // delete rule (delete at zero) must not fire while a second user
        // still has the session open.
        assert!(db.delete_user_tab("u1", "session", "s").await.unwrap());
        assert_eq!(
            db.count_user_tabs_for_item("session", "s").await.unwrap(),
            1
        );
        assert!(db.delete_user_tab("u2", "session", "s").await.unwrap());
        assert_eq!(
            db.count_user_tabs_for_item("session", "s").await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn test_list_orphan_temp_session_ids() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();

        // Four sessions: temp with a tab (kept), temp without a tab (the
        // orphan), regular without a tab (kept — not temp), temp worker
        // without a tab (kept — workers are excluded defensively).
        for (id, is_temp, is_worker) in [
            ("tabbed", true, false),
            ("orphan", true, false),
            ("regular", false, false),
            ("worker", true, true),
        ] {
            db.create_session(NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: "f".into(),
                is_worker,
                created_at: ts.clone(),
                last_activity: ts.clone(),
                is_temp,
                ..Default::default()
            })
            .await
            .unwrap();
        }
        db.upsert_user_tab("u", "session", "tabbed").await.unwrap();

        let orphans = db.list_orphan_temp_session_ids().await.unwrap();
        assert_eq!(orphans, vec!["orphan".to_string()]);
    }
    // ── retention sweeper queries ───────────────────────────────────

    #[tokio::test]
    async fn test_list_repeating_run_sessions() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_repeating_task(NewRepeatingTask {
            id: "t1".into(),
            name: "T1".into(),
            description: String::new(),
            folder_id: "f".into(),
            prompt: "p".into(),
            schedule_kind: "interval".into(),
            schedule_value: "1h".into(),
            model: None,
            effort: None,
            enabled: true,
            next_run_at: None,
            last_run_at: None,
            created_at: ts.clone(),
            updated_at: ts.clone(),
            timezone: None,
            target: None,
        })
        .await
        .unwrap();

        // Older run, newer run, a worker run (excluded), a permanent run
        // (excluded), and a plain session with no repeating_task_id
        // (excluded).
        for (id, is_worker, is_permanent, repeating_task_id, last_activity) in [
            ("old", false, false, Some("t1"), "2026-01-01T00:00:00+00:00"),
            ("new", false, false, Some("t1"), "2026-06-01T00:00:00+00:00"),
            (
                "worker",
                true,
                false,
                Some("t1"),
                "2026-06-01T00:00:00+00:00",
            ),
            (
                "permanent",
                false,
                true,
                Some("t1"),
                "2026-06-01T00:00:00+00:00",
            ),
            ("plain", false, false, None, "2026-06-01T00:00:00+00:00"),
        ] {
            db.create_session(NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: "f".into(),
                is_worker,
                is_permanent,
                repeating_task_id: repeating_task_id.map(str::to_string),
                created_at: ts.clone(),
                last_activity: last_activity.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        }

        let rows = db.list_repeating_run_sessions().await.unwrap();
        let ids: Vec<&str> = rows.iter().map(|(id, _, _)| id.as_str()).collect();
        // Only the two plain repeating-task-run sessions, newest first.
        assert_eq!(ids, vec!["new", "old"]);
        assert!(rows.iter().all(|(_, task_id, _)| task_id == "t1"));
    }

    #[tokio::test]
    async fn test_list_idle_non_worker_session_ids() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();

        for (id, is_worker, last_activity) in [
            ("idle", false, "2026-01-01T00:00:00+00:00"),
            ("recent", false, "2026-06-01T00:00:00+00:00"),
            ("idle-worker", true, "2026-01-01T00:00:00+00:00"),
        ] {
            db.create_session(NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: "f".into(),
                is_worker,
                created_at: ts.clone(),
                last_activity: last_activity.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        }

        let idle = db
            .list_idle_non_worker_session_ids("2026-03-01T00:00:00+00:00")
            .await
            .unwrap();
        assert_eq!(idle, vec!["idle".to_string()]);
    }

    #[tokio::test]
    async fn test_delete_old_events_for_sessions() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        for (id, seq, ts_ms) in [("e1", 1, 1000i64), ("e2", 2, 5000i64)] {
            db.create_event(NewEvent {
                id: id.into(),
                session_id: "s1".into(),
                seq,
                ts: ts_ms,
                kind: "message".into(),
                data: "{}".into(),
            })
            .await
            .unwrap();
        }

        let deleted = db
            .delete_old_events_for_sessions(&["s1".to_string()], 3000)
            .await
            .unwrap();
        assert_eq!(deleted, 1);
        let remaining = db.list_events_by_session("s1", None).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "e2");
    }

    #[tokio::test]
    async fn test_trim_events_to_count() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        for i in 0..5 {
            db.create_event(NewEvent {
                id: format!("e{i}"),
                session_id: "s1".into(),
                seq: i,
                ts: i as i64 * 1000,
                kind: "message".into(),
                data: "{}".into(),
            })
            .await
            .unwrap();
        }

        let over = db
            .list_non_worker_session_ids_over_event_count(3)
            .await
            .unwrap();
        assert_eq!(over, vec!["s1".to_string()]);

        let trimmed = db.trim_events_to_count("s1", 3).await.unwrap();
        assert_eq!(trimmed, 2);
        let remaining = db.list_events_by_session("s1", None).await.unwrap();
        assert_eq!(remaining.len(), 3);
        // Newest 3 by (ts, seq) kept: e2, e3, e4.
        let ids: Vec<&str> = remaining.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["e2", "e3", "e4"]);
    }

    // Regression: the count-trim used to delete via `NOT IN (keep ids)`,
    // one bound variable per kept row, so any bound above SQLite's
    // SQLITE_MAX_VARIABLE_NUMBER (32_766) failed with "too many SQL
    // variables" and the sweep never trimmed anything. The settings bound
    // allows up to 36_500, so 35_000 is a reachable setting.
    #[tokio::test]
    async fn test_trim_events_to_count_above_sqlite_variable_limit() {
        use crate::db::schema::events;
        use diesel::prelude::*;

        const TOTAL: i32 = 40_000;
        const KEEP: i64 = 35_000;

        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        db.with_conn(move |conn| {
            conn.transaction::<_, anyhow::Error, _>(|conn| {
                for chunk in (0..TOTAL).collect::<Vec<_>>().chunks(1_000) {
                    let rows: Vec<NewEvent> = chunk
                        .iter()
                        .map(|&i| NewEvent {
                            id: format!("e{i:06}"),
                            session_id: "s1".into(),
                            seq: i,
                            ts: i as i64 * 1000,
                            kind: "message".into(),
                            data: "{}".into(),
                        })
                        .collect();
                    diesel::insert_into(events::table)
                        .values(&rows)
                        .execute(conn)?;
                }
                Ok(())
            })
        })
        .await
        .unwrap();

        let trimmed = db.trim_events_to_count("s1", KEEP).await.unwrap();
        assert_eq!(trimmed, TOTAL as usize - KEEP as usize);

        let (remaining, oldest_kept) = db
            .with_conn(|conn| {
                let remaining: i64 = events::table
                    .filter(events::session_id.eq("s1"))
                    .count()
                    .get_result(conn)?;
                let oldest_kept: String = events::table
                    .filter(events::session_id.eq("s1"))
                    .order((events::ts.asc(), events::seq.asc()))
                    .select(events::id)
                    .first(conn)?;
                Ok((remaining, oldest_kept))
            })
            .await
            .unwrap();
        assert_eq!(remaining, KEEP);
        assert_eq!(oldest_kept, format!("e{:06}", TOTAL as i64 - KEEP));
    }

    // ── repeating-task tabs are a first-class kind ──────────────────

    #[tokio::test]
    async fn test_upsert_user_tab_accepts_repeating_task() {
        // Regression: extending TabType to include repeating_task means
        // the DB-layer existence check has to recognise the new item_type
        // and look the id up in the right table. Without that branch,
        // every repeating-task tab POST would 404 even for a real task.
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_repeating_task(NewRepeatingTask {
            id: "rt".into(),
            name: "Nightly sweep".into(),
            description: "".into(),
            folder_id: "f".into(),
            prompt: "do the thing".into(),
            schedule_kind: "interval".into(),
            schedule_value: "{\"minutes\":60}".into(),
            model: None,
            effort: None,
            enabled: true,
            next_run_at: None,
            last_run_at: None,
            created_at: ts.clone(),
            updated_at: ts.clone(),
            timezone: None,
            target: None,
        })
        .await
        .unwrap();

        let tab = db
            .upsert_user_tab("u", "repeating_task", "rt")
            .await
            .unwrap();
        assert!(
            tab.is_some(),
            "repeating-task tab should be accepted for a real task id"
        );

        // Wrong id → existence check fails → no tab written. The frontend
        // treats this as 404 and rolls back the optimistic insert.
        let missing = db
            .upsert_user_tab("u", "repeating_task", "nope")
            .await
            .unwrap();
        assert!(
            missing.is_none(),
            "repeating-task tab for a missing task must be refused"
        );
    }

    #[tokio::test]
    async fn test_delete_repeating_task_clears_user_tabs() {
        // Mirrors test_delete_session_clears_user_tabs: tabs are
        // polymorphic so there's no FK cascade. delete_repeating_task
        // has to remove every user_tabs row pointing at the deleted
        // task or the strip leaves orphan chips behind.
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_repeating_task(NewRepeatingTask {
            id: "rt".into(),
            name: "Nightly sweep".into(),
            description: "".into(),
            folder_id: "f".into(),
            prompt: "do the thing".into(),
            schedule_kind: "interval".into(),
            schedule_value: "{\"minutes\":60}".into(),
            model: None,
            effort: None,
            enabled: true,
            next_run_at: None,
            last_run_at: None,
            created_at: ts.clone(),
            updated_at: ts.clone(),
            timezone: None,
            target: None,
        })
        .await
        .unwrap();
        db.upsert_user_tab("u", "repeating_task", "rt")
            .await
            .unwrap();
        assert_eq!(db.list_user_tabs("u").await.unwrap().len(), 1);

        assert!(db.delete_repeating_task("rt").await.unwrap());
        assert!(
            db.list_user_tabs("u").await.unwrap().is_empty(),
            "user_tabs row for the deleted task should be gone"
        );
    }

    #[tokio::test]
    async fn test_upsert_user_tab_accepts_report_kind() {
        // Reports are file-backed; the DB layer trusts the route to
        // have validated the on-disk path. From the DB's perspective
        // the kind is just another allowed item_type.
        let db = test_db();
        let ts = now();
        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
        let tab = db
            .upsert_user_tab("u", "report", "2026-06-11/sample.md")
            .await
            .unwrap();
        assert!(tab.is_some(), "report tab should be accepted");
        assert_eq!(db.list_user_tabs("u").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_upsert_user_tab_rejects_unknown_kind() {
        // The DB-side existence-check switch is the last line of
        // defense if the route layer's validate_item_type ever
        // regresses. Anything not in the allowed set must be refused.
        let db = test_db();
        let ts = now();
        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
        // The DB layer returns Ok(None) (treated as 404) for unknown
        // kinds rather than letting them be written. Whether the
        // CHECK constraint would also catch it is a defence-in-depth
        // detail; we want the explicit refusal at the existence-check
        // step so the error is consistent with the "missing item" path.
        let res = db.upsert_user_tab("u", "doodad", "anything").await.unwrap();
        assert!(res.is_none(), "unknown item_type must be refused");
    }

    #[tokio::test]
    async fn test_delete_project_clears_user_tabs() {
        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p".into(),
            name: "P".into(),
            context: "".into(),
            folder_id: "f".into(),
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
            worktree_isolation: false,
        })
        .await
        .unwrap();
        db.upsert_user_tab("u", "project", "p").await.unwrap();
        assert_eq!(db.list_user_tabs("u").await.unwrap().len(), 1);

        assert!(db.delete_project("p").await.unwrap());
        assert!(db.list_user_tabs("u").await.unwrap().is_empty());
    }

    // ── Todos table: replace-all + load order ──────────────────────

    #[tokio::test]
    async fn test_todos_replace_all_and_ordered_read() {
        use crate::todo::{TodoItem, TodoSnapshot, TodoStatus};

        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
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

        // Empty load -> empty vec.
        assert!(db.list_session_todos("s1").await.unwrap().is_empty());

        // First snapshot populates the table.
        let first = TodoSnapshot {
            todos: vec![
                TodoItem {
                    content: "a".into(),
                    status: TodoStatus::InProgress,
                    active_form: Some("Doing a".into()),
                },
                TodoItem {
                    content: "b".into(),
                    status: TodoStatus::Pending,
                    active_form: None,
                },
            ],
        };
        db.replace_session_todos("s1", first).await.unwrap();

        let loaded = db.list_session_todos("s1").await.unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].content, "a");
        assert_eq!(loaded[0].status, TodoStatus::InProgress);
        assert_eq!(loaded[0].active_form.as_deref(), Some("Doing a"));
        assert_eq!(loaded[1].content, "b");
        assert_eq!(loaded[1].status, TodoStatus::Pending);

        // Second snapshot REPLACES, doesn't append. The new list is
        // shorter AND reordered AND drops "a" entirely — none of "a"
        // may survive, and the new ordering must hold.
        let second = TodoSnapshot {
            todos: vec![
                TodoItem {
                    content: "c".into(),
                    status: TodoStatus::Done,
                    active_form: None,
                },
                TodoItem {
                    content: "b".into(),
                    status: TodoStatus::InProgress,
                    active_form: Some("Doing b".into()),
                },
            ],
        };
        db.replace_session_todos("s1", second).await.unwrap();

        let loaded = db.list_session_todos("s1").await.unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].content, "c");
        assert_eq!(loaded[0].status, TodoStatus::Done);
        assert_eq!(loaded[1].content, "b");
        assert_eq!(loaded[1].status, TodoStatus::InProgress);
        assert!(loaded.iter().all(|t| t.content != "a"));

        // Empty snapshot clears the list.
        db.replace_session_todos("s1", TodoSnapshot::default())
            .await
            .unwrap();
        assert!(db.list_session_todos("s1").await.unwrap().is_empty());
    }

    // ── Project todos aggregation ─────────────────────────────────

    #[tokio::test]
    async fn test_list_project_todos_aggregates_across_cards_and_fallback_session() {
        use crate::todo::{TodoItem, TodoSnapshot, TodoStatus};

        let db = test_db();
        let ts = now();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f-pt".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();

        db.create_project(NewProject {
            id: "p1".into(),
            name: "P".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        // Two cards each with their own worker session. Card "a" uses the
        // active `worker_session_id`; card "b" exercises the
        // `last_worker_session_id` fallback (the orchestrator clears the
        // active one between dispatches but we still want its last snapshot
        // to roll up). A third card "c" has no session at all and must be
        // omitted, and a fourth card "d" has a session that never reported
        // any todos and must also be omitted.
        for cid in ["a", "b", "c", "d"] {
            db.create_card(NewCard {
                id: cid.into(),
                project_id: "p1".into(),
                title: format!("Card {cid}"),
                description: "".into(),
                step: "backlog".into(),
                // Same priority for stable order; the call orders by
                // priority asc and ties fall through to insertion order.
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
        }

        for sid in ["s-a", "s-b", "s-d"] {
            db.create_session(NewSession {
                id: sid.into(),
                name: sid.into(),
                folder_id: "f1".into(),
                model: None,
                effort: None,
                is_worker: true,
                project_id: Some("p1".into()),
                card_id: None,
                conversation_id: None,
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        }

        db.update_card(
            "a",
            UpdateCard {
                worker_session_id: Some(Some("s-a".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        db.update_card(
            "b",
            UpdateCard {
                // Active is cleared; only the last_* fallback is set.
                last_worker_session_id: Some(Some("s-b".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        db.update_card(
            "d",
            UpdateCard {
                worker_session_id: Some(Some("s-d".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        db.replace_session_todos(
            "s-a",
            TodoSnapshot {
                todos: vec![TodoItem {
                    content: "todo from a".into(),
                    status: TodoStatus::InProgress,
                    active_form: Some("Doing a".into()),
                }],
            },
        )
        .await
        .unwrap();
        db.replace_session_todos(
            "s-b",
            TodoSnapshot {
                todos: vec![
                    TodoItem {
                        content: "todo from b 1".into(),
                        status: TodoStatus::Pending,
                        active_form: None,
                    },
                    TodoItem {
                        content: "todo from b 2".into(),
                        status: TodoStatus::Done,
                        active_form: None,
                    },
                ],
            },
        )
        .await
        .unwrap();
        // s-d intentionally has no todos.

        let groups = db.list_project_todos("p1").await.unwrap();
        let by_card: std::collections::HashMap<String, Vec<String>> = groups
            .iter()
            .map(|g| {
                (
                    g.card_id.clone(),
                    g.todos.iter().map(|t| t.content.clone()).collect(),
                )
            })
            .collect();

        assert_eq!(by_card.len(), 2);
        assert_eq!(by_card.get("a").unwrap(), &vec!["todo from a".to_string()]);
        assert_eq!(
            by_card.get("b").unwrap(),
            &vec!["todo from b 1".to_string(), "todo from b 2".to_string()]
        );
        assert!(!by_card.contains_key("c"));
        assert!(!by_card.contains_key("d"));

        // Card titles are denormalized for the frontend group labels.
        let a = groups.iter().find(|g| g.card_id == "a").unwrap();
        assert_eq!(a.card_title, "Card a");
    }

    #[tokio::test]
    async fn test_upsert_user_tab_rejects_unknown_item() {
        // Tabs are polymorphic so we can't lean on FKs — upsert must
        // refuse unknown item_ids itself, otherwise stale URLs and
        // cross-device delete races silently write orphan rows that
        // render as phantom "Session" chips.
        let db = test_db();
        let ts = now();

        db.create_user(NewUser {
            id: "u".into(),
            username: "u".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();

        assert!(
            db.upsert_user_tab("u", "session", "missing")
                .await
                .unwrap()
                .is_none(),
            "upserting a tab for a non-existent session must return None"
        );
        assert!(
            db.upsert_user_tab("u", "project", "missing")
                .await
                .unwrap()
                .is_none(),
            "upserting a tab for a non-existent project must return None"
        );
        assert!(
            db.list_user_tabs("u").await.unwrap().is_empty(),
            "no row should have been written for either rejected upsert"
        );
    }

    // ── Delete non-existent returns false ─────────────────────────

    #[tokio::test]
    async fn test_delete_nonexistent() {
        let db = test_db();

        assert!(!db.delete_folder("nonexistent").await.unwrap());
        assert!(!db.delete_session("nonexistent").await.unwrap());
        assert!(!db.delete_project("nonexistent").await.unwrap());
        assert!(!db.delete_card("nonexistent").await.unwrap());
        assert!(!db.delete_user("nonexistent").await.unwrap());
        assert!(!db.delete_auth_session("nonexistent").await.unwrap());
        assert!(!db.delete_push_subscription("nonexistent").await.unwrap());
        assert_eq!(db.clear_queued_messages("nonexistent").await.unwrap(), 0);
        assert!(!db.delete_announcement("nonexistent").await.unwrap());
    }

    // ── completed_at stamping on step transitions ────────────────────

    /// Moving a card into the `done` step must stamp `completed_at`;
    /// moving back out must clear it. Two cards finished at distinct
    /// times must therefore be distinguishable for the Done-column
    /// "newest first" sort.
    #[tokio::test]
    async fn test_completed_at_stamped_on_done_transition() {
        let db = test_db();
        let ts = now();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "P".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        for cid in ["older", "newer"] {
            db.create_card(NewCard {
                id: cid.into(),
                project_id: "p1".into(),
                title: cid.into(),
                description: "".into(),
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
        }

        // Finish "older" first, sleep so the rfc3339 timestamps sort
        // unambiguously, then finish "newer".
        let older = db
            .update_card(
                "older",
                UpdateCard {
                    step: Some("done".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert!(
            older.completed_at.is_some(),
            "completed_at must stamp on done"
        );

        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        let newer = db
            .update_card(
                "newer",
                UpdateCard {
                    step: Some("done".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert!(newer.completed_at.is_some());
        assert!(
            newer.completed_at.as_deref().unwrap() > older.completed_at.as_deref().unwrap(),
            "later transition must produce a later timestamp"
        );

        // Sorting the project's `done` cards by completed_at DESC must
        // put the more recently finished one first — the property the
        // Kanban "Done" column relies on.
        let mut done: Vec<_> = db
            .list_cards_by_project("p1")
            .await
            .unwrap()
            .into_iter()
            .filter(|c| c.step == "done")
            .collect();
        done.sort_by(|a, b| b.completed_at.cmp(&a.completed_at));
        assert_eq!(done[0].id, "newer");
        assert_eq!(done[1].id, "older");

        // Reopening must clear completed_at so a future re-finish gets
        // a fresh timestamp instead of inheriting the original one.
        let reopened = db
            .update_card(
                "older",
                UpdateCard {
                    step: Some("in_progress".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert!(
            reopened.completed_at.is_none(),
            "leaving done must clear completed_at"
        );

        // Updating an already-done card without changing step must NOT
        // re-stamp completed_at — otherwise priority edits would
        // shuffle the Done order spuriously.
        let same = db
            .update_card(
                "newer",
                UpdateCard {
                    priority: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(same.completed_at, newer.completed_at);
    }

    // ── Pagination ────────────────────────────────────────────────────

    async fn seed_paginated_sessions(db: &Db, folder: &str, count: usize) -> Vec<Session> {
        let ts_base = chrono::Utc::now();
        db.create_folder(NewFolder {
            id: folder.into(),
            name: folder.into(),
            path: format!("/tmp/{folder}"),
            created_at: ts_base.to_rfc3339(),
        })
        .await
        .unwrap();
        let mut sessions = Vec::with_capacity(count);
        // Insert in reverse age order — session 0 ends up with the OLDEST
        // last_activity, session N-1 with the NEWEST — so the expected
        // page order is just the reversed insertion order, which makes
        // each assertion below easy to reason about.
        for i in 0..count {
            let ts = (ts_base - chrono::Duration::seconds((count - i) as i64)).to_rfc3339();
            let s = db
                .create_session(NewSession {
                    id: format!("s{i:03}"),
                    name: format!("Session {i}"),
                    folder_id: folder.into(),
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
            sessions.push(s);
        }
        sessions
    }

    #[tokio::test]
    async fn list_plain_sessions_page_returns_newest_first_and_respects_limit() {
        let db = test_db();
        seed_paginated_sessions(&db, "f1", 5).await;
        let page = db
            .list_plain_sessions_page(None, None, None, 3)
            .await
            .unwrap();
        assert_eq!(page.len(), 3, "limit must cap row count");
        // Newest first: we inserted s000 oldest, s004 newest, so the
        // first page is s004, s003, s002.
        let ids: Vec<&str> = page.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["s004", "s003", "s002"]);
    }

    #[tokio::test]
    async fn list_plain_sessions_page_walks_full_history_with_cursor() {
        let db = test_db();
        seed_paginated_sessions(&db, "f1", 7).await;

        let p1 = db
            .list_plain_sessions_page(None, None, None, 3)
            .await
            .unwrap();
        let last = p1.last().unwrap();
        let cursor = (last.last_activity.clone(), last.id.clone());

        // Page 2 — must start with the row immediately older than the
        // page-1 tail and continue in strict order.
        let p2 = db
            .list_plain_sessions_page(None, None, Some(cursor), 3)
            .await
            .unwrap();
        let p2_ids: Vec<&str> = p2.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(p2_ids, vec!["s003", "s002", "s001"]);

        // Page 3 — fewer than `limit` rows confirms end-of-list.
        let last2 = p2.last().unwrap();
        let cursor2 = (last2.last_activity.clone(), last2.id.clone());
        let p3 = db
            .list_plain_sessions_page(None, None, Some(cursor2), 3)
            .await
            .unwrap();
        assert_eq!(
            p3.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["s000"],
        );
    }

    #[tokio::test]
    async fn list_plain_sessions_page_breaks_ties_by_id() {
        // Two sessions with the same last_activity. The keyset cursor
        // must still walk past them deterministically — otherwise the
        // second page could either repeat or skip the duplicate.
        let db = test_db();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        for id in ["a", "b", "c"] {
            db.create_session(NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: "f1".into(),
                model: None,
                effort: None,
                is_worker: false,
                project_id: None,
                card_id: None,
                conversation_id: None,
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let p1 = db
            .list_plain_sessions_page(None, None, None, 2)
            .await
            .unwrap();
        assert_eq!(p1.len(), 2);
        let cursor = (p1[1].last_activity.clone(), p1[1].id.clone());
        let p2 = db
            .list_plain_sessions_page(None, None, Some(cursor), 2)
            .await
            .unwrap();
        assert_eq!(p2.len(), 1);

        // Together the pages must cover every row exactly once.
        let mut all: Vec<&str> = p1.iter().chain(p2.iter()).map(|s| s.id.as_str()).collect();
        all.sort();
        assert_eq!(all, vec!["a", "b", "c"]);
    }

    #[tokio::test]
    async fn list_plain_sessions_page_skips_workers_and_experts() {
        let db = test_db();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        // A plain session that should appear, plus one worker + one
        // expert that should not — defence-in-depth against a future
        // edit that drops the filter.
        for (id, is_worker, is_expert) in [
            ("plain", false, false),
            ("worker", true, false),
            ("expert", false, true),
        ] {
            db.create_session(NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: "f1".into(),
                model: None,
                effort: None,
                is_worker,
                project_id: None,
                card_id: None,
                conversation_id: None,
                created_at: ts.clone(),
                last_activity: ts.clone(),
                is_expert,
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let page = db
            .list_plain_sessions_page(None, None, None, 10)
            .await
            .unwrap();
        let ids: Vec<&str> = page.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["plain"]);
    }

    #[tokio::test]
    async fn list_plain_sessions_page_scopes_to_owner_unless_admin() {
        // A non-admin (owner = Some(id)) must only see their own sessions;
        // owner = None (the admin path) sees everyone's.
        let db = test_db();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        for (id, owner) in [
            ("mine", Some("u1")),
            ("theirs", Some("u2")),
            ("legacy", None),
        ] {
            db.create_session(NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: "f1".into(),
                model: None,
                effort: None,
                is_worker: false,
                project_id: None,
                card_id: None,
                conversation_id: None,
                created_at: ts.clone(),
                last_activity: ts.clone(),
                user_id: owner.map(str::to_string),
                ..Default::default()
            })
            .await
            .unwrap();
        }

        let mine = db
            .list_plain_sessions_page(Some("u1"), None, None, 10)
            .await
            .unwrap();
        assert_eq!(
            mine.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["mine"]
        );

        let all = db
            .list_plain_sessions_page(None, None, None, 10)
            .await
            .unwrap();
        assert_eq!(all.len(), 3, "owner = None (admin) must see every session");
    }

    #[tokio::test]
    async fn list_plain_sessions_page_filters_by_name_substring_case_insensitively() {
        let db = test_db();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f".into(),
            path: "/tmp/f1".into(),
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await
        .unwrap();
        for name in ["Alpha review", "beta ALPHA build", "gamma"] {
            let ts = chrono::Utc::now().to_rfc3339();
            db.create_session(NewSession {
                id: name.to_string(),
                name: name.into(),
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
        }

        let matches = db
            .list_plain_sessions_page(None, Some("alpha"), None, 10)
            .await
            .unwrap();
        let mut names: Vec<&str> = matches.iter().map(|s| s.name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["Alpha review", "beta ALPHA build"]);
    }

    #[tokio::test]
    async fn list_plain_sessions_page_name_filter_escapes_like_wildcards() {
        let db = test_db();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f".into(),
            path: "/tmp/f1".into(),
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await
        .unwrap();
        for name in ["100% done", "1000 done"] {
            let ts = chrono::Utc::now().to_rfc3339();
            db.create_session(NewSession {
                id: name.to_string(),
                name: name.into(),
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
        }

        // A literal `%` in the query must match only the literal `%`,
        // not act as a SQL wildcard matching every row.
        let matches = db
            .list_plain_sessions_page(None, Some("100%"), None, 10)
            .await
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "100% done");
    }

    #[tokio::test]
    async fn list_plain_sessions_by_folder_page_scopes_correctly() {
        let db = test_db();
        let ts = chrono::Utc::now().to_rfc3339();
        for folder in ["fa", "fb"] {
            db.create_folder(NewFolder {
                id: folder.into(),
                name: folder.into(),
                path: format!("/tmp/{folder}"),
                created_at: ts.clone(),
            })
            .await
            .unwrap();
            for i in 0..3 {
                db.create_session(NewSession {
                    id: format!("{folder}-{i}"),
                    name: format!("{folder} {i}"),
                    folder_id: folder.into(),
                    model: None,
                    effort: None,
                    is_worker: false,
                    project_id: None,
                    card_id: None,
                    conversation_id: None,
                    created_at: ts.clone(),
                    last_activity: ts.clone(),
                    ..Default::default()
                })
                .await
                .unwrap();
            }
        }
        let page = db
            .list_plain_sessions_by_folder_page("fa", None, None, None, 10)
            .await
            .unwrap();
        let ids: Vec<String> = page.iter().map(|s| s.id.clone()).collect();
        assert_eq!(ids.len(), 3);
        for id in ids {
            assert!(id.starts_with("fa-"), "folder filter leaked: {id}");
        }
    }

    #[tokio::test]
    async fn list_events_by_session_before_returns_oldest_first_window() {
        let db = test_db();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            model: None,
            effort: None,
            is_worker: false,
            project_id: None,
            card_id: None,
            conversation_id: None,
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        // Seed 10 events with sequential seqs (append_event picks
        // them automatically).
        for i in 0..10 {
            db.append_event(
                "s1",
                "user",
                serde_json::json!({ "text": format!("msg{i}") }),
            )
            .await
            .unwrap();
        }

        // Default fetch (before_seq=None) returns the LATEST 4 in
        // ascending order — the chat view's first page.
        let latest = db
            .list_events_by_session_before("s1", None, 4)
            .await
            .unwrap();
        let latest_seqs: Vec<i32> = latest.iter().map(|e| e.seq).collect();
        assert_eq!(latest_seqs, vec![7, 8, 9, 10]);

        // Walk older: ask for events strictly before seq 7.
        let older = db
            .list_events_by_session_before("s1", Some(7), 4)
            .await
            .unwrap();
        let older_seqs: Vec<i32> = older.iter().map(|e| e.seq).collect();
        assert_eq!(older_seqs, vec![3, 4, 5, 6]);

        // Short page when fewer than `limit` events remain — the
        // chat view uses this to hide the "Load older" button.
        let oldest = db
            .list_events_by_session_before("s1", Some(3), 10)
            .await
            .unwrap();
        let oldest_seqs: Vec<i32> = oldest.iter().map(|e| e.seq).collect();
        assert_eq!(oldest_seqs, vec![1, 2]);
    }

    #[tokio::test]
    async fn test_project_workflow_instructions_crud() {
        let db = test_db();
        let ts = now();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "P".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "fast-develop-software".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        // Nothing set yet.
        assert!(
            db.list_project_workflow_instructions("p1")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.get_project_workflow_instruction("p1", "fast-develop-software", "in_progress")
                .await
                .unwrap()
                .is_none()
        );

        // Insert.
        let row = db
            .upsert_project_workflow_instruction(
                "p1",
                "fast-develop-software",
                "in_progress",
                "Commit to master and push.",
            )
            .await
            .unwrap();
        assert!(row.is_some());
        assert_eq!(
            db.get_project_workflow_instruction("p1", "fast-develop-software", "in_progress")
                .await
                .unwrap()
                .as_deref(),
            Some("Commit to master and push."),
        );

        // Update.
        db.upsert_project_workflow_instruction(
            "p1",
            "fast-develop-software",
            "in_progress",
            "Push to staging instead.",
        )
        .await
        .unwrap();
        assert_eq!(
            db.get_project_workflow_instruction("p1", "fast-develop-software", "in_progress")
                .await
                .unwrap()
                .as_deref(),
            Some("Push to staging instead."),
        );

        // Empty input clears the row rather than storing whitespace.
        let cleared = db
            .upsert_project_workflow_instruction(
                "p1",
                "fast-develop-software",
                "in_progress",
                "  \n\t  ",
            )
            .await
            .unwrap();
        assert!(cleared.is_none());
        assert!(
            db.get_project_workflow_instruction("p1", "fast-develop-software", "in_progress")
                .await
                .unwrap()
                .is_none()
        );

        // Cascade on project delete.
        db.upsert_project_workflow_instruction(
            "p1",
            "fast-develop-software",
            "in_progress",
            "Anything.",
        )
        .await
        .unwrap();
        db.delete_project_cascade("p1").await.unwrap();
        // After delete the table should be empty for that project — the
        // FK CASCADE drops the row.
        assert!(
            db.list_project_workflow_instructions("p1")
                .await
                .unwrap()
                .is_empty()
        );
    }

    // ── Usage events ─────────────────────────────────────────────────

    /// Standard folder → project → card → session chain so usage rows
    /// have a valid FK target (and project/card attribution is derivable
    /// via the session row, not denormalized onto usage_events).
    async fn seed_usage_session(db: &Db, session_id: &str) {
        let ts = now();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "Project".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
        db.create_card(NewCard {
            id: "c1".into(),
            project_id: "p1".into(),
            title: "Card".into(),
            description: "".into(),
            step: "backlog".into(),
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
        db.create_session(NewSession {
            id: session_id.into(),
            name: "Session".into(),
            folder_id: "f1".into(),
            project_id: Some("p1".into()),
            card_id: Some("c1".into()),
            is_worker: true,
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    /// The real capture path: a `ProviderEvent::Usage` flowing through
    /// `emit_event` must land both as an `agent-usage` event AND a mirrored
    /// `usage_events` row linked back to that event, with turn_seq assigned.
    #[tokio::test]
    async fn usage_events_captured_via_emit_event() {
        use crate::provider::agent::emit_event;
        use crate::provider::stream::ProviderEvent;
        use crate::ws::broadcaster::Broadcaster;

        let db = test_db();
        seed_usage_session(&db, "s1").await;
        let broadcaster = Broadcaster::new();

        for _ in 0..2 {
            emit_event(
                &db,
                &broadcaster,
                "s1",
                ProviderEvent::Usage {
                    input_tokens: 100,
                    output_tokens: 20,
                    cache_read_tokens: 5,
                    cache_creation_tokens: 3,
                    total_tokens: 128,
                    context_tokens: 108,
                    model: Some("claude:claude-opus-4-8".into()),
                    turn_seq: None,
                },
            )
            .await;
        }

        let rows = db.usage_events_for_session("s1").await.unwrap();
        assert_eq!(rows.len(), 2, "two turns must mirror two usage rows");
        assert_eq!(rows[0].input_tokens, 100);
        assert_eq!(rows[0].output_tokens, 20);
        assert_eq!(rows[0].cache_read_tokens, 5);
        assert_eq!(rows[0].cache_creation_tokens, 3);
        assert_eq!(rows[0].total_tokens, 128);
        assert_eq!(rows[0].context_tokens, 108);
        assert_eq!(rows[0].model.as_deref(), Some("claude:claude-opus-4-8"));
        // turn_seq is auto-assigned per session: 1, 2, …
        assert_eq!(rows[0].turn_seq, Some(1));
        assert_eq!(rows[1].turn_seq, Some(2));
        // Each row back-links to its originating agent-usage event.
        let event_id = rows[0].event_id.clone().expect("event_id linked");
        let ev = db
            .get_event(&event_id)
            .await
            .unwrap()
            .expect("event exists");
        assert_eq!(ev.kind, "agent-usage");
    }

    /// CRUD query helpers: rows are queryable by session and by inclusive
    /// time range, and a query for one session never leaks another's rows.
    #[tokio::test]
    async fn usage_events_query_by_session_and_time_range() {
        let db = test_db();
        seed_usage_session(&db, "s1").await;
        // A second session in the same project to prove isolation.
        db.create_session(NewSession {
            id: "s2".into(),
            name: "Other".into(),
            folder_id: "f1".into(),
            project_id: Some("p1".into()),
            card_id: Some("c1".into()),
            is_worker: true,
            created_at: now(),
            last_activity: now(),
            ..Default::default()
        })
        .await
        .unwrap();

        // Five usage rows on s1 at distinct, increasing timestamps.
        for i in 0..5i64 {
            db.record_usage_event(NewUsageEvent {
                id: format!("u{i}"),
                session_id: "s1".into(),
                event_id: None,
                turn_seq: None,
                ts: 1_000 + i * 10,
                input_tokens: 10 * (i + 1),
                output_tokens: i + 1,
                ..Default::default()
            })
            .await
            .unwrap();
        }
        // One row on s2 inside s1's time window — must not leak.
        db.record_usage_event(NewUsageEvent {
            id: "v0".into(),
            session_id: "s2".into(),
            event_id: None,
            turn_seq: None,
            ts: 1_020,
            input_tokens: 999,
            ..Default::default()
        })
        .await
        .unwrap();

        // By session: all five, oldest-first, isolated from s2.
        let all = db.usage_events_for_session("s1").await.unwrap();
        assert_eq!(all.len(), 5);
        assert_eq!(all[0].ts, 1_000);
        assert_eq!(all[4].ts, 1_040);
        assert!(all.iter().all(|r| r.session_id == "s1"));

        // By time range: inclusive on both ends — ts in [1_010, 1_030].
        let window = db
            .usage_events_for_session_in_range("s1", 1_010, 1_030)
            .await
            .unwrap();
        let tss: Vec<i64> = window.iter().map(|r| r.ts).collect();
        assert_eq!(tss, vec![1_010, 1_020, 1_030]);

        // s2's row at ts=1_020 stays out of s1's range query.
        assert!(window.iter().all(|r| r.session_id == "s1"));
        let s2 = db.usage_events_for_session("s2").await.unwrap();
        assert_eq!(s2.len(), 1);
        assert_eq!(s2[0].input_tokens, 999);
    }

    /// Claude accounts: CRUD round-trip, per-account usage attribution, and
    /// delete orphan-nulling its usage rows while reporting the config dir.
    #[tokio::test]
    async fn claude_accounts_crud_and_usage_attribution() {
        let db = test_db();
        seed_usage_session(&db, "s1").await; // satisfies the usage FK

        let acct = db
            .create_claude_account(NewClaudeAccount {
                id: "acc1".into(),
                name: "Work".into(),
                kind: "oauth_token".into(),
                credential: "tok-secret".into(),
                config_dir: Some("/tmp/peck/acc1".into()),
                budget_window_hours: Some(5),
                budget_limit_usd: Some(10.0),
                budget_limit_tokens: None,
                warn_threshold: 0.75,
                critical_threshold: 0.90,
                created_at: 1_000,
                updated_at: 1_000,
                refresh_token: None,
                token_expires_at: None,
            })
            .await
            .unwrap();
        assert_eq!(acct.name, "Work");

        // Listed and fetchable.
        assert_eq!(db.list_claude_accounts().await.unwrap().len(), 1);
        assert_eq!(
            db.get_claude_account("acc1").await.unwrap().unwrap().kind,
            "oauth_token"
        );

        // Two turns billed to the account, one unattributed (Default).
        for (i, acc) in [Some("acc1"), Some("acc1"), None].iter().enumerate() {
            db.record_usage_event(NewUsageEvent {
                id: format!("u{i}"),
                session_id: "s1".into(),
                ts: 5_000 + i as i64,
                total_tokens: 100,
                model: Some("claude-opus-4-8".into()),
                account_id: acc.map(str::to_string),
                ..Default::default()
            })
            .await
            .unwrap();
        }

        // Only the two attributed turns roll up to the account, grouped by model.
        let rows = db.account_usage_since("acc1", 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].turns, 2);
        assert_eq!(rows[0].total_tokens, 200);

        // Update: rename and clear the budget.
        let changed = db
            .update_claude_account(
                "acc1",
                ClaudeAccountChanges {
                    name: Some("Personal".into()),
                    budget_window_hours: Some(None),
                    budget_limit_usd: Some(None),
                    updated_at: Some(2_000),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(changed.name, "Personal");
        assert_eq!(changed.budget_window_hours, None);
        assert_eq!(changed.budget_limit_usd, None);
        // Credential left untouched when not supplied.
        assert_eq!(changed.credential, "tok-secret");

        // Delete returns the config dir and orphan-nulls the usage rows.
        let dir = db.delete_claude_account("acc1").await.unwrap().unwrap();
        assert_eq!(dir.as_deref(), Some("/tmp/peck/acc1"));
        assert!(db.get_claude_account("acc1").await.unwrap().is_none());
        assert!(db.account_usage_since("acc1", 0).await.unwrap().is_empty());
        // The usage rows themselves survive (now unattributed).
        assert_eq!(db.usage_events_for_session("s1").await.unwrap().len(), 3);

        // Deleting a missing account is a clean None, not an error.
        assert!(db.delete_claude_account("nope").await.unwrap().is_none());
    }

    // ── Session ownership ────────────────────────────────────────────

    async fn seed_user(db: &Db, id: &str) {
        let ts = now();
        db.create_user(NewUser {
            id: id.into(),
            username: id.into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts,
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn resolve_owner_uses_sole_user() {
        let db = test_db();
        seed_user(&db, "u1").await;
        // No parent session, single user -> that user (the backfill rule).
        assert_eq!(
            db.resolve_spawned_session_owner(None).await.as_deref(),
            Some("u1")
        );
        assert_eq!(
            db.resolve_spawned_session_owner_blocking(None).as_deref(),
            Some("u1")
        );
    }

    #[tokio::test]
    async fn resolve_owner_none_when_multiple_users() {
        let db = test_db();
        seed_user(&db, "u1").await;
        seed_user(&db, "u2").await;
        // Ambiguous -> unowned (NULL), per the documented multi-user policy.
        assert!(db.resolve_spawned_session_owner(None).await.is_none());
        assert!(db.resolve_spawned_session_owner_blocking(None).is_none());
    }

    #[tokio::test]
    async fn resolve_owner_inherits_parent_over_ambiguity() {
        let db = test_db();
        let ts = now();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        seed_user(&db, "u1").await;
        seed_user(&db, "u2").await;
        db.create_session(NewSession {
            id: "parent".into(),
            name: "parent".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            user_id: Some("u2".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        // Parent owner wins even when the sole-user fallback is ambiguous.
        assert_eq!(
            db.resolve_spawned_session_owner(Some("parent"))
                .await
                .as_deref(),
            Some("u2")
        );
        assert_eq!(
            db.resolve_spawned_session_owner_blocking(Some("parent"))
                .as_deref(),
            Some("u2")
        );
        // Unknown / unowned parent falls through to the ambiguous fallback.
        assert!(
            db.resolve_spawned_session_owner(Some("nope"))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn chat_style_session_stores_explicit_owner() {
        // Mirrors the authenticated create_session route: an explicit owner is
        // persisted and round-trips through get_session.
        let db = test_db();
        let ts = now();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        seed_user(&db, "u1").await;
        db.create_session(NewSession {
            id: "s1".into(),
            name: "chat".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            user_id: Some("u1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(
            db.get_session("s1")
                .await
                .unwrap()
                .unwrap()
                .user_id
                .as_deref(),
            Some("u1")
        );
    }

    #[tokio::test]
    async fn test_custom_workflow_crud_and_references() {
        let db = test_db();
        let ts = now();

        // Nothing yet.
        assert!(db.list_custom_workflows().await.unwrap().is_empty());
        assert!(db.get_custom_workflow("wf1").await.unwrap().is_none());

        let steps = vec![
            CustomWorkflowStepRow {
                workflow_id: "wf1".into(),
                position: 0,
                step: "backlog".into(),
                instructions: "".into(),
            },
            CustomWorkflowStepRow {
                workflow_id: "wf1".into(),
                position: 1,
                step: "in_progress".into(),
                instructions: "Do the thing.".into(),
            },
            CustomWorkflowStepRow {
                workflow_id: "wf1".into(),
                position: 2,
                step: "done".into(),
                instructions: "".into(),
            },
        ];
        let created = db
            .create_custom_workflow(
                CustomWorkflowRow {
                    id: "wf1".into(),
                    name: "My Flow".into(),
                    description: "a flow".into(),
                    priority: 1000,
                    created_at: ts.clone(),
                    updated_at: ts.clone(),
                },
                steps,
            )
            .await
            .unwrap();
        assert_eq!(created.steps.len(), 3);

        let listed = db.list_custom_workflows().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].row.name, "My Flow");

        // No references yet: safe to delete (but we exercise update first).
        let updated_steps = vec![
            CustomWorkflowStepRow {
                workflow_id: "wf1".into(),
                position: 0,
                step: "backlog".into(),
                instructions: "".into(),
            },
            CustomWorkflowStepRow {
                workflow_id: "wf1".into(),
                position: 1,
                step: "review".into(),
                instructions: "Review it.".into(),
            },
            CustomWorkflowStepRow {
                workflow_id: "wf1".into(),
                position: 2,
                step: "done".into(),
                instructions: "".into(),
            },
        ];
        let updated = db
            .update_custom_workflow(
                "wf1",
                "My Flow v2".into(),
                "updated".into(),
                2000,
                updated_steps,
                now(),
            )
            .await
            .unwrap()
            .expect("update must find the row");
        assert_eq!(updated.row.name, "My Flow v2");
        assert_eq!(updated.steps[1].step, "review");

        // References: create a project pointing at wf1.
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "Uses wf1".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "wf1".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        let (refs, card_count) = db.custom_workflow_references("wf1").await.unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].project_id, "p1");
        assert_eq!(card_count, 0);

        // Delete anyway (route layer is what enforces the 409 block — the
        // DB method itself just deletes) and confirm the cascade removed
        // the steps too.
        assert!(db.delete_custom_workflow("wf1").await.unwrap());
        assert!(db.get_custom_workflow("wf1").await.unwrap().is_none());
        assert!(!db.delete_custom_workflow("wf1").await.unwrap());
    }

    // ── Migrations ───────────────────────────────────────────────────

    /// The 1786310002 migration renames the linux-app-manager plugin's
    /// stored rows to its new id, app-manager. Proven against a NON-EMPTY,
    /// file-backed DB through the real startup path: seed rows under the
    /// old id, un-mark the migration, and let `Db::open` re-run it — the
    /// way an existing install upgrades.
    #[tokio::test]
    async fn rename_linux_app_manager_migration_moves_plugin_rows() {
        use diesel::RunQueryDsl;

        const UNMARK: &str = "DELETE FROM __diesel_schema_migrations WHERE version = '1786310002'";
        let dir = tempfile::tempdir().unwrap();

        let db = Db::open(dir.path()).unwrap();
        db.plugin_store_put_blocking(
            "linux-app-manager",
            "targets",
            "t1",
            r#"{"hostname":"example.com"}"#,
        )
        .unwrap();
        db.plugin_store_put_blocking("linux-app-manager", "jobs", "j1", r#"{"status":"ok"}"#)
            .unwrap();
        db.plugin_session_meta_set_blocking("sess1", "linux-app-manager", r#"{"k":1}"#)
            .unwrap();
        db.with_conn(|conn| {
            diesel::sql_query(UNMARK).execute(conn)?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);

        // Reopen: diesel re-runs the now-pending migration on non-empty tables.
        let db = Db::open(dir.path()).unwrap();
        assert!(
            db.plugin_store_get_blocking("linux-app-manager", "targets", "t1")
                .unwrap()
                .is_none(),
            "old id must hold nothing after the rename"
        );
        assert_eq!(
            db.plugin_store_get_blocking("app-manager", "targets", "t1")
                .unwrap()
                .as_deref(),
            Some(r#"{"hostname":"example.com"}"#)
        );
        assert_eq!(
            db.plugin_store_get_blocking("app-manager", "jobs", "j1")
                .unwrap()
                .as_deref(),
            Some(r#"{"status":"ok"}"#)
        );
        assert_eq!(
            db.plugin_session_meta_get_blocking("sess1", "app-manager")
                .unwrap()
                .as_deref(),
            Some(r#"{"k":1}"#)
        );
        assert!(
            db.plugin_session_meta_get_blocking("sess1", "linux-app-manager")
                .unwrap()
                .is_none()
        );

        // Guard: once app-manager has rows, a re-run must leave anything
        // still under the old id untouched (no merge, no clobber).
        db.plugin_store_put_blocking("linux-app-manager", "targets", "stale", r#"{"old":true}"#)
            .unwrap();
        db.with_conn(|conn| {
            diesel::sql_query(UNMARK).execute(conn)?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);

        let db = Db::open(dir.path()).unwrap();
        assert_eq!(
            db.plugin_store_get_blocking("linux-app-manager", "targets", "stale")
                .unwrap()
                .as_deref(),
            Some(r#"{"old":true}"#),
            "guard: old rows stay put when the new id already has data"
        );
        assert_eq!(
            db.plugin_store_get_blocking("app-manager", "targets", "t1")
                .unwrap()
                .as_deref(),
            Some(r#"{"hostname":"example.com"}"#)
        );
    }

    // ── saved multi-session views + child sessions ─────────────────

    async fn seed_user_folder_sessions(db: &Db, sessions: &[(&str, Option<&str>)]) {
        let ts = now();
        db.create_folder(NewFolder {
            id: "f".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        for u in ["u1", "u2"] {
            db.create_user(NewUser {
                id: u.into(),
                username: u.into(),
                email: None,
                password_hash: "h".into(),
                role: "user".into(),
                created_at: ts.clone(),
                updated_at: ts.clone(),
            })
            .await
            .unwrap();
        }
        for (i, (id, parent)) in sessions.iter().enumerate() {
            // Distinct, ordered created_at so child ordering is deterministic.
            let created = format!("2026-01-01T00:00:0{i}+00:00");
            db.create_session(NewSession {
                id: (*id).into(),
                name: (*id).into(),
                folder_id: "f".into(),
                created_at: created.clone(),
                last_activity: created,
                parent_session_id: parent.map(str::to_string),
                ..Default::default()
            })
            .await
            .unwrap();
        }
    }

    fn widget(
        id: &str,
        kind: crate::db::crud::WidgetKind,
        (x, y, w, h): (i32, i32, i32, i32),
        target: Option<&str>,
    ) -> crate::db::crud::ViewWidget {
        use crate::db::crud::WidgetKind;
        let pick = |k: WidgetKind| target.filter(|_| kind == k).map(str::to_string);
        crate::db::crud::ViewWidget {
            id: id.into(),
            kind,
            x,
            y,
            w,
            h,
            session_id: pick(WidgetKind::Session),
            terminal_id: pick(WidgetKind::Terminal),
            project_id: pick(WidgetKind::Project),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn dashboard_widgets_new_kinds_round_trip() {
        use crate::db::crud::{ViewWidget, WidgetKind::*, validate_widgets};
        let db = test_db();
        seed_user_folder_sessions(&db, &[("a", None)]).await;
        let ts = now();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "P".into(),
            context: "".into(),
            folder_id: "f".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
        db.create_card(NewCard {
            id: "c1".into(),
            project_id: "p1".into(),
            title: "Root card".into(),
            description: "".into(),
            step: "todo".into(),
            priority: 1,
            workflow: "task".into(),
            model: None,
            effort: None,
            blocked: false,
            block_reason: None,
            created_at: ts.clone(),
            updated_at: ts,
            system_prompt_name: None,
        })
        .await
        .unwrap();

        let at = |id: &str, kind, y| ViewWidget {
            id: id.into(),
            kind,
            x: 0,
            y,
            w: 12,
            h: 2,
            ..Default::default()
        };
        let mut widgets = vec![
            ViewWidget {
                body: Some("# Hi".into()),
                ..at("note", Note, 0)
            },
            ViewWidget {
                report_ref: Some("f/r.md".into()),
                ..at("rep", Report, 2)
            },
            ViewWidget {
                filters: Some(
                    serde_json::json!({"q": "build", "status": ["running", "failed"]})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                ..at("bg", Background, 4)
            },
            at("rt", Repeating, 6),
            ViewWidget {
                project_id: Some("p1".into()),
                ..at("todo", Todos, 8)
            },
            at("att", Attention, 10),
            ViewWidget {
                project_id: Some("p1".into()),
                ..at("rq", ReviewQueue, 12)
            },
            at("qual", ReviewQuality, 14),
            at("wk", Workers, 16),
            at("wt", Worktrees, 18),
            ViewWidget {
                project_id: Some("p1".into()),
                card_id: Some("c1".into()),
                ..at("dep", Dependencies, 20)
            },
            ViewWidget {
                project_id: Some("p1".into()),
                card_id: Some("gone".into()),
                ..at("dep2", Dependencies, 22)
            },
            ViewWidget {
                host_ref: Some("host-1".into()),
                ..at("ssh", SshActivity, 24)
            },
            at("ssh_all", SshActivity, 26),
            at("hosts", SshHosts, 28),
            ViewWidget {
                project_id: Some("p1".into()),
                filters: Some(
                    serde_json::json!({"failing": true, "review": []})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                ..at("prs", Prs, 30)
            },
            at("orch", Orchestrators, 32),
        ];
        assert!(validate_widgets(&widgets).is_ok());
        let (view, got) = db
            .create_session_view("u1", "Dash", widgets.clone())
            .await
            .unwrap();
        // A stale card ref is stored blank, like other refs.
        widgets[11].card_id = None;
        assert_eq!(got, widgets);
        let (_, again) = db.get_session_view("u1", &view.id).await.unwrap().unwrap();
        assert_eq!(again, widgets);

        // Wire: exactly the kind's fields, snake_case kinds, JSON round-trip.
        let wire = serde_json::to_value(&widgets).unwrap();
        assert_eq!(wire[0]["body"], "# Hi");
        assert!(wire[0].get("projectId").is_none());
        assert_eq!(wire[1]["reportRef"], "f/r.md");
        assert_eq!(
            wire[2].as_object().unwrap().len(),
            7,
            "background has no refs, only filters"
        );
        assert_eq!(wire[2]["filters"]["status"][1], "failed");
        assert!(wire[0].get("filters").is_none(), "note has no filters");
        assert_eq!(wire[3]["filters"], serde_json::Value::Null);
        assert_eq!(wire[5]["projectId"], serde_json::Value::Null);
        assert_eq!(wire[6]["kind"], "review_queue");
        assert_eq!(wire[10]["cardId"], "c1");
        assert_eq!(wire[12]["kind"], "ssh_activity");
        assert_eq!(wire[12]["hostRef"], "host-1");
        assert_eq!(wire[13]["hostRef"], serde_json::Value::Null);
        assert_eq!(wire[14]["kind"], "ssh_hosts");
        assert!(wire[14].get("hostRef").is_none(), "ssh_hosts has no ref");
        assert_eq!(wire[15]["kind"], "prs");
        assert_eq!(wire[15]["projectId"], "p1");
        assert_eq!(wire[15]["filters"]["failing"], true);
        assert_eq!(wire[16]["kind"], "orchestrators");
        assert!(
            wire[16].get("projectId").is_none(),
            "orchestrators has no ref"
        );
        let back: Vec<ViewWidget> = serde_json::from_value(wire).unwrap();
        assert_eq!(back, widgets);
        assert!(
            serde_json::from_value::<ViewWidget>(serde_json::json!({
                "id": "x", "kind": "bogus", "x": 0, "y": 0, "w": 1, "h": 2
            }))
            .is_err()
        );

        // Deleting the card blanks the ref (ON DELETE SET NULL).
        db.delete_card("c1").await.unwrap();
        let (_, after) = db.get_session_view("u1", &view.id).await.unwrap().unwrap();
        assert_eq!(after[10].card_id, None);
        assert_eq!(after[10].project_id.as_deref(), Some("p1"));

        // Per-kind field rules.
        let bad = |w: ViewWidget| validate_widgets(&[w]).is_err();
        assert!(bad(ViewWidget {
            host_ref: Some("h".into()),
            ..at("x", SshHosts, 0)
        }));
        assert!(bad(ViewWidget {
            project_id: Some("p1".into()),
            ..at("x", Orchestrators, 0)
        }));
        assert!(bad(ViewWidget {
            host_ref: Some("h".repeat(201)),
            ..at("x", SshActivity, 0)
        }));
        assert!(bad(ViewWidget {
            project_id: Some("p1".into()),
            ..at("x", Note, 0)
        }));
        assert!(bad(ViewWidget {
            body: Some("x".into()),
            ..at("x", Attention, 0)
        }));
        assert!(bad(ViewWidget {
            card_id: Some("c".into()),
            ..at("x", Dependencies, 0)
        }));
        assert!(bad(ViewWidget {
            body: Some("x".repeat(20_001)),
            ..at("x", Note, 0)
        }));
        assert!(!bad(ViewWidget {
            body: Some("x".repeat(20_000)),
            ..at("x", Note, 0)
        }));
        for r in ["noslash", "/f", "f/", "../x", "a/b/c"] {
            assert!(
                bad(ViewWidget {
                    report_ref: Some(r.into()),
                    ..at("x", Report, 0)
                }),
                "{r}"
            );
        }

        // Filters: only on kinds that have them, bounded per contract.
        let filt = |v: serde_json::Value| v.as_object().unwrap().clone();
        let with = |kind, v: serde_json::Value| ViewWidget {
            filters: Some(filt(v)),
            ..at("x", kind, 0)
        };
        let kinds = [
            Note,
            crate::db::crud::WidgetKind::Session,
            crate::db::crud::WidgetKind::Terminal,
            crate::db::crud::WidgetKind::Project,
            ReviewQuality,
        ];
        for kind in kinds {
            assert!(bad(with(kind, serde_json::json!({}))), "{kind:?}");
        }
        assert!(!bad(with(Todos, serde_json::json!({}))));
        let many: serde_json::Map<_, _> = (0..21)
            .map(|i| ("k".repeat(i + 1), serde_json::Value::Bool(true)))
            .collect();
        assert!(bad(with(Workers, serde_json::Value::Object(many))));
        for key in ["", "Q", "a-b", "k1", &"k".repeat(33)] {
            assert!(bad(with(Workers, serde_json::json!({ key: "v" }))), "{key}");
        }
        assert!(!bad(with(
            Workers,
            serde_json::json!({ "k".repeat(32): "v" })
        )));
        for v in [
            serde_json::json!(1),
            serde_json::json!(null),
            serde_json::json!({}),
            serde_json::json!([1]),
            serde_json::json!("x".repeat(201)),
            serde_json::json!(["x".repeat(201)]),
            serde_json::json!(vec!["a"; 51]),
        ] {
            assert!(bad(with(Workers, serde_json::json!({ "q": v }))));
        }
        assert!(!bad(with(
            Workers,
            serde_json::json!({ "q": "x".repeat(200), "m": vec!["a"; 50] })
        )));
        // 20 legal keys of 200-char lists still blow the 4096-byte cap.
        let big: serde_json::Map<_, _> = (0..20)
            .map(|i| ("k".repeat(i + 1), serde_json::json!(["x".repeat(200)])))
            .collect();
        assert!(bad(with(Workers, serde_json::Value::Object(big))));
    }

    #[tokio::test]
    async fn dashboard_widgets_migration_copies_view_widgets() {
        let db = test_db();
        seed_user_folder_sessions(&db, &[("a", None)]).await;
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(move |conn| {
            use crate::db::schema::{session_views, view_widgets, view_widgets_converted};
            use diesel::connection::SimpleConnection;
            use diesel::prelude::*;
            diesel::insert_into(session_views::table)
                .values(&SessionView {
                    id: "v1".into(),
                    user_id: "u1".into(),
                    name: "Old".into(),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                })
                .execute(conn)?;
            // A 0.1.81 widget row, written before the copy ran.
            diesel::insert_into(view_widgets::table)
                .values((
                    view_widgets::id.eq("w1"),
                    view_widgets::view_id.eq("v1"),
                    view_widgets::kind.eq("session"),
                    view_widgets::x.eq(0),
                    view_widgets::y.eq(0),
                    view_widgets::w.eq(6),
                    view_widgets::h.eq(8),
                    view_widgets::session_id.eq(Some("a")),
                ))
                .execute(conn)?;
            diesel::insert_into(view_widgets_converted::table)
                .values((
                    view_widgets_converted::view_id.eq("v1"),
                    view_widgets_converted::converted_at.eq(now),
                ))
                .execute(conn)?;
            // The migration is idempotent: re-running it on a DB that
            // already has the table just copies the rows.
            conn.batch_execute(include_str!(
                "../../migrations/1791700000_dashboard_widgets/up.sql"
            ))?;
            conn.batch_execute(include_str!(
                "../../migrations/1791700000_dashboard_widgets/up.sql"
            ))?;
            Ok(())
        })
        .await
        .unwrap();
        let (_, got) = db.get_session_view("u1", "v1").await.unwrap().unwrap();
        assert_eq!(
            got,
            vec![widget(
                "w1",
                crate::db::crud::WidgetKind::Session,
                (0, 0, 6, 8),
                Some("a")
            )]
        );
    }

    #[tokio::test]
    async fn session_views_widgets_round_trip_replace_and_target_delete() {
        use crate::db::crud::WidgetKind::{Project, Session, Terminal as Term};
        let db = test_db();
        seed_user_folder_sessions(&db, &[("a", None), ("b", None)]).await;
        for id in ["t1", "t2"] {
            let now = chrono::Utc::now().to_rfc3339();
            db.insert_terminal(Terminal {
                id: id.into(),
                user_id: "u1".into(),
                plugin_id: "ssh".into(),
                host_id: "h".into(),
                name: id.into(),
                host_label: "me@box:22".into(),
                tmux_session: format!("peck-{id}"),
                persistent: false,
                created_at: now.clone(),
                last_active_at: now,
                closed_at: None,
            })
            .await
            .unwrap();
        }
        let widgets = vec![
            widget("w1", Session, (0, 0, 6, 8), Some("a")),
            widget("w2", Term, (6, 0, 6, 8), Some("t1")),
            widget("w3", Term, (0, 8, 4, 6), Some("t2")),
            widget("w4", Project, (4, 8, 4, 6), Some("no-such-project")),
            widget("w5", Session, (8, 8, 4, 6), None),
        ];
        let (view, got) = db
            .create_session_view("u1", "Dash", widgets.clone())
            .await
            .unwrap();
        // A ref to a missing target is stored blank.
        let mut expected = widgets.clone();
        expected[3].project_id = None;
        assert_eq!(got, expected);
        assert_eq!(
            db.get_session_view("u1", &view.id)
                .await
                .unwrap()
                .unwrap()
                .1,
            expected
        );
        // Views are per-user: another user can neither see nor touch it.
        assert!(db.get_session_view("u2", &view.id).await.unwrap().is_none());
        assert!(db.list_session_views("u2").await.unwrap().is_empty());
        assert!(!db.delete_session_view("u2", &view.id).await.unwrap());

        // Wire shape: only the ref matching `kind`, always present.
        let wire = serde_json::to_value(&expected).unwrap();
        assert_eq!(wire[0]["sessionId"], "a");
        assert!(wire[0].get("terminalId").is_none());
        assert_eq!(wire[1]["terminalId"], "t1");
        assert_eq!(wire[3]["projectId"], serde_json::Value::Null);
        assert_eq!(wire[4]["sessionId"], serde_json::Value::Null);
        let back: Vec<crate::db::crud::ViewWidget> = serde_json::from_value(wire).unwrap();
        assert_eq!(back, expected);

        // Soft-close keeps the id; deleting a session or hard-deleting a
        // terminal blanks its widget instead of breaking the view.
        assert!(db.close_terminal("t1").await.unwrap());
        assert!(db.delete_session("a").await.unwrap());
        db.with_conn(|conn| {
            use crate::db::schema::terminals;
            use diesel::prelude::*;
            diesel::delete(terminals::table.find("t2"))
                .execute(conn)
                .map_err(Into::into)
        })
        .await
        .unwrap();
        let (_, after) = db.get_session_view("u1", &view.id).await.unwrap().unwrap();
        assert_eq!(after[0].session_id, None);
        assert_eq!(after[1].terminal_id.as_deref(), Some("t1"));
        assert_eq!(after[2].terminal_id, None);

        // Replace swaps every widget; rename sticks; an empty set stays empty.
        let replaced = vec![widget("x", Session, (0, 0, 12, 4), Some("b"))];
        let (view2, got) = db
            .update_session_view(
                "u1",
                &view.id,
                Some("Renamed".into()),
                Some(replaced.clone()),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(view2.name, "Renamed");
        assert_eq!(got, replaced);
        let (_, got) = db
            .update_session_view("u1", &view.id, None, Some(vec![]))
            .await
            .unwrap()
            .unwrap();
        assert!(got.is_empty());

        assert!(db.delete_session_view("u1", &view.id).await.unwrap());
        assert!(db.list_session_views("u1").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn session_views_legacy_tree_converts_to_widgets_once() {
        use crate::db::crud::{SplitDir, ViewLayout, WidgetKind};
        let db = test_db();
        seed_user_folder_sessions(&db, &[("a", None), ("b", None)]).await;
        let leaf = |s: &str| ViewLayout::Leaf {
            session_id: Some(s.into()),
            terminal_id: None,
        };
        let layout = ViewLayout::Split {
            dir: SplitDir::Row,
            children: vec![
                leaf("a"),
                ViewLayout::Split {
                    dir: SplitDir::Col,
                    children: vec![leaf("b"), empty_leaf()],
                    ratios: vec![2.0, 1.0],
                },
            ],
            ratios: vec![0.3, 0.7],
        };
        // A view as older releases saved it: nodes only, no widget rows.
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(move |conn| {
            use crate::db::schema::session_views;
            use diesel::prelude::*;
            diesel::insert_into(session_views::table)
                .values(&SessionView {
                    id: "v1".into(),
                    user_id: "u1".into(),
                    name: "Old".into(),
                    created_at: now.clone(),
                    updated_at: now,
                })
                .execute(conn)?;
            crate::db::crud::session_views_insert_layout(conn, "v1", None, 0, 1.0, &layout)
        })
        .await
        .unwrap();

        let (_, got) = db.get_session_view("u1", "v1").await.unwrap().unwrap();
        let rects: Vec<_> = got
            .iter()
            .map(|w| (w.kind, w.x, w.y, w.w, w.h, w.session_id.as_deref()))
            .collect();
        assert_eq!(
            rects,
            [
                (WidgetKind::Session, 0, 0, 4, 16, Some("a")),
                (WidgetKind::Session, 4, 0, 8, 11, Some("b")),
                (WidgetKind::Session, 4, 11, 8, 5, None),
            ]
        );
        assert!(crate::db::crud::validate_widgets(&got).is_ok());
        // Converted once: ids are stable across reads, nodes are kept.
        let (_, again) = db.get_session_view("u1", "v1").await.unwrap().unwrap();
        assert_eq!(again, got);
        let node_count: i64 = db
            .with_conn(|conn| {
                use crate::db::schema::session_view_nodes;
                use diesel::prelude::*;
                session_view_nodes::table
                    .count()
                    .get_result(conn)
                    .map_err(Into::into)
            })
            .await
            .unwrap();
        assert_eq!(node_count, 5, "legacy nodes are never deleted");
        // Emptying the converted view never resurrects the old tree.
        db.update_session_view("u1", "v1", None, Some(vec![]))
            .await
            .unwrap()
            .unwrap();
        let (_, after) = db.get_session_view("u1", "v1").await.unwrap().unwrap();
        assert!(after.is_empty());
    }

    #[test]
    fn view_widget_validation_limits() {
        use crate::db::crud::{WidgetKind::Session, validate_widgets};
        let ok = |v: &[crate::db::crud::ViewWidget]| validate_widgets(v).is_ok();
        assert!(ok(&[
            widget("a", Session, (0, 0, 6, 2), None),
            widget("b", Session, (6, 0, 6, 40), None),
        ]));
        assert!(
            !ok(&[widget("a", Session, (7, 0, 6, 2), None)]),
            "x + w > 12"
        );
        assert!(!ok(&[widget("a", Session, (0, 0, 6, 1), None)]), "h < 2");
        assert!(!ok(&[widget("a", Session, (0, -1, 6, 2), None)]), "y < 0");
        assert!(
            !ok(&[
                widget("a", Session, (0, 0, 6, 4), None),
                widget("b", Session, (5, 3, 6, 4), None),
            ]),
            "overlap"
        );
        assert!(
            !ok(&[
                widget("a", Session, (0, 0, 6, 2), None),
                widget("a", Session, (6, 0, 6, 2), None),
            ]),
            "duplicate id"
        );
        let mut two_refs = widget("a", Session, (0, 0, 6, 2), Some("s"));
        two_refs.project_id = Some("p".into());
        assert!(!ok(&[two_refs]), "never two refs");
        let many: Vec<_> = (0..25)
            .map(|i| widget(&i.to_string(), Session, (0, i * 2, 12, 2), None))
            .collect();
        assert!(!ok(&many), "max 24 widgets");
    }

    #[test]
    fn view_layout_validation_limits() {
        use crate::db::crud::{SplitDir, ViewLayout};
        let leaf = empty_leaf;
        let split = |children: Vec<ViewLayout>| ViewLayout::Split {
            dir: SplitDir::Row,
            ratios: vec![1.0; children.len()],
            children,
        };
        assert!(split(vec![leaf(), leaf()]).validate().is_ok());
        assert!(
            split(vec![leaf()]).validate().is_err(),
            "split needs 2 children"
        );
        let mut bad_ratios = split(vec![leaf(), leaf()]);
        if let ViewLayout::Split { ratios, .. } = &mut bad_ratios {
            ratios.pop();
        }
        assert!(bad_ratios.validate().is_err());
        assert!(split(vec![leaf(); 17]).validate().is_err(), "max 16 leaves");
        let mut deep = leaf();
        for _ in 0..8 {
            deep = split(vec![deep, leaf()]);
        }
        assert!(deep.validate().is_err(), "depth 9 rejected");
        assert!(crate::db::crud::validate_view_name("  ").is_err());
        assert!(crate::db::crud::validate_view_name(&"x".repeat(101)).is_err());
    }

    fn empty_leaf() -> crate::db::crud::ViewLayout {
        crate::db::crud::ViewLayout::Leaf {
            session_id: None,
            terminal_id: None,
        }
    }

    #[test]
    fn legacy_terminal_leaves_convert_to_terminal_widgets() {
        use crate::db::crud::{SplitDir, ViewLayout, WidgetKind};
        let term = |t: &str| ViewLayout::Leaf {
            session_id: None,
            terminal_id: Some(t.into()),
        };
        let layout = ViewLayout::Split {
            dir: SplitDir::Row,
            children: vec![empty_leaf(), term("t1"), term("t2")],
            ratios: vec![1.0; 3],
        };
        let got = layout.to_widgets();
        let rects: Vec<_> = got
            .iter()
            .map(|w| (w.kind, w.x, w.w, w.h, w.target()))
            .collect();
        assert_eq!(
            rects,
            [
                (WidgetKind::Session, 0, 4, 16, None),
                (WidgetKind::Terminal, 4, 4, 16, Some("t1")),
                (WidgetKind::Terminal, 8, 4, 16, Some("t2")),
            ]
        );
        // Too many panes for the grid falls back to a valid 6x8 flow.
        let wide = ViewLayout::Split {
            dir: SplitDir::Row,
            children: vec![empty_leaf(); 16],
            ratios: vec![1.0; 16],
        };
        let got = wide.to_widgets();
        assert_eq!(got.len(), 16);
        assert!(crate::db::crud::validate_widgets(&got).is_ok());
        assert_eq!((got[15].x, got[15].y, got[15].w, got[15].h), (6, 56, 6, 8));
    }

    #[tokio::test]
    async fn list_child_sessions_returns_children_oldest_first() {
        let db = test_db();
        seed_user_folder_sessions(
            &db,
            &[
                ("p", None),
                ("c1", Some("p")),
                ("other", None),
                ("c2", Some("p")),
            ],
        )
        .await;
        let ids: Vec<String> = db
            .list_child_sessions("p")
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, ["c1", "c2"]);
        assert!(db.list_child_sessions("c1").await.unwrap().is_empty());
    }
}
