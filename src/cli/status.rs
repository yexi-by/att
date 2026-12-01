use clap::Args;
use serde_json::json;

use crate::cli::{Cli, CommandOutput};
use crate::config::{AppConfig, ReasoningEffort};
use crate::db::Database;
use crate::error::AttResult;

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// 探测已配置的 LLM 端点及 Structured Outputs 能力（未初始化项目库时亦可单独运行）
    #[arg(long)]
    pub check_llm: bool,

    /// 配合 --check-llm 指定要探测的 LLM 配置档 ID（未传时探测 [translation].default_profile）
    #[arg(long, requires = "check_llm")]
    pub profile: Option<String>,

    /// 配合 --check-llm 覆盖本次探测使用的思考强度
    #[arg(long, value_enum, requires = "check_llm")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

pub async fn run(cli: &Cli, args: &StatusArgs) -> AttResult<CommandOutput> {
    if args.check_llm {
        let (cfg, _) = AppConfig::load(cli.config.as_deref(), true)?;
        let (profile_name, resolved_profile) = if let Some(requested) = args.profile.as_deref() {
            let (name, base) = cfg.profile(Some(requested))?;
            (name, base.with_reasoning_effort(args.reasoning_effort))
        } else {
            cfg.resolve_translation_profile(None, args.reasoning_effort)?
        };
        let llm_report = crate::llm::check_llm_capability(&profile_name, &resolved_profile).await?;
        let effort_tag = llm_report
            .reasoning_effort
            .map(|e| format!(" / effort={e}"))
            .unwrap_or_default();
        let llm_line = format!(
            "LLM check ({} / {} / {}{}): ok — {}",
            llm_report.profile,
            llm_report.protocol,
            llm_report.model,
            effort_tag,
            llm_report.detail
        );

        if cli.db.exists() {
            let db = Database::open_existing(&cli.db)?;
            let project = db.get_project()?;
            let stats = db.status_stats(project.project_id)?;
            let mut data = serde_json::to_value(&stats)?;
            if let Some(obj) = data.as_object_mut() {
                obj.insert("llm_check".to_string(), serde_json::to_value(&llm_report)?);
            }
            let human = format!(
                "Project `{}` ({}, {} -> {}): {} scopes, {} groups, {} units [pending={}, translated={}, patched={}, rejected={}, skipped={}]\n{}",
                stats.project.name,
                stats.project.adapter,
                stats.project.source_lang,
                stats.project.target_lang,
                stats.scopes_total,
                stats.groups_total,
                stats.units_total,
                stats.counts_by_status.pending,
                stats.counts_by_status.translated,
                stats.counts_by_status.patched,
                stats.counts_by_status.rejected,
                stats.counts_by_status.skipped,
                llm_line,
            );
            return Ok(CommandOutput::new(data, human));
        }

        let data = json!({
            "db_initialized": false,
            "project": null,
            "llm_check": llm_report,
        });
        let human = format!(
            "{llm_line}\n(数据库 `{}` 尚未初始化，仅执行了 LLM 端点探测)",
            cli.db.display()
        );
        return Ok(CommandOutput::new(data, human));
    }

    if cli.config.is_some() {
        let _ = AppConfig::load(cli.config.as_deref(), false)?;
    }
    let db = Database::open_existing(&cli.db)?;
    let project = db.get_project()?;
    let stats = db.status_stats(project.project_id)?;

    let data = serde_json::to_value(&stats)?;
    let human = format!(
        "Project `{}` ({}, {} -> {}): {} scopes, {} groups, {} units [pending={}, translated={}, patched={}, rejected={}, skipped={}]",
        stats.project.name,
        stats.project.adapter,
        stats.project.source_lang,
        stats.project.target_lang,
        stats.scopes_total,
        stats.groups_total,
        stats.units_total,
        stats.counts_by_status.pending,
        stats.counts_by_status.translated,
        stats.counts_by_status.patched,
        stats.counts_by_status.rejected,
        stats.counts_by_status.skipped,
    );

    Ok(CommandOutput::new(data, human))
}
