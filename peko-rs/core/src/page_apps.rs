//! Pages in a chat that save data (ADR-166): a poll, a sign-up, a shared
//! list. This is the store on the computer that posted the page.
//!
//! No code of the page runs here. A page declares its lists and their
//! rules in a `<script type="application/json" id="peko-app">` block, and
//! readers ask for one of a few fixed actions on them ([`Action`]). The
//! computer that posted the page decides who is asking; this module takes
//! that as given ([`Person`]) and applies the rules and the limits.
//!
//! One file per page, `<channel>/apps/<key>.json`, beside the channel's
//! file store. A page saves nothing until the owner of this computer
//! starts it.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use peko_channel::{ChannelEvent, ChannelPort};
use peko_subject::ActorRef;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::principal::attachments;

/// The largest page shown (ADR-118).
pub(crate) const MAX_PAGE_BYTES: u64 = 2 * 1024 * 1024;

/// Longest title of an app, in characters.
const MAX_TITLE: usize = 60;
/// Most lists one app may declare.
const MAX_LISTS: usize = 10;
/// Most bytes of one entry's value, as JSON.
const MAX_VALUE_BYTES: usize = 2 * 1024;
/// Most bytes all entries of one app take, as JSON: an answer carries
/// them all and has to fit in one local packet.
const MAX_APP_BYTES: usize = 32 * 1024;
/// Most entries one app holds.
const MAX_ENTRIES: usize = 200;
/// Longest name shown beside an entry, in characters.
const MAX_NAME: usize = 30;
/// Changes one person may make to one app a minute.
const CHANGES_PER_MINUTE: usize = 30;
/// Everything one person may ask of one app a minute.
const ASKS_PER_MINUTE: usize = 120;
/// Changes already made are remembered this long (seconds), so one that
/// arrives twice is made once. Longer than a request stays valid.
const REMEMBER_SECS: i64 = 900;

/// What a page says it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declaration {
    pub title: String,
    pub lists: BTreeMap<String, Rules>,
}

/// The rules of one list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct Rules {
    /// Most entries one person may have. With 1, adding again replaces
    /// the person's entry, as changing a vote does.
    pub per_person: Option<u32>,
    /// Who may change or remove an entry besides the app's owner.
    pub change: Who,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Who {
    /// The person who added it.
    #[default]
    Author,
    /// Anyone in the conversation, as on a shared shopping list.
    Anyone,
}

/// What a reader asks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    /// Everything in the app. `since`: the revision the reader has; when
    /// nothing changed the answer leaves the entries out.
    Read {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<u64>,
    },
    Add {
        list: String,
        value: Value,
    },
    Change {
        list: String,
        id: String,
        value: Value,
    },
    Remove {
        list: String,
        id: String,
    },
    /// The owner's: let the app save, stop it, or delete what it saved.
    Start,
    Stop,
    Delete,
}

/// Who asks, as this computer established it.
#[derive(Debug, Clone)]
pub(crate) struct Person {
    pub address: String,
    pub owner: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    /// Not started by its owner yet, or deleted.
    #[default]
    New,
    Running,
    /// Kept and readable; takes no changes.
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    id: String,
    /// The address of the person who added it.
    by: String,
    value: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Record {
    state: State,
    rev: u64,
    #[serde(default)]
    lists: BTreeMap<String, Vec<Entry>>,
    /// Changes made lately, by request, with when.
    #[serde(default)]
    made: Vec<(String, i64)>,
}

/// An app's entries as one reader sees them. `by` holds addresses; the
/// caller puts names there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct View {
    pub title: String,
    pub state: State,
    pub rev: u64,
    /// `None`: nothing changed since the revision the reader has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lists: Option<BTreeMap<String, Vec<Shown>>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Shown {
    pub id: String,
    pub by: String,
    pub mine: bool,
    pub value: Value,
}

/// The declaration of `page`: `None` when it declares none.
///
/// # Errors
///
/// The page declares an app that this engine cannot serve; the text says
/// what to correct.
pub(crate) fn declaration(page: &str) -> Result<Option<Declaration>, String> {
    let Some(at) = [r#"id="peko-app""#, "id='peko-app'"]
        .iter()
        .find_map(|mark| page.find(mark))
    else {
        return Ok(None);
    };
    let body = page[at..]
        .split_once('>')
        .and_then(|(_, rest)| rest.split_once("</script"))
        .map(|(body, _)| body)
        .ok_or("the `peko-app` block is not closed")?;
    let app: Declaration =
        serde_json::from_str(body).map_err(|e| format!("the `peko-app` block: {e}"))?;
    let title = app.title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE {
        return Err(format!(
            "the `peko-app` title must have 1 to {MAX_TITLE} characters"
        ));
    }
    if app.lists.is_empty() || app.lists.len() > MAX_LISTS {
        return Err(format!("a `peko-app` has 1 to {MAX_LISTS} lists"));
    }
    for (name, rules) in &app.lists {
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-".contains(c);
        if name.is_empty() || name.len() > 32 || !name.chars().all(plain) {
            return Err(format!(
                "the `peko-app` list \"{name}\" needs a name of 1 to 32 lowercase letters, \
                 digits, `_` or `-`"
            ));
        }
        if rules.per_person == Some(0) {
            return Err(format!(
                "`per_person` of the `peko-app` list \"{name}\" must be at least 1"
            ));
        }
    }
    Ok(Some(app))
}

/// Where the app of the page `file` (its digest) in post `msg_id` is kept,
/// next to the channel's `files_dir`.
fn path_in(files_dir: &Path, folder: &str, msg_id: &str, file: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let key = hex::encode(Sha256::digest(format!("{msg_id}\n{file}").as_bytes()));
    files_dir
        .with_file_name(folder)
        .join(format!("{}.json", &key[..32]))
}

fn load(path: &Path) -> Result<Record, String> {
    peko_fs_persistence::read_json_or_set_aside(path)
        .map_err(|e| format!("this app's saved data cannot be read: {e}"))
}

fn save<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        peko_fs_persistence::atomic_write_private(path, &serde_json::to_vec(value)?)
    };
    write().map_err(|e| format!("this app's data cannot be saved: {e}"))
}

/// One change at a time: a change reads, checks and writes one file.
static CHANGING: Mutex<()> = Mutex::new(());

/// When each person asked each app something, this last minute.
static ASKED: LazyLock<Mutex<HashMap<String, VecDeque<Instant>>>> = LazyLock::new(Mutex::default);

fn allowed(key: String, per_minute: usize) -> bool {
    let now = Instant::now();
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    let old = |at: &Instant| now.duration_since(*at) > Duration::from_mins(1);
    if asked.len() > 1000 {
        asked.retain(|_, times| times.back().is_some_and(|at| !old(at)));
    }
    let times = asked.entry(key).or_default();
    while times.front().is_some_and(old) {
        times.pop_front();
    }
    if times.len() >= per_minute {
        return false;
    }
    times.push_back(now);
    true
}

/// Carry out `action` for `who` on the app `app`, declared by the page
/// `file` in post `msg_id`. `request` names the request: a change that
/// arrives again under the same name is not made twice.
///
/// # Errors
///
/// A sentence for the reader saying why nothing changed.
pub(crate) fn act(
    files_dir: &Path,
    msg_id: &str,
    file: &str,
    app: &Declaration,
    who: &Person,
    request: &str,
    action: Action,
) -> Result<View, String> {
    let path = path_in(files_dir, "apps", msg_id, file);
    let limit =
        |what: &str, most| allowed(format!("{what}\n{}\n{}", path.display(), who.address), most);
    if !limit("ask", ASKS_PER_MINUTE) {
        return Err("Too many requests. Try again in a minute.".into());
    }
    let since = match action {
        Action::Read { since } => since,
        _ => None,
    };
    if matches!(action, Action::Read { .. }) {
        return Ok(view(app, &load(&path)?, who, since));
    }
    if !limit("change", CHANGES_PER_MINUTE) {
        return Err("Too many changes. Try again in a minute.".into());
    }
    let request = format!("{} {request}", who.address);
    let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let mut record = load(&path)?;
    let now = chrono::Utc::now().timestamp();
    record.made.retain(|(_, at)| now - at < REMEMBER_SECS);
    if record.made.iter().any(|(made, _)| *made == request) {
        return Ok(view(app, &record, who, None));
    }
    change(app, &mut record, who, action)?;
    record.rev += 1;
    record.made.push((request, now));
    save(&path, &record)?;
    Ok(view(app, &record, who, None))
}

fn change(
    app: &Declaration,
    record: &mut Record,
    who: &Person,
    action: Action,
) -> Result<(), String> {
    let state = match action {
        Action::Start => Some(State::Running),
        Action::Stop => Some(State::Stopped),
        Action::Delete => Some(State::New),
        _ => None,
    };
    if let Some(state) = state {
        if !who.owner {
            return Err("Only the owner of this app can do that.".into());
        }
        if state == State::New {
            record.lists.clear();
            record.made.clear();
        }
        record.state = state;
        return Ok(());
    }
    match record.state {
        State::Running => {}
        State::New => return Err("This app has not been started by its owner.".into()),
        State::Stopped => return Err("This app is stopped and takes no changes.".into()),
    }
    let (Action::Add { list, .. } | Action::Change { list, .. } | Action::Remove { list, .. }) =
        &action
    else {
        return Err("This is not a change.".into());
    };
    let rules = app
        .lists
        .get(list)
        .ok_or_else(|| format!("This app has no list \"{list}\"."))?;
    let entries = record.lists.entry(list.clone()).or_default();
    match action {
        Action::Add { value, .. } => {
            check_value(&value)?;
            let mut mine = entries.iter_mut().filter(|e| e.by == who.address);
            match rules.per_person {
                Some(1) => {
                    if let Some(entry) = mine.next() {
                        entry.value = value;
                        return room(record);
                    }
                }
                Some(most) if mine.count() >= most as usize => {
                    return Err(format!("Each person can add {most} here."));
                }
                _ => {}
            }
            entries.push(Entry {
                id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
                by: who.address.clone(),
                value,
            });
        }
        Action::Change { id, value, .. } => {
            check_value(&value)?;
            let at = editable(entries, rules, who, &id)?;
            entries[at].value = value;
        }
        Action::Remove { id, .. } => {
            let at = editable(entries, rules, who, &id)?;
            entries.remove(at);
        }
        _ => {}
    }
    room(record)
}

fn editable(entries: &[Entry], rules: &Rules, who: &Person, id: &str) -> Result<usize, String> {
    let at = entries
        .iter()
        .position(|e| e.id == id)
        .ok_or("That entry is no longer there.")?;
    if who.owner || rules.change == Who::Anyone || entries[at].by == who.address {
        Ok(at)
    } else {
        Err("Only the person who added it can change it.".into())
    }
}

fn check_value(value: &Value) -> Result<(), String> {
    if value.to_string().len() > MAX_VALUE_BYTES {
        return Err("That is too long to save here.".into());
    }
    Ok(())
}

/// Whether `record`, as changed, is still within the size of an app.
fn room(record: &Record) -> Result<(), String> {
    let count: usize = record.lists.values().map(Vec::len).sum();
    let bytes = serde_json::to_vec(&record.lists).map_or(usize::MAX, |b| b.len());
    if count > MAX_ENTRIES || bytes > MAX_APP_BYTES {
        return Err("This app is full.".into());
    }
    Ok(())
}

fn view(app: &Declaration, record: &Record, who: &Person, since: Option<u64>) -> View {
    let shown = |entry: &Entry| Shown {
        id: entry.id.clone(),
        by: entry.by.clone(),
        mine: entry.by == who.address,
        value: entry.value.clone(),
    };
    View {
        title: app.title.trim().to_string(),
        state: record.state,
        rev: record.rev,
        lists: (since != Some(record.rev)).then(|| {
            app.lists
                .keys()
                .map(|name| {
                    let entries = record.lists.get(name).map_or(&[][..], Vec::as_slice);
                    (name.clone(), entries.iter().map(shown).collect())
                })
                .collect()
        }),
    }
}

/// `view` as an answer, with the name `port` knows each person by.
pub(crate) async fn named(port: &dyn ChannelPort, mut view: View) -> Value {
    let entries = |view: &mut View, each: &mut dyn FnMut(&mut Shown)| {
        for list in view.lists.iter_mut().flat_map(BTreeMap::values_mut) {
            list.iter_mut().for_each(&mut *each);
        }
    };
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    entries(&mut view, &mut |entry| {
        names.insert(entry.by.clone(), String::new());
    });
    let people: Vec<String> = names.keys().cloned().collect();
    for person in people {
        let name = match person.parse::<ActorRef>() {
            Ok(person) => port.actor_info(&person).await.name,
            Err(_) => None,
        };
        let name = name.unwrap_or_else(|| "?".into());
        names.insert(person, name.chars().take(MAX_NAME).collect());
    }
    entries(&mut view, &mut |entry| {
        entry.by.clone_from(&names[&entry.by])
    });
    serde_json::to_value(view).unwrap_or_default()
}

/// The page of a post's file `digest`, when it is in the channel's store
/// and declares an app.
///
/// # Errors
///
/// It is not here, or its declaration cannot be served.
pub(crate) fn stored_app(files_dir: &Path, digest: &str) -> Result<Declaration, String> {
    let page = attachments::any_stored(files_dir, digest)
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() <= MAX_PAGE_BYTES))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .ok_or("The page of this app is not here.")?;
    declaration(&page)?.ok_or_else(|| "This page saves nothing.".into())
}

/// What the apps in the post `event` hold, for a peko that reads the
/// conversation. Only apps this computer keeps.
pub(crate) async fn held(
    port: &dyn ChannelPort,
    files_dir: &Path,
    event: &ChannelEvent,
) -> Vec<Value> {
    let ChannelEvent::Posted {
        msg_id: Some(msg_id),
        attachments: files,
        ..
    } = event
    else {
        return Vec::new();
    };
    let nobody = Person {
        address: String::new(),
        owner: false,
    };
    let mut apps = Vec::new();
    let digests: Vec<String> = files.iter().filter_map(|f| f.sha256.clone()).collect();
    for digest in &digests {
        let path = path_in(files_dir, "apps", msg_id, digest);
        if !path.is_file() {
            continue;
        }
        if let (Ok(app), Ok(record)) = (stored_app(files_dir, digest), load(&path)) {
            let mut app = named(port, view(&app, &record, &nobody, None)).await;
            for entry in app["lists"]
                .as_object_mut()
                .into_iter()
                .flat_map(|l| l.values_mut())
            {
                for entry in entry.as_array_mut().into_iter().flatten() {
                    if let Some(entry) = entry.as_object_mut() {
                        entry.remove("mine");
                        entry.remove("id");
                    }
                }
            }
            if let Some(app) = app.as_object_mut() {
                app.remove("rev");
            }
            apps.push(app);
        }
    }
    apps
}

/// The last answer another computer gave about its app, and when: shown
/// while that computer is off.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Seen {
    pub at: String,
    pub body: Value,
}

/// Keep `body` as the last answer about the app of `file` in `msg_id`.
pub(crate) fn keep_seen(files_dir: &Path, msg_id: &str, file: &str, body: &Value) {
    let seen = Seen {
        at: chrono::Utc::now().to_rfc3339(),
        body: body.clone(),
    };
    if let Err(e) = save(&path_in(files_dir, "apps-seen", msg_id, file), &seen) {
        tracing::debug!("the last answer about an app was not kept: {e}");
    }
}

/// The last answer kept about the app of `file` in `msg_id`.
pub(crate) fn last_seen(files_dir: &Path, msg_id: &str, file: &str) -> Option<Seen> {
    let bytes = std::fs::read(path_in(files_dir, "apps-seen", msg_id, file)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const POLL: &str = r#"<!doctype html><script type="application/json" id="peko-app">
        {"title":"Friday dinner","lists":{"vote":{"per_person":1},"dishes":{},"todo":{"change":"anyone"}}}
        </script><p>Hello</p>"#;

    fn poll() -> Declaration {
        declaration(POLL).unwrap().unwrap()
    }

    fn person(name: &str) -> Person {
        Person {
            address: format!("user:hub:{name}"),
            owner: name == "miz",
        }
    }

    struct App {
        dir: tempfile::TempDir,
        next: std::cell::Cell<u32>,
    }

    impl App {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                next: std::cell::Cell::new(0),
            }
        }
        fn named(&self, who: &str, request: &str, action: Value) -> Result<View, String> {
            act(
                &self.dir.path().join("files"),
                "m1",
                "digest",
                &poll(),
                &person(who),
                request,
                serde_json::from_value(action).unwrap(),
            )
        }
        fn ask(&self, who: &str, action: Value) -> Result<View, String> {
            self.next.set(self.next.get() + 1);
            self.named(who, &format!("r{}", self.next.get()), action)
        }
        fn values(&self, list: &str) -> Vec<Value> {
            let view = self.ask("miz", json!({"do": "read"})).unwrap();
            let entries = &view.lists.unwrap()[list];
            entries.iter().map(|e| e.value.clone()).collect()
        }
    }

    #[test]
    fn a_page_says_what_it_saves() {
        assert_eq!(declaration("<p>a chart</p>"), Ok(None));
        let app = poll();
        assert_eq!(app.title, "Friday dinner");
        assert_eq!(app.lists["vote"].per_person, Some(1));
        assert_eq!(app.lists["dishes"].change, Who::Author);
        for (bad, why) in [
            (r#"{"title":"x","lists":{}}"#, "1 to 10 lists"),
            (r#"{"title":" ","lists":{"a":{}}}"#, "title"),
            (r#"{"title":"x","lists":{"A b":{}}}"#, "lowercase"),
            (
                r#"{"title":"x","lists":{"a":{"per_person":0}}}"#,
                "at least 1",
            ),
            (
                r#"{"title":"x","lists":{"a":{"rule":"y"}}}"#,
                "unknown field",
            ),
        ] {
            let page = format!(r#"<script id="peko-app">{bad}</script>"#);
            let refused = declaration(&page).unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
    }

    #[test]
    fn nothing_is_saved_until_the_owner_starts_it() {
        let app = App::new();
        let vote = json!({"do": "add", "list": "vote", "value": "thai"});
        assert!(app
            .ask("ana", vote.clone())
            .unwrap_err()
            .contains("not been started"));
        assert!(app
            .ask("ana", json!({"do": "start"}))
            .unwrap_err()
            .contains("Only the owner"));
        assert_eq!(
            app.ask("miz", json!({"do": "start"})).unwrap().state,
            State::Running
        );
        app.ask("ana", vote.clone()).unwrap();
        assert_eq!(app.values("vote"), ["thai"]);

        app.ask("miz", json!({"do": "stop"})).unwrap();
        assert!(app.ask("ben", vote).unwrap_err().contains("stopped"));
        assert_eq!(app.values("vote"), ["thai"], "stopping keeps it");
        for owners in ["stop", "delete"] {
            assert!(app.ask("ana", json!({"do": owners})).is_err());
        }
        assert_eq!(
            app.ask("miz", json!({"do": "delete"})).unwrap().state,
            State::New
        );
        assert!(app.values("vote").is_empty());
    }

    #[test]
    fn a_person_has_one_vote_and_changes_only_their_own_entries() {
        let app = App::new();
        app.ask("miz", json!({"do": "start"})).unwrap();
        for (who, what) in [("ana", "thai"), ("ben", "pizza"), ("ana", "sushi")] {
            app.ask(who, json!({"do": "add", "list": "vote", "value": what}))
                .unwrap();
        }
        assert_eq!(app.values("vote"), ["sushi", "pizza"]);

        let view = app
            .ask(
                "ana",
                json!({"do": "add", "list": "dishes", "value": "salad"}),
            )
            .unwrap();
        let salad = &view.lists.unwrap()["dishes"][0];
        assert!(salad.mine);
        let change = json!({"do": "change", "list": "dishes", "id": salad.id, "value": "soup"});
        let remove = json!({"do": "remove", "list": "dishes", "id": salad.id});
        assert!(app.ask("ben", change.clone()).is_err());
        assert!(app.ask("ben", remove.clone()).is_err());
        assert_eq!(app.values("dishes"), ["salad"]);
        app.ask("ana", change).unwrap();
        assert_eq!(app.values("dishes"), ["soup"]);
        app.ask("miz", remove).unwrap();
        assert!(app.values("dishes").is_empty(), "the owner may remove any");

        let view = app
            .ask("ana", json!({"do": "add", "list": "todo", "value": "ice"}))
            .unwrap();
        let id = &view.lists.unwrap()["todo"][0].id;
        app.ask(
            "ben",
            json!({"do": "change", "list": "todo", "id": id, "value": "ice, bought"}),
        )
        .unwrap();
        assert_eq!(app.values("todo"), ["ice, bought"]);
        assert!(app
            .ask("ana", json!({"do": "add", "list": "nope", "value": 1}))
            .is_err());
    }

    #[test]
    fn a_change_that_arrives_twice_is_made_once() {
        let app = App::new();
        app.ask("miz", json!({"do": "start"})).unwrap();
        let add = json!({"do": "add", "list": "dishes", "value": "salad"});
        app.named("ana", "same", add.clone()).unwrap();
        app.named("ana", "same", add).unwrap();
        assert_eq!(app.values("dishes").len(), 1);
    }

    #[test]
    fn a_reader_with_the_newest_revision_is_told_so() {
        let app = App::new();
        let rev = app.ask("miz", json!({"do": "start"})).unwrap().rev;
        let read = json!({"do": "read", "since": rev});
        assert_eq!(app.ask("ana", read.clone()).unwrap().lists, None);
        app.ask("ana", json!({"do": "add", "list": "vote", "value": 1}))
            .unwrap();
        assert!(app.ask("ana", read).unwrap().lists.is_some());
    }

    #[test]
    fn an_app_and_a_person_have_limits() {
        let app = App::new();
        app.ask("miz", json!({"do": "start"})).unwrap();
        let big = json!({"do": "add", "list": "dishes", "value": "x".repeat(MAX_VALUE_BYTES)});
        assert!(app.ask("ana", big).unwrap_err().contains("too long"));
        let nearly = json!({"do": "add", "list": "dishes", "value": "x".repeat(1900)});
        let refused = (0..CHANGES_PER_MINUTE)
            .find_map(|_| app.ask("ben", nearly.clone()).err())
            .unwrap();
        assert!(refused.contains("full"), "{refused}");
        assert_eq!(
            app.values("dishes").len(),
            16,
            "what did not fit was not kept"
        );
        let refused = (0..=CHANGES_PER_MINUTE)
            .find_map(|_| {
                app.ask("cy", json!({"do": "add", "list": "vote", "value": 1}))
                    .err()
            })
            .unwrap();
        assert!(refused.contains("Too many changes"), "{refused}");
    }
}
