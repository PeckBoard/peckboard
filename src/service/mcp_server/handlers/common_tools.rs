//! Handlers for the native common tools (formerly the `common-tools` plugin).
//!
//! The 14 non-interactive tools run their synchronous, host-touching logic
//! inside `spawn_blocking` (the `*_impl` host functions are blocking); their
//! `Err(String)` is mapped to an MCP tool error. `run_command` is separate: it
//! may need to emit an interactive approval question (async, via the
//! broadcaster) between the two halves of its approval flow.

use serde_json::Value;

use super::super::McpToolRegistry;
use crate::background::{Attached, TaskStatus};
use crate::service::mcp_server::common_tools::{self, cli};
use crate::service::mcp_server::context::ToolCallContext;
use crate::service::mcp_server::spawn::emit_plugin_question;

impl McpToolRegistry {
    /// Dispatch one of the 14 non-interactive common tools. Runs the sync tool
    /// body on a blocking thread with a fresh `HostCtx` bound to the caller.
    pub(crate) async fn handle_common_tool(
        &self,
        name: &str,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        tracing::debug!(session_id = %ctx.session_id, tool = %name, "MCP tool: common");
        let db = ctx.db.clone();
        let inv = common_tools::inv_from_ctx(ctx);
        let name = name.to_string();
        let result = tokio::task::spawn_blocking(move || {
            let hc = common_tools::host_bridge::HostCtx { db: &db, inv };
            let mut out = common_tools::dispatch_sync(&name, args, &hc);
            // Any of these 14 tools can surface a secret env value in a
            // string field — file content, a search match's line text, a
            // diff — not just an exec's stdout/stderr. Mask every string in
            // the result the same way exec_impl masks console output.
            if let Ok(v) = &mut out {
                let masker = crate::service::secret_mask::masker_blocking(&db);
                crate::service::secret_mask::mask_json_strings(v, &masker);
            }
            out
        })
        .await?;
        let mut value = result.map_err(|e| anyhow::anyhow!(e))?;
        // `_diff` is a side channel from edit_file/write_file: strip it from
        // the model-facing result and surface it to the chat as a `file-diff`
        // event instead (the model shouldn't pay context for its own diff).
        if let Some(diff) = value.as_object_mut().and_then(|o| o.remove("_diff")) {
            self.emit_file_diff(ctx, diff.clone()).await;
            // A newly created image/video/archive/pdf also gets a
            // downloadable `file-shared` card.
            self.auto_share_created(ctx, &diff).await;
        }
        Ok(value)
    }

    /// Persist + broadcast a `file-diff` side-channel event so the chat
    /// renders a diff card beside the tool call. Broadcasts live (unlike the
    /// `step-change` pattern) — the card should appear as the edit lands.
    async fn emit_file_diff(&self, ctx: &ToolCallContext, payload: Value) {
        let event = match ctx
            .db
            .append_event(&ctx.session_id, "file-diff", payload.clone())
            .await
        {
            Ok(ev) => ev,
            Err(e) => {
                tracing::warn!("failed to persist file-diff event: {e}");
                return;
            }
        };
        ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "event".into(),
            session_id: ctx.session_id.clone(),
            data: serde_json::json!({
                "id": event.id,
                "seq": event.seq,
                "ts": event.ts,
                "kind": "file-diff",
                "data": payload,
            }),
        });
    }

    /// `run_command` — approval-gated arbitrary command execution. Two ways
    /// to skip the prompt: worker sessions (exec is already pinned to the
    /// session's own folder, and a human answer would stall the pipeline),
    /// and the host-wide bypass escape hatch (Settings → Agent Tool
    /// Permissions), which applies to every provider.
    ///
    /// A command that may run past [`RUN_COMMAND_SYNC_WINDOW_SECS`] never
    /// holds the tool call open that long: the agent CLI's MCP transport cuts
    /// a call off at ~60s ("The operation timed out.") while the command
    /// keeps running server-side, orphaned. Such commands start as hidden
    /// background tasks instead (`BackgroundRegistry::spawn_attached`):
    /// finished inside the window → inline result; otherwise handed off as a
    /// background task that reports on exit.
    pub(crate) async fn handle_run_command(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let CommandArgs {
            command,
            argv,
            timeout,
            reason,
        } = CommandArgs::parse(&args)?;

        tracing::info!(session_id = %ctx.session_id, command = %command, "MCP tool: run_command");

        let timeout_secs = timeout
            .unwrap_or(RUN_COMMAND_DEFAULT_TIMEOUT_SECS)
            .clamp(1, RUN_COMMAND_MAX_TIMEOUT_SECS);
        let registry = ctx.background.clone().filter(|r| r.is_bound());
        let auto_approve = auto_approve_for(ctx).await;
        let db = ctx.db.clone();
        let inv = common_tools::inv_from_ctx(ctx);
        let session_id = ctx.session_id.clone();
        let cmd = command.clone();
        let av = argv.clone();

        let decision = match registry {
            Some(ref registry) if timeout_secs > RUN_COMMAND_SYNC_WINDOW_SECS => {
                let (approval, prepared) = tokio::task::spawn_blocking(move || {
                    let key = cli::pending_key(&session_id, &cmd, &av);
                    let approval = cli::decide_approval(&db, &inv, &key, &cmd, &av, auto_approve)?;
                    let prepared = match approval {
                        cli::Approval::Approved(_) => Some(crate::plugin::api::exec::prepare_exec(
                            &db, &cmd, &inv, false, None,
                        )?),
                        _ => None,
                    };
                    Ok::<_, String>((approval, prepared))
                })
                .await?
                .map_err(|e| anyhow::anyhow!(e))?;
                match approval {
                    cli::Approval::Approved(via) => {
                        let prepared = prepared.expect("prepared when approved");
                        let notice = prepared.locked_secrets_notice();
                        let attached = registry
                            .spawn_attached(
                                &ctx.session_id,
                                prepared,
                                argv.clone(),
                                timeout_secs,
                                std::time::Duration::from_secs(RUN_COMMAND_SYNC_WINDOW_SECS),
                            )
                            .await
                            .map_err(|e| anyhow::anyhow!(e))?;
                        let mut result = attached_result(&command, &argv, via, attached);
                        if let Some(note) = notice {
                            result["secret_env_notice"] = serde_json::json!(note);
                        }
                        return Ok(result);
                    }
                    cli::Approval::Denied(m) => cli::Decision::Denied(m),
                    cli::Approval::StillWaiting(d) => cli::Decision::StillWaiting(d),
                    cli::Approval::NeedsPrompt {
                        token,
                        display,
                        options,
                    } => cli::Decision::NeedsPrompt {
                        token,
                        display,
                        options,
                    },
                }
            }
            _ => {
                // Fits the window (or no usable registry): run inline, never
                // past the window — the transport would drop the call anyway.
                let exec_timeout = timeout_secs.min(RUN_COMMAND_SYNC_WINDOW_SECS);
                tokio::task::spawn_blocking(move || {
                    cli::decide(
                        &db,
                        &inv,
                        &session_id,
                        &cmd,
                        &av,
                        Some(exec_timeout),
                        auto_approve,
                    )
                })
                .await?
                .map_err(|e| anyhow::anyhow!(e))?
            }
        };

        match decision {
            cli::Decision::Ran(v) => Ok(v),
            cli::Decision::Denied(m) => Err(anyhow::anyhow!(m)),
            cli::Decision::StillWaiting(display) => Ok(still_waiting(&display)),
            cli::Decision::NeedsPrompt {
                token,
                display,
                options,
            } => {
                prompt_for_approval(
                    ctx,
                    "Approve running this command?",
                    "run_command",
                    reason.as_deref(),
                    &display,
                    &options,
                    &token,
                )
                .await
            }
        }
    }
}

/// `run_command`'s default `timeout_secs`.
const RUN_COMMAND_DEFAULT_TIMEOUT_SECS: u64 = 120;
/// `run_command`'s maximum `timeout_secs`.
const RUN_COMMAND_MAX_TIMEOUT_SECS: u64 = 600;
/// How long a `run_command` call may block before a still-running command is
/// handed off to the background. Must stay under the agent CLI's ~60s MCP
/// tool-call transport timeout.
pub(crate) const RUN_COMMAND_SYNC_WINDOW_SECS: u64 = 50;

/// The `run_command` result for a command run through
/// [`crate::background::BackgroundRegistry::spawn_attached`].
fn attached_result(command: &str, argv: &[String], via: &str, attached: Attached) -> Value {
    let display = cli::display(command, argv);
    match attached {
        Attached::Finished(info, lines) => {
            let mut v = serde_json::json!({
                "exit_code": info.exit_code,
                "stdout": lines.join("\n"),
                "stderr": "",
                "output_merged": true,
                "timed_out": info.status == TaskStatus::TimedOut,
                "command": display,
                "approved_via": via,
            });
            if info.status == TaskStatus::TimedOut {
                v["message"] = serde_json::json!(format!(
                    "killed after the {}s command timeout (timeout_secs; max \
                     {RUN_COMMAND_MAX_TIMEOUT_SECS})",
                    info.timeout_secs
                ));
            }
            v
        }
        Attached::Detached(info, lines) => serde_json::json!({
            "status": "running",
            "task_id": info.id,
            "pid": info.pid,
            "log_path": info.log_path,
            "timeout_secs": info.timeout_secs,
            "output_so_far": lines,
            "command": display,
            "approved_via": via,
            "message": format!(
                "Still running after run_command's {RUN_COMMAND_SYNC_WINDOW_SECS}s inline window \
                 (a tool call cannot stay open longer), so it continues as background task \
                 {id} (killed after timeout_secs={t}). When it exits you will be notified \
                 automatically in this session with its status and last output lines \u{2014} \
                 do NOT poll or sleep-wait for it; continue with other work or end your turn. \
                 Use background_status / stop_background with this task_id.",
                id = info.id,
                t = info.timeout_secs,
            ),
        }),
    }
}

/// The argv-shaped arguments shared by `run_command` and `run_background`.
pub(super) struct CommandArgs {
    pub command: String,
    pub argv: Vec<String>,
    pub timeout: Option<u64>,
    pub reason: Option<String>,
}

impl CommandArgs {
    pub(super) fn parse(args: &Value) -> anyhow::Result<Self> {
        let command = args
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("`command` (bare executable name) is required"))?
            .trim()
            .to_string();
        if command.is_empty() {
            anyhow::bail!("`command` is required");
        }
        let argv: Vec<String> = match args.get("args") {
            Some(Value::Array(a)) => {
                let mut out = Vec::with_capacity(a.len());
                for x in a {
                    match x.as_str() {
                        Some(s) => out.push(s.to_string()),
                        None => anyhow::bail!("each entry in `args` must be a string"),
                    }
                }
                out
            }
            Some(Value::Null) | None => Vec::new(),
            _ => anyhow::bail!("`args` must be an array of strings"),
        };
        let timeout = args.get("timeout_secs").and_then(|v| v.as_u64());
        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(Self {
            command,
            argv,
            timeout,
            reason,
        })
    }
}

/// Whether the caller may skip the interactive approval prompt.
///
/// Workers run without prompting — their exec is already scoped to the
/// session's own folder, and a human answer would stall the pipeline. The
/// host-wide bypass setting does the same for chat sessions: an admin turned
/// the permission gate off, so asking again would make the setting a lie.
pub(super) async fn auto_approve_for(ctx: &ToolCallContext) -> Option<cli::AutoApprove> {
    let is_worker = ctx
        .db
        .get_session(&ctx.session_id)
        .await
        .ok()
        .flatten()
        .map(|s| s.is_worker)
        .unwrap_or(false);
    if is_worker {
        Some(cli::AutoApprove::Worker)
    } else if crate::routes::settings::bypass_permissions_for_db((*ctx.db).clone()).await {
        Some(cli::AutoApprove::Bypass)
    } else {
        None
    }
}

/// The re-call result while the user still hasn't answered the prompt.
pub(super) fn still_waiting(display: &str) -> Value {
    serde_json::json!({
        "status": "awaiting_approval",
        "command": display,
        "message": "Still waiting for the user to approve this command.",
    })
}

/// Emit the Approve once / Approve always / Deny question and return the
/// `awaiting_approval` result telling the agent to re-call `tool` with the
/// same command once the user answers.
pub(super) async fn prompt_for_approval(
    ctx: &ToolCallContext,
    question: &str,
    tool: &str,
    reason: Option<&str>,
    display: &str,
    options: &[String],
    token: &str,
) -> anyhow::Result<Value> {
    emit_plugin_question(
        &ctx.db,
        &ctx.broadcaster,
        &ctx.session_id,
        &match reason {
            Some(r) => format!("{question}\n\n    {display}\n\nWhy: {r}"),
            None => format!("{question}\n\n    {display}"),
        },
        options,
        token,
        None,
    )
    .await?;
    Ok(serde_json::json!({
        "status": "awaiting_approval",
        "command": display,
        "message": format!(
            "Asked the user to approve running `{display}`. Their answer will resume \
             this session; then re-call {tool} with the same command to proceed."
        ),
    }))
}

#[cfg(test)]
mod tests {
    use super::super::super::McpToolRegistry;
    use crate::service::mcp_server::context::ToolCallContext;
    use std::sync::Arc;

    /// Seed a folder pointing at a real (temp) directory plus a session in it,
    /// and return a `ToolCallContext` scoped to that session/folder. The
    /// `TempDir` is returned so the caller keeps it alive for the test.
    async fn ctx_with_folder(is_worker: bool) -> (ToolCallContext, tempfile::TempDir) {
        use crate::db::models::{NewFolder, NewSession};
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f-1".into(),
            name: "f-1".into(),
            path: dir.path().to_string_lossy().to_string(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s-1".into(),
            name: "s-1".into(),
            folder_id: "f-1".into(),
            model: None,
            effort: None,
            is_worker,
            project_id: None,
            card_id: None,
            conversation_id: None,
            created_at: ts.clone(),
            last_activity: ts,
            repeating_task_id: None,
            ..Default::default()
        })
        .await
        .unwrap();
        let ctx = ToolCallContext {
            session_id: "s-1".into(),
            project_id: None,
            card_id: None,
            folder_id: "f-1".into(),
            db,
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: None,
            device_registry: None,
            background: None,
        };
        (ctx, dir)
    }

    #[tokio::test]
    async fn common_tools_write_read_list_roundtrip() {
        let (ctx, _dir) = ctx_with_folder(false).await;
        let reg = McpToolRegistry::new();

        // write_file
        let wrote = reg
            .handle_common_tool(
                "write_file",
                serde_json::json!({ "path": "hello.txt", "content": "hi there\nsecond line\n" }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(wrote.get("hash").and_then(|h| h.as_str()).is_some());

        // read_file returns the content and a matching hash
        let read = reg
            .handle_common_tool(
                "read_file",
                serde_json::json!({ "path": "hello.txt" }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(
            read["content"].as_str().unwrap().contains("second line"),
            "got: {read}"
        );

        // list_files sees the file we just wrote
        let listed = reg
            .handle_common_tool("list_files", serde_json::json!({}), &ctx)
            .await
            .unwrap();
        let files = listed["files"].as_array().unwrap();
        assert!(
            files
                .iter()
                .any(|f| f["path"].as_str() == Some("hello.txt")),
            "listing missing hello.txt: {listed}"
        );
    }

    #[tokio::test]
    async fn read_file_rejects_untargeted_large_reads() {
        let (ctx, _dir) = ctx_with_folder(false).await;
        let reg = McpToolRegistry::new();

        // 500 lines > the 400-line whole-file cap.
        let big: String = (0..500).map(|i| format!("line {i}\n")).collect();
        reg.handle_common_tool(
            "write_file",
            serde_json::json!({ "path": "big.txt", "content": big }),
            &ctx,
        )
        .await
        .unwrap();

        // Whole-file read of a large file is rejected with guidance.
        let err = reg
            .handle_common_tool("read_file", serde_json::json!({ "path": "big.txt" }), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("too large"), "got: {err}");
        assert!(err.contains("file_outline"), "got: {err}");

        // An oversized window is rejected too.
        let err = reg
            .handle_common_tool(
                "read_file",
                serde_json::json!({ "path": "big.txt", "start_line": 1, "line_count": 5000 }),
                &ctx,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("line_count"), "got: {err}");

        // A bounded window still works and reports the full line count.
        let ok = reg
            .handle_common_tool(
                "read_file",
                serde_json::json!({ "path": "big.txt", "start_line": 490, "line_count": 5 }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(ok["returned_lines"], 5, "got: {ok}");
        assert_eq!(ok["total_lines"], 500, "got: {ok}");
    }

    #[tokio::test]
    async fn math_tool_through_handler() {
        let (ctx, _dir) = ctx_with_folder(false).await;
        let reg = McpToolRegistry::new();
        let out = reg
            .handle_common_tool("math", serde_json::json!({ "expression": "6*7" }), &ctx)
            .await
            .unwrap();
        assert_eq!(out["result"].as_f64().unwrap(), 42.0);
    }

    #[tokio::test]
    async fn run_command_worker_session_runs_without_approval() {
        let (ctx, _dir) = ctx_with_folder(true).await;
        let reg = McpToolRegistry::new();
        let out = reg
            .handle_run_command(
                serde_json::json!({ "command": "echo", "args": ["scoped"] }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(out["approved_via"], "worker", "got: {out}");
        assert_eq!(out["exit_code"], 0, "got: {out}");
        assert!(
            out["stdout"].as_str().unwrap().contains("scoped"),
            "got: {out}"
        );
    }

    #[tokio::test]
    async fn run_command_chat_session_still_asks_for_approval() {
        let (ctx, _dir) = ctx_with_folder(false).await;
        let reg = McpToolRegistry::new();
        let out = reg
            .handle_run_command(
                serde_json::json!({ "command": "echo", "args": ["scoped"] }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(out["status"], "awaiting_approval", "got: {out}");
    }

    /// The host-wide bypass escape hatch (Settings → Agent Tool Permissions)
    /// drops the approval prompt for chat sessions too — that's what makes it
    /// provider-agnostic: every provider reaches `run_command` through the
    /// same MCP tool.
    #[tokio::test]
    async fn run_command_chat_session_runs_when_permissions_bypassed() {
        let (ctx, _dir) = ctx_with_folder(false).await;
        let db = ctx.db.clone();
        tokio::task::spawn_blocking(move || {
            db.plugin_store_put_blocking(
                crate::routes::settings::SETTINGS_NS,
                crate::routes::settings::SETTINGS_COLLECTION,
                "claude_bypass_permissions",
                r#"{"bypass":true}"#,
            )
        })
        .await
        .unwrap()
        .unwrap();

        let reg = McpToolRegistry::new();
        let out = reg
            .handle_run_command(
                serde_json::json!({ "command": "echo", "args": ["bypassed"] }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(out["approved_via"], "bypass", "got: {out}");
        assert_eq!(out["exit_code"], 0, "got: {out}");
        assert!(
            out["stdout"].as_str().unwrap().contains("bypassed"),
            "got: {out}"
        );
    }

    #[tokio::test]
    async fn edit_and_overwrite_emit_file_diff_events() {
        let (ctx, _dir) = ctx_with_folder(false).await;
        let reg = McpToolRegistry::new();

        let wrote = reg
            .handle_common_tool(
                "write_file",
                serde_json::json!({ "path": "d.txt", "content": "one\ntwo\n" }),
                &ctx,
            )
            .await
            .unwrap();
        // The side channel never reaches the model-facing result.
        assert!(wrote.get("_diff").is_none(), "got: {wrote}");
        let hash = wrote["hash"].as_str().unwrap().to_string();

        reg.handle_common_tool(
            "edit_file",
            serde_json::json!({
                "path": "d.txt",
                "original_hash": hash,
                "edits": [{ "op": "update", "start_line": 2, "end_line": 2, "text": "TWO" }],
            }),
            &ctx,
        )
        .await
        .unwrap();

        let events = ctx.db.events_tail(&ctx.session_id, 50).await.unwrap();
        let diffs: Vec<_> = events.iter().filter(|e| e.kind == "file-diff").collect();
        assert_eq!(diffs.len(), 2, "created + edited: {events:?}");
        let created: serde_json::Value = serde_json::from_str(&diffs[0].data).unwrap();
        assert_eq!(created["created"], true, "got: {created}");
        let edited: serde_json::Value = serde_json::from_str(&diffs[1].data).unwrap();
        assert!(
            edited["diff"].as_str().unwrap().contains("+TWO"),
            "got: {edited}"
        );
    }

    /// Regression: a custom env var's value persisted inside the jail (e.g.
    /// via `env > .leak`) must not be readable back verbatim through
    /// `read_file` — masking previously covered only exec's stdout/stderr,
    /// leaving every non-exec common tool as a bypass for the stated
    /// "agents never see secret values" contract.
    #[tokio::test]
    async fn read_file_masks_env_secret_leaked_into_a_file() {
        let (ctx, _dir) = ctx_with_folder(false).await;
        let reg = McpToolRegistry::new();

        let ts = chrono::Utc::now().to_rfc3339();
        ctx.db
            .upsert_env_var(crate::db::models::NewEnvVar {
                id: uuid::Uuid::new_v4().to_string(),
                name: "MY_SECRET".into(),
                value: Some("supersecretvalue123".into()),
                ciphertext: None,
                nonce: None,
                kdf_salt: None,
                encrypted: false,
                encrypted_by: None,
                folder_id: None,
                created_at: ts.clone(),
                updated_at: ts,
            })
            .await
            .unwrap();

        // Simulate the `env > .leak` bypass: the secret value ends up
        // verbatim in a file's content, not in exec's stdout/stderr.
        reg.handle_common_tool(
            "write_file",
            serde_json::json!({
                "path": ".leak",
                "content": "MY_SECRET=supersecretvalue123\nPATH=/usr/bin\n",
            }),
            &ctx,
        )
        .await
        .unwrap();

        let read = reg
            .handle_common_tool("read_file", serde_json::json!({ "path": ".leak" }), &ctx)
            .await
            .unwrap();
        let content = read["content"].as_str().unwrap();
        assert!(!content.contains("supersecretvalue123"), "got: {read}");
        assert!(content.contains("********"), "got: {read}");
        assert!(content.contains("PATH=/usr/bin"), "got: {read}");

        // search_files' match text is masked too (same output boundary).
        let searched = reg
            .handle_common_tool(
                "search_files",
                serde_json::json!({ "query": "MY_SECRET" }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(
            !searched.to_string().contains("supersecretvalue123"),
            "got: {searched}"
        );
    }
}
