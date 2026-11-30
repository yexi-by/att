use std::path::PathBuf;

use clap::Args;
use tokio_util::sync::CancellationToken;

use crate::cli::{Cli, CommandOutput};
use crate::config::AppConfig;
use crate::db::Database;
use crate::error::AttResult;
use crate::kernel::TranslateOptions;

#[derive(Debug, Args)]
pub struct TranslateArgs {
    /// LLM profile id from att.toml
    #[arg(long)]
    pub profile: Option<String>,

    /// Path to terms.json
    #[arg(long)]
    pub terms: Option<PathBuf>,

    /// Path to character-cards.json
    #[arg(long)]
    pub cards: Option<PathBuf>,

    /// Retry units currently in rejected status
    #[arg(long)]
    pub retry_rejected: bool,

    /// Allow overwriting manually patched units
    #[arg(long)]
    pub overwrite_patched: bool,

    /// Maximum number of units to translate in this run
    #[arg(long)]
    pub limit: Option<usize>,

    /// Exit with code 1 if any unit ends in rejected status
    #[arg(long)]
    pub fail_on_rejected: bool,
}

pub async fn run(
    cli: &Cli,
    args: &TranslateArgs,
    cancel: CancellationToken,
) -> AttResult<CommandOutput> {
    let mut db = Database::open_existing(&cli.db)?;
    let (cfg, _) = AppConfig::load(cli.config.as_deref(), true)?;

    let opts = TranslateOptions {
        profile_name: args.profile.clone(),
        terms_path: args.terms.clone(),
        cards_path: args.cards.clone(),
        retry_rejected: args.retry_rejected,
        overwrite_patched: args.overwrite_patched,
        limit: args.limit,
        fail_on_rejected: args.fail_on_rejected,
    };

    let report = crate::kernel::run_translate(&mut db, &cfg, &opts, cancel).await?;
    let data = serde_json::to_value(&report)?;
    let human = format!(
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
    );
    Ok(CommandOutput::new(data, human))
}
