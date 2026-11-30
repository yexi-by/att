pub mod extract;
pub mod init;
pub mod patch;
pub mod query;
pub mod scan;
pub mod status;
pub mod translate;
pub mod write_back;

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::db::Database;
use crate::error::{AttError, AttResult, EXIT_SUCCESS, EXIT_VALIDATION_OR_CONFLICT, JsonEnvelope};

pub const KNOWN_COMMANDS: [&str; 8] = [
    "init",
    "scan",
    "extract",
    "translate",
    "query",
    "patch",
    "write-back",
    "status",
];

#[derive(Debug, Parser)]
#[command(
    name = "att",
    version,
    about = "ATT 2.0: single-IR game localization engine and batch state machine"
)]
pub struct Cli {
    /// Path to project SQLite database
    #[arg(long, global = true, default_value = ".att/att.db")]
    pub db: PathBuf,

    /// Path to att.toml configuration file
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Emit single-line machine-readable JSON envelope to stdout
    #[arg(long, global = true)]
    pub json: bool,

    /// Suppress non-error human output
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Increase diagnostic verbosity on stderr
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Initialize a new ATT 2.0 project database
    Init(init::InitArgs),
    /// Statically scan an RPG Maker MV/MZ project
    Scan(scan::ScanArgs),
    /// Extract IR units from source assets into SQLite
    Extract(extract::ExtractArgs),
    /// Translate pending units via configured LLM profile
    Translate(translate::TranslateArgs),
    /// Query units with filters and intra-Scope context window
    Query(query::QueryArgs),
    /// Atomically patch unit translations in a single transaction
    Patch(patch::PatchArgs),
    /// Apply layout rules and write back translated assets to --out
    #[command(name = "write-back")]
    WriteBack(write_back::WriteBackArgs),
    /// Inspect project status, unit counts, review flags, and recent runs
    Status(status::StatusArgs),
}

impl Commands {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Init(_) => "init",
            Self::Scan(_) => "scan",
            Self::Extract(_) => "extract",
            Self::Translate(_) => "translate",
            Self::Query(_) => "query",
            Self::Patch(_) => "patch",
            Self::WriteBack(_) => "write-back",
            Self::Status(_) => "status",
        }
    }
}

#[derive(Debug)]
pub struct CommandOutput {
    pub data: Value,
    pub warnings: Vec<String>,
    pub human_text: String,
}

impl CommandOutput {
    pub fn new(data: Value, human_text: impl Into<String>) -> Self {
        Self {
            data,
            warnings: Vec::new(),
            human_text: human_text.into(),
        }
    }
}

pub fn parse_from_args<I, T>(args: I) -> Result<Cli, i32>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let raw_args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    match Cli::try_parse_from(raw_args.iter().cloned()) {
        Ok(cli) => Ok(cli),
        Err(err) => {
            if err.exit_code() == 0 {
                let _ = err.print();
                return Err(EXIT_SUCCESS);
            }
            if raw_args_has_json(&raw_args) {
                let cmd = detect_command_from_args(&raw_args).unwrap_or("cli");
                let att_err =
                    AttError::validation("invalid_arguments", err.to_string().trim().to_string());
                let envelope = JsonEnvelope::failure(cmd, &att_err, json!({}), Vec::new());
                if let Ok(line) = serde_json::to_string(&envelope) {
                    println!("{line}");
                }
                return Err(EXIT_VALIDATION_OR_CONFLICT);
            }
            let _ = err.print();
            Err(EXIT_VALIDATION_OR_CONFLICT)
        }
    }
}

pub fn raw_args_has_json(args: &[OsString]) -> bool {
    for arg in args.iter().skip(1) {
        if arg == "--" {
            break;
        }
        if arg == "--json" {
            return true;
        }
    }
    false
}

pub fn detect_command_from_args(args: &[OsString]) -> Option<&'static str> {
    let mut skip_next = false;
    for arg in args.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        let s = arg.to_string_lossy();
        if s == "--" {
            break;
        }
        if s == "--db" || s == "--config" {
            skip_next = true;
            continue;
        }
        if s.starts_with('-') {
            continue;
        }
        return KNOWN_COMMANDS.iter().copied().find(|&cmd| cmd == s);
    }
    None
}

pub async fn execute_cli(cli: &Cli, cancel: CancellationToken) -> AttResult<CommandOutput> {
    if cancel.is_cancelled() {
        mark_cancelled_runs(&cli.db);
        return Err(AttError::Cancelled);
    }

    if let Commands::Translate(args) = &cli.command {
        let res = translate::run(cli, args, cancel.clone()).await;
        if cancel.is_cancelled() && !matches!(res, Err(AttError::Cancelled)) {
            mark_cancelled_runs(&cli.db);
            return Err(AttError::Cancelled);
        }
        return res;
    }

    let fut = dispatch_command(cli);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            mark_cancelled_runs(&cli.db);
            Err(AttError::Cancelled)
        }
        res = fut => {
            if cancel.is_cancelled() {
                mark_cancelled_runs(&cli.db);
                Err(AttError::Cancelled)
            } else {
                res
            }
        }
    }
}

async fn dispatch_command(cli: &Cli) -> AttResult<CommandOutput> {
    match &cli.command {
        Commands::Init(args) => init::run(cli, args),
        Commands::Scan(args) => scan::run(cli, args),
        Commands::Extract(args) => extract::run(cli, args),
        Commands::Translate(_) => unreachable!("handled cooperatively in execute_cli"),
        Commands::Query(args) => query::run(cli, args),
        Commands::Patch(args) => patch::run(cli, args),
        Commands::WriteBack(args) => write_back::run(cli, args),
        Commands::Status(args) => status::run(cli, args).await,
    }
}

pub fn mark_cancelled_runs(db_path: &std::path::Path) {
    if db_path.is_file()
        && let Ok(mut db) = Database::open_existing(db_path)
    {
        let _ = db.cancel_open_runs(None);
    }
}

pub fn error_data_for_command(command: &str, err: &AttError) -> Value {
    if command == "patch" && err.exit_code() == EXIT_VALIDATION_OR_CONFLICT {
        json!({
            "applied": 0,
            "rolled_back": true
        })
    } else {
        json!({})
    }
}
