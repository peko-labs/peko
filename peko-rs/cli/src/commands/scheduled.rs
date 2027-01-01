//! `peko send --at` and `peko scheduled`: messages the engine sends later,
//! the ones Peko Chat's *Send later* keeps.

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use clap::Subcommand;
use peko_core::ipc::packet::{RequestPacket, ResponsePacket, ScheduledMessage, ScheduledTarget};
use peko_core::ipc::DaemonClient;

#[derive(Subcommand)]
pub enum ScheduledCommands {
    /// The messages waiting to be sent, soonest first
    List,
    /// Change a waiting message: its text, its time, or both
    Edit {
        /// The message's id, from `peko scheduled list`
        id: String,
        /// The new text
        #[arg(long)]
        text: Option<String>,
        /// The new time, written as for `peko send --at`
        #[arg(long, value_name = "TIME", required_unless_present = "text")]
        at: Option<String>,
    },
    /// Send a waiting message now
    SendNow {
        /// The message's id, from `peko scheduled list`
        id: String,
    },
    /// Drop a waiting message
    Cancel {
        /// The message's id, from `peko scheduled list`
        id: String,
    },
}

/// A time to send at: `30m`, `2h` or `3d` from now, a time on this
/// computer's clock (`2027-01-05 09:00`), or RFC 3339.
pub(super) fn time(text: &str) -> Result<DateTime<Utc>> {
    let text = text.trim();
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Ok(at.with_timezone(&Utc));
    }
    for form in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
        if let Ok(at) = NaiveDateTime::parse_from_str(text, form) {
            return Local
                .from_local_datetime(&at)
                .earliest()
                .map(|at| at.with_timezone(&Utc))
                .with_context(|| format!("The clock skips {text} here"));
        }
    }
    super::log::parse_duration_secs(text)
        .ok()
        .and_then(|secs| chrono::Duration::try_seconds(i64::try_from(secs).ok()?))
        .and_then(|wait| Utc::now().checked_add_signed(wait))
        .with_context(|| {
            format!("`{text}` is not a time. Write `30m`, `2h`, `2027-01-05 09:00` or RFC 3339")
        })
}

async fn ask(packet: RequestPacket) -> Result<ResponsePacket> {
    DaemonClient::connect()
        .await
        .context("Engine is not running. Start it with: peko engine start")?
        .request_response(packet)
        .await
}

/// Keep a message for later (`peko send --at`).
pub(super) async fn add(packet: RequestPacket) -> Result<()> {
    let ResponsePacket::ScheduledSaved { message, .. } = ask(packet).await? else {
        bail!("unexpected reply from the engine");
    };
    println!("{}", line(&message));
    println!(
        "Change or drop it with: peko scheduled edit|cancel {}",
        message.id
    );
    Ok(())
}

pub async fn handle_scheduled(cmd: ScheduledCommands, json: bool) -> Result<()> {
    let (packet, done) = match cmd {
        ScheduledCommands::List => (
            RequestPacket::ScheduledList { request_id: 0 },
            String::new(),
        ),
        ScheduledCommands::Edit { id, text, at } => {
            ensure!(
                text.as_deref().is_none_or(|text| !text.trim().is_empty()),
                "The text is empty. Drop the message with `peko scheduled cancel {id}`"
            );
            let deliver_at = at.as_deref().map(time).transpose()?;
            let packet = RequestPacket::ScheduledUpdate {
                request_id: 0,
                id,
                text,
                deliver_at,
            };
            (packet, String::new())
        }
        ScheduledCommands::SendNow { id } => {
            let done = format!("Sending {id} now");
            (RequestPacket::ScheduledSendNow { request_id: 0, id }, done)
        }
        ScheduledCommands::Cancel { id } => {
            let done = format!("Dropped {id}");
            (RequestPacket::ScheduledCancel { request_id: 0, id }, done)
        }
    };
    match ask(packet).await? {
        ResponsePacket::ScheduledListResult { messages, .. } if json => {
            println!("{}", serde_json::to_string_pretty(&messages)?);
        }
        ResponsePacket::ScheduledListResult { messages, .. } => {
            if messages.is_empty() {
                println!("No message waits to be sent.");
            }
            for message in &messages {
                println!("{}", line(message));
            }
        }
        ResponsePacket::ScheduledSaved { message, .. } if json => {
            println!("{}", serde_json::to_string_pretty(&message)?);
        }
        ResponsePacket::ScheduledSaved { message, .. } => println!("{}", line(&message)),
        ResponsePacket::Done { .. } if json => println!("{}", serde_json::json!({ "done": true })),
        ResponsePacket::Done { .. } => println!("{done}"),
        other => return Err(peko_core::ipc::unexpected_response(&other)),
    }
    Ok(())
}

fn line(message: &ScheduledMessage) -> String {
    let to = match &message.target {
        ScheduledTarget::Peko { name } => name,
        ScheduledTarget::Channel { channel } => channel,
    };
    let at = message.deliver_at.with_timezone(&Local);
    let files = match message.attachments.len() {
        0 => String::new(),
        n => format!("  (+{n} file(s))"),
    };
    let failed = match &message.error {
        Some(why) => format!("  NOT SENT: {why}"),
        None => String::new(),
    };
    format!(
        "{}  {}  to {to}  {}{files}{failed}",
        message.id,
        at.format("%Y-%m-%d %H:%M"),
        message.text.replace('\n', " ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_a_wait_a_local_time_or_rfc3339() {
        let wait = time("2h").unwrap() - Utc::now();
        assert!((118..=120).contains(&wait.num_minutes()), "{wait}");
        let noon = Local.with_ymd_and_hms(2027, 6, 1, 12, 0, 0).unwrap();
        assert_eq!(time("2027-06-01 12:00").unwrap(), noon);
        assert_eq!(time("2027-06-01T12:00").unwrap(), noon);
        let utc = Utc.with_ymd_and_hms(2027, 6, 1, 3, 0, 0).unwrap();
        assert_eq!(time("2027-06-01T12:00:00+09:00").unwrap(), utc);
        for not in ["", "soon", "9:00", "2h ago", "99999999999999999d"] {
            assert!(time(not).is_err(), "{not}");
        }
    }
}
