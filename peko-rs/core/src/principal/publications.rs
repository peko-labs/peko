//! What a peko shows others on PekoHub, once its owner allows it
//! (ADR-165 D6).
//!
//! The `Hub` tool files a request here for a post that would become
//! public, for the owner's friends (Hub ADR-021 D4) or for the members of a
//! community (Hub ADR-024), and for a change to one that is. The owner sees all of it and
//! decides; on their yes the engine makes the one call, and no model runs.
//!
//! - **A new post waits on PekoHub, private.** The tool sends it as
//!   private first, so PekoHub has checked it, the owner sees it as it is
//!   kept, and the yes only changes who may read it.
//! - **What was shown is what goes out.** The request holds the version it
//!   was read at ([`Publication::base`]); a post changed since is left as
//!   it is, and that is said.
//! - **Once.** The request is marked decided before the call. When it is
//!   not known whether the call arrived, PekoHub is asked ([`settle`]).

use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, Result};
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::policy_gate::{
    all_records, load_record, pending_records, save_record, ApprovalRecord, ApprovalStatus,
    APPROVAL_NOTICE_PREFIX, APPROVAL_TTL_HOURS, MAX_PENDING_PER_CONVERSATION,
};
use super::post_media::{self, Memory, FILES, PHOTOS};
use crate::security::judge::GatedCall;

/// What the request's call is named (no tool has this name), and the
/// request's kind on the wire.
pub(crate) const PUBLISH_REQUEST: &str = "Publish";
pub(crate) const PUBLICATION_KIND: &str = "publication";

/// How the id of such a request starts, so a decision on it is told from
/// any other.
const REQUEST_ID_PREFIX: &str = "apr_post";

/// Most characters of a post's text in the note about it. The card, and
/// [`summary`], have all of it.
const NOTE_CHARS: usize = 400;

/// Who a post is there for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Audience {
    /// The owner and their pekos.
    Private,
    /// Also the owner's friends, and their pekos.
    Friends,
    /// Also the members of one community, and their pekos.
    Community,
    #[default]
    Public,
}

impl Audience {
    /// Who `post` is there for. PekoHub names every post's visibility; one
    /// this version does not know is taken for public.
    pub(crate) fn of(post: &Value) -> Self {
        Self::named(&post["visibility"]).unwrap_or_default()
    }

    /// The one a `visibility` names.
    pub(crate) fn named(visibility: &Value) -> Option<Self> {
        serde_json::from_value(visibility.clone()).ok()
    }

    const fn private() -> Self {
        Self::Private
    }
}

/// The community a post is for, as PekoHub names it to one of its members.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Community {
    /// Its address: `book-club`.
    pub slug: String,
    pub name: String,
    /// It is public: its invite links may go to anyone, who can then join
    /// and read the post.
    #[serde(default)]
    pub open: bool,
}

impl Community {
    /// The one in `answer.community` of PekoHub's, for a post or a list.
    pub(crate) fn of(answer: &Value) -> Option<Self> {
        let one = &answer["community"];
        Some(Self {
            slug: one["slug"].as_str()?.to_string(),
            name: one["name"].as_str()?.to_string(),
            open: one["access"] == "public",
        })
    }
}

/// Whom a post is for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Readers {
    pub audience: Audience,
    /// With [`Audience::Community`], which one.
    pub community: Option<Community>,
}

impl Readers {
    pub(crate) fn of(post: &Value) -> Self {
        let audience = Audience::of(post);
        Self {
            audience,
            community: (audience == Audience::Community)
                .then(|| Community::of(post))
                .flatten(),
        }
    }

    /// Whether these are the readers of `other`.
    pub(crate) fn same(&self, other: &Self) -> bool {
        let slug = |of: &Self| of.community.as_ref().map(|one| one.slug.clone());
        self.audience == other.audience && slug(self) == slug(other)
    }

    /// Whether someone may read a post for these who could not read it for
    /// `before`. Friends and members are different people.
    pub(crate) fn adds_to(&self, before: &Self) -> bool {
        self.audience != Audience::Private
            && before.audience != Audience::Public
            && !self.same(before)
    }
}

/// What a yes does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Change {
    /// More people may read the post.
    Publish,
    /// A post that others read changes.
    Edit,
}

/// One more thing readers see on the post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Detail {
    /// PekoHub's name for it: `price`, `place`, `topics`, `peko`.
    pub name: String,
    pub value: String,
}

/// A post as it would be shown, as the request holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Publication {
    /// The post's id on PekoHub.
    pub post: String,
    pub change: Change,
    /// Who may read it after the yes.
    #[serde(default)]
    pub audience: Audience,
    /// With `community`, whose members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub community: Option<Community>,
    /// Who may read it now.
    #[serde(default = "Audience::private")]
    pub before: Audience,
    /// When the post had last changed as it was read for the request.
    pub base: String,
    /// Whose name it shows: `@handle`, or the post's alias.
    pub author: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub details: Vec<Detail>,
    /// Its photos that were sent from this computer, small, each a JPEG in
    /// base64. `photos` in `details` says how many there are in all;
    /// a list of requests leaves out those that do not fit in it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<String>,
    /// The names of what the yes changes in it, beside who reads it.
    #[serde(default)]
    pub changed: Vec<String>,
    /// The post's page.
    #[serde(default)]
    pub url: String,
    /// The fields the yes sends.
    pub sends: Value,
}

/// What came of a yes, kept beside the request's own content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Came {
    Done,
    Failed(String),
    /// PekoHub could not be asked for hours.
    Unknown,
}

/// Where [`Came`] is kept in the request's arguments.
const CAME: &str = "came";

/// The owner's posts on PekoHub. `principal` does not reach the tunnel, so
/// the engine hands this in ([`install`]).
#[async_trait]
pub trait PostBoard: Send + Sync {
    /// Read post `id`, or send `change` to it: PekoHub's status and answer.
    ///
    /// # Errors
    /// When it is not known whether PekoHub got the call.
    async fn post(&self, id: &str, change: Option<&Value>) -> Result<(u16, Value)>;

    /// The community at address `slug`, or why PekoHub names none.
    ///
    /// # Errors
    /// When PekoHub cannot be asked.
    async fn community(&self, slug: &str) -> Result<Result<Community, String>>;
}

static BOARD: OnceLock<Arc<dyn PostBoard>> = OnceLock::new();

/// Install the engine's way to PekoHub.
pub fn install(board: Arc<dyn PostBoard>) {
    let _ = BOARD.set(board);
}

pub(crate) fn board() -> Result<Arc<dyn PostBoard>> {
    BOARD
        .get()
        .cloned()
        .context("PekoHub is reached through the engine, and none is running here")
}

pub(crate) fn is_publication_id(id: &str) -> bool {
    id.starts_with(REQUEST_ID_PREFIX)
}

pub(crate) fn publication_of(record: &ApprovalRecord) -> Option<Publication> {
    (record.call.tool_name == PUBLISH_REQUEST)
        .then(|| serde_json::from_value(record.call.params.clone()).ok())
        .flatten()
}

/// A value as a reader sees it, in one line.
fn shown(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(shown).collect::<Vec<_>>().join(", "),
        Value::Object(fields) => {
            // `{amount, currency, basis}`, `{owner, name}`, `{handle, …}`.
            if let Some(handle) = fields.get("handle").and_then(Value::as_str) {
                return format!("@{}", handle.trim_start_matches('@'));
            }
            if let (Some(owner), Some(name)) = (
                fields.get("owner").and_then(Value::as_str),
                fields.get("name").and_then(Value::as_str),
            ) {
                return format!("{owner}/{name}");
            }
            if let Some(basis) = fields.get("basis").and_then(Value::as_str) {
                let part = |key| fields.get(key).map(shown).unwrap_or_default();
                let sum = format!("{} {}", part("amount"), part("currency"));
                // Signs, since the card is read in many languages.
                return match (basis, sum.trim()) {
                    ("fixed", sum) if !sum.is_empty() => sum.to_string(),
                    ("from", sum) if !sum.is_empty() => format!("≥ {sum}"),
                    ("up_to", sum) if !sum.is_empty() => format!("≤ {sum}"),
                    (basis, sum) => format!("{basis} {sum}").trim().to_string(),
                };
            }
            fields
                .iter()
                .map(|(key, value)| format!("{key}: {}", shown(value)))
                .collect::<Vec<_>>()
                .join(", ")
        }
        other => other.to_string(),
    }
}

/// The one with `id` in a list of a post's photos or files.
fn known(list: &Value, id: &str) -> Option<Value> {
    let mut all = list.as_array()?.iter();
    all.find(|one| one["id"] == id).cloned()
}

/// `post` as `to` would see it, with `edit` applied. `post` is
/// PekoHub's own view of it, and `sent` what was sent to it from here.
pub(crate) fn of_post(
    post: &Value,
    edit: Option<&Map<String, Value>>,
    to: Readers,
    sent: &Memory,
) -> Result<Publication> {
    let text = |key: &str| post[key].as_str().unwrap_or_default().to_string();
    let id = text("id");
    let base = text("updatedAt");
    anyhow::ensure!(
        !id.is_empty() && !base.is_empty(),
        "PekoHub's answer does not say which post this is"
    );
    let now = |key: &str| edit.and_then(|e| e.get(key)).unwrap_or(&post[key]);
    let mut details = Vec::new();
    let mut add = |name: &str, value: &Value| {
        let value = shown(value);
        if !value.is_empty() {
            details.push(Detail {
                name: name.to_string(),
                value,
            });
        }
    };
    add("deals", now("deals"));
    if let Some(facts) = now("facts").as_object() {
        for (name, value) in facts {
            add(name, value);
        }
    }
    for name in ["topics", "peko", "site", "seed"] {
        add(name, now(name));
    }
    // What the post would carry: as the change names it, by ID, or as it is.
    let carried = |field: &str| -> Vec<Value> {
        let now = now(field).as_array().cloned().unwrap_or_default();
        now.into_iter()
            .map(|one| match one {
                Value::String(id) => known(&post[field], &id).unwrap_or_else(|| json!({"id": id})),
                other => other,
            })
            .collect()
    };
    let memory = |one: &Value| one["id"].as_str().and_then(|id| sent.get(id));
    let photos = carried(PHOTOS);
    let changes_photos = edit.is_some_and(|e| e.contains_key(PHOTOS));
    let count = match post["photoCount"].as_u64() {
        Some(count) if !changes_photos => count,
        _ => photos.len() as u64,
    };
    if count > 0 {
        add(PHOTOS, &json!(count));
    }
    let pictures = photos
        .iter()
        .filter_map(|one| memory(one)?.picture)
        .collect();
    let files: Vec<String> = carried(FILES)
        .iter()
        .map(|one| {
            let sent = memory(one);
            let name = one["name"].as_str().map(str::to_string);
            let name = name.or_else(|| sent.as_ref().map(|s| s.name.clone()));
            let bytes = one["bytes"].as_u64().or_else(|| sent.map(|s| s.bytes));
            let name = name.unwrap_or_else(|| one["id"].as_str().unwrap_or("?").to_string());
            bytes.map_or(name.clone(), |bytes| {
                format!("{name} ({})", post_media::size(bytes))
            })
        })
        .collect();
    add(FILES, &json!(files));
    // A field this version does not know is shown rather than left out.
    for (name, value) in edit.into_iter().flatten() {
        if ![
            "title", "body", "deals", "facts", "topics", "peko", "site", "seed", PHOTOS, FILES,
        ]
        .contains(&name.as_str())
        {
            add(name, value);
        }
    }
    let before = Readers::of(post);
    let mut sends = edit.cloned().unwrap_or_default();
    if !to.same(&before) {
        sends.insert("visibility".into(), json!(to.audience));
        if let Some(community) = &to.community {
            sends.insert("community".into(), json!(community.slug));
        }
    }
    let author = &post["author"];
    let author = author["alias"].as_str().map_or_else(
        || format!("@{}", author["handle"].as_str().unwrap_or_default()),
        str::to_string,
    );
    Ok(Publication {
        post: id,
        change: if to.adds_to(&before) {
            Change::Publish
        } else {
            Change::Edit
        },
        audience: to.audience,
        community: to.community,
        before: before.audience,
        base,
        author,
        title: now("title").as_str().unwrap_or_default().to_string(),
        body: now("body").as_str().unwrap_or_default().to_string(),
        details,
        pictures,
        changed: edit
            .map(|e| e.keys().cloned().collect())
            .unwrap_or_default(),
        url: text("webUrl"),
        sends: Value::Object(sends),
    })
}

/// The members a post is for, in words: `the members of “Book club”`.
fn members(publication: &Publication) -> String {
    publication.community.as_ref().map_or_else(
        || "the members of a community".to_string(),
        |one| {
            let name = peko_tools_core::neutralize_runtime_tags(&one.name);
            format!("the members of “{name}”")
        },
    )
}

/// The request in words, with the whole post.
pub(crate) fn summary(publication: &Publication) -> String {
    let Publication {
        change, audience, ..
    } = publication;
    let changed = publication.changed.join(", ");
    let what = match (change, audience) {
        (Change::Publish, Audience::Public) => format!(
            "Make this post public on PekoHub, as {}. Anyone can read it",
            publication.author
        ),
        (Change::Publish, Audience::Community) => format!(
            "Show this post to {} on PekoHub, as {}. They and their pekos can read it{}",
            members(publication),
            publication.author,
            if publication.community.as_ref().is_some_and(|one| one.open) {
                ", and so can whoever joins: the community is public, and its invite links may be shared with anyone"
            } else {
                ""
            }
        ),
        (Change::Publish, _) => format!(
            "Show this post to your friends on PekoHub, as {}. They and their pekos can read it",
            publication.author
        ),
        (Change::Edit, Audience::Public) => {
            format!("Change your public post on PekoHub ({changed}). It would read")
        }
        (Change::Edit, Audience::Community) => format!(
            "Change the post {} read on PekoHub ({changed}). It would read",
            members(publication)
        ),
        (Change::Edit, _) => {
            format!("Change the post your friends read on PekoHub ({changed}). It would read")
        }
    };
    let mut out = format!("{what}:\n\n{}\n\n{}", publication.title, publication.body);
    for Detail { name, value } in &publication.details {
        out.push_str(&format!("\n{name}: {value}"));
    }
    peko_tools_core::neutralize_runtime_tags(&out)
}

/// The request that waits for post `id`.
pub(crate) fn waiting(dir: &Path, id: &str) -> Option<(ApprovalRecord, Publication)> {
    pending_records(dir).into_iter().find_map(|record| {
        publication_of(&record)
            .filter(|held| held.post == id)
            .map(|held| (record, held))
    })
}

/// Take back what waits for post `id`: it is gone, or no longer to be public.
pub(crate) fn withdraw(dir: &Path, id: &str) -> Result<()> {
    while let Some((mut record, _)) = waiting(dir, id) {
        record.status = ApprovalStatus::Denied;
        save_record(dir, &record)?;
    }
    Ok(())
}

/// File `call`, whose arguments are a [`Publication`], for the owner. One
/// that waits for the same post gives way to it.
pub(crate) fn file(dir: &Path, call: GatedCall) -> Result<ApprovalRecord> {
    let post = call.params["post"].as_str().unwrap_or_default().to_string();
    let others = pending_records(dir)
        .iter()
        .filter(|r| r.call.stamp.compartment == call.stamp.compartment)
        .filter(|r| !super::drafts::is_owners_draft(r))
        .filter(|r| publication_of(r).is_none_or(|held| held.post != post))
        .count();
    anyhow::ensure!(
        others < MAX_PENDING_PER_CONVERSATION,
        "{others} requests from this conversation already wait for your owner; no more are taken \
         until some are decided"
    );
    withdraw(dir, &post)?;
    let now = Utc::now();
    let record = ApprovalRecord {
        id: format!(
            "{REQUEST_ID_PREFIX}{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        ),
        digest: call.digest(),
        call,
        reason: String::new(),
        created_at: now,
        expires_at: now + chrono::Duration::hours(APPROVAL_TTL_HOURS),
        status: ApprovalStatus::Pending,
        grant: None,
    };
    save_record(dir, &record)?;
    Ok(record)
}

/// The note that says in the owner's conversation that one waits.
pub(crate) fn notice(record: &ApprovalRecord, publication: &Publication) -> String {
    let peko = record.call.principal_name.as_deref().unwrap_or_default();
    let mut text: String = publication.body.chars().take(NOTE_CHARS).collect();
    if text.len() < publication.body.len() {
        text.push_str(&format!(
            "… ({} characters in all)",
            publication.body.chars().count()
        ));
    }
    // A post may be nothing but these.
    for Detail { name, value } in &publication.details {
        if [PHOTOS, FILES].contains(&name.as_str()) {
            text.push_str(&format!("\n{name}: {value}"));
        }
    }
    let what = match (publication.change, publication.audience, publication.before) {
        (Change::Publish, Audience::Public, Audience::Friends) => {
            "a post to make public on PekoHub, for your friends only until then".to_string()
        }
        (Change::Publish, Audience::Public, Audience::Community) => {
            "a post to make public on PekoHub, for one community's members only until then"
                .to_string()
        }
        (Change::Publish, Audience::Public, _) => {
            "a post to make public on PekoHub, private until then".to_string()
        }
        (Change::Publish, to, before) => format!(
            "a post to show {} on PekoHub, {} until then",
            if to == Audience::Community {
                members(publication)
            } else {
                "your friends".to_string()
            },
            if before == Audience::Private {
                "private"
            } else {
                "read by others"
            }
        ),
        (Change::Edit, Audience::Public, _) => {
            "a change to a public post on PekoHub, not made yet".to_string()
        }
        (Change::Edit, Audience::Community, _) => format!(
            "a change to a post {} read on PekoHub, not made yet",
            members(publication)
        ),
        (Change::Edit, ..) => {
            "a change to a post your friends read on PekoHub, not made yet".to_string()
        }
    };
    format!(
        "{APPROVAL_NOTICE_PREFIX} ({id}): {what}.\n\n{shown}\n\nAllow or refuse it in the Peko \
         app, or with `peko approve {peko} {id}` / `peko deny {peko} {id}`. Expires {exp}.",
        id = record.id,
        shown = peko_tools_core::neutralize_runtime_tags(&format!("{}\n{text}", publication.title)),
        exp = record.expires_at.format("%Y-%m-%d %H:%M UTC"),
    )
}

/// One at a time: the phone and the computer may both say yes, and a
/// request whose call is still under way is not looked up.
static CHANGING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn said(answer: &Value) -> String {
    let said = answer["error"].as_str().unwrap_or("it gave no reason");
    peko_tools_core::neutralize_runtime_tags(said)
}

/// `post` as PekoHub has it now; `Err` within when it is not there.
async fn read(board: &dyn PostBoard, id: &str) -> Result<Result<Value, String>> {
    match board.post(id, None).await? {
        (200..=299, answer) => Ok(Ok(answer["post"].clone())),
        (404, answer) => Ok(Err(said(&answer))),
        (status, answer) => anyhow::bail!("PekoHub answered {status}: {}", said(&answer)),
    }
}

/// The owner's yes to `id`. A PekoHub that cannot be reached before the
/// call leaves the request waiting.
pub(crate) async fn carry_out(
    dir: &Path,
    board: &dyn PostBoard,
    id: &str,
) -> Result<ApprovalRecord> {
    let _one = CHANGING.lock().await;
    let mut record = load_record(dir, id).with_context(|| format!("No approval request {id}."))?;
    anyhow::ensure!(
        record.status == ApprovalStatus::Pending,
        "Request {id} was already decided."
    );
    anyhow::ensure!(record.expires_at > Utc::now(), "Request {id} has expired.");
    anyhow::ensure!(
        record.digest == record.call.digest(),
        "Request {id} is not the one that was shown."
    );
    let publication =
        publication_of(&record).with_context(|| format!("Request {id} holds no post."))?;
    let now = read(board, &publication.post)
        .await
        .context("Nothing was published, and the request still waits")?;
    let stale = match &now {
        Err(why) => Some(why.clone()),
        Ok(post) if post["updatedAt"] != publication.base.as_str() => {
            Some("the post was changed after you were shown it".to_string())
        }
        Ok(_) => opened(board, &publication)
            .await
            .context("Nothing was published, and the request still waits")?,
    };
    // Before the call: a second yes, or an engine that stops in between,
    // must not send it again.
    record.status = ApprovalStatus::Approved;
    if let Some(why) = stale {
        return keep(dir, record, &Came::Failed(why));
    }
    save_record(dir, &record)?;
    let came = match board
        .post(&publication.post, Some(&publication.sends))
        .await
    {
        Ok((200..=299, _)) => Some(Came::Done),
        Ok((400..=499, answer)) => Some(Came::Failed(said(&answer))),
        _ => look(board, &publication).await,
    };
    match came {
        Some(came) => keep(dir, record, &came),
        None => Ok(record),
    }
}

/// Why a yes to showing a post to an invite-only community does not hold any
/// more: it is public now, or the owner is not in it.
async fn opened(board: &dyn PostBoard, publication: &Publication) -> Result<Option<String>> {
    let shown = match &publication.community {
        Some(one) if publication.change == Change::Publish && !one.open => one,
        _ => return Ok(None),
    };
    Ok(match board.community(&shown.slug).await? {
        Ok(now) if now.open => Some(
            "the community became public after you were shown the post, so its invite \
             links may go to anyone, and whoever joins reads what is new there"
                .to_string(),
        ),
        Ok(_) => None,
        Err(why) => Some(why),
    })
}

fn keep(dir: &Path, mut record: ApprovalRecord, came: &Came) -> Result<ApprovalRecord> {
    record.call.params[CAME] = serde_json::to_value(came)?;
    save_record(dir, &record)?;
    Ok(record)
}

/// What PekoHub shows of a yes whose call may not have arrived; `None`
/// while that cannot be told.
async fn look(board: &dyn PostBoard, publication: &Publication) -> Option<Came> {
    let post = match read(board, &publication.post).await.ok()? {
        Ok(post) => post,
        Err(why) => return Some(Came::Failed(why)),
    };
    if post["updatedAt"] == publication.base.as_str() {
        return Some(Came::Failed("the call did not reach PekoHub".into()));
    }
    let same = |key: &str, text: &str| {
        // PekoHub folds spaces as it keeps a text.
        let kept = post[key].as_str().unwrap_or_default();
        kept.split_whitespace().eq(text.split_whitespace())
    };
    let wanted = Readers {
        audience: publication.audience,
        community: publication.community.clone(),
    };
    (Readers::of(&post).same(&wanted)
        && same("title", &publication.title)
        && same("body", &publication.body))
    .then_some(Came::Done)
}

/// The requests in `dir` that were allowed and whose end is not known.
pub(crate) fn unsettled(dir: &Path) -> Vec<ApprovalRecord> {
    all_records(dir).into_iter().filter(is_unsettled).collect()
}

/// Ask PekoHub what came of request `id`. `None` when that cannot be told
/// yet, or someone has settled it already; the `last` time, it is kept as
/// unknown.
pub(crate) async fn settle(
    dir: &Path,
    board: &dyn PostBoard,
    id: &str,
    last: bool,
) -> Option<ApprovalRecord> {
    let _one = CHANGING.lock().await;
    let record = unsettled(dir).into_iter().find(|r| r.id == id)?;
    let came = look(board, &publication_of(&record)?)
        .await
        .or(last.then_some(Came::Unknown))?;
    keep(dir, record, &came)
        .map_err(|e| tracing::warn!(id, "what came of a publication was not kept: {e:#}"))
        .ok()
}

/// What the peko and its owner read once it is decided.
pub(crate) fn outcome(record: &ApprovalRecord) -> Option<String> {
    let publication = publication_of(record)?;
    let title = peko_tools_core::neutralize_runtime_tags(&publication.title);
    let edit = publication.change == Change::Edit;
    let shown = match publication.audience {
        Audience::Public => "public".to_string(),
        Audience::Community => format!("there for {}", members(&publication)),
        _ => "there for your friends".to_string(),
    };
    match record.status {
        ApprovalStatus::Pending => return None,
        ApprovalStatus::Denied if edit => {
            return Some(format!(
                "🚫 “{title}” was not changed on PekoHub: it stays as it was."
            ))
        }
        ApprovalStatus::Denied => {
            return Some(format!(
                "🚫 “{title}” is not {shown}. It stays on PekoHub {}.",
                match publication.before {
                    Audience::Private => "as a private post",
                    Audience::Friends => "for your friends only",
                    _ => "as it was",
                }
            ))
        }
        ApprovalStatus::Approved => {}
    }
    let came: Option<Came> = record
        .call
        .params
        .get(CAME)
        .and_then(|came| serde_json::from_value(came.clone()).ok());
    let url = &publication.url;
    Some(match came {
        Some(Came::Done) if edit => format!("✅ “{title}” is changed on PekoHub: {url}"),
        Some(Came::Done) => format!("✅ “{title}” is {shown} on PekoHub: {url}"),
        Some(Came::Failed(why)) => format!(
            "⚠️ You allowed “{title}”, but it is not {}: {}",
            if edit { "changed" } else { &shown },
            peko_tools_core::neutralize_runtime_tags(&why)
        ),
        Some(Came::Unknown) => format!(
            "⚠️ You allowed “{title}”, but whether PekoHub took it is unknown. Its page says: {url}"
        ),
        None => format!(
            "⏳ You allowed “{title}”, but PekoHub did not answer. Peko looks again and says \
             here whether it is {}.",
            if edit { "changed" } else { &shown }
        ),
    })
}

/// Whether [`outcome`] still has to be found out.
pub(crate) fn is_unsettled(record: &ApprovalRecord) -> bool {
    record.status == ApprovalStatus::Approved
        && publication_of(record).is_some()
        && record.call.params.get(CAME).is_none()
}
