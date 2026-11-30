use clap::Args;

use crate::cli::{Cli, CommandOutput};
use crate::db::Database;
use crate::db::repo::QueryFilter;
use crate::error::AttResult;
use crate::ir::{GroupKind, UnitStatus};

#[derive(Debug, Args)]
pub struct QueryArgs {
    /// 按单元状态筛选（可重复指定）
    #[arg(long, value_enum, num_args = 1..)]
    pub status: Vec<UnitStatus>,

    /// 按精确 scope_key 筛选
    #[arg(long)]
    pub scope: Option<String>,

    /// 按 Group 类型筛选
    #[arg(long, value_enum)]
    pub kind: Option<GroupKind>,

    /// 按指定 unit_id 筛选（可重复指定）
    #[arg(long, num_args = 1..)]
    pub unit_id: Vec<i64>,

    /// 在 source_text 或 translated_text 中搜索子串
    #[arg(long)]
    pub search: Option<String>,

    /// 按 review_flags_json 中的审校标记筛选
    #[arg(long)]
    pub flag: Option<String>,

    /// 同 Scope 内前文上下文单元数量
    #[arg(long, default_value_t = 2)]
    pub before: usize,

    /// 同 Scope 内后文上下文单元数量
    #[arg(long, default_value_t = 2)]
    pub after: usize,

    /// 返回匹配单元的最大数量
    #[arg(long, default_value_t = 50)]
    pub limit: usize,

    /// 分页偏移量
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
