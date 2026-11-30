use clap::Args;

use crate::cli::{Cli, CommandOutput};
use crate::db::Database;
use crate::db::repo::QueryFilter;
use crate::error::AttResult;
use crate::ir::{GroupKind, UnitStatus};

#[derive(Debug, Args)]
pub struct QueryArgs {
    /// Filter by unit status (repeatable)
    #[arg(long, value_enum, num_args = 1..)]
    pub status: Vec<UnitStatus>,

    /// Filter by exact scope_key
    #[arg(long)]
    pub scope: Option<String>,

    /// Filter by group kind
    #[arg(long, value_enum)]
    pub kind: Option<GroupKind>,

    /// Filter by specific unit_id(s) (repeatable)
    #[arg(long, num_args = 1..)]
    pub unit_id: Vec<i64>,

    /// Substring search in source_text or translated_text
    #[arg(long)]
    pub search: Option<String>,

    /// Filter by review flag inside review_flags_json
    #[arg(long)]
    pub flag: Option<String>,

    /// Number of preceding intra-Scope context units
    #[arg(long, default_value_t = 2)]
    pub before: usize,

    /// Number of following intra-Scope context units
    #[arg(long, default_value_t = 2)]
    pub after: usize,

    /// Maximum number of matched units to return
    #[arg(long, default_value_t = 50)]
    pub limit: usize,

    /// Pagination offset
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
}

pub fn run(cli: &Cli, args: &QueryArgs) -> AttResult<CommandOutput> {
    if cli.config.is_some() {
        let _ = crate::config::AppConfig::load(cli.config.as_deref(), false)?;
    }

    let db = Database::open_existing(&cli.db)?;
    let project = db.get_project()?;

    let filter = QueryFilter {
        statuses: args.status.clone(),
        scope: args.scope.clone(),
        kind: args.kind,
        unit_ids: args.unit_id.clone(),
        search: args.search.clone(),
        flag: args.flag.clone(),
        before: args.before,
        after: args.after,
        limit: args.limit,
        offset: args.offset,
    };

    let result = db.query_units(project.project_id, &filter)?;
    let data = serde_json::to_value(&result)?;

    let mut lines = vec![format!(
        "Matched {} unit(s) (showing {})",
        result.total_matched,
        result.results.len()
    )];
    for item in &result.results {
        let preview = item
            .translated_text
            .as_deref()
            .unwrap_or(&item.source_text)
            .replace('\n', "\\n");
        lines.push(format!(
            "[{}] {} {} ({}:{}) {}",
            item.unit_id, item.status, item.role, item.scope_key, item.group_key, preview
        ));
    }

    Ok(CommandOutput::new(data, lines.join("\n")))
}
