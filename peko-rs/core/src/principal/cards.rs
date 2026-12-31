//! Profile cards on PekoHub (ADR-167): what a peko changes on its owner's
//! card, on its own or on that of a community its owner owns, once the owner
//! has seen it.
//!
//! The `Hub` tool makes the pictures ([`super::card_image`]) and sends the
//! change to PekoHub as a draft (Hub ADR-025 D7), which checks all of it and
//! answers with the card as it would be. That answer is what the owner is
//! shown, in the apps as the card itself: its pictures are at addresses
//! already. On their yes the engine tells PekoHub to use the draft, and no
//! model runs.
//!
//! PekoHub uses a draft once, and answers the same when asked again. So a
//! yes whose answer was lost leaves the request waiting, and the owner may
//! press again.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, Result};
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::policy_gate::{
    load_record, pending_records, save_record, ApprovalRecord, ApprovalStatus,
    APPROVAL_NOTICE_PREFIX, APPROVAL_TTL_HOURS, MAX_PENDING_PER_CONVERSATION,
};
use crate::security::judge::GatedCall;

/// What the request's call is named (no tool has this name), and the
/// request's kind on the wire.
pub(crate) const CARD_REQUEST: &str = "ChangeCard";
pub(crate) const CARD_KIND: &str = "card";

/// How the id of such a request starts, so a decision on it is told from
/// any other.
const REQUEST_ID_PREFIX: &str = "apr_card";

/// Whose card it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Whose {
    Owner,
    /// The peko that asks.
    Peko,
    /// A community of the owner's (Hub ADR-025 D10).
    Community,
}

/// The community whose card it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CardCommunity {
    pub id: String,
    /// The name in its address, `/c/<slug>`.
    pub slug: String,
    pub name: String,
}

/// How a profile looks, as PekoHub has it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CardLook {
    /// `#rrggbb`.
    #[serde(default, alias = "nameColor")]
    pub name_color: Option<String>,
    #[serde(default, alias = "nameFont")]
    pub name_font: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub links: Vec<String>,
    /// The address of a page of one's own that the card opens (Hub ADR-025 D8).
    #[serde(default)]
    pub page: Option<String>,
    /// The address of a small one that runs on the card (Hub ADR-025 D9).
    #[serde(default)]
    pub widget: Option<String>,
    /// Part (`banner`, `background`, `frame`, `frameMoving`, `effect`,
    /// `nameplate`) to the address of its picture.
    #[serde(default)]
    pub pictures: BTreeMap<String, String>,
    /// The average colour of a `background` or `nameplate` where words lie
    /// on it, `#rrggbb`: the apps pick light or dark words by it.
    #[serde(default)]
    pub bases: BTreeMap<String, String>,
}

/// A change to a card, as the request holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CardChange {
    /// PekoHub's draft of it.
    pub draft: String,
    pub whose: Whose,
    /// With `whose: community`: which one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub community: Option<CardCommunity>,
    /// What the peko changes, by the names of a card's fields.
    pub changed: Vec<String>,
    /// The card now; none when there is no card yet.
    #[serde(default)]
    pub before: Option<CardLook>,
    /// The card after a yes.
    pub after: CardLook,
}

/// Where PekoHub's refusal of a yes is kept in the request's arguments.
const FAILED: &str = "failed";

/// The engine's way to PekoHub and to its pekos ([`install`]).
#[async_trait]
pub trait CardDoor: Send + Sync {
    /// Make draft `id` the card: PekoHub's status and answer.
    ///
    /// # Errors
    /// When it is not known whether PekoHub got the call.
    async fn use_draft(&self, id: &str) -> Result<(u16, Value)>;

    /// The Hub ID of the peko with this local id, once PekoHub knows it.
    async fn hub_id_of(&self, principal_id: &str) -> Option<String>;
}

static DOOR: OnceLock<Arc<dyn CardDoor>> = OnceLock::new();

/// Install the engine's way to PekoHub.
pub fn install(door: Arc<dyn CardDoor>) {
    let _ = DOOR.set(door);
}

pub(crate) fn door() -> Result<Arc<dyn CardDoor>> {
    DOOR.get()
        .cloned()
        .context("PekoHub is reached through the engine, and none is running here")
}

pub(crate) fn is_card_id(id: &str) -> bool {
    id.starts_with(REQUEST_ID_PREFIX)
}

pub(crate) fn change_of(record: &ApprovalRecord) -> Option<CardChange> {
    (record.call.tool_name == CARD_REQUEST)
        .then(|| serde_json::from_value(record.call.params.clone()).ok())
        .flatten()
}

impl CardChange {
    /// Which card, in words to the owner.
    fn which(&self) -> String {
        match (&self.community, self.whose) {
            (Some(community), _) => format!(
                "the card of your community {}",
                peko_tools_core::neutralize_runtime_tags(&community.name)
            ),
            (None, Whose::Peko) => "this peko's own profile card".into(),
            (None, _) => "your profile card".into(),
        }
    }

    fn same_card(&self, other: &Self) -> bool {
        let id = |change: &Self| change.community.as_ref().map(|c| c.id.clone());
        self.whose == other.whose && id(self) == id(other)
    }
}

/// The request in words. The apps draw the card itself.
pub(crate) fn summary(change: &CardChange) -> String {
    let CardLook {
        name_color,
        name_font,
        status,
        links,
        page,
        widget,
        pictures,
        ..
    } = &change.after;
    let mut out = format!("Change {} on PekoHub:", change.which());
    let mut add = |name: &str, value: Option<&str>| {
        if change.changed.iter().any(|field| field == name) {
            out.push_str(&format!("\n{name}: {}", value.unwrap_or("taken off")));
        }
    };
    add("nameColor", name_color.as_deref());
    add("nameFont", name_font.as_deref());
    add("status", status.as_deref());
    add(
        "links",
        Some(links.join(", ").as_str()).filter(|links| !links.is_empty()),
    );
    add("page", page.as_deref());
    add("widget", widget.as_deref());
    for part in super::card_image::Part::ALL {
        let name = part.name();
        add(name, pictures.get(name).map(String::as_str));
    }
    peko_tools_core::neutralize_runtime_tags(&out)
}

/// File `call`, whose arguments are `change`, for the owner. One
/// that waits for the same card gives way to it.
pub(crate) fn file(dir: &Path, call: GatedCall, change: &CardChange) -> Result<ApprovalRecord> {
    let mut others = 0;
    for mut record in pending_records(dir) {
        if change_of(&record).is_some_and(|held| held.same_card(change)) {
            record.status = ApprovalStatus::Denied;
            save_record(dir, &record)?;
        } else if record.call.stamp.compartment == call.stamp.compartment
            && !super::drafts::is_owners_draft(&record)
        {
            others += 1;
        }
    }
    anyhow::ensure!(
        others < MAX_PENDING_PER_CONVERSATION,
        "{others} requests from this conversation already wait for your owner; no more are taken \
         until some are decided"
    );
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
pub(crate) fn notice(record: &ApprovalRecord, change: &CardChange) -> String {
    let peko = record.call.principal_name.as_deref().unwrap_or_default();
    format!(
        "{APPROVAL_NOTICE_PREFIX} ({id}): a change to {what}, not made yet ({changed}).\n\nSee \
         and allow or refuse it in the Peko app, or with `peko approve {peko} {id}` / `peko deny \
         {peko} {id}`. Expires {exp}.",
        id = record.id,
        what = change.which(),
        changed = change.changed.join(", "),
        exp = record.expires_at.format("%Y-%m-%d %H:%M UTC"),
    )
}

/// One at a time: the phone and the computer may both say yes.
static CHANGING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The owner's yes to `id`. While PekoHub does not answer, the request waits
/// on.
pub(crate) async fn carry_out(dir: &Path, door: &dyn CardDoor, id: &str) -> Result<ApprovalRecord> {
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
    let change = change_of(&record).with_context(|| format!("Request {id} holds no card."))?;
    let unknown = "PekoHub did not say whether the card is changed. The request still waits; \
                   try again";
    match door.use_draft(&change.draft).await.context(unknown)? {
        (200..=299, _) => {}
        (429 | 500.., _) => anyhow::bail!(unknown),
        (_, answer) => {
            record.call.params[FAILED] =
                Value::from(answer["error"].as_str().unwrap_or("it gave no reason"));
        }
    }
    record.status = ApprovalStatus::Approved;
    save_record(dir, &record)?;
    Ok(record)
}

/// What the peko and its owner read once it is decided.
pub(crate) fn outcome(record: &ApprovalRecord) -> Option<String> {
    let what = change_of(record)?.which();
    match record.status {
        ApprovalStatus::Pending => None,
        ApprovalStatus::Denied => Some(format!("🚫 A change to {what} was not made.")),
        ApprovalStatus::Approved => Some(match record.call.params[FAILED].as_str() {
            Some(why) => format!(
                "⚠️ You allowed a change to {what}, but it is not made: {}",
                peko_tools_core::neutralize_runtime_tags(why)
            ),
            None => format!("✅ The change to {what} is made on PekoHub."),
        }),
    }
}
