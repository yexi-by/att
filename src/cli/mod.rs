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
#[command(name = "att", version, about = "ATT 2.0 游戏本地化命令行工具")]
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
    let active_run_ids = crate::db::take_active_runs(db_path);
    if active_run_ids.is_empty() {
        return;
    }
    if db_path.is_file()
        && let Ok(mut db) = Database::open_existing(db_path)
    {
        for run_id in active_run_ids {
            let _ = db.cancel_run(run_id);
        }
    }
}

pub fn mark_cancelled_run(db_path: &std::path::Path, run_id: i64) {
    if db_path.is_file()
        && let Ok(mut db) = Database::open_existing(db_path)
    {
        let _ = db.cancel_run(run_id);
    }
}

pub fn default_tracing_filter(quiet: bool, verbose: u8, command: &Commands) -> &'static str {
    if quiet {
        return "error";
    }
    let is_long_running = matches!(command, Commands::Translate(_) | Commands::Mine(_));
    match verbose {
        0 if is_long_running => "att=info,warn",
        0 => "warn",
        1 => "info",
        2 => "debug",
        _ => "trace",
    }
}

const MAX_HUMAN_WARNING_LINES: usize = 20;
const MAX_HUMAN_DETAIL_ITEMS: usize = 20;
const MAX_HUMAN_DETAIL_JSON_LINES: usize = 40;

pub fn format_human_warning_line(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((code, msg)) = rest.split_once(']')
    {
        let code = code.trim();
        let msg = msg.trim_start_matches([':', ' ']);
        if is_warning_code(code) {
            return format!("warning [{code}]: {msg}");
        }
    }
    if let Some((code, msg)) = trimmed.split_once(':') {
        let code = code.trim();
        let msg = msg.trim();
        if is_warning_code(code) {
            return format!("warning [{code}]: {msg}");
        }
    }
    format!("warning: {trimmed}")
}

fn is_warning_code(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn format_human_warnings(warnings: &[String]) -> Vec<String> {
    if warnings.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::with_capacity(warnings.len().min(MAX_HUMAN_WARNING_LINES) + 2);
    lines.push(format!("warnings ({} total):", warnings.len()));
    for raw in warnings.iter().take(MAX_HUMAN_WARNING_LINES) {
        lines.push(format_human_warning_line(raw));
    }
    if warnings.len() > MAX_HUMAN_WARNING_LINES {
        lines.push(format!(
            "... {} more warning(s) omitted ({} total); re-run with `--json` to inspect all warnings",
            warnings.len() - MAX_HUMAN_WARNING_LINES,
            warnings.len()
        ));
    }
    lines
}

pub fn format_human_error_details(details: &Value) -> Vec<String> {
    if details.is_null() {
        return Vec::new();
    }
    if let Some(obj) = details.as_object() {
        if obj.is_empty() {
            return Vec::new();
        }

        if let Some(conflicts) = obj.get("conflicts").and_then(Value::as_array) {
            let mut lines = vec![format!("details ({} conflict(s)):", conflicts.len())];
            for item in conflicts.iter().take(MAX_HUMAN_DETAIL_ITEMS) {
                let uid = item
                    .get("unit_id")
                    .and_then(Value::as_i64)
                    .map_or_else(|| "?".to_string(), |v| v.to_string());
                let reason = item
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let mut parts = Vec::new();
                if let Some(msg) = item.get("message").and_then(Value::as_str) {
                    parts.push(msg.to_string());
                }
                if let (Some(exp), Some(act)) = (
                    item.get("expected_source_hash").and_then(Value::as_str),
                    item.get("actual_source_hash").and_then(Value::as_str),
                ) {
                    parts.push(format!("expected={exp}, actual={act}"));
                }
                if parts.is_empty() {
                    lines.push(format!("  - unit_id={uid} [{reason}]"));
                } else {
                    lines.push(format!(
                        "  - unit_id={uid} [{reason}]: {}",
                        parts.join("; ")
                    ));
                }
            }
            if conflicts.len() > MAX_HUMAN_DETAIL_ITEMS {
                lines.push(format!(
                    "  ... {} more conflict(s) omitted ({} total); re-run with `--json` to inspect all",
                    conflicts.len() - MAX_HUMAN_DETAIL_ITEMS,
                    conflicts.len()
                ));
            }
            return lines;
        }

        if let Some(violations) = obj.get("violations").and_then(Value::as_array) {
            let mut lines = vec![format!("details ({} violation(s)):", violations.len())];
            for item in violations.iter().take(MAX_HUMAN_DETAIL_ITEMS) {
                let uid = item
                    .get("unit_id")
                    .and_then(Value::as_i64)
                    .map_or_else(|| "?".to_string(), |v| v.to_string());
                let stage = item
                    .get("stage")
                    .and_then(Value::as_str)
                    .unwrap_or("write_back");
                let reason = item
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("validation_error");
                let scope_key = item.get("scope_key").and_then(Value::as_str).unwrap_or("");
                let group_key = item.get("group_key").and_then(Value::as_str).unwrap_or("");
                let unit_key = item.get("unit_key").and_then(Value::as_str).unwrap_or("");
                let msg = item
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("validation failed");
                lines.push(format!(
                    "  - unit_id={uid} [{stage}/{reason}] ({scope_key}:{group_key}:{unit_key}): {msg}"
                ));
            }
            if violations.len() > MAX_HUMAN_DETAIL_ITEMS {
                lines.push(format!(
                    "  ... {} more violation(s) omitted ({} total); re-run with `--json` to inspect all",
                    violations.len() - MAX_HUMAN_DETAIL_ITEMS,
                    violations.len()
                ));
            }
            return lines;
        }

        if obj.contains_key("status") && obj.contains_key("body_excerpt") {
            let mut lines = vec!["details:".to_string()];
            if let Some(status) = obj.get("status") {
                lines.push(format!("  http_status: {status}"));
            }
            if let Some(attempts) = obj.get("attempts") {
                lines.push(format!("  attempts: {attempts}"));
            }
            if let Some(excerpt) = obj.get("body_excerpt").and_then(Value::as_str)
                && !excerpt.is_empty()
            {
                lines.push(format!("  body_excerpt: {excerpt}"));
            }
            return lines;
        }
    }

    match serde_json::to_string_pretty(details) {
        Ok(pretty) => {
            let all_lines: Vec<&str> = pretty.lines().collect();
            let mut out = vec!["details:".to_string()];
            for line in all_lines.iter().take(MAX_HUMAN_DETAIL_JSON_LINES) {
                out.push(format!("  {line}"));
            }
            if all_lines.len() > MAX_HUMAN_DETAIL_JSON_LINES {
                out.push(format!(
                    "  ... ({} more lines omitted; re-run with `--json` for full details)",
                    all_lines.len() - MAX_HUMAN_DETAIL_JSON_LINES
                ));
            }
            out
        }
        Err(_) => vec![format!("details: {details}")],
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tracing_filter_enables_info_for_long_running_commands_only() {
        let translate_cli =
            parse_from_args(["att", "translate", "--scope", "rpgm:data/Map001.json"]).unwrap();
        let Commands::Translate(ref tr_args) = translate_cli.command else {
            panic!("expected Translate command");
        };
        assert_eq!(tr_args.scope.as_deref(), Some("rpgm:data/Map001.json"));
        let mine_cli = parse_from_args(["att", "mine"]).unwrap();
        let status_cli = parse_from_args(["att", "status"]).unwrap();
        let query_cli = parse_from_args(["att", "query"]).unwrap();

        assert_eq!(
            default_tracing_filter(false, 0, &translate_cli.command),
            "att=info,warn"
        );
        assert_eq!(
            default_tracing_filter(false, 0, &mine_cli.command),
            "att=info,warn"
        );
        assert_eq!(
            default_tracing_filter(false, 0, &status_cli.command),
            "warn"
        );
        assert_eq!(default_tracing_filter(false, 0, &query_cli.command), "warn");
        assert_eq!(
            default_tracing_filter(true, 0, &translate_cli.command),
            "error"
        );
        assert_eq!(default_tracing_filter(true, 2, &mine_cli.command), "error");
        assert_eq!(
            default_tracing_filter(false, 1, &status_cli.command),
            "info"
        );
        assert_eq!(
            default_tracing_filter(false, 2, &status_cli.command),
            "debug"
        );
        assert_eq!(
            default_tracing_filter(false, 3, &status_cli.command),
            "trace"
        );
    }

    #[test]
    fn format_human_warnings_caps_at_twenty_and_normalizes_codes() {
        let mut warnings = vec![
            "layout_overflow: unit 1 exceeded width".to_string(),
            "[rule_zero_match] extract rule #2 matched 0 times".to_string(),
            "plain warning text".to_string(),
        ];
        let short = format_human_warnings(&warnings);
        assert_eq!(short[0], "warnings (3 total):");
        assert_eq!(short[1], "warning [layout_overflow]: unit 1 exceeded width");
        assert_eq!(
            short[2],
            "warning [rule_zero_match]: extract rule #2 matched 0 times"
        );
        assert_eq!(short[3], "warning: plain warning text");

        for i in 0..22 {
            warnings.push(format!("code_{i}: msg {i}"));
        }
        let long = format_human_warnings(&warnings);
        assert_eq!(long.len(), 22); // header + 20 lines + summary
        assert!(
            long.last()
                .unwrap()
                .contains("5 more warning(s) omitted (25 total)")
        );
        assert!(long.last().unwrap().contains("--json"));
    }

    #[test]
    fn format_human_error_details_renders_conflicts_violations_and_http_errors() {
        let conflict_lines = format_human_error_details(&json!({
            "conflicts": [{
                "unit_id": 7,
                "reason": "source_hash_mismatch",
                "expected_source_hash": "aaaa",
                "actual_source_hash": "bbbb"
            }]
        }));
        assert!(conflict_lines[0].contains("1 conflict(s)"));
        assert!(conflict_lines[1].contains("unit_id=7 [source_hash_mismatch]"));
        assert!(conflict_lines[1].contains("expected=aaaa, actual=bbbb"));

        let http_lines = format_human_error_details(&json!({
            "status": 429,
            "attempts": 6,
            "body_excerpt": "{\"error\":\"rate_limited\"}"
        }));
        assert!(http_lines.iter().any(|l| l.contains("http_status: 429")));
        assert!(http_lines.iter().any(|l| l.contains("attempts: 6")));
        assert!(http_lines.iter().any(|l| l.contains("rate_limited")));

        let violation_lines = format_human_error_details(&json!({
            "stage": "pre_layout",
            "violation_count": 1,
            "violations": [{
                "unit_id": 12,
                "stage": "pre_layout",
                "scope_key": "rpgm:data/Map001.json",
                "group_key": "g0",
                "unit_key": "body",
                "reason": "protected_span_mismatch",
                "message": "missing \\V[1]"
            }]
        }));
        assert!(violation_lines[0].contains("1 violation(s)"));
        assert!(violation_lines[1].contains("unit_id=12 [pre_layout/protected_span_mismatch]"));
    }
}
