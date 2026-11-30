pub mod extract;
pub mod init;
pub mod mine;
pub mod patch;
pub mod query;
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
    "extract",
    "mine",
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
    about = "ATT 2.0：单 IR 游戏本地化引擎与批处理状态机"
)]
pub struct Cli {
    /// 项目 SQLite 数据库路径
    #[arg(long, global = true, default_value = ".att/att.db")]
    pub db: PathBuf,

    /// att.toml 配置文件路径
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// 向 stdout 输出单行机器可读的 JSON 信封
    #[arg(long, global = true)]
    pub json: bool,

    /// 静默非错误的人类可读输出
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// 提高 stderr 诊断日志详细程度
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// 初始化新的 ATT 2.0 项目数据库
    Init(init::InitArgs),
    /// 从源资产提取 IR 单元并写入 SQLite
    Extract(extract::ExtractArgs),
    /// 调用 LLM 并发挖掘全项目术语与角色卡候选（支持断点续跑）
    Mine(mine::MineArgs),
    /// 使用已配置的 LLM 配置档翻译待处理单元
    Translate(translate::TranslateArgs),
    /// 按条件查询单元并附带同 Scope 上下文窗口
    Query(query::QueryArgs),
    /// 在单个事务内原子化修补单元译文
    Patch(patch::PatchArgs),
    /// 应用排版规则并将译文回写到 --out
    #[command(name = "write-back")]
    WriteBack(write_back::WriteBackArgs),
    /// 查看项目状态、单元统计、审校标记与最近运行记录
    Status(status::StatusArgs),
}

impl Commands {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Init(_) => "init",
            Self::Extract(_) => "extract",
            Self::Mine(_) => "mine",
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

    if let Commands::Mine(args) = &cli.command {
        let res = mine::run(cli, args, cancel.clone()).await;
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
        Commands::Extract(args) => extract::run(cli, args),
        Commands::Mine(_) => unreachable!("handled cooperatively in execute_cli"),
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
