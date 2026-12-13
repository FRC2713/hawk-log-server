use clap::{Parser, Subcommand};
use hawk_scope::core::{Control, Error, Library, Result, query::Limits};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::PathBuf,
    time::Duration,
};
#[derive(Parser)]
#[command(version, about = "Offline robot telemetry catalog")]
#[cfg_attr(not(feature = "desktop"), command(subcommand_required = true))]
#[cfg_attr(
    feature = "desktop",
    command(after_help = "Run without a command to open the desktop application.")
)]
struct Args {
    /// Directory containing the persistent telemetry library.
    #[arg(long, env = "HAWK_SCOPE_LIBRARY", default_values_os = default_library().map(PathBuf::into_os_string), global = true)]
    library: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true)]
    timeout_seconds: Option<u64>,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum NamesCommand {
    Discover {
        #[arg(long)]
        robot: Option<String>,
    },
    /// Find a robot's columns from everyday words; synonyms such as flywheel and
    /// shooter match each other.
    Find {
        #[arg(long)]
        robot: String,
        text: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Edit {
        #[arg(value_parser=["robot","field"])]
        kind: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        expected_revision: i64,
        #[arg(long)]
        name: String,
    },
}
#[derive(Subcommand)]
enum TokenCommand {
    /// Create a token for one person or machine. It is shown only once.
    Create {
        #[arg(long)]
        name: String,
    },
    List,
    Revoke {
        #[arg(long)]
        id: String,
    },
}
#[derive(clap::Args)]
struct RemoteArgs {
    /// Address of the shared library, such as https://scope.example.org.
    #[arg(long)]
    remote: String,
}
#[derive(Subcommand)]
enum SyncCommand {
    /// Make --library into a copy of the shared library. An existing library's logs
    /// and edits are sent, which needs an empty shared library, unless
    /// --delete-local deletes them first. Uses HAWK_SCOPE_TOKEN, or the token saved
    /// by sign-in.
    Join {
        #[command(flatten)]
        remote: RemoteArgs,
        /// Delete this library's logs, edits and query history, then copy the shared library.
        #[arg(long)]
        delete_local: bool,
    },
    /// Send this copy's edits and imports to the shared library.
    Push,
    /// Bring this copy up to date with the shared library.
    Pull,
    /// Push, then pull.
    Now,
    /// Show edits waiting to be pushed and the last pull.
    Status,
    /// List edits the shared library didn't apply: conflicts and refused edits.
    Problems,
    /// Stop listing a reviewed conflict or refused edit.
    Dismiss {
        #[arg(long)]
        id: String,
    },
}
#[derive(Subcommand)]
enum Command {
    /// Share this library over HTTP for copies and agents.
    #[cfg(feature = "server")]
    Serve {
        #[arg(long, env = "HAWK_SCOPE_LISTEN", default_value = "127.0.0.1:8750")]
        listen: std::net::SocketAddr,
        /// Folder for uploads and downloads in progress. Defaults beside the library.
        #[arg(long, env = "HAWK_SCOPE_WORK_DIR")]
        work_dir: Option<PathBuf>,
        #[arg(long, env = "HAWK_SCOPE_QUERY_SLOTS", default_value_t = 2)]
        query_slots: usize,
        /// Address people and MCP clients use, such as https://scope.example.org.
        #[arg(long, env = "HAWK_SCOPE_PUBLIC_URL")]
        public_url: Option<String>,
        /// The Hawk suite gateway's issuer, such as https://apps.example.org/.
        /// With the team and public key, turns on the token page and OAuth sign-in
        /// for MCP clients.
        #[arg(long, env = "HAWK_SCOPE_SUITE_ISSUER", requires_all = ["public_url", "suite_team", "suite_public_key"])]
        suite_issuer: Option<String>,
        /// Slack workspace ID people must belong to, such as T01234567.
        #[arg(long, env = "HAWK_SCOPE_SUITE_TEAM", requires = "suite_issuer")]
        suite_team: Option<String>,
        /// File holding the suite gateway's RSA public key (PEM).
        #[arg(long, env = "HAWK_SCOPE_SUITE_PUBLIC_KEY", requires = "suite_issuer")]
        suite_public_key: Option<PathBuf>,
    },
    /// Save your token for a shared library in this computer's keychain.
    /// Reads the token from standard input so it stays out of shell history.
    SignIn {
        #[command(flatten)]
        remote: RemoteArgs,
    },
    /// Remove the token saved for a shared library.
    SignOut {
        #[command(flatten)]
        remote: RemoteArgs,
    },
    /// Manage tokens for the shared library.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Keep a copy of a shared library up to date.
    Sync {
        #[command(subcommand)]
        command: SyncCommand,
    },
    /// Rebuild owned durable query views from authoritative metadata.
    Repair,
    /// Discover or edit durable readable query names.
    Names {
        #[command(subcommand)]
        command: NamesCommand,
    },
    /// Search, inspect and explicitly reuse query history.
    History {
        #[command(subcommand)]
        command: HistoryCommand,
    },
    Runtime,
    /// Save and recall sourced knowledge in an explicitly selected library.
    Knowledge {
        #[command(subcommand)]
        command: KnowledgeCommand,
    },
    /// Write an offline report from an explicit candidate request JSON file.
    AlignmentPreview {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Apply the exact reviewed report, identified by its explicit digest.
    AlignmentApply {
        #[arg(long)]
        artifact: PathBuf,
        #[arg(long)]
        digest: String,
    },
    /// Establish alignment again, or select a reference source in this session.
    Alignment {
        #[arg(long)]
        session: String,
        #[arg(long)]
        reference: Option<String>,
        /// Snapshot ID returned by catalog discovery.
        #[arg(long)]
        expected_revision: i64,
    },
    /// Reclaim abandoned staging and obsolete engine-tracked derived files.
    Maintenance,
    /// Create a consistent logical archive in a new directory.
    Backup {
        #[arg(long)]
        destination: PathBuf,
    },
    /// Restore an archive into a new --library directory.
    Restore {
        #[arg(long)]
        backup: PathBuf,
    },
    /// Regenerate derived telemetry from a verified managed original.
    Regenerate {
        #[arg(long)]
        source: String,
    },
    /// Measure all managed files without following links.
    Storage,
    /// Find sessions by robot, event, match, practice name or tag.
    Search {
        text: String,
        #[arg(long)]
        robot: Option<String>,
    },
    /// Replace a practice name and its tags; competition metadata is protected.
    Practice {
        #[arg(long)]
        robot: String,
        #[arg(long)]
        session: String,
        #[arg(long)]
        name: String,
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    Robot {
        #[command(subcommand)]
        command: RobotCommand,
    },
    Catalog {
        #[arg(value_parser=["robots","sessions","recordings","sources","fields","signals","signal_names","alignments","source_provenance"])]
        kind: String,
        #[arg(long)]
        robot: Option<String>,
    },
    Schema {
        #[arg(long)]
        robot: String,
    },
    Import {
        #[arg(long)]
        robot: String,
        #[arg(long)]
        allow_additional_robot: bool,
        /// Explicit native run directory (all descendant .hoot files).
        #[arg(long, conflicts_with = "paths")]
        run_directory: Option<PathBuf>,
        #[arg(long, conflicts_with = "session")]
        new_session: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(required_unless_present = "run_directory", num_args = 1..)]
        paths: Vec<PathBuf>,
    },
    /// Inspect a heterogeneous JSON batch without publishing any sources.
    ImportReview {
        #[arg(long)]
        manifest: PathBuf,
    },
    /// Execute resolved groups in a heterogeneous JSON batch.
    ImportExecute {
        #[arg(long)]
        manifest: PathBuf,
    },
    Query {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        robot: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long, conflicts_with = "file")]
        sql: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long, default_value_t = 10000)]
        max_rows: usize,
        #[arg(long, default_value_t = 16777216)]
        max_bytes: usize,
    },
}
#[derive(Subcommand)]
enum HistoryCommand {
    Search {
        #[arg(long, default_value = "")]
        text: String,
        #[arg(long)]
        outcome: Option<String>,
        /// Filter requested robot context, not proven contribution.
        #[arg(long)]
        robot: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        before: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Get {
        #[arg(long)]
        id: String,
    },
    ExportSql {
        #[arg(long)]
        id: String,
        #[arg(long)]
        output: PathBuf,
    },
    Rerun {
        #[arg(long)]
        id: String,
    },
    Retry {
        #[arg(long)]
        operation_id: String,
    },
    Recover,
}
#[derive(Subcommand)]
enum KnowledgeCommand {
    Create {
        #[arg(long)]
        request: PathBuf,
    },
    Update {
        #[arg(long)]
        request: PathBuf,
    },
    Get {
        #[arg(long)]
        id: String,
    },
    Operation {
        #[arg(long)]
        operation_id: String,
    },
    Search {
        #[arg(long, default_value = "")]
        text: String,
        #[arg(long)]
        robot: Option<String>,
        #[arg(long)]
        season: Option<i32>,
        #[arg(long)]
        all: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}
#[derive(Subcommand)]
enum RobotCommand {
    /// Manage names for equivalent source fields on one robot.
    Signal {
        #[arg(long)]
        robot: String,
        #[command(subcommand)]
        command: SignalCommand,
    },
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        season: i32,
        #[arg(long)]
        team: Option<i32>,
    },
}

#[derive(clap::Args)]
struct SignalFields {
    #[arg(long)]
    name: String,
    #[arg(long = "alias")]
    aliases: Vec<String>,
    #[arg(long = "field", required = true)]
    field_ids: Vec<String>,
}
impl From<SignalFields> for hawk_scope::core::mappings::SignalInput {
    fn from(f: SignalFields) -> Self {
        Self {
            name: f.name,
            aliases: f.aliases,
            field_ids: f.field_ids,
        }
    }
}
#[derive(Subcommand)]
enum SignalCommand {
    List,
    Create {
        #[command(flatten)]
        fields: SignalFields,
    },
    Edit {
        #[arg(long)]
        signal: String,
        #[arg(long)]
        expected_revision: i64,
        #[command(flatten)]
        fields: SignalFields,
    },
    Remove {
        #[arg(long)]
        signal: String,
        #[arg(long)]
        expected_revision: i64,
        /// Repeat the signal ID to confirm removal of all its names and associations.
        #[arg(long)]
        confirm: Option<String>,
    },
}

fn default_library() -> Option<PathBuf> {
    let application = if cfg!(any(target_os = "windows", target_os = "macos")) {
        "HawkScope"
    } else {
        "hawkscope"
    };
    dirs::data_local_dir().map(|directory| directory.join(application).join("library"))
}

/// Read a token from standard input, check it with the server, then save it.
fn sign_in(remote: &str) -> Result<Value> {
    let remote = hawk_scope::remote::address(remote)?;
    let mut token = String::new();
    std::io::stdin().read_line(&mut token)?;
    let token = token.trim();
    if token.is_empty() {
        return Err(Error::new(
            "invalid_arguments",
            "Paste your token from the server's /tokens page, then press Enter",
        ));
    }
    let status = hawk_scope::remote::Remote::new(&remote, token)?.status()?;
    hawk_scope::remote::save_token(&remote, token)?;
    Ok(json!({"status": "signed_in", "remote": remote, "library_id": status.library_id}))
}

fn value<T: serde::Serialize>(v: T) -> Result<Value> {
    serde_json::to_value(v).map_err(|e| Error::new("serialization", e))
}
fn read_sql(file: Option<PathBuf>, control: &Control) -> Result<String> {
    read_text(file, control, "SQL", "invalid_sql")
}
fn read_text(
    file: Option<PathBuf>,
    control: &Control,
    name: &'static str,
    error_code: &'static str,
) -> Result<String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    // File/pipe reads can block in the OS. The command waits cancellably; the
    // process exit closes the one input worker if its producer never sends EOF.
    std::thread::spawn(move || {
        let result = (|| -> Result<String> {
            let input: Box<dyn Read> = match file {
                Some(path) => Box::new(std::fs::File::open(path)?),
                None => Box::new(std::io::stdin()),
            };
            let mut bytes = Vec::new();
            input
                .take((hawk_scope::core::query::MAX_SQL_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > hawk_scope::core::query::MAX_SQL_BYTES {
                return Err(Error::new(
                    error_code,
                    format!("{name} exceeds the 1 MiB input limit"),
                ));
            }
            String::from_utf8(bytes).map_err(|e| Error::new(error_code, e))
        })();
        let _ = sender.send(result);
    });
    loop {
        control.check()?;
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Ok(result) => return control.check().and(result),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Error::new(
                    "io",
                    format!("{name} input worker stopped unexpectedly"),
                ));
            }
        }
    }
}
fn read_manifest(
    path: PathBuf,
    control: &Control,
) -> Result<hawk_scope::core::import::review::ImportBatchRequest> {
    let text = read_text(Some(path), control, "Import manifest", "invalid_arguments")?;
    let request: hawk_scope::core::import::review::ImportBatchRequest =
        serde_json::from_str(&text).map_err(|e| Error::new("invalid_arguments", e))?;
    if request.groups.is_empty()
        || request
            .groups
            .iter()
            .any(|group| group.inputs.is_empty() && group.run_directory.is_none())
    {
        return Err(Error::new(
            "invalid_arguments",
            "Every batch must contain nonempty input groups",
        ));
    }
    Ok(request)
}
fn batch_value(batch: hawk_scope::core::import::ImportBatchOutcome) -> Result<Value> {
    if batch.complete {
        return value(batch);
    }
    let cancelled = batch.files.iter().any(|file| match &file.outcome {
        hawk_scope::core::import::ImportFileOutcome::Failed { error }
        | hawk_scope::core::import::ImportFileOutcome::NotAttempted { error } => {
            error.code == "cancelled"
        }
        _ => false,
    });
    let mut error = Error::new(
        if cancelled {
            "cancelled"
        } else {
            "batch_incomplete"
        },
        "Some files were not imported; inspect per-file results before retrying",
    );
    error.details = Some(value(batch)?);
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_default_and_override_are_reported_by_parser() {
        let default = default_library().expect("test user has an application data directory");
        assert!(default.is_absolute());
        assert_eq!(
            Args::try_parse_from(["hawk-scope", "runtime"])
                .unwrap()
                .library,
            Some(default.clone())
        );
        assert_eq!(
            Args::try_parse_from(["hawk-scope", "--library", "custom", "runtime"])
                .unwrap()
                .library,
            Some(PathBuf::from("custom"))
        );
        let help = Args::try_parse_from(["hawk-scope", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains(default.to_string_lossy().as_ref()));
    }

    #[test]
    fn no_command_selects_desktop_only_when_available() {
        for argv in [
            vec!["hawk-scope"],
            vec!["hawk-scope", "--library", "custom"],
        ] {
            let result = Args::try_parse_from(argv);
            #[cfg(feature = "desktop")]
            assert!(result.unwrap().command.is_none());
            #[cfg(not(feature = "desktop"))]
            assert_eq!(
                result.err().unwrap().kind(),
                clap::error::ErrorKind::MissingSubcommand
            );
        }
    }

    #[test]
    fn help_is_available_and_desktop_command_is_removed() {
        for flag in ["--help", "-h"] {
            let error = Args::try_parse_from(["hawk-scope", flag]).err().unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
            assert!(error.to_string().contains("--help"));
        }
        assert_eq!(
            Args::try_parse_from(["hawk-scope", "desktop"])
                .err()
                .unwrap()
                .kind(),
            clap::error::ErrorKind::InvalidSubcommand
        );
        assert!(matches!(
            Args::try_parse_from(["hawk-scope", "runtime"])
                .unwrap()
                .command,
            Some(Command::Runtime)
        ));
    }
}

pub fn run() -> i32 {
    let args = match Args::try_parse() {
        Ok(a) => a,
        Err(e) => {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                let _ = e.print();
                return 0;
            }
            let envelope = json!({"api_version":1,"ok":false,"error":{"code":"invalid_arguments","message":e.to_string()}});
            println!("{envelope}");
            return 2;
        }
    };
    let (envelope, code) = dispatch(args, None, |library, request, control| {
        library.submit_query(request, control)
    });
    let mut stdout = std::io::stdout().lock();
    if writeln!(stdout, "{envelope}").is_err() {
        return 1;
    }
    code
}

fn dispatch(
    args: Args,
    injected_control: Option<Control>,
    query: impl FnOnce(
        &Library,
        hawk_scope::core::history::Submission,
        &Control,
    ) -> Result<hawk_scope::core::query::QueryResult>,
) -> (Value, i32) {
    hawk_scope::diagnostics::init(if args.command.is_some() {
        "cli"
    } else {
        "desktop"
    });
    let timeout = args.timeout_seconds.unwrap_or(
        if matches!(
            &args.command,
            Some(
                Command::Maintenance
                    | Command::Backup { .. }
                    | Command::Restore { .. }
                    | Command::Regenerate { .. }
                    | Command::Import { .. }
                    | Command::ImportReview { .. }
                    | Command::ImportExecute { .. }
                    | Command::Sync { .. }
            )
        ) {
            1800
        } else {
            120
        },
    );
    let mut history_save = None;
    let result = (|| -> Result<Value> {
        let library_path = args.library.ok_or_else(|| {
            Error::new(
                "invalid_arguments",
                "Cannot determine the user application data directory; specify --library PATH",
            )
        })?;
        let Some(command) = args.command else {
            #[cfg(feature = "desktop")]
            {
                hawk_scope::desktop::run(Library::open(library_path)?)?;
                return Ok(json!({"status":"closed"}));
            }
            #[cfg(not(feature = "desktop"))]
            unreachable!("headless builds require a command");
        };
        let control = if let Some(control) = injected_control {
            control
        } else {
            let control = Control::try_new(Duration::from_secs(timeout))?;
            let cancel = control.clone();
            let _ = ctrlc::set_handler(move || cancel.cancel());
            control
        };
        if let Command::Restore { backup } = &command {
            return value(Library::restore(backup, &library_path, &control)?);
        }
        if matches!(
            command,
            Command::AlignmentPreview { .. } | Command::AlignmentApply { .. }
        ) && !library_path.join("catalog.sqlite").is_file()
        {
            return Err(Error::new(
                "missing_library",
                "Choose an existing telemetry library",
            ));
        }
        if matches!(command, Command::Knowledge { .. } | Command::History { .. }) {
            let explicit = std::env::args_os()
                .any(|a| a == "--library" || a.to_string_lossy().starts_with("--library="));
            if !explicit {
                return Err(Error::new(
                    "invalid_arguments",
                    "Knowledge and history require explicit --library PATH",
                ));
            }
            if !library_path.join("catalog.sqlite").is_file()
                && !(matches!(
                    &command,
                    Command::History {
                        command: HistoryCommand::Retry { .. }
                    }
                ) && library_path.join("history-recovery").is_dir())
            {
                return Err(Error::new(
                    "missing_library",
                    "Choose an existing telemetry library",
                ));
            }
        }
        #[cfg(feature = "server")]
        if let Command::Serve {
            listen,
            work_dir,
            query_slots,
            public_url,
            suite_issuer,
            suite_team,
            suite_public_key,
        } = command
        {
            let suite = match (suite_issuer, suite_team, suite_public_key) {
                (Some(issuer), Some(team_id), Some(key)) => {
                    let public_key_pem = std::fs::read_to_string(&key).map_err(|error| {
                        Error::new(
                            "invalid_arguments",
                            format!(
                                "Couldn't read the suite public key at {}: {error}",
                                key.display()
                            ),
                        )
                    })?;
                    Some(hawk_scope::server::SuiteSignIn {
                        issuer,
                        team_id,
                        public_key_pem,
                    })
                }
                _ => None,
            };
            let work = work_dir.unwrap_or_else(|| {
                let mut name = library_path.file_name().unwrap_or_default().to_os_string();
                name.push("-server");
                library_path.with_file_name(name)
            });
            hawk_scope::server::serve(
                hawk_scope::server::ServerOptions {
                    library: library_path,
                    listen,
                    work,
                    query_slots,
                    public_url,
                    suite,
                },
                &control.cancelled,
            )?;
            return Ok(json!({"status":"stopped"}));
        }
        match &command {
            Command::SignIn { remote } => return sign_in(&remote.remote),
            Command::SignOut { remote } => {
                let removed = hawk_scope::remote::forget_token(&remote.remote)?;
                return Ok(json!({"status": if removed { "signed_out" } else { "not_signed_in" }}));
            }
            _ => {}
        }
        let library = Library::open(library_path)?;
        match command {
            Command::SignIn { .. } | Command::SignOut { .. } => unreachable!("handled above"),
            #[cfg(feature = "server")]
            Command::Serve { .. } => unreachable!("handled above"),
            Command::Token { command } => match command {
                TokenCommand::Create { name } => value(library.create_token(&name, None)?),
                TokenCommand::List => value(library.tokens(None)?),
                TokenCommand::Revoke { id } => {
                    library.revoke_token(&id, None)?;
                    Ok(json!({"status":"revoked"}))
                }
            },
            Command::Sync { command } => {
                use hawk_scope::remote::Remote;
                let copy = || Remote::for_copy(&library, &control);
                match command {
                    SyncCommand::Join {
                        remote,
                        delete_local,
                    } => {
                        let remote = Remote::signed_in(&remote.remote)?;
                        if library.root.join("catalog.sqlite").exists() {
                            value(remote.link(&library, !delete_local, &control)?)
                        } else {
                            value(remote.create_copy(&library, &control)?)
                        }
                    }
                    SyncCommand::Push => value(copy()?.push(&library, &control)?),
                    SyncCommand::Pull => value(copy()?.pull(&library, &control)?),
                    SyncCommand::Now => value(copy()?.sync(&library, &control)?),
                    SyncCommand::Status => value(library.sync_status(&control)?),
                    SyncCommand::Problems => value(library.sync_problems(&control)?),
                    SyncCommand::Dismiss { id } => {
                        library.dismiss_problem(&id, &control)?;
                        Ok(json!({"status": "dismissed"}))
                    }
                }
            }
            Command::Repair => value(library.repair_publication(&control)?),
            Command::Names { command } => match command {
                NamesCommand::Discover { robot } => {
                    value(library.readable_names(robot.as_deref(), &control)?)
                }
                NamesCommand::Find { robot, text, limit } => {
                    value(library.find_fields(&robot, &text, limit, &control)?)
                }
                NamesCommand::Edit {
                    kind,
                    id,
                    expected_revision,
                    name,
                } => {
                    library.set_query_name(&kind, &id, expected_revision, &name, &control)?;
                    Ok(json!({"status":"updated"}))
                }
            },
            Command::Knowledge { command } => {
                use hawk_scope::core::knowledge::SaveRequest;
                let update = matches!(&command, KnowledgeCommand::Update { .. });
                match command {
                    KnowledgeCommand::Create { request } | KnowledgeCommand::Update { request } => {
                        let input = read_text(
                            Some(request),
                            &control,
                            "knowledge request",
                            "invalid_arguments",
                        )?;
                        let request: SaveRequest = serde_json::from_str(&input)
                            .map_err(|e| Error::new("invalid_arguments", e))?;
                        if request.id.is_some() != update
                            || request.expected_revision.is_some() != update
                        {
                            return Err(Error::new(
                                "invalid_arguments",
                                "Create requires no record ID/revision; update requires both",
                            ));
                        }
                        value(library.knowledge_save(&request, &control)?)
                    }
                    KnowledgeCommand::Get { id } => value(library.knowledge_get(&id, &control)?),
                    KnowledgeCommand::Operation { operation_id } => {
                        value(library.knowledge_operation(&operation_id, &control)?)
                    }
                    KnowledgeCommand::Search {
                        text,
                        robot,
                        season,
                        all,
                        limit,
                    } => value(library.knowledge_search(
                        &text,
                        robot.as_deref(),
                        season,
                        all,
                        limit,
                        &control,
                    )?),
                }
            }
            Command::Regenerate { source } => value(library.regenerate(&source, &control)?),
            Command::Maintenance => value(library.maintain(&control)?),
            Command::Runtime => library.runtime_info(&control),
            Command::Backup { destination } => value(library.backup(destination, &control)?),
            Command::Restore { .. } => {
                unreachable!("restore is dispatched before opening the destination")
            }
            Command::Storage => value(library.managed_storage(&control)?),
            Command::Search { text, robot } => {
                value(library.search_sessions(&text, robot.as_deref(), &control)?)
            }
            Command::Practice {
                robot,
                session,
                name,
                tags,
            } => {
                library.update_practice(&robot, &session, &name, &tags, &control)?;
                Ok(json!({"robot_id":robot,"session_id":session,"status":"updated"}))
            }
            Command::Robot {
                command: RobotCommand::Create { name, season, team },
            } => Ok(json!({"robot_id":library.create_robot(&name,season,team,&control)?})),
            Command::Robot {
                command: RobotCommand::Signal { robot, command },
            } => match command {
                SignalCommand::List => value(library.signals(&robot, &control)?),
                SignalCommand::Create { fields } => {
                    value(library.create_signal(&robot, &fields.into(), &control)?)
                }
                SignalCommand::Edit {
                    signal,
                    expected_revision,
                    fields,
                } => value(library.update_signal(
                    &robot,
                    &signal,
                    expected_revision,
                    &fields.into(),
                    &control,
                )?),
                SignalCommand::Remove {
                    signal,
                    expected_revision,
                    confirm,
                } => {
                    library.remove_signal(
                        &robot,
                        &signal,
                        expected_revision,
                        confirm.as_deref(),
                        &control,
                    )?;
                    Ok(json!({"signal_id":signal,"status":"removed"}))
                }
            },
            Command::Catalog { kind, robot } => {
                value(library.discover(&kind, robot.as_deref(), &control)?)
            }
            Command::AlignmentPreview { request, output } => {
                let text = read_text(
                    Some(request),
                    &control,
                    "Candidate request",
                    "invalid_arguments",
                )?;
                let request =
                    serde_json::from_str(&text).map_err(|e| Error::new("invalid_arguments", e))?;
                let report = library.preview_alignment_candidate(&request, &control)?;
                let root = std::fs::canonicalize(&library.root)?;
                let parent = std::fs::canonicalize(
                    output
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(std::path::Path::new(".")),
                )?;
                if parent.starts_with(&root) {
                    return Err(Error::new(
                        "invalid_arguments",
                        "Save the report outside the library",
                    ));
                }
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&output)?;
                file.write_all(report.html.as_bytes())?;
                Ok(json!({"artifact":output,"digest":report.digest,"offset_us":report.offset_us}))
            }
            Command::AlignmentApply { artifact, digest } => {
                let html = read_text(
                    Some(artifact),
                    &control,
                    "Alignment report",
                    "invalid_arguments",
                )?;
                library.apply_alignment_candidate(&html, &digest, &control)?;
                Ok(json!({"status":"applied","digest":digest}))
            }
            Command::Alignment {
                session,
                reference,
                expected_revision,
            } => {
                library.establish_alignment(
                    &session,
                    reference.as_deref(),
                    expected_revision,
                    &control,
                )?;
                value(library.discover("alignments", None, &control)?)
            }
            Command::Schema { robot } => {
                let r = library.discover("robots", Some(&robot), &control)?;
                if r.rows.is_empty() {
                    return Err(Error::new("missing_entity", "Robot does not exist"));
                }
                Ok(
                    json!({"relation":format!("lake.raw.robot_{robot}"),"fields":library.discover("fields",Some(&robot),&control)?,"signal_names":library.discover("signal_names",Some(&robot),&control)?}),
                )
            }
            Command::Import {
                robot,
                paths,
                allow_additional_robot,
                run_directory,
                new_session,
                session,
            } => {
                let options = hawk_scope::core::import::ImportOptions {
                    allow_additional_robot,
                };
                let paths = if let Some(directory) = &run_directory {
                    hawk_scope::core::import::run_files_with_control(directory, &control)?
                } else {
                    paths
                };
                let destination = new_session
                    .map(
                        |label| hawk_scope::core::import::ImportDestination::CreateSession {
                            label,
                        },
                    )
                    .or_else(|| {
                        session.map(|session_id| {
                            hawk_scope::core::import::ImportDestination::AttachSession {
                                session_id,
                            }
                        })
                    });
                if run_directory.is_some() && destination.is_none() {
                    return Err(Error::new(
                        "destination_required",
                        "Choose --new-session NAME or --session ID for this run",
                    ));
                }
                if paths.len() == 1 && destination.is_none() {
                    value(library.import_with_options(&paths[0], &robot, options, &control)?)
                } else {
                    let batch = if let Some(destination) = destination {
                        library.import_selection_with_progress(
                            &paths,
                            &robot,
                            options,
                            &hawk_scope::core::import::ImportSelection {
                                destination,
                                run_directory,
                            },
                            &control,
                            |_, _| Ok(()),
                        )?
                    } else {
                        library.import_batch(&paths, &robot, options, &control)
                    };
                    batch_value(batch)
                }
            }
            Command::ImportReview { manifest } => {
                let request = read_manifest(manifest, &control)?;
                value(library.review_batch(&request, &control)?)
            }
            Command::ImportExecute { manifest } => {
                let request = read_manifest(manifest, &control)?;
                batch_value(library.execute_reviewed_batch_with_progress(
                    &request,
                    &control,
                    |_, _| Ok(()),
                ))
            }
            Command::History { command } => {
                use hawk_scope::core::history::{Search, Submission};
                match command {
                    HistoryCommand::Search {
                        text,
                        outcome,
                        robot,
                        session,
                        source,
                        before,
                        limit,
                    } => value(library.history_search(
                        &Search {
                            text,
                            outcome,
                            robot_id: robot,
                            session_id: session,
                            source_id: source,
                            before,
                            limit,
                        },
                        &control,
                    )?),
                    HistoryCommand::Get { id } => value(library.history_get(&id, &control)?),
                    HistoryCommand::ExportSql { id, output } => {
                        let record = library.history_get(&id, &control)?;
                        let mut file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&output)?;
                        file.write_all(record.sql.as_bytes())?;
                        file.sync_all()?;
                        Ok(json!({"status":"exported","path":output,"run_id":id}))
                    }
                    HistoryCommand::Rerun { id } => {
                        let record = library.history_get(&id, &control)?;
                        let mut request = Submission::new(record.sql, "cli", record.limits);
                        request.name = record.name;
                        request.source_history_id = Some(id);
                        request.requested_context = record.requested_context;
                        let result = library.submit_query(request, &control)?;
                        history_save = result.history_save.clone();
                        value(result)
                    }
                    HistoryCommand::Retry { operation_id } => {
                        value(library.history_retry(&operation_id, &control)?)
                    }
                    HistoryCommand::Recover => {
                        Ok(json!({"interrupted":library.history_recover(&control)?}))
                    }
                }
            }
            Command::Query {
                name,
                robot,
                session,
                source,
                sql,
                file,
                max_rows,
                max_bytes,
            } => {
                let sql = if let Some(s) = sql {
                    s
                } else {
                    read_sql(file, &control)?
                };
                let mut request = hawk_scope::core::history::Submission::new(
                    sql,
                    "cli",
                    Limits {
                        rows: max_rows,
                        bytes: max_bytes,
                    },
                );
                request.name = name;
                request.requested_context.robot_id = robot;
                request.requested_context.session_id = session;
                request.requested_context.source_id = source;
                let result = query(&library, request, &control)?;
                history_save = result.history_save.clone();
                value(result)
            }
        }
    })();
    let (envelope, code) = match result {
        Ok(data) => {
            let mut envelope = json!({"api_version":1,"ok":true,"data":data});
            if let Some(status) = history_save {
                envelope["history_save"] =
                    serde_json::to_value(status).expect("history status serializes");
            }
            (envelope, 0)
        }
        Err(error) => {
            hawk_scope::diagnostics::log("ERROR", format!("command_failed {error}"));
            let code = match error.code.as_str() {
                "cancelled" => 130,
                "invalid_arguments" => 2,
                _ => 1,
            };
            (json!({"api_version":1,"ok":false,"error":error}), code)
        }
    };
    (envelope, code)
}

// Integration tests include this module; the executable has no injection switch.
#[cfg(test)]
#[allow(dead_code)]
pub fn dispatch_for_test(
    arguments: Vec<String>,
    control: Control,
    query: impl FnOnce(&Library, &str, Limits, &Control) -> Result<hawk_scope::core::query::QueryResult>,
) -> (Value, i32) {
    dispatch(
        Args::try_parse_from(arguments).unwrap(),
        Some(control),
        |library, request, c| query(library, &request.sql, request.limits, c),
    )
}
