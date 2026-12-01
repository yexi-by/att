use std::path::PathBuf;

use clap::Args;
use tokio_util::sync::CancellationToken;

use crate::cli::{Cli, CommandOutput};
use crate::config::{AppConfig, ReasoningEffort};
use crate::db::{Database, ProjectLock};
use crate::error::{AttError, AttResult};
use crate::kernel::MineOptions;

#[derive(Debug, Args)]
pub struct MineArgs {
    /// att.toml 中的 LLM 配置档 ID（默认读取 [mine].default_profile，未设则回落至 [translation].default_profile）
    #[arg(long)]
    pub profile: Option<String>,

    /// 覆盖本次挖掘使用的模型 ID（优先级高于 [mine].model 与配置档默认模型）
    #[arg(long)]
    pub model: Option<String>,

    /// 覆盖本次挖掘的思考强度（优先级高于 [mine].reasoning_effort 与配置档默认值）
    #[arg(long, value_enum)]
    pub reasoning_effort: Option<ReasoningEffort>,

    /// 输出目录（写入 terms.candidates.json 与 characters.candidates.json）
    #[arg(long)]
    pub out: Option<PathBuf>,

    /// 仅挖掘指定 scope_key（可重复传入）
    #[arg(long)]
    pub scope: Vec<String>,

    /// 覆盖单个挖掘块的字符预算（默认读取 att.toml [mine].target_chunk_characters）
    #[arg(long)]
    pub chunk_chars: Option<usize>,

    /// 本次运行最多新挖掘的块数（用于抽样或分批推进）
    #[arg(long)]
    pub limit: Option<usize>,

    /// 忽略数据库中已有 mine_state 断点缓存，从头重新挖掘
    #[arg(long)]
    pub reset: bool,
}

pub async fn run(
    cli: &Cli,
    args: &MineArgs,
    cancel: CancellationToken,
) -> AttResult<CommandOutput> {
    if cli.config.is_some() {
        let _ = AppConfig::load(cli.config.as_deref(), true)?;
    }
    if !cli.db.is_file() {
        return Err(AttError::fatal(
            "db_not_found",
            format!("database not found: {}", cli.db.display()),
        ));
    }
    let _lock = ProjectLock::try_acquire(&cli.db)?;
    let mut db = Database::open_existing(&cli.db)?;
    let (cfg, _) = AppConfig::load(cli.config.as_deref(), true)?;

    let opts = MineOptions {
        profile_name: args.profile.clone(),
        model: args.model.clone(),
        reasoning_effort: args.reasoning_effort,
        out_dir: args.out.clone(),
        scopes: args.scope.clone(),
        chunk_chars: args.chunk_chars,
        limit: args.limit,
        reset: args.reset,
    };

    let report = crate::kernel::run_mine(&mut db, &cfg, &opts, cancel).await?;
    let warnings = report.warnings.clone();
    let data = serde_json::to_value(&report)?;
    let human = format!(
        "挖掘运行 #{}（状态 {}，配置档 `{}` / `{}`）：总块 {}（复用 {}、新挖 {}、失败 {}、剩余 {}），术语候选 {} 条（滤除幻觉 {} 条），角色候选 {} 个（滤除幻觉 {} 个）",
        report.run_id,
        report.status,
        report.profile,
        report.model,
        report.chunks_total,
        report.chunks_reused,
        report.chunks_mined,
        report.chunks_failed,
        report.chunks_remaining,
        report.term_candidates,
        report.filtered_term_hallucinations,
        report.character_candidates,
        report.filtered_character_hallucinations,
    );
    Ok(CommandOutput {
        data,
        warnings,
        human_text: human,
    })
}
