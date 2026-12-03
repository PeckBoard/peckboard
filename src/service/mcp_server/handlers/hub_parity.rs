//! Compact MCP parity for the marketplace hubs.
//!
//! Each public tool groups one hub behind an action discriminator. Most
//! actions can use the same service functions as the HTTP routes with the
//! database and data directory already present in ToolCallContext.
//! Actions whose route needs the complete crate::AppState return a
//! validated _hub_action marker for the HTTP/confirmed-action dispatcher.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::service::{
    assistants,
    skills::{
        self, Actor, Kind, bundles, install_requests, memory_items, presets,
        versions::{self, DeleteOptions, UpdateInput},
    },
    teams,
};

use super::super::{McpToolDef, McpToolRegistry, ToolCallContext};

pub(crate) const HUB_TOOL_NAMES: &[&str] =
    &["skills_hub", "assistant_hub", "memory_hub", "team_hub"];

fn req<'a>(value: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("give {key}"))
}

fn opt<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn params(args: &Value) -> anyhow::Result<Value> {
    match args.get("params") {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::Object(value)) => Ok(Value::Object(value.clone())),
        Some(_) => anyhow::bail!("params must be an object"),
    }
}

fn decode<T: DeserializeOwned>(value: &Value, what: &str) -> anyhow::Result<T> {
    serde_json::from_value(value.clone()).map_err(|e| anyhow::anyhow!("invalid {what}: {e}"))
}

fn skill_err(e: skills::SkillError) -> anyhow::Error {
    anyhow::anyhow!(e.to_string())
}

fn team_err(e: teams::TeamError) -> anyhow::Error {
    anyhow::anyhow!("{} ({})", e.message, e.code)
}

fn team_changed(ctx: &ToolCallContext) {
    ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
        event_type: "team-update".into(),
        session_id: String::new(),
        data: json!({}),
    });
}

fn data_dir(ctx: &ToolCallContext) -> anyhow::Result<std::path::PathBuf> {
    ctx.data_dir
        .clone()
        .or_else(|| ctx.db.data_dir().map(std::path::Path::to_path_buf))
        .ok_or_else(|| anyhow::anyhow!("this tool needs Peckboard's data directory"))
}

async fn actor(ctx: &ToolCallContext) -> anyhow::Result<Actor> {
    Actor::for_session(&ctx.db, &ctx.session_id).await
}

async fn admin(ctx: &ToolCallContext) -> anyhow::Result<Actor> {
    let actor = actor(ctx).await?;
    if !actor.is_admin {
        anyhow::bail!("this hub action is available only to an admin");
    }
    Ok(actor)
}

async fn installed_id(ctx: &ToolCallContext, kind: Kind, selector: &str) -> anyhow::Result<String> {
    ctx.db
        .list_skills(kind)
        .await?
        .into_iter()
        .find(|row| row.id == selector || row.name.eq_ignore_ascii_case(selector))
        .map(|row| row.id)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no installed {} has id or name \"{selector}\"",
                kind.as_str()
            )
        })
}

async fn assistant_ref(
    ctx: &ToolCallContext,
    selector: &str,
) -> anyhow::Result<assistants::AssistantRef> {
    let id = ctx
        .db
        .list_assistants()
        .await?
        .into_iter()
        .find(|row| row.id == selector || row.name.eq_ignore_ascii_case(selector))
        .map(|row| row.id)
        .ok_or_else(|| anyhow::anyhow!("no assistant has id or name \"{selector}\""))?;
    assistants::resolve(&ctx.db, Some(&id))
        .await?
        .ok_or_else(|| anyhow::anyhow!("assistant \"{selector}\" has no usable session"))
}

fn hub_marker(tool: &str, action: &str, params: Value) -> Value {
    json!({
        "_hub_action": {
            "tool": tool,
            "action": action,
            "params": params,
        },
        "message": "This validated hub action needs the full application state and will be completed by the MCP route.",
    })
}
pub(crate) async fn apply_hub_action(
    state: std::sync::Arc<crate::state::AppState>,
    user_id: &str,
    marker: Value,
) -> Result<Value, String> {
    let tool = marker
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| "hub action has no tool".to_string())?;
    let action = marker
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "hub action has no action".to_string())?;
    let params = marker.get("params").cloned().unwrap_or_else(|| json!({}));
    let actor = Actor {
        user_id: Some(user_id.to_string()),
        is_admin: true,
    };
    let selector = req(&params, "assistant").ok().map(str::to_string);
    let resolve = async {
        let selector = selector.ok_or_else(|| "give assistant".to_string())?;
        let id = state
            .db
            .list_assistants()
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|row| row.id == selector || row.name.eq_ignore_ascii_case(&selector))
            .map(|row| row.id)
            .ok_or_else(|| format!("no assistant has id or name \"{selector}\""))?;
        assistants::resolve(&state.db, Some(&id))
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("assistant \"{selector}\" has no usable session"))
    };
    match (tool, action) {
        ("assistant_hub", "install") => {
            let input = decode::<bundles::InstallInput>(&params, "assistant install")
                .map_err(|e| e.to_string())?;
            bundles::install(&state, &actor, input, false)
                .await
                .map_err(|e| e.to_string())
        }
        ("assistant_hub", "update_assistant") => {
            let assistant = resolve.await?;
            let input =
                decode::<UpdateInput>(&params, "assistant update").map_err(|e| e.to_string())?;
            versions::apply(&state, &actor, &assistant, &input)
                .await
                .map_err(|e| e.to_string())
        }
        ("assistant_hub", "restore") => {
            let assistant = resolve.await?;
            let backup = req(&params, "backup").map_err(|e| e.to_string())?;
            versions::restore(&state, &actor, &assistant, backup)
                .await
                .map_err(|e| e.to_string())
        }
        ("assistant_hub", "delete_assistant") => {
            let assistant = resolve.await?;
            let options = decode::<DeleteOptions>(&params, "assistant delete options")
                .map_err(|e| e.to_string())?;
            crate::routes::assistants::apply_mcp_action(
                state,
                user_id,
                json!({
                    "action": "delete_with_options",
                    "assistant_id": assistant.assistant().id,
                    "options": {
                        "remove_skills": options.remove_skills,
                        "keep_memory": options.keep_memory,
                        "unpublish": options.unpublish,
                    },
                }),
            )
            .await
        }
        ("team_hub", "approve_request") => {
            let team = req(&params, "team").map_err(|e| e.to_string())?;
            let request = req(&params, "request").map_err(|e| e.to_string())?;
            let role = opt(&params, "role").unwrap_or("member");
            let result =
                teams::approve_request_as(&state.db, &state.config.data_dir, team, request, role)
                    .await;
            crate::service::website::requests::refresh_joins(&state).await;
            serde_json::to_value(result.map_err(|e| e.message)?).map_err(|e| e.to_string())
        }
        ("team_hub", "decline_request") => {
            let team = req(&params, "team").map_err(|e| e.to_string())?;
            let request = req(&params, "request").map_err(|e| e.to_string())?;
            let result =
                teams::reject_request(&state.db, &state.config.data_dir, team, request).await;
            crate::service::website::requests::refresh_joins(&state).await;
            result.map_err(|e| e.message)?;
            Ok(json!({ "declined": request }))
        }
        ("skills_hub", "accept_request") => {
            let id = req(&params, "request").map_err(|e| e.to_string())?;
            let answers =
                decode::<install_requests::BundleAnswers>(&params, "marketplace request answers")
                    .map_err(|e| e.to_string())?;
            install_requests::install_with_parts(&state, &actor, id, answers)
                .await
                .map_err(|e| e.to_string())
        }
        _ => Err(format!("unknown hub action {tool}/{action}")),
    }
}

impl McpToolRegistry {
    pub(crate) async fn handle_hub_tool(
        &self,
        tool: &str,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let action = req(&args, "action")?;
        let params = params(&args)?;
        match tool {
            "skills_hub" => self.handle_skills_hub(action, params, ctx).await,
            "assistant_hub" => self.handle_assistant_hub(action, params, ctx).await,
            "memory_hub" => self.handle_memory_hub(action, params, ctx).await,
            "team_hub" => self.handle_team_hub(action, params, ctx).await,
            _ => anyhow::bail!("unknown hub tool: {tool}"),
        }
    }

    async fn handle_skills_hub(
        &self,
        action: &str,
        params: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        if matches!(
            action,
            "requests" | "request" | "accept_request" | "decline_request"
        ) {
            let dir = data_dir(ctx)?;
            let actor = admin(ctx).await?;
            return match action {
                "requests" => install_requests::list(
                    &ctx.db,
                    &dir,
                    &actor,
                    params
                        .get("cached")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    Some(&ctx.broadcaster),
                    None,
                )
                .await
                .map_err(skill_err),
                "request" => {
                    install_requests::read(&ctx.db, &dir, &actor, req(&params, "request")?)
                        .await
                        .map_err(skill_err)
                }
                "accept_request" => {
                    req(&params, "request")?;
                    let _: install_requests::BundleAnswers =
                        decode(&params, "marketplace request answers")?;
                    Ok(hub_marker("skills_hub", action, params))
                }
                "decline_request" => {
                    let id = req(&params, "request")?;
                    install_requests::decline(&ctx.db, &dir, &actor, id, Some(&ctx.broadcaster))
                        .await
                        .map_err(skill_err)?;
                    Ok(json!({ "declined": id }))
                }
                _ => unreachable!(),
            };
        }
        if action == "set_enabled" {
            let actor = actor(ctx).await?;
            let id = installed_id(ctx, Kind::Skill, req(&params, "skill")?).await?;
            let enabled = params
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| anyhow::anyhow!("enabled must be true or false"))?;
            skills::set_enabled(&ctx.db, &actor, &id, enabled)
                .await
                .map_err(skill_err)?;
            return Ok(json!({ "id": id, "enabled": enabled }));
        }
        if matches!(
            action,
            "create_source" | "delete_source" | "set_source_team"
        ) {
            let actor = admin(ctx).await?;
            let dir = data_dir(ctx)?;
            return match action {
                "create_source" => {
                    let input = decode::<skills::SourceInput>(&params, "skill source")?;
                    Ok(serde_json::to_value(
                        skills::create_source(&ctx.db, &actor, input)
                            .await
                            .map_err(skill_err)?,
                    )?)
                }
                "delete_source" => {
                    let id = req(&params, "source")?;
                    skills::delete_source(&ctx.db, &dir, &actor, id)
                        .await
                        .map_err(skill_err)?;
                    Ok(json!({ "deleted": id }))
                }
                "set_source_team" => {
                    let team_id = params
                        .get("team_id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    Ok(serde_json::to_value(
                        skills::set_source_team(&ctx.db, &actor, req(&params, "source")?, team_id)
                            .await
                            .map_err(skill_err)?,
                    )?)
                }
                _ => unreachable!(),
            };
        }
        if action == "browse" {
            return match opt(&params, "kind").unwrap_or("skill") {
                "skill" => self.handle_skill_tool("skill_search", params, ctx).await,
                "assistant" => {
                    admin(ctx).await?;
                    presets::browse_filtered(
                        &ctx.db,
                        &data_dir(ctx)?,
                        opt(&params, "q"),
                        opt(&params, "source_id"),
                        opt(&params, "category"),
                        opt(&params, "works_with"),
                    )
                    .await
                    .map_err(skill_err)
                }
                "memory" => {
                    admin(ctx).await?;
                    memory_items::browse_filtered(
                        &ctx.db,
                        &data_dir(ctx)?,
                        opt(&params, "q"),
                        opt(&params, "source_id"),
                        opt(&params, "category"),
                        opt(&params, "works_with"),
                    )
                    .await
                    .map_err(skill_err)
                }
                other => anyhow::bail!("kind must be skill, assistant, or memory; got {other}"),
            };
        }
        let legacy = match action {
            "list" => "skill_list",
            "browse" => "skill_search",
            "get" => "skill_get",
            "create" => "skill_create",
            "update" => "skill_update",
            "delete" => "skill_delete",
            "install" => "skill_subscribe",
            "uninstall" => "skill_unsubscribe",
            "set_version" => "skill_set_version",
            "set_enabled" => "skill_set_enabled",
            "publish" => "skill_publish",
            "sources" => "skill_source_list",
            "sync_source" => "skill_source_sync",
            "fork" => "skill_fork",
            "sync_fork" => "skill_sync_fork",
            "history" => "skill_history",
            "diff" => "skill_diff",
            "merge_requests" => "skill_merge_request_list",
            "merge_request" => "skill_merge_request_get",
            "create_merge_request" => "skill_merge_request_create",
            "comment_merge_request" => "skill_merge_request_comment",
            "merge" => "skill_merge_request_merge",
            "close_merge_request" => "skill_merge_request_close",
            _ => anyhow::bail!("unknown skills_hub action: {action}"),
        };
        self.handle_skill_tool(legacy, params, ctx).await
    }

    async fn handle_assistant_hub(
        &self,
        action: &str,
        params: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        admin(ctx).await?;
        let dir = data_dir(ctx)?;
        match action {
            "list" => {
                Ok(json!({ "presets": presets::installed(&ctx.db).await.map_err(skill_err)? }))
            }
            "gallery" => Ok(json!({ "presets": presets::gallery(&ctx.db).await })),
            "browse" => presets::browse_filtered(
                &ctx.db,
                &dir,
                opt(&params, "q"),
                opt(&params, "source_id"),
                opt(&params, "category"),
                opt(&params, "works_with"),
            )
            .await
            .map_err(skill_err),
            "preview" => serde_json::to_value(
                presets::preview(
                    &ctx.db,
                    &dir,
                    req(&params, "source_id")?,
                    req(&params, "name")?,
                )
                .await
                .map_err(skill_err)?,
            )
            .map_err(Into::into),
            "create" => {
                let actor = actor(ctx).await?;
                let input = decode::<presets::PresetInput>(&params, "assistant preset")?;
                serde_json::to_value(
                    presets::create(&ctx.db, &actor, input)
                        .await
                        .map_err(skill_err)?,
                )
                .map_err(Into::into)
            }
            "update" => {
                let actor = actor(ctx).await?;
                let id = installed_id(ctx, Kind::Assistant, req(&params, "preset")?).await?;
                let input = decode::<presets::PresetInput>(&params, "assistant preset")?;
                serde_json::to_value(
                    presets::update(&ctx.db, &actor, &id, input)
                        .await
                        .map_err(skill_err)?,
                )
                .map_err(Into::into)
            }
            "delete" => {
                let actor = actor(ctx).await?;
                let id = installed_id(ctx, Kind::Assistant, req(&params, "preset")?).await?;
                presets::remove(&ctx.db, &actor, &id)
                    .await
                    .map_err(skill_err)?;
                Ok(json!({ "deleted": id }))
            }
            "add" => {
                let actor = actor(ctx).await?;
                serde_json::to_value(
                    presets::add(
                        &ctx.db,
                        &dir,
                        &actor,
                        req(&params, "source_id")?,
                        req(&params, "name")?,
                    )
                    .await
                    .map_err(skill_err)?,
                )
                .map_err(Into::into)
            }
            "share" => {
                let actor = actor(ctx).await?;
                let id = installed_id(ctx, Kind::Assistant, req(&params, "preset")?).await?;
                presets::share(
                    &ctx.db,
                    &dir,
                    &actor,
                    &id,
                    req(&params, "target_source_id")?,
                )
                .await
                .map_err(skill_err)
            }
            "install_plan" => serde_json::to_value(
                bundles::plan(
                    &ctx.db,
                    &dir,
                    opt(&params, "source_id"),
                    req(&params, "name")?,
                    opt(&params, "version"),
                )
                .await
                .map_err(skill_err)?,
            )
            .map_err(Into::into),
            "install" => {
                admin(ctx).await?;
                let _: bundles::InstallInput = decode(&params, "assistant install")?;
                Ok(hub_marker("assistant_hub", action, params))
            }
            "publish_plan" => {
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                bundles::publish_plan(&ctx.db, &assistant)
                    .await
                    .map_err(skill_err)
            }
            "publish_check" => {
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                let input = decode::<bundles::PublishInput>(&params, "assistant publish")?;
                bundles::check(&ctx.db, &dir, &assistant, &input)
                    .await
                    .map_err(skill_err)
            }
            "publish" => {
                let actor = actor(ctx).await?;
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                let input = decode::<bundles::PublishInput>(&params, "assistant publish")?;
                bundles::publish(&ctx.db, &dir, &actor, &assistant, &input)
                    .await
                    .map_err(|failure| {
                        anyhow::anyhow!(
                            "{}; already published: {}; problems: {}",
                            failure.error,
                            Value::Array(failure.published),
                            Value::Array(failure.problems)
                        )
                    })
            }
            "versions" => {
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                versions::view(&ctx.db, &dir, assistant.assistant())
                    .await
                    .map_err(skill_err)
            }
            "update_plan" => {
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                serde_json::to_value(
                    versions::update_plan(&ctx.db, &dir, &assistant, opt(&params, "version"))
                        .await
                        .map_err(skill_err)?,
                )
                .map_err(Into::into)
            }
            "update_assistant" => {
                admin(ctx).await?;
                assistant_ref(ctx, req(&params, "assistant")?).await?;
                let _: UpdateInput = decode(&params, "assistant update")?;
                Ok(hub_marker("assistant_hub", action, params))
            }
            "restore" => {
                admin(ctx).await?;
                assistant_ref(ctx, req(&params, "assistant")?).await?;
                req(&params, "backup")?;
                Ok(hub_marker("assistant_hub", action, params))
            }
            "unpublish" => {
                let actor = actor(ctx).await?;
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                let version = req(&params, "version")?;
                let source_id = req(&params, "source_id")?;
                let publication = ctx
                    .db
                    .assistant_publications(&assistant.assistant().id)
                    .await?
                    .into_iter()
                    .find(|p| {
                        p.version == version
                            && p.target_source_id == source_id
                            && !p.target_source_id.is_empty()
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!("this Peckboard did not publish that assistant version")
                    })?;
                versions::unpublish(
                    &ctx.db,
                    &dir,
                    &actor,
                    &publication.target_source_id,
                    Kind::Assistant,
                    &publication.preset_name,
                    &publication.version,
                )
                .await
                .map_err(skill_err)?;
                Ok(json!({ "unpublished": publication.version }))
            }
            "delete_plan" => {
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                serde_json::to_value(
                    versions::delete_plan(&ctx.db, assistant.assistant())
                        .await
                        .map_err(skill_err)?,
                )
                .map_err(Into::into)
            }
            "delete_assistant" => {
                admin(ctx).await?;
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                if assistant.assistant().is_default {
                    anyhow::bail!("the default assistant cannot be deleted");
                }
                let _: DeleteOptions = decode(&params, "assistant delete options")?;
                Ok(hub_marker("assistant_hub", action, params))
            }
            _ => anyhow::bail!("unknown assistant_hub action: {action}"),
        }
    }

    async fn handle_memory_hub(
        &self,
        action: &str,
        params: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        admin(ctx).await?;
        let dir = data_dir(ctx)?;
        match action {
            "list" => {
                Ok(json!({ "items": memory_items::installed(&ctx.db).await.map_err(skill_err)? }))
            }
            "get" => {
                let id = installed_id(ctx, Kind::Memory, req(&params, "item")?).await?;
                serde_json::to_value(memory_items::get(&ctx.db, &id).await.map_err(skill_err)?)
                    .map_err(Into::into)
            }
            "browse" => memory_items::browse_filtered(
                &ctx.db,
                &dir,
                opt(&params, "q"),
                opt(&params, "source_id"),
                opt(&params, "category"),
                opt(&params, "works_with"),
            )
            .await
            .map_err(skill_err),
            "create" => {
                let actor = actor(ctx).await?;
                let input = decode::<memory_items::MemoryItemInput>(&params, "memory item")?;
                serde_json::to_value(
                    memory_items::create(&ctx.db, &actor, input)
                        .await
                        .map_err(skill_err)?,
                )
                .map_err(Into::into)
            }
            "add" => {
                let actor = actor(ctx).await?;
                serde_json::to_value(
                    memory_items::add(
                        &ctx.db,
                        &dir,
                        &actor,
                        req(&params, "source_id")?,
                        req(&params, "name")?,
                    )
                    .await
                    .map_err(skill_err)?,
                )
                .map_err(Into::into)
            }
            "delete" => {
                let actor = actor(ctx).await?;
                let id = installed_id(ctx, Kind::Memory, req(&params, "item")?).await?;
                memory_items::remove(&ctx.db, &actor, &id)
                    .await
                    .map_err(skill_err)?;
                Ok(json!({ "deleted": id }))
            }
            "share" | "publish" => {
                let actor = actor(ctx).await?;
                let id = installed_id(ctx, Kind::Memory, req(&params, "item")?).await?;
                memory_items::share(
                    &ctx.db,
                    &dir,
                    &actor,
                    &id,
                    req(&params, "target_source_id")?,
                )
                .await
                .map_err(skill_err)
            }
            "export_preview" => {
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                Ok(json!({
                    "notes": memory_items::export_preview(&ctx.db, &assistant)
                        .await
                        .map_err(skill_err)?
                }))
            }
            "install" => {
                let id = installed_id(ctx, Kind::Memory, req(&params, "item")?).await?;
                let assistant = assistant_ref(ctx, req(&params, "assistant")?).await?;
                serde_json::to_value(
                    memory_items::install_into(&ctx.db, &id, &assistant)
                        .await
                        .map_err(skill_err)?,
                )
                .map_err(Into::into)
            }
            _ => anyhow::bail!("unknown memory_hub action: {action}"),
        }
    }

    async fn handle_team_hub(
        &self,
        action: &str,
        params: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        admin(ctx).await?;
        let dir = data_dir(ctx)?;
        match action {
            "browse_public" => teams::browse_public(opt(&params, "q"))
                .await
                .map_err(team_err),
            "list" => teams::overview(&ctx.db, &dir).await.map_err(team_err),
            "get" => serde_json::to_value(
                teams::get(&ctx.db, &dir, req(&params, "team")?)
                    .await
                    .map_err(team_err)?,
            )
            .map_err(Into::into),
            "refresh_all" => Ok(json!({
                "changed": teams::refresh_all(&ctx.db, &dir).await.map_err(team_err)?
            })),
            "refresh" => serde_json::to_value(
                teams::refresh(&ctx.db, &dir, req(&params, "team")?)
                    .await
                    .map_err(team_err)?,
            )
            .map_err(Into::into),
            "create" => serde_json::to_value(
                teams::create(&ctx.db, &dir, req(&params, "name")?, req(&params, "label")?)
                    .await
                    .map_err(team_err)?,
            )
            .map_err(Into::into),
            "preview_join" => teams::preview_invite(req(&params, "link")?)
                .await
                .map_err(team_err),
            "join" => serde_json::to_value(
                teams::request_join(&ctx.db, &dir, req(&params, "link")?, req(&params, "label")?)
                    .await
                    .map_err(team_err)?,
            )
            .map_err(Into::into),
            "forget" => {
                let id = req(&params, "team")?;
                teams::forget(&ctx.db, &dir, id).await.map_err(team_err)?;
                Ok(json!({ "forgot": id }))
            }
            "rename" => serde_json::to_value(
                teams::rename(&ctx.db, &dir, req(&params, "team")?, req(&params, "name")?)
                    .await
                    .map_err(team_err)?,
            )
            .map_err(Into::into),
            "leave" => serde_json::to_value(
                teams::leave(&ctx.db, &dir, req(&params, "team")?)
                    .await
                    .map_err(team_err)?,
            )
            .map_err(Into::into),
            "set_role" => serde_json::to_value(
                teams::set_role(
                    &ctx.db,
                    &dir,
                    req(&params, "team")?,
                    req(&params, "member")?,
                    req(&params, "role")?,
                )
                .await
                .map_err(team_err)?,
            )
            .map_err(Into::into),
            "remove_member" => serde_json::to_value(
                teams::remove_member(
                    &ctx.db,
                    &dir,
                    req(&params, "team")?,
                    req(&params, "member")?,
                )
                .await
                .map_err(team_err)?,
            )
            .map_err(Into::into),
            "transfer" => serde_json::to_value(
                teams::transfer(
                    &ctx.db,
                    &dir,
                    req(&params, "team")?,
                    req(&params, "member")?,
                )
                .await
                .map_err(team_err)?,
            )
            .map_err(Into::into),
            "list_invites" => teams::list_invites(&ctx.db, req(&params, "team")?)
                .await
                .map_err(team_err),
            "invite" => teams::create_invite(
                &ctx.db,
                &dir,
                req(&params, "team")?,
                params.get("days").and_then(Value::as_i64),
            )
            .await
            .map_err(team_err),
            "revoke_invite" => {
                teams::revoke_invite(
                    &ctx.db,
                    &dir,
                    req(&params, "team")?,
                    req(&params, "invite")?,
                )
                .await
                .map_err(team_err)?;
                Ok(json!({ "revoked": true }))
            }
            "list_requests" => teams::list_requests(&ctx.db, &dir, req(&params, "team")?)
                .await
                .map_err(team_err),
            "approve_request" => {
                let team = req(&params, "team")?;
                let request = req(&params, "request")?;
                let role = opt(&params, "role").unwrap_or("member");
                if !matches!(role, "member" | "admin") {
                    anyhow::bail!("role must be member or admin");
                }
                if role == "admin" {
                    return Ok(hub_marker("team_hub", action, params));
                }
                let result = teams::approve_request_as(&ctx.db, &dir, team, request, role)
                    .await
                    .map_err(team_err)?;
                crate::service::website::requests::join_answered(&dir, team, request);
                team_changed(ctx);
                serde_json::to_value(result).map_err(Into::into)
            }
            "decline_request" => {
                let team = req(&params, "team")?;
                let request = req(&params, "request")?;
                teams::reject_request(&ctx.db, &dir, team, request)
                    .await
                    .map_err(team_err)?;
                crate::service::website::requests::join_answered(&dir, team, request);
                team_changed(ctx);
                Ok(json!({ "declined": request }))
            }
            "get_listing" => serde_json::to_value(
                teams::get_listing(&ctx.db, &dir, req(&params, "team")?)
                    .await
                    .map_err(team_err)?,
            )
            .map_err(Into::into),
            "set_listing" => serde_json::to_value(
                teams::set_listing(
                    &ctx.db,
                    &dir,
                    req(&params, "team")?,
                    params
                        .get("listed")
                        .and_then(Value::as_bool)
                        .ok_or_else(|| anyhow::anyhow!("listed must be true or false"))?,
                    opt(&params, "name").unwrap_or_default(),
                    opt(&params, "description").unwrap_or_default(),
                )
                .await
                .map_err(team_err)?,
            )
            .map_err(Into::into),
            _ => anyhow::bail!("unknown team_hub action: {action}"),
        }
    }
}

pub(crate) fn tool_definitions() -> Vec<McpToolDef> {
    const SKILL_ACTIONS: &[&str] = &[
        "list",
        "browse",
        "get",
        "create",
        "update",
        "delete",
        "install",
        "uninstall",
        "set_version",
        "set_enabled",
        "publish",
        "requests",
        "request",
        "accept_request",
        "decline_request",
        "sources",
        "create_source",
        "delete_source",
        "set_source_team",
        "sync_source",
        "fork",
        "sync_fork",
        "history",
        "diff",
        "merge_requests",
        "merge_request",
        "create_merge_request",
        "comment_merge_request",
        "merge",
        "close_merge_request",
    ];
    let skills_description = "Browse and manage installed, team and public skills plus website install requests with one grouped tool. Read and direct actions run immediately. Confirmation-class actions such as install, publish, accepting a request, delete and merge wait for the user.";
    let assistant_description = "Browse assistant presets and bundles, install and publish them, and inspect or apply assistant versions and backups. Read actions run immediately. Confirmation-class actions including install, publish, update, restore, unpublish and delete wait for the user.";
    let memory_description = "Browse and manage reusable assistant memory items, preview an assistant's export, and install notes into an assistant. Read and direct actions run immediately. Confirmation-class add, delete, share and install actions wait for the user.";
    let team_description = "Read and manage teams, members, invitations, join requests and public listings. Read and direct actions run immediately. Confirmation-class forget, leave, role/member changes, transfer, invite revocation, and admin-level request approval actions wait for the user.";
    vec![
        super::hub_schemas::skills(SKILL_ACTIONS, skills_description),
        super::hub_schemas::assistant(assistant_description),
        super::hub_schemas::memory(memory_description),
        super::hub_schemas::team(team_description),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_definitions_are_complete_and_explain_confirmation() {
        let definitions = tool_definitions();
        assert_eq!(definitions.len(), HUB_TOOL_NAMES.len());
        for name in HUB_TOOL_NAMES {
            let definition = definitions.iter().find(|d| d.name == *name).unwrap();
            assert!(
                definition.description.contains("wait for the user"),
                "{name} does not explain confirmation"
            );
            assert_eq!(definition.input_schema["required"], json!(["action"]));
        }
    }
    async fn role_ctx(role: &str) -> (tempfile::TempDir, ToolCallContext) {
        use crate::db::models::{NewFolder, NewSession, NewUser};

        let db = std::sync::Arc::new(crate::db::Db::in_memory().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        db.create_user(NewUser {
            id: "user".into(),
            username: "user".into(),
            email: None,
            password_hash: "hash".into(),
            role: role.into(),
            created_at: now.clone(),
            updated_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_folder(NewFolder {
            id: "folder".into(),
            name: "folder".into(),
            path: dir.path().display().to_string(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "reader".into(),
            name: "reader".into(),
            folder_id: "folder".into(),
            created_at: now.clone(),
            last_activity: now,
            user_id: Some("user".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        let ctx = ToolCallContext {
            session_id: "reader".into(),
            project_id: None,
            card_id: None,
            folder_id: "folder".into(),
            db,
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: Some(dir.path().to_path_buf()),
            device_registry: None,
            background: None,
        };
        (dir, ctx)
    }

    async fn admin_ctx() -> (tempfile::TempDir, ToolCallContext) {
        role_ctx("admin").await
    }

    async fn list(tool: &str, ctx: &ToolCallContext) -> Value {
        McpToolRegistry::new()
            .handle_hub_tool(tool, json!({ "action": "list", "params": {} }), ctx)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn skills_hub_list_is_a_happy_read() {
        let (_dir, ctx) = admin_ctx().await;
        assert_eq!(list("skills_hub", &ctx).await["skills"], json!([]));
    }

    #[tokio::test]
    async fn assistant_hub_list_is_a_happy_read() {
        let (_dir, ctx) = admin_ctx().await;
        assert_eq!(list("assistant_hub", &ctx).await, json!({ "presets": [] }));
    }

    #[tokio::test]
    async fn memory_hub_list_is_a_happy_read() {
        let (_dir, ctx) = admin_ctx().await;
        assert_eq!(list("memory_hub", &ctx).await, json!({ "items": [] }));
    }

    #[tokio::test]
    async fn team_hub_list_is_a_happy_read() {
        let (_dir, ctx) = admin_ctx().await;
        assert_eq!(list("team_hub", &ctx).await["teams"], json!([]));
    }

    #[tokio::test]
    async fn assistant_and_memory_hubs_require_admin_for_reads_and_writes() {
        let (_dir, ctx) = role_ctx("member").await;
        let registry = McpToolRegistry::new();
        for (tool, action, params) in [
            ("assistant_hub", "list", json!({})),
            ("assistant_hub", "install", json!({})),
            ("memory_hub", "list", json!({})),
            ("memory_hub", "export_preview", json!({})),
            ("memory_hub", "install", json!({})),
            ("skills_hub", "browse", json!({ "kind": "assistant" })),
            ("skills_hub", "browse", json!({ "kind": "memory" })),
        ] {
            let error = registry
                .handle_hub_tool(tool, json!({ "action": action, "params": params }), &ctx)
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("only to an admin"),
                "{tool}/{action}: {error}"
            );
        }

        let skills = registry
            .handle_hub_tool(
                "skills_hub",
                json!({ "action": "browse", "params": { "kind": "skill" } }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(
            skills["items"]
                .as_array()
                .is_some_and(|items| { items.iter().all(|item| item["kind"] == "skill") })
        );
    }

    #[tokio::test]
    async fn skills_browse_accepts_every_catalog_kind() {
        let (_dir, ctx) = admin_ctx().await;
        let registry = McpToolRegistry::new();
        for kind in ["skill", "assistant", "memory"] {
            let result = registry
                .handle_hub_tool(
                    "skills_hub",
                    json!({
                        "action": "browse",
                        "params": {
                            "kind": kind,
                            "category": "productivity",
                            "works_with": "any"
                        }
                    }),
                    &ctx,
                )
                .await
                .unwrap();
            assert_eq!(result["items"], json!([]), "{kind}");
        }
        let error = registry
            .handle_hub_tool(
                "skills_hub",
                json!({ "action": "browse", "params": { "kind": "plugin" } }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("kind must be"));
    }

    #[tokio::test]
    async fn direct_team_request_actions_execute_instead_of_returning_markers() {
        let (_dir, ctx) = admin_ctx().await;
        let registry = McpToolRegistry::new();
        for action in ["approve_request", "decline_request"] {
            let error = registry
                .handle_hub_tool(
                    "team_hub",
                    json!({
                        "action": action,
                        "params": { "team": "missing", "request": "missing" }
                    }),
                    &ctx,
                )
                .await
                .unwrap_err();
            assert!(
                !error.to_string().contains("_hub_action"),
                "{action}: {error}"
            );
        }
    }

    #[tokio::test]
    async fn team_hub_writes_refresh_the_dashboard_before_returning() {
        use crate::service::website::{requests, runtime, snapshot};
        use peckboard_skills_hub::{Config, Hub, api};

        let hub_dir = tempfile::tempdir().unwrap();
        let mut config = Config::new("team.test", hub_dir.path().to_path_buf());
        config.new_key_pow_bits = 4;
        let hub = Hub::open(config).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, api::router(hub)).await.unwrap();
        });

        teams::TEST_HUB_URL
            .scope(hub_url, async {
                let (dir, ctx) = admin_ctx().await;
                let remote_access = crate::service::remote_access::RemoteAccess::new(
                    ctx.db.as_ref().clone(),
                    vec![0; 32],
                    dir.path(),
                    std::sync::Arc::new(crate::service::remote_access::relay::RelayBackend),
                );
                let state = crate::auth::middleware::tests::test_state_with(
                    dir.path(),
                    ctx.db.as_ref().clone(),
                    remote_access,
                );
                let registry = McpToolRegistry::new();
                let team = teams::create(&ctx.db, dir.path(), "Example", "Owner")
                    .await
                    .unwrap();
                let rt = runtime(dir.path());
                let mut dirty = rt.changes();
                let mut notifications = ctx.broadcaster.subscribe_all();

                for action in ["approve_request", "decline_request"] {
                    let invite = teams::create_invite(&ctx.db, dir.path(), &team.id, None)
                        .await
                        .unwrap();
                    let applicant_dir = tempfile::tempdir().unwrap();
                    let applicant_db = crate::db::Db::in_memory().unwrap();
                    teams::request_join(
                        &applicant_db,
                        applicant_dir.path(),
                        invite["link"].as_str().unwrap(),
                        "Applicant",
                    )
                    .await
                    .unwrap();
                    requests::refresh_joins(&state).await;

                    let before = snapshot::build(&state).await.unwrap();
                    let pending = &before.teams[0].requests;
                    assert_eq!(pending.len(), 1, "{action}");
                    dirty.mark_unchanged();
                    registry
                        .handle_tool_call(
                            "team_hub",
                            json!({
                                "action": action,
                                "params": { "team": team.id, "request": pending[0].request_id },
                            }),
                            &ctx,
                        )
                        .await
                        .unwrap();
                    assert!(dirty.has_changed().unwrap(), "{action}");
                    let after = snapshot::build(&state).await.unwrap();
                    assert!(after.teams[0].requests.is_empty(), "{action}");
                    assert_eq!(notifications.try_recv().unwrap().event_type, "team-update");
                }

                for listed in [true, false] {
                    let before = snapshot::build(&state).await.unwrap();
                    assert_ne!(before.teams[0].listed, listed);
                    dirty.mark_unchanged();
                    registry
                        .handle_tool_call(
                            "team_hub",
                            json!({
                                "action": "set_listing",
                                "params": {
                                    "team": team.id, "listed": listed, "name": "Example",
                                    "description": "A team for the dashboard test."
                                },
                            }),
                            &ctx,
                        )
                        .await
                        .unwrap();
                    assert!(dirty.has_changed().unwrap());
                    let after = snapshot::build(&state).await.unwrap();
                    assert_eq!(after.teams[0].listed, listed);
                }
            })
            .await;
    }

    #[test]
    fn app_state_marker_is_narrow_and_preserves_validated_work() {
        let marker = hub_marker(
            "assistant_hub",
            "install",
            json!({ "source_id": "public", "name": "researcher" }),
        );
        assert_eq!(marker["_hub_action"]["tool"], "assistant_hub");
        assert_eq!(marker["_hub_action"]["action"], "install");
        assert_eq!(marker["_hub_action"]["params"]["name"], "researcher");
        assert!(marker.get("_assistant_action").is_none());
    }
}
