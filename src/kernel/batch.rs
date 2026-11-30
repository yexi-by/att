use std::collections::{HashMap, HashSet};

use crate::error::AttResult;
use crate::ir::{
    GroupKind, ProtectedSpan, StoredGroup, StoredScope, StoredUnit, UnitRole, UnitStatus,
};
use crate::kernel::placeholders::apply_protected_spans;

#[derive(Debug, Clone)]
pub struct TaskUnit {
    pub unit_id: i64,
    pub unit_key: String,
    pub unit_ordinal: u32,
    pub role: UnitRole,
    pub status: UnitStatus,
    pub source_text: String,
    pub masked_source: String,
    pub protected_spans: Vec<ProtectedSpan>,
    pub translated_text: Option<String>,
    pub is_target: bool,
}

#[derive(Debug, Clone)]
pub struct TaskGroup {
    pub group_id: i64,
    pub group_key: String,
    pub group_ordinal: u32,
    pub kind: GroupKind,
    pub context_note: String,
    pub units: Vec<TaskUnit>,
}

impl TaskGroup {
    pub fn char_count(&self) -> usize {
        self.units
            .iter()
            .map(|u| u.masked_source.chars().count())
            .sum()
    }

    pub fn to_context_group(&self) -> ContextGroup {
        ContextGroup {
            group_key: self.group_key.clone(),
            kind: self.kind,
            context_note: self.context_note.clone(),
            units: self
                .units
                .iter()
                .map(|u| ContextUnit {
                    unit_id: u.unit_id,
                    role: u.role,
                    status: u.status,
                    source: u.masked_source.clone(),
                    translation: u.translated_text.clone(),
                })
                .collect(),
        }
    }

    pub fn to_context_group_with_overrides(
        &self,
        overrides: &HashMap<i64, String>,
    ) -> ContextGroup {
        ContextGroup {
            group_key: self.group_key.clone(),
            kind: self.kind,
            context_note: self.context_note.clone(),
            units: self
                .units
                .iter()
                .map(|u| ContextUnit {
                    unit_id: u.unit_id,
                    role: u.role,
                    status: u.status,
                    source: u.masked_source.clone(),
                    translation: overrides
                        .get(&u.unit_id)
                        .cloned()
                        .or_else(|| u.translated_text.clone()),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContextUnit {
    pub unit_id: i64,
    pub role: UnitRole,
    pub status: UnitStatus,
    pub source: String,
    pub translation: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ContextGroup {
    pub group_key: String,
    pub kind: GroupKind,
    pub context_note: String,
    pub units: Vec<ContextUnit>,
}

#[derive(Debug, Clone)]
pub struct TaskBlock {
    pub block_index: usize,
    pub scope_id: i64,
    pub scope_key: String,
    pub scope_title: String,
    pub scope_ordinal: u32,
    pub previous_context: Vec<ContextGroup>,
    pub target_groups: Vec<TaskGroup>,
}

impl TaskBlock {
    pub fn target_unit_ids(&self) -> Vec<i64> {
        let mut ids = Vec::new();
        for g in &self.target_groups {
            for u in &g.units {
                if u.is_target {
                    ids.push(u.unit_id);
                }
            }
        }
        ids
    }

    pub fn target_units(&self) -> Vec<&TaskUnit> {
        let mut units = Vec::new();
        for g in &self.target_groups {
            for u in &g.units {
                if u.is_target {
                    units.push(u);
                }
            }
        }
        units
    }

    pub fn find_unit(&self, unit_id: i64) -> Option<&TaskUnit> {
        self.target_groups
            .iter()
            .flat_map(|g| g.units.iter())
            .find(|u| u.unit_id == unit_id)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BatchPlanOptions {
    pub retry_rejected: bool,
    pub overwrite_patched: bool,
    pub limit: Option<usize>,
    pub target_task_user_message_characters: usize,
    pub sliding_window_groups: usize,
}

impl Default for BatchPlanOptions {
    fn default() -> Self {
        Self {
            retry_rejected: false,
            overwrite_patched: false,
            limit: None,
            target_task_user_message_characters: 16_000,
            sliding_window_groups: 3,
        }
    }
}

pub fn is_unit_actionable(status: UnitStatus, opts: &BatchPlanOptions) -> bool {
    match status {
        UnitStatus::Pending => true,
        UnitStatus::Rejected => opts.retry_rejected,
        UnitStatus::Patched => opts.overwrite_patched,
        UnitStatus::Translated | UnitStatus::Skipped => false,
    }
}

pub fn build_task_blocks(
    scopes: &[StoredScope],
    opts: &BatchPlanOptions,
) -> AttResult<Vec<TaskBlock>> {
    if opts.limit == Some(0) {
        return Ok(Vec::new());
    }

    let mut ordered_scopes: Vec<&StoredScope> = scopes.iter().collect();
    ordered_scopes.sort_by_key(|s| s.scope_ordinal);

    let max_targets = opts.limit.unwrap_or(usize::MAX);
    let mut target_unit_ids: HashSet<i64> = HashSet::new();

    'collect: for scope in &ordered_scopes {
        let mut ordered_groups: Vec<&StoredGroup> = scope.groups.iter().collect();
        ordered_groups.sort_by_key(|g| g.group_ordinal);
        for group in ordered_groups {
            let mut ordered_units: Vec<&StoredUnit> = group.units.iter().collect();
            ordered_units.sort_by_key(|u| u.unit_ordinal);
            for unit in ordered_units {
                if is_unit_actionable(unit.status, opts) {
                    target_unit_ids.insert(unit.unit_id);
                    if target_unit_ids.len() >= max_targets {
                        break 'collect;
                    }
                }
            }
        }
    }

    if target_unit_ids.is_empty() {
        return Ok(Vec::new());
    }

    let char_budget = opts.target_task_user_message_characters.max(1);
    let mut blocks: Vec<TaskBlock> = Vec::new();

    for scope in ordered_scopes {
        let mut ordered_groups: Vec<&StoredGroup> = scope.groups.iter().collect();
        ordered_groups.sort_by_key(|g| g.group_ordinal);

        // Reset sliding context at every Scope boundary (never leak across Scopes).
        let mut prev_block_tail: Vec<ContextGroup> = Vec::new();
        let mut current_groups: Vec<TaskGroup> = Vec::new();
        let mut current_chars: usize = 0;

        for group in ordered_groups {
            let has_target = group
                .units
                .iter()
                .any(|u| target_unit_ids.contains(&u.unit_id));
            if !has_target {
                continue;
            }

            let mut ordered_units: Vec<&StoredUnit> = group.units.iter().collect();
            ordered_units.sort_by_key(|u| u.unit_ordinal);

            let mut task_units = Vec::with_capacity(ordered_units.len());
            for unit in ordered_units {
                let masked_source =
                    apply_protected_spans(&unit.source_text, &unit.protected_spans)?;
                let is_target = target_unit_ids.contains(&unit.unit_id);
                task_units.push(TaskUnit {
                    unit_id: unit.unit_id,
                    unit_key: unit.unit_key.clone(),
                    unit_ordinal: unit.unit_ordinal,
                    role: unit.role,
                    status: unit.status,
                    source_text: unit.source_text.clone(),
                    masked_source,
                    protected_spans: unit.protected_spans.clone(),
                    translated_text: unit.translated_text.clone(),
                    is_target,
                });
            }

            let task_group = TaskGroup {
                group_id: group.group_id,
                group_key: group.group_key.clone(),
                group_ordinal: group.group_ordinal,
                kind: group.kind,
                context_note: group.context_note.clone(),
                units: task_units,
            };
            let group_chars = task_group.char_count();

            if !current_groups.is_empty() && current_chars.saturating_add(group_chars) > char_budget
            {
                let flushed_groups = std::mem::take(&mut current_groups);
                let next_tail = compute_sliding_tail(&flushed_groups, opts.sliding_window_groups);
                blocks.push(TaskBlock {
                    block_index: blocks.len(),
                    scope_id: scope.scope_id,
                    scope_key: scope.scope_key.clone(),
                    scope_title: scope.title.clone(),
                    scope_ordinal: scope.scope_ordinal,
                    previous_context: prev_block_tail,
                    target_groups: flushed_groups,
                });
                prev_block_tail = next_tail;
                current_chars = 0;
            }

            current_chars = current_chars.saturating_add(group_chars);
            current_groups.push(task_group);
        }

        if !current_groups.is_empty() {
            blocks.push(TaskBlock {
                block_index: blocks.len(),
                scope_id: scope.scope_id,
                scope_key: scope.scope_key.clone(),
                scope_title: scope.title.clone(),
                scope_ordinal: scope.scope_ordinal,
                previous_context: prev_block_tail,
                target_groups: current_groups,
            });
        }
    }

    Ok(blocks)
}

pub(crate) fn compute_sliding_tail(
    groups: &[TaskGroup],
    sliding_window_groups: usize,
) -> Vec<ContextGroup> {
    if sliding_window_groups == 0 || groups.is_empty() {
        return Vec::new();
    }
    let start = groups.len().saturating_sub(sliding_window_groups);
    groups[start..]
        .iter()
        .map(TaskGroup::to_context_group)
        .collect()
}

pub(crate) fn compute_sliding_tail_with_overrides(
    prev_context: &[ContextGroup],
    groups: &[TaskGroup],
    sliding_window_groups: usize,
    overrides: &HashMap<i64, String>,
) -> Vec<ContextGroup> {
    if sliding_window_groups == 0 {
        return Vec::new();
    }
    let mut combined = Vec::with_capacity(prev_context.len() + groups.len());
    combined.extend(prev_context.iter().cloned());
    combined.extend(
        groups
            .iter()
            .map(|g| g.to_context_group_with_overrides(overrides)),
    );
    let start = combined.len().saturating_sub(sliding_window_groups);
    combined.split_off(start)
}
