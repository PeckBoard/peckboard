//! A preset's history: `/assistants/<name>/versions`. Only listed versions
//! are shown (an unpublished one is gone from here, though servers that
//! pinned it can still fetch it; see `API.md`, "Versions"). Each carries
//! the publisher's `changes:` lines plus what the document itself shows
//! changed from the version before.
//!
//! Everything shown is attacker-controlled: every interpolated value goes
//! through [`esc`].

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use peckboard_skill_format::actions::ActionKind;
use peckboard_skill_format::format::{self, DepKind, PresetDependency};

use super::dashboard;
use super::install::ItemKind;
use super::market;
use super::pages::{self, Ctx, Nav, esc, render_wide};
use crate::Hub;
use crate::api::ApiResult;

/// Most versions shown (each one is read from git).
const MAX_VERSIONS: usize = 30;

/// What one version holds, as far as the comparison needs.
struct Release {
    version: String,
    at: i64,
    changes: Vec<String>,
    parts: Vec<PresetDependency>,
    job: String,
}

fn releases(hub: &Hub, name: &str, versions: &[String]) -> ApiResult<Vec<Release>> {
    let store = hub.store();
    let mut out = Vec::new();
    // One more than shown, so the oldest shown has something to compare.
    for v in versions.iter().take(MAX_VERSIONS + 1) {
        let Some(text) = store.served_skill(&hub.repos, name, v)? else {
            continue;
        };
        let Ok(doc) = format::parse_skill(&text) else {
            continue;
        };
        let preset = format::parse_preset_body(&doc.body);
        let at = store
            .version(name, v)?
            .map(|r| pages::unix_of(&r.published_at))
            .unwrap_or_default();
        out.push(Release {
            version: v.clone(),
            at,
            changes: format::changelog(&text).unwrap_or_default(),
            parts: preset.dependencies().unwrap_or_default(),
            job: preset.job,
        });
    }
    Ok(out)
}

/// What the document shows changed since `older`.
fn differences(new: &Release, older: &Release) -> Vec<String> {
    let find = |list: &[PresetDependency], d: &PresetDependency| {
        list.iter()
            .find(|x| x.kind == d.kind && x.name == d.name)
            .cloned()
    };
    let mut out = Vec::new();
    for d in &new.parts {
        let word = d.kind.as_str();
        let title = match d.kind {
            DepKind::Skill => "Skill",
            DepKind::Memory => "Memory",
        };
        match find(&older.parts, d) {
            None => out.push(format!("Adds {word} {} {}", d.name, d.version)),
            Some(o) if o.version != d.version => {
                out.push(format!("{title} {} {} → {}", d.name, o.version, d.version))
            }
            Some(_) => {}
        }
    }
    for d in &older.parts {
        if find(&new.parts, d).is_none() {
            out.push(format!("Drops {} {}", d.kind.as_str(), d.name));
        }
    }
    if new.job.trim() != older.job.trim() {
        out.push("New job text".to_string());
    }
    out
}

fn entry(release: &Release, older: Option<&Release>, now: i64, unpublish: String) -> String {
    let mut lines = release.changes.clone();
    match older {
        Some(o) => lines.extend(differences(release, o)),
        None if lines.is_empty() => lines.push("First version".to_string()),
        None => {}
    }
    if lines.is_empty() {
        lines.push("No visible change".to_string());
    }
    let li: String = lines
        .iter()
        .map(|l| format!("<li>{}</li>", esc(l)))
        .collect();
    format!(
        r#"<section class="chg" aria-label="Version {v}"><div><strong>{v}</strong><small>{when}</small>{unpublish}</div><ul>{li}</ul></section>"#,
        v = esc(&release.version),
        when = esc(&pages::ago(release.at, now)),
    )
}

/// "On <server>" and the update button, for a signed-in visitor.
fn server_panel(
    hub: &Hub,
    ctx: &Ctx,
    name: &str,
    latest: &str,
    versions: &[String],
) -> ApiResult<String> {
    let Some(s) = &ctx.signed_in else {
        return Ok(format!(
            r#"<div class="ln"><span>Latest</span><strong>{}</strong></div><p class="note">Sign in with your PeckBoard to update it from here.</p>"#,
            esc(latest)
        ));
    };
    let server = ctx.server_name().to_string();
    let snap = dashboard::snapshot(hub, &s.public_key).and_then(|(_, s)| s);
    let mine = snap
        .iter()
        .flat_map(|s| s.assistants.iter())
        .find(|a| a.origin.as_deref() == Some(name));
    let has = dashboard::on_server(hub, ctx)?.contains(name);
    let have = match mine.and_then(|a| a.origin_version.as_deref().map(|v| (v, a.edited))) {
        Some((v, true)) => format!("{v} (edited)"),
        Some((v, false)) => v.to_string(),
        None if has => "installed".to_string(),
        None => "not on it".to_string(),
    };
    // An older listed version is behind; a version no longer listed (it was
    // unpublished, perhaps newer than `latest`) is left to the server's own
    // `update_available`, so the button never offers a downgrade.
    let behind = |v: &str| v != latest && versions.iter().any(|x| x == v);
    let outdated = mine.is_some_and(|a| {
        a.update_available.is_some() || a.origin_version.as_deref().is_some_and(behind)
    }) || (mine.is_none()
        && snap.iter().flat_map(|s| s.items.iter()).any(|i| {
            i.kind == format::Kind::Assistant && i.name == name && i.update_available.is_some()
        }));
    let action = if outdated {
        format!(
            r#"{}<p class="note">You review the changes and confirm in PeckBoard.</p>"#,
            dashboard::act(
                ctx,
                ActionKind::Update,
                &[("item_kind", "assistant"), ("name", name)],
                &format!("Update {server} to {latest}"),
                "pri",
            )
        )
    } else if has || mine.is_some() {
        String::new()
    } else {
        format!(
            r#"<p class="note"><a href="{}">Install it on {}</a></p>"#,
            esc(&ItemKind::Assistant.page(name)),
            esc(&server)
        )
    };
    Ok(format!(
        r#"<div class="ln"><span>On {}</span><strong>{}</strong></div><div class="ln"><span>Latest</span><strong>{}</strong></div>{action}"#,
        esc(&server),
        esc(&have),
        esc(latest)
    ))
}

pub async fn versions_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> ApiResult<Response> {
    let mut ctx = pages::ctx(&hub, &headers, &uri, None)?;
    ctx.nav = Nav::Marketplace;
    let all = market::items(&hub)?;
    let Some(it) = all
        .iter()
        .find(|i| i.kind == ItemKind::Assistant && i.name == name)
    else {
        return Ok(pages::not_found_page(&ctx, "assistant"));
    };
    let owner = match &ctx.signed_in {
        Some(s) => hub.store().skill_owner(&name)?.as_deref() == Some(s.public_key.as_str()),
        None => false,
    };
    let list = releases(&hub, &name, &it.versions)?;
    let now = chrono::Utc::now().timestamp();
    let entries: String = list
        .iter()
        .take(MAX_VERSIONS)
        .enumerate()
        .map(|(i, r)| {
            let unpublish = if owner {
                dashboard::act(
                    &ctx,
                    ActionKind::Unpublish,
                    &[
                        ("item_kind", "assistant"),
                        ("name", &name),
                        ("version", &r.version),
                    ],
                    "Unpublish",
                    "sm danger",
                )
            } else {
                String::new()
            };
            entry(r, list.get(i + 1), now, unpublish)
        })
        .collect();
    let note = if owner {
        r#"<p class="note">Unpublishing a version hides it from the marketplace and new installs. A PeckBoard that already pinned it can still fetch it. Publish a new version from PeckBoard.</p>"#
    } else {
        ""
    };
    let panel = format!(
        r#"<aside class="panel" aria-label="Your PeckBoard">{}{note}</aside>"#,
        server_panel(&hub, &ctx, &name, &it.latest, &it.versions)?
    );
    let title = format!("{} · versions", it.title);
    let body = format!(
        r#"<div class="w"><nav class="crumb" aria-label="Breadcrumb"><a href="{market}">Marketplace</a> / <a href="{page}">{name}</a> / Versions</nav><div class="dgrid"><div class="prose"><h1>{heading}</h1>{entries}</div>{panel}</div></div>"#,
        market = esc(&ctx.marketplace_link()),
        page = esc(&ItemKind::Assistant.page(&name)),
        name = esc(&it.title),
        heading = esc(&title),
    );
    Ok(render_wide(&ctx, StatusCode::OK, &title, &body))
}
