//! Runs every example of `docs/cli.md` (phase 4b task 3.8) against [`Stack::start`], in the
//! order the document shows them, and checks that the document covers every command and the
//! whole exit-code table.
//!
//! The examples are the ```` ```console ```` blocks: a line `$ rustdrive …` is a command, the
//! lines after it its documented output. A trailing `# exit N` comment is the exit code the
//! command must end with (0 otherwise). With `--json`, a successful command's output must have
//! the documented JSON shape: the same keys at every level and values of the same kind (`null`
//! matches anything; an array element must match one documented element, and a documented
//! non-empty array must not be printed empty). A failing `--json` command's documented output is
//! its problem+json error on stderr, compared the same way. Plain output is not compared, since
//! it carries IDs and times.
//!
//! A block runs as the signed-in member unless an HTML comment right above it says otherwise:
//! `<!-- cli-docs: admin -->` (the organization admin), `<!-- cli-docs: fresh -->` (a new
//! CLI with nobody signed in and no server remembered) or `<!-- cli-docs: insights -->` (the
//! member of an in-process server with AI insights turned on, whose [`DESCRIBED`] file has
//! them; the test server has the feature off). What the document's values stand for:
//!
//! - `https://drive.example.com` is the test server; `drive:/<path>` is `<path>` inside a fresh
//!   scratch folder of the member's personal drive, which holds an empty `inbox` folder;
//!   `./<path>` is `<path>` in a temporary local folder with the files of [`LOCAL_FILES`].
//! - `<subject>` is the admin's subject; `<permission-id>`, `<link-id>`, `<request-id>` and
//!   `<cursor>` are read from the `--json` output of the last `share add`, `link create`,
//!   `request create` and `changes`.
//! - `https://id.example.com` is a mock authorization server whose device grant approves at
//!   once with the member's token, and `login` without `--issuer` gets `--issuer` and `--client-id` of it: the test server's discovery
//!   document names the test issuer, which has no device grant.
//! - `< ./<file>` feeds the file to stdin; a `--follow` command runs for [`FOLLOW_FOR`] and
//!   passes if it is still following then.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod cli_support;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use axum::routing::{get, post};
use axum::{Json, Router};
use clap::{CommandFactory, Parser};
use cli_support::{ADMIN, Cli, MEMBER, Outcome, Stack, mkdir, personal_root, unique};
use rustdrive_application::usecases::upload::testing::upload_bytes;
use rustdrive_cli::{ClientCommand, ClientGlobals, Exit};
use rustdrive_domain::NodeId;
use serde_json::{Value, json};

const DOC: &str = include_str!("../../../docs/cli.md");
const DOC_SERVER: &str = "https://drive.example.com";
const DOC_ISSUER: &str = "https://id.example.com";
const FOLLOW_FOR: Duration = Duration::from_secs(3);
const MOCK_CLIENT_ID: &str = "rustdrive-cli";

/// The local files the examples use, relative to `./`.
const LOCAL_FILES: [(&str, &str); 6] = [
    ("report.pdf", "%PDF-1.7 quarterly report"),
    ("notes.txt", "meeting notes\n"),
    (
        "contract.json",
        r#"{"status": "draft", "parties": ["ACME", "Initech"]}"#,
    ),
    ("password.txt", "correct horse battery staple\n"),
    ("site/index.html", "<h1>Home</h1>\n"),
    ("site/about.html", "<h1>About</h1>\n"),
];

/// The file of the `insights` blocks, and what its insights say.
const DESCRIBED: (&str, &str) = (
    "letter.txt",
    "A letter from Ann about an invoice due in May.",
);

/// Which `--json` output a placeholder is read from, and where in it.
const CAPTURES: [(&str, &str, &str); 4] = [
    ("share add", "<permission-id>", "/id"),
    ("link create", "<link-id>", "/link/id"),
    ("request create", "<request-id>", "/request/id"),
    ("changes", "<cursor>", "/nextCursor"),
];

#[derive(Debug, Parser)]
struct Argv {
    #[command(flatten)]
    globals: ClientGlobals,
    #[command(subcommand)]
    command: ClientCommand,
}

/// Who runs a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Identity {
    Member,
    Admin,
    Fresh,
    Insights,
}

/// One `$ rustdrive …` line and what the document says it prints.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Command {
    /// 1-based line in `docs/cli.md`.
    line: usize,
    /// The words after `rustdrive`.
    args: Vec<String>,
    /// The file of a `< file` redirection.
    stdin: Option<String>,
    exit: u8,
    output: String,
}

impl Command {
    fn name(&self) -> &'static str {
        let argv = std::iter::once("rustdrive").chain(self.args.iter().map(String::as_str));
        Argv::try_parse_from(argv)
            .unwrap_or_else(|e| panic!("docs/cli.md:{}: {e}", self.line))
            .command
            .name()
    }

    fn json(&self) -> bool {
        self.args.iter().any(|a| a == "--json")
    }

    fn follows(&self) -> bool {
        self.args.iter().any(|a| a == "--follow" || a == "-f")
    }
}

#[derive(Debug)]
struct Block {
    identity: Identity,
    commands: Vec<Command>,
}

// ---------------------------------------------------------------------------------------------
// Reading the document

/// The console blocks of `doc`, in order.
fn blocks(doc: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut identity = Identity::Member;
    let mut current: Option<Block> = None;
    for (index, line) in doc.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(block) = current.as_mut() {
            if trimmed == "```" {
                blocks.extend(current.take());
            } else {
                add_line(block, index + 1, line);
            }
        } else if trimmed == "```console" {
            current = Some(Block {
                identity: std::mem::replace(&mut identity, Identity::Member),
                commands: Vec::new(),
            });
        } else if let Some(marked) = marker(trimmed) {
            identity = marked;
        } else if !trimmed.is_empty() {
            identity = Identity::Member;
        }
    }
    assert!(current.is_none(), "docs/cli.md: unclosed console block");
    blocks
}

fn marker(line: &str) -> Option<Identity> {
    let name = line.strip_prefix("<!-- cli-docs:")?.strip_suffix("-->")?;
    match name.trim() {
        "admin" => Some(Identity::Admin),
        "fresh" => Some(Identity::Fresh),
        "insights" => Some(Identity::Insights),
        other => panic!("docs/cli.md: unknown cli-docs marker `{other}`"),
    }
}

fn add_line(block: &mut Block, line: usize, text: &str) {
    if let Some(command_line) = text.strip_prefix("$ ") {
        block.commands.push(command(line, command_line));
    } else if let Some(last) = block.commands.last_mut() {
        last.output.push_str(text);
        last.output.push('\n');
    } else {
        panic!("docs/cli.md:{line}: output before any `$ ` command");
    }
}

fn command(line: usize, text: &str) -> Command {
    let (mut words, comment) =
        split_words(text).unwrap_or_else(|e| panic!("docs/cli.md:{line}: {e}"));
    assert_eq!(
        words.first().map(String::as_str),
        Some("rustdrive"),
        "docs/cli.md:{line}: commands start with `rustdrive`"
    );
    words.remove(0);
    let stdin = match words.iter().position(|w| w == "<") {
        Some(at) => {
            assert_eq!(
                at + 2,
                words.len(),
                "docs/cli.md:{line}: `< file` ends the line"
            );
            words.pop()
        }
        None => None,
    };
    words.retain(|w| w != "<");
    let exit = match comment.as_deref().and_then(|c| c.strip_prefix("exit ")) {
        Some(code) => code.trim().parse().unwrap(),
        None => 0,
    };
    Command {
        line,
        args: words,
        stdin,
        exit,
        output: String::new(),
    }
}

/// Splits a shell line into words: whitespace separates, single and double quotes group
/// (no escapes inside single quotes, `\"` and `\\` inside double ones), and an unquoted `#`
/// at the start of a word begins the trailing comment.
fn split_words(line: &str) -> Result<(Vec<String>, Option<String>), String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '#' if word.is_none() => return Ok((words, Some(chars.as_str().trim().to_owned()))),
            c if c.is_whitespace() => words.extend(word.take()),
            '\'' => word
                .get_or_insert_default()
                .push_str(&quoted(&mut chars, '\'')?),
            '"' => word
                .get_or_insert_default()
                .push_str(&quoted(&mut chars, '"')?),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Ok((words, None))
}

fn quoted(chars: &mut std::str::Chars<'_>, quote: char) -> Result<String, String> {
    let mut text = String::new();
    while let Some(c) = chars.next() {
        match c {
            c if c == quote => return Ok(text),
            '\\' if quote == '"' => text.extend(chars.next()),
            c => text.push(c),
        }
    }
    Err(format!("unclosed {quote}"))
}

// ---------------------------------------------------------------------------------------------
// Comparing JSON shapes

/// Whether `actual` has the shape of `documented` (see the module comment); the error names
/// the first difference by its JSON path.
fn same_shape(documented: &Value, actual: &Value, path: &str) -> Result<(), String> {
    match (documented, actual) {
        (Value::Null, _) | (_, Value::Null) => Ok(()),
        (Value::Object(doc), Value::Object(act)) => {
            let doc_keys: BTreeSet<_> = doc.keys().collect();
            let act_keys: BTreeSet<_> = act.keys().collect();
            if doc_keys != act_keys {
                return Err(format!(
                    "{path}: documented keys {doc_keys:?}, printed {act_keys:?}"
                ));
            }
            doc.iter()
                .try_for_each(|(key, value)| same_shape(value, &act[key], &format!("{path}/{key}")))
        }
        (Value::Array(doc), Value::Array(act)) if act.is_empty() && !doc.is_empty() => {
            Err(format!(
                "{path}: documented {} element(s), printed none (document `[]` where none is right)",
                doc.len()
            ))
        }
        (Value::Array(doc), Value::Array(act)) => {
            act.iter().enumerate().try_for_each(|(i, item)| {
                let path = format!("{path}/{i}");
                match doc.iter().find(|d| same_shape(d, item, &path).is_ok()) {
                    Some(_) => Ok(()),
                    None => doc.first().map_or(Ok(()), |d| same_shape(d, item, &path)),
                }
            })
        }
        (doc, act) if kind(doc) == kind(act) => Ok(()),
        (doc, act) => Err(format!("{path}: documented a {}, printed {act}", kind(doc))),
    }
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// The JSON documents of a `--json` output, in order.
fn json_values(text: &str) -> Result<Vec<Value>, serde_json::Error> {
    serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Running the examples

/// A mock authorization server whose device grant approves at once with `token`.
async fn mock_issuer(token: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (config_base, device_base, token) = (base.clone(), base.clone(), token.to_owned());
    let app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || async move {
                Json(json!({
                    "issuer": config_base,
                    "token_endpoint": format!("{config_base}/token"),
                    "device_authorization_endpoint": format!("{config_base}/device"),
                    "revocation_endpoint": format!("{config_base}/revoke"),
                }))
            }),
        )
        .route(
            "/device",
            post(move || async move {
                Json(json!({
                    "device_code": "docs-device-code",
                    "user_code": "DOCS-CODE",
                    "verification_uri": format!("{device_base}/activate"),
                    "expires_in": 600,
                    "interval": 1,
                }))
            }),
        )
        .route(
            "/token",
            post(move || async move {
                Json(json!({
                    "access_token": token,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "refresh_token": "docs-refresh-token",
                }))
            }),
        )
        .route("/revoke", post(|| async { "" }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

/// A server with AI insights, whose member has [`DESCRIBED`] with its insights in `folder`.
async fn insights_stack(folder: &str) -> Stack {
    let stack = Stack::with_insights().await;
    let client = stack.member_client();
    let folder = mkdir(&client, personal_root(&client).await, folder).await;
    let world = stack.world().unwrap();
    let parent = NodeId::from_uuid(folder.id);
    let (name, summary) = DESCRIBED;
    let file = upload_bytes(world, &world.ctx(MEMBER), parent, name, b"Dear Ann").await;
    stack.make_insights(file.node.id.as_uuid(), summary).await;
    stack
}

/// The state the examples share.
struct Run {
    stack: Stack,
    issuer: String,
    local: tempfile::TempDir,
    scratch: String,
    member: Cli,
    admin: Cli,
    /// The member of the `insights` blocks, and their server.
    insights: (Cli, Stack),
    captured: HashMap<&'static str, String>,
}

impl Run {
    async fn start() -> Self {
        let stack = Stack::start().await;
        // The admin exists before the member shares with them.
        stack.admin_client().get_me().await.unwrap();
        let client = stack.member_client();
        let root = personal_root(&client).await;
        let scratch = unique("cli-docs");
        let folder = mkdir(&client, root, &scratch).await;
        mkdir(&client, folder.id, "inbox").await;
        let local = tempfile::tempdir().unwrap();
        for (name, content) in LOCAL_FILES {
            let path = local.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let with_insights = insights_stack(&scratch).await;
        Self {
            insights: (with_insights.member(), with_insights),
            issuer: mock_issuer(stack.member_token()).await,
            member: stack.member(),
            admin: Cli::signed_in(stack.base(), stack.admin_token()),
            stack,
            local,
            scratch,
            captured: HashMap::new(),
        }
    }

    /// One document value replaced by the test's (see the module comment).
    fn substitute(&self, word: &str) -> String {
        if let Some(rest) = word.strip_prefix("drive:/") {
            return format!("drive:/{}/{rest}", self.scratch);
        }
        if let Some(rest) = word.strip_prefix("./") {
            return self.local.path().join(rest).to_string_lossy().into_owned();
        }
        if word == "<subject>" {
            return ADMIN.to_owned();
        }
        if let Some(value) = self.captured.get(word) {
            return value.clone();
        }
        assert!(
            !(word.starts_with('<') && word.ends_with('>')),
            "{word} has no value yet"
        );
        word.replace(DOC_SERVER, self.stack.base())
            .replace(DOC_ISSUER, &self.issuer)
    }

    fn args(&self, command: &Command) -> Vec<String> {
        let mut args: Vec<String> = command.args.iter().map(|a| self.substitute(a)).collect();
        if args.first().is_some_and(|a| a == "login") && !args.iter().any(|a| a == "--issuer") {
            args.extend(["--issuer".into(), self.issuer.clone()]);
            args.extend(["--client-id".into(), MOCK_CLIENT_ID.into()]);
        }
        args
    }

    async fn block(&mut self, block: &Block) {
        let fresh = Cli::new();
        for command in &block.commands {
            let cli = match block.identity {
                Identity::Member => &self.member,
                Identity::Admin => &self.admin,
                Identity::Fresh => &fresh,
                Identity::Insights => &self.insights.0,
            };
            let outcome = self.execute(cli, command).await;
            if let Some(outcome) = outcome {
                check(command, &outcome);
                self.capture(command, &outcome);
            }
        }
    }

    /// Runs one command; `None` when a `--follow` is still following.
    async fn execute(&self, cli: &Cli, command: &Command) -> Option<Outcome> {
        let args = self.args(command);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let stdin = command
            .stdin
            .as_deref()
            .map(|file| std::fs::read_to_string(self.substitute(file)).unwrap())
            .unwrap_or_default();
        let running = cli.run_with(&args, &stdin, false);
        if command.follows() {
            let outcome = tokio::time::timeout(FOLLOW_FOR, running).await.ok();
            assert!(
                outcome.is_none(),
                "docs/cli.md:{}: stopped following: {outcome:?}",
                command.line
            );
            return None;
        }
        Some(running.await)
    }

    fn capture(&mut self, command: &Command, outcome: &Outcome) {
        let name = command.name();
        let Some((_, placeholder, pointer)) = CAPTURES.iter().find(|(n, _, _)| *n == name) else {
            return;
        };
        if !command.json() || outcome.exit != Exit::Success {
            return;
        }
        let value = outcome
            .json()
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_owned);
        let value = value.unwrap_or_else(|| panic!("docs/cli.md:{}: no {pointer}", command.line));
        self.captured.insert(placeholder, value);
    }
}

/// The exit code and, for `--json`, the shape.
fn check(command: &Command, outcome: &Outcome) {
    let at = format!(
        "docs/cli.md:{} (`rustdrive {}`)",
        command.line,
        command.args.join(" ")
    );
    assert_eq!(
        outcome.exit.code(),
        command.exit,
        "{at}\nstdout: {}\nstderr: {}",
        outcome.out,
        outcome.err
    );
    if !command.json() || command.output.trim().is_empty() {
        return;
    }
    // A success prints its result on stdout; a failure its problem+json on stderr.
    let stream = if command.exit == 0 {
        &outcome.out
    } else {
        &outcome.err
    };
    let documented =
        json_values(&command.output).unwrap_or_else(|e| panic!("{at}: documented output: {e}"));
    let printed = json_values(stream).unwrap_or_else(|e| panic!("{at}: printed output: {e}"));
    assert_eq!(documented.len(), printed.len(), "{at}: {stream}");
    for (doc, act) in documented.iter().zip(&printed) {
        if let Err(difference) = same_shape(doc, act, "") {
            panic!("{at}: {difference}\nprinted: {stream}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_example_runs_as_documented() {
    let mut run = Run::start().await;
    for block in blocks(DOC) {
        run.block(&block).await;
    }
}

// ---------------------------------------------------------------------------------------------
// Coverage of the command tree and the exit-code table

/// Every leaf command as typed: `ls`, `share add`.
fn command_names() -> BTreeSet<String> {
    let tree = Argv::command();
    let mut names = BTreeSet::new();
    for command in tree.get_subcommands().filter(|c| c.get_name() != "help") {
        let children: Vec<_> = command
            .get_subcommands()
            .filter(|c| c.get_name() != "help")
            .collect();
        if children.is_empty() {
            names.insert(command.get_name().to_owned());
        }
        for child in children {
            names.insert(format!("{} {}", command.get_name(), child.get_name()));
        }
    }
    names
}

#[test]
fn every_command_has_an_example_and_a_json_shape() {
    let commands: Vec<Command> = blocks(DOC).into_iter().flat_map(|b| b.commands).collect();
    let shown: BTreeSet<String> = commands.iter().map(|c| c.name().to_owned()).collect();
    let with_shape: BTreeSet<String> = commands
        .iter()
        .filter(|c| c.json() && c.exit == 0 && !c.output.trim().is_empty())
        .map(|c| c.name().to_owned())
        .collect();
    let all = command_names();
    assert_eq!(shown, all, "commands without an example in docs/cli.md");
    assert_eq!(
        with_shape, all,
        "commands without a `--json` output in docs/cli.md"
    );
}

#[test]
fn the_exit_code_table_is_the_one_the_cli_uses() {
    let section = DOC
        .split("\n## Exit codes\n")
        .nth(1)
        .expect("an `## Exit codes` section");
    let section = section.split("\n## ").next().unwrap();
    // Rows are `| <code> | <title>[: <explanation>] |`.
    let documented: Vec<(u8, String)> = section
        .lines()
        .filter_map(|l| l.strip_prefix("| "))
        .filter_map(|l| {
            let (code, meaning) = l.split_once(" | ")?;
            let title = meaning.split([':', '|']).next()?.trim();
            Some((code.parse().ok()?, title.to_owned()))
        })
        .collect();
    let used: Vec<(u8, String)> = Exit::ALL
        .iter()
        .map(|e| (e.code(), e.title().to_owned()))
        .collect();
    assert_eq!(documented, used);
}

#[test]
fn a_failing_json_example_is_checked_against_its_problem() {
    let doc = r#"```console
$ rustdrive --json ls  # exit 3
{"type": "about:blank", "title": "Not signed in", "detail": "x", "exitCode": 3}
```
"#;
    let command = &blocks(doc)[0].commands[0];
    let outcome = |err: &str| Outcome {
        exit: Exit::Unauthenticated,
        out: String::new(),
        err: err.to_owned(),
    };
    let problem = r#"{"type":"about:blank","title":"Not signed in","detail":"y","exitCode":3}"#;
    check(command, &outcome(problem));
    let old = r#"{"error":{"message":"y","exitCode":3}}"#;
    let caught = std::panic::catch_unwind(|| check(command, &outcome(old)));
    assert!(caught.is_err(), "the old error envelope must not pass");
}

// ---------------------------------------------------------------------------------------------
// The reader itself

#[test]
fn words_split_like_a_shell_with_a_trailing_comment() {
    let (words, comment) =
        split_words(r#"rustdrive meta set drive:/a 'x.y' "{\"a\": 1}"  # exit 4"#).unwrap();
    assert_eq!(
        words,
        ["rustdrive", "meta", "set", "drive:/a", "x.y", r#"{"a": 1}"#]
    );
    assert_eq!(comment.as_deref(), Some("exit 4"));
    let (words, comment) = split_words("rustdrive ls 'a#b' c#d").unwrap();
    assert_eq!(words, ["rustdrive", "ls", "a#b", "c#d"]);
    assert_eq!(comment, None);
    assert!(split_words("rustdrive ls 'open").is_err());
}

#[test]
fn blocks_carry_their_identity_commands_and_outputs() {
    let doc = "text\n\n<!-- cli-docs: admin -->\n```console\n$ rustdrive audit verify --json\n{\"ok\": true}\n$ rustdrive ls < ./in  # exit 3\n```\n\n```console\n$ rustdrive whoami\n```\n";
    let blocks = blocks(doc);
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].identity, Identity::Admin);
    assert_eq!(blocks[1].identity, Identity::Member);
    let [verify, ls] = blocks[0].commands.as_slice() else {
        panic!("two commands")
    };
    assert_eq!(
        (verify.line, verify.output.as_str()),
        (5, "{\"ok\": true}\n")
    );
    assert_eq!(ls.args, ["ls"]);
    assert_eq!((ls.stdin.as_deref(), ls.exit), (Some("./in"), 3));
}

#[test]
fn shapes_compare_keys_and_kinds_not_values() {
    let doc = json!({"id": "a", "size": 1, "tags": [{"k": "v"}], "expires": null});
    assert!(
        same_shape(
            &doc,
            &json!({"id": "b", "size": 9, "tags": [{"k": "w"}], "expires": "x"}),
            ""
        )
        .is_ok()
    );
    let missing = same_shape(&doc, &json!({"id": "b", "size": 9, "tags": []}), "").unwrap_err();
    assert!(missing.contains("documented keys"), "{missing}");
    let kind = same_shape(
        &doc,
        &json!({"id": 1, "size": 9, "tags": [], "expires": null}),
        "",
    );
    assert_eq!(kind.unwrap_err(), "/id: documented a string, printed 1");
    let element = same_shape(
        &doc,
        &json!({"id": "b", "size": 9, "tags": [{"k": 1}], "expires": null}),
        "",
    );
    assert_eq!(
        element.unwrap_err(),
        "/tags/0/k: documented a string, printed 1"
    );
    // A documented element needs a printed one; `[]` documents a list that may be empty.
    let empty = json!({"id": "b", "size": 9, "tags": [], "expires": null});
    let empty = same_shape(&doc, &empty, "").unwrap_err();
    assert!(
        empty.starts_with("/tags: documented 1 element(s)"),
        "{empty}"
    );
    assert!(same_shape(&json!({"tags": []}), &json!({"tags": []}), "").is_ok());
    assert!(same_shape(&json!({"tags": []}), &json!({"tags": [{"k": "v"}]}), "").is_ok());
    // An array element may match any documented one (a folder has no `mimeType`).
    let listing = json!([{"name": "a", "mimeType": "text/plain"}, {"name": "b"}]);
    assert!(
        same_shape(
            &listing,
            &json!([{"name": "x"}, {"name": "y", "mimeType": "t"}]),
            ""
        )
        .is_ok()
    );
}

#[test]
fn local_files_are_relative() {
    assert!(
        LOCAL_FILES
            .iter()
            .all(|(name, _)| Path::new(name).is_relative())
    );
}
