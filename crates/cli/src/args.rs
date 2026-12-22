//! The client command tree (decision C11). The `rustdrive` binary flattens [`ClientCommand`]
//! into its own commands and [`ClientGlobals`] into its global options, so `rustdrive ls`
//! and `rustdrive serve` live side by side; client commands never load the server
//! configuration.
//!
//! This file is the contract of the phase-4b wave-2 command streams: argument names and
//! shapes are fixed here, the handlers live in `commands/*.rs`.

use std::path::PathBuf;
use std::time::Duration;

use clap::{ArgGroup, Args, Subcommand, ValueEnum};

use crate::paths::{Location, RemotePath};
use crate::pretty::ColorChoice;

/// Options every client command takes. They are global, so they go before or after the
/// command (`rustdrive --json ls` or `rustdrive ls --json`).
#[derive(Debug, Clone, Default, Args)]
#[command(next_help_heading = "Client options")]
pub struct ClientGlobals {
    /// The Rustdrive server (client commands); `login` remembers it.
    #[arg(long, global = true, env = "RUSTDRIVE_SERVER", value_name = "URL")]
    pub server: Option<String>,
    /// The organization to act in, when the token names several (`X-Rustdrive-Tenant`).
    #[arg(long, global = true, env = "RUSTDRIVE_ORG", value_name = "ORG")]
    pub org: Option<String>,
    /// Print results as JSON for scripts (client commands; server commands ignore these
    /// options, as client commands ignore `--config`).
    #[arg(long, global = true)]
    pub json: bool,
    /// Style the human output of client commands (tables, panels, colors): `auto` on a terminal
    /// unless `NO_COLOR` is set or `TERM=dumb`; `always`; or `never` (the plain text scripts
    /// read). Server and operator commands always print plain text.
    #[arg(
        long,
        global = true,
        value_enum,
        value_name = "WHEN",
        default_value_t = ColorChoice::Auto
    )]
    pub color: ColorChoice,
}

/// The client commands.
#[derive(Debug, Clone, Subcommand)]
pub enum ClientCommand {
    /// Sign in to a server with the device flow.
    Login(LoginArgs),
    /// Sign out: revoke the refresh token and forget the stored tokens.
    Logout,
    /// Show who you are signed in as: user, organization, roles and scopes.
    Whoami,
    /// List a folder, or show one file.
    Ls(LsArgs),
    /// Copy: upload (local → remote, resumable), download (remote → local), or copy on the
    /// server (remote → remote).
    Cp(CpArgs),
    /// Move or rename a file or folder.
    Mv(MvArgs),
    /// Move files or folders to the trash, or delete them permanently.
    Rm(RmArgs),
    /// Grant, list and remove permissions.
    #[command(subcommand)]
    Share(ShareCommand),
    /// Create, list and revoke share links.
    #[command(subcommand)]
    Link(LinkCommand),
    /// Create, list and close upload-only file requests.
    #[command(subcommand)]
    Request(RequestCommand),
    /// Read and write metadata namespaces.
    #[command(subcommand)]
    Meta(MetaCommand),
    /// Show what an AI wrote about a file: a summary, the text in a picture, suggested labels.
    /// Only `--request` sends the file to an AI provider.
    Insights(InsightsArgs),
    /// Print the change feed; `--follow` keeps polling.
    Changes(ChangesArgs),
    /// Make a remote folder match a local folder.
    Sync(SyncArgs),
    /// Audit-log commands.
    #[command(subcommand)]
    Audit(AuditCommand),
    /// Show your storage usage and the organization's: used and pending bytes, limits and
    /// levels.
    Usage,
}

impl ClientCommand {
    /// The command as typed, for messages: `ls`, `share add`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Login(_) => "login",
            Self::Logout => "logout",
            Self::Whoami => "whoami",
            Self::Ls(_) => "ls",
            Self::Cp(_) => "cp",
            Self::Mv(_) => "mv",
            Self::Rm(_) => "rm",
            Self::Share(c) => c.name(),
            Self::Link(c) => c.name(),
            Self::Request(c) => c.name(),
            Self::Meta(c) => c.name(),
            Self::Insights(_) => "insights",
            Self::Changes(_) => "changes",
            Self::Sync(_) => "sync",
            Self::Audit(AuditCommand::Verify(_)) => "audit verify",
            Self::Usage => "usage",
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct LoginArgs {
    /// The authorization server; by default the one `--server` names.
    #[arg(long, value_name = "URL")]
    pub issuer: Option<String>,
    /// The OAuth client to sign in as; by default the one `--server` names.
    #[arg(long, value_name = "ID")]
    pub client_id: Option<String>,
    /// Also ask for the `rustdrive:admin` scope, which tenant administration and the operator
    /// API need. The issuer may withhold it: `whoami` lists the scopes issued.
    #[arg(long)]
    pub admin: bool,
}

#[derive(Debug, Clone, Args)]
pub struct LsArgs {
    /// The folder or file; your personal drive's root by default.
    #[arg(value_name = "REMOTE", default_value = "drive:/")]
    pub path: RemotePath,
    /// Show size, modification time and ID.
    #[arg(short, long)]
    pub long: bool,
    /// List the trash instead of live files.
    #[arg(long)]
    pub trashed: bool,
}

#[derive(Debug, Clone, Args)]
pub struct CpArgs {
    /// A local path or `drive:/path`.
    #[arg(value_name = "SOURCE")]
    pub source: Location,
    /// A local path or `drive:/path`; at least one of the two is remote.
    #[arg(value_name = "DESTINATION")]
    pub destination: Location,
}

#[derive(Debug, Clone, Args)]
pub struct MvArgs {
    #[arg(value_name = "SOURCE")]
    pub source: RemotePath,
    /// The new path, in the same drive.
    #[arg(value_name = "DESTINATION")]
    pub destination: RemotePath,
}

#[derive(Debug, Clone, Args)]
pub struct RmArgs {
    #[arg(value_name = "REMOTE", required = true)]
    pub paths: Vec<RemotePath>,
    /// Delete permanently instead of moving to the trash; asks for confirmation.
    #[arg(long)]
    pub permanent: bool,
    /// Do not ask for confirmation (needed with `--permanent` when not on a terminal).
    #[arg(short, long)]
    pub yes: bool,
}

/// The role a permission grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GrantRole {
    Viewer,
    Commenter,
    Editor,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ShareCommand {
    /// Grant a user, a group or the whole organization a role.
    Add(ShareAddArgs),
    /// List a node's permissions, direct and inherited.
    List(PathArg),
    /// Remove a direct permission.
    Remove(ShareRemoveArgs),
}

impl ShareCommand {
    fn name(&self) -> &'static str {
        match self {
            Self::Add(_) => "share add",
            Self::List(_) => "share list",
            Self::Remove(_) => "share remove",
        }
    }
}

#[derive(Debug, Clone, Args)]
#[command(group(ArgGroup::new("subject").required(true).args(["user", "group", "org_wide"])))]
pub struct ShareAddArgs {
    #[arg(value_name = "REMOTE")]
    pub path: RemotePath,
    /// A user, by identity-provider subject.
    #[arg(long, value_name = "SUBJECT")]
    pub user: Option<String>,
    /// A group, by ID.
    #[arg(long, value_name = "GROUP_ID")]
    pub group: Option<String>,
    /// Everyone in the organization.
    #[arg(long = "everyone")]
    pub org_wide: bool,
    #[arg(long, value_enum)]
    pub role: GrantRole,
}

#[derive(Debug, Clone, Args)]
pub struct ShareRemoveArgs {
    #[arg(value_name = "REMOTE")]
    pub path: RemotePath,
    /// The permission's ID, as `share list` shows it.
    #[arg(value_name = "PERMISSION_ID")]
    pub permission_id: String,
}

/// A command argument naming one remote node.
#[derive(Debug, Clone, Args)]
pub struct PathArg {
    #[arg(value_name = "REMOTE")]
    pub path: RemotePath,
}

#[derive(Debug, Clone, Args)]
pub struct InsightsArgs {
    #[arg(value_name = "REMOTE")]
    pub path: RemotePath,
    /// Ask for the insights and wait for them. This SENDS THE FILE to the AI provider your
    /// organization consented to, unless the insights exist already. Without this option
    /// nothing is sent.
    #[arg(long)]
    pub request: bool,
}

/// The role a share link gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LinkRole {
    View,
    Comment,
    Edit,
}

#[derive(Debug, Clone, Subcommand)]
pub enum LinkCommand {
    /// Create a share link and print its URL and expiry.
    Create(LinkCreateArgs),
    /// List a node's share links.
    List(PathArg),
    /// Revoke a share link.
    Revoke(LinkRevokeArgs),
}

impl LinkCommand {
    fn name(&self) -> &'static str {
        match self {
            Self::Create(_) => "link create",
            Self::List(_) => "link list",
            Self::Revoke(_) => "link revoke",
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct LinkCreateArgs {
    #[arg(value_name = "REMOTE")]
    pub path: RemotePath,
    #[arg(long, value_enum, default_value = "view")]
    pub role: LinkRole,
    /// Lifetime, such as `7d`, `12h` or `30m`; the server's maximum by default.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub expires: Option<Duration>,
    /// Read the link's password from stdin (never from the command line).
    #[arg(long)]
    pub password_stdin: bool,
    /// Most downloads allowed through the link.
    #[arg(long, value_name = "N")]
    pub max_downloads: Option<u32>,
}

#[derive(Debug, Clone, Args)]
pub struct LinkRevokeArgs {
    #[arg(value_name = "REMOTE")]
    pub path: RemotePath,
    /// The link's ID, as `link list` shows it.
    #[arg(value_name = "LINK_ID")]
    pub link_id: String,
}

#[derive(Debug, Clone, Subcommand)]
pub enum RequestCommand {
    /// Create a file request on a folder and print its URL.
    Create(RequestCreateArgs),
    /// List a folder's file requests.
    List(PathArg),
    /// Close a file request: no more uploads.
    Close(RequestCloseArgs),
}

impl RequestCommand {
    fn name(&self) -> &'static str {
        match self {
            Self::Create(_) => "request create",
            Self::List(_) => "request list",
            Self::Close(_) => "request close",
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct RequestCreateArgs {
    /// The folder uploads go to.
    #[arg(value_name = "REMOTE")]
    pub folder: RemotePath,
    #[arg(long)]
    pub title: String,
    /// What uploaders are asked for.
    #[arg(long)]
    pub instructions: Option<String>,
    /// Lifetime, such as `7d`.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub expires: Option<Duration>,
    /// Most files accepted.
    #[arg(long, value_name = "N")]
    pub max_files: Option<u32>,
}

#[derive(Debug, Clone, Args)]
pub struct RequestCloseArgs {
    #[arg(value_name = "REMOTE")]
    pub folder: RemotePath,
    /// The request's ID, as `request list` shows it.
    #[arg(value_name = "REQUEST_ID")]
    pub request_id: String,
}

#[derive(Debug, Clone, Subcommand)]
pub enum MetaCommand {
    /// Print a namespace's JSON document.
    Get(MetaArgs),
    /// Replace a namespace's document.
    Set(MetaWriteArgs),
    /// Merge a JSON Merge Patch (RFC 7396) into a namespace's document.
    Patch(MetaWriteArgs),
    /// Delete a namespace.
    Rm(MetaArgs),
}

impl MetaCommand {
    fn name(&self) -> &'static str {
        match self {
            Self::Get(_) => "meta get",
            Self::Set(_) => "meta set",
            Self::Patch(_) => "meta patch",
            Self::Rm(_) => "meta rm",
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct MetaArgs {
    #[arg(value_name = "REMOTE")]
    pub path: RemotePath,
    /// The namespace, such as `legal.contract`.
    #[arg(value_name = "NAMESPACE")]
    pub namespace: String,
}

#[derive(Debug, Clone, Args)]
pub struct MetaWriteArgs {
    #[command(flatten)]
    pub target: MetaArgs,
    /// The JSON document; read from `--file` or stdin when absent (or `-`).
    #[arg(value_name = "JSON", conflicts_with = "file")]
    pub value: Option<String>,
    /// Read the JSON document from this file.
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct ChangesArgs {
    /// Only this drive's changes (`drive` for your personal drive, or a shared drive's name).
    #[arg(long, value_name = "DRIVE")]
    pub drive: Option<String>,
    /// Start after this cursor instead of the saved one (`--json` output carries the next
    /// cursor, so a script can pass it back).
    #[arg(long, value_name = "CURSOR")]
    pub cursor: Option<String>,
    /// Keep polling and print changes as they arrive; the cursor is saved, so a restart
    /// continues where it stopped.
    #[arg(short, long)]
    pub follow: bool,
    /// When the saved cursor has expired, start again from the feed's end instead of failing.
    #[arg(long)]
    pub resync: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SyncArgs {
    /// The local folder.
    #[arg(value_name = "LOCAL")]
    pub local: PathBuf,
    /// The remote folder to make match it.
    #[arg(value_name = "REMOTE")]
    pub remote: RemotePath,
    /// Print the plan without changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Also move remote files missing locally to the trash.
    #[arg(long)]
    pub delete: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum AuditCommand {
    /// Ask the server to verify the organization's audit chain (needs `drive.admin.audit`).
    Verify(AuditVerifyArgs),
}

#[derive(Debug, Clone, Args)]
pub struct AuditVerifyArgs {
    /// Verify from this sequence number on.
    #[arg(long, value_name = "SEQ")]
    pub from: Option<u64>,
}

/// A lifetime such as `7d`, `12h`, `30m` or `45s`.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    const UNITS: [(char, u64); 4] = [('d', 86_400), ('h', 3_600), ('m', 60), ('s', 1)];
    let invalid = || format!("`{s}` is not a duration; use a number and d, h, m or s, like 7d");
    let unit = s.chars().last().ok_or_else(invalid)?;
    let (_, seconds) = UNITS.iter().find(|(u, _)| *u == unit).ok_or_else(invalid)?;
    let count: u64 = s[..s.len() - 1].parse().map_err(|_| invalid())?;
    let total = count
        .checked_mul(*seconds)
        .filter(|t| *t > 0)
        .ok_or_else(invalid)?;
    Ok(Duration::from_secs(total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser};

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        globals: ClientGlobals,
        #[command(subcommand)]
        command: ClientCommand,
    }

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("rustdrive").chain(args.iter().copied()))
    }

    #[test]
    fn the_tree_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn globals_go_before_or_after_the_command() {
        let cli = parse(&["ls", "--json", "--server", "https://d"]).unwrap();
        assert!(cli.globals.json);
        assert_eq!(cli.globals.server.as_deref(), Some("https://d"));
        let cli = parse(&["--json", "whoami"]).unwrap();
        assert!(cli.globals.json);
        assert_eq!(cli.command.name(), "whoami");
    }

    #[test]
    fn ls_defaults_to_the_personal_root() {
        let cli = parse(&["ls"]).unwrap();
        let ClientCommand::Ls(args) = cli.command else {
            panic!("not ls")
        };
        assert_eq!(args.path, RemotePath::personal_root());
    }

    #[test]
    fn changes_takes_an_explicit_cursor() {
        let cli = parse(&["changes", "--cursor", "c-42"]).unwrap();
        let ClientCommand::Changes(args) = cli.command else {
            panic!("not changes")
        };
        assert_eq!(args.cursor.as_deref(), Some("c-42"));
        let ClientCommand::Changes(args) = parse(&["changes"]).unwrap().command else {
            panic!("not changes")
        };
        assert_eq!(args.cursor, None);
    }

    #[test]
    fn remote_arguments_are_checked_at_parse_time() {
        let err = parse(&["mv", "a.txt", "drive:/b.txt"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("drive:/folder/file"), "{err}");
    }

    #[test]
    fn share_add_needs_exactly_one_subject() {
        assert!(
            parse(&[
                "share", "add", "drive:/a", "--user", "u", "--role", "viewer"
            ])
            .is_ok()
        );
        let none = parse(&["share", "add", "drive:/a", "--role", "viewer"]).unwrap_err();
        assert_eq!(none.exit_code(), 2);
        let two = [
            "share",
            "add",
            "drive:/a",
            "--user",
            "u",
            "--everyone",
            "--role",
            "editor",
        ];
        assert!(parse(&two).is_err());
    }

    #[test]
    fn link_create_takes_a_lifetime() {
        let cli = parse(&[
            "link",
            "create",
            "drive:/r.pdf",
            "--role",
            "view",
            "--expires",
            "7d",
        ])
        .unwrap();
        let ClientCommand::Link(LinkCommand::Create(args)) = cli.command else {
            panic!("not link create")
        };
        assert_eq!(args.expires, Some(Duration::from_hours(7 * 24)));
    }

    #[test]
    fn meta_set_takes_the_document_from_an_argument_or_a_file_not_both() {
        assert!(parse(&["meta", "set", "drive:/c.pdf", "legal.contract", "{}"]).is_ok());
        assert!(
            parse(&[
                "meta",
                "set",
                "drive:/c.pdf",
                "legal.contract",
                "--file",
                "d.json"
            ])
            .is_ok()
        );
        let both = [
            "meta",
            "set",
            "drive:/c.pdf",
            "legal.contract",
            "{}",
            "--file",
            "d",
        ];
        assert!(parse(&both).is_err());
    }

    #[test]
    fn every_command_has_a_name() {
        let cases: [&[&str]; 8] = [
            &["cp", "./a", "drive:/a"],
            &["rm", "drive:/a", "--permanent", "--yes"],
            &["request", "close", "drive:/in", "r1"],
            &["meta", "rm", "drive:/a", "x.y"],
            &["changes", "--follow"],
            &["sync", "./docs", "drive:/docs", "--dry-run"],
            &["audit", "verify", "--from", "10"],
            &["login", "--issuer", "https://id"],
        ];
        let names: Vec<_> = cases
            .iter()
            .map(|args| parse(args).unwrap().command.name())
            .collect();
        assert_eq!(
            names,
            [
                "cp",
                "rm",
                "request close",
                "meta rm",
                "changes",
                "sync",
                "audit verify",
                "login"
            ]
        );
    }

    #[test]
    fn login_asks_for_the_admin_scope_only_with_admin() {
        let admin = |args: &[&str]| match parse(args).unwrap().command {
            ClientCommand::Login(login) => login.admin,
            other => panic!("not a login: {other:?}"),
        };
        assert!(!admin(&["login"]));
        assert!(admin(&["login", "--admin"]));
    }

    #[test]
    fn durations_need_a_positive_number_and_a_unit() {
        assert_eq!(parse_duration("12h"), Ok(Duration::from_hours(12)));
        assert_eq!(parse_duration("30m"), Ok(Duration::from_mins(30)));
        for bad in [
            "",
            "7",
            "d",
            "0d",
            "-1d",
            "7w",
            "1.5d",
            "99999999999999999999d",
        ] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }
}
