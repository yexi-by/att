use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::adapter::rpg_maker::events::{EventContext, extract_event_list, write_back_event_list};
use crate::adapter::rpg_maker::rules::{
    CollisionRegistry, CompiledExtractRule, CompiledMvDialogueRule, ExtractTelemetry, PhysStep,
    RuleWriteBackMutation,
};
use crate::error::{AttError, AttResult};
use crate::ir::{
    EngineFlavor, GroupKind, IrGroup, IrScope, IrUnit, ResolvedUnit, UnitRole, UnitStatus,
    compute_source_hash,
};

pub const EXTRACTABLE_ARRAY_DB_FILES: [&str; 8] = [
    "Actors.json",
    "Classes.json",
    "Skills.json",
    "Items.json",
    "Weapons.json",
    "Armors.json",
    "Enemies.json",
    "States.json",
];

pub const ALL_STANDARD_DB_FILES: [&str; 14] = [
    "Actors.json",
    "Classes.json",
    "Skills.json",
    "Items.json",
    "Weapons.json",
    "Armors.json",
    "Enemies.json",
    "States.json",
    "System.json",
    "CommonEvents.json",
    "Troops.json",
    "MapInfos.json",
    "Animations.json",
    "Tilesets.json",
];

pub fn parse_canonical_map_id(file_name: &str) -> Option<(u32, &str)> {
    let rest = file_name.strip_prefix("Map")?;
    let digits = rest.strip_suffix(".json")?;
    if digits.len() < 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if digits.len() > 3 && digits.starts_with('0') {
        return None;
    }
    let id: u32 = digits.parse().ok()?;
    if id == 0 {
        return None;
    }
    Some((id, digits))
}

pub fn extract_optional_string(
    obj: &Map<String, Value>,
    key: &str,
    context: &str,
) -> AttResult<Option<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(s.clone()))
            }
        }
        Some(other) => Err(AttError::validation(
            "invalid_field_type",
            format!("{context}.{key} must be a string or null, got {other}"),
        )),
    }
}

pub fn db_file_spec(
    file_name: &str,
) -> Option<(&'static str, &'static [(&'static str, UnitRole)])> {
    match file_name {
        "Actors.json" => Some((
            "actor",
            &[
                ("name", UnitRole::Name),
                ("nickname", UnitRole::Nickname),
                ("profile", UnitRole::Profile),
            ],
        )),
        "Classes.json" => Some(("class", &[("name", UnitRole::Name)])),
        "Skills.json" => Some((
            "skill",
            &[
                ("name", UnitRole::Name),
                ("description", UnitRole::Description),
                ("message1", UnitRole::Message),
                ("message2", UnitRole::Message),
            ],
        )),
        "Items.json" => Some((
            "item",
            &[
                ("name", UnitRole::Name),
                ("description", UnitRole::Description),
            ],
        )),
        "Weapons.json" => Some((
            "weapon",
            &[
                ("name", UnitRole::Name),
                ("description", UnitRole::Description),
            ],
        )),
        "Armors.json" => Some((
            "armor",
            &[
                ("name", UnitRole::Name),
                ("description", UnitRole::Description),
            ],
        )),
        "Enemies.json" => Some(("enemy", &[("name", UnitRole::Name)])),
        "States.json" => Some((
            "state",
            &[
                ("name", UnitRole::Name),
                ("message1", UnitRole::Message),
                ("message2", UnitRole::Message),
                ("message3", UnitRole::Message),
                ("message4", UnitRole::Message),
            ],
        )),
        _ => None,
    }
}

pub fn extract_array_db_scope(
    file_name: &str,
    root: &Value,
    scope_ordinal: u32,
    collisions: &mut CollisionRegistry,
) -> AttResult<Option<IrScope>> {
    let Some((prefix, fields)) = db_file_spec(file_name) else {
        return Ok(None);
    };
    let arr = root.as_array().ok_or_else(|| {
        AttError::validation(
            "invalid_rpgm_json",
            format!("`data/{file_name}` must be a JSON array"),
        )
    })?;

    let source_file = format!("data/{file_name}");
    let mut groups = Vec::new();

    for (entry_idx, entry) in arr.iter().enumerate() {
        if entry.is_null() {
            continue;
        }
        let obj = entry.as_object().ok_or_else(|| {
            AttError::validation(
                "invalid_rpgm_json",
                format!("`{source_file}[{entry_idx}]` must be a JSON object or null"),
            )
        })?;

        let ctx = format!("{source_file}[{entry_idx}]");
        let mut units = Vec::new();
        for &(field, role) in fields {
            if let Some(text) = extract_optional_string(obj, field, &ctx)? {
                collisions.register_builtin(
                    &source_file,
                    vec![PhysStep::Index(entry_idx), PhysStep::Key(field.to_string())],
                );
                let unit_ordinal = units.len() as u32;
                let source_hash = compute_source_hash(field, role, &text);
                units.push(IrUnit {
                    unit_key: field.to_string(),
                    unit_ordinal,
                    role,
                    source_text: text,
                    source_hash,
                    // 注意：M3 的 `src/kernel/placeholders.rs` 按精确文件名（basename）匹配 `rpgm_db.file`。
                    locator_json: json!({
                        "kind": "rpgm_db",
                        "file": file_name,
                        "entry_index": entry_idx,
                        "field": field,
                    }),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                });
            }
        }

        if !units.is_empty() {
            let group_ordinal = groups.len() as u32;
            groups.push(IrGroup {
                group_key: format!("{prefix}:{entry_idx}"),
                group_ordinal,
                kind: GroupKind::Database,
                context_note: String::new(),
                metadata_json: json!({}),
                units,
            });
        }
    }

    if groups.is_empty() {
        return Ok(None);
    }

    Ok(Some(IrScope {
        scope_key: format!("rpgm:{source_file}"),
        scope_ordinal,
        title: file_name.trim_end_matches(".json").to_string(),
        source_file,
        metadata_json: json!({}),
        groups,
    }))
}

pub fn extract_system_scope(
    root: &Value,
    scope_ordinal: u32,
    collisions: &mut CollisionRegistry,
) -> AttResult<Option<IrScope>> {
    let obj = root.as_object().ok_or_else(|| {
        AttError::validation(
            "invalid_system_json",
            "`data/System.json` must be a JSON object",
        )
    })?;

    let source_file = "data/System.json".to_string();
    let mut groups = Vec::new();

    if let Some(title) = extract_optional_string(obj, "gameTitle", &source_file)? {
        collisions.register_builtin(&source_file, vec![PhysStep::Key("gameTitle".to_string())]);
        let unit_key = "gameTitle".to_string();
        let source_hash = compute_source_hash(&unit_key, UnitRole::Title, &title);
        groups.push(IrGroup {
            group_key: "system:title".to_string(),
            group_ordinal: groups.len() as u32,
            kind: GroupKind::System,
            context_note: String::new(),
            metadata_json: json!({}),
            units: vec![IrUnit {
                unit_key,
                unit_ordinal: 0,
                role: UnitRole::Title,
                source_text: title,
                source_hash,
                locator_json: json!({
                    "kind": "rpgm_system",
                    "file": source_file,
                    "json_pointer": "/gameTitle",
                    "derived_title_sync": true,
                }),
                protected_spans: Vec::new(),
                initial_status: UnitStatus::Pending,
            }],
        });
    }

    if let Some(currency) = extract_optional_string(obj, "currencyUnit", &source_file)? {
        collisions.register_builtin(
            &source_file,
            vec![PhysStep::Key("currencyUnit".to_string())],
        );
        let unit_key = "currencyUnit".to_string();
        let source_hash = compute_source_hash(&unit_key, UnitRole::Term, &currency);
        groups.push(IrGroup {
            group_key: "system:currency".to_string(),
            group_ordinal: groups.len() as u32,
            kind: GroupKind::System,
            context_note: String::new(),
            metadata_json: json!({}),
            units: vec![IrUnit {
                unit_key,
                unit_ordinal: 0,
                role: UnitRole::Term,
                source_text: currency,
                source_hash,
                locator_json: json!({
                    "kind": "rpgm_system",
                    "file": source_file,
                    "json_pointer": "/currencyUnit",
                    "derived_title_sync": false,
                }),
                protected_spans: Vec::new(),
                initial_status: UnitStatus::Pending,
            }],
        });
    }

    if let Some(terms_val) = obj.get("terms")
        && !terms_val.is_null()
    {
        let terms_obj = terms_val.as_object().ok_or_else(|| {
            AttError::validation(
                "invalid_system_json",
                "`data/System.json.terms` must be a JSON object",
            )
        })?;

        for sec in ["basic", "commands", "params"] {
            if let Some(arr_val) = terms_obj.get(sec)
                && !arr_val.is_null()
            {
                let arr = arr_val.as_array().ok_or_else(|| {
                    AttError::validation(
                        "invalid_system_json",
                        format!("`data/System.json.terms.{sec}` must be an array"),
                    )
                })?;
                let mut units = Vec::new();
                for (idx, item) in arr.iter().enumerate() {
                    if item.is_null() {
                        continue;
                    }
                    let text = item.as_str().ok_or_else(|| {
                        AttError::validation(
                            "invalid_system_json",
                            format!("`data/System.json.terms.{sec}[{idx}]` must be string or null"),
                        )
                    })?;
                    if text.trim().is_empty() {
                        continue;
                    }
                    collisions.register_builtin(
                        &source_file,
                        vec![
                            PhysStep::Key("terms".to_string()),
                            PhysStep::Key(sec.to_string()),
                            PhysStep::Index(idx),
                        ],
                    );
                    let unit_key = idx.to_string();
                    let source_hash = compute_source_hash(&unit_key, UnitRole::Term, text);
                    units.push(IrUnit {
                        unit_key,
                        unit_ordinal: units.len() as u32,
                        role: UnitRole::Term,
                        source_text: text.to_string(),
                        source_hash,
                        locator_json: json!({
                            "kind": "rpgm_system",
                            "file": source_file,
                            "json_pointer": format!("/terms/{sec}/{idx}"),
                            "derived_title_sync": false,
                        }),
                        protected_spans: Vec::new(),
                        initial_status: UnitStatus::Pending,
                    });
                }
                if !units.is_empty() {
                    groups.push(IrGroup {
                        group_key: format!("system:terms.{sec}"),
                        group_ordinal: groups.len() as u32,
                        kind: GroupKind::System,
                        context_note: String::new(),
                        metadata_json: json!({}),
                        units,
                    });
                }
            }
        }

        if let Some(msgs_val) = terms_obj.get("messages")
            && !msgs_val.is_null()
        {
            let msgs_obj = msgs_val.as_object().ok_or_else(|| {
                AttError::validation(
                    "invalid_system_json",
                    "`data/System.json.terms.messages` must be an object",
                )
            })?;
            let sorted_keys: BTreeMap<&str, &Value> =
                msgs_obj.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let mut units = Vec::new();
            for (key, item) in sorted_keys {
                if item.is_null() {
                    continue;
                }
                let text = item.as_str().ok_or_else(|| {
                    AttError::validation(
                        "invalid_system_json",
                        format!("`data/System.json.terms.messages.{key}` must be string or null"),
                    )
                })?;
                if text.trim().is_empty() {
                    continue;
                }
                collisions.register_builtin(
                    &source_file,
                    vec![
                        PhysStep::Key("terms".to_string()),
                        PhysStep::Key("messages".to_string()),
                        PhysStep::Key(key.to_string()),
                    ],
                );
                let escaped_key = escape_json_pointer_token(key);
                let source_hash = compute_source_hash(key, UnitRole::Message, text);
                units.push(IrUnit {
                    unit_key: key.to_string(),
                    unit_ordinal: units.len() as u32,
                    role: UnitRole::Message,
                    source_text: text.to_string(),
                    source_hash,
                    locator_json: json!({
                        "kind": "rpgm_system",
                        "file": source_file,
                        "json_pointer": format!("/terms/messages/{escaped_key}"),
                        "derived_title_sync": false,
                    }),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                });
            }
            if !units.is_empty() {
                groups.push(IrGroup {
                    group_key: "system:terms.messages".to_string(),
                    group_ordinal: groups.len() as u32,
                    kind: GroupKind::System,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units,
                });
            }
        }
    }

    for field in [
        "elements",
        "skillTypes",
        "weaponTypes",
        "armorTypes",
        "equipTypes",
    ] {
        if let Some(arr_val) = obj.get(field)
            && !arr_val.is_null()
        {
            let arr = arr_val.as_array().ok_or_else(|| {
                AttError::validation(
                    "invalid_system_json",
                    format!("`data/System.json.{field}` must be an array"),
                )
            })?;
            let mut units = Vec::new();
            for (idx, item) in arr.iter().enumerate() {
                if item.is_null() {
                    continue;
                }
                let text = item.as_str().ok_or_else(|| {
                    AttError::validation(
                        "invalid_system_json",
                        format!("`data/System.json.{field}[{idx}]` must be string or null"),
                    )
                })?;
                if text.trim().is_empty() {
                    continue;
                }
                collisions.register_builtin(
                    &source_file,
                    vec![PhysStep::Key(field.to_string()), PhysStep::Index(idx)],
                );
                let unit_key = idx.to_string();
                let source_hash = compute_source_hash(&unit_key, UnitRole::Term, text);
                units.push(IrUnit {
                    unit_key,
                    unit_ordinal: units.len() as u32,
                    role: UnitRole::Term,
                    source_text: text.to_string(),
                    source_hash,
                    locator_json: json!({
                        "kind": "rpgm_system",
                        "file": source_file,
                        "json_pointer": format!("/{field}/{idx}"),
                        "derived_title_sync": false,
                    }),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                });
            }
            if !units.is_empty() {
                groups.push(IrGroup {
                    group_key: format!("system:{field}"),
                    group_ordinal: groups.len() as u32,
                    kind: GroupKind::System,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units,
                });
            }
        }
    }

    if groups.is_empty() {
        return Ok(None);
    }

    Ok(Some(IrScope {
        scope_key: format!("rpgm:{source_file}"),
        scope_ordinal,
        title: "System".to_string(),
        source_file,
        metadata_json: json!({}),
        groups,
    }))
}

#[allow(clippy::too_many_arguments)]
pub fn extract_common_events_scope(
    root: &Value,
    scope_ordinal: u32,
    flavor: EngineFlavor,
    mv_dialogue_rules: &[CompiledMvDialogueRule],
    code_rules: &[&CompiledExtractRule],
    collisions: &mut CollisionRegistry,
    telemetry: &mut ExtractTelemetry,
) -> AttResult<Option<IrScope>> {
    let arr = root.as_array().ok_or_else(|| {
        AttError::validation(
            "invalid_rpgm_json",
            "`data/CommonEvents.json` must be a JSON array",
        )
    })?;
    let source_file = "data/CommonEvents.json".to_string();
    let mut groups = Vec::new();

    for (ce_idx, entry) in arr.iter().enumerate() {
        if entry.is_null() {
            continue;
        }
        let obj = entry.as_object().ok_or_else(|| {
            AttError::validation(
                "invalid_rpgm_json",
                format!("`{source_file}[{ce_idx}]` must be a JSON object or null"),
            )
        })?;
        let ce_name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("");
        let list = obj.get("list").and_then(Value::as_array).ok_or_else(|| {
            AttError::validation(
                "invalid_rpgm_json",
                format!("`{source_file}[{ce_idx}].list` must be an array"),
            )
        })?;

        let ctx_note = if ce_name.is_empty() {
            format!("common_event:{ce_idx}")
        } else {
            format!("common_event:{ce_idx} ({ce_name})")
        };

        let ctx = EventContext::CommonEvent {
            common_event_index: ce_idx,
        };
        let phys_prefix = vec![PhysStep::Index(ce_idx), PhysStep::Key("list".to_string())];
        extract_event_list(
            &source_file,
            list,
            &ctx,
            &ctx_note,
            &phys_prefix,
            flavor,
            mv_dialogue_rules,
            code_rules,
            collisions,
            telemetry,
            &mut groups,
        )?;
    }

    if groups.is_empty() {
        return Ok(None);
    }

    Ok(Some(IrScope {
        scope_key: format!("rpgm:{source_file}"),
        scope_ordinal,
        title: "CommonEvents".to_string(),
        source_file,
        metadata_json: json!({}),
        groups,
    }))
}

#[allow(clippy::too_many_arguments)]
pub fn extract_troops_scope(
    root: &Value,
    scope_ordinal: u32,
    flavor: EngineFlavor,
    mv_dialogue_rules: &[CompiledMvDialogueRule],
    code_rules: &[&CompiledExtractRule],
    collisions: &mut CollisionRegistry,
    telemetry: &mut ExtractTelemetry,
) -> AttResult<Option<IrScope>> {
    let arr = root.as_array().ok_or_else(|| {
        AttError::validation(
            "invalid_rpgm_json",
            "`data/Troops.json` must be a JSON array",
        )
    })?;
    let source_file = "data/Troops.json".to_string();
    let mut groups = Vec::new();

    for (troop_idx, entry) in arr.iter().enumerate() {
        if entry.is_null() {
            continue;
        }
        let obj = entry.as_object().ok_or_else(|| {
            AttError::validation(
                "invalid_rpgm_json",
                format!("`{source_file}[{troop_idx}]` must be a JSON object or null"),
            )
        })?;
        let pages = obj.get("pages").and_then(Value::as_array).ok_or_else(|| {
            AttError::validation(
                "invalid_rpgm_json",
                format!("`{source_file}[{troop_idx}].pages` must be an array"),
            )
        })?;

        for (page_idx, page) in pages.iter().enumerate() {
            let page_obj = page.as_object().ok_or_else(|| {
                AttError::validation(
                    "invalid_rpgm_json",
                    format!("`{source_file}[{troop_idx}].pages[{page_idx}]` must be an object"),
                )
            })?;
            let list = page_obj
                .get("list")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AttError::validation(
                        "invalid_rpgm_json",
                        format!(
                            "`{source_file}[{troop_idx}].pages[{page_idx}].list` must be an array"
                        ),
                    )
                })?;

            let ctx = EventContext::Troop {
                troop_index: troop_idx,
                page_index: page_idx,
            };
            let ctx_note = format!("troop:{troop_idx} page:{page_idx}");
            let phys_prefix = vec![
                PhysStep::Index(troop_idx),
                PhysStep::Key("pages".to_string()),
                PhysStep::Index(page_idx),
                PhysStep::Key("list".to_string()),
            ];
            extract_event_list(
                &source_file,
                list,
                &ctx,
                &ctx_note,
                &phys_prefix,
                flavor,
                mv_dialogue_rules,
                code_rules,
                collisions,
                telemetry,
                &mut groups,
            )?;
        }
    }

    if groups.is_empty() {
        return Ok(None);
    }

    Ok(Some(IrScope {
        scope_key: format!("rpgm:{source_file}"),
        scope_ordinal,
        title: "Troops".to_string(),
        source_file,
        metadata_json: json!({}),
        groups,
    }))
}

#[allow(clippy::too_many_arguments)]
pub fn extract_map_scope(
    file_name: &str,
    map_id: u32,
    digits: &str,
    map_name_from_infos: Option<&str>,
    root: &Value,
    scope_ordinal: u32,
    flavor: EngineFlavor,
    mv_dialogue_rules: &[CompiledMvDialogueRule],
    code_rules: &[&CompiledExtractRule],
    map_file_rules: &[&CompiledExtractRule],
    collisions: &mut CollisionRegistry,
    telemetry: &mut ExtractTelemetry,
) -> AttResult<Option<IrScope>> {
    let obj = root.as_object().ok_or_else(|| {
        AttError::validation(
            "invalid_rpgm_json",
            format!("`data/{file_name}` must be a JSON object"),
        )
    })?;
    let source_file = format!("data/{file_name}");
    let mut groups = Vec::new();

    if let Some(display_name) = extract_optional_string(obj, "displayName", &source_file)? {
        collisions.register_builtin(&source_file, vec![PhysStep::Key("displayName".to_string())]);
        let unit_key = "displayName".to_string();
        let source_hash = compute_source_hash(&unit_key, UnitRole::Title, &display_name);
        groups.push(IrGroup {
            group_key: "map:displayName".to_string(),
            group_ordinal: groups.len() as u32,
            kind: GroupKind::Ui,
            context_note: String::new(),
            metadata_json: json!({}),
            units: vec![IrUnit {
                unit_key,
                unit_ordinal: 0,
                role: UnitRole::Title,
                source_text: display_name,
                source_hash,
                locator_json: json!({
                    "kind": "rpgm_map_display",
                    "file": source_file,
                    "json_pointer": "/displayName",
                }),
                protected_spans: Vec::new(),
                initial_status: UnitStatus::Pending,
            }],
        });
    }

    if let Some(events_val) = obj.get("events")
        && !events_val.is_null()
    {
        let events = events_val.as_array().ok_or_else(|| {
            AttError::validation(
                "invalid_rpgm_json",
                format!("`{source_file}.events` must be an array"),
            )
        })?;
        let mut seen_event_ids: HashSet<usize> = HashSet::new();
        for (ev_idx, ev_val) in events.iter().enumerate() {
            if ev_val.is_null() {
                continue;
            }
            let ev_obj = ev_val.as_object().ok_or_else(|| {
                AttError::validation(
                    "invalid_rpgm_json",
                    format!("`{source_file}.events[{ev_idx}]` must be an object or null"),
                )
            })?;
            let event_id = match ev_obj.get("id") {
                None | Some(Value::Null) => ev_idx,
                Some(v) => {
                    let raw_id = v.as_u64().ok_or_else(|| {
                        AttError::validation(
                            "invalid_rpgm_json",
                            format!(
                                "`{source_file}.events[{ev_idx}].id` must be a non-negative integer"
                            ),
                        )
                    })?;
                    usize::try_from(raw_id).map_err(|_| {
                        AttError::validation(
                            "invalid_rpgm_json",
                            format!("`{source_file}.events[{ev_idx}].id` out of range: {raw_id}"),
                        )
                    })?
                }
            };
            if !seen_event_ids.insert(event_id) {
                return Err(AttError::validation(
                    "invalid_rpgm_json",
                    format!("`{source_file}.events[{ev_idx}]` has duplicate event id {event_id}"),
                ));
            }
            let ev_name = ev_obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("");
            let pages = ev_obj
                .get("pages")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AttError::validation(
                        "invalid_rpgm_json",
                        format!("`{source_file}.events[{ev_idx}].pages` must be an array"),
                    )
                })?;

            for (page_idx, page_val) in pages.iter().enumerate() {
                let page_obj = page_val.as_object().ok_or_else(|| {
                    AttError::validation(
                        "invalid_rpgm_json",
                        format!(
                            "`{source_file}.events[{ev_idx}].pages[{page_idx}]` must be an object"
                        ),
                    )
                })?;
                let list = page_obj
                    .get("list")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_rpgm_json",
                            format!(
                                "`{source_file}.events[{ev_idx}].pages[{page_idx}].list` must be an array"
                            ),
                        )
                    })?;

                let ctx = EventContext::MapEvent {
                    event_index: ev_idx,
                    event_id,
                    page_index: page_idx,
                };
                let ctx_note = if ev_name.is_empty() {
                    format!("event:{event_id} page:{page_idx}")
                } else {
                    format!("event:{event_id} ({ev_name}) page:{page_idx}")
                };
                let phys_prefix = vec![
                    PhysStep::Key("events".to_string()),
                    PhysStep::Index(ev_idx),
                    PhysStep::Key("pages".to_string()),
                    PhysStep::Index(page_idx),
                    PhysStep::Key("list".to_string()),
                ];
                extract_event_list(
                    &source_file,
                    list,
                    &ctx,
                    &ctx_note,
                    &phys_prefix,
                    flavor,
                    mv_dialogue_rules,
                    code_rules,
                    collisions,
                    telemetry,
                    &mut groups,
                )?;
            }
        }
    }

    // 对当前地图应用 `Map*.json` 文件规则
    for rule in map_file_rules {
        super::apply_file_rule_to_groups(
            rule,
            root,
            &source_file,
            flavor,
            collisions,
            telemetry,
            &mut groups,
        )?;
    }

    if groups.is_empty() {
        return Ok(None);
    }

    let title = match map_name_from_infos {
        Some(name) if !name.trim().is_empty() => format!("Map{digits}: {name}"),
        _ => format!("Map{digits}"),
    };

    Ok(Some(IrScope {
        scope_key: format!("rpgm:{source_file}"),
        scope_ordinal,
        title,
        source_file,
        metadata_json: json!({ "map_id": map_id }),
        groups,
    }))
}

pub fn load_map_names(map_infos: Option<&Value>) -> AttResult<HashMap<u32, String>> {
    let Some(val) = map_infos else {
        return Ok(HashMap::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        AttError::validation(
            "invalid_rpgm_json",
            "`data/MapInfos.json` must be a JSON array",
        )
    })?;
    let mut names = HashMap::new();
    for item in arr {
        if item.is_null() {
            continue;
        }
        let Some(obj) = item.as_object() else {
            continue;
        };
        if let Some(id) = obj.get("id").and_then(Value::as_u64)
            && let Some(name) = obj.get("name").and_then(Value::as_str)
            && !name.trim().is_empty()
            && let Ok(id_u32) = u32::try_from(id)
        {
            names.insert(id_u32, name.to_string());
        }
    }
    Ok(names)
}

pub fn write_back_array_db(
    file_name: &str,
    root: &mut Value,
    units: &[&ResolvedUnit],
    rule_mutations: &[RuleWriteBackMutation],
) -> AttResult<usize> {
    let arr = root.as_array_mut().ok_or_else(|| {
        AttError::validation(
            "write_back_source_mismatch",
            format!("`data/{file_name}` must be a JSON array"),
        )
    })?;
    let mut written = 0usize;
    for u in units {
        let entry_idx = u
            .locator_json
            .get("entry_index")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                AttError::validation(
                    "invalid_locator",
                    format!("unit {} missing `entry_index`", u.unit_id),
                )
            })? as usize;
        let field = u
            .locator_json
            .get("field")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AttError::validation(
                    "invalid_locator",
                    format!("unit {} missing `field`", u.unit_id),
                )
            })?;
        let obj = arr
            .get_mut(entry_idx)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!("`data/{file_name}[{entry_idx}]` is not an object"),
                )
            })?;
        let actual_text = obj.get(field).and_then(Value::as_str);
        if actual_text != Some(u.source_text.as_str()) {
            return Err(AttError::validation(
                "write_back_source_mismatch",
                format!(
                    "`data/{file_name}[{entry_idx}].{field}` source text mismatch; re-run `att extract`"
                ),
            ));
        }
        obj.insert(field.to_string(), Value::String(u.final_text.clone()));
        written += 1;
    }
    if !rule_mutations.is_empty() {
        super::rules::apply_rule_mutations_to_value(
            root,
            rule_mutations,
            &format!("data/{file_name}"),
        )?;
        written += rule_mutations.len();
    }
    Ok(written)
}

pub fn write_back_system_json(
    root: &mut Value,
    units: &[&ResolvedUnit],
    rule_mutations: &[RuleWriteBackMutation],
) -> AttResult<(usize, Option<String>)> {
    let mut written = 0usize;
    let mut synced_title: Option<String> = None;

    for u in units {
        let ptr = u
            .locator_json
            .get("json_pointer")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AttError::validation(
                    "invalid_locator",
                    format!("unit {} missing `json_pointer`", u.unit_id),
                )
            })?;
        let slot = root.pointer_mut(ptr).ok_or_else(|| {
            AttError::validation(
                "write_back_source_mismatch",
                format!("`data/System.json` missing JSON pointer `{ptr}`"),
            )
        })?;
        if slot.as_str() != Some(u.source_text.as_str()) {
            return Err(AttError::validation(
                "write_back_source_mismatch",
                format!(
                    "`data/System.json` pointer `{ptr}` source text mismatch; re-run `att extract`"
                ),
            ));
        }
        *slot = Value::String(u.final_text.clone());
        written += 1;

        if u.locator_json
            .get("derived_title_sync")
            .and_then(Value::as_bool)
            == Some(true)
            && matches!(u.status, UnitStatus::Translated | UnitStatus::Patched)
        {
            synced_title = Some(u.final_text.clone());
        }
    }

    if !rule_mutations.is_empty() {
        super::rules::apply_rule_mutations_to_value(root, rule_mutations, "data/System.json")?;
        written += rule_mutations.len();
    }

    Ok((written, synced_title))
}

pub fn write_back_common_events(
    root: &mut Value,
    units: &[&ResolvedUnit],
    rule_mutations: &[RuleWriteBackMutation],
    flavor: EngineFlavor,
) -> AttResult<usize> {
    let mut written = 0usize;
    if !rule_mutations.is_empty() {
        super::rules::apply_rule_mutations_to_value(
            root,
            rule_mutations,
            "data/CommonEvents.json",
        )?;
        written += rule_mutations.len();
    }

    let mut by_ce: BTreeMap<usize, Vec<&ResolvedUnit>> = BTreeMap::new();
    for u in units {
        let ce_idx = u
            .locator_json
            .get("common_event_index")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                AttError::validation(
                    "invalid_locator",
                    format!("unit {} missing `common_event_index`", u.unit_id),
                )
            })? as usize;
        by_ce.entry(ce_idx).or_default().push(*u);
    }

    if !by_ce.is_empty() {
        let arr = root.as_array_mut().ok_or_else(|| {
            AttError::validation(
                "write_back_source_mismatch",
                "`data/CommonEvents.json` must be a JSON array",
            )
        })?;
        for (ce_idx, ce_units) in by_ce {
            let list = arr
                .get_mut(ce_idx)
                .and_then(Value::as_object_mut)
                .and_then(|o| o.get_mut("list"))
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    AttError::validation(
                        "write_back_source_mismatch",
                        format!("`data/CommonEvents.json[{ce_idx}].list` not found"),
                    )
                })?;
            written += write_back_event_list(
                list,
                &ce_units,
                flavor,
                &format!("data/CommonEvents.json[{ce_idx}]"),
            )?;
        }
    }

    Ok(written)
}

pub fn write_back_troops(
    root: &mut Value,
    units: &[&ResolvedUnit],
    rule_mutations: &[RuleWriteBackMutation],
    flavor: EngineFlavor,
) -> AttResult<usize> {
    let mut written = 0usize;
    if !rule_mutations.is_empty() {
        super::rules::apply_rule_mutations_to_value(root, rule_mutations, "data/Troops.json")?;
        written += rule_mutations.len();
    }

    let mut by_page: BTreeMap<(usize, usize), Vec<&ResolvedUnit>> = BTreeMap::new();
    for u in units {
        let troop_idx = u
            .locator_json
            .get("troop_index")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                AttError::validation(
                    "invalid_locator",
                    format!("unit {} missing `troop_index`", u.unit_id),
                )
            })? as usize;
        let page_idx = u
            .locator_json
            .get("page_index")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                AttError::validation(
                    "invalid_locator",
                    format!("unit {} missing `page_index`", u.unit_id),
                )
            })? as usize;
        by_page.entry((troop_idx, page_idx)).or_default().push(*u);
    }

    if !by_page.is_empty() {
        let arr = root.as_array_mut().ok_or_else(|| {
            AttError::validation(
                "write_back_source_mismatch",
                "`data/Troops.json` must be a JSON array",
            )
        })?;
        for ((troop_idx, page_idx), page_units) in by_page {
            let list = arr
                .get_mut(troop_idx)
                .and_then(Value::as_object_mut)
                .and_then(|o| o.get_mut("pages"))
                .and_then(Value::as_array_mut)
                .and_then(|pages| pages.get_mut(page_idx))
                .and_then(Value::as_object_mut)
                .and_then(|p| p.get_mut("list"))
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    AttError::validation(
                        "write_back_source_mismatch",
                        format!("`data/Troops.json[{troop_idx}].pages[{page_idx}].list` not found"),
                    )
                })?;
            written += write_back_event_list(
                list,
                &page_units,
                flavor,
                &format!("data/Troops.json[{troop_idx}].pages[{page_idx}]"),
            )?;
        }
    }

    Ok(written)
}

pub fn write_back_map_json(
    file_name: &str,
    root: &mut Value,
    units: &[&ResolvedUnit],
    rule_mutations: &[RuleWriteBackMutation],
    flavor: EngineFlavor,
) -> AttResult<usize> {
    let mut written = 0usize;
    if !rule_mutations.is_empty() {
        super::rules::apply_rule_mutations_to_value(
            root,
            rule_mutations,
            &format!("data/{file_name}"),
        )?;
        written += rule_mutations.len();
    }

    let mut by_ev_page: BTreeMap<(usize, usize), Vec<&ResolvedUnit>> = BTreeMap::new();

    for u in units {
        let loc_kind = u.locator_json.get("kind").and_then(Value::as_str);
        if loc_kind == Some("rpgm_map_display") {
            let ptr = u
                .locator_json
                .get("json_pointer")
                .and_then(Value::as_str)
                .unwrap_or("/displayName");
            let slot = root.pointer_mut(ptr).ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!("`data/{file_name}` missing `{ptr}`"),
                )
            })?;
            if slot.as_str() != Some(u.source_text.as_str()) {
                return Err(AttError::validation(
                    "write_back_source_mismatch",
                    format!(
                        "`data/{file_name}` `{ptr}` source text mismatch; re-run `att extract`"
                    ),
                ));
            }
            *slot = Value::String(u.final_text.clone());
            written += 1;
        } else {
            let ev_idx = u
                .locator_json
                .get("event_index")
                .or_else(|| u.locator_json.get("event_id"))
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    AttError::validation(
                        "invalid_locator",
                        format!("unit {} missing `event_id`", u.unit_id),
                    )
                })? as usize;
            let page_idx = u
                .locator_json
                .get("page_index")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    AttError::validation(
                        "invalid_locator",
                        format!("unit {} missing `page_index`", u.unit_id),
                    )
                })? as usize;
            by_ev_page.entry((ev_idx, page_idx)).or_default().push(*u);
        }
    }

    if !by_ev_page.is_empty() {
        let events = root
            .as_object_mut()
            .and_then(|o| o.get_mut("events"))
            .and_then(Value::as_array_mut)
            .ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!("`data/{file_name}.events` not found"),
                )
            })?;

        for ((ev_idx_or_id, page_idx), ev_units) in by_ev_page {
            // 若包含 `event_index` 则优先按精确索引定位，否则回退为按 `id` 查找
            let has_explicit_idx = ev_units[0].locator_json.get("event_index").is_some();
            let ev_obj = if has_explicit_idx {
                events.get_mut(ev_idx_or_id).and_then(Value::as_object_mut)
            } else {
                events.iter_mut().find_map(|v| {
                    v.as_object_mut().filter(|o| {
                        o.get("id").and_then(Value::as_u64) == Some(ev_idx_or_id as u64)
                    })
                })
            }
            .ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!("`data/{file_name}` missing event {ev_idx_or_id}"),
                )
            })?;

            if let Some(expected_ev_id) = ev_units[0]
                .locator_json
                .get("event_id")
                .and_then(Value::as_u64)
                && let Some(actual_ev_id) = ev_obj.get("id").and_then(Value::as_u64)
                && actual_ev_id != expected_ev_id
            {
                return Err(AttError::validation(
                    "write_back_source_mismatch",
                    format!(
                        "`data/{file_name}` events[{ev_idx_or_id}] event id mismatch: expected {expected_ev_id}, found {actual_ev_id}"
                    ),
                ));
            }

            let list = ev_obj
                .get_mut("pages")
                .and_then(Value::as_array_mut)
                .and_then(|pages| pages.get_mut(page_idx))
                .and_then(Value::as_object_mut)
                .and_then(|p| p.get_mut("list"))
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    AttError::validation(
                        "write_back_source_mismatch",
                        format!(
                            "`data/{file_name}` missing event {ev_idx_or_id} page {page_idx} list"
                        ),
                    )
                })?;

            written += write_back_event_list(
                list,
                &ev_units,
                flavor,
                &format!("data/{file_name} event {ev_idx_or_id} page {page_idx}"),
            )?;
        }
    }

    Ok(written)
}

fn escape_json_pointer_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}
