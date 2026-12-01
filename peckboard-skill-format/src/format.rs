//! `SKILL.md` (and team-memory `.md`) files: a YAML-ish frontmatter block
//! between `---` fences, then a markdown body.
//!
//! Only the flat subset the contract uses is understood — `key: value`
//! scalars (plain, `"double"` or `'single'` quoted) and string lists, inline
//! (`[a, b]`) or block (`- a` lines). Unknown keys are ignored, so a
//! Claude-native skill with extra fields still parses. No YAML dependency:
//! the format is ours on both ends.

use std::collections::BTreeMap;

/// A parsed frontmatter value.
#[derive(Debug, Clone, PartialEq)]
pub enum FmValue {
    Scalar(String),
    List(Vec<String>),
}

impl FmValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            FmValue::Scalar(s) => Some(s),
            FmValue::List(_) => None,
        }
    }

    pub fn as_list(&self) -> Vec<String> {
        match self {
            FmValue::List(v) => v.clone(),
            // `tags: review` — a lone scalar reads as a one-item list.
            FmValue::Scalar(s) if !s.is_empty() => vec![s.clone()],
            FmValue::Scalar(_) => Vec::new(),
        }
    }
}

/// Split `text` into its frontmatter map and body. Text with no leading
/// `---` fence is all body.
pub fn split_frontmatter(text: &str) -> (BTreeMap<String, FmValue>, String) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end() != "---" {
        return (BTreeMap::new(), text.to_string());
    }
    let mut fm_lines: Vec<&str> = Vec::new();
    let mut consumed = first.len();
    let mut closed = false;
    for line in lines.by_ref() {
        consumed += line.len();
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        fm_lines.push(line.trim_end_matches(['\n', '\r']));
    }
    if !closed {
        return (BTreeMap::new(), text.to_string());
    }
    let body = text[consumed..].to_string();
    (parse_fm_lines(&fm_lines), body)
}

fn parse_fm_lines(lines: &[&str]) -> BTreeMap<String, FmValue> {
    let mut map = BTreeMap::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.trim().is_empty() || line.trim_start().starts_with('#') || line.starts_with(' ') {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_string();
        let rest = strip_comment(rest.trim());
        if rest.is_empty() {
            // Block list (`- item` lines) or an empty scalar.
            let mut items = Vec::new();
            while i < lines.len() {
                let l = lines[i].trim_start();
                if let Some(item) = l.strip_prefix("- ").or_else(|| (l == "-").then_some("")) {
                    items.push(unquote(item.trim()));
                    i += 1;
                } else if l.is_empty() {
                    i += 1;
                } else {
                    break;
                }
            }
            if items.is_empty() {
                map.insert(key, FmValue::Scalar(String::new()));
            } else {
                map.insert(key, FmValue::List(items));
            }
        } else if let Some(inner) = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            let items = split_inline_list(inner)
                .into_iter()
                .map(|s| unquote(s.trim()))
                .filter(|s| !s.is_empty())
                .collect();
            map.insert(key, FmValue::List(items));
        } else {
            map.insert(key, FmValue::Scalar(unquote(rest)));
        }
    }
    map
}

/// Drop a trailing ` # comment` from an unquoted value.
fn strip_comment(v: &str) -> &str {
    if v.starts_with('"') || v.starts_with('\'') {
        return v;
    }
    match v.find(" #") {
        Some(i) => v[..i].trim_end(),
        None => v,
    }
}

/// Split `a, "b, c", d` on commas outside quotes.
fn split_inline_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                cur.push(c);
            }
            (Some(q), _) if c == q => {
                quote = None;
                cur.push(c);
            }
            (None, ',') => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn unquote(v: &str) -> String {
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(o) => out.push(o),
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        v[1..v.len() - 1].replace("''", "'")
    } else {
        v.to_string()
    }
}

/// Quote a scalar when plain YAML would misread it.
pub fn yaml_scalar(v: &str) -> String {
    let needs = v.is_empty()
        || v.contains(": ")
        || v.contains(" #")
        || v.contains('\n')
        || v.ends_with(':')
        || v.starts_with(|c: char| {
            matches!(
                c,
                '-' | '['
                    | ']'
                    | '{'
                    | '}'
                    | '#'
                    | '&'
                    | '*'
                    | '!'
                    | '|'
                    | '>'
                    | '\''
                    | '"'
                    | '%'
                    | '@'
                    | '`'
                    | ' '
            )
        })
        || v.ends_with(' ');
    if !needs {
        return v.to_string();
    }
    let escaped = v
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n");
    format!("\"{escaped}\"")
}

fn yaml_list(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| {
            if s.contains(',') || s.contains(']') || s.contains('[') {
                format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                yaml_scalar(s)
            }
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// What a document in the skills system is. Both kinds share the storage,
/// the sources, versions, publishing and the content guard; they differ in
/// where they are filed and in what the body means.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Instructions an agent session loads (`skills/<name>/<ver>/SKILL.md`).
    #[default]
    Skill,
    /// A ready-made voice assistant: the body is a [`PresetBody`]
    /// (`assistants/<name>/<ver>/ASSISTANT.md`).
    Assistant,
    /// Notes an assistant starts with: the body is one note per line
    /// ([`parse_memory_notes`]), filed at `memory/<name>/<ver>/MEMORY.md`.
    /// A directory per item, so it never collides with a team-memory note
    /// (`memory/<slug>.md`, a file).
    Memory,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Skill => "skill",
            Kind::Assistant => "assistant",
            Kind::Memory => "memory",
        }
    }

    /// A missing `kind` is a skill: every document written before kinds
    /// existed. An unknown one is refused rather than read as a skill.
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "" | "skill" => Some(Kind::Skill),
            "assistant" => Some(Kind::Assistant),
            "memory" => Some(Kind::Memory),
            _ => None,
        }
    }

    /// The top-level directory this kind is filed under, in a team repo and
    /// in the hub's URLs. A separate directory per kind is what keeps a
    /// preset out of the skill list of an install that predates kinds.
    pub fn dir(self) -> &'static str {
        match self {
            Kind::Skill => "skills",
            Kind::Assistant => "assistants",
            Kind::Memory => "memory",
        }
    }

    pub fn file(self) -> &'static str {
        match self {
            Kind::Skill => "SKILL.md",
            Kind::Assistant => "ASSISTANT.md",
            Kind::Memory => "MEMORY.md",
        }
    }
}

/// What a marketplace item is about: the filter chips on the hub's
/// catalogs. A fixed list — adding one is a change to this crate, made on
/// both sides at once.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Coding,
    Design,
    Devops,
    Writing,
    Research,
    Home,
    /// Every document written before categories existed.
    #[default]
    Other,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::Coding,
        Category::Design,
        Category::Devops,
        Category::Writing,
        Category::Research,
        Category::Home,
        Category::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Category::Coding => "coding",
            Category::Design => "design",
            Category::Devops => "devops",
            Category::Writing => "writing",
            Category::Research => "research",
            Category::Home => "home",
            Category::Other => "other",
        }
    }

    /// What a person reads on a filter chip.
    pub fn label(self) -> &'static str {
        match self {
            Category::Coding => "Coding",
            Category::Design => "Design",
            Category::Devops => "DevOps",
            Category::Writing => "Writing",
            Category::Research => "Research",
            Category::Home => "Home",
            Category::Other => "Other",
        }
    }

    /// A missing `category` is [`Category::Other`]; an unknown one is
    /// refused (as for `kind`), never guessed.
    pub fn parse(s: &str) -> Option<Category> {
        if s.is_empty() {
            return Some(Category::Other);
        }
        Category::ALL.into_iter().find(|c| c.as_str() == s)
    }
}

/// `works_with` entry meaning "any agent". Alone or not at all.
pub const WORKS_WITH_ANY: &str = "any";
/// Most entries a `works_with` list may hold.
pub const MAX_WORKS_WITH: usize = 8;
/// Longest `works_with` entry, in bytes.
pub const MAX_WORKS_WITH_ID_LEN: usize = 24;
/// The provider ids the websites have a label for. Any other well-formed id
/// is accepted (a third-party provider, or one added after this build), so
/// an older install never refuses a document that names a newer provider;
/// it is shown as the id itself.
pub const KNOWN_WORKS_WITH: &[(&str, &str)] = &[
    ("any", "Any agent"),
    ("claude", "Claude"),
    ("codex", "Codex"),
    ("grok", "Grok"),
    ("cursor", "Cursor"),
    ("kimi", "Kimi"),
    ("ollama", "Ollama"),
];

/// `[a-z][a-z0-9-]{0,23}` — the provider-id prefix of a model id
/// (`claude:…`), or [`WORKS_WITH_ANY`].
pub fn valid_works_with_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_WORKS_WITH_ID_LEN
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Check and normalise a `works_with` list: an empty list is `[any]`,
/// duplicates are dropped (first one kept), `any` may not be combined with
/// a provider, at most [`MAX_WORKS_WITH`] entries.
pub fn normalize_works_with(items: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for raw in items {
        let id = raw.trim();
        if !valid_works_with_id(id) {
            return Err(format!(
                "works_with entries are provider ids like claude or codex (got '{id}')"
            ));
        }
        if !out.iter().any(|o| o == id) {
            // Bail as soon as the list is too long, so a huge list never
            // costs more than MAX_WORKS_WITH comparisons per entry.
            if out.len() == MAX_WORKS_WITH {
                return Err(format!(
                    "works_with may name at most {MAX_WORKS_WITH} providers"
                ));
            }
            out.push(id.to_string());
        }
    }
    if out.is_empty() {
        return Ok(vec![WORKS_WITH_ANY.to_string()]);
    }
    if out.len() > 1 && out.iter().any(|o| o == WORKS_WITH_ANY) {
        return Err("works_with: 'any' can't be combined with a provider".into());
    }
    Ok(out)
}

/// The default `works_with`: `[any]`.
pub fn works_with_any() -> Vec<String> {
    vec![WORKS_WITH_ANY.to_string()]
}

fn is_works_with_any(v: &[String]) -> bool {
    v.len() == 1 && v[0] == WORKS_WITH_ANY
}

/// A `SKILL.md` document.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillDoc {
    pub name: String,
    pub description: String,
    pub version: String,
    pub tags: Vec<String>,
    pub groups: Vec<String>,
    pub kind: Kind,
    /// Marketplace category; [`Category::Other`] when the document has none.
    pub category: Category,
    /// Agents it is written for, normalised by [`normalize_works_with`];
    /// `[any]` when the document has none.
    pub works_with: Vec<String>,
    pub body: String,
}

impl Default for SkillDoc {
    fn default() -> Self {
        SkillDoc {
            name: String::new(),
            description: String::new(),
            version: String::new(),
            tags: Vec::new(),
            groups: Vec::new(),
            kind: Kind::Skill,
            category: Category::Other,
            works_with: works_with_any(),
            body: String::new(),
        }
    }
}

/// Parse a `SKILL.md`. `name` and `version` are required; `category` and
/// `works_with` are optional but refused when malformed. This is the one
/// check both the hub (on publish) and PeckBoard (on read) run.
pub fn parse_skill(text: &str) -> Result<SkillDoc, String> {
    let (fm, body) = split_frontmatter(text);
    let get = |k: &str| fm.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let name = get("name");
    if !valid_skill_name(&name) {
        return Err(format!("invalid or missing skill name '{name}'"));
    }
    let version = get("version");
    if semver::Version::parse(&version).is_err() {
        return Err(format!("invalid or missing semver version '{version}'"));
    }
    let kind =
        Kind::parse(&get("kind")).ok_or_else(|| format!("unknown kind '{}'", get("kind")))?;
    let category = match fm.get("category") {
        None => Category::Other,
        Some(FmValue::Scalar(s)) => Category::parse(s.trim()).ok_or_else(|| {
            format!(
                "unknown category '{s}' (use one of: {})",
                Category::ALL.map(Category::as_str).join(", ")
            )
        })?,
        Some(FmValue::List(_)) => return Err("category must be a single value".into()),
    };
    let works_with = normalize_works_with(
        &fm.get("works_with")
            .map(FmValue::as_list)
            .unwrap_or_default(),
    )?;
    Ok(SkillDoc {
        name,
        description: get("description"),
        version,
        tags: fm.get("tags").map(FmValue::as_list).unwrap_or_default(),
        groups: fm.get("groups").map(FmValue::as_list).unwrap_or_default(),
        kind,
        category,
        works_with,
        body: body.trim_start_matches(['\n', '\r']).to_string(),
    })
}

/// Render a `SKILL.md` (the exact shape the contract specifies). `kind`,
/// `category` and `works_with` are written only when they differ from the
/// default, so a document that uses none of them renders byte-identically
/// to before they existed (the hub signs its SHA-256).
pub fn serialize_skill(doc: &SkillDoc) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("name: {}\n", doc.name));
    out.push_str(&format!("description: {}\n", yaml_scalar(&doc.description)));
    out.push_str(&format!("version: {}\n", doc.version));
    out.push_str(&format!("tags: {}\n", yaml_list(&doc.tags)));
    out.push_str(&format!("groups: {}\n", yaml_list(&doc.groups)));
    if doc.kind != Kind::Skill {
        out.push_str(&format!("kind: {}\n", doc.kind.as_str()));
    }
    if doc.category != Category::Other {
        out.push_str(&format!("category: {}\n", doc.category.as_str()));
    }
    if !doc.works_with.is_empty() && !is_works_with_any(&doc.works_with) {
        out.push_str(&format!("works_with: {}\n", yaml_list(&doc.works_with)));
    }
    out.push_str("---\n");
    out.push_str(&doc.body);
    if !doc.body.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// What an assistant preset carries besides the shared skill fields. It is
/// the *body* of a [`Kind::Assistant`] document: a small frontmatter block
/// (`title`, `assistant_name`, `color`) followed by the job text. Keeping it
/// in the body means every layer that stores or moves a skill body (version
/// rows, the hub, a team repo) carries a preset unchanged.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct PresetBody {
    /// What the gallery calls it ("Project Manager").
    pub title: String,
    /// The spoken name a new assistant starts with; may be empty.
    pub assistant_name: String,
    /// Chip colour, `#rrggbb`.
    pub color: String,
    pub job: String,
    /// The parts it brings along, one `requires:` line each, kept as
    /// written; read them with [`PresetBody::dependencies`]. Each carries
    /// its own scope ([`DepSource`]), never wider than the preset's
    /// ([`check_part_scopes`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
}

pub const MAX_PRESET_TITLE_CHARS: usize = 60;
pub const MAX_PRESET_NAME_CHARS: usize = 24;
pub const MAX_PRESET_JOB_CHARS: usize = 4000;
/// The colour a preset without a valid one is shown in.
pub const DEFAULT_PRESET_COLOR: &str = "#3b82f6";

/// Read a preset body. Never fails: text without the frontmatter block is
/// all job. Call [`validate_preset`] before trusting the fields.
pub fn parse_preset_body(body: &str) -> PresetBody {
    let (fm, job) = split_frontmatter(body);
    let get = |k: &str| fm.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    PresetBody {
        title: get("title"),
        assistant_name: get("assistant_name"),
        color: get("color"),
        job: job.trim_start_matches(['\n', '\r']).to_string(),
        requires: fm.get("requires").map(|v| v.as_list()).unwrap_or_default(),
    }
}

pub fn serialize_preset_body(p: &PresetBody) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("title: {}\n", yaml_scalar(&p.title)));
    out.push_str(&format!(
        "assistant_name: {}\n",
        yaml_scalar(&p.assistant_name)
    ));
    out.push_str(&format!("color: {}\n", yaml_scalar(&p.color)));
    // Written only when there are parts, so a preset without any renders
    // byte-identically to one written before dependencies existed.
    if !p.requires.is_empty() {
        out.push_str("requires:\n");
        for line in &p.requires {
            out.push_str(&format!("  - {}\n", yaml_scalar(line)));
        }
    }
    out.push_str("---\n");
    out.push_str(&p.job);
    if !p.job.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// `#rrggbb`.
pub fn valid_color(c: &str) -> bool {
    let b = c.as_bytes();
    b.len() == 7 && b[0] == b'#' && b[1..].iter().all(|x| x.is_ascii_hexdigit())
}

/// The rules a preset must meet to be stored, shared or shown. The same
/// check runs on the server that saves it and on the hub that accepts it.
pub fn validate_preset(p: &PresetBody) -> Result<(), String> {
    let title = p.title.trim();
    if title.is_empty() {
        return Err("give the preset a title".into());
    }
    if title.chars().count() > MAX_PRESET_TITLE_CHARS || title.contains(['\n', '\r']) {
        return Err(format!(
            "the title must be one line of at most {MAX_PRESET_TITLE_CHARS} characters"
        ));
    }
    let name = p.assistant_name.trim();
    if name.chars().count() > MAX_PRESET_NAME_CHARS
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '\'')
    {
        return Err(format!(
            "the assistant name may use letters, digits, spaces, - and ', at most {MAX_PRESET_NAME_CHARS} characters"
        ));
    }
    if !valid_color(&p.color) {
        return Err("the colour must look like #3b82f6".into());
    }
    if p.job.trim().is_empty() {
        return Err("the job must not be empty".into());
    }
    if p.job.chars().count() > MAX_PRESET_JOB_CHARS {
        return Err(format!(
            "the job must be at most {MAX_PRESET_JOB_CHARS} characters"
        ));
    }
    p.dependencies()?;
    Ok(())
}

/// What an assistant dependency is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepKind {
    /// A skill, pinned to one version.
    Skill,
    /// A memory bundle: notes the new assistant starts with.
    Memory,
}

impl DepKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DepKind::Skill => "skill",
            DepKind::Memory => "memory",
        }
    }

    pub fn parse(s: &str) -> Option<DepKind> {
        match s {
            "skill" => Some(DepKind::Skill),
            "memory" => Some(DepKind::Memory),
            _ => None,
        }
    }
}

/// Where one part of a preset lives, which is also who can get it: every
/// dependency carries its own scope, independent of the preset's. Written
/// `hub`, `team:<team_id>` or `local`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum DepSource {
    /// The public hub: the part is public already.
    Hub,
    /// That team's skill source. Stays there whatever the preset's own
    /// scope (never uploaded to the hub); only members of the team get it.
    Team(String),
    /// This server's own source. Only in a private preset.
    Local,
}

impl DepSource {
    pub fn parse(s: &str) -> Option<DepSource> {
        match s {
            "hub" => Some(DepSource::Hub),
            "local" => Some(DepSource::Local),
            _ => s
                .strip_prefix("team:")
                .filter(|id| crate::actions::valid_team_id(id))
                .map(|id| DepSource::Team(id.to_string())),
        }
    }

    /// Who can get a part from this source.
    pub fn scope(&self) -> Scope {
        match self {
            DepSource::Hub => Scope::Public,
            DepSource::Team(id) => Scope::Team(id.clone()),
            DepSource::Local => Scope::Private,
        }
    }
}

impl std::fmt::Display for DepSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DepSource::Hub => f.write_str("hub"),
            DepSource::Team(id) => write!(f, "team:{id}"),
            DepSource::Local => f.write_str("local"),
        }
    }
}

impl From<DepSource> for String {
    fn from(s: DepSource) -> String {
        s.to_string()
    }
}

impl TryFrom<String> for DepSource {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        DepSource::parse(&s).ok_or_else(|| format!("unknown dependency source '{s}'"))
    }
}

/// Who can find and install an item, given where it is stored: this
/// server's own source, a team's source, or the public hub.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Scope {
    Private,
    Team(String),
    Public,
}

/// One part an assistant preset brings along. In the preset body it is one
/// `requires:` line, `<kind> <name> <version> <source>`, e.g.
/// `skill home-scenes 1.0.2 hub` or `memory home-notes 1.1.0 team:<id>`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetDependency {
    pub kind: DepKind,
    pub name: String,
    /// The exact version installed (semver, never a range).
    pub version: String,
    pub source: DepSource,
}

pub const MAX_PRESET_REQUIRES: usize = 16;

/// What an installer that is not in the part's team is told.
pub const NOT_INCLUDED_TEAM_ONLY: &str = "not included (team members only)";

impl PresetDependency {
    pub fn parse(line: &str) -> Result<PresetDependency, String> {
        let bad = || {
            format!(
                "the dependency '{line}' must read <skill|memory> <name> <version> <hub|team:<id>|local>"
            )
        };
        let mut it = line.split_whitespace();
        let (Some(kind), Some(name), Some(version), Some(source), None) =
            (it.next(), it.next(), it.next(), it.next(), it.next())
        else {
            return Err(bad());
        };
        let kind = DepKind::parse(kind).ok_or_else(bad)?;
        let name_ok = match kind {
            DepKind::Skill => valid_skill_name(name),
            DepKind::Memory => valid_name(name),
        };
        if !name_ok || semver::Version::parse(version).is_err() {
            return Err(bad());
        }
        let source = DepSource::parse(source).ok_or_else(bad)?;
        Ok(PresetDependency {
            kind,
            name: name.to_string(),
            version: version.to_string(),
            source,
        })
    }

    /// The `requires:` line for this part.
    pub fn line(&self) -> String {
        format!(
            "{} {} {} {}",
            self.kind.as_str(),
            self.name,
            self.version,
            self.source
        )
    }

    /// Whether the installing server gets this part. `is_member` answers
    /// from the server's own verified team list, never from the hub.
    pub fn availability(&self, is_member: impl Fn(&str) -> bool) -> PartAvailability {
        match &self.source {
            DepSource::Team(id) if !is_member(id) => PartAvailability::TeamMembersOnly {
                team_id: id.clone(),
            },
            _ => PartAvailability::Included,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartAvailability {
    Included,
    /// The preset installs without it, and the installer is told
    /// [`NOT_INCLUDED_TEAM_ONLY`].
    TeamMembersOnly {
        team_id: String,
    },
}

/// How a hub page shows a part only a team can get: the team's public
/// listing name when it has one. Never the part's content, which the hub
/// does not have.
pub fn members_only_label(team_name: Option<&str>) -> String {
    match team_name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("{n} members only"),
        None => "Team members only".to_string(),
    }
}

impl PresetBody {
    /// The `requires:` lines, read. Fails on a malformed or repeated part,
    /// or more than [`MAX_PRESET_REQUIRES`].
    pub fn dependencies(&self) -> Result<Vec<PresetDependency>, String> {
        if self.requires.len() > MAX_PRESET_REQUIRES {
            return Err(format!(
                "a preset can bring at most {MAX_PRESET_REQUIRES} skills and memories"
            ));
        }
        let mut out: Vec<PresetDependency> = Vec::with_capacity(self.requires.len());
        for line in &self.requires {
            let d = PresetDependency::parse(line)?;
            if out.iter().any(|o| o.kind == d.kind && o.name == d.name) {
                return Err(format!(
                    "the {} '{}' is listed twice",
                    d.kind.as_str(),
                    d.name
                ));
            }
            out.push(d);
        }
        Ok(out)
    }

    /// The parts the hub resolves when the preset is published: only `hub`
    /// ones. A team part is never resolved by the hub, so it never makes
    /// the hub refuse a preset.
    pub fn hub_dependencies(&self) -> Result<Vec<PresetDependency>, String> {
        Ok(self
            .dependencies()?
            .into_iter()
            .filter(|d| d.source == DepSource::Hub)
            .collect())
    }
}

/// Per-part scope: no part is shared more widely than the preset.
/// - public preset: `hub` and `team:<any>` parts;
/// - team preset: `hub` and its own `team:<id>` parts;
/// - private preset: any, `local` included.
///
/// A `hub` part links something already public, so it widens nothing. A
/// `local` part is never allowed in a shared preset: nothing off this server
/// could get it. Runs where a preset is published or pushed to a source,
/// with the scope of that source; [`validate_preset`] checks only the shape.
pub fn check_part_scopes(p: &PresetBody, preset: &Scope) -> Result<(), String> {
    for d in p.dependencies()? {
        match (&d.source, preset) {
            (DepSource::Hub, _)
            | (DepSource::Team(_), Scope::Public | Scope::Private)
            | (DepSource::Local, Scope::Private) => {}
            (DepSource::Team(t), Scope::Team(own)) if t == own => {}
            (DepSource::Team(_), Scope::Team(_)) => {
                return Err(format!(
                    "the {} '{}' belongs to another team: a team preset can only bring parts from its own team or the public hub",
                    d.kind.as_str(),
                    d.name
                ));
            }
            (DepSource::Local, _) => {
                return Err(format!(
                    "the {} '{}' is only on this server: share it first, or leave it out",
                    d.kind.as_str(),
                    d.name
                ));
            }
        }
    }
    Ok(())
}

/// Most changelog lines one version carries.
pub const MAX_CHANGES: usize = 12;
/// Longest changelog line, in chars.
pub const MAX_CHANGE_CHARS: usize = 200;

/// A version's changelog: the optional frontmatter list `changes:`. It is
/// not part of [`SkillDoc`] (a document without it renders byte-identically
/// as before); the hub reads it from the stored text. Empty when absent.
pub fn changelog(text: &str) -> Result<Vec<String>, String> {
    let (fm, _) = split_frontmatter(text);
    let items = match fm.get("changes") {
        None => return Ok(Vec::new()),
        Some(FmValue::Scalar(s)) if s.trim().is_empty() => return Ok(Vec::new()),
        Some(FmValue::Scalar(_)) => return Err("changes must be a list".into()),
        Some(FmValue::List(items)) => items,
    };
    if items.len() > MAX_CHANGES {
        return Err(format!("changes can have at most {MAX_CHANGES} lines"));
    }
    items
        .iter()
        .map(|line| {
            let line = line.trim();
            if line.is_empty()
                || line.chars().count() > MAX_CHANGE_CHARS
                || line.chars().any(char::is_control)
            {
                return Err(format!(
                    "each change must be one line of 1 to {MAX_CHANGE_CHARS} characters"
                ));
            }
            Ok(line.to_string())
        })
        .collect()
}

/// A team-memory note (`memory/<slug>.md`, frontmatter `title`, `updated`).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct MemoryDoc {
    pub slug: String,
    pub title: String,
    pub updated: String,
    pub body: String,
}

pub fn parse_memory(slug: &str, text: &str) -> MemoryDoc {
    let (fm, body) = split_frontmatter(text);
    let get = |k: &str| fm.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let title = get("title");
    MemoryDoc {
        slug: slug.to_string(),
        title: if title.is_empty() {
            slug.to_string()
        } else {
            title
        },
        updated: get("updated"),
        body: body.trim_start_matches(['\n', '\r']).to_string(),
    }
}

pub fn serialize_memory(doc: &MemoryDoc) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("title: {}\n", yaml_scalar(&doc.title)));
    out.push_str(&format!("updated: {}\n", yaml_scalar(&doc.updated)));
    out.push_str("---\n");
    out.push_str(&doc.body);
    if !doc.body.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// What a memory note records. A fixed list, so a hub page and every server
/// show the same words.
pub const MEMORY_NOTE_CATEGORIES: &[&str] =
    &["fact", "preference", "convention", "decision", "pending"];
/// Most notes one memory item holds (an assistant's own pool holds 200).
pub const MAX_MEMORY_NOTES: usize = 200;
/// Longest note, in chars (the same cap as one assistant note).
pub const MAX_MEMORY_NOTE_CHARS: usize = 2_000;

/// One note of a [`Kind::Memory`] item. In the body it is one line,
/// `- <category>: <text>`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemoryNote {
    pub category: String,
    pub text: String,
}

impl MemoryNote {
    /// A note from free text: whitespace (newlines included) folded to
    /// single spaces, an unknown category read as `fact`.
    pub fn new(category: &str, text: &str) -> MemoryNote {
        let category = category.trim().to_ascii_lowercase();
        MemoryNote {
            category: if MEMORY_NOTE_CATEGORIES.contains(&category.as_str()) {
                category
            } else {
                "fact".to_string()
            },
            text: text.split_whitespace().collect::<Vec<_>>().join(" "),
        }
    }
}

/// Read a memory item's body. Blank lines are skipped; every other line
/// must be `- <category>: <text>`. Runs [`validate_memory_notes`].
pub fn parse_memory_notes(body: &str) -> Result<Vec<MemoryNote>, String> {
    let mut out = Vec::new();
    for (i, raw) in body.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let bad = || format!("line {}: a note must read '- <category>: <text>'", i + 1);
        let rest = line.strip_prefix("- ").ok_or_else(bad)?;
        let (category, text) = rest.split_once(':').ok_or_else(bad)?;
        let category = category.trim();
        if !MEMORY_NOTE_CATEGORIES.contains(&category) {
            return Err(format!(
                "line {}: unknown category '{category}' (use one of: {})",
                i + 1,
                MEMORY_NOTE_CATEGORIES.join(", ")
            ));
        }
        out.push(MemoryNote {
            category: category.to_string(),
            text: text.trim().to_string(),
        });
    }
    validate_memory_notes(&out)?;
    Ok(out)
}

/// The body of a memory item: one `- <category>: <text>` line per note.
pub fn serialize_memory_notes(notes: &[MemoryNote]) -> String {
    let mut out = String::new();
    for n in notes {
        out.push_str(&format!("- {}: {}\n", n.category, n.text));
    }
    out
}

/// The rules a memory item must meet to be stored, shared or shown: at
/// least one note, at most [`MAX_MEMORY_NOTES`], each one non-empty line of
/// at most [`MAX_MEMORY_NOTE_CHARS`] in a known category.
pub fn validate_memory_notes(notes: &[MemoryNote]) -> Result<(), String> {
    if notes.is_empty() {
        return Err("a memory item needs at least one note".into());
    }
    if notes.len() > MAX_MEMORY_NOTES {
        return Err(format!(
            "a memory item can hold at most {MAX_MEMORY_NOTES} notes"
        ));
    }
    for (i, n) in notes.iter().enumerate() {
        if !MEMORY_NOTE_CATEGORIES.contains(&n.category.as_str()) {
            return Err(format!("note {}: unknown category '{}'", i + 1, n.category));
        }
        let text = n.text.trim();
        if text.is_empty() {
            return Err(format!("note {} is empty", i + 1));
        }
        if text.contains(['\n', '\r']) || text.chars().count() > MAX_MEMORY_NOTE_CHARS {
            return Err(format!(
                "note {} must be one line of at most {MAX_MEMORY_NOTE_CHARS} characters",
                i + 1
            ));
        }
    }
    Ok(())
}

/// `^[a-z0-9][a-z0-9-]{0,63}$` — skill names and group/memory slugs.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `[a-z0-9-]{2,32}` — publisher handles on the skills hub.
pub fn valid_handle(handle: &str) -> bool {
    (2..=32).contains(&handle.len())
        && handle
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// A skills-hub fork name, `<name>@<handle>`, split into its parts.
pub fn split_fork_name(name: &str) -> Option<(&str, &str)> {
    let (base, handle) = name.split_once('@')?;
    (valid_name(base) && valid_handle(handle)).then_some((base, handle))
}

/// A name a `SKILL.md` may carry: a plain skill name ([`valid_name`]) or a
/// skills-hub fork name (`<name>@<handle>`).
pub fn valid_skill_name(name: &str) -> bool {
    valid_name(name) || split_fork_name(name).is_some()
}

/// Set top-level frontmatter scalars (`key: value`), keeping every other
/// byte of `text` as it was. Keys that aren't present are added at the end
/// of the frontmatter; text without frontmatter gets one.
pub fn set_frontmatter_scalars(text: &str, fields: &[(&str, &str)]) -> String {
    let render = |k: &str, v: &str| format!("{k}: {}", yaml_scalar(v));
    let bom = text.starts_with('\u{feff}');
    let src = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = src.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    let mut out = String::with_capacity(text.len() + 64);
    if bom {
        out.push('\u{feff}');
    }
    let fresh = |out: &mut String| {
        out.push_str("---\n");
        for (k, v) in fields {
            out.push_str(&render(k, v));
            out.push('\n');
        }
        out.push_str("---\n");
    };
    if first.trim_end() != "---"
        || !src[first.len()..]
            .split_inclusive('\n')
            .any(|l| l.trim_end() == "---")
    {
        fresh(&mut out);
        out.push_str(src);
        return out;
    }
    out.push_str(first);
    let mut done = vec![false; fields.len()];
    for line in lines.by_ref() {
        if line.trim_end() == "---" {
            for (i, (k, v)) in fields.iter().enumerate() {
                if !done[i] {
                    out.push_str(&render(k, v));
                    out.push('\n');
                }
            }
            out.push_str(line);
            break;
        }
        let hit = (!line.starts_with([' ', '\t', '#']))
            .then(|| line.split_once(':'))
            .flatten()
            .and_then(|(key, _)| fields.iter().position(|(k, _)| *k == key.trim()));
        match hit {
            Some(i) => {
                let eol = &line[line.trim_end_matches(['\n', '\r']).len()..];
                out.push_str(&render(fields[i].0, fields[i].1));
                out.push_str(eol);
                done[i] = true;
            }
            None => out.push_str(line),
        }
    }
    for rest in lines {
        out.push_str(rest);
    }
    out
}

/// Semver bump kinds accepted by `PUT /api/skills/{id}`.
pub fn bump_version(current: &str, kind: &str) -> Result<String, String> {
    let mut v = semver::Version::parse(current)
        .map_err(|_| format!("current version '{current}' is not semver"))?;
    match kind {
        "patch" => v.patch += 1,
        "minor" => {
            v.minor += 1;
            v.patch = 0;
        }
        "major" => {
            v.major += 1;
            v.minor = 0;
            v.patch = 0;
        }
        other => {
            return Err(format!(
                "invalid bump '{other}' — use patch, minor or major"
            ));
        }
    }
    v.pre = semver::Prerelease::EMPTY;
    v.build = semver::BuildMetadata::EMPTY;
    Ok(v.to_string())
}

/// Sort version labels newest first (unparseable labels last, by text).
pub fn sort_versions_desc(versions: &mut [String]) {
    versions.sort_by(
        |a, b| match (semver::Version::parse(a), semver::Version::parse(b)) {
            (Ok(x), Ok(y)) => y.cmp(&x),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => b.cmp(a),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_roundtrips_through_frontmatter() {
        let doc = SkillDoc {
            name: "pr-review-checklist".into(),
            description: "Use it: when reviewing a PR # carefully".into(),
            version: "1.2.0".into(),
            tags: vec!["review".into(), "git".into()],
            groups: vec!["pr-review".into()],
            kind: Kind::Skill,
            body: "# Steps\n\n1. Read the diff.\n".into(),
            ..Default::default()
        };
        let text = serialize_skill(&doc);
        assert!(text.starts_with("---\nname: pr-review-checklist\n"));
        assert_eq!(parse_skill(&text).unwrap(), doc);
    }

    #[test]
    fn parses_contract_example_with_comments_and_block_lists() {
        let text = "---\nname: pr-review-checklist        # kebab-case\ndescription: One line, when to use it\nversion: 1.2.0                   # semver\ntags:\n  - review\n  - git\ngroups: [pr-review]\nextra: ignored\n---\nbody\n";
        let doc = parse_skill(text).unwrap();
        assert_eq!(doc.name, "pr-review-checklist");
        assert_eq!(doc.version, "1.2.0");
        assert_eq!(doc.tags, vec!["review", "git"]);
        assert_eq!(doc.groups, vec!["pr-review"]);
        assert_eq!(doc.body, "body\n");
        assert!(parse_skill("---\nname: Bad Name\nversion: 1.0.0\n---\n").is_err());
        assert!(parse_skill("---\nname: ok\nversion: one\n---\n").is_err());
    }

    #[test]
    fn bumps_follow_semver() {
        assert_eq!(bump_version("1.2.3", "patch").unwrap(), "1.2.4");
        assert_eq!(bump_version("1.2.3", "minor").unwrap(), "1.3.0");
        assert_eq!(bump_version("1.2.3", "major").unwrap(), "2.0.0");
        assert!(bump_version("1.2.3", "huge").is_err());
        let mut v = vec!["1.0.0".to_string(), "1.10.0".into(), "1.2.0".into()];
        sort_versions_desc(&mut v);
        assert_eq!(v, vec!["1.10.0", "1.2.0", "1.0.0"]);
    }

    #[test]
    fn fork_names_and_frontmatter_rewrites() {
        assert!(valid_skill_name("pr-review@alice"));
        assert_eq!(
            split_fork_name("pr-review@alice"),
            Some(("pr-review", "alice"))
        );
        assert!(!valid_skill_name("pr-review@a"));
        assert!(!valid_skill_name("pr-review@alice@bob"));
        assert!(!valid_name("pr-review@alice"));
        assert!(
            valid_handle("k-0a1b2c3d") && !valid_handle("Al") && !valid_handle(&"a".repeat(33))
        );
        let text = "---\nname: pr-review@alice   # fork\ndescription: d\nversion: 1.2.0\nextra: kept\n---\nbody\n";
        let out = set_frontmatter_scalars(text, &[("name", "pr-review"), ("version", "1.3.0")]);
        assert_eq!(
            out,
            "---\nname: pr-review\ndescription: d\nversion: 1.3.0\nextra: kept\n---\nbody\n"
        );
        let doc = parse_skill("---\nname: x@alice\nversion: 1.0.0\n---\nb\n").unwrap();
        assert_eq!(doc.name, "x@alice");
        let added = set_frontmatter_scalars("---\nname: a\n---\nb\n", &[("version", "2.0.0")]);
        assert_eq!(added, "---\nname: a\nversion: 2.0.0\n---\nb\n");
    }

    #[test]
    fn an_assistant_preset_roundtrips_and_a_skill_stays_byte_identical() {
        let body = PresetBody {
            title: "Coder".into(),
            assistant_name: "Dev".into(),
            color: "#3b82f6".into(),
            job: "You look after the code.\n\n---\nSecond part: keep it short.\n".into(),
            ..Default::default()
        };
        validate_preset(&body).unwrap();
        let doc = SkillDoc {
            name: "coder".into(),
            description: "Starts coding sessions".into(),
            version: "1.0.0".into(),
            tags: vec![],
            groups: vec![],
            kind: Kind::Assistant,
            body: serialize_preset_body(&body),
            ..Default::default()
        };
        let text = serialize_skill(&doc);
        assert!(text.contains("\nkind: assistant\n"));
        let back = parse_skill(&text).unwrap();
        assert_eq!(back, doc);
        assert_eq!(parse_preset_body(&back.body), body);

        // A skill carries no kind line, so what the hub signs is unchanged.
        let skill = SkillDoc {
            kind: Kind::Skill,
            body: "b\n".into(),
            ..doc.clone()
        };
        assert!(!serialize_skill(&skill).contains("kind:"));
        assert_eq!(
            parse_skill(&serialize_skill(&skill)).unwrap().kind,
            Kind::Skill
        );
        // An unknown kind is refused, not read as a skill.
        assert!(parse_skill("---\nname: a\nversion: 1.0.0\nkind: robot\n---\nb\n").is_err());

        // A body with no frontmatter is all job text.
        assert_eq!(parse_preset_body("just a job\n").job, "just a job\n");
        let bad = |f: fn(&mut PresetBody)| {
            let mut b = body.clone();
            f(&mut b);
            validate_preset(&b).is_err()
        };
        assert!(bad(|b| b.title.clear()));
        assert!(bad(|b| b.job = " ".into()));
        assert!(bad(|b| b.job = "x".repeat(MAX_PRESET_JOB_CHARS + 1)));
        assert!(bad(|b| b.color = "red; background:url(x)".into()));
        assert!(bad(|b| b.assistant_name = "<b>".into()));
        let mut unnamed = body.clone();
        unnamed.assistant_name.clear();
        validate_preset(&unnamed).unwrap();
    }

    #[test]
    fn item_metadata_defaults_validates_and_roundtrips() {
        // An old document: defaults, and it renders without the new keys.
        let old = "---\nname: a\ndescription: d\nversion: 1.0.0\ntags: []\ngroups: []\n---\nb\n";
        let doc = parse_skill(old).unwrap();
        assert_eq!(doc.category, Category::Other);
        assert_eq!(doc.works_with, vec!["any"]);
        assert_eq!(serialize_skill(&doc), old);

        let doc = SkillDoc {
            name: "deploy".into(),
            version: "1.0.0".into(),
            category: Category::Devops,
            works_with: vec!["claude".into(), "codex".into()],
            body: "b\n".into(),
            ..Default::default()
        };
        let text = serialize_skill(&doc);
        assert!(text.contains("\ncategory: devops\nworks_with: [claude, codex]\n"));
        assert_eq!(parse_skill(&text).unwrap(), doc);

        let with =
            |extra: &str| parse_skill(&format!("---\nname: a\nversion: 1.0.0\n{extra}\n---\nb\n"));
        assert_eq!(with("category: home").unwrap().category, Category::Home);
        assert!(with("category: gaming").is_err());
        assert!(with("category: [home, coding]").is_err());
        // Block list, duplicates dropped, a not-yet-known provider accepted.
        assert_eq!(
            with("works_with:\n  - grok\n  - grok\n  - newbot")
                .unwrap()
                .works_with,
            vec!["grok", "newbot"]
        );
        assert_eq!(with("works_with: []").unwrap().works_with, vec!["any"]);
        assert!(with("works_with: [any, claude]").is_err());
        assert!(with("works_with: [Claude]").is_err());
        assert!(with("works_with: [\"<script>\"]").is_err());
        let nine: Vec<String> = (0..9).map(|i| format!("p{i}")).collect();
        assert!(normalize_works_with(&nine).is_err());
        assert!(normalize_works_with(&nine[..8]).is_ok());
        assert!(!valid_works_with_id(&"a".repeat(MAX_WORKS_WITH_ID_LEN + 1)));
        for c in Category::ALL {
            assert_eq!(Category::parse(c.as_str()), Some(c));
        }
    }

    #[test]
    fn preset_parts_carry_their_own_scope() {
        let team = "0123456789abcdef0123456789abcdef";
        let other = "fedcba9876543210fedcba9876543210";
        let body = PresetBody {
            title: "Home".into(),
            assistant_name: String::new(),
            color: "#3b82f6".into(),
            job: "Run the house.\n".into(),
            requires: vec![
                "skill home-scenes 1.0.2 hub".into(),
                format!("memory home-notes 1.1.0 team:{team}"),
            ],
        };
        validate_preset(&body).unwrap();
        let text = serialize_preset_body(&body);
        assert!(text.contains("requires:\n  - skill home-scenes 1.0.2 hub\n"));
        assert_eq!(parse_preset_body(&text), body);
        let deps = body.dependencies().unwrap();
        assert_eq!(deps[1].source, DepSource::Team(team.into()));
        assert_eq!(deps[1].line(), body.requires[1]);

        // The hub resolves only hub parts; the team part never blocks it.
        let hub = body.hub_dependencies().unwrap();
        assert_eq!(hub.len(), 1);
        assert_eq!(hub[0].name, "home-scenes");

        // Who installs decides whether the team part comes along.
        assert_eq!(
            deps[1].availability(|t| t == team),
            PartAvailability::Included
        );
        assert_eq!(
            deps[1].availability(|_| false),
            PartAvailability::TeamMembersOnly {
                team_id: team.into()
            }
        );
        assert_eq!(deps[0].availability(|_| false), PartAvailability::Included);
        assert_eq!(
            members_only_label(Some("Hardware Guild")),
            "Hardware Guild members only"
        );
        assert_eq!(members_only_label(None), "Team members only");

        // Never wider than the preset.
        assert!(check_part_scopes(&body, &Scope::Public).is_ok());
        assert!(check_part_scopes(&body, &Scope::Team(team.into())).is_ok());
        assert!(check_part_scopes(&body, &Scope::Team(other.into())).is_err());
        assert!(check_part_scopes(&body, &Scope::Private).is_ok());
        let mut local = body.clone();
        local.requires.push("skill house-rules 0.4.1 local".into());
        assert!(check_part_scopes(&local, &Scope::Private).is_ok());
        assert!(check_part_scopes(&local, &Scope::Public).is_err());
        assert!(check_part_scopes(&local, &Scope::Team(team.into())).is_err());

        // Malformed or repeated parts refuse the preset.
        let bad = |line: &str| {
            let mut b = body.clone();
            b.requires.push(line.into());
            validate_preset(&b).is_err()
        };
        assert!(bad("skill home-scenes 1.0.3 hub"));
        assert!(bad("skill x ^1.0 hub"));
        assert!(bad("skill x 1.0.0 team:nothex"));
        assert!(bad("skill x 1.0.0 elsewhere"));
        assert!(bad("robot x 1.0.0 hub"));
        assert!(bad("memory a@b 1.0.0 hub"));
        assert!(bad("skill x 1.0.0 hub extra"));
        let mut many = body.clone();
        many.requires = (0..=MAX_PRESET_REQUIRES)
            .map(|i| format!("skill s{i} 1.0.0 hub"))
            .collect();
        assert!(validate_preset(&many).is_err());

        // The JSON shape other code reads.
        let json = serde_json::to_value(&deps[1]).unwrap();
        assert_eq!(json["source"], format!("team:{team}"));
        assert_eq!(json["kind"], "memory");
        let back: PresetDependency = serde_json::from_value(json).unwrap();
        assert_eq!(back, deps[1]);
    }

    #[test]
    fn a_memory_item_roundtrips_and_refuses_bad_notes() {
        let notes = vec![
            MemoryNote::new("fact", "Living room lights are\nthree bulbs."),
            MemoryNote::new("Convention", "Ask before 19:00: kids' rooms."),
            MemoryNote::new("whatever", "Unknown category reads as a fact"),
        ];
        assert_eq!(notes[0].text, "Living room lights are three bulbs.");
        assert_eq!(notes[1].category, "convention");
        assert_eq!(notes[2].category, "fact");
        let body = serialize_memory_notes(&notes);
        assert_eq!(parse_memory_notes(&body).unwrap(), notes);

        // The whole document: kind memory, filed under memory/.
        let doc = SkillDoc {
            name: "home-notes".into(),
            version: "1.0.0".into(),
            kind: Kind::Memory,
            body: body.clone(),
            ..Default::default()
        };
        let text = serialize_skill(&doc);
        assert!(text.contains("kind: memory\n"));
        assert_eq!(parse_skill(&text).unwrap().kind, Kind::Memory);
        assert_eq!(Kind::Memory.dir(), "memory");
        assert_eq!(Kind::Memory.file(), "MEMORY.md");

        assert!(parse_memory_notes("").is_err());
        assert!(parse_memory_notes("just text").is_err());
        assert!(parse_memory_notes("- secret: x").is_err());
        assert!(parse_memory_notes("- fact:   ").is_err());
        let long = format!("- fact: {}", "a".repeat(MAX_MEMORY_NOTE_CHARS + 1));
        assert!(parse_memory_notes(&long).is_err());
        let many = "- fact: x\n".repeat(MAX_MEMORY_NOTES + 1);
        assert!(parse_memory_notes(&many).is_err());
    }

    #[test]
    fn a_changelog_is_a_bounded_list_read_from_the_frontmatter() {
        let doc = |extra: &str| format!("---\nname: a\nversion: 1.0.0\n{extra}---\nbody\n");
        assert_eq!(changelog(&doc("")).unwrap(), Vec::<String>::new());
        assert_eq!(
            changelog(&doc(
                "changes:\n  - Reminders twice a day\n  - \"Quiet: at night\"\n"
            ))
            .unwrap(),
            ["Reminders twice a day", "Quiet: at night"]
        );
        assert!(changelog(&doc("changes: yes\n")).is_err());
        let many = "changes:\n".to_string() + &"  - x\n".repeat(MAX_CHANGES + 1);
        assert!(changelog(&doc(&many)).is_err());
        let long = format!("changes:\n  - {}\n", "x".repeat(MAX_CHANGE_CHARS + 1));
        assert!(changelog(&doc(&long)).is_err());
    }
}
