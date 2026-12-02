use std::collections::HashSet;

use serde_json::{Value, json};

use crate::service::{assistants, skills::Kind};

use super::super::{McpToolRegistry, ToolCallContext};

impl McpToolRegistry {
    /// `assistant_list` — roster visible to a voice assistant.
    pub(crate) async fn handle_assistant_list(
        &self,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        voice_session_user(ctx).await?;
        let rows = ctx.db.list_assistants().await?;
        Ok(json!({
            "assistants": rows.into_iter().map(|a| json!({
                "id": a.id,
                "name": a.name,
                "job": a.job,
                "colour": a.color,
                "is_default": a.is_default,
                "audio_output_id": a.audio_output_id,
                "session_id": a.session_id,
            })).collect::<Vec<_>>(),
        }))
    }
    /// `audio_output_list` — speaker choices for voice assistants.
    pub(crate) async fn handle_audio_output_list(
        &self,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        voice_session_user(ctx).await?;
        let outputs = ctx.db.list_audio_outputs().await?;
        Ok(json!({"audio_outputs": outputs.into_iter().map(|o| json!({
            "id": o.id, "name": o.name, "kind": o.kind,
        })).collect::<Vec<_>>() }))
    }

    /// `assistant_create` — validate a new assistant and return route work.
    pub(crate) async fn handle_assistant_create(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        voice_session_user(ctx).await?;
        let name = required_string(&args, "name")?;
        let job = required_string(&args, "job")?;
        let skills = requested_skills(&ctx.db, &args).await?;
        let preset = match optional_string(&args, "preset")? {
            Some(name) => Some(installed_preset(&ctx.db, &name).await?),
            None => None,
        };
        let mut body = json!({ "name": name, "job": job });
        if let Some(colour) = optional_string(&args, "colour")? {
            body["color"] = colour.into();
        }
        if let Some(output) = requested_audio_output(&ctx.db, &args).await? {
            body["audio_output_id"] = output;
        }
        if let Some(preset) = preset {
            body["from_preset"] = preset;
        }
        Ok(json!({
            "_assistant_action": {
                "action": "create",
                "body": body,
                "skills": skills,
            },
            "message": "This provider returned assistant work to the MCP HTTP route. If it executes tools in-process, nothing changed.",
        }))
    }

    /// `assistant_update` — resolve one assistant, validate its patch, and
    /// return route work.
    pub(crate) async fn handle_assistant_update(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        voice_session_user(ctx).await?;
        let selector = required_string(&args, "assistant")?;
        let target = resolve_assistant(&ctx.db, &selector).await?;
        let mut body = serde_json::Map::new();
        for key in ["name", "job"] {
            if let Some(value) = optional_string(&args, key)? {
                body.insert(key.to_string(), value.into());
            }
        }
        if let Some(colour) = optional_string(&args, "colour")? {
            body.insert("color".into(), colour.into());
        }
        if let Some(output) = requested_audio_output(&ctx.db, &args).await? {
            body.insert("audio_output_id".into(), output);
        }
        let skills = requested_skills(&ctx.db, &args).await?;
        if body.is_empty() && skills.is_none() {
            anyhow::bail!("give at least one of name, job, colour, skills, or audio_output");
        }
        Ok(json!({
            "_assistant_action": {
                "action": "update",
                "assistant_id": target.id,
                "body": Value::Object(body),
                "skills": skills,
            },
            "message": "This provider returned assistant work to the MCP HTTP route. If it executes tools in-process, nothing changed.",
        }))
    }

    /// `assistant_delete` — resolve a non-default assistant and return route
    /// work. The voice action gate parks this before dispatch; validation is
    /// repeated here after confirmation in case the roster changed.
    pub(crate) async fn handle_assistant_delete(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        voice_session_user(ctx).await?;
        let selector = required_string(&args, "assistant")?;
        let target = resolve_assistant(&ctx.db, &selector).await?;
        if target.is_default {
            anyhow::bail!(
                "{} is the default assistant and cannot be deleted",
                target.name
            );
        }
        Ok(json!({
            "_assistant_action": {
                "action": "delete",
                "assistant_id": target.id,
            },
            "message": "This provider returned assistant work to the MCP HTTP route. If it executes tools in-process, nothing changed.",
        }))
    }
}

async fn voice_session_user(ctx: &ToolCallContext) -> anyhow::Result<String> {
    assistants::for_session(&ctx.db, &ctx.session_id)
        .await?
        .ok_or_else(|| {
            anyhow::anyhow!("assistant tools are only available to a voice assistant")
        })?;
    let session = ctx
        .db
        .get_session(&ctx.session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the calling voice session no longer exists"))?;
    session
        .user_id
        .ok_or_else(|| anyhow::anyhow!("the calling voice session has no owner"))
}

fn required_string(args: &Value, key: &str) -> anyhow::Result<String> {
    optional_string(args, key)?.ok_or_else(|| anyhow::anyhow!("give {key}"))
}

fn optional_string(args: &Value, key: &str) -> anyhow::Result<Option<String>> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    let value = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("{key} must be text"))?
        .trim();
    if value.is_empty() {
        anyhow::bail!("{key} must not be empty");
    }
    Ok(Some(value.to_string()))
}

async fn requested_skills(db: &crate::db::Db, args: &Value) -> anyhow::Result<Option<Vec<String>>> {
    let Some(value) = args.get("skills") else {
        return Ok(None);
    };
    let values = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("skills must be a list of installed skill names"))?;
    let installed = db.list_skills(Kind::Skill).await?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for value in values {
        let asked = value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("every skills entry must be a non-empty name"))?;
        let row = installed
            .iter()
            .find(|row| row.name.eq_ignore_ascii_case(asked))
            .ok_or_else(|| anyhow::anyhow!("no installed skill is named \"{asked}\""))?;
        if seen.insert(row.id.clone()) {
            out.push(row.name.clone());
        }
    }
    Ok(Some(out))
}

async fn installed_preset(db: &crate::db::Db, asked: &str) -> anyhow::Result<Value> {
    let row = db
        .list_skills(Kind::Assistant)
        .await?
        .into_iter()
        .find(|row| row.name.eq_ignore_ascii_case(asked))
        .ok_or_else(|| anyhow::anyhow!("no installed assistant preset is named \"{asked}\""))?;
    Ok(json!({
        "source_id": row.source_id,
        "name": row.name,
        "version": row.version,
    }))
}

pub(crate) async fn resolve_assistant(
    db: &crate::db::Db,
    selector: &str,
) -> anyhow::Result<crate::db::models::Assistant> {
    let rows = db.list_assistants().await?;
    rows.iter()
        .find(|row| row.id == selector)
        .or_else(|| {
            rows.iter()
                .find(|row| row.name.eq_ignore_ascii_case(selector))
        })
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no assistant has id or name \"{selector}\""))
}

async fn requested_audio_output(db: &crate::db::Db, args: &Value) -> anyhow::Result<Option<Value>> {
    let Some(selector) = optional_string(args, "audio_output")? else {
        return Ok(None);
    };
    if selector.eq_ignore_ascii_case("browser") {
        return Ok(Some(Value::Null));
    }
    let output = db
        .list_audio_outputs()
        .await?
        .into_iter()
        .find(|output| output.id == selector || output.name.eq_ignore_ascii_case(&selector))
        .ok_or_else(|| anyhow::anyhow!("no audio output has id or name \"{selector}\""))?;
    Ok(Some(Value::String(output.id)))
}
