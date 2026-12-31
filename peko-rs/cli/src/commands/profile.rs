//! `peko profile`: how you, or a peko of yours, look to others on PekoHub.
//!
//! For you and for an agent of yours that works in a terminal. A change is
//! made at once. A peko has the `Hub` tool instead, which shows you the
//! finished card first.

use std::path::Path;

use anyhow::{ensure, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{json, Map, Value};

use super::hub::send;
use crate::commands::GlobalPaths;

const CARD: &str = "/v1/me/card";

#[derive(Subcommand)]
pub enum ProfileCommands {
    /// Show the profile card
    Show {
        /// A peko's card instead of yours
        #[arg(long, value_name = "NAME")]
        peko: Option<String>,
    },
    /// Change the profile, at once
    ///
    /// Only what you name changes. A picture is a PNG, JPEG, WebP, GIF or
    /// SVG file; Peko sizes and packs it.
    Set(Box<SetArgs>),
}

#[derive(Args)]
pub struct SetArgs {
    /// Change a peko's card instead of yours
    #[arg(long, value_name = "NAME", conflicts_with_all = ["name", "bio"])]
    peko: Option<String>,
    /// Your name
    #[arg(long)]
    name: Option<String>,
    /// Your bio; `""` removes it
    #[arg(long)]
    bio: Option<String>,
    /// One line under the name
    #[arg(long)]
    status: Option<String>,
    /// A link, starting with `https://`. Repeat for more: these are all it has
    #[arg(long = "link", value_name = "URL")]
    links: Vec<String>,
    /// The name's color
    #[arg(long, value_name = "#RRGGBB")]
    name_color: Option<String>,
    /// The name's lettering, such as pacifico
    #[arg(long, value_name = "FONT")]
    name_font: Option<String>,
    /// A page of yours that the card opens
    #[arg(long, value_name = "URL")]
    page: Option<String>,
    /// A page of yours that runs on the card
    #[arg(long, value_name = "URL")]
    widget: Option<String>,
    /// The picture across the top
    #[arg(long, value_name = "PATH")]
    banner: Option<String>,
    /// The picture behind the card
    #[arg(long, value_name = "PATH")]
    background: Option<String>,
    /// The picture around the face. For one that moves, a GIF, or repeat
    /// this for each of its pictures in order
    #[arg(long, value_name = "PATH")]
    frame: Vec<String>,
    /// What plays as the card opens: a GIF, or its pictures in order
    #[arg(long, value_name = "PATH")]
    effect: Vec<String>,
    /// The picture behind the name in lists of chats
    #[arg(long, value_name = "PATH")]
    nameplate: Option<String>,
    /// How long the pictures of a moving one take together, up to 3
    #[arg(long)]
    seconds: Option<f64>,
    /// Take this off the card. Repeat for more
    #[arg(long, value_enum, value_name = "PART")]
    clear: Vec<Part>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Part {
    Status,
    Links,
    NameColor,
    NameFont,
    Page,
    Widget,
    Banner,
    Background,
    Frame,
    Effect,
    Nameplate,
}

impl Part {
    const fn field(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Links => "links",
            Self::NameColor => "nameColor",
            Self::NameFont => "nameFont",
            Self::Page => "page",
            Self::Widget => "widget",
            Self::Banner => "banner",
            Self::Background => "background",
            Self::Frame => "frame",
            Self::Effect => "effect",
            Self::Nameplate => "nameplate",
        }
    }
}

/// The whole path of a file here; the engine does not know this folder.
fn whole(path: &String) -> Result<String> {
    ensure!(Path::new(path).is_file(), "There is no file {path}");
    let path = std::path::absolute(path)?;
    Ok(path.to_str().context("Choose a UTF-8 path")?.to_owned())
}

/// What changes on the card, as PekoHub names it; pictures by their paths.
fn card_of(args: &SetArgs) -> Result<Map<String, Value>> {
    let mut card = Map::new();
    for (field, words) in [
        ("status", &args.status),
        ("nameColor", &args.name_color),
        ("nameFont", &args.name_font),
        ("page", &args.page),
        ("widget", &args.widget),
    ] {
        if let Some(words) = words {
            card.insert(field.into(), json!(words));
        }
    }
    if !args.links.is_empty() {
        card.insert("links".into(), json!(args.links));
    }
    for (field, paths) in [
        ("banner", args.banner.as_slice()),
        ("background", args.background.as_slice()),
        ("frame", &args.frame),
        ("effect", &args.effect),
        ("nameplate", args.nameplate.as_slice()),
    ] {
        if !paths.is_empty() {
            let paths = paths.iter().map(whole).collect::<Result<Vec<_>>>()?;
            card.insert(field.into(), json!(paths));
        }
    }
    if let Some(seconds) = args.seconds {
        ensure!(
            card.contains_key("frame") || card.contains_key("effect"),
            "--seconds goes with --frame or --effect"
        );
        card.insert("seconds".into(), json!(seconds));
    }
    for part in &args.clear {
        let field = part.field();
        let nothing = match part {
            Part::Links => json!([]),
            _ => Value::Null,
        };
        ensure!(
            card.insert(field.into(), nothing).is_none(),
            "`{field}` is both set and cleared"
        );
    }
    Ok(card)
}

/// The query that names a peko's card, by the peko's Hub ID.
async fn whose(peko: Option<&str>, paths: &GlobalPaths) -> Result<Vec<(String, String)>> {
    let Some(name) = peko else {
        return Ok(Vec::new());
    };
    let id = super::principal::hub_id_of(name, paths)
        .await?
        .with_context(|| format!("{name} is not on PekoHub yet"))?;
    Ok(vec![("peko".into(), id)])
}

pub async fn handle_profile(cmd: ProfileCommands, paths: &GlobalPaths) -> Result<()> {
    let args = match cmd {
        ProfileCommands::Show { peko } => {
            let query = whose(peko.as_deref(), paths).await?;
            let card = send("GET".into(), CARD.into(), query, None).await?;
            println!("{card:#}");
            return Ok(());
        }
        ProfileCommands::Set(args) => args,
    };
    let card = card_of(&args)?;
    ensure!(
        !card.is_empty() || args.name.is_some() || args.bio.is_some(),
        "Name what to change"
    );
    let query = whose(args.peko.as_deref(), paths).await?;
    let mut out = Map::new();
    // The card first: of these, only its files can be wrong.
    if !card.is_empty() {
        let answer = send("PATCH".into(), CARD.into(), query, Some(card.into())).await?;
        out.insert("card".into(), answer["card"].clone());
        out.insert("held".into(), answer["held"].clone());
    }
    for (field, words) in [("name", &args.name), ("bio", &args.bio)] {
        let Some(words) = words else { continue };
        let path = format!("/v1/people/me/{field}");
        let answer = send(
            "PUT".into(),
            path,
            Vec::new(),
            Some(json!({ field: words })),
        )
        .await;
        let answer = match answer {
            Ok(answer) => answer,
            Err(e) if out.is_empty() => return Err(e),
            Err(e) => {
                let done: Vec<&str> = out
                    .keys()
                    .map(String::as_str)
                    .filter(|k| *k != "held")
                    .collect();
                return Err(e.context(format!(
                    "Your {field} is as it was; changed: {}",
                    done.join(", ")
                )));
            }
        };
        let now = if field == "name" {
            "displayName"
        } else {
            "bio"
        };
        out.insert(field.into(), answer[now].clone());
    }
    println!("{:#}", Value::Object(out));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{Cli, Commands};
    use clap::Parser;

    fn card(line: &[&str]) -> Result<Value> {
        let cli = Cli::try_parse_from(["peko", "profile", "set"].iter().chain(line))?;
        let Commands::Profile(ProfileCommands::Set(args)) = cli.command else {
            panic!("not a change")
        };
        card_of(&args).map(Value::from)
    }

    #[test]
    fn a_change_names_only_what_changes() {
        assert_eq!(card(&["--name", "Mika"]).unwrap(), json!({}));
        assert_eq!(
            card(&["--status", "out for ramen", "--name-font", "pacifico"]).unwrap(),
            json!({"status": "out for ramen", "nameFont": "pacifico"})
        );
        assert_eq!(
            card(&["--clear", "frame", "--clear", "links"]).unwrap(),
            json!({"frame": null, "links": []})
        );
        assert!(card(&["--status", "x", "--clear", "status"]).is_err());
        assert!(card(&["--seconds", "2"]).is_err());
        assert!(card(&["--peko", "scribe", "--bio", "x"]).is_err());
    }

    #[test]
    fn pictures_are_whole_paths_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, "x").unwrap();
            path.to_str().unwrap().to_owned()
        };
        let (a, b) = (path("a.svg"), path("b.svg"));
        assert_eq!(
            card(&["--frame", &a, "--frame", &b, "--seconds", "1.5"]).unwrap(),
            json!({"frame": [a, b], "seconds": 1.5})
        );
        let missing = card(&["--banner", "no-such-file.png"]).unwrap_err();
        assert!(missing.to_string().contains("no-such-file.png"));
    }
}
