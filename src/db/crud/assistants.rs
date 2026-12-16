//! Named voice assistants (`assistants`): who the user can talk to.
//!
//! Each row owns one voice session (`session_id`, set when the assistant is
//! first opened). Exactly one row is the default — who answers when no name
//! is said. The table starts empty: [`Db::default_assistant`] creates the
//! default row on first read and hands it the voice session an install
//! already had, so the single Assistant from before this table keeps its
//! conversation, topics and memory.

use diesel::connection::Connection;
use diesel::prelude::*;

use crate::db::Db;
use crate::db::models::Assistant;
use crate::db::schema::{assistants, sessions};
use crate::service::voice_relay::VOICE_EXPERT_KIND;

/// Name of the default assistant created on first read.
pub const DEFAULT_ASSISTANT_NAME: &str = "Assistant";
/// Longest name, in chars. It is spoken and shown on a small chip.
pub const MAX_ASSISTANT_NAME_CHARS: usize = 24;
/// Longest job text, in chars. It is added to every prompt of the assistant.
pub const MAX_ASSISTANT_JOB_CHARS: usize = 4000;
/// Most assistants one server may have. Each is a live session.
pub const MAX_ASSISTANTS: usize = 8;

pub const DEFAULT_SPEECH_RATE: f64 = 1.0;
pub const MIN_SPEECH_RATE: f64 = 0.5;
pub const MAX_SPEECH_RATE: f64 = 2.0;
/// What a new assistant is created from.
#[derive(Debug, Clone)]
pub struct NewAssistant {
    pub name: String,
    pub job: String,
    pub voice: Option<String>,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub template: Option<String>,
    pub speech_rate: f64,
    /// Said near a speaker, addresses this assistant (`None` = not set).
    pub wake_phrase: Option<String>,
}

impl Default for NewAssistant {
    fn default() -> Self {
        Self {
            name: String::new(),
            job: String::new(),
            voice: None,
            color: None,
            icon: None,
            template: None,
            speech_rate: DEFAULT_SPEECH_RATE,
            wake_phrase: None,
        }
    }
}

/// A change to an assistant: `None` leaves a field alone; for the nullable
/// fields `Some(None)` clears it.
#[derive(Debug, Default, Clone)]
pub struct AssistantPatch {
    pub name: Option<String>,
    pub job: Option<String>,
    pub voice: Option<Option<String>>,
    pub color: Option<Option<String>>,
    pub icon: Option<Option<String>>,
    pub position: Option<i32>,
    pub speech_rate: Option<f64>,
    /// `Some(None)` or a blank phrase clears it.
    pub wake_phrase: Option<Option<String>>,
}
/// Why an assistant write was refused. The routes map each kind to a status
/// and pass [`AssistantError::code`] on, so the UI can put the message under
/// the field it is about.
#[derive(Debug, thiserror::Error)]
pub enum AssistantError {
    /// Another assistant has the name, or one that sounds the same.
    #[error("{0}")]
    NameTaken(String),
    /// Another assistant answers to the same wake phrase.
    #[error("{0}")]
    WakePhraseTaken(String),
    /// The name is a word the call-by-name matcher listens for.
    #[error("{0}")]
    ReservedName(String),
    /// [`MAX_ASSISTANTS`] already exist.
    #[error("{0}")]
    LimitReached(String),
    /// The default assistant can't be deleted.
    #[error("{0}")]
    IsDefault(String),
    /// A field is malformed (empty, too long, bad characters).
    #[error("{0}")]
    Invalid(String),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] anyhow::Error),
}

impl AssistantError {
    /// Stable machine-readable kind, sent as `code` next to `error`.
    pub fn code(&self) -> &'static str {
        match self {
            AssistantError::NameTaken(_) => "name_taken",
            AssistantError::WakePhraseTaken(_) => "wake_phrase_taken",
            AssistantError::ReservedName(_) => "reserved_name",
            AssistantError::LimitReached(_) => "limit_reached",
            AssistantError::IsDefault(_) => "is_default",
            AssistantError::Invalid(_) => "invalid",
            AssistantError::Db(_) => "internal",
        }
    }
}

impl From<diesel::result::Error> for AssistantError {
    fn from(e: diesel::result::Error) -> Self {
        AssistantError::Db(e.into())
    }
}

/// Words the browser's call-by-name matcher reads before or instead of a
/// name, folded with [`fold_name`]: the greetings of `GREETINGS` in
/// `web/src/voice/assistantName.ts` and the room words of `EVERYONE` in
/// `web/src/store/voice.ts`. An assistant with one of these as its name
/// could never be called.
const RESERVED_WORDS: &[&str] = &[
    // greetings
    "hey",
    "hi",
    "hello",
    "ok",
    "okay",
    "yo",
    // room words
    "everyone",
    "everybody",
    "all of you",
    "team",
];

/// A name as the call-by-name matcher hears it: lower case, accents and
/// other combining marks dropped, and only letters and digits kept (so
/// spaces, `-`, `'` and `’` go). "Zoë" and "Zoe" fold alike, as do
/// "Jo-Ann" and "JoAnn". Two assistants whose names fold alike can't be
/// told apart by voice.
///
/// Must stay in step with `fold` / `bare` in `web/src/voice/assistantName.ts`
/// (which uses `normalize('NFD')`). There is no Unicode normalisation crate
/// here, so precomposed letters are mapped by hand for the Latin-1 and
/// Latin Extended-A blocks; accented letters of other scripts are kept as
/// they are (a stricter fold would only refuse more names, never fewer).
pub fn fold_name(name: &str) -> String {
    name.chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !is_combining_mark(*c))
        .map(strip_accent)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// The base letter of a lower-case precomposed Latin letter whose NFD form
/// is that letter plus combining marks; any other char unchanged. Letters
/// with no canonical decomposition (`æ`, `ø`, `ł`, `đ`, `ß`) stay, as
/// they do under NFD.
fn strip_accent(c: char) -> char {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' => 'h',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        _ => c,
    }
}

/// A name must be sayable and recognisable in a transcript: it starts with
/// a letter and holds only letters, digits, spaces, `-` and `'`.
fn validate_name(raw: &str) -> Result<String, AssistantError> {
    let bad = |msg: String| Err(AssistantError::Invalid(msg));
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return bad("name must not be empty".into());
    }
    let len = name.chars().count();
    if len > MAX_ASSISTANT_NAME_CHARS {
        return bad(format!(
            "name is {len} chars; the limit is {MAX_ASSISTANT_NAME_CHARS}"
        ));
    }
    if !name.chars().next().is_some_and(char::is_alphabetic) {
        return bad("name must start with a letter".into());
    }
    if let Some(c) = name
        .chars()
        .find(|c| !(c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'')))
    {
        return bad(format!(
            "name can't contain '{c}': use letters, digits, spaces, - and '"
        ));
    }
    Ok(name)
}

/// The checks a new or changed name must pass against the roster: not a
/// word the matcher listens for, and not sounding like another assistant's
/// name. Only run when a name is created or changed, so rows saved before
/// these rules keep working.
fn check_name(
    all: &[Assistant],
    name: &str,
    except_id: Option<&str>,
) -> Result<(), AssistantError> {
    let folded = fold_name(name);
    // The first word counts too: "Hey Nova" is heard as a greeting plus
    // "Nova", and "Team Lead" as the room word.
    let first = fold_name(name.split(' ').next().unwrap_or(""));
    if RESERVED_WORDS
        .iter()
        .map(|w| fold_name(w))
        .any(|w| w == folded || w == first)
    {
        return Err(AssistantError::ReservedName(format!(
            "\"{name}\" can't be a name: it is a word the Assistant listens for"
        )));
    }
    if let Some(other) = name_taken(all, name, except_id) {
        return Err(AssistantError::NameTaken(
            if other.name.to_lowercase() == name.to_lowercase() {
                format!("an assistant named \"{name}\" already exists")
            } else {
                format!(
                    "\"{name}\" sounds the same as the existing assistant \"{}\"",
                    other.name
                )
            },
        ));
    }
    Ok(())
}

fn validate_job(raw: &str) -> Result<String, AssistantError> {
    let job = raw.trim();
    let len = job.chars().count();
    if len > MAX_ASSISTANT_JOB_CHARS {
        return Err(AssistantError::Invalid(format!(
            "job is {len} chars; the limit is {MAX_ASSISTANT_JOB_CHARS}"
        )));
    }
    Ok(job.to_string())
}

fn validate_speech_rate(rate: f64) -> Result<f64, AssistantError> {
    if rate.is_finite() && (MIN_SPEECH_RATE..=MAX_SPEECH_RATE).contains(&rate) {
        Ok(rate)
    } else {
        Err(AssistantError::Invalid(format!(
            "speech rate must be between {MIN_SPEECH_RATE} and {MAX_SPEECH_RATE}"
        )))
    }
}

/// Wake phrases are 2-60 characters.
pub const MIN_WAKE_PHRASE_CHARS: usize = 2;
pub const MAX_WAKE_PHRASE_CHARS: usize = 60;

/// The form a wake phrase is compared in, here and by the speaker
/// listener (`service::speaker_mic::wake`): lower-case words, apostrophes
/// joining a word ("what's" → "whats"), any other punctuation splitting
/// words, single spaces. "Hey, Nova!" and "hey   nova" are the same phrase,
/// and so are "Nova-Bot" and "nova bot".
pub fn normalize_wake_phrase(phrase: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in phrase.chars() {
        if c.is_alphanumeric() {
            cur.extend(c.to_lowercase());
        } else if matches!(c, '\'' | '\u{2019}') {
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words.join(" ")
}

/// A wake phrase as stored: trimmed with its spaces collapsed; blank means
/// "not set".
fn validate_wake_phrase(raw: Option<&str>) -> Result<Option<String>, AssistantError> {
    let Some(raw) = raw else { return Ok(None) };
    let phrase = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if phrase.is_empty() {
        return Ok(None);
    }
    let len = phrase.chars().count();
    if !(MIN_WAKE_PHRASE_CHARS..=MAX_WAKE_PHRASE_CHARS).contains(&len) {
        return Err(AssistantError::Invalid(format!(
            "wake phrase must be {MIN_WAKE_PHRASE_CHARS}-{MAX_WAKE_PHRASE_CHARS} characters"
        )));
    }
    if normalize_wake_phrase(&phrase).chars().count() < MIN_WAKE_PHRASE_CHARS {
        return Err(AssistantError::Invalid(
            "wake phrase needs at least two letters or digits".into(),
        ));
    }
    Ok(Some(phrase))
}

/// No two assistants answer to the same wake phrase.
fn check_wake_phrase(
    all: &[Assistant],
    phrase: Option<&str>,
    except_id: Option<&str>,
) -> Result<(), AssistantError> {
    let Some(phrase) = phrase else { return Ok(()) };
    let wanted = normalize_wake_phrase(phrase);
    if let Some(other) = all.iter().find(|a| {
        Some(a.id.as_str()) != except_id
            && a.wake_phrase
                .as_deref()
                .is_some_and(|p| normalize_wake_phrase(p) == wanted)
    }) {
        return Err(AssistantError::WakePhraseTaken(format!(
            "{} already answers to the wake phrase \"{phrase}\"",
            other.name
        )));
    }
    Ok(())
}

/// Trimmed, with blank meaning "not set".
fn clean(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn load_all(conn: &mut SqliteConnection) -> QueryResult<Vec<Assistant>> {
    assistants::table
        .order((
            assistants::position.asc(),
            assistants::created_at.asc(),
            assistants::id.asc(),
        ))
        .select(Assistant::as_select())
        .load(conn)
}

fn load_one(conn: &mut SqliteConnection, id: &str) -> QueryResult<Option<Assistant>> {
    assistants::table
        .find(id)
        .select(Assistant::as_select())
        .first(conn)
        .optional()
}

/// Make sure a default assistant exists. On an empty table this creates it
/// and gives it the oldest voice session, if the install has one.
///
/// Adoption happens only here, on the empty table (the upgrade from the
/// single-Assistant versions). An existing default never adopts a session
/// later: a voice session that is momentarily ownerless is one being
/// created for, or deleted with, another assistant.
fn ensure_default(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    let all = load_all(conn)?;
    if all.iter().any(|a| a.is_default) {
        return Ok(());
    }
    if let Some(first) = all.first() {
        diesel::update(assistants::table.find(&first.id))
            .set(assistants::is_default.eq(true))
            .execute(conn)?;
        return Ok(());
    }
    let session_id: Option<String> = sessions::table
        .filter(sessions::expert_kind.eq(VOICE_EXPERT_KIND))
        .order((sessions::created_at.asc(), sessions::id.asc()))
        .select(sessions::id)
        .first(conn)
        .optional()?;
    let at = now();
    diesel::insert_into(assistants::table)
        .values(Assistant {
            id: uuid::Uuid::new_v4().to_string(),
            name: DEFAULT_ASSISTANT_NAME.to_string(),
            job: String::new(),
            voice: None,
            color: None,
            icon: None,
            template: None,
            session_id,
            is_default: true,
            position: 0,
            created_at: at.clone(),
            updated_at: at,
            origin_source_id: None,
            origin_slug: None,
            origin_version: None,
            audio_output_id: None,
            speech_rate: DEFAULT_SPEECH_RATE,
            wake_phrase: None,
        })
        .execute(conn)?;
    Ok(())
}

/// The other assistant whose name folds like `name` ([`fold_name`]), if any.
fn name_taken<'a>(
    all: &'a [Assistant],
    name: &str,
    except_id: Option<&str>,
) -> Option<&'a Assistant> {
    let wanted = fold_name(name);
    all.iter()
        .find(|a| Some(a.id.as_str()) != except_id && fold_name(&a.name) == wanted)
}

impl Db {
    /// Every assistant in display order, the default one included (created
    /// on first read).
    pub async fn list_assistants(&self) -> anyhow::Result<Vec<Assistant>> {
        self.with_conn(|conn| {
            conn.transaction::<_, anyhow::Error, _>(|conn| {
                ensure_default(conn)?;
                Ok(load_all(conn)?)
            })
        })
        .await
    }

    /// The assistant that answers when no name is said. Always exists.
    pub async fn default_assistant(&self) -> anyhow::Result<Assistant> {
        self.list_assistants()
            .await?
            .into_iter()
            .find(|a| a.is_default)
            .ok_or_else(|| anyhow::anyhow!("no default assistant"))
    }

    pub async fn get_assistant(&self, id: &str) -> anyhow::Result<Option<Assistant>> {
        let id = id.to_string();
        self.with_conn(move |conn| load_one(conn, &id).map_err(Into::into))
            .await
    }

    /// The assistant whose conversation lives in `session_id`, if any.
    pub async fn assistant_for_session(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<Assistant>> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            conn.transaction::<_, anyhow::Error, _>(|conn| {
                // The Assistant an install had before this table is adopted
                // on first read, whichever read that is.
                ensure_default(conn)?;
                Ok(assistants::table
                    .filter(assistants::session_id.eq(&session_id))
                    .select(Assistant::as_select())
                    .first(conn)
                    .optional()?)
            })
        })
        .await
    }

    /// Add an assistant after the existing ones. Refuses a name that sounds
    /// like one already in use ([`fold_name`]), a reserved word, and more
    /// than [`MAX_ASSISTANTS`].
    pub async fn create_assistant(&self, new: NewAssistant) -> Result<Assistant, AssistantError> {
        self.create_assistant_from(new, None).await
    }

    /// [`Db::create_assistant`] that also records the preset it comes from
    /// (`source_id`, slug, version) in the same transaction: a failure
    /// leaves no assistant behind, so a retry cannot make a second one.
    pub async fn create_assistant_from(
        &self,
        new: NewAssistant,
        origin: Option<(Option<String>, String, String)>,
    ) -> Result<Assistant, AssistantError> {
        let name = validate_name(&new.name)?;
        let speech_rate = validate_speech_rate(new.speech_rate)?;
        let job = validate_job(&new.job)?;
        let wake_phrase = validate_wake_phrase(new.wake_phrase.as_deref())?;
        self.with_conn(move |conn| {
            Ok(conn.transaction::<_, AssistantError, _>(|conn| {
                ensure_default(conn)?;
                let all = load_all(conn)?;
                if all.len() >= MAX_ASSISTANTS {
                    return Err(AssistantError::LimitReached(format!(
                        "there are already {MAX_ASSISTANTS} assistants; delete one first"
                    )));
                }
                check_name(&all, &name, None)?;
                check_wake_phrase(&all, wake_phrase.as_deref(), None)?;
                let at = now();
                let row = Assistant {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    job,
                    voice: clean(new.voice),
                    color: clean(new.color),
                    icon: clean(new.icon),
                    template: clean(new.template),
                    session_id: None,
                    is_default: false,
                    position: all.iter().map(|a| a.position).max().unwrap_or(0) + 1,
                    created_at: at.clone(),
                    updated_at: at,
                    origin_source_id: origin.as_ref().and_then(|o| o.0.clone()),
                    origin_slug: origin.as_ref().map(|o| o.1.clone()),
                    origin_version: origin.as_ref().map(|o| o.2.clone()),
                    audio_output_id: None,
                    speech_rate,
                    wake_phrase,
                };
                diesel::insert_into(assistants::table)
                    .values(&row)
                    .execute(conn)?;
                Ok(row)
            }))
        })
        .await?
    }

    /// Whether an assistant named `name` could be added now: the checks of
    /// [`Db::create_assistant`] without writing, for a caller that installs
    /// other things first. Returns the name as it would be stored.
    pub async fn check_new_assistant(&self, name: &str) -> Result<String, AssistantError> {
        let name = validate_name(name)?;
        let all = self.list_assistants().await?;
        if all.len() >= MAX_ASSISTANTS {
            return Err(AssistantError::LimitReached(format!(
                "there are already {MAX_ASSISTANTS} assistants; delete one first"
            )));
        }
        check_name(&all, &name, None)?;
        Ok(name)
    }

    /// Whether `phrase` could be given to an assistant now (`except_id` =
    /// the one being edited): the wake-phrase checks without writing.
    /// Returns the phrase as it would be stored (`None` = blank).
    pub async fn check_wake_phrase_free(
        &self,
        phrase: Option<&str>,
        except_id: Option<&str>,
    ) -> Result<Option<String>, AssistantError> {
        let phrase = validate_wake_phrase(phrase)?;
        check_wake_phrase(&self.list_assistants().await?, phrase.as_deref(), except_id)?;
        Ok(phrase)
    }

    /// A name for a new assistant that nobody has: `wanted`, else `wanted 2`,
    /// `wanted 3`, … Falls back to `wanted` when none is free, so the create
    /// call says why.
    pub async fn free_assistant_name(&self, wanted: &str) -> anyhow::Result<String> {
        let all = self.list_assistants().await?;
        let stem: String = wanted
            .trim()
            .chars()
            .take(MAX_ASSISTANT_NAME_CHARS - 2)
            .collect();
        let stem = stem.trim_end();
        let candidates = std::iter::once(wanted.trim().to_string())
            .chain((2..=9).map(|n| format!("{stem} {n}")));
        for name in candidates {
            if validate_name(&name).is_ok() && check_name(&all, &name, None).is_ok() {
                return Ok(name);
            }
        }
        Ok(wanted.trim().to_string())
    }

    /// Record which preset assistant `id` was installed from.
    pub async fn set_assistant_origin(
        &self,
        id: &str,
        source_id: Option<&str>,
        slug: &str,
        version: &str,
    ) -> anyhow::Result<()> {
        let id = id.to_string();
        let source_id = source_id.map(str::to_string);
        let slug = slug.to_string();
        let version = version.to_string();
        self.with_conn(move |conn| {
            diesel::update(assistants::table.find(&id))
                .set((
                    assistants::origin_source_id.eq(source_id),
                    assistants::origin_slug.eq(Some(slug)),
                    assistants::origin_version.eq(Some(version)),
                    assistants::updated_at.eq(now()),
                ))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Apply `patch`; `None` when there is no such assistant. A name is
    /// checked only when it changes, so a name saved before today's rules
    /// can still be kept while other fields are edited.
    pub async fn update_assistant(
        &self,
        id: &str,
        patch: AssistantPatch,
    ) -> Result<Option<Assistant>, AssistantError> {
        let speech_rate = patch.speech_rate.map(validate_speech_rate).transpose()?;
        let name = patch.name.as_deref().map(validate_name).transpose()?;
        let wake_phrase = patch
            .wake_phrase
            .map(|p| validate_wake_phrase(p.as_deref()))
            .transpose()?;
        let job = patch.job.as_deref().map(validate_job).transpose()?;
        let id = id.to_string();
        self.with_conn(move |conn| {
            Ok(conn.transaction::<_, AssistantError, _>(|conn| {
                let Some(mut row) = load_one(conn, &id)? else {
                    return Ok(None);
                };
                if let Some(name) = name
                    && name != row.name
                {
                    check_name(&load_all(conn)?, &name, Some(&id))?;
                    row.name = name;
                }
                if let Some(job) = job {
                    row.job = job;
                }
                if let Some(voice) = patch.voice {
                    row.voice = clean(voice);
                }
                if let Some(color) = patch.color {
                    row.color = clean(color);
                }
                if let Some(icon) = patch.icon {
                    row.icon = clean(icon);
                }
                if let Some(position) = patch.position {
                    row.position = position;
                }
                if let Some(speech_rate) = speech_rate {
                    row.speech_rate = speech_rate;
                }
                if let Some(wake_phrase) = wake_phrase
                    && wake_phrase != row.wake_phrase
                {
                    check_wake_phrase(&load_all(conn)?, wake_phrase.as_deref(), Some(&id))?;
                    row.wake_phrase = wake_phrase;
                }
                row.updated_at = now();
                diesel::update(assistants::table.find(&id))
                    .set((
                        assistants::name.eq(&row.name),
                        assistants::job.eq(&row.job),
                        assistants::voice.eq(&row.voice),
                        assistants::color.eq(&row.color),
                        assistants::icon.eq(&row.icon),
                        assistants::position.eq(row.position),
                        assistants::speech_rate.eq(row.speech_rate),
                        assistants::wake_phrase.eq(&row.wake_phrase),
                        assistants::updated_at.eq(&row.updated_at),
                    ))
                    .execute(conn)?;
                Ok(Some(row))
            }))
        })
        .await?
    }

    /// Make `id` the default assistant; `None` when there is no such one.
    pub async fn set_default_assistant(&self, id: &str) -> anyhow::Result<Option<Assistant>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            conn.transaction::<_, anyhow::Error, _>(|conn| {
                if load_one(conn, &id)?.is_none() {
                    return Ok(None);
                }
                // Clear first: the partial unique index allows one default.
                diesel::update(assistants::table)
                    .set(assistants::is_default.eq(false))
                    .execute(conn)?;
                diesel::update(assistants::table.find(&id))
                    .set((
                        assistants::is_default.eq(true),
                        assistants::updated_at.eq(now()),
                    ))
                    .execute(conn)?;
                Ok(load_one(conn, &id)?)
            })
        })
        .await
    }

    /// Record (or clear) the voice session holding `id`'s conversation.
    /// False when there is no such assistant.
    pub async fn set_assistant_session(
        &self,
        id: &str,
        session_id: Option<&str>,
    ) -> anyhow::Result<bool> {
        let (id, session_id) = (id.to_string(), session_id.map(str::to_string));
        self.with_conn(move |conn| {
            let n = diesel::update(assistants::table.find(&id))
                .set((
                    assistants::session_id.eq(&session_id),
                    assistants::updated_at.eq(now()),
                ))
                .execute(conn)?;
            Ok(n > 0)
        })
        .await
    }

    /// Delete an assistant's row and return it. The default assistant can't
    /// be deleted: make another one the default first. `None` when there is
    /// no such assistant. The caller deletes its session first
    /// (`routes::assistants::remove`), so a failed session delete leaves
    /// the row in place to retry.
    pub async fn delete_assistant(&self, id: &str) -> Result<Option<Assistant>, AssistantError> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            Ok(conn.transaction::<_, AssistantError, _>(|conn| {
                let Some(row) = load_one(conn, &id)? else {
                    return Ok(None);
                };
                if row.is_default {
                    return Err(is_default_error(&row));
                }
                diesel::delete(assistants::table.find(&id)).execute(conn)?;
                Ok(Some(row))
            }))
        })
        .await?
    }
}

/// The refusal to delete the default assistant.
pub fn is_default_error(row: &Assistant) -> AssistantError {
    AssistantError::IsDefault(format!(
        "\"{}\" is the default assistant; make another one the default first",
        row.name
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{NewFolder, NewSession};

    /// Seed a voice session; the first call (the February one) also makes
    /// the folder it lives in.
    async fn voice_session(db: &Db, id: &str, created_at: &str) {
        if created_at.starts_with("2026-02") {
            db.create_folder(NewFolder {
                id: "f".into(),
                name: "f".into(),
                path: ".".into(),
                created_at: created_at.into(),
            })
            .await
            .unwrap();
        }
        db.create_session(NewSession {
            id: id.into(),
            name: "Assistant".into(),
            folder_id: "f".into(),
            created_at: created_at.into(),
            last_activity: created_at.into(),
            is_expert: true,
            expert_kind: Some(VOICE_EXPERT_KIND.into()),
            is_permanent: true,
            ..Default::default()
        })
        .await
        .unwrap();
    }

    fn named(name: &str) -> NewAssistant {
        NewAssistant {
            name: name.into(),
            ..Default::default()
        }
    }

    /// The Assistant an install already has becomes the default row and
    /// keeps its session; on a new install the default has no session yet.
    #[tokio::test]
    async fn default_assistant_adopts_the_existing_voice_session() {
        let fresh = Db::in_memory().unwrap();
        let d = fresh.default_assistant().await.unwrap();
        assert_eq!(d.name, DEFAULT_ASSISTANT_NAME);
        assert_eq!(d.session_id, None);
        assert_eq!(d.audio_output_id, None);
        assert_eq!(fresh.default_assistant().await.unwrap().id, d.id);

        let db = Db::in_memory().unwrap();
        voice_session(&db, "newer", "2026-02-01T00:00:00Z").await;
        voice_session(&db, "older", "2026-01-01T00:00:00Z").await;
        let d = db.default_assistant().await.unwrap();
        assert_eq!(d.session_id.as_deref(), Some("older"));
        assert_eq!(
            db.assistant_for_session("older").await.unwrap().unwrap().id,
            d.id
        );
        assert_eq!(db.list_assistants().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn assistants_crud_validates_names_and_keeps_one_default() {
        let db = Db::in_memory().unwrap();
        let first = db.default_assistant().await.unwrap();
        let nova = db
            .create_assistant(NewAssistant {
                name: "  Nova   Prime ".into(),
                job: " Reviews pull requests. ".into(),
                voice: Some("kokoro:af_heart".into()),
                speech_rate: 1.35,
                color: Some(" ".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(nova.name, "Nova Prime");
        assert_eq!(nova.job, "Reviews pull requests.");
        assert_eq!(nova.color, None);
        assert_eq!(nova.speech_rate, 1.35);
        assert!(!nova.is_default && nova.position > first.position);

        // Names: unique ignoring case, speakable.
        assert!(db.create_assistant(named("nova prime")).await.is_err());
        assert!(db.create_assistant(named("assistant")).await.is_err());
        assert!(db.create_assistant(named("")).await.is_err());
        assert!(db.create_assistant(named("7 of 9")).await.is_err());
        assert!(db.create_assistant(named("Max!")).await.is_err());
        assert!(
            db.create_assistant(named(&"x".repeat(MAX_ASSISTANT_NAME_CHARS + 1)))
                .await
                .is_err()
        );

        // Update: rename to itself in another case is fine, to a taken name is not.
        let patch = |name: &str| AssistantPatch {
            name: Some(name.into()),
            ..Default::default()
        };
        assert!(
            db.update_assistant(&nova.id, patch("ASSISTANT"))
                .await
                .is_err()
        );
        let renamed = db
            .update_assistant(
                &nova.id,
                AssistantPatch {
                    speech_rate: Some(1.6),
                    name: Some("NOVA prime".into()),
                    voice: Some(None),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "NOVA prime");
        assert_eq!(renamed.speech_rate, 1.6);
        assert!(matches!(
            db.update_assistant(
                &nova.id,
                AssistantPatch {
                    speech_rate: Some(MAX_SPEECH_RATE + 0.1),
                    ..Default::default()
                },
            )
            .await,
            Err(AssistantError::Invalid(_))
        ));
        assert_eq!(renamed.voice, None);
        assert_eq!(renamed.job, "Reviews pull requests.");
        assert!(
            db.update_assistant("nope", patch("X"))
                .await
                .unwrap()
                .is_none()
        );

        // Session pointer.
        assert!(
            db.set_assistant_session(&nova.id, Some("s9"))
                .await
                .unwrap()
        );
        assert_eq!(
            db.assistant_for_session("s9").await.unwrap().unwrap().id,
            nova.id
        );

        // Default: exactly one, and it can't be deleted.
        assert!(db.delete_assistant(&first.id).await.is_err());
        db.set_default_assistant(&nova.id).await.unwrap().unwrap();
        let all = db.list_assistants().await.unwrap();
        assert_eq!(all.iter().filter(|a| a.is_default).count(), 1);
        assert_eq!(db.default_assistant().await.unwrap().id, nova.id);
        assert!(db.delete_assistant(&nova.id).await.is_err());
        assert_eq!(
            db.delete_assistant(&first.id).await.unwrap().unwrap().id,
            first.id
        );
        assert!(db.delete_assistant(&first.id).await.unwrap().is_none());

        // Cap.
        for i in 0..MAX_ASSISTANTS - 1 {
            db.create_assistant(named(&format!("Bot {}", (b'a' + i as u8) as char)))
                .await
                .unwrap();
        }
        assert!(matches!(
            db.create_assistant(named("One Too Many")).await,
            Err(AssistantError::LimitReached(_))
        ));
    }

    /// Names that sound alike collide; the matcher's own words are refused;
    /// a row saved before those rules keeps working.
    #[tokio::test]
    async fn names_fold_like_the_matcher_and_old_rows_keep_working() {
        assert_eq!(fold_name("Zoë"), "zoe");
        assert_eq!(fold_name("Jo-Ann"), fold_name("JoAnn"));
        assert_eq!(fold_name("O’Neil"), fold_name("o'neil"));
        assert_eq!(fold_name("Zoe\u{0308}"), "zoe");

        let db = Db::in_memory().unwrap();
        db.default_assistant().await.unwrap();
        db.create_assistant(named("Zoe")).await.unwrap();
        db.create_assistant(named("JoAnn")).await.unwrap();
        let e = db.create_assistant(named("Zoë")).await.unwrap_err();
        assert_eq!(e.code(), "name_taken");
        assert_eq!(
            e.to_string(),
            "\"Zoë\" sounds the same as the existing assistant \"Zoe\""
        );
        assert!(matches!(
            db.create_assistant(named("Jo-Ann")).await,
            Err(AssistantError::NameTaken(_))
        ));
        let e = db.create_assistant(named("zoe")).await.unwrap_err();
        assert_eq!(e.to_string(), "an assistant named \"zoe\" already exists");
        for word in ["Team", "hey", "OKAY", "Everybody", "All of You"] {
            let e = db.create_assistant(named(word)).await.unwrap_err();
            assert_eq!(e.code(), "reserved_name", "{word}");
        }
        assert_eq!(
            db.create_assistant(named("Team"))
                .await
                .unwrap_err()
                .to_string(),
            "\"Team\" can't be a name: it is a word the Assistant listens for"
        );
        assert_eq!(
            db.create_assistant(named("")).await.unwrap_err().code(),
            "invalid"
        );

        // Rows from before the rules: a reserved name and a sound-alike pair.
        let old = |id: &str, name: &str| Assistant {
            id: id.into(),
            name: name.into(),
            job: String::new(),
            voice: None,
            color: None,
            icon: None,
            template: None,
            session_id: None,
            is_default: false,
            position: 50,
            created_at: now(),
            updated_at: now(),
            origin_source_id: None,
            origin_slug: None,
            origin_version: None,
            audio_output_id: None,
            speech_rate: DEFAULT_SPEECH_RATE,
            wake_phrase: None,
        };
        let rows = vec![old("old-team", "Team"), old("old-zoe", "Zoë")];
        db.with_conn(move |conn| {
            for row in &rows {
                diesel::insert_into(assistants::table)
                    .values(row)
                    .execute(conn)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let edit = |name: Option<&str>| AssistantPatch {
            name: name.map(Into::into),
            job: Some("Still here.".into()),
            ..Default::default()
        };
        for (id, name) in [("old-team", "Team"), ("old-zoe", "Zoë")] {
            let row = db
                .update_assistant(id, edit(Some(name)))
                .await
                .unwrap()
                .unwrap();
            assert_eq!((row.name.as_str(), row.job.as_str()), (name, "Still here."));
            db.update_assistant(id, edit(None)).await.unwrap().unwrap();
        }
        // Changing the name runs the rules again.
        assert!(matches!(
            db.update_assistant("old-zoe", edit(Some("Zoe"))).await,
            Err(AssistantError::NameTaken(_))
        ));
        assert!(matches!(
            db.update_assistant("old-team", edit(Some("team"))).await,
            Err(AssistantError::ReservedName(_))
        ));
    }

    #[test]
    fn wake_phrases_compare_without_case_punctuation_or_spacing() {
        assert_eq!(normalize_wake_phrase("  Hey,   NOVA! "), "hey nova");
        assert_eq!(normalize_wake_phrase("O'Neil-Bot"), "oneil bot");
        assert_eq!(validate_wake_phrase(Some("   ")).unwrap(), None);
        assert_eq!(validate_wake_phrase(None).unwrap(), None);
        assert_eq!(
            validate_wake_phrase(Some("  hey   nova "))
                .unwrap()
                .as_deref(),
            Some("hey nova")
        );
        for bad in ["x", "!!", &"a".repeat(61)] {
            assert!(
                matches!(
                    validate_wake_phrase(Some(bad)),
                    Err(AssistantError::Invalid(_))
                ),
                "{bad}"
            );
        }
    }

    /// No two assistants answer to the same wake phrase; the refusal names
    /// the assistant that has it, and an assistant may keep its own.
    #[tokio::test]
    async fn wake_phrases_are_unique_across_assistants() {
        let db = Db::in_memory().unwrap();
        let nova = db
            .create_assistant(NewAssistant {
                name: "Nova".into(),
                wake_phrase: Some("Hey Nova".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(nova.wake_phrase.as_deref(), Some("Hey Nova"));
        let taken = db
            .create_assistant(NewAssistant {
                name: "Orion".into(),
                wake_phrase: Some("hey, nova!".into()),
                ..Default::default()
            })
            .await;
        match taken {
            Err(AssistantError::WakePhraseTaken(msg)) => assert!(msg.contains("Nova"), "{msg}"),
            other => panic!("expected WakePhraseTaken, got {other:?}"),
        }
        assert_eq!(db.list_assistants().await.unwrap().len(), 2);
        let orion = db.create_assistant(named("Orion")).await.unwrap();
        let phrase = |p: Option<&str>| AssistantPatch {
            wake_phrase: Some(p.map(Into::into)),
            ..Default::default()
        };
        assert!(matches!(
            db.update_assistant(&orion.id, phrase(Some("HEY NOVA")))
                .await,
            Err(AssistantError::WakePhraseTaken(_))
        ));
        // Its own phrase, re-saved in another spelling, is fine.
        let same = db
            .update_assistant(&nova.id, phrase(Some("hey nova")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(same.wake_phrase.as_deref(), Some("hey nova"));
        assert_eq!(
            db.check_wake_phrase_free(Some("Hey Nova"), Some(&nova.id))
                .await
                .unwrap()
                .as_deref(),
            Some("Hey Nova")
        );
        // Cleared, the phrase is free for another.
        db.update_assistant(&nova.id, phrase(Some(" ")))
            .await
            .unwrap()
            .unwrap();
        let orion = db
            .update_assistant(&orion.id, phrase(Some("Hey Nova")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(orion.wake_phrase.as_deref(), Some("Hey Nova"));
        assert_eq!(
            db.get_assistant(&nova.id)
                .await
                .unwrap()
                .unwrap()
                .wake_phrase,
            None
        );
    }
}
