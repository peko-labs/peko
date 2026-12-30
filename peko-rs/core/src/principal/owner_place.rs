//! Where the owner writes from when it is not this computer: their phone
//! says its time zone with each message.
//!
//! A peko may run on a computer in another time zone than its owner's, or
//! on a server whose clock is on UTC. Its runs for the owner then read the
//! owner's own clock ([`ClockPromptHandler`]), and a time a tool call names
//! without a zone is read there ([`time_zone`]). A message the owner writes
//! on this computer brings this computer's clock back.
//!
//! Where someone is, is theirs: only a run with the owner's full trust is
//! told. A visitor's run, and the owner's own in a conversation others
//! read, gets this computer's clock, named as such.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Local, Offset as _, Utc};
use chrono_tz::Tz;
use peko_cron::tools::When;
use peko_tools_core::ActingFor;
use serde::{Deserialize, Serialize};

/// The file, in the runtime folder.
const FILE: &str = "owner_place.json";

/// The most characters of the phone's name that are kept.
const NAME_CHARS: usize = 64;

/// What the owner's phone last said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// The owner's account on PekoHub, when they have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    /// What the phone calls itself.
    device: String,
    /// Its IANA time zone. `None` from an app that does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time_zone: Option<String>,
}

impl Place {
    fn zone(&self) -> Option<Tz> {
        self.time_zone.as_deref()?.parse().ok()
    }
}

fn file(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(FILE)
}

fn load(runtime_dir: &Path) -> Option<Place> {
    serde_json::from_slice(&std::fs::read(file(runtime_dir)).ok()?).ok()
}

/// The owner wrote on their phone `device`, which said it is in
/// `time_zone`. A zone this runtime does not know counts as not said.
pub fn on_phone(runtime_dir: &Path, account: Option<&str>, device: &str, time_zone: Option<&str>) {
    let device: String = device
        .chars()
        .filter(|c| !c.is_control())
        .take(NAME_CHARS)
        .collect();
    let place = Place {
        account: account.map(str::to_string),
        device: device.trim().to_string(),
        time_zone: time_zone
            .filter(|tz| tz.parse::<Tz>().is_ok())
            .map(str::to_string),
    };
    if load(runtime_dir).as_ref() == Some(&place) {
        return;
    }
    let saved = serde_json::to_vec_pretty(&place)
        .map_err(std::io::Error::from)
        .and_then(|bytes| {
            let temp = runtime_dir.join(format!("{FILE}.{}.tmp", uuid::Uuid::new_v4()));
            std::fs::write(&temp, bytes)?;
            std::fs::rename(temp, file(runtime_dir))
        });
    if let Err(e) = saved {
        tracing::warn!("could not keep the owner's time zone: {e}");
    }
}

/// The owner wrote on this computer: its clock is theirs.
pub fn here(runtime_dir: &Path) {
    let _ = std::fs::remove_file(file(runtime_dir));
}

/// The place in `runtime_dir`, when `stamp` is a run of the owner alone or
/// of the runtime on their behalf.
fn seen_by(runtime_dir: &Path, stamp: &ActingFor) -> Option<Place> {
    if !stamp.is_owner() {
        return None;
    }
    let place = load(runtime_dir)?;
    let theirs = stamp.actor == ActingFor::runtime().actor
        || stamp.actor == "user:local:local"
        || place
            .account
            .as_ref()
            .is_some_and(|account| stamp.actor == format!("user:hub:{account}"));
    theirs.then_some(place)
}

/// The time zone of the owner, when the run acts for them and it is known
/// to be another than this computer's.
#[must_use]
pub fn time_zone(stamp: &ActingFor) -> Option<Tz> {
    let runtime_dir = crate::common::paths::PathResolver::new().runtime_dir();
    seen_by(&runtime_dir, stamp)?.zone()
}

/// A recorded time as a run reads it: on its owner's clock, whose zone is
/// `zone` ([`time_zone`]), or else on this computer's, to the second. Shown in UTC, a message from before
/// 9:00 in Tokyo was told back as one from the day before.
#[must_use]
pub fn on_their_clock(recorded: &str, zone: Option<Tz>) -> Option<String> {
    let at = DateTime::parse_from_rfc3339(recorded).ok()?;
    let seconds = chrono::SecondsFormat::Secs;
    Some(match zone {
        Some(zone) => at.with_timezone(&zone).to_rfc3339_opts(seconds, false),
        None => at.with_timezone(&Local).to_rfc3339_opts(seconds, false),
    })
}

/// [`peko_cron::tools::parse_when`], with a time without an offset read
/// where the owner is, or else on this computer.
pub fn parse_when(
    text: &str,
    now: DateTime<Utc>,
    stamp: &ActingFor,
    when: When,
) -> anyhow::Result<DateTime<Utc>> {
    match time_zone(stamp) {
        Some(zone) => peko_cron::tools::parse_when(text, now, &zone, when),
        None => peko_cron::tools::parse_when(text, now, &Local, when),
    }
}

/// The clock line of a run of `stamp`, to the minute; `None` leaves the
/// renderer's own, which calls this computer's time local. It names the
/// weekday: left to work it out, a small model put "this weekend" a day late.
/// It leaves out the UTC time, whose date differs from the owner's for part of
/// every day: a small model counted "tomorrow" from it.
fn clock(place: Option<&Place>, stamp: &ActingFor, now: DateTime<Utc>) -> Option<String> {
    const MINUTE: &str = "%A %Y-%m-%dT%H:%M%:z";
    let here = now.with_timezone(&Local);
    let Some(place) = place else {
        return (!stamp.is_owner())
            .then(|| format!("Current time: {} (this computer)", here.format(MINUTE)));
    };
    let phone = match place.device.as_str() {
        "" => "their phone".to_string(),
        name => format!("their phone \"{name}\""),
    };
    let Some(zone) = place.zone() else {
        return Some(format!(
            "Current time: {} (this computer). Your owner writes from {phone}; \
             its time zone is not known.",
            here.format(MINUTE)
        ));
    };
    let there = now.with_timezone(&zone);
    let mut line = format!(
        "Current time: {} (your owner's: {}, from {phone})",
        there.format(MINUTE),
        zone.name()
    );
    let offset = here.offset().fix();
    if offset != there.offset().fix() && offset.local_minus_utc() != 0 {
        line.push_str(&format!(" / {} (this computer)", here.format(MINUTE)));
    }
    Some(line)
}

/// Renders the run's clock ([`peko_engine::CLOCK_SECTION`]).
#[derive(Debug, Default)]
pub struct ClockPromptHandler;

#[async_trait]
impl crate::tools::prompt_sections::PromptSectionProvider for ClockPromptHandler {
    fn section(&self) -> &'static str {
        peko_engine::CLOCK_SECTION
    }

    async fn render(
        &self,
        input: &crate::tools::prompt_sections::PromptSectionInput,
    ) -> Option<String> {
        let stamp = input
            .acting_for
            .clone()
            .unwrap_or_else(ActingFor::unattributed);
        let runtime_dir = crate::common::paths::PathResolver::new().runtime_dir();
        clock(seen_by(&runtime_dir, &stamp).as_ref(), &stamp, Utc::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peko_tools_core::Trust;

    fn owner() -> ActingFor {
        ActingFor {
            actor: "user:hub:7".into(),
            ..ActingFor::runtime()
        }
    }

    fn now() -> DateTime<Utc> {
        "2026-12-28T11:34:20Z".parse().unwrap()
    }

    /// The day it was where they are, whatever day it was in UTC.
    #[test]
    fn a_recorded_time_reads_as_the_day_it_was_for_them() {
        let zone = Some(chrono_tz::Asia::Tokyo);
        assert_eq!(
            on_their_clock("2026-12-29T15:02:49.588985127+00:00", zone).as_deref(),
            Some("2026-12-30T00:02:49+09:00")
        );
        assert_eq!(on_their_clock("t", zone), None);
        let here = on_their_clock("2026-12-29T15:02:49Z", None).unwrap();
        assert_eq!(
            DateTime::parse_from_rfc3339(&here).unwrap().to_utc(),
            DateTime::parse_from_rfc3339("2026-12-29T15:02:49Z")
                .unwrap()
                .to_utc()
        );
    }

    #[test]
    fn the_owners_runs_read_the_phones_clock() {
        let dir = tempfile::tempdir().unwrap();
        on_phone(dir.path(), Some("7"), "Ada's iPhone", Some("Asia/Tokyo"));
        for stamp in [owner(), ActingFor::runtime()] {
            let place = seen_by(dir.path(), &stamp);
            let line = clock(place.as_ref(), &stamp, now()).unwrap();
            assert!(
                line.starts_with(
                    "Current time: Monday 2026-12-28T20:34+09:00 (your owner's: Asia/Tokyo, from \
                     their phone \"Ada's iPhone\")"
                ),
                "{line}"
            );
            // No second date to count "tomorrow" from.
            assert!(!line.contains("UTC"), "{line}");
        }
        // They travel: the next message says so.
        on_phone(dir.path(), Some("7"), "Ada's iPhone", Some("Asia/Shanghai"));
        let place = seen_by(dir.path(), &owner()).unwrap();
        assert_eq!(place.zone(), Some(chrono_tz::Asia::Shanghai));
        // They write on this computer: its clock is theirs again.
        here(dir.path());
        assert_eq!(seen_by(dir.path(), &owner()), None);
        assert_eq!(clock(None, &owner(), now()), None);
    }

    #[test]
    fn no_one_else_is_told_where_the_owner_is() {
        let dir = tempfile::tempdir().unwrap();
        on_phone(dir.path(), Some("7"), "Ada's iPhone", Some("Asia/Tokyo"));
        let visitor = ActingFor {
            actor: "user:hub:8".into(),
            trust: Trust::Untrusted,
            ..ActingFor::runtime()
        };
        // The owner, where others read along.
        let shared = ActingFor {
            trust: Trust::Untrusted,
            owner_request: true,
            ..owner()
        };
        for stamp in [visitor, shared, ActingFor::unattributed()] {
            let place = seen_by(dir.path(), &stamp);
            assert_eq!(place, None);
            let line = clock(place.as_ref(), &stamp, now()).unwrap();
            assert!(line.contains("(this computer)"), "{line}");
            assert!(
                !line.contains("Tokyo") && !line.contains("iPhone"),
                "{line}"
            );
        }
        // Someone the owner gave their trust is not the owner.
        let trusted = ActingFor {
            actor: "user:hub:8".into(),
            ..ActingFor::runtime()
        };
        assert_eq!(seen_by(dir.path(), &trusted), None);
    }

    #[test]
    fn a_phone_that_does_not_say_its_zone_is_still_not_this_computer() {
        let dir = tempfile::tempdir().unwrap();
        for zone in [None, Some("Not/AZone")] {
            on_phone(dir.path(), None, "iPhone\n", zone);
            let place = seen_by(dir.path(), &ActingFor::runtime()).unwrap();
            assert_eq!(place.time_zone, None);
            let line = clock(Some(&place), &ActingFor::runtime(), now()).unwrap();
            assert!(line.contains("phone \"iPhone\"; its time zone is not known"));
            assert!(!line.contains("(local)"), "{line}");
        }
    }
}
