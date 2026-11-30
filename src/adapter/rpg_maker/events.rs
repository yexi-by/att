use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::adapter::rpg_maker::rules::{
    CollisionRegistry, CompiledExtractRule, CompiledMvDialogueRule, PhysStep,
    evaluate_compiled_rule, format_resolved_steps_id,
};
use crate::error::{AttError, AttResult};
use crate::ir::{
    EngineFlavor, GroupKind, IrGroup, IrUnit, ResolvedUnit, UnitRole, UnitStatus,
    compute_source_hash,
};

#[derive(Debug, Clone)]
pub enum EventContext {
    MapEvent {
        event_index: usize,
        event_id: usize,
        page_index: usize,
    },
    CommonEvent {
        common_event_index: usize,
    },
    Troop {
        troop_index: usize,
        page_index: usize,
    },
}

impl EventContext {
    pub fn group_prefix(&self) -> String {
        match self {
            Self::MapEvent {
                event_id,
                page_index,
                ..
            } => format!("ev{event_id}:p{page_index}"),
            Self::CommonEvent { common_event_index } => format!("ce{common_event_index}"),
            Self::Troop {
                troop_index,
                page_index,
            } => format!("tr{troop_index}:p{page_index}"),
        }
    }

    pub fn insert_locator_fields(&self, map: &mut Map<String, Value>) {
        match self {
            Self::MapEvent {
                event_index,
                event_id,
                page_index,
            } => {
                map.insert("event_id".to_string(), json!(*event_id));
                map.insert("event_index".to_string(), json!(*event_index));
                map.insert("page_index".to_string(), json!(*page_index));
            }
            Self::CommonEvent { common_event_index } => {
                map.insert("common_event_index".to_string(), json!(*common_event_index));
            }
            Self::Troop {
                troop_index,
                page_index,
            } => {
                map.insert("troop_index".to_string(), json!(*troop_index));
                map.insert("page_index".to_string(), json!(*page_index));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn extract_event_list(
    source_file: &str,
    list: &[Value],
    ctx: &EventContext,
    context_note: &str,
    phys_prefix: &[PhysStep],
    flavor: EngineFlavor,
    mv_dialogue_rules: &[CompiledMvDialogueRule],
    code_rules: &[&CompiledExtractRule],
    collisions: &mut CollisionRegistry,
    groups_out: &mut Vec<IrGroup>,
) -> AttResult<()> {
    let mut cmd_idx = 0usize;
    while cmd_idx < list.len() {
        let (code, params) = parse_event_cmd(&list[cmd_idx], source_file, cmd_idx)?;
        match code {
            401 => {
                return Err(AttError::validation(
                    "orphan_event_401",
                    format!(
                        "{source_file} ({context_note}) command index {cmd_idx}: orphan event code 401 without preceding 101"
                    ),
                ));
            }
            405 => {
                return Err(AttError::validation(
                    "orphan_event_405",
                    format!(
                        "{source_file} ({context_note}) command index {cmd_idx}: orphan event code 405 without preceding 105"
                    ),
                ));
            }
            101 => {
                let head_idx = cmd_idx;
                let mut lines_401 = Vec::new();
                let mut scan = cmd_idx + 1;
                while scan < list.len() {
                    let (next_code, next_params) = parse_event_cmd(&list[scan], source_file, scan)?;
                    if next_code != 401 {
                        break;
                    }
                    let line_str = next_params
                        .first()
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            AttError::validation(
                                "invalid_event_command",
                                format!(
                                    "{source_file} ({context_note}) command index {scan}: 401.parameters[0] must be a string"
                                ),
                            )
                        })?;
                    lines_401.push(line_str.to_string());
                    let mut p = phys_prefix.to_vec();
                    p.push(PhysStep::Index(scan));
                    p.push(PhysStep::Key("parameters".to_string()));
                    p.push(PhysStep::Index(0));
                    collisions.register_builtin(source_file, p);
                    scan += 1;
                }
                let line_count = lines_401.len();

                let mut speaker_text: Option<String> = None;
                let mut speaker_mode = "none";
                let mut speaker_pattern_id: Option<usize> = None;
                let mut speaker_prefix = String::new();
                let mut speaker_suffix = String::new();
                let mut speaker_has_inline_body = false;
                let mut speaker_raw_prefix = String::new();
                let mut body_lines: Vec<String> = lines_401.clone();

                match flavor {
                    EngineFlavor::Mz => match params.get(4) {
                        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
                        Some(Value::Number(n))
                            if n.as_i64() == Some(0)
                                || n.as_u64() == Some(0)
                                || n.as_f64() == Some(0.0) => {}
                        Some(Value::String(s)) => {
                            if !s.trim().is_empty() {
                                let mut p = phys_prefix.to_vec();
                                p.push(PhysStep::Index(head_idx));
                                p.push(PhysStep::Key("parameters".to_string()));
                                p.push(PhysStep::Index(4));
                                collisions.register_builtin(source_file, p);
                                speaker_text = Some(s.clone());
                                speaker_mode = "mz_param4";
                            }
                        }
                        Some(other) => {
                            return Err(AttError::validation(
                                "invalid_mz_speaker",
                                format!(
                                    "{source_file} ({context_note}) command index {head_idx}: MZ 101.parameters[4] has truthy non-string value {other}"
                                ),
                            ));
                        }
                    },
                    EngineFlavor::Mv => {
                        if let Some(line0) = lines_401.first()
                            && !mv_dialogue_rules.is_empty()
                        {
                            struct MvMatch {
                                rule_index: usize,
                                m_end: usize,
                                s_start: usize,
                                s_end: usize,
                            }
                            let mut hits: Vec<MvMatch> = Vec::new();
                            for rule in mv_dialogue_rules {
                                if let Some(caps) = rule
                                    .regex
                                    .captures(line0.as_bytes())
                                    .map_err(|err| {
                                        AttError::validation(
                                            "dialogue_rule_regex_error",
                                            format!(
                                                "{source_file} command {head_idx}: MV dialogue rule #{} error: {err}",
                                                rule.rule_index + 1
                                            ),
                                        )
                                    })?
                                {
                                    let Some(m0) = caps.get(0) else {
                                        continue;
                                    };
                                    let ms = caps.name("speaker").ok_or_else(|| {
                                        AttError::validation(
                                            "invalid_dialogue_rules",
                                            format!(
                                                "MV dialogue rule #{} matched without `speaker` capture",
                                                rule.rule_index + 1
                                            ),
                                        )
                                    })?;
                                    if m0.start() == m0.end()
                                        || !line0.is_char_boundary(m0.start())
                                        || !line0.is_char_boundary(m0.end())
                                        || !line0.is_char_boundary(ms.start())
                                        || !line0.is_char_boundary(ms.end())
                                        || ms.start() < m0.start()
                                        || ms.end() > m0.end()
                                    {
                                        return Err(AttError::validation(
                                            "invalid_dialogue_rule_match",
                                            format!(
                                                "{source_file} command {head_idx}: MV dialogue rule #{} produced empty or invalid match boundaries",
                                                rule.rule_index + 1
                                            ),
                                        ));
                                    }
                                    hits.push(MvMatch {
                                        rule_index: rule.rule_index,
                                        m_end: m0.end(),
                                        s_start: ms.start(),
                                        s_end: ms.end(),
                                    });
                                }
                            }
                            if hits.len() >= 2 {
                                return Err(AttError::validation(
                                    "conflicting_mv_dialogue_rules",
                                    format!(
                                        "{source_file} ({context_note}) command index {head_idx}: {} MV dialogue rules matched the same first 401 line",
                                        hits.len()
                                    ),
                                ));
                            }
                            if let Some(hit) = hits.pop() {
                                let raw_speaker = &line0[hit.s_start..hit.s_end];
                                let after = &line0[hit.m_end..];
                                let has_inline = !after.trim().is_empty();
                                speaker_has_inline_body = has_inline;
                                speaker_pattern_id = Some(hit.rule_index);
                                speaker_raw_prefix = line0[..hit.m_end].to_string();

                                if raw_speaker.trim().is_empty() {
                                    speaker_mode = "mv_blank_prefix";
                                } else {
                                    speaker_mode = "mv_regex";
                                    speaker_prefix = line0[..hit.s_start].to_string();
                                    speaker_suffix = line0[hit.s_end..hit.m_end].to_string();
                                    speaker_text = Some(raw_speaker.to_string());
                                }

                                let mut new_body = Vec::new();
                                if has_inline {
                                    new_body.push(after.to_string());
                                }
                                new_body.extend(lines_401[1..].iter().cloned());
                                body_lines = new_body;
                            }
                        }
                    }
                }

                let joined_body = body_lines.join("\n");
                let body_text = if joined_body.trim().is_empty() {
                    None
                } else {
                    Some(joined_body)
                };

                if speaker_text.is_some() || body_text.is_some() {
                    let mut loc_map = Map::new();
                    loc_map.insert("kind".to_string(), json!("rpgm_event_lines"));
                    loc_map.insert("file".to_string(), json!(source_file));
                    ctx.insert_locator_fields(&mut loc_map);
                    loc_map.insert("head_cmd_index".to_string(), json!(head_idx));
                    loc_map.insert("head_code".to_string(), json!(101));
                    loc_map.insert("line_cmd_code".to_string(), json!(401));
                    loc_map.insert("line_count".to_string(), json!(line_count));
                    loc_map.insert("speaker_mode".to_string(), json!(speaker_mode));
                    if let Some(pid) = speaker_pattern_id {
                        loc_map.insert("speaker_pattern_id".to_string(), json!(pid));
                    }
                    if !speaker_raw_prefix.is_empty() {
                        loc_map.insert("speaker_raw_prefix".to_string(), json!(speaker_raw_prefix));
                    }
                    if speaker_mode == "mv_regex" {
                        loc_map.insert("speaker_prefix".to_string(), json!(speaker_prefix));
                        loc_map.insert("speaker_suffix".to_string(), json!(speaker_suffix));
                    }
                    if speaker_mode == "mv_regex" || speaker_mode == "mv_blank_prefix" {
                        loc_map.insert(
                            "speaker_has_inline_body".to_string(),
                            json!(speaker_has_inline_body),
                        );
                    }
                    let locator = Value::Object(loc_map);

                    let mut units = Vec::new();
                    if let Some(spk) = speaker_text {
                        let source_hash = compute_source_hash("speaker", UnitRole::Speaker, &spk);
                        units.push(IrUnit {
                            unit_key: "speaker".to_string(),
                            unit_ordinal: units.len() as u32,
                            role: UnitRole::Speaker,
                            source_text: spk,
                            source_hash,
                            locator_json: locator.clone(),
                            protected_spans: Vec::new(),
                            initial_status: UnitStatus::Pending,
                        });
                    }
                    if let Some(body) = body_text {
                        let source_hash = compute_source_hash("body", UnitRole::Body, &body);
                        units.push(IrUnit {
                            unit_key: "body".to_string(),
                            unit_ordinal: units.len() as u32,
                            role: UnitRole::Body,
                            source_text: body,
                            source_hash,
                            locator_json: locator,
                            protected_spans: Vec::new(),
                            initial_status: UnitStatus::Pending,
                        });
                    }

                    groups_out.push(IrGroup {
                        group_key: format!("{}:c{head_idx}", ctx.group_prefix()),
                        group_ordinal: groups_out.len() as u32,
                        kind: GroupKind::Dialogue,
                        context_note: context_note.to_string(),
                        metadata_json: json!({}),
                        units,
                    });
                }

                for (rule_cmd_idx, cmd_val) in list.iter().enumerate().take(scan).skip(head_idx) {
                    let (rc, rp) = parse_event_cmd(cmd_val, source_file, rule_cmd_idx)?;
                    evaluate_code_rules_on_cmd(
                        source_file,
                        rule_cmd_idx,
                        rc,
                        rp,
                        ctx,
                        context_note,
                        phys_prefix,
                        code_rules,
                        collisions,
                        groups_out,
                    )?;
                }

                cmd_idx = scan;
            }
            102 => {
                let choices_arr = params.first().and_then(Value::as_array).ok_or_else(|| {
                    AttError::validation(
                        "invalid_event_command",
                        format!(
                            "{source_file} ({context_note}) command index {cmd_idx}: 102.parameters[0] must be an array"
                        ),
                    )
                })?;
                let mut choice_strs = Vec::with_capacity(choices_arr.len());
                for (c_idx, item) in choices_arr.iter().enumerate() {
                    let s = item.as_str().ok_or_else(|| {
                        AttError::validation(
                            "invalid_event_command",
                            format!(
                                "{source_file} ({context_note}) command index {cmd_idx}: 102.parameters[0][{c_idx}] must be a string"
                            ),
                        )
                    })?;
                    choice_strs.push(s.to_string());
                }
                if choice_strs.iter().any(|s| !s.trim().is_empty()) {
                    let mut p = phys_prefix.to_vec();
                    p.push(PhysStep::Index(cmd_idx));
                    p.push(PhysStep::Key("parameters".to_string()));
                    p.push(PhysStep::Index(0));
                    collisions.register_builtin(source_file, p);

                    let mut units = Vec::with_capacity(choice_strs.len());
                    for (c_idx, text) in choice_strs.into_iter().enumerate() {
                        let unit_key = format!("choice_{c_idx}");
                        let source_hash = compute_source_hash(&unit_key, UnitRole::Choice, &text);
                        let mut loc_map = Map::new();
                        loc_map.insert("kind".to_string(), json!("rpgm_event_choice"));
                        loc_map.insert("file".to_string(), json!(source_file));
                        ctx.insert_locator_fields(&mut loc_map);
                        loc_map.insert("cmd_index".to_string(), json!(cmd_idx));
                        loc_map.insert("code".to_string(), json!(102));
                        loc_map.insert("choice_index".to_string(), json!(c_idx));

                        units.push(IrUnit {
                            unit_key,
                            unit_ordinal: c_idx as u32,
                            role: UnitRole::Choice,
                            source_text: text,
                            source_hash,
                            locator_json: Value::Object(loc_map),
                            protected_spans: Vec::new(),
                            initial_status: UnitStatus::Pending,
                        });
                    }
                    groups_out.push(IrGroup {
                        group_key: format!("{}:c{cmd_idx}", ctx.group_prefix()),
                        group_ordinal: groups_out.len() as u32,
                        kind: GroupKind::Choice,
                        context_note: context_note.to_string(),
                        metadata_json: json!({}),
                        units,
                    });
                }
                evaluate_code_rules_on_cmd(
                    source_file,
                    cmd_idx,
                    code,
                    params,
                    ctx,
                    context_note,
                    phys_prefix,
                    code_rules,
                    collisions,
                    groups_out,
                )?;
                cmd_idx += 1;
            }
            105 => {
                let head_idx = cmd_idx;
                let mut lines_405 = Vec::new();
                let mut scan = cmd_idx + 1;
                while scan < list.len() {
                    let (next_code, next_params) = parse_event_cmd(&list[scan], source_file, scan)?;
                    if next_code != 405 {
                        break;
                    }
                    let line_str = next_params
                        .first()
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            AttError::validation(
                                "invalid_event_command",
                                format!(
                                    "{source_file} ({context_note}) command index {scan}: 405.parameters[0] must be a string"
                                ),
                            )
                        })?;
                    lines_405.push(line_str.to_string());
                    let mut p = phys_prefix.to_vec();
                    p.push(PhysStep::Index(scan));
                    p.push(PhysStep::Key("parameters".to_string()));
                    p.push(PhysStep::Index(0));
                    collisions.register_builtin(source_file, p);
                    scan += 1;
                }
                let joined = lines_405.join("\n");
                if !joined.trim().is_empty() {
                    let mut loc_map = Map::new();
                    loc_map.insert("kind".to_string(), json!("rpgm_event_lines"));
                    loc_map.insert("file".to_string(), json!(source_file));
                    ctx.insert_locator_fields(&mut loc_map);
                    loc_map.insert("head_cmd_index".to_string(), json!(head_idx));
                    loc_map.insert("head_code".to_string(), json!(105));
                    loc_map.insert("line_cmd_code".to_string(), json!(405));
                    loc_map.insert("line_count".to_string(), json!(lines_405.len()));
                    loc_map.insert("speaker_mode".to_string(), json!("none"));

                    let source_hash = compute_source_hash("body", UnitRole::Body, &joined);
                    groups_out.push(IrGroup {
                        group_key: format!("{}:c{head_idx}", ctx.group_prefix()),
                        group_ordinal: groups_out.len() as u32,
                        kind: GroupKind::Scrolling,
                        context_note: context_note.to_string(),
                        metadata_json: json!({}),
                        units: vec![IrUnit {
                            unit_key: "body".to_string(),
                            unit_ordinal: 0,
                            role: UnitRole::Body,
                            source_text: joined,
                            source_hash,
                            locator_json: Value::Object(loc_map),
                            protected_spans: Vec::new(),
                            initial_status: UnitStatus::Pending,
                        }],
                    });
                }
                for (rule_cmd_idx, cmd_val) in list.iter().enumerate().take(scan).skip(head_idx) {
                    let (rc, rp) = parse_event_cmd(cmd_val, source_file, rule_cmd_idx)?;
                    evaluate_code_rules_on_cmd(
                        source_file,
                        rule_cmd_idx,
                        rc,
                        rp,
                        ctx,
                        context_note,
                        phys_prefix,
                        code_rules,
                        collisions,
                        groups_out,
                    )?;
                }
                cmd_idx = scan;
            }
            320 | 324 | 325 => {
                let text = params
                    .get(1)
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_event_command",
                            format!(
                                "{source_file} ({context_note}) command index {cmd_idx}: {code}.parameters[1] must be a string"
                            ),
                        )
                    })?;
                if !text.trim().is_empty() {
                    let mut p = phys_prefix.to_vec();
                    p.push(PhysStep::Index(cmd_idx));
                    p.push(PhysStep::Key("parameters".to_string()));
                    p.push(PhysStep::Index(1));
                    collisions.register_builtin(source_file, p);

                    let (unit_key, role) = match code {
                        320 => ("name", UnitRole::Name),
                        324 => ("nickname", UnitRole::Nickname),
                        325 => ("profile", UnitRole::Profile),
                        _ => unreachable!(),
                    };
                    let mut loc_map = Map::new();
                    loc_map.insert("kind".to_string(), json!("rpgm_event_single"));
                    loc_map.insert("file".to_string(), json!(source_file));
                    ctx.insert_locator_fields(&mut loc_map);
                    loc_map.insert("cmd_index".to_string(), json!(cmd_idx));
                    loc_map.insert("code".to_string(), json!(code));
                    loc_map.insert("param_index".to_string(), json!(1));

                    let source_hash = compute_source_hash(unit_key, role, text);
                    groups_out.push(IrGroup {
                        group_key: format!("{}:c{cmd_idx}", ctx.group_prefix()),
                        group_ordinal: groups_out.len() as u32,
                        kind: GroupKind::Database,
                        context_note: context_note.to_string(),
                        metadata_json: json!({}),
                        units: vec![IrUnit {
                            unit_key: unit_key.to_string(),
                            unit_ordinal: 0,
                            role,
                            source_text: text.to_string(),
                            source_hash,
                            locator_json: Value::Object(loc_map),
                            protected_spans: Vec::new(),
                            initial_status: UnitStatus::Pending,
                        }],
                    });
                }
                evaluate_code_rules_on_cmd(
                    source_file,
                    cmd_idx,
                    code,
                    params,
                    ctx,
                    context_note,
                    phys_prefix,
                    code_rules,
                    collisions,
                    groups_out,
                )?;
                cmd_idx += 1;
            }
            _ => {
                evaluate_code_rules_on_cmd(
                    source_file,
                    cmd_idx,
                    code,
                    params,
                    ctx,
                    context_note,
                    phys_prefix,
                    code_rules,
                    collisions,
                    groups_out,
                )?;
                cmd_idx += 1;
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn evaluate_code_rules_on_cmd(
    source_file: &str,
    cmd_idx: usize,
    code: i64,
    params: &[Value],
    ctx: &EventContext,
    context_note: &str,
    phys_prefix: &[PhysStep],
    code_rules: &[&CompiledExtractRule],
    collisions: &mut CollisionRegistry,
    groups_out: &mut Vec<IrGroup>,
) -> AttResult<()> {
    for rule in code_rules {
        let crate::adapter::rpg_maker::rules::RuleSelector::Code {
            code: rule_code,
            parameter,
        } = rule.selector
        else {
            continue;
        };
        if code != rule_code {
            continue;
        }
        let Some(param_val) = params.get(parameter) else {
            continue;
        };

        let mut param_phys = phys_prefix.to_vec();
        param_phys.push(PhysStep::Index(cmd_idx));
        param_phys.push(PhysStep::Key("parameters".to_string()));
        param_phys.push(PhysStep::Index(parameter));

        let matches = evaluate_compiled_rule(
            rule,
            param_val,
            &param_phys,
            &format!("{source_file} cmd {cmd_idx} code {code}"),
        )?;

        let mut by_terminal: BTreeMap<
            Vec<PhysStep>,
            Vec<crate::adapter::rpg_maker::rules::EvaluatedTerminalMatch>,
        > = BTreeMap::new();
        for m in matches {
            collisions.register_rule_match(
                source_file,
                &m.phys_path,
                rule.decode_json,
                m.match_span,
                rule.rule_index,
            )?;
            by_terminal.entry(m.phys_path.clone()).or_default().push(m);
        }

        for (_term_path, term_matches) in by_terminal {
            let steps_id = format_resolved_steps_id(&term_matches[0].resolved_steps);
            let mut units = Vec::with_capacity(term_matches.len());
            for (m_idx, m) in term_matches.into_iter().enumerate() {
                let unit_key = format!("m{m_idx}");
                let source_hash = compute_source_hash(&unit_key, rule.role, &m.extracted_text);
                let mut loc_map = Map::new();
                loc_map.insert("kind".to_string(), json!("rpgm_rule"));
                loc_map.insert("rule_index".to_string(), json!(rule.rule_index));
                loc_map.insert("source_type".to_string(), json!("code"));
                loc_map.insert("file".to_string(), json!(source_file));
                loc_map.insert("path".to_string(), json!(rule.raw_path));
                loc_map.insert("decode_json".to_string(), json!(rule.decode_json));
                loc_map.insert(
                    "match_span".to_string(),
                    match m.match_span {
                        Some((s, e)) => json!([s, e]),
                        None => Value::Null,
                    },
                );
                loc_map.insert("literal_prefix".to_string(), json!(m.literal_prefix));
                loc_map.insert("literal_suffix".to_string(), json!(m.literal_suffix));
                loc_map.insert("terminal_len".to_string(), json!(m.terminal_len));
                loc_map.insert("partial_match".to_string(), json!(m.partial_match));
                loc_map.insert("resolved_steps".to_string(), json!(m.resolved_steps));
                ctx.insert_locator_fields(&mut loc_map);
                loc_map.insert("cmd_index".to_string(), json!(cmd_idx));
                loc_map.insert("code".to_string(), json!(code));
                loc_map.insert("param_index".to_string(), json!(parameter));
                loc_map.insert("consumer".to_string(), json!("plain_text"));

                units.push(IrUnit {
                    unit_key,
                    unit_ordinal: m_idx as u32,
                    role: rule.role,
                    source_text: m.extracted_text,
                    source_hash,
                    locator_json: Value::Object(loc_map),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                });
            }
            groups_out.push(IrGroup {
                group_key: format!(
                    "{}:c{cmd_idx}:r{}:{steps_id}",
                    ctx.group_prefix(),
                    rule.rule_index
                ),
                group_ordinal: groups_out.len() as u32,
                kind: rule.kind,
                context_note: context_note.to_string(),
                metadata_json: json!({}),
                units,
            });
        }
    }
    Ok(())
}

fn parse_event_cmd<'a>(
    val: &'a Value,
    source_file: &str,
    cmd_idx: usize,
) -> AttResult<(i64, &'a [Value])> {
    let obj = val.as_object().ok_or_else(|| {
        AttError::validation(
            "invalid_event_command",
            format!("{source_file} command index {cmd_idx} must be a JSON object"),
        )
    })?;
    let code = obj.get("code").and_then(Value::as_i64).ok_or_else(|| {
        AttError::validation(
            "invalid_event_command",
            format!("{source_file} command index {cmd_idx} missing integer `code`"),
        )
    })?;
    let params = obj
        .get("parameters")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AttError::validation(
                "invalid_event_command",
                format!("{source_file} command index {cmd_idx} missing array `parameters`"),
            )
        })?;
    Ok((code, params))
}

pub fn write_back_event_list(
    list: &mut Vec<Value>,
    units: &[&ResolvedUnit],
    flavor: EngineFlavor,
    context_label: &str,
) -> AttResult<usize> {
    struct LineBlock<'a> {
        head_code: i64,
        line_cmd_code: i64,
        line_count: usize,
        speaker: Option<&'a ResolvedUnit>,
        body: Option<&'a ResolvedUnit>,
    }

    let mut line_blocks: BTreeMap<usize, LineBlock<'_>> = BTreeMap::new();
    let mut choice_updates: BTreeMap<usize, Vec<&ResolvedUnit>> = BTreeMap::new();
    let mut single_updates: BTreeMap<usize, Vec<&ResolvedUnit>> = BTreeMap::new();
    let mut written = 0usize;

    for &u in units {
        let loc_kind = u
            .locator_json
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("");
        match loc_kind {
            "rpgm_event_lines" => {
                let head_idx = u
                    .locator_json
                    .get("head_cmd_index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_locator",
                            format!("unit {} missing `head_cmd_index`", u.unit_id),
                        )
                    })? as usize;
                let head_code = u
                    .locator_json
                    .get("head_code")
                    .and_then(Value::as_i64)
                    .unwrap_or(101);
                let line_cmd_code = u
                    .locator_json
                    .get("line_cmd_code")
                    .and_then(Value::as_i64)
                    .unwrap_or(401);
                let line_count = u
                    .locator_json
                    .get("line_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let block = line_blocks.entry(head_idx).or_insert(LineBlock {
                    head_code,
                    line_cmd_code,
                    line_count,
                    speaker: None,
                    body: None,
                });
                if u.role == UnitRole::Speaker {
                    block.speaker = Some(u);
                } else {
                    block.body = Some(u);
                }
            }
            "rpgm_event_choice" => {
                let cmd_idx = u
                    .locator_json
                    .get("cmd_index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_locator",
                            format!("unit {} missing `cmd_index`", u.unit_id),
                        )
                    })? as usize;
                choice_updates.entry(cmd_idx).or_default().push(u);
            }
            "rpgm_event_single" => {
                let cmd_idx = u
                    .locator_json
                    .get("cmd_index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_locator",
                            format!("unit {} missing `cmd_index`", u.unit_id),
                        )
                    })? as usize;
                single_updates.entry(cmd_idx).or_default().push(u);
            }
            other => {
                return Err(AttError::validation(
                    "invalid_locator",
                    format!(
                        "unexpected event locator kind `{other}` on unit {}",
                        u.unit_id
                    ),
                ));
            }
        }
    }

    let orig_list = std::mem::take(list);
    let mut new_list = Vec::with_capacity(orig_list.len());
    let mut idx = 0usize;

    while idx < orig_list.len() {
        if let Some(block) = line_blocks.get(&idx) {
            let mut head_cmd = orig_list[idx].clone();
            let head_obj = head_cmd.as_object_mut().ok_or_else(|| {
                AttError::fatal(
                    "write_back_target_mismatch",
                    format!("{context_label} cmd {idx} is not an object"),
                )
            })?;

            let ref_unit = block.speaker.or(block.body).ok_or_else(|| {
                AttError::fatal(
                    "write_back_target_mismatch",
                    format!("{context_label} cmd {idx} has empty line block"),
                )
            })?;
            let speaker_mode = ref_unit
                .locator_json
                .get("speaker_mode")
                .and_then(Value::as_str)
                .unwrap_or("none");

            if block.head_code == 101
                && flavor == EngineFlavor::Mz
                && let Some(spk) = block.speaker
            {
                let params = head_obj
                    .get_mut("parameters")
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| {
                        AttError::fatal(
                            "write_back_target_mismatch",
                            format!("{context_label} cmd {idx} missing parameters"),
                        )
                    })?;
                if params.len() <= 4 {
                    params.resize(5, Value::String(String::new()));
                }
                params[4] = Value::String(spk.final_text.clone());
                written += 1;
            }

            new_list.push(head_cmd);

            if block.line_count > 0 {
                let template_idx = idx + 1;
                if template_idx >= orig_list.len() {
                    return Err(AttError::fatal(
                        "write_back_target_mismatch",
                        format!("{context_label} cmd {idx} missing template line command"),
                    ));
                }
                let template_cmd = orig_list[template_idx].clone();

                let mut out_lines: Vec<String> = Vec::new();
                if block.head_code == 101 && speaker_mode == "mv_regex" {
                    let prefix = ref_unit
                        .locator_json
                        .get("speaker_prefix")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let suffix = ref_unit
                        .locator_json
                        .get("speaker_suffix")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let has_inline = ref_unit
                        .locator_json
                        .get("speaker_has_inline_body")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let spk_final = block.speaker.map_or("", |u| u.final_text.as_str());
                    if block.speaker.is_some() {
                        written += 1;
                    }
                    let line0_head = format!("{prefix}{spk_final}{suffix}");
                    if let Some(body_u) = block.body {
                        written += 1;
                        let body_parts: Vec<&str> = body_u.final_text.split('\n').collect();
                        if has_inline {
                            out_lines.push(format!("{line0_head}{}", body_parts[0]));
                            for part in &body_parts[1..] {
                                out_lines.push((*part).to_string());
                            }
                        } else {
                            out_lines.push(line0_head);
                            for part in body_parts {
                                out_lines.push(part.to_string());
                            }
                        }
                    } else {
                        out_lines.push(line0_head);
                    }
                } else if block.head_code == 101 && speaker_mode == "mv_blank_prefix" {
                    let raw_prefix = ref_unit
                        .locator_json
                        .get("speaker_raw_prefix")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let has_inline = ref_unit
                        .locator_json
                        .get("speaker_has_inline_body")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if let Some(body_u) = block.body {
                        written += 1;
                        let body_parts: Vec<&str> = body_u.final_text.split('\n').collect();
                        if has_inline {
                            out_lines.push(format!("{raw_prefix}{}", body_parts[0]));
                            for part in &body_parts[1..] {
                                out_lines.push((*part).to_string());
                            }
                        } else {
                            out_lines.push(raw_prefix.to_string());
                            for part in body_parts {
                                out_lines.push(part.to_string());
                            }
                        }
                    } else {
                        out_lines.push(raw_prefix.to_string());
                    }
                } else if let Some(body_u) = block.body {
                    written += 1;
                    for part in body_u.final_text.split('\n') {
                        out_lines.push(part.to_string());
                    }
                }

                for line_text in out_lines {
                    let mut cmd = template_cmd.clone();
                    let cmd_obj = cmd.as_object_mut().ok_or_else(|| {
                        AttError::fatal(
                            "write_back_target_mismatch",
                            format!("{context_label} template line command is not an object"),
                        )
                    })?;
                    cmd_obj.insert("code".to_string(), json!(block.line_cmd_code));
                    let params = cmd_obj
                        .get_mut("parameters")
                        .and_then(Value::as_array_mut)
                        .ok_or_else(|| {
                            AttError::fatal(
                                "write_back_target_mismatch",
                                format!("{context_label} template line command missing parameters"),
                            )
                        })?;
                    if params.is_empty() {
                        params.push(Value::String(line_text));
                    } else {
                        params[0] = Value::String(line_text);
                    }
                    new_list.push(cmd);
                }
            }

            idx += 1 + block.line_count;
            continue;
        }

        let mut cmd = orig_list[idx].clone();
        if let Some(c_units) = choice_updates.get(&idx) {
            let arr = cmd
                .as_object_mut()
                .and_then(|o| o.get_mut("parameters"))
                .and_then(Value::as_array_mut)
                .and_then(|p| p.get_mut(0))
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    AttError::fatal(
                        "write_back_target_mismatch",
                        format!("{context_label} cmd {idx} missing 102.parameters[0]"),
                    )
                })?;
            for &cu in c_units {
                let choice_idx = cu
                    .locator_json
                    .get("choice_index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_locator",
                            format!("unit {} missing `choice_index`", cu.unit_id),
                        )
                    })? as usize;
                let slot = arr.get_mut(choice_idx).ok_or_else(|| {
                    AttError::fatal(
                        "write_back_target_mismatch",
                        format!(
                            "{context_label} cmd {idx} choice index {choice_idx} out of bounds"
                        ),
                    )
                })?;
                *slot = Value::String(cu.final_text.clone());
                written += 1;
            }
        } else if let Some(s_units) = single_updates.get(&idx) {
            let params = cmd
                .as_object_mut()
                .and_then(|o| o.get_mut("parameters"))
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    AttError::fatal(
                        "write_back_target_mismatch",
                        format!("{context_label} cmd {idx} missing parameters"),
                    )
                })?;
            for &su in s_units {
                let param_idx = su
                    .locator_json
                    .get("param_index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_locator",
                            format!("unit {} missing `param_index`", su.unit_id),
                        )
                    })? as usize;
                let slot = params.get_mut(param_idx).ok_or_else(|| {
                    AttError::fatal(
                        "write_back_target_mismatch",
                        format!("{context_label} cmd {idx} param index {param_idx} out of bounds"),
                    )
                })?;
                *slot = Value::String(su.final_text.clone());
                written += 1;
            }
        }

        new_list.push(cmd);
        idx += 1;
    }

    *list = new_list;
    Ok(written)
}
