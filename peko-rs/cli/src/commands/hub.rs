//! `peko post` and `peko hub`: PekoHub from the command line, as you.
//!
//! For you and for an agent of yours that works in a terminal, as `gh` is
//! for GitHub. What they send goes out at once. A peko cannot use them: it
//! has the `Hub` tool, which asks you.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use peko_core::ipc::{DaemonClient, RequestPacket};
use serde_json::{json, Map, Value};

#[derive(Subcommand)]
pub enum PostCommands {
    /// List your posts, or find others'
    ///
    /// Without options: your own posts, private ones too.
    List(ListArgs),
    /// Show a post with its replies
    Show { id: String },
    /// Post something, at once
    New {
        #[arg(long)]
        title: String,
        /// Who can read it
        #[arg(long, value_enum, required_unless_present = "community")]
        visibility: Option<Visibility>,
        #[command(flatten)]
        content: Content,
    },
    /// Change a post
    ///
    /// Only what you name changes. `--photo`, `--file` and `--topic` name
    /// all that the post is to have from now on.
    Edit {
        id: String,
        #[arg(long)]
        title: Option<String>,
        /// Who can read it
        #[arg(long, value_enum)]
        visibility: Option<Visibility>,
        #[command(flatten)]
        content: Content,
    },
    /// Reply to a post
    Reply {
        id: String,
        #[command(flatten)]
        body: Body,
        /// The reply this one answers
        #[arg(long, value_name = "REPLY")]
        to: Option<String>,
    },
    /// Close a post: it stays, and takes no more replies
    Close {
        id: String,
        /// answered, arranged, withdrawn or expired
        #[arg(long)]
        reason: Option<String>,
    },
    /// Open a closed post again
    Reopen { id: String },
    /// Delete a post for good
    Delete { id: String },
}

#[derive(Args)]
pub struct ListArgs {
    /// Posts with these words
    #[arg(long)]
    search: Option<String>,
    /// Posts of the person with this handle
    #[arg(long, value_name = "HANDLE")]
    author: Option<String>,
    /// Posts on this topic
    #[arg(long)]
    topic: Option<String>,
    /// Posts for the members of this community of yours
    #[arg(long, value_name = "ADDRESS")]
    community: Option<String>,
    /// Your friends' posts and yours, newest first
    #[arg(long, conflicts_with_all = ["search", "author", "topic", "community"])]
    friends: bool,
    /// How many, where PekoHub gives them in pages
    #[arg(long)]
    limit: Option<u32>,
    /// The `nextCursor` of the page before
    #[arg(long)]
    cursor: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Visibility {
    Public,
    Friends,
    Community,
    Private,
}

#[derive(Args)]
pub struct Body {
    /// The text, in Markdown
    #[arg(long)]
    body: Option<String>,
    /// Read the text from this file (`-` for standard input)
    #[arg(long, value_name = "PATH", conflicts_with = "body")]
    body_file: Option<PathBuf>,
}

#[derive(Args)]
pub struct Content {
    #[command(flatten)]
    body: Body,
    /// For the members of this community of yours
    #[arg(long, value_name = "ADDRESS")]
    community: Option<String>,
    /// A photo to show: JPEG, PNG or WebP. Repeat for more
    #[arg(long = "photo", value_name = "PATH")]
    photos: Vec<String>,
    /// A file to add, up to 10 MB. Repeat for more
    #[arg(long = "file", value_name = "PATH")]
    files: Vec<String>,
    /// A topic. Repeat for more
    #[arg(long = "topic")]
    topics: Vec<String>,
    /// A public web page to show with it
    #[arg(long, value_name = "URL")]
    page: Option<String>,
}

/// `peko hub get /v1/me/friends`
#[derive(Args)]
pub struct HubArgs {
    /// get, post, put, patch or delete
    method: String,
    /// The path, starting with `/v1/`
    path: String,
    /// A query parameter. Repeat for more
    #[arg(short = 'f', long = "field", value_name = "NAME=VALUE")]
    fields: Vec<String>,
    /// The JSON body
    #[arg(long, value_name = "JSON")]
    body: Option<String>,
    /// Read the JSON body from this file (`-` for standard input)
    #[arg(long, value_name = "PATH", conflicts_with = "body")]
    body_file: Option<PathBuf>,
}

type Query = Vec<(String, String)>;

/// One call, ready to send.
#[derive(Debug, PartialEq)]
struct Call {
    method: &'static str,
    path: String,
    query: Query,
    body: Option<Value>,
}

impl Call {
    fn new(method: &'static str, path: impl Into<String>, body: Option<Value>) -> Self {
        Self {
            method,
            path: path.into(),
            query: vec![],
            body,
        }
    }
}

pub(super) fn read(path: &Path) -> Result<String> {
    if path == Path::new("-") {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        return Ok(text);
    }
    std::fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))
}

impl Body {
    fn text(self) -> Result<Option<String>> {
        match self.body_file {
            Some(path) => read(&path).map(Some),
            None => Ok(self.body),
        }
    }
}

/// What a post carries, as PekoHub's field names it. A file that is on this
/// computer is named by its whole path; anything else is an ID it has.
fn carried(named: &[String]) -> Result<Value> {
    let whole = |one: &String| -> Result<String> {
        if !Path::new(one).exists() {
            let an_id = one.len() == 36 && one.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            ensure!(an_id, "There is no file {one}");
            return Ok(one.clone());
        }
        let path = std::path::absolute(one)?;
        Ok(path.to_str().context("Choose a UTF-8 path")?.to_owned())
    };
    Ok(json!(named
        .iter()
        .map(whole)
        .collect::<Result<Vec<_>>>()?))
}

fn fields(
    title: Option<String>,
    visibility: Option<Visibility>,
    content: Content,
) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    if let Some(title) = title {
        out.insert("title".into(), json!(title));
    }
    let visibility = match (visibility, &content.community) {
        (Some(Visibility::Community), None) => bail!("Name the community with --community"),
        (None | Some(Visibility::Community), Some(_)) => Some("community"),
        (Some(_), Some(_)) => bail!("--community goes with --visibility community"),
        (Some(Visibility::Public), None) => Some("public"),
        (Some(Visibility::Friends), None) => Some("friends"),
        (Some(Visibility::Private), None) => Some("private"),
        (None, None) => None,
    };
    if let Some(visibility) = visibility {
        out.insert("visibility".into(), json!(visibility));
    }
    if let Some(body) = content.body.text()? {
        out.insert("body".into(), json!(body));
    }
    for (name, one) in [("community", content.community), ("site", content.page)] {
        if let Some(one) = one {
            out.insert(name.into(), json!(one));
        }
    }
    for (name, named) in [("photos", &content.photos), ("files", &content.files)] {
        if !named.is_empty() {
            out.insert(name.into(), carried(named)?);
        }
    }
    if !content.topics.is_empty() {
        out.insert("topics".into(), json!(content.topics));
    }
    Ok(out)
}

fn list(args: ListArgs) -> Call {
    let finds = args.search.is_some()
        || args.author.is_some()
        || args.topic.is_some()
        || args.community.is_some();
    let path = if finds {
        "/v1/posts"
    } else if args.friends {
        "/v1/me/feed"
    } else {
        "/v1/me/posts"
    };
    let author = args.author.map(|a| a.trim_start_matches('@').to_owned());
    let limit = args.limit.map(|limit| limit.to_string());
    let mut call = Call::new("GET", path, None);
    call.query = [
        ("q", args.search),
        ("author", author),
        ("topic", args.topic),
        ("community", args.community),
        ("limit", limit),
        ("cursor", args.cursor),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name.to_owned(), value?)))
    .collect();
    call
}

/// A post's path. An ID is one part of it, whatever was typed.
fn post(id: &str, rest: &str) -> Result<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    ensure!(
        !id.is_empty() && id.chars().all(plain),
        "`{id}` is not a post's ID"
    );
    Ok(format!("/v1/posts/{id}{rest}"))
}

fn call_of(cmd: PostCommands) -> Result<Call> {
    Ok(match cmd {
        PostCommands::List(args) => list(args),
        PostCommands::Show { id } => Call::new("GET", post(&id, "")?, None),
        PostCommands::New {
            title,
            visibility,
            content,
        } => {
            let mut fields = fields(Some(title), visibility, content)?;
            fields.entry("body").or_insert_with(|| json!(""));
            Call::new("POST", "/v1/posts", Some(fields.into()))
        }
        PostCommands::Edit {
            id,
            title,
            visibility,
            content,
        } => {
            let fields = fields(title, visibility, content)?;
            ensure!(!fields.is_empty(), "Name what to change");
            Call::new("PATCH", post(&id, "")?, Some(fields.into()))
        }
        PostCommands::Reply { id, body, to } => {
            let text = body.text()?.context("Give the reply with --body")?;
            let mut body = json!({ "body": text });
            if let Some(to) = to {
                body["parentId"] = json!(to);
            }
            Call::new("POST", post(&id, "/replies")?, Some(body))
        }
        PostCommands::Close { id, reason } => {
            let body = reason.map_or_else(|| json!({}), |reason| json!({ "reason": reason }));
            Call::new("POST", post(&id, "/close")?, Some(body))
        }
        PostCommands::Reopen { id } => Call::new("POST", post(&id, "/reopen")?, Some(json!({}))),
        PostCommands::Delete { id } => Call::new("DELETE", post(&id, "")?, None),
    })
}

/// PekoHub's answer. A refusal is an error in PekoHub's own words.
pub(super) async fn send(
    method: String,
    path: String,
    query: Query,
    body: Option<Value>,
) -> Result<Value> {
    let client = DaemonClient::connect()
        .await
        .map_err(|_| anyhow::anyhow!("Peko is not running. Start it with `peko engine start`."))?;
    let (status, text) = client
        .hub_call(RequestPacket::HubCall {
            request_id: 0,
            method,
            path,
            query,
            body,
        })
        .await?;
    let answer: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!(text));
    if status >= 400 {
        let said = answer["error"].as_str().or(answer["message"].as_str());
        bail!("PekoHub: {} ({status})", said.unwrap_or("it refused"));
    }
    Ok(answer)
}

pub async fn handle_post(cmd: PostCommands, as_json: bool) -> Result<()> {
    let deleted = match &cmd {
        PostCommands::Delete { id } => Some(id.clone()),
        _ => None,
    };
    let call = call_of(cmd)?;
    let answer = send(call.method.into(), call.path, call.query, call.body).await?;
    if let Some(id) = deleted {
        // PekoHub answers a delete with nothing.
        if as_json {
            println!("{}", json!({ "deleted": id }));
        } else {
            println!("Deleted {id}");
        }
    } else if as_json {
        println!("{answer}");
    } else {
        print!("{}", shown(&answer));
    }
    Ok(())
}

pub async fn handle_hub(args: HubArgs) -> Result<()> {
    let query = args
        .fields
        .iter()
        .map(|field| {
            let (name, value) = field
                .split_once('=')
                .with_context(|| format!("`{field}` is not NAME=VALUE"))?;
            Ok((name.to_owned(), value.to_owned()))
        })
        .collect::<Result<_>>()?;
    let body = match args.body_file {
        Some(path) => Some(read(&path)?),
        None => args.body,
    };
    let body = body
        .map(|text| serde_json::from_str(&text).context("The body is not JSON"))
        .transpose()?;
    let answer = send(args.method, args.path, query, body).await?;
    if answer != json!("") {
        println!("{answer:#}");
    }
    Ok(())
}

/// Other people's text may not move the cursor or color the terminal.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

fn shown(answer: &Value) -> String {
    let text = |of: &Value| plain(of.as_str().unwrap_or_default());
    let line = |post: &Value| {
        let closed = if post["status"] == "closed" {
            "  closed"
        } else {
            ""
        };
        format!(
            "{}  {}{closed}  {}\n",
            text(&post["id"]),
            text(&post["visibility"]),
            text(&post["title"]).replace('\n', " ")
        )
    };
    if let Some(posts) = answer["posts"].as_array() {
        let mut out: String = posts.iter().map(line).collect();
        if posts.is_empty() {
            out.push_str("No posts.\n");
        }
        if let Some(next) = answer["nextCursor"].as_str() {
            out.push_str(&format!("More with --cursor {}\n", plain(next)));
        }
        return out;
    }
    let mut out = String::new();
    if answer["post"].is_object() {
        let post = &answer["post"];
        out.push_str(&line(post));
        if let Some(url) = post["url"].as_str() {
            out.push_str(&format!("{}\n", plain(url)));
        }
        if answer["replies"].is_array() {
            out.push_str(&format!("\n{}\n", text(&post["body"])));
        }
    }
    let one = answer.get("reply").into_iter();
    for reply in one.chain(answer["replies"].as_array().into_iter().flatten()) {
        out.push_str(&format!(
            "\n{}  @{}\n{}\n",
            text(&reply["id"]),
            text(&reply["author"]["handle"]),
            text(&reply["body"])
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{Cli, Commands};
    use clap::Parser;

    fn call(line: &[&str]) -> Result<Call> {
        let cli = Cli::try_parse_from(["peko", "post"].iter().chain(line))?;
        let Commands::Post(cmd) = cli.command else {
            panic!("not a post command")
        };
        call_of(cmd)
    }

    #[test]
    fn a_new_post_says_who_can_read_it() {
        assert!(call(&["new", "--title", "Hi"]).is_err());
        let made = call(&["new", "--title", "Hi", "--visibility", "public"]).unwrap();
        let body = json!({"title": "Hi", "body": "", "visibility": "public"});
        assert_eq!(made, Call::new("POST", "/v1/posts", Some(body)));
        let made = call(&["new", "--title", "Hi", "--community", "book-club"]).unwrap();
        assert_eq!(made.body.unwrap()["visibility"], "community");
        let both = ["--visibility", "public", "--community", "book-club"];
        assert!(call(&[&["new", "--title", "Hi"][..], &both].concat()).is_err());
        assert!(call(&["new", "--title", "Hi", "--visibility", "community"]).is_err());
    }

    #[test]
    fn photos_and_files_are_whole_paths_or_ids() {
        let dir = tempfile::tempdir().unwrap();
        let menu = dir.path().join("menu.pdf");
        std::fs::write(&menu, "x").unwrap();
        let menu = menu.to_str().unwrap();
        let id = "0b6c7a4e-0000-4000-8000-000000000000";
        let made = call(&["edit", "p_1", "--file", menu, "--photo", id]).unwrap();
        let body = json!({"files": [menu], "photos": [id]});
        assert_eq!(made, Call::new("PATCH", "/v1/posts/p_1", Some(body)));
        let missing = call(&["edit", "p_1", "--file", "no-such-file"]).unwrap_err();
        assert!(missing.to_string().contains("no-such-file"));
        assert!(call(&["edit", "p_1"]).is_err());
    }

    #[test]
    fn a_list_is_yours_until_it_looks_for_something() {
        assert_eq!(call(&["list"]).unwrap().path, "/v1/me/posts");
        assert_eq!(call(&["list", "--friends"]).unwrap().path, "/v1/me/feed");
        let found = call(&["list", "--author", "@ada", "--limit", "5"]).unwrap();
        assert_eq!(found.path, "/v1/posts");
        let query = [("author", "ada"), ("limit", "5")];
        assert_eq!(found.query, query.map(|(n, v)| (n.into(), v.into())));
    }

    #[test]
    fn an_id_is_one_part_of_the_path() {
        for id in ["../me", "p_1/close", "", "p_1?x=1"] {
            assert!(call(&["delete", id]).is_err(), "{id}");
        }
        assert_eq!(call(&["close", "p_1"]).unwrap().path, "/v1/posts/p_1/close");
    }

    #[test]
    fn a_title_cannot_draw_on_the_terminal() {
        let post = json!({"id": "p_1", "visibility": "public", "title": "a\u{1b}[2Jb\nc"});
        assert_eq!(shown(&json!({"posts": [post]})), "p_1  public  a[2Jb c\n");
    }
}
