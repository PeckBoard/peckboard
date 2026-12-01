//! The marketplace: skills and assistant presets in one catalog, filtered
//! on the server from query parameters (so it works without JavaScript and
//! a filtered view is a link that can be shared), and an item's own page
//! with its install panel. See `API.md`, "Web Pages".
//!
//! Everything shown is attacker-controlled (names, descriptions, bodies,
//! handles, tags, preset fields): every interpolated value goes through
//! [`esc`], attribute values and URLs included.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use peckboard_skill_format::format::{self, Category, DepKind, DepSource, PresetDependency};

use super::dashboard;
use super::install::{self, ItemKind};
use super::pages::{self, Ctx, Nav, Site, esc, href, render_wide, thousands};
use crate::Hub;
use crate::api::ApiResult;
use crate::store::IndexSkill;

/// Items per page.
pub const PAGE_SIZE: usize = 24;
/// "Updated this month": newest listed version at most this old.
const RECENT_SECS: i64 = 30 * 86_400;
/// Most `cat` / `works` values read from a query.
const MAX_MULTI: usize = 8;

/// One marketplace entry, from the three indexes plus the install counter.
pub struct Item {
    pub kind: ItemKind,
    pub name: String,
    /// The preset's title; a skill's name.
    pub title: String,
    pub description: String,
    /// The publisher's handle.
    pub author: String,
    pub latest: String,
    /// Listed versions, newest first.
    pub versions: Vec<String>,
    pub category: Category,
    pub works_with: Vec<String>,
    /// When the newest listed version was published (Unix seconds).
    pub updated: i64,
    pub installs: u64,
    pub tags: Vec<String>,
    /// Presets only.
    pub color: Option<String>,
    pub assistant_name: String,
    /// Memory items only: notes in the newest listed version.
    pub notes: u32,
    /// Presets only: the parts the newest listed version brings.
    pub requires: Vec<PresetDependency>,
}

impl Item {
    pub(super) fn href(&self) -> String {
        self.kind.page(&self.name)
    }
}

/// Every listed skill, preset and memory item.
pub fn items(hub: &Hub) -> ApiResult<Vec<Item>> {
    let skills = hub.index()?;
    let presets = hub.assistants_index()?;
    let memories = hub.memory_index()?;
    let store = hub.store();
    let counts = store.install_counts()?;
    let mut out =
        Vec::with_capacity(skills.skills.len() + presets.skills.len() + memories.skills.len());
    let build = |kind: ItemKind, s: IndexSkill, author: String| Item {
        kind,
        installs: counts.get(&s.name).copied().unwrap_or(0),
        title: s.name.clone(),
        name: s.name,
        description: s.description,
        author,
        latest: s.latest.unwrap_or_default(),
        versions: s.versions,
        category: s.category,
        works_with: s.works_with,
        updated: pages::unix_of(&s.published_at),
        tags: s.tags,
        color: None,
        assistant_name: String::new(),
        notes: 0,
        requires: Vec::new(),
    };
    for s in skills.skills {
        let author = match store.skill_owner(&s.name)? {
            Some(k) => store.handle(&k)?,
            None => String::new(),
        };
        out.push(build(ItemKind::Skill, s, author));
    }
    for a in presets.skills {
        let mut item = build(ItemKind::Assistant, a.skill, a.author);
        if !a.title.trim().is_empty() {
            item.title = a.title;
        }
        item.color = Some(a.color);
        item.assistant_name = a.assistant_name;
        item.requires = a.requires;
        out.push(item);
    }
    for m in memories.skills {
        let mut item = build(ItemKind::Memory, m.skill, m.author);
        item.notes = m.notes;
        out.push(item);
    }
    Ok(out)
}

/// What a person reads for a `works_with` id.
pub fn works_label(id: &str) -> String {
    format::KNOWN_WORKS_WITH
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, l)| l.to_string())
        .unwrap_or_else(|| id.to_string())
}

fn kind_word(k: ItemKind) -> &'static str {
    match k {
        ItemKind::Skill => "skill",
        ItemKind::Assistant => "assistant",
        ItemKind::Memory => "memory",
    }
}

// ── filters ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sort {
    Installs,
    Newest,
    Name,
}

impl Sort {
    const ALL: [Sort; 3] = [Sort::Installs, Sort::Newest, Sort::Name];

    fn parse(s: &str) -> Option<Sort> {
        Sort::ALL.into_iter().find(|x| x.as_str() == s)
    }

    fn as_str(self) -> &'static str {
        match self {
            Sort::Installs => "installs",
            Sort::Newest => "newest",
            Sort::Name => "name",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Sort::Installs => "Most installed",
            Sort::Newest => "Newest",
            Sort::Name => "Name",
        }
    }
}

/// Which filter a count leaves out (a facet counts as if it were unset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Facet {
    None,
    Cat,
    Works,
    Missing,
    Recent,
}

/// The marketplace's query parameters, checked. Unknown or malformed
/// values are dropped, never echoed into a link.
#[derive(Debug, Clone)]
struct Filters {
    /// `site=` to keep on a host that doesn't name its site.
    site: Option<(&'static str, String)>,
    /// The type the site shows without a `type=` (assistant site: presets).
    default_kind: Option<ItemKind>,
    q: String,
    /// `None`: both kinds.
    kind: Option<ItemKind>,
    cats: Vec<Category>,
    works: Vec<String>,
    /// "Not on my PeckBoard" (signed in only).
    missing: bool,
    recent: bool,
    by: String,
    sort: Sort,
    page: usize,
}

impl Filters {
    fn parse(params: &[(String, String)], ctx: &Ctx) -> Filters {
        let default_kind = (ctx.site == Site::Assistant).then_some(ItemKind::Assistant);
        let one = |k: &str| {
            params
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.trim().to_string())
        };
        let kind = match one("type").as_deref() {
            Some("all") => None,
            Some(other) => ItemKind::parse(other).or(default_kind),
            None => default_kind,
        };
        let mut cats = Vec::new();
        let mut works: Vec<String> = Vec::new();
        for (k, v) in params {
            let v = v.trim();
            match k.as_str() {
                "cat" if !v.is_empty() && cats.len() < MAX_MULTI => {
                    if let Some(c) = Category::parse(v)
                        && !cats.contains(&c)
                    {
                        cats.push(c);
                    }
                }
                "works"
                    if format::valid_works_with_id(v)
                        && works.len() < MAX_MULTI
                        && !works.iter().any(|w| w == v) =>
                {
                    works.push(v.to_string())
                }
                _ => {}
            }
        }
        Filters {
            site: ctx.site_param(),
            default_kind,
            q: one("q")
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect(),
            kind,
            cats,
            works,
            missing: ctx.signed_in.is_some() && one("missing").as_deref() == Some("1"),
            recent: one("recent").as_deref() == Some("1"),
            by: one("by")
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect(),
            sort: one("sort")
                .as_deref()
                .and_then(Sort::parse)
                .unwrap_or(Sort::Installs),
            page: one("page")
                .and_then(|p| p.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 10_000),
        }
    }

    /// The query pairs that reproduce these filters, defaults left out.
    fn pairs(&self) -> Vec<(String, String)> {
        let mut p: Vec<(String, String)> = Vec::new();
        let mut push = |k: &str, v: &str| p.push((k.to_string(), v.to_string()));
        if let Some((k, v)) = &self.site {
            push(k, v);
        }
        if !self.q.is_empty() {
            push("q", &self.q);
        }
        if self.kind != self.default_kind {
            push("type", self.kind.map(ItemKind::as_str).unwrap_or("all"));
        }
        for c in &self.cats {
            push("cat", c.as_str());
        }
        for w in &self.works {
            push("works", w);
        }
        if self.missing {
            push("missing", "1");
        }
        if self.recent {
            push("recent", "1");
        }
        if !self.by.is_empty() {
            push("by", &self.by);
        }
        if self.sort != Sort::Installs {
            push("sort", self.sort.as_str());
        }
        if self.page > 1 {
            push("page", &self.page.to_string());
        }
        p
    }

    /// A link to these filters changed by `f` (back on page 1).
    fn with(&self, f: impl FnOnce(&mut Filters)) -> String {
        let mut c = self.clone();
        c.page = 1;
        f(&mut c);
        href("/", &c.pairs())
    }

    fn any_set(&self) -> bool {
        !self.q.is_empty()
            || self.kind != self.default_kind
            || !self.cats.is_empty()
            || !self.works.is_empty()
            || self.missing
            || self.recent
            || !self.by.is_empty()
    }

    fn clear_link(&self) -> String {
        self.with(|c| {
            c.q.clear();
            c.kind = c.default_kind;
            c.cats.clear();
            c.works.clear();
            c.missing = false;
            c.recent = false;
            c.by.clear();
        })
    }

    fn keep(&self, it: &Item, skip: Facet, on_server: &HashSet<String>, now: i64) -> bool {
        if self.kind.is_some_and(|k| k != it.kind) {
            return false;
        }
        if skip != Facet::Cat && !self.cats.is_empty() && !self.cats.contains(&it.category) {
            return false;
        }
        if skip != Facet::Works
            && !self.works.is_empty()
            && !it.works_with.iter().any(|w| self.works.contains(w))
        {
            return false;
        }
        if skip != Facet::Missing && self.missing && on_server.contains(&it.name) {
            return false;
        }
        if skip != Facet::Recent && self.recent && now - it.updated > RECENT_SECS {
            return false;
        }
        if !self.by.is_empty() && !it.author.eq_ignore_ascii_case(&self.by) {
            return false;
        }
        if !self.q.is_empty() {
            let q = self.q.to_lowercase();
            let hit = [
                it.title.as_str(),
                &it.name,
                &it.description,
                &it.author,
                &it.assistant_name,
            ]
            .iter()
            .any(|f| f.to_lowercase().contains(&q))
                || it.tags.iter().any(|t| t.to_lowercase().contains(&q));
            if !hit {
                return false;
            }
        }
        true
    }
}

// ── browse ──────────────────────────────────────────────────────────────

fn check(href: &str, on: bool, label: &str, count: Option<usize>) -> String {
    let count = count
        .map(|n| format!("<small>{n}</small>"))
        .unwrap_or_default();
    format!(
        r#"<a class="ck" role="checkbox" aria-checked="{on}" href="{}"><i aria-hidden="true"></i>{}{count}</a>"#,
        esc(href),
        esc(label),
    )
}

fn hidden_fields(pairs: &[(String, String)], except: &[&str]) -> String {
    pairs
        .iter()
        .filter(|(k, _)| !except.contains(&k.as_str()) && k != "page")
        .map(|(k, v)| {
            format!(
                r#"<input type="hidden" name="{}" value="{}">"#,
                esc(k),
                esc(v)
            )
        })
        .collect()
}

/// `/` on the skills and assistant sites.
pub fn browse(hub: &Hub, ctx: &Ctx, params: &[(String, String)]) -> ApiResult<Response> {
    let f = Filters::parse(params, ctx);
    let all = items(hub)?;
    let on_server = dashboard::on_server(hub, ctx)?;
    let mut pending: HashSet<String> = install::pending_names(hub, ctx, ItemKind::Skill)?;
    pending.extend(install::pending_names(hub, ctx, ItemKind::Assistant)?);
    pending.extend(install::pending_names(hub, ctx, ItemKind::Memory)?);
    let now = chrono::Utc::now().timestamp();
    let count_where = |skip: Facet, pred: &dyn Fn(&Item) -> bool| {
        all.iter()
            .filter(|it| f.keep(it, skip, &on_server, now) && pred(it))
            .count()
    };

    // The rail.
    let seg: String = [
        (None, "All"),
        (Some(ItemKind::Skill), "Skills"),
        (Some(ItemKind::Assistant), "Assistants"),
        (Some(ItemKind::Memory), "Memory"),
    ]
    .into_iter()
    .map(|(k, label)| {
        format!(
            r#"<a href="{}"{}>{label}</a>"#,
            esc(&f.with(|c| c.kind = k)),
            if f.kind == k {
                r#" aria-current="true""#
            } else {
                ""
            }
        )
    })
    .collect();
    let cats: String = Category::ALL
        .into_iter()
        .map(|cat| {
            let on = f.cats.contains(&cat);
            let link = f.with(|c| {
                if on {
                    c.cats.retain(|x| *x != cat);
                } else {
                    c.cats.push(cat);
                }
            });
            check(
                &link,
                on,
                cat.label(),
                Some(count_where(Facet::Cat, &|it| it.category == cat)),
            )
        })
        .collect();
    let mut work_ids: Vec<String> = format::KNOWN_WORKS_WITH
        .iter()
        .map(|(k, _)| k.to_string())
        .collect();
    let seen: BTreeSet<&str> = all
        .iter()
        .flat_map(|it| it.works_with.iter().map(String::as_str))
        .collect();
    for id in seen {
        if !work_ids.iter().any(|w| w == id) {
            work_ids.push(id.to_string());
        }
    }
    for id in &f.works {
        if !work_ids.contains(id) {
            work_ids.push(id.clone());
        }
    }
    let works: String = work_ids
        .iter()
        .filter_map(|id| {
            let on = f.works.contains(id);
            let n = count_where(Facet::Works, &|it| it.works_with.contains(id));
            if n == 0 && !on {
                return None;
            }
            let link = f.with(|c| {
                if on {
                    c.works.retain(|w| w != id);
                } else {
                    c.works.push(id.clone());
                }
            });
            Some(check(&link, on, &works_label(id), Some(n)))
        })
        .collect();
    let missing = if ctx.signed_in.is_some() {
        check(
            &f.with(|c| c.missing = !c.missing),
            f.missing,
            "Not on my PeckBoard",
            Some(count_where(Facet::Missing, &|it| {
                !on_server.contains(&it.name)
            })),
        )
    } else {
        String::new()
    };
    let recent = check(
        &f.with(|c| c.recent = !c.recent),
        f.recent,
        "Updated this month",
        Some(count_where(Facet::Recent, &|it| {
            now - it.updated <= RECENT_SECS
        })),
    );
    let mut authors: Vec<&str> = all
        .iter()
        .map(|it| it.author.as_str())
        .filter(|a| !a.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !f.by.is_empty() && !authors.iter().any(|a| a.eq_ignore_ascii_case(&f.by)) {
        authors.push(&f.by);
    }
    let options: String = authors
        .iter()
        .map(|a| {
            format!(
                r#"<option value="{v}"{sel}>@{v}</option>"#,
                v = esc(a),
                sel = if a.eq_ignore_ascii_case(&f.by) {
                    " selected"
                } else {
                    ""
                }
            )
        })
        .collect();
    let pairs = f.pairs();
    let publisher = format!(
        r#"<form method="get" action="/">{hidden}<label class="sr" for="by">Publisher</label><select id="by" name="by"><option value="">Anyone</option>{options}</select><button type="submit" class="sm">Apply</button></form>"#,
        hidden = hidden_fields(&pairs, &["by"]),
    );
    let rail = format!(
        r#"<aside class="rail" aria-label="Filters"><h2 class="rh">Type</h2><div class="seg" role="group" aria-label="Type">{seg}</div><h2 class="rh">Category</h2><div>{cats}</div><h2 class="rh">Works with</h2><div>{works}</div><h2 class="rh">Show</h2><div>{missing}{recent}</div><h2 class="rh">Publisher</h2>{publisher}</aside>"#
    );

    // Results.
    let mut hits: Vec<&Item> = all
        .iter()
        .filter(|it| f.keep(it, Facet::None, &on_server, now))
        .collect();
    match f.sort {
        Sort::Installs => hits.sort_by(|a, b| {
            b.installs
                .cmp(&a.installs)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        }),
        Sort::Newest => hits.sort_by_key(|a| std::cmp::Reverse(a.updated)),
        Sort::Name => hits.sort_by_key(|a| a.title.to_lowercase()),
    }
    let total = hits.len();
    let pages = total.div_ceil(PAGE_SIZE).max(1);
    let page = f.page.min(pages);
    let shown = &hits[((page - 1) * PAGE_SIZE).min(total)..(page * PAGE_SIZE).min(total)];

    let mut chips: Vec<(String, String)> = Vec::new();
    if f.kind != f.default_kind {
        let label = match f.kind {
            None => "Everything",
            Some(ItemKind::Skill) => "Skills",
            Some(ItemKind::Assistant) => "Assistants",
            Some(ItemKind::Memory) => "Memory",
        };
        chips.push((label.into(), f.with(|c| c.kind = c.default_kind)));
    }
    for cat in &f.cats {
        chips.push((cat.label().into(), f.with(|c| c.cats.retain(|x| x != cat))));
    }
    for w in &f.works {
        chips.push((works_label(w), f.with(|c| c.works.retain(|x| x != w))));
    }
    if f.missing {
        chips.push(("Not on my PeckBoard".into(), f.with(|c| c.missing = false)));
    }
    if f.recent {
        chips.push(("Updated this month".into(), f.with(|c| c.recent = false)));
    }
    if !f.by.is_empty() {
        chips.push((format!("@{}", f.by), f.with(|c| c.by.clear())));
    }
    if !f.q.is_empty() {
        chips.push((format!("“{}”", f.q), f.with(|c| c.q.clear())));
    }
    let mut chips_html: String = chips
        .iter()
        .map(|(label, link)| {
            format!(
                r#"<span class="fchip">{l}<a href="{h}" aria-label="Remove filter {l}">×</a></span>"#,
                l = esc(label),
                h = esc(link)
            )
        })
        .collect();
    if f.any_set() {
        chips_html.push_str(&format!(
            r#"<a class="clear" href="{}">Clear all</a>"#,
            esc(&f.clear_link())
        ));
    }
    let sort: String = Sort::ALL
        .into_iter()
        .map(|s| {
            format!(
                r#"<a href="{}"{}>{}</a>"#,
                esc(&f.with(|c| c.sort = s)),
                if f.sort == s {
                    r#" aria-current="true""#
                } else {
                    ""
                },
                s.label()
            )
        })
        .collect();
    let server = ctx.server_name();
    let grid = if shown.is_empty() {
        if all.is_empty() {
            r#"<div class="empty">Nothing has been shared yet. Publish a skill or an assistant from your PeckBoard and it shows up here.</div>"#.to_string()
        } else {
            format!(
                r#"<div class="empty">Nothing matches. <a href="{}">Clear the filters</a></div>"#,
                esc(&f.clear_link())
            )
        }
    } else {
        let cards: String = shown
            .iter()
            .map(|it| {
                let right = if ctx.signed_in.is_some() && on_server.contains(&it.name) {
                    format!(r#"<span class="x have">On {}</span>"#, esc(server))
                } else if pending.contains(&it.name) {
                    format!(r#"<span class="x have">Confirm on {}</span>"#, esc(server))
                } else {
                    format!(
                        r#"<span class="x">{} install{} →</span>"#,
                        thousands(it.installs),
                        if it.installs == 1 { "" } else { "s" }
                    )
                };
                let dot = it.color.as_deref().map(pages::dot).unwrap_or_default();
                format!(
                    r#"<li><a class="it" href="{href}"><span class="it-top"><span class="mo" aria-hidden="true">{ini}</span><span class="k">{kind}</span></span><h3>{dot}{title}</h3><p>{desc}</p><span class="m"><span>@{author}</span><span>v{ver}</span>{notes}{right}</span></a></li>"#,
                    notes = if it.kind == ItemKind::Memory {
                        format!("<span>{} note{}</span>", it.notes, plural(it.notes as u64))
                    } else {
                        String::new()
                    },
                    href = esc(&it.href()),
                    ini = esc(&pages::initials(&it.title)),
                    kind = kind_word(it.kind),
                    title = esc(&it.title),
                    desc = esc(&it.description),
                    author = esc(&it.author),
                    ver = esc(&it.latest),
                )
            })
            .collect();
        format!(r#"<ul class="grid" aria-label="Results">{cards}</ul>"#)
    };
    let pager = if pages > 1 {
        let link = |p: usize| {
            let mut c = f.clone();
            c.page = p;
            href("/", &c.pairs())
        };
        let prev = if page > 1 {
            format!(
                r#"<a rel="prev" href="{}">← Previous</a>"#,
                esc(&link(page - 1))
            )
        } else {
            "<span></span>".to_string()
        };
        let next = if page < pages {
            format!(
                r#"<a rel="next" href="{}">Next →</a>"#,
                esc(&link(page + 1))
            )
        } else {
            "<span></span>".to_string()
        };
        format!(
            r#"<nav class="pager" aria-label="Pages">{prev}<span>Page {page} of {pages}</span>{next}</nav>"#
        )
    } else {
        String::new()
    };
    let what = match f.default_kind {
        Some(ItemKind::Assistant) => "Search assistants and skills",
        _ => "Search skills and assistants",
    };
    let body = format!(
        r#"<div class="w"><section class="hero"><p class="eb">Marketplace · {published} published</p><h1>Instructions your agents can install. <span>Shared by people who use them.</span></h1><p class="lede">Find a skill, an assistant or a memory, send it to your PeckBoard, and confirm it there.</p><form class="bar" method="get" action="/" role="search">{hidden}<label class="sr" for="q">{what}</label><input id="q" name="q" type="search" value="{q}" placeholder="{what}"><button type="submit" class="sm">Search</button></form></section><div class="layout">{rail}<div><div class="tools"><span class="count" role="status">{total} result{s}</span>{chips_html}<nav class="sort" aria-label="Sort">Sort: {sort}</nav></div>{grid}{pager}</div></div></div>"#,
        published = thousands(all.len() as u64),
        hidden = hidden_fields(&pairs, &["q"]),
        q = esc(&f.q),
        s = if total == 1 { "" } else { "s" },
    );
    Ok(render_wide(ctx, StatusCode::OK, "Marketplace", &body))
}

// ── item page ───────────────────────────────────────────────────────────

/// The newest listed version's parsed document, or `None` when `name` is
/// not a listed name of `kind`.
fn latest_doc(
    hub: &Hub,
    kind: format::Kind,
    name: &str,
    latest: &str,
) -> ApiResult<Option<format::SkillDoc>> {
    let store = hub.store();
    if store.skill(name)?.is_none_or(|r| r.kind != kind) {
        return Ok(None);
    }
    Ok(store
        .served_skill(&hub.repos, name, latest)?
        .and_then(|t| format::parse_skill(&t).ok()))
}

pub async fn skill_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> ApiResult<Response> {
    item_page(&hub, &headers, &uri, ItemKind::Skill, &name)
}

pub async fn preset_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> ApiResult<Response> {
    item_page(&hub, &headers, &uri, ItemKind::Assistant, &name)
}

pub async fn memory_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> ApiResult<Response> {
    item_page(&hub, &headers, &uri, ItemKind::Memory, &name)
}

/// The status line under the install button. Card B's script updates it
/// from `install_request` events (`data-live-*`); without script the page
/// is right when it is loaded.
fn status_line(class: &str, kind: ItemKind, name: &str, request: &str, text: &str) -> String {
    format!(
        r#"<div class="st{class}" role="status" data-live-topic="install_request" data-live-kind="{kind}" data-live-name="{name}" data-live-request="{request}"><i aria-hidden="true"></i><span data-live-text>{text}</span></div>"#,
        kind = kind.as_str(),
        name = esc(name),
        request = esc(request),
    )
}

/// A preset's "Comes with" list: every part, by what the hub may show of it.
/// A part from the hub is described and says when the signed-in server has
/// it already; a team part is a name and "<team> members only" and nothing
/// else (the hub never has its content).
fn comes_with(
    hub: &Hub,
    ctx: &Ctx,
    all: &[Item],
    requires: &[PresetDependency],
    on_server: &HashSet<String>,
) -> ApiResult<String> {
    if requires.is_empty() {
        return Ok(String::new());
    }
    let server = ctx.server_name().to_string();
    let mut rows = String::new();
    for d in requires {
        let part_kind = match d.kind {
            DepKind::Skill => ItemKind::Skill,
            DepKind::Memory => ItemKind::Memory,
        };
        let found = (d.source == DepSource::Hub)
            .then(|| all.iter().find(|i| i.kind == part_kind && i.name == d.name))
            .flatten();
        let word = d.kind.as_str();
        let (tile, title, small, right, class) = match (&d.source, found) {
            (DepSource::Hub, Some(it)) => {
                let title = match d.kind {
                    DepKind::Memory => {
                        format!("Memory · {} note{}", it.notes, plural(it.notes as u64))
                    }
                    DepKind::Skill => it.title.clone(),
                };
                let have = ctx.signed_in.is_some() && on_server.contains(&d.name);
                let (right, class) = if have {
                    (format!("✓ on {server}"), "v have")
                } else {
                    (format!("{word} · v{}", d.version), "v")
                };
                (
                    pages::initials(&it.title),
                    format!(r#"<a href="{}">{}</a>"#, esc(&it.href()), esc(&title)),
                    it.description.clone(),
                    right,
                    class,
                )
            }
            (DepSource::Team(id), _) => {
                let team = {
                    let store = hub.store();
                    crate::listing::find_public(&store, id)?.map(|(t, _)| t.name)
                };
                (
                    pages::initials(&d.name),
                    esc(&d.name),
                    format!("A {word} kept in a team's own source."),
                    format::members_only_label(team.as_deref()),
                    "v",
                )
            }
            _ => (
                pages::initials(&d.name),
                esc(&d.name),
                "No longer listed. It is left out when installing.".to_string(),
                format!("{word} · v{}", d.version),
                "v",
            ),
        };
        rows.push_str(&format!(
            r#"<li><span class="mo" aria-hidden="true">{tile}</span><div><strong>{title}</strong><small>{small}</small></div><span class="{class}">{right}</span></li>"#,
            tile = esc(&tile),
            small = esc(&small),
            right = esc(&right),
        ));
    }
    Ok(format!(r#"<h2>Comes with</h2><ul class="inc">{rows}</ul>"#))
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The preset panel's counts: what an install brings.
fn bundle_counts(
    all: &[Item],
    requires: &[PresetDependency],
    on_server: &HashSet<String>,
    signed_in: bool,
) -> String {
    let skills: Vec<&PresetDependency> = requires
        .iter()
        .filter(|d| d.kind == DepKind::Skill)
        .collect();
    let new = skills
        .iter()
        .filter(|d| d.source == DepSource::Hub && !on_server.contains(&d.name))
        .count();
    let skills_text = if signed_in && !skills.is_empty() {
        format!("{} ({new} new)", skills.len())
    } else {
        skills.len().to_string()
    };
    let mut notes = 0u64;
    let mut team_memory = false;
    for d in requires.iter().filter(|d| d.kind == DepKind::Memory) {
        match d.source {
            DepSource::Hub => {
                notes += all
                    .iter()
                    .find(|i| i.kind == ItemKind::Memory && i.name == d.name)
                    .map_or(0, |i| i.notes as u64)
            }
            _ => team_memory = true,
        }
    }
    let notes_text = match (notes, team_memory) {
        (0, true) => "team members only".to_string(),
        (n, true) => format!("{n} + team only"),
        (n, false) => n.to_string(),
    };
    format!(
        r#"<div class="ln"><span>Assistant</span><strong>1</strong></div><div class="ln"><span>Skills</span><strong>{skills_text}</strong></div><div class="ln"><span>Memory notes</span><strong>{notes_text}</strong></div>"#
    )
}

fn item_page(
    hub: &Hub,
    headers: &HeaderMap,
    uri: &Uri,
    kind: ItemKind,
    name: &str,
) -> ApiResult<Response> {
    let mut ctx = pages::ctx(hub, headers, uri, None)?;
    ctx.nav = Nav::Marketplace;
    let what = kind_word(kind);
    let all = items(hub)?;
    let Some(it) = all.iter().find(|i| i.kind == kind && i.name == name) else {
        return Ok(pages::not_found_page(&ctx, what));
    };
    let Some(doc) = latest_doc(hub, kind.format_kind(), name, &it.latest)? else {
        return Ok(pages::not_found_page(&ctx, what));
    };
    let dates: HashMap<String, String> = hub
        .store()
        .versions_of(name)?
        .into_iter()
        .map(|v| (v.version, v.published_at))
        .collect();
    let now = chrono::Utc::now().timestamp();
    let server = ctx.server_name().to_string();
    let on_server = dashboard::on_server(hub, &ctx)?;
    let notes = match kind {
        ItemKind::Memory => format::parse_memory_notes(&doc.body).unwrap_or_default(),
        _ => Vec::new(),
    };

    // The install panel.
    let hint = match kind {
        ItemKind::Memory => " You pick which assistant gets it when you confirm.",
        ItemKind::Assistant if !it.requires.is_empty() => " You confirm everything at once.",
        _ => "",
    };
    let control = match &ctx.signed_in {
        None => install::signed_out_block("Sign in with your PeckBoard to install this."),
        Some(s) => {
            let on = on_server.contains(name);
            let pending = install::pending_id(hub, &s.public_key, kind, name)?;
            match (on, pending) {
                (true, _) => status_line(" ok", kind, name, "", &format!("On {}.", esc(&server))),
                (false, Some(id)) => status_line(
                    " pend",
                    kind,
                    name,
                    &id,
                    &format!(
                        r#"Waiting for you to confirm in your PeckBoard ({}). <a href="/web/requests/{}">See request</a>"#,
                        esc(&server),
                        esc(&id)
                    ),
                ),
                (false, None) => format!(
                    r#"<form method="post" action="/web/install"><input type="hidden" name="csrf" value="{csrf}"><input type="hidden" name="kind" value="{kind}"><input type="hidden" name="name" value="{name}"><button type="submit" class="pri" aria-label="Send {name} to {server}">Send to {server}</button></form>{status}"#,
                    csrf = esc(&s.csrf),
                    kind = kind.as_str(),
                    name = esc(name),
                    server = esc(&server),
                    status = status_line(
                        "",
                        kind,
                        name,
                        "",
                        &format!(
                            "Not on {} yet. You confirm it inside PeckBoard before anything is installed.{hint}",
                            esc(&server)
                        )
                    ),
                ),
            }
        }
    };
    let versions: String = it
        .versions
        .iter()
        .take(20)
        .map(|v| {
            let when = dates
                .get(v)
                .map(|d| pages::ago(pages::unix_of(d), now))
                .unwrap_or_default();
            format!(
                "<li><span>{}</span><span>{}</span></li>",
                esc(v),
                esc(&when)
            )
        })
        .collect();
    let counts = match kind {
        ItemKind::Assistant => {
            bundle_counts(&all, &it.requires, &on_server, ctx.signed_in.is_some())
        }
        ItemKind::Memory => format!(
            r#"<div class="ln"><span>Notes</span><strong>{}</strong></div><div class="ln"><span>Install into</span><strong>an assistant</strong></div>"#,
            notes.len()
        ),
        ItemKind::Skill => String::new(),
    };
    let all_versions = if kind == ItemKind::Assistant {
        format!(
            r#"<p class="note"><a href="/assistants/{}/versions">What changed in each version</a></p>"#,
            esc(name)
        )
    } else {
        String::new()
    };
    let warning = if kind == ItemKind::Skill {
        ""
    } else {
        r#"<p class="note">Everything here was written by users. Read it before you install it.</p>"#
    };
    let panel = format!(
        r#"<aside class="panel" aria-label="Install">{counts}<p class="lbl">Installs version {ver} (the newest)</p>{control}{warning}<h2 class="rh">Versions</h2><ul class="vers">{versions}</ul>{all_versions}</aside>"#,
        ver = esc(&it.latest),
    );

    // The text.
    let works = if it.works_with.iter().any(|w| w == format::WORKS_WITH_ANY) {
        "Any agent.".to_string()
    } else {
        format!(
            "{}.",
            it.works_with
                .iter()
                .map(|w| esc(&works_label(w)))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let works = if kind == ItemKind::Memory {
        String::new()
    } else {
        format!("<h2>Works with</h2><p>{works}</p>")
    };
    let tags = if it.tags.is_empty() {
        String::new()
    } else {
        let li: String = it
            .tags
            .iter()
            .map(|t| format!(r#"<li class="tg">{}</li>"#, esc(t)))
            .collect();
        format!(r#"<h2>Tags</h2><ul class="tags">{li}</ul>"#)
    };
    let pre = |heading: &str, text: &str| {
        format!(r#"<h2>{heading}</h2><pre class="doc">{}</pre>"#, esc(text))
    };
    let (before, text) = match kind {
        ItemKind::Skill => (
            String::new(),
            pre(
                &format!("Instructions (version {})", esc(&it.latest)),
                &doc.body,
            ),
        ),
        ItemKind::Assistant => {
            let preset = format::parse_preset_body(&doc.body);
            let mut before = comes_with(hub, &ctx, &all, &it.requires, &on_server)?;
            if !it.assistant_name.trim().is_empty() {
                before.push_str(&format!(
                    "<h2>Suggested name</h2><p>{}</p>",
                    esc(&it.assistant_name)
                ));
            }
            (before, pre("Its job", &preset.job))
        }
        ItemKind::Memory => {
            let rows: String = notes
                .iter()
                .map(|n| {
                    format!(
                        r#"<li><span>{}</span><p>{}</p></li>"#,
                        esc(&n.category),
                        esc(&n.text)
                    )
                })
                .collect();
            (
                String::new(),
                format!(
                    r#"<h2>All {} note{}</h2><ul class="memrows">{rows}</ul>"#,
                    notes.len(),
                    plural(notes.len() as u64)
                ),
            )
        }
    };
    let crumb = if kind == ItemKind::Memory {
        let mut pairs: Vec<(String, String)> = ctx
            .site_param()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        pairs.push(("type".into(), "memory".into()));
        format!(r#"<a href="{}">Memory</a>"#, esc(&href("/", &pairs)))
    } else if ctx.site == Site::Team {
        esc(it.category.label())
    } else {
        let mut pairs: Vec<(String, String)> = ctx
            .site_param()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        if (ctx.site == Site::Assistant) != (kind == ItemKind::Assistant) {
            pairs.push(("type".into(), "all".into()));
        }
        pairs.push(("cat".into(), it.category.as_str().into()));
        format!(
            r#"<a href="{}">{}</a>"#,
            esc(&href("/", &pairs)),
            esc(it.category.label())
        )
    };
    let used_by = if kind == ItemKind::Memory {
        let n = all
            .iter()
            .filter(|a| {
                a.requires.iter().any(|d| {
                    d.kind == DepKind::Memory && d.source == DepSource::Hub && d.name == name
                })
            })
            .count();
        format!(
            " · {} note{} · used by {n} assistant{}",
            notes.len(),
            plural(notes.len() as u64),
            plural(n as u64)
        )
    } else {
        String::new()
    };
    let dot = it.color.as_deref().map(pages::dot).unwrap_or_default();
    let body = format!(
        r#"<div class="w"><nav class="crumb" aria-label="Breadcrumb"><a href="{market}">Marketplace</a> / {crumb} / {name}</nav><div class="dh"><span class="mo" aria-hidden="true">{ini}</span><div><h1>{dot}{title}</h1><div class="pub">{what} · @{author} · v{ver}{used_by} · {installs} install{s} · updated {updated}</div></div></div><div class="dgrid"><div class="prose"><p class="lead">{desc}</p>{before}{works}{tags}{text}</div>{panel}</div></div>"#,
        market = esc(&ctx.marketplace_link()),
        name = esc(name),
        ini = esc(&pages::initials(&it.title)),
        title = esc(&it.title),
        author = esc(&it.author),
        ver = esc(&it.latest),
        installs = thousands(it.installs),
        s = plural(it.installs),
        updated = esc(&pages::ago(it.updated, now)),
        desc = esc(&it.description),
    );
    Ok(render_wide(&ctx, StatusCode::OK, &it.title, &body))
}
