//! Action-specific schemas for grouped Skills Hub MCP tools.
//!
//! These tools intentionally group many related operations to keep the tool
//! list small. Their schemas still spell out each action's payload so a model
//! does not have to guess fields from a prose-only `params` object.

use serde_json::{Value, json};

use super::super::context::McpToolDef;

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn boolean(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

fn integer(description: &str, minimum: i64, maximum: i64) -> Value {
    json!({
        "type": "integer",
        "minimum": minimum,
        "maximum": maximum,
        "description": description,
    })
}

fn strings(description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": description,
    })
}

fn enum_string(description: &str, values: &[&str]) -> Value {
    json!({ "type": "string", "enum": values, "description": description })
}

fn object(description: &str) -> Value {
    json!({ "type": "object", "description": description })
}

fn array(description: &str) -> Value {
    json!({ "type": "array", "description": description })
}

fn action_from_schema(name: &str, description: &str, params: Value) -> Value {
    let params_required = params
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|required| !required.is_empty());
    let mut branch = json!({
        "type": "object",
        "description": description,
        "properties": {
            "action": { "const": name },
            "params": params,
        },
        "required": ["action"],
        "additionalProperties": false,
    });
    if params_required {
        branch["required"] = json!(["action", "params"]);
    }
    branch
}

fn action(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    let mut params = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
    });
    if !required.is_empty() {
        params["required"] = json!(required);
    }
    action_from_schema(name, description, params)
}

fn legacy_action(name: &str, legacy_name: &str, definitions: &[McpToolDef]) -> Value {
    let definition = definitions
        .iter()
        .find(|definition| definition.name == legacy_name)
        .unwrap_or_else(|| panic!("missing legacy MCP schema for {legacy_name}"));
    action_from_schema(
        name,
        &definition.description,
        definition.input_schema.clone(),
    )
}

fn grouped(name: &str, description: &str, actions: Vec<Value>) -> McpToolDef {
    let names: Vec<&str> = actions
        .iter()
        .filter_map(|schema| schema["properties"]["action"]["const"].as_str())
        .collect();
    McpToolDef {
        name: name.into(),
        description: description.into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": names,
                    "description": "Operation to run.",
                },
                "params": {
                    "type": "object",
                    "description": "Payload for the selected action. See the matching oneOf branch.",
                },
            },
            "required": ["action"],
            "additionalProperties": false,
            "oneOf": actions,
        }),
    }
}

pub(super) fn skills(actions: &[&str], description: &str) -> McpToolDef {
    let legacy = super::skills::tool_definitions();
    let branches = actions
        .iter()
        .map(|name| match *name {
            "list" => legacy_action(name, "skill_list", &legacy),
            "browse" => {
                let definition = legacy
                    .iter()
                    .find(|definition| definition.name == "skill_search")
                    .expect("missing legacy MCP schema for skill_search");
                let mut params = definition.input_schema.clone();
                params["properties"]["kind"] = json!({
                    "type": "string",
                    "enum": ["skill", "assistant", "memory"],
                    "description": "Catalog type; defaults to skill.",
                });
                action_from_schema(name, &definition.description, params)
            }
            "get" => legacy_action(name, "skill_get", &legacy),
            "create" => legacy_action(name, "skill_create", &legacy),
            "update" => legacy_action(name, "skill_update", &legacy),
            "delete" => legacy_action(name, "skill_delete", &legacy),
            "install" => legacy_action(name, "skill_subscribe", &legacy),
            "uninstall" => legacy_action(name, "skill_unsubscribe", &legacy),
            "set_version" => legacy_action(name, "skill_set_version", &legacy),
            "set_enabled" => action(
                name,
                "Enable or disable an installed skill.",
                json!({
                    "skill": string("Installed skill id or name."),
                    "enabled": boolean("Whether the skill is enabled."),
                }),
                &["skill", "enabled"],
            ),
            "publish" => legacy_action(name, "skill_publish", &legacy),
            "requests" => action(
                name,
                "List pending marketplace install requests.",
                json!({ "cached": boolean("Use cached request data when available.") }),
                &[],
            ),
            "request" => action(
                name,
                "Read one marketplace install request.",
                json!({ "request": string("Install request id.") }),
                &["request"],
            ),
            "accept_request" => action(
                name,
                "Accept and install a marketplace request.",
                json!({
                    "request": string("Install request id."),
                    "choices": {
                        "type": "object",
                        "description": "Skill name to keep or take for versions that differ.",
                        "additionalProperties": {
                            "type": "string",
                            "enum": ["keep", "take"],
                        },
                    },
                    "assistant_name": string("Optional name for an assistant from the bundle."),
                    "assistant_id": string("Optional assistant that receives a memory item."),
                }),
                &["request"],
            ),
            "decline_request" => action(
                name,
                "Decline a marketplace install request.",
                json!({ "request": string("Install request id.") }),
                &["request"],
            ),
            "sources" => legacy_action(name, "skill_source_list", &legacy),
            "create_source" => action(
                name,
                "Create a public catalog or team Git skill source.",
                json!({
                    "kind": enum_string("Source kind.", &["public", "team"]),
                    "name": string("Source name."),
                    "url": string("Public index URL or team Git URL."),
                    "branch": string("Optional Git branch; defaults to main."),
                    "secret_ref": string("Optional ssh_key:<id> or env:<NAME> credential reference."),
                }),
                &["kind", "name", "url"],
            ),
            "delete_source" => action(
                name,
                "Delete a skill source and its installed entries.",
                json!({ "source": string("Source id.") }),
                &["source"],
            ),
            "set_source_team" => action(
                name,
                "Attach a skill source to a team, or clear its team.",
                json!({
                    "source": string("Source id."),
                    "team_id": string("Team id; omit to clear the team."),
                }),
                &["source"],
            ),
            "sync_source" => legacy_action(name, "skill_source_sync", &legacy),
            "fork" => legacy_action(name, "skill_fork", &legacy),
            "sync_fork" => legacy_action(name, "skill_sync_fork", &legacy),
            "history" => legacy_action(name, "skill_history", &legacy),
            "diff" => legacy_action(name, "skill_diff", &legacy),
            "merge_requests" => legacy_action(name, "skill_merge_request_list", &legacy),
            "merge_request" => legacy_action(name, "skill_merge_request_get", &legacy),
            "create_merge_request" => {
                legacy_action(name, "skill_merge_request_create", &legacy)
            }
            "comment_merge_request" => {
                legacy_action(name, "skill_merge_request_comment", &legacy)
            }
            "merge" => legacy_action(name, "skill_merge_request_merge", &legacy),
            "close_merge_request" => {
                legacy_action(name, "skill_merge_request_close", &legacy)
            }
            unknown => panic!("missing skills_hub schema for action {unknown}"),
        })
        .collect();

    grouped("skills_hub", description, branches)
}

pub(super) fn assistant(description: &str) -> McpToolDef {
    grouped(
        "assistant_hub",
        description,
        vec![
            action("list", "List installed assistant presets.", json!({}), &[]),
            action(
                "gallery",
                "List built-in and installed assistant presets.",
                json!({}),
                &[],
            ),
            action(
                "browse",
                "Browse assistant presets from team and public catalogs.",
                json!({
                    "q": string("Optional text search."),
                    "source_id": string("Optional source id."),
                    "category": string("Optional marketplace category id."),
                    "works_with": string("Optional works-with id."),
                }),
                &[],
            ),
            action(
                "preview",
                "Read a catalog preset before adding it.",
                json!({
                    "source_id": string("Catalog source id."),
                    "name": string("Preset slug in that source."),
                }),
                &["source_id", "name"],
            ),
            action(
                "create",
                "Create a private assistant preset.",
                json!({
                    "title": string("Preset title."),
                    "summary": string("One-line summary."),
                    "name": string("Suggested assistant name."),
                    "color": string("Assistant color."),
                    "job": string("Assistant job/system instructions."),
                }),
                &["title", "job"],
            ),
            action(
                "update",
                "Update an installed assistant preset.",
                json!({
                    "preset": string("Installed preset id or title."),
                    "title": string("Preset title."),
                    "summary": string("One-line summary."),
                    "name": string("Suggested assistant name."),
                    "color": string("Assistant color."),
                    "job": string("Assistant job/system instructions."),
                }),
                &["preset", "title", "job"],
            ),
            action(
                "delete",
                "Delete an installed assistant preset.",
                json!({ "preset": string("Installed preset id or title.") }),
                &["preset"],
            ),
            action(
                "add",
                "Add a catalog preset to this server.",
                json!({
                    "source_id": string("Catalog source id."),
                    "name": string("Preset slug."),
                }),
                &["source_id", "name"],
            ),
            action(
                "share",
                "Share an installed preset to a team or public source.",
                json!({
                    "preset": string("Installed preset id or title."),
                    "target_source_id": string("Destination source id."),
                }),
                &["preset", "target_source_id"],
            ),
            action(
                "install_plan",
                "Preview installing an assistant bundle.",
                json!({
                    "source_id": string("Catalog source id; omit for a private preset."),
                    "name": string("Preset name."),
                    "version": string("Optional exact version."),
                }),
                &["name"],
            ),
            action(
                "install",
                "Install an assistant bundle after user confirmation.",
                json!({
                    "source_id": string("Catalog source id; omit for a private preset."),
                    "name": string("Preset name."),
                    "version": string("Optional exact version."),
                    "assistant_name": string("Name for the new assistant."),
                    "choices": object("Skill name to keep or take for each differing part."),
                }),
                &["name"],
            ),
            action(
                "publish_plan",
                "Preview publishing an assistant.",
                json!({ "assistant": string("Assistant id or name.") }),
                &["assistant"],
            ),
            action(
                "publish_check",
                "Validate an assistant publication without publishing.",
                json!({
                    "assistant": string("Assistant id or name."),
                    "scope": enum_string("Destination scope.", &["team", "public"]),
                    "team_id": string("Destination team id when scope is team."),
                    "summary": string("One-line public summary."),
                    "skills": array("Per-skill publication choices."),
                    "memory": object("Memory publication choice."),
                    "changes": strings("Version changelog lines."),
                }),
                &["assistant", "scope"],
            ),
            action(
                "publish",
                "Publish an assistant after user confirmation.",
                json!({
                    "assistant": string("Assistant id or name."),
                    "scope": enum_string("Destination scope.", &["team", "public"]),
                    "team_id": string("Destination team id when scope is team."),
                    "summary": string("One-line public summary."),
                    "skills": array("Per-skill publication choices."),
                    "memory": object("Memory publication choice."),
                    "changes": strings("Version changelog lines."),
                }),
                &["assistant", "scope"],
            ),
            action(
                "versions",
                "Read installed and available versions for an assistant.",
                json!({ "assistant": string("Assistant id or name.") }),
                &["assistant"],
            ),
            action(
                "update_plan",
                "Preview updating an assistant from its preset.",
                json!({
                    "assistant": string("Assistant id or name."),
                    "version": string("Optional target version."),
                }),
                &["assistant"],
            ),
            action(
                "update_assistant",
                "Apply a preset update after user confirmation.",
                json!({
                    "assistant": string("Assistant id or name."),
                    "version": string("Optional target version."),
                    "job": enum_string("Which job to keep.", &["mine", "theirs"]),
                    "skills": object("Skill name to update, keep, add, skip, or detach."),
                    "notes": strings("New note texts to add; omit for all."),
                }),
                &["assistant"],
            ),
            action(
                "restore",
                "Restore an assistant backup after user confirmation.",
                json!({
                    "assistant": string("Assistant id or name."),
                    "backup": string("Backup id from versions."),
                }),
                &["assistant", "backup"],
            ),
            action(
                "unpublish",
                "Unpublish one assistant version after user confirmation.",
                json!({
                    "assistant": string("Assistant id or name."),
                    "source_id": string("Source it was published to."),
                    "version": string("Published version."),
                }),
                &["assistant", "source_id", "version"],
            ),
            action(
                "delete_plan",
                "Preview assistant deletion consequences.",
                json!({ "assistant": string("Assistant id or name.") }),
                &["assistant"],
            ),
            action(
                "delete_assistant",
                "Delete a non-default assistant after user confirmation.",
                json!({
                    "assistant": string("Assistant id or name."),
                    "remove_skills": boolean("Also remove skills used only by this assistant."),
                    "keep_memory": boolean("Keep assistant memory as a private memory item."),
                    "unpublish": boolean("Also unpublish versions published by this server."),
                }),
                &["assistant", "keep_memory"],
            ),
        ],
    )
}

pub(super) fn memory(description: &str) -> McpToolDef {
    grouped(
        "memory_hub",
        description,
        vec![
            action(
                "list",
                "List installed reusable memory items.",
                json!({}),
                &[],
            ),
            action(
                "get",
                "Read one installed memory item.",
                json!({ "item": string("Memory item id or name.") }),
                &["item"],
            ),
            action(
                "browse",
                "Browse memory items from team and public catalogs.",
                json!({
                    "q": string("Optional text search."),
                    "source_id": string("Optional source id."),
                    "category": string("Optional marketplace category id."),
                    "works_with": string("Optional works-with id."),
                }),
                &[],
            ),
            action(
                "create",
                "Create a private reusable memory item.",
                json!({
                    "name": string("Optional slug; derived when omitted."),
                    "description": string("What this memory item contains."),
                    "notes": array("Notes as {category, text} objects."),
                }),
                &["notes"],
            ),
            action(
                "add",
                "Add a catalog memory item.",
                json!({
                    "source_id": string("Catalog source id."),
                    "name": string("Memory item slug."),
                }),
                &["source_id", "name"],
            ),
            action(
                "delete",
                "Delete an installed memory item.",
                json!({ "item": string("Memory item id or name.") }),
                &["item"],
            ),
            action(
                "share",
                "Share an installed memory item to a team source.",
                json!({
                    "item": string("Memory item id or name."),
                    "target_source_id": string("Destination source id."),
                }),
                &["item", "target_source_id"],
            ),
            action(
                "publish",
                "Publish an installed memory item.",
                json!({
                    "item": string("Memory item id or name."),
                    "target_source_id": string("Public destination source id."),
                }),
                &["item", "target_source_id"],
            ),
            action(
                "export_preview",
                "Preview notes exportable from an assistant.",
                json!({ "assistant": string("Assistant id or name.") }),
                &["assistant"],
            ),
            action(
                "install",
                "Install a memory item's notes into an assistant.",
                json!({
                    "item": string("Memory item id or name."),
                    "assistant": string("Assistant id or name."),
                }),
                &["item", "assistant"],
            ),
        ],
    )
}

pub(super) fn team(description: &str) -> McpToolDef {
    grouped(
        "team_hub",
        description,
        vec![
            action("list", "List teams known to this server.", json!({}), &[]),
            action(
                "get",
                "Read one team, members, and state.",
                json!({ "team": string("Team id.") }),
                &["team"],
            ),
            action("refresh_all", "Refresh every joined team.", json!({}), &[]),
            action(
                "refresh",
                "Refresh one team.",
                json!({ "team": string("Team id.") }),
                &["team"],
            ),
            action(
                "create",
                "Create a team.",
                json!({
                    "name": string("Team name."),
                    "label": string("This server's member label."),
                }),
                &["name", "label"],
            ),
            action(
                "browse_public",
                "Browse public team listings.",
                json!({ "q": string("Optional text search.") }),
                &[],
            ),
            action(
                "preview_join",
                "Preview a team invite link.",
                json!({ "link": string("Team invite link.") }),
                &["link"],
            ),
            action(
                "join",
                "Request to join from an invite link.",
                json!({
                    "link": string("Team invite link."),
                    "label": string("This server's member label."),
                }),
                &["link", "label"],
            ),
            action(
                "forget",
                "Forget a team after user confirmation.",
                json!({ "team": string("Team id.") }),
                &["team"],
            ),
            action(
                "rename",
                "Rename a team.",
                json!({
                    "team": string("Team id."),
                    "name": string("New team name."),
                }),
                &["team", "name"],
            ),
            action(
                "leave",
                "Leave a team after user confirmation.",
                json!({ "team": string("Team id.") }),
                &["team"],
            ),
            action(
                "set_role",
                "Change a member role after user confirmation.",
                json!({
                    "team": string("Team id."),
                    "member": string("Member public key."),
                    "role": enum_string("New role.", &["member", "admin"]),
                }),
                &["team", "member", "role"],
            ),
            action(
                "remove_member",
                "Remove a member after user confirmation.",
                json!({
                    "team": string("Team id."),
                    "member": string("Member public key."),
                }),
                &["team", "member"],
            ),
            action(
                "transfer",
                "Transfer team ownership after user confirmation.",
                json!({
                    "team": string("Team id."),
                    "member": string("New owner's public key."),
                }),
                &["team", "member"],
            ),
            action(
                "list_invites",
                "List active team invites.",
                json!({ "team": string("Team id.") }),
                &["team"],
            ),
            action(
                "invite",
                "Create a team invite.",
                json!({
                    "team": string("Team id."),
                    "days": integer("Invite lifetime in days.", 1, 365),
                }),
                &["team"],
            ),
            action(
                "revoke_invite",
                "Revoke an invite after user confirmation.",
                json!({
                    "team": string("Team id."),
                    "invite": string("Invite id."),
                }),
                &["team", "invite"],
            ),
            action(
                "list_requests",
                "List pending team join requests.",
                json!({ "team": string("Team id.") }),
                &["team"],
            ),
            action(
                "approve_request",
                "Approve a join request; admin role approval waits for user confirmation.",
                json!({
                    "team": string("Team id."),
                    "request": string("Join request id."),
                    "role": enum_string("Granted role; defaults to member.", &["member", "admin"]),
                }),
                &["team", "request"],
            ),
            action(
                "decline_request",
                "Decline a join request.",
                json!({
                    "team": string("Team id."),
                    "request": string("Join request id."),
                }),
                &["team", "request"],
            ),
            action(
                "get_listing",
                "Read a team's public listing.",
                json!({ "team": string("Team id.") }),
                &["team"],
            ),
            action(
                "set_listing",
                "Create, update, or remove a team's public listing.",
                json!({
                    "team": string("Team id."),
                    "listed": boolean("Whether the team is publicly listed."),
                    "name": string("Public listing name."),
                    "description": string("Public listing description."),
                }),
                &["team", "listed"],
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grouped_definition(name: &str) -> McpToolDef {
        super::super::hub_parity::tool_definitions()
            .into_iter()
            .find(|definition| definition.name == name)
            .unwrap()
    }

    fn branch<'a>(definition: &'a McpToolDef, action: &str) -> &'a Value {
        definition.input_schema["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|branch| branch["properties"]["action"]["const"] == action)
            .unwrap()
    }

    #[test]
    fn grouped_schemas_expose_every_action_payload() {
        for definition in [
            grouped_definition("skills_hub"),
            assistant("wait for the user"),
            memory("wait for the user"),
            team("wait for the user"),
        ] {
            let branches = definition.input_schema["oneOf"].as_array().unwrap();
            assert!(!branches.is_empty(), "{}", definition.name);
            let expected = match definition.name.as_str() {
                "skills_hub" => 30,
                "assistant_hub" => 21,
                "memory_hub" => 10,
                "team_hub" => 22,
                _ => unreachable!(),
            };
            assert_eq!(branches.len(), expected, "{}", definition.name);
            for branch in branches {
                assert!(branch["properties"]["action"]["const"].is_string());
                assert_eq!(
                    branch["properties"]["params"]["additionalProperties"],
                    json!(false)
                );
            }
        }

        let assistant = assistant("wait for the user");
        let delete = branch(&assistant, "delete_assistant");
        assert_eq!(
            delete["properties"]["params"]["required"],
            json!(["assistant", "keep_memory"])
        );

        let team = team("wait for the user");
        let approve = branch(&team, "approve_request");
        assert_eq!(
            approve["properties"]["params"]["properties"]["role"]["enum"],
            json!(["member", "admin"])
        );
    }

    #[test]
    fn skills_schema_exposes_all_actions_and_required_fields() {
        const ACTIONS: &[&str] = &[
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
        let definition = grouped_definition("skills_hub");
        let actual: Vec<&str> = definition.input_schema["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|branch| branch["properties"]["action"]["const"].as_str().unwrap())
            .collect();
        assert_eq!(actual, ACTIONS);

        for (name, required) in [
            ("create", json!(["name", "body"])),
            ("install", json!(["name"])),
            ("set_enabled", json!(["skill", "enabled"])),
            ("request", json!(["request"])),
            ("create_source", json!(["kind", "name", "url"])),
            ("diff", json!(["name", "from", "to"])),
            ("comment_merge_request", json!(["id", "body"])),
        ] {
            let branch = branch(&definition, name);
            assert_eq!(
                branch["properties"]["params"]["required"], required,
                "{name}"
            );
            assert_eq!(branch["required"], json!(["action", "params"]), "{name}");
        }

        assert_eq!(
            branch(&definition, "browse")["properties"]["params"]["properties"]["kind"]["enum"],
            json!(["skill", "assistant", "memory"])
        );
    }
}
