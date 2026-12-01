use std::path::PathBuf;

use clap::Args;
use tokio_util::sync::CancellationToken;

use crate::cli::{Cli, CommandOutput};
use crate::config::{AppConfig, ReasoningEffort};
use crate::db::{Database, ProjectLock};
use crate::error::{AttError, AttResult};
use crate::kernel::TranslateOptions;

#[derive(Debug, Args)]
pub struct TranslateArgs {
    /// att.toml 中的 LLM 配置档 ID
    #[arg(long)]
    pub profile: Option<String>,

    /// 覆盖本次翻译使用的模型 ID（优先级高于 [translation].model 与配置档默认模型）
    #[arg(long)]
    pub model: Option<String>,

    /// 覆盖本次翻译的思考强度（优先级高于 [translation].reasoning_effort 与配置档默认值）
    #[arg(long, value_enum)]
    pub reasoning_effort: Option<ReasoningEffort>,

    /// terms.json 路径
    #[arg(long)]
    pub terms: Option<PathBuf>,

    /// character-cards.json 路径
    #[arg(long)]
    pub cards: Option<PathBuf>,

    /// 仅翻译指定 scope_key 内的待处理单元
    #[arg(long)]
    pub scope: Option<String>,

    /// 重试当前处于 rejected 状态的单元
    #[arg(long)]
    pub retry_rejected: bool,

    /// 允许覆盖手动修补（patched）的单元
    #[arg(long)]
    pub overwrite_patched: bool,

    /// 本次运行最多翻译的单元数
    #[arg(long)]
    pub limit: Option<usize>,

    /// 若存在最终处于 rejected 状态的单元则以退出码 1 结束
    #[arg(long)]
    pub fail_on_rejected: bool,
}

pub async fn run(
    cli: &Cli,
    args: &TranslateArgs,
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

    let opts = TranslateOptions {
        profile_name: args.profile.clone(),
        model: args.model.clone(),
        reasoning_effort: args.reasoning_effort,
        terms_path: args.terms.clone(),
        cards_path: args.cards.clone(),
        scope: args.scope.clone(),
        retry_rejected: args.retry_rejected,
        overwrite_patched: args.overwrite_patched,
        limit: args.limit,
        fail_on_rejected: args.fail_on_rejected,
    };

    let report = crate::kernel::run_translate(&mut db, &cfg, &opts, cancel).await?;
    let data = serde_json::to_value(&report)?;
    let human = if report.units_reused > 0 {
        format!(
            "Translation run #{} ({}, profile `{}` / `{}`): {}/{} block(s), {} translated ({} reused), {} rejected, {} review-flagged",
            report.run_id,
            report.status,
            report.profile,
            report.model,
            report.blocks_completed,
            report.blocks_total,
            report.units_translated,
            report.units_reused,
            report.units_rejected,
            report.review_flagged,
        )
    } else {
        format!(
            "Translation run #{} ({}, profile `{}` / `{}`): {}/{} block(s), {} translated, {} rejected, {} review-flagged",
            report.run_id,
            report.status,
            report.profile,
            report.model,
            report.blocks_completed,
            report.blocks_total,
            report.units_translated,
            report.units_rejected,
            report.review_flagged,
        )
    };
    Ok(CommandOutput::new(data, human))
}
