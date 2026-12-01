use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::error::{AttError, AttResult};
use crate::ir::{
    GroupKind, ProtectedSpan, StoredGroup, StoredScope, StoredUnit, UnitRole, UnitStatus,
};
use crate::kernel::placeholders::apply_protected_spans;

const REMASK_BACKTRACK_LIMIT: usize = 50_000;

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
                    translation: match overrides.get(&u.unit_id) {
                        Some(tr) => ensure_remasked_context_translation(tr, &u.protected_spans),
                        None => u.translated_text.clone(),
                    },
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

#[derive(Debug, Clone)]
pub struct BatchPlanOptions {
    pub scope: Option<String>,
    pub retry_rejected: bool,
    pub overwrite_patched: bool,
    pub limit: Option<usize>,
    pub target_task_user_message_characters: usize,
    pub sliding_window_groups: usize,
}

impl Default for BatchPlanOptions {
    fn default() -> Self {
        Self {
            scope: None,
            retry_rejected: false,
            overwrite_patched: false,
            limit: None,
            target_task_user_message_characters: 16_000,
            sliding_window_groups: 3,
        }
    }
}

pub(crate) fn select_scopes_for_plan<'a>(
    scopes: &'a [StoredScope],
    requested_scope: Option<&str>,
) -> AttResult<Vec<&'a StoredScope>> {
    let mut ordered_scopes: Vec<&StoredScope> = scopes.iter().collect();
    ordered_scopes.sort_by_key(|s| s.scope_ordinal);

    let Some(raw) = requested_scope else {
        return Ok(ordered_scopes);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AttError::validation(
            "invalid_argument",
            "`--scope` cannot be empty",
        ));
    }
    let filtered: Vec<&StoredScope> = ordered_scopes
        .into_iter()
        .filter(|s| s.scope_key == trimmed)
        .collect();
    if filtered.is_empty() {
        return Err(AttError::validation(
            "unknown_scope",
            format!("scope `{trimmed}` does not exist in project database"),
        ));
    }
    Ok(filtered)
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
    let ordered_scopes = select_scopes_for_plan(scopes, opts.scope.as_deref())?;
    if opts.limit == Some(0) {
        return Ok(Vec::new());
    }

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

    build_task_blocks_for_targets(scopes, &target_unit_ids, opts)
}

pub fn build_task_blocks_for_targets(
    scopes: &[StoredScope],
    target_unit_ids: &HashSet<i64>,
    opts: &BatchPlanOptions,
) -> AttResult<Vec<TaskBlock>> {
    let ordered_scopes = select_scopes_for_plan(scopes, opts.scope.as_deref())?;
    if target_unit_ids.is_empty() {
        return Ok(Vec::new());
    }

    let char_budget = opts.target_task_user_message_characters.max(1);
    let mut blocks: Vec<TaskBlock> = Vec::new();

    for scope in ordered_scopes {
        let mut ordered_groups: Vec<&StoredGroup> = scope.groups.iter().collect();
        ordered_groups.sort_by_key(|g| g.group_ordinal);

        // 在每个 Scope 边界重置滑动上下文（绝不跨 Scope 泄漏）。
        let mut prev_block_tail: Vec<ContextGroup> = Vec::new();
        let mut current_groups: Vec<TaskGroup> = Vec::new();
        let mut current_tail: Vec<ContextGroup> = Vec::new();
        let mut current_chars: usize = 0;

        for group in ordered_groups {
            let has_target = group
                .units
                .iter()
                .any(|u| target_unit_ids.contains(&u.unit_id));
            if !has_target {
                if opts.sliding_window_groups > 0
                    && group.units.iter().any(|u| !u.source_text.trim().is_empty())
                {
                    let ctx_group = build_context_group_from_stored(group)?;
                    let has_completed_unit = group
                        .units
                        .iter()
                        .any(|u| matches!(u.status, UnitStatus::Translated | UnitStatus::Patched));
                    if current_groups.is_empty() {
                        push_sliding_context(
                            &mut prev_block_tail,
                            ctx_group,
                            opts.sliding_window_groups,
                        );
                    } else if has_completed_unit {
                        let flushed_groups = std::mem::take(&mut current_groups);
                        let next_tail = std::mem::take(&mut current_tail);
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
                        push_sliding_context(
                            &mut prev_block_tail,
                            ctx_group,
                            opts.sliding_window_groups,
                        );
                        current_chars = 0;
                    } else {
                        push_sliding_context(
                            &mut current_tail,
                            ctx_group,
                            opts.sliding_window_groups,
                        );
                    }
                }
                continue;
            }

            let mut ordered_units: Vec<&StoredUnit> = group.units.iter().collect();
            ordered_units.sort_by_key(|u| u.unit_ordinal);

            let mut task_units = Vec::with_capacity(ordered_units.len());
            for unit in ordered_units {
                let masked_source =
                    apply_protected_spans(&unit.source_text, &unit.protected_spans)?;
                let is_target = target_unit_ids.contains(&unit.unit_id);
                let masked_translation = unit
                    .translated_text
                    .as_deref()
                    .and_then(|tr| remask_context_translation(tr, &unit.protected_spans));
                task_units.push(TaskUnit {
                    unit_id: unit.unit_id,
                    unit_key: unit.unit_key.clone(),
                    unit_ordinal: unit.unit_ordinal,
                    role: unit.role,
                    status: unit.status,
                    source_text: unit.source_text.clone(),
                    masked_source,
                    protected_spans: unit.protected_spans.clone(),
                    translated_text: masked_translation,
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
                let next_tail = std::mem::take(&mut current_tail);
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

            if opts.sliding_window_groups > 0 {
                push_sliding_context(
                    &mut current_tail,
                    task_group.to_context_group(),
                    opts.sliding_window_groups,
                );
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

fn push_sliding_context(window: &mut Vec<ContextGroup>, group: ContextGroup, max_groups: usize) {
    if max_groups == 0 {
        window.clear();
        return;
    }
    window.push(group);
    if window.len() > max_groups {
        let excess = window.len() - max_groups;
        window.drain(..excess);
    }
}

fn build_context_group_from_stored(group: &StoredGroup) -> AttResult<ContextGroup> {
    let mut ordered_units: Vec<&StoredUnit> = group.units.iter().collect();
    ordered_units.sort_by_key(|u| u.unit_ordinal);
    let mut units = Vec::with_capacity(ordered_units.len());
    for unit in ordered_units {
        let masked_source = apply_protected_spans(&unit.source_text, &unit.protected_spans)?;
        let masked_translation = unit
            .translated_text
            .as_deref()
            .and_then(|tr| remask_context_translation(tr, &unit.protected_spans));
        units.push(ContextUnit {
            unit_id: unit.unit_id,
            role: unit.role,
            status: unit.status,
            source: masked_source,
            translation: masked_translation,
        });
    }
    Ok(ContextGroup {
        group_key: group.group_key.clone(),
        kind: group.kind,
        context_note: group.context_note.clone(),
        units,
    })
}

/// 将已还原控制符的译文按 `ProtectedSpan` 精确重映射回短占位符（`⟪...⟫`），
/// 并将未覆盖正文中出现的裸 `⟪` / `⟫` 转义为 `⟪lbr⟫` / `⟪rbr⟫`。
/// 若译文无法与 `spans` 安全、无歧义对应，则返回 `None`（调用方可安全省略该上下文译文）。
pub fn remask_context_translation(translated: &str, spans: &[ProtectedSpan]) -> Option<String> {
    if spans.is_empty() {
        return Some(escape_bare_brackets(translated));
    }

    let mut ordered_spans: Vec<&ProtectedSpan> = spans.iter().collect();
    ordered_spans.sort_by_key(|s| match s {
        ProtectedSpan::Opaque {
            start_byte,
            end_byte,
            ..
        }
        | ProtectedSpan::Wrapper {
            start_byte,
            end_byte,
            ..
        } => (*start_byte, Reverse(*end_byte)),
    });

    let mut opaque_queues: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut wrappers: Vec<(&str, &str, &str, &str)> = Vec::new(); // (open_tok, close_tok, open_orig, close_orig)
    let mut wrapper_delim_counts: BTreeMap<&str, usize> = BTreeMap::new();

    for span in ordered_spans {
        match span {
            ProtectedSpan::Opaque {
                token, original, ..
            } => {
                if original.is_empty() {
                    return None;
                }
                opaque_queues
                    .entry(original.as_str())
                    .or_default()
                    .push(token.as_str());
            }
            ProtectedSpan::Wrapper {
                open_token,
                close_token,
                open_original,
                close_original,
                ..
            } => {
                if open_original.is_empty() || close_original.is_empty() {
                    return None;
                }
                *wrapper_delim_counts
                    .entry(open_original.as_str())
                    .or_insert(0) += 1;
                *wrapper_delim_counts
                    .entry(close_original.as_str())
                    .or_insert(0) += 1;
                wrappers.push((
                    open_token.as_str(),
                    close_token.as_str(),
                    open_original.as_str(),
                    close_original.as_str(),
                ));
            }
        }
    }

    let mut literal_set: BTreeMap<&str, bool> = BTreeMap::new(); // lit -> is_wrapper_delim
    for &lit in opaque_queues.keys() {
        literal_set.entry(lit).or_insert(false);
    }
    for &lit in wrapper_delim_counts.keys() {
        literal_set.insert(lit, true);
    }

    let mut scan_literals: Vec<(&str, bool)> = literal_set.into_iter().collect();
    scan_literals.sort_by(|a, b| {
        b.0.len()
            .cmp(&a.0.len())
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.0.cmp(a.0))
    });

    let mut occupied: Vec<(usize, usize)> = Vec::new();
    let mut matched_events: Vec<(usize, usize, &str)> = Vec::new();

    for (lit, is_wrapper_delim) in scan_literals {
        let expected_wrapper = wrapper_delim_counts.get(lit).copied().unwrap_or(0);
        let expected_opaque = opaque_queues.get(lit).map_or(0, Vec::len);
        let expected_total = expected_wrapper + expected_opaque;
        let allow_extra_bracket = !is_wrapper_delim
            && ((lit == "⟪"
                && opaque_queues
                    .get(lit)
                    .is_some_and(|q| q.iter().all(|t| *t == "⟪lbr⟫")))
                || (lit == "⟫"
                    && opaque_queues
                        .get(lit)
                        .is_some_and(|q| q.iter().all(|t| *t == "⟪rbr⟫"))));

        let mut cursor = 0usize;
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        while cursor + lit.len() <= translated.len() {
            let Some(rel_pos) = translated[cursor..].find(lit) else {
                break;
            };
            let start = cursor + rel_pos;
            let end = start + lit.len();
            if let Some(&(_, occ_end)) = occupied.iter().find(|&&(os, oe)| start < oe && end > os) {
                cursor = occ_end;
            } else {
                ranges.push((start, end));
                cursor = end;
            }
        }

        if allow_extra_bracket {
            if ranges.len() < expected_total {
                return None;
            }
        } else if ranges.len() != expected_total {
            return None;
        }

        for (start, end) in ranges {
            occupied.push((start, end));
            matched_events.push((start, end, lit));
        }
    }

    matched_events.sort_by_key(|&(start, end, _)| (start, end));
    for pair in matched_events.windows(2) {
        if pair[0].1 > pair[1].0 {
            return None;
        }
    }

    let mut assigned_tokens: Vec<Option<&str>> = vec![None; matched_events.len()];

    // 先为纯不透明事件按从左到右顺序分配 token
    let mut opaque_cursor: BTreeMap<&str, usize> = BTreeMap::new();
    let mut wrapper_event_indices: Vec<usize> = Vec::new();
    for (idx, &(_, _, lit)) in matched_events.iter().enumerate() {
        if wrapper_delim_counts.contains_key(lit) {
            wrapper_event_indices.push(idx);
        } else {
            let queue = opaque_queues.get(lit)?;
            let pos = opaque_cursor.entry(lit).or_insert(0);
            let tok = if *pos < queue.len() {
                let t = queue[*pos];
                *pos += 1;
                t
            } else if lit == "⟪" {
                "⟪lbr⟫"
            } else if lit == "⟫" {
                "⟪rbr⟫"
            } else {
                return None;
            };
            assigned_tokens[idx] = Some(tok);
        }
    }

    if !wrappers.is_empty() {
        let mut mixed_opaque_remaining: BTreeMap<&str, usize> = BTreeMap::new();
        for &lit in wrapper_delim_counts.keys() {
            if let Some(q) = opaque_queues.get(lit) {
                mixed_opaque_remaining.insert(lit, q.len());
            }
        }

        let mut solver = WrapperRemaskSolver {
            events: &matched_events,
            event_indices: &wrapper_event_indices,
            wrappers: &wrappers,
            opaque_queues: &opaque_queues,
            steps: 0,
            failed_states: HashSet::new(),
        };
        let mut stack: Vec<usize> = Vec::new();
        let mut used_wrappers = vec![false; wrappers.len()];
        let mut mixed_cursor: BTreeMap<&str, usize> = BTreeMap::new();
        let mut choices: Vec<&str> = Vec::with_capacity(wrapper_event_indices.len());

        if !solver.solve(
            0,
            &mut stack,
            &mut used_wrappers,
            &mut mixed_opaque_remaining,
            &mut mixed_cursor,
            &mut choices,
        ) {
            return None;
        }

        for (&ev_idx, tok) in wrapper_event_indices.iter().zip(choices) {
            assigned_tokens[ev_idx] = Some(tok);
        }
    }

    let mut out = String::with_capacity(translated.len() + matched_events.len() * 6);
    let mut cursor = 0usize;
    for (&(start, end, _), tok_opt) in matched_events.iter().zip(assigned_tokens) {
        let tok = tok_opt?;
        if cursor < start {
            push_escaped_bare_brackets(&mut out, &translated[cursor..start]);
        }
        out.push_str(tok);
        cursor = end;
    }
    if cursor < translated.len() {
        push_escaped_bare_brackets(&mut out, &translated[cursor..]);
    }
    Some(out)
}

/// 若文本已处于短占位符空间则原样保留，否则调用 `remask_context_translation` 进行安全重掩码。
pub(crate) fn ensure_remasked_context_translation(
    translated: &str,
    spans: &[ProtectedSpan],
) -> Option<String> {
    if is_already_remasked(translated, spans) {
        Some(translated.to_string())
    } else {
        remask_context_translation(translated, spans)
    }
}

fn is_already_remasked(text: &str, spans: &[ProtectedSpan]) -> bool {
    if spans.is_empty() {
        return !has_unescaped_brackets(text);
    }

    let mut expected_opaque: BTreeMap<&str, usize> = BTreeMap::new();
    let mut wrapper_open: BTreeMap<&str, usize> = BTreeMap::new();
    let mut wrapper_close: BTreeMap<&str, usize> = BTreeMap::new();
    let mut wrapper_count = 0usize;

    for span in spans {
        match span {
            ProtectedSpan::Opaque { token, .. } => {
                *expected_opaque.entry(token.as_str()).or_insert(0) += 1;
            }
            ProtectedSpan::Wrapper {
                open_token,
                close_token,
                ..
            } => {
                let idx = wrapper_count;
                wrapper_count += 1;
                wrapper_open.insert(open_token.as_str(), idx);
                wrapper_close.insert(close_token.as_str(), idx);
            }
        }
    }

    let mut actual_opaque: BTreeMap<&str, usize> = BTreeMap::new();
    let mut open_counts = vec![0usize; wrapper_count];
    let mut close_counts = vec![0usize; wrapper_count];
    let mut stack: Vec<usize> = Vec::new();

    let mut i = 0usize;
    while i < text.len() {
        let rest = &text[i..];
        let next_open = rest.find('⟪');
        let next_close = rest.find('⟫');
        match (next_open, next_close) {
            (None, None) => break,
            (None, Some(_)) => return false,
            (Some(o), Some(c)) if c < o => return false,
            (Some(o), _) => {
                let tok_start = i + o;
                let after = &text[tok_start + '⟪'.len_utf8()..];
                let inner_open = after.find('⟪');
                let inner_close = after.find('⟫');
                match (inner_open, inner_close) {
                    (Some(io), Some(ic)) if io < ic => return false,
                    (_, None) => return false,
                    (_, Some(ic)) => {
                        let tok_end = tok_start + '⟪'.len_utf8() + ic + '⟫'.len_utf8();
                        let tok = &text[tok_start..tok_end];
                        if expected_opaque.contains_key(tok) {
                            *actual_opaque.entry(tok).or_insert(0) += 1;
                        } else if let Some(&w_idx) = wrapper_open.get(tok) {
                            open_counts[w_idx] += 1;
                            stack.push(w_idx);
                        } else if let Some(&w_idx) = wrapper_close.get(tok) {
                            close_counts[w_idx] += 1;
                            if stack.pop() != Some(w_idx) {
                                return false;
                            }
                        } else if matches!(tok, "⟪lbr⟫" | "⟪rbr⟫") {
                            // 合法的裸括号转义
                        } else {
                            return false;
                        }
                        i = tok_end;
                    }
                }
            }
        }
    }

    if !stack.is_empty() {
        return false;
    }
    for (tok, exp) in expected_opaque {
        let act = actual_opaque.get(tok).copied().unwrap_or(0);
        if matches!(tok, "⟪lbr⟫" | "⟪rbr⟫") {
            if act < exp {
                return false;
            }
        } else if act != exp {
            return false;
        }
    }
    open_counts.iter().all(|&c| c == 1) && close_counts.iter().all(|&c| c == 1)
}

fn has_unescaped_brackets(text: &str) -> bool {
    let mut i = 0usize;
    while i < text.len() {
        let rest = &text[i..];
        let next_open = rest.find('⟪');
        let next_close = rest.find('⟫');
        match (next_open, next_close) {
            (None, None) => return false,
            (None, Some(_)) => return true,
            (Some(o), Some(c)) if c < o => return true,
            (Some(o), _) => {
                let tok_start = i + o;
                let after = &text[tok_start + '⟪'.len_utf8()..];
                let inner_open = after.find('⟪');
                let inner_close = after.find('⟫');
                match (inner_open, inner_close) {
                    (Some(io), Some(ic)) if io < ic => return true,
                    (_, None) => return true,
                    (_, Some(ic)) => {
                        let tok_end = tok_start + '⟪'.len_utf8() + ic + '⟫'.len_utf8();
                        let tok = &text[tok_start..tok_end];
                        if !matches!(tok, "⟪lbr⟫" | "⟪rbr⟫") {
                            return true;
                        }
                        i = tok_end;
                    }
                }
            }
        }
    }
    false
}

fn escape_bare_brackets(s: &str) -> String {
    if !s.contains('⟪') && !s.contains('⟫') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 16);
    push_escaped_bare_brackets(&mut out, s);
    out
}

fn push_escaped_bare_brackets(out: &mut String, s: &str) {
    if !s.contains('⟪') && !s.contains('⟫') {
        out.push_str(s);
        return;
    }
    for ch in s.chars() {
        match ch {
            '⟪' => out.push_str("⟪lbr⟫"),
            '⟫' => out.push_str("⟪rbr⟫"),
            _ => out.push(ch),
        }
    }
}

type RemaskFailState = (usize, Vec<usize>, Vec<bool>, Vec<usize>);

struct WrapperRemaskSolver<'a, 'b> {
    events: &'b [(usize, usize, &'a str)],
    event_indices: &'b [usize],
    wrappers: &'b [(&'a str, &'a str, &'a str, &'a str)],
    opaque_queues: &'b BTreeMap<&'a str, Vec<&'a str>>,
    steps: usize,
    failed_states: HashSet<RemaskFailState>,
}

impl<'a, 'b> WrapperRemaskSolver<'a, 'b> {
    fn solve(
        &mut self,
        pos: usize,
        stack: &mut Vec<usize>,
        used_wrappers: &mut Vec<bool>,
        rem_opaque: &mut BTreeMap<&'a str, usize>,
        opaque_cursor: &mut BTreeMap<&'a str, usize>,
        choices: &mut Vec<&'a str>,
    ) -> bool {
        self.steps += 1;
        if self.steps > REMASK_BACKTRACK_LIMIT {
            return false;
        }
        if pos == self.event_indices.len() {
            return stack.is_empty()
                && used_wrappers.iter().all(|&u| u)
                && rem_opaque.values().all(|&c| c == 0);
        }

        let state_key: RemaskFailState = (
            pos,
            stack.clone(),
            used_wrappers.clone(),
            rem_opaque.values().copied().collect(),
        );
        if self.failed_states.contains(&state_key) {
            return false;
        }

        let ev_idx = self.event_indices[pos];
        let lit = self.events[ev_idx].2;

        // 1. 优先尝试闭合栈顶包装器
        if let Some(&top_w) = stack.last()
            && self.wrappers[top_w].3 == lit
        {
            stack.pop();
            choices.push(self.wrappers[top_w].1);
            if self.solve(
                pos + 1,
                stack,
                used_wrappers,
                rem_opaque,
                opaque_cursor,
                choices,
            ) {
                return true;
            }
            choices.pop();
            stack.push(top_w);
        }

        // 2. 尝试打开尚未使用的包装器（相同 (open_orig, close_orig) 仅尝试首个未使用项以消除等价分支）
        let mut tried_pairs: Vec<(&str, &str)> = Vec::new();
        for w_idx in 0..self.wrappers.len() {
            if used_wrappers[w_idx] || self.wrappers[w_idx].2 != lit {
                continue;
            }
            let pair = (self.wrappers[w_idx].2, self.wrappers[w_idx].3);
            if tried_pairs.contains(&pair) {
                continue;
            }
            tried_pairs.push(pair);

            used_wrappers[w_idx] = true;
            stack.push(w_idx);
            choices.push(self.wrappers[w_idx].0);
            if self.solve(
                pos + 1,
                stack,
                used_wrappers,
                rem_opaque,
                opaque_cursor,
                choices,
            ) {
                return true;
            }
            choices.pop();
            stack.pop();
            used_wrappers[w_idx] = false;
        }

        // 3. 若该字面量同时也是不透明保护段，尝试按不透明段消耗
        if let Some(rem) = rem_opaque.get_mut(lit)
            && *rem > 0
            && let Some(queue) = self.opaque_queues.get(lit)
        {
            let cur = opaque_cursor.entry(lit).or_insert(0);
            if *cur < queue.len() {
                let tok = queue[*cur];
                *cur += 1;
                *rem -= 1;
                choices.push(tok);
                if self.solve(
                    pos + 1,
                    stack,
                    used_wrappers,
                    rem_opaque,
                    opaque_cursor,
                    choices,
                ) {
                    return true;
                }
                choices.pop();
                *rem_opaque.get_mut(lit).expect("present") += 1;
                *opaque_cursor.get_mut(lit).expect("present") -= 1;
            }
        }

        self.failed_states.insert(state_key);
        false
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_stored_unit(
        unit_id: i64,
        ord: u32,
        source_text: &str,
        spans: Vec<ProtectedSpan>,
        status: UnitStatus,
        translated_text: Option<&str>,
    ) -> StoredUnit {
        StoredUnit {
            unit_id,
            group_id: unit_id,
            scope_key: "s0".to_string(),
            source_file: "Map001.json".to_string(),
            scope_ordinal: 0,
            group_key: format!("g{unit_id}"),
            group_ordinal: ord,
            kind: GroupKind::Dialogue,
            unit_key: format!("u{unit_id}"),
            unit_ordinal: 0,
            role: UnitRole::Body,
            source_text: source_text.to_string(),
            source_hash: "h".to_string(),
            locator_json: json!({}),
            protected_spans: spans,
            translated_text: translated_text.map(str::to_string),
            status,
            review_flags: Vec::new(),
            error_json: None,
            retry_count: 0,
        }
    }

    #[test]
    fn remask_context_translation_handles_opaque_wrappers_bare_brackets_and_failures() {
        // 1. Opaque spans + repeated originals + prefix overlap (\C[1] vs \C[10])
        let spans = vec![
            ProtectedSpan::Opaque {
                token: "⟪c1⟫".to_string(),
                original: "\\C[1]".to_string(),
                start_byte: 0,
                end_byte: 5,
            },
            ProtectedSpan::Opaque {
                token: "⟪n1⟫".to_string(),
                original: "\\N[1]".to_string(),
                start_byte: 5,
                end_byte: 10,
            },
            ProtectedSpan::Opaque {
                token: "⟪c2⟫".to_string(),
                original: "\\C[10]".to_string(),
                start_byte: 10,
                end_byte: 16,
            },
            ProtectedSpan::Opaque {
                token: "⟪c3⟫".to_string(),
                original: "\\C[1]".to_string(),
                start_byte: 16,
                end_byte: 21,
            },
        ];
        assert_eq!(
            remask_context_translation("\\C[10]你好\\N[1]\\C[1]世界\\C[1]", &spans).as_deref(),
            Some("⟪c2⟫你好⟪n1⟫⟪c1⟫世界⟪c3⟫")
        );

        // 2. Missing opaque span -> None
        assert_eq!(
            remask_context_translation("\\C[10]你好\\C[1]世界\\C[1]", &spans),
            None
        );

        // 3. Nested & repeated & symmetric wrappers + bare ⟪/⟫ escaping
        let wrapper_spans = vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".to_string(),
                close_token: "⟪/w1⟫".to_string(),
                open_original: "<b>".to_string(),
                close_original: "</b>".to_string(),
                start_byte: 0,
                end_byte: 10,
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w2⟫".to_string(),
                close_token: "⟪/w2⟫".to_string(),
                open_original: "*".to_string(),
                close_original: "*".to_string(),
                start_byte: 11,
                end_byte: 16,
            },
        ];
        assert_eq!(
            remask_context_translation("<b>强调⟪注⟫</b>与*斜体*", &wrapper_spans).as_deref(),
            Some("⟪w1⟫强调⟪lbr⟫注⟪rbr⟫⟪/w1⟫与⟪w2⟫斜体⟪/w2⟫")
        );

        // 4. Crossed wrapper nesting -> None
        let crossed_spans = vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".to_string(),
                close_token: "⟪/w1⟫".to_string(),
                open_original: "<b>".to_string(),
                close_original: "</b>".to_string(),
                start_byte: 0,
                end_byte: 10,
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w2⟫".to_string(),
                close_token: "⟪/w2⟫".to_string(),
                open_original: "<i>".to_string(),
                close_original: "</i>".to_string(),
                start_byte: 10,
                end_byte: 20,
            },
        ];
        assert_eq!(
            remask_context_translation("<b><i>错乱</b></i>", &crossed_spans),
            None
        );

        // 5. Empty spans with bare ⟪/⟫ escapes cleanly
        assert_eq!(
            remask_context_translation("普通⟪引用⟫文本", &[]).as_deref(),
            Some("普通⟪lbr⟫引用⟪rbr⟫文本")
        );
    }

    #[test]
    fn build_task_blocks_preserves_sliding_window_across_completed_and_skipped_groups() {
        let span_n1 = vec![ProtectedSpan::Opaque {
            token: "⟪n1⟫".to_string(),
            original: "\\N[1]".to_string(),
            start_byte: 0,
            end_byte: 5,
        }];
        let scope = StoredScope {
            scope_id: 1,
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_ordinal: 0,
            title: "Map001".to_string(),
            source_file: "data/Map001.json".to_string(),
            metadata_json: json!({}),
            groups: vec![
                StoredGroup {
                    group_id: 1,
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        1,
                        0,
                        "\\N[1]おはよう",
                        span_n1.clone(),
                        UnitStatus::Translated,
                        Some("\\N[1]早上好"),
                    )],
                },
                StoredGroup {
                    group_id: 2,
                    group_key: "g1".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        2,
                        1,
                        "……",
                        Vec::new(),
                        UnitStatus::Skipped,
                        None,
                    )],
                },
                StoredGroup {
                    group_id: 3,
                    group_key: "g2".to_string(),
                    group_ordinal: 2,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        3,
                        2,
                        "元気？",
                        Vec::new(),
                        UnitStatus::Translated,
                        Some("还好吗？"),
                    )],
                },
                StoredGroup {
                    group_id: 4,
                    group_key: "g3".to_string(),
                    group_ordinal: 3,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        4,
                        3,
                        "続行しよう",
                        Vec::new(),
                        UnitStatus::Pending,
                        None,
                    )],
                },
            ],
        };

        // sliding_window_groups = 2 -> g3 首块应拿到紧贴前文的 [g1, g2]
        let blocks = build_task_blocks(
            std::slice::from_ref(&scope),
            &BatchPlanOptions {
                sliding_window_groups: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].target_groups[0].group_key, "g3");
        let prev_keys: Vec<&str> = blocks[0]
            .previous_context
            .iter()
            .map(|g| g.group_key.as_str())
            .collect();
        assert_eq!(prev_keys, vec!["g1", "g2"]);
        assert_eq!(
            blocks[0].previous_context[1].units[0]
                .translation
                .as_deref(),
            Some("还好吗？")
        );

        // sliding_window_groups = 3 -> 应拿到 [g0, g1, g2]，且 g0 的 translation 已重掩码为 ⟪n1⟫早上好
        let blocks3 = build_task_blocks(
            &[scope],
            &BatchPlanOptions {
                sliding_window_groups: 3,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(blocks3[0].previous_context.len(), 3);
        assert_eq!(
            blocks3[0].previous_context[0].units[0].source,
            "⟪n1⟫おはよう"
        );
        assert_eq!(
            blocks3[0].previous_context[0].units[0]
                .translation
                .as_deref(),
            Some("⟪n1⟫早上好")
        );
    }

    #[test]
    fn retry_rejected_with_intervening_translated_groups_splits_blocks_and_keeps_adjacent_context()
    {
        let scope = StoredScope {
            scope_id: 1,
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_ordinal: 0,
            title: "Map001".to_string(),
            source_file: "data/Map001.json".to_string(),
            metadata_json: json!({}),
            groups: vec![
                StoredGroup {
                    group_id: 1,
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        1,
                        0,
                        "最初",
                        Vec::new(),
                        UnitStatus::Translated,
                        Some("最开始"),
                    )],
                },
                StoredGroup {
                    group_id: 2,
                    group_key: "g1".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        2,
                        1,
                        "失敗一",
                        Vec::new(),
                        UnitStatus::Rejected,
                        None,
                    )],
                },
                StoredGroup {
                    group_id: 3,
                    group_key: "g2".to_string(),
                    group_ordinal: 2,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        3,
                        2,
                        "中間一",
                        Vec::new(),
                        UnitStatus::Translated,
                        Some("中间一"),
                    )],
                },
                StoredGroup {
                    group_id: 4,
                    group_key: "g3".to_string(),
                    group_ordinal: 3,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        4,
                        3,
                        "中間二",
                        Vec::new(),
                        UnitStatus::Translated,
                        Some("中间二"),
                    )],
                },
                StoredGroup {
                    group_id: 5,
                    group_key: "g4".to_string(),
                    group_ordinal: 4,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_stored_unit(
                        5,
                        4,
                        "失敗二",
                        Vec::new(),
                        UnitStatus::Rejected,
                        None,
                    )],
                },
            ],
        };

        let blocks = build_task_blocks(
            &[scope],
            &BatchPlanOptions {
                retry_rejected: true,
                sliding_window_groups: 2,
                target_task_user_message_characters: 16_000,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].target_groups[0].group_key, "g1");
        assert_eq!(
            blocks[0]
                .previous_context
                .iter()
                .map(|g| g.group_key.as_str())
                .collect::<Vec<_>>(),
            vec!["g0"]
        );
        assert_eq!(blocks[1].target_groups[0].group_key, "g4");
        assert_eq!(
            blocks[1]
                .previous_context
                .iter()
                .map(|g| g.group_key.as_str())
                .collect::<Vec<_>>(),
            vec!["g2", "g3"]
        );
    }

    #[test]
    fn batch_plan_scope_filter_selects_single_scope_and_rejects_unknown_or_blank_scope() {
        let s0 = StoredScope {
            scope_id: 1,
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_ordinal: 0,
            title: "Map001".to_string(),
            source_file: "data/Map001.json".to_string(),
            metadata_json: json!({}),
            groups: vec![StoredGroup {
                group_id: 1,
                group_key: "g0".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_stored_unit(
                    1,
                    0,
                    "マップ一",
                    Vec::new(),
                    UnitStatus::Pending,
                    None,
                )],
            }],
        };
        let s1 = StoredScope {
            scope_id: 2,
            scope_key: "rpgm:data/Map002.json".to_string(),
            scope_ordinal: 1,
            title: "Map002".to_string(),
            source_file: "data/Map002.json".to_string(),
            metadata_json: json!({}),
            groups: vec![StoredGroup {
                group_id: 2,
                group_key: "g1".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_stored_unit(
                    2,
                    0,
                    "マップ二",
                    Vec::new(),
                    UnitStatus::Pending,
                    None,
                )],
            }],
        };
        let scopes = vec![s0, s1];

        let filtered = build_task_blocks(
            &scopes,
            &BatchPlanOptions {
                scope: Some("rpgm:data/Map002.json".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].scope_key, "rpgm:data/Map002.json");
        assert_eq!(filtered[0].target_unit_ids(), vec![2]);

        let unknown = build_task_blocks(
            &scopes,
            &BatchPlanOptions {
                scope: Some("rpgm:data/Map999.json".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(unknown.exit_code(), 2);
        assert_eq!(unknown.error_code(), "unknown_scope");

        let blank = build_task_blocks(
            &scopes,
            &BatchPlanOptions {
                scope: Some("   ".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(blank.exit_code(), 2);
        assert_eq!(blank.error_code(), "invalid_argument");
    }
}
