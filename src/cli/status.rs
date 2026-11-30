use clap::Args;

use crate::cli::{Cli, CommandOutput};
use crate::config::AppConfig;
use crate::db::Database;
use crate::error::AttResult;

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Probe configured LLM endpoint and structured output capability
    #[arg(long)]
    pub check_llm: bool,
}

pub async fn run(cli: &Cli, args: &StatusArgs) -> AttResult<CommandOutput> {
    let db = Database::open_existing(&cli.db)?;
    let project = db.get_project()?;
    let stats = db.status_stats(project.project_id)?;

    let mut data = serde_json::to_value(&stats)?;
    let mut llm_line: Option<String> = None;

    if args.check_llm {
        let (cfg, _) = AppConfig::load(cli.config.as_deref(), true)?;
        let (profile_name, profile) = cfg.profile(None)?;
        let llm_report = crate::llm::check_llm_capability(&profile_name, profile).await?;
        llm_line = Some(format!(
            "LLM check ({} / {} / {}): ok — {}",
            llm_report.profile, llm_report.protocol, llm_report.model, llm_report.detail
        ));
        if let Some(obj) = data.as_object_mut() {
            obj.insert("llm_check".to_string(), serde_json::to_value(llm_report)?);
        }
    } else if cli.config.is_some() {
        let _ = AppConfig::load(cli.config.as_deref(), false)?;
    }

    let mut human = format!(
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
    if let Some(line) = llm_line {
        human.push('\n');
        human.push_str(&line);
    }

    Ok(CommandOutput::new(data, human))
}
