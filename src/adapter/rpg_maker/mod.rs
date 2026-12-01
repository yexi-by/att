pub mod database;
pub mod events;
pub mod rules;
pub mod title_sync;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde_json::{Map, Value, json};

use crate::adapter::{
    AdapterWarning, ExtractContext, ExtractOutput, FormatAdapter, WriteBackInput, WriteBackReport,
    atomic_write_bytes, validate_isolated_target_root,
};
use crate::error::{AttError, AttResult};
use crate::ir::{
    EngineFlavor, IrGroup, IrScope, IrUnit, ResolvedUnit, UnitStatus, compute_source_hash,
};

use database::{
    EXTRACTABLE_ARRAY_DB_FILES, extract_array_db_scope, extract_common_events_scope,
    extract_map_scope, extract_system_scope, extract_troops_scope, load_map_names,
    parse_canonical_map_id, write_back_array_db, write_back_common_events, write_back_map_json,
    write_back_system_json, write_back_troops,
};
use rules::{
    CollisionRegistry, CompiledExtractRule, ExtractTelemetry, PhysStep, ResolvedStep,
    RpgMakerAdapterConfig, RuleSelector, RuleWriteBackMutation, apply_rule_mutations_to_value,
    evaluate_compiled_rule, exact_data_file_path, format_resolved_steps_id,
    infer_file_rule_control_contract, write_control_contract_to_locator,
};
use title_sync::{apply_title_sync_plan, plan_title_sync, verify_synced_title};

pub struct RpgMakerAdapter;

#[derive(Debug, Clone)]
pub struct RpgmLayout {
    pub game_root: PathBuf,
    pub content_root: PathBuf,
    pub data_dir: PathBuf,
    pub plugins_js: Option<PathBuf>,
    pub flavor: EngineFlavor,
}

#[derive(Debug, Clone)]
pub struct ParsedPluginsJs {
    pub prefix: String,
    pub suffix: String,
    pub plugins: Vec<Value>,
}

pub fn probe_rpgm_layout(source_root: &Path, flavor: EngineFlavor) -> AttResult<RpgmLayout> {
    if !source_root.exists() {
        return Err(AttError::fatal(
            "source_not_found",
            format!("source_root does not exist: {}", source_root.display()),
        ));
    }
    if !source_root.is_dir() {
        return Err(AttError::validation(
            "invalid_source_root",
            format!("source_root must be a directory: {}", source_root.display()),
        ));
    }

    let canon_source = fs::canonicalize(source_root)?;
    let content_root = match flavor {
        EngineFlavor::Mv => {
            let www = source_root.join("www");
            let www_data = www.join("data");
            if www_data.is_dir() {
                let canon_www_data = fs::canonicalize(&www_data)?;
                if !canon_www_data.starts_with(&canon_source) {
                    return Err(AttError::validation(
                        "invalid_rpgm_layout",
                        "MV `www/data` symlink escapes source_root",
                    ));
                }
                www
            } else {
                let data = source_root.join("data");
                if data.is_dir() {
                    let canon_data = fs::canonicalize(&data)?;
                    if !canon_data.starts_with(&canon_source) {
                        return Err(AttError::validation(
                            "invalid_rpgm_layout",
                            "MV `data` symlink escapes source_root",
                        ));
                    }
                    source_root.to_path_buf()
                } else {
                    return Err(AttError::validation(
                        "invalid_rpgm_layout",
                        format!(
                            "MV source_root `{}` missing `www/data` and `data` directories",
                            source_root.display()
                        ),
                    ));
                }
            }
        }
        EngineFlavor::Mz => {
            let data = source_root.join("data");
            if !data.is_dir() {
                return Err(AttError::validation(
                    "invalid_rpgm_layout",
                    format!(
                        "MZ source_root `{}` missing `data` directory (MZ never descends into `www/`)",
                        source_root.display()
                    ),
                ));
            }
            let canon_data = fs::canonicalize(&data)?;
            if !canon_data.starts_with(&canon_source) {
                return Err(AttError::validation(
                    "invalid_rpgm_layout",
                    "MZ `data` symlink escapes source_root",
                ));
            }
            source_root.to_path_buf()
        }
    };

    let data_dir = content_root.join("data");
    let sys_path = exact_data_file_path(&data_dir, "System.json")?.ok_or_else(|| {
        AttError::validation(
            "missing_system_json",
            format!(
                "missing required `data/System.json` in `{}`",
                data_dir.display()
            ),
        )
    })?;
    let sys_val = read_rpgm_json(&sys_path, "data/System.json")?;
    if !sys_val.is_object() {
        return Err(AttError::validation(
            "invalid_system_json",
            "`data/System.json` must be a JSON object",
        ));
    }

    let plugins_candidate = content_root.join("js").join("plugins.js");
    let plugins_js = if plugins_candidate.is_file() {
        Some(plugins_candidate)
    } else {
        None
    };

    Ok(RpgmLayout {
        game_root: source_root.to_path_buf(),
        content_root,
        data_dir,
        plugins_js,
        flavor,
    })
}

pub fn read_rpgm_json(path: &Path, label: &str) -> AttResult<Value> {
    let bytes = fs::read(path)?;
    let s = std::str::from_utf8(&bytes).map_err(|err| {
        AttError::validation(
            "invalid_rpgm_json",
            format!("`{label}` is not valid UTF-8: {err}"),
        )
    })?;
    let stripped = s.strip_prefix('\u{FEFF}').unwrap_or(s);
    serde_json::from_str(stripped).map_err(|err| {
        AttError::validation(
            "invalid_rpgm_json",
            format!("`{label}` is not valid JSON: {err}"),
        )
    })
}

pub fn parse_plugins_js(path: &Path) -> AttResult<ParsedPluginsJs> {
    let bytes = fs::read(path)?;
    let raw = std::str::from_utf8(&bytes).map_err(|err| {
        AttError::validation(
            "invalid_plugins_js",
            format!("`js/plugins.js` is not valid UTF-8: {err}"),
        )
    })?;
    let no_bom = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    parse_plugins_js_str(no_bom)
}

pub fn parse_plugins_js_str(text: &str) -> AttResult<ParsedPluginsJs> {
    let after_ident = find_var_plugins_decl(text).ok_or_else(|| {
        AttError::validation(
            "invalid_plugins_js",
            "`js/plugins.js` missing `var $plugins` declaration",
        )
    })?;
    let eq_pos = skip_js_trivia(text, after_ident);
    if text.as_bytes().get(eq_pos) != Some(&b'=') {
        return Err(AttError::validation(
            "invalid_plugins_js",
            "`js/plugins.js` missing `=` after `var $plugins`",
        ));
    }
    let arr_start = skip_js_trivia(text, eq_pos + 1);
    if text.as_bytes().get(arr_start) != Some(&b'[') {
        return Err(AttError::validation(
            "invalid_plugins_js",
            "`js/plugins.js` missing JSON array `[`",
        ));
    }

    // 在跳过 JSON 字符串字面量的前提下查找配对的右括号 `]`
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut arr_end: Option<usize> = None;
    let mut i = arr_start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        arr_end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }

    let arr_end = arr_end.ok_or_else(|| {
        AttError::validation(
            "invalid_plugins_js",
            "`js/plugins.js` has unclosed `$plugins` JSON array",
        )
    })?;

    let prefix = text[..arr_start].to_string();
    let json_slice = &text[arr_start..=arr_end];
    let suffix = text[arr_end + 1..].to_string();

    let plugins: Vec<Value> = serde_json::from_str(json_slice).map_err(|err| {
        AttError::validation(
            "invalid_plugins_js",
            format!("`js/plugins.js` contains invalid JSON array: {err}"),
        )
    })?;

    for (idx, p) in plugins.iter().enumerate() {
        let obj = p.as_object().ok_or_else(|| {
            AttError::validation(
                "invalid_plugins_js",
                format!("`js/plugins.js` entry [{idx}] must be an object"),
            )
        })?;
        // 允许已禁用或未命中规则的插件条目缺失或非对象 `parameters`，
        // 仅在提取/写回命中启用插件时强校验 `parameters` 为对象。
        if !obj.get("name").is_some_and(Value::is_string)
            || !obj.get("status").is_some_and(Value::is_boolean)
        {
            return Err(AttError::validation(
                "invalid_plugins_js",
                format!("`js/plugins.js` entry [{idx}] missing required `name`/`status`"),
            ));
        }
    }

    Ok(ParsedPluginsJs {
        prefix,
        suffix,
        plugins,
    })
}

fn is_js_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn skip_js_trivia(text: &str, mut i: usize) -> usize {
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("//") {
            if let Some(nl) = rest.find('\n') {
                i += nl + 1;
            } else {
                return text.len();
            }
        } else if let Some(after_open) = rest.strip_prefix("/*") {
            if let Some(end_rel) = after_open.find("*/") {
                i += 2 + end_rel + 2;
            } else {
                return text.len();
            }
        } else if let Some(ch) = rest.chars().next()
            && ch.is_whitespace()
        {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    i
}

fn skip_js_string(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let quote = bytes[start];
    let mut i = start + 1;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if esc {
            esc = false;
        } else if b == b'\\' {
            esc = true;
        } else if b == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn find_var_plugins_decl(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &text[i..];
        if rest.starts_with("//") {
            let nl = rest.find('\n')?;
            i += nl + 1;
            continue;
        }
        if let Some(after_open) = rest.strip_prefix("/*") {
            let end_rel = after_open.find("*/")?;
            i += 2 + end_rel + 2;
            continue;
        }
        let b = bytes[i];
        if b == b'"' || b == b'\'' || b == b'`' {
            i = skip_js_string(text, i);
            continue;
        }
        if rest.starts_with("var") {
            let left_ok = i == 0
                || !text[..i]
                    .chars()
                    .next_back()
                    .is_some_and(is_js_ident_continue);
            let after_var = i + 3;
            let right_var_ok = after_var < text.len()
                && !text[after_var..]
                    .chars()
                    .next()
                    .is_some_and(is_js_ident_continue);
            if left_ok && right_var_ok {
                let ident_pos = skip_js_trivia(text, after_var);
                if text[ident_pos..].starts_with("$plugins") {
                    let after_ident = ident_pos + "$plugins".len();
                    let right_ident_ok = !text[after_ident..]
                        .chars()
                        .next()
                        .is_some_and(is_js_ident_continue);
                    if right_ident_ok {
                        return Some(after_ident);
                    }
                }
            }
            i = after_var;
            continue;
        }
        i += rest.chars().next().map_or(1, char::len_utf8);
    }
    None
}

impl FormatAdapter for RpgMakerAdapter {
    fn name(&self) -> &'static str {
        "rpg_maker"
    }

    fn extract(&self, ctx: &ExtractContext<'_>) -> AttResult<ExtractOutput> {
        let flavor = ctx.engine_flavor.ok_or_else(|| {
            AttError::validation(
                "missing_flavor",
                "`engine_flavor` (`mv` or `mz`) is required for `rpg_maker` adapter",
            )
        })?;

        let layout = probe_rpgm_layout(ctx.source_root, flavor)?;
        let adapter_cfg = RpgMakerAdapterConfig::parse_json(ctx.adapter_config_json)?;
        let mv_dialogue_rules = match (&adapter_cfg.mv_dialogue, flavor) {
            (Some(mv), EngineFlavor::Mv) => mv.compile_rules()?,
            (Some(mv), EngineFlavor::Mz) if !mv.rule.is_empty() => {
                return Err(AttError::validation(
                    "dialogue_rules_not_supported",
                    "`mv-dialogue.toml` rules are only supported for RPG Maker MV",
                ));
            }
            _ => Vec::new(),
        };

        let compiled_extract_rules = match ctx.extract_rules_json {
            Some(val) => rules::ExtractRules::from_json_value(val)?.compile_rules()?,
            None => Vec::new(),
        };

        let mut exact_file_rules: BTreeMap<String, Vec<&CompiledExtractRule>> = BTreeMap::new();
        let mut map_glob_rules: Vec<&CompiledExtractRule> = Vec::new();
        let mut plugin_rules: Vec<&CompiledExtractRule> = Vec::new();
        let mut code_rules: Vec<&CompiledExtractRule> = Vec::new();

        for r in &compiled_extract_rules {
            match &r.selector {
                RuleSelector::File {
                    file,
                    is_map_glob: true,
                } => {
                    let _ = file;
                    map_glob_rules.push(r);
                }
                RuleSelector::File {
                    file,
                    is_map_glob: false,
                } => {
                    exact_file_rules.entry(file.clone()).or_default().push(r);
                }
                RuleSelector::Plugin { .. } => plugin_rules.push(r),
                RuleSelector::Code { .. } => code_rules.push(r),
            }
        }

        let mut collisions = CollisionRegistry::default();
        let mut telemetry =
            ExtractTelemetry::new(compiled_extract_rules.len(), mv_dialogue_rules.len());
        let mut scopes: Vec<IrScope> = Vec::new();

        // 1. 8 个标准可提取数组数据库文件
        for file_name in EXTRACTABLE_ARRAY_DB_FILES {
            if let Some(path) = exact_data_file_path(&layout.data_dir, file_name)? {
                let source_file = format!("data/{file_name}");
                let root = read_rpgm_json(&path, &source_file)?;
                let ord = scopes.len() as u32;
                if let Some(mut scope) =
                    extract_array_db_scope(file_name, &root, ord, &mut collisions)?
                {
                    if let Some(rules) = exact_file_rules.remove(file_name) {
                        for r in rules {
                            apply_file_rule_to_groups(
                                r,
                                &root,
                                &source_file,
                                flavor,
                                &mut collisions,
                                &mut telemetry,
                                &mut scope.groups,
                            )?;
                        }
                    }
                    scopes.push(scope);
                } else if let Some(rules) = exact_file_rules.remove(file_name) {
                    let mut groups = Vec::new();
                    for r in rules {
                        apply_file_rule_to_groups(
                            r,
                            &root,
                            &source_file,
                            flavor,
                            &mut collisions,
                            &mut telemetry,
                            &mut groups,
                        )?;
                    }
                    if !groups.is_empty() {
                        scopes.push(IrScope {
                            scope_key: format!("rpgm:{source_file}"),
                            scope_ordinal: ord,
                            title: file_name.trim_end_matches(".json").to_string(),
                            source_file,
                            metadata_json: json!({}),
                            groups,
                        });
                    }
                }
            }
        }

        // 2. 处理 System.json
        {
            let sys_path =
                exact_data_file_path(&layout.data_dir, "System.json")?.ok_or_else(|| {
                    AttError::validation("missing_system_json", "missing `data/System.json`")
                })?;
            let sys_root = read_rpgm_json(&sys_path, "data/System.json")?;
            let ord = scopes.len() as u32;
            let mut scope_opt = extract_system_scope(&sys_root, ord, &mut collisions)?;
            if let Some(rules) = exact_file_rules.remove("System.json") {
                let mut groups = scope_opt
                    .as_mut()
                    .map_or_else(Vec::new, |s| std::mem::take(&mut s.groups));
                for r in rules {
                    apply_file_rule_to_groups(
                        r,
                        &sys_root,
                        "data/System.json",
                        flavor,
                        &mut collisions,
                        &mut telemetry,
                        &mut groups,
                    )?;
                }
                if !groups.is_empty() {
                    if let Some(ref mut s) = scope_opt {
                        s.groups = groups;
                    } else {
                        scope_opt = Some(IrScope {
                            scope_key: "rpgm:data/System.json".to_string(),
                            scope_ordinal: ord,
                            title: "System".to_string(),
                            source_file: "data/System.json".to_string(),
                            metadata_json: json!({}),
                            groups,
                        });
                    }
                }
            }
            if let Some(s) = scope_opt {
                scopes.push(s);
            }
        }

        // 3. 处理 CommonEvents.json
        if let Some(ce_path) = exact_data_file_path(&layout.data_dir, "CommonEvents.json")? {
            let ce_root = read_rpgm_json(&ce_path, "data/CommonEvents.json")?;
            let ord = scopes.len() as u32;
            let mut scope_opt = extract_common_events_scope(
                &ce_root,
                ord,
                flavor,
                &mv_dialogue_rules,
                &code_rules,
                &mut collisions,
                &mut telemetry,
            )?;
            if let Some(rules) = exact_file_rules.remove("CommonEvents.json") {
                let mut groups = scope_opt
                    .as_mut()
                    .map_or_else(Vec::new, |s| std::mem::take(&mut s.groups));
                for r in rules {
                    apply_file_rule_to_groups(
                        r,
                        &ce_root,
                        "data/CommonEvents.json",
                        flavor,
                        &mut collisions,
                        &mut telemetry,
                        &mut groups,
                    )?;
                }
                if !groups.is_empty() {
                    if let Some(ref mut s) = scope_opt {
                        s.groups = groups;
                    } else {
                        scope_opt = Some(IrScope {
                            scope_key: "rpgm:data/CommonEvents.json".to_string(),
                            scope_ordinal: ord,
                            title: "CommonEvents".to_string(),
                            source_file: "data/CommonEvents.json".to_string(),
                            metadata_json: json!({}),
                            groups,
                        });
                    }
                }
            }
            if let Some(s) = scope_opt {
                scopes.push(s);
            }
        }

        // 4. 处理 Troops.json
        if let Some(tr_path) = exact_data_file_path(&layout.data_dir, "Troops.json")? {
            let tr_root = read_rpgm_json(&tr_path, "data/Troops.json")?;
            let ord = scopes.len() as u32;
            let mut scope_opt = extract_troops_scope(
                &tr_root,
                ord,
                flavor,
                &mv_dialogue_rules,
                &code_rules,
                &mut collisions,
                &mut telemetry,
            )?;
            if let Some(rules) = exact_file_rules.remove("Troops.json") {
                let mut groups = scope_opt
                    .as_mut()
                    .map_or_else(Vec::new, |s| std::mem::take(&mut s.groups));
                for r in rules {
                    apply_file_rule_to_groups(
                        r,
                        &tr_root,
                        "data/Troops.json",
                        flavor,
                        &mut collisions,
                        &mut telemetry,
                        &mut groups,
                    )?;
                }
                if !groups.is_empty() {
                    if let Some(ref mut s) = scope_opt {
                        s.groups = groups;
                    } else {
                        scope_opt = Some(IrScope {
                            scope_key: "rpgm:data/Troops.json".to_string(),
                            scope_ordinal: ord,
                            title: "Troops".to_string(),
                            source_file: "data/Troops.json".to_string(),
                            metadata_json: json!({}),
                            groups,
                        });
                    }
                }
            }
            if let Some(s) = scope_opt {
                scopes.push(s);
            }
        }

        // 加载 MapInfos.json 获取规范地图标题（3 个只读数据库文件：MapInfos、Animations、Tilesets）
        let map_infos_val = match exact_data_file_path(&layout.data_dir, "MapInfos.json")? {
            Some(p) => Some(read_rpgm_json(&p, "data/MapInfos.json")?),
            None => None,
        };
        let map_names = load_map_names(map_infos_val.as_ref())?;

        // 5. 按 map_id 升序处理规范的 MapNNN.json
        let mut canonical_maps: Vec<(u32, String, String, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&layout.data_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            // 忽略 data/ 下的非 .json 文件（如 Quests.txt）
            if !name.ends_with(".json") {
                continue;
            }
            if let Some((map_id, digits)) = parse_canonical_map_id(&name) {
                canonical_maps.push((map_id, digits.to_string(), name, path));
            }
        }
        canonical_maps.sort_by_key(|(id, _, _, _)| *id);

        if !map_glob_rules.is_empty() && canonical_maps.is_empty() {
            for r in &map_glob_rules {
                telemetry.push_warning(
                    "missing_rule_target_file",
                    format!(
                        "extract rule #{} (`file = \"Map*.json\"`) found no canonical MapNNN.json files",
                        r.rule_index + 1
                    ),
                );
            }
        }

        for (map_id, digits, file_name, path) in canonical_maps {
            let source_file = format!("data/{file_name}");
            let root = read_rpgm_json(&path, &source_file)?;
            let ord = scopes.len() as u32;
            let mut combined_map_rules = map_glob_rules.clone();
            if let Some(exact) = exact_file_rules.remove(&file_name) {
                combined_map_rules.extend(exact);
            }
            if let Some(scope) = extract_map_scope(
                &file_name,
                map_id,
                &digits,
                map_names.get(&map_id).map(String::as_str),
                &root,
                ord,
                flavor,
                &mv_dialogue_rules,
                &code_rules,
                &combined_map_rules,
                &mut collisions,
                &mut telemetry,
            )? {
                scopes.push(scope);
            }
        }

        // 6. 处理其余自定义 `file` 规则（按文件名字典序排序）
        for (file_name, rules) in exact_file_rules {
            let Some(path) = exact_data_file_path(&layout.data_dir, &file_name)? else {
                for r in rules {
                    telemetry.push_warning(
                        "missing_rule_target_file",
                        format!(
                            "extract rule #{} target file `data/{file_name}` does not exist",
                            r.rule_index + 1
                        ),
                    );
                }
                continue;
            };
            let source_file = format!("data/{file_name}");
            let root = read_rpgm_json(&path, &source_file)?;
            let mut groups = Vec::new();
            for r in rules {
                apply_file_rule_to_groups(
                    r,
                    &root,
                    &source_file,
                    flavor,
                    &mut collisions,
                    &mut telemetry,
                    &mut groups,
                )?;
            }
            if !groups.is_empty() {
                let ord = scopes.len() as u32;
                let title = file_name.trim_end_matches(".json").to_string();
                scopes.push(IrScope {
                    scope_key: format!("rpgm:{source_file}"),
                    scope_ordinal: ord,
                    title,
                    source_file,
                    metadata_json: json!({}),
                    groups,
                });
            }
        }

        // 7. 仅当存在 `plugin` 规则时按需解析 `js/plugins.js`
        if !plugin_rules.is_empty() {
            let plugins_path = layout.plugins_js.as_ref().ok_or_else(|| {
                AttError::validation(
                    "missing_plugins_js",
                    "extract-rules.toml contains `plugin` rules, but `js/plugins.js` does not exist",
                )
            })?;
            let parsed_plugins = parse_plugins_js(plugins_path)?;
            let mut enabled_name_counts: BTreeMap<&str, usize> = BTreeMap::new();
            for p_val in &parsed_plugins.plugins {
                let p_obj = p_val.as_object().expect("validated object");
                if p_obj.get("status").and_then(Value::as_bool) == Some(true)
                    && let Some(name) = p_obj.get("name").and_then(Value::as_str)
                {
                    *enabled_name_counts.entry(name).or_insert(0) += 1;
                }
            }

            let mut plugin_groups = Vec::new();
            for rule in plugin_rules {
                let RuleSelector::Plugin {
                    plugin: target_name,
                } = &rule.selector
                else {
                    continue;
                };
                let pat_suffix = rule.pattern_hash_suffix();
                for (p_idx, p_val) in parsed_plugins.plugins.iter().enumerate() {
                    let p_obj = p_val.as_object().expect("validated object");
                    let name = p_obj.get("name").and_then(Value::as_str).unwrap_or("");
                    let status = p_obj
                        .get("status")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if name != target_name {
                        continue;
                    }
                    if !status {
                        telemetry.push_warning(
                            "disabled_plugin_skipped",
                            format!(
                                "extract rule #{} skipped disabled plugin `{name}` (js/plugins.js[{p_idx}], status=false)",
                                rule.rule_index + 1
                            ),
                        );
                        continue;
                    }
                    let params_val = p_obj
                        .get("parameters")
                        .filter(|v| v.is_object())
                        .ok_or_else(|| {
                            AttError::validation(
                                "invalid_plugins_js",
                                format!(
                                    "`js/plugins.js` enabled target plugin `{name}` (entry [{p_idx}]) must have an object `parameters`"
                                ),
                            )
                        })?;
                    let phys_prefix = vec![
                        PhysStep::Index(p_idx),
                        PhysStep::Key("parameters".to_string()),
                    ];
                    let matches = evaluate_compiled_rule(
                        rule,
                        params_val,
                        &phys_prefix,
                        &format!("js/plugins.js[{p_idx}]:{name}"),
                    )?;
                    telemetry.record_extract_rule_match(rule.rule_index, matches.len());

                    let mut by_terminal: BTreeMap<
                        Vec<PhysStep>,
                        Vec<rules::EvaluatedTerminalMatch>,
                    > = BTreeMap::new();
                    for m in matches {
                        collisions.register_rule_match(
                            "js/plugins.js",
                            &m.phys_path,
                            rule.decode_json,
                            m.match_span,
                            rule.rule_index,
                        )?;
                        by_terminal.entry(m.phys_path.clone()).or_default().push(m);
                    }

                    let has_dup_name = enabled_name_counts.get(name).copied().unwrap_or(0) > 1;
                    for (_term_path, term_matches) in by_terminal {
                        let steps_id = format_resolved_steps_id(&term_matches[0].resolved_steps);
                        let mut units = Vec::with_capacity(term_matches.len());
                        for (m_idx, m) in term_matches.into_iter().enumerate() {
                            let unit_key = format!("m{m_idx}");
                            let source_hash =
                                compute_source_hash(&unit_key, rule.role, &m.extracted_text);
                            let mut loc_map = Map::new();
                            loc_map.insert("kind".to_string(), json!("rpgm_rule"));
                            loc_map.insert("rule_index".to_string(), json!(rule.rule_index));
                            loc_map.insert("source_type".to_string(), json!("plugin"));
                            loc_map.insert("file".to_string(), json!("js/plugins.js"));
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
                            loc_map.insert("plugin_index".to_string(), json!(p_idx));
                            loc_map.insert("plugin_name".to_string(), json!(name));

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
                        let group_key = if has_dup_name {
                            format!("plugin:{name}:p{p_idx}:{steps_id}{pat_suffix}")
                        } else {
                            format!("plugin:{name}:{steps_id}{pat_suffix}")
                        };
                        plugin_groups.push(IrGroup {
                            group_key,
                            group_ordinal: plugin_groups.len() as u32,
                            kind: rule.kind,
                            context_note: format!("plugin:{name}"),
                            metadata_json: json!({}),
                            units,
                        });
                    }
                }
            }
            if !plugin_groups.is_empty() {
                scopes.push(IrScope {
                    scope_key: "rpgm:js/plugins.js".to_string(),
                    scope_ordinal: scopes.len() as u32,
                    title: "Plugins".to_string(),
                    source_file: "js/plugins.js".to_string(),
                    metadata_json: json!({}),
                    groups: plugin_groups,
                });
            }
        }

        // 8. 汇总提取阶段告警（混合参数跳过、规则零命中、MV 对话零捕获）
        let non_string_skips = std::mem::take(&mut telemetry.code_non_string_skips);
        for (rule_idx, (count, first_type, first_ctx)) in non_string_skips {
            if let Some(rule) = compiled_extract_rules.get(rule_idx)
                && let RuleSelector::Code { code, parameter } = rule.selector
            {
                telemetry.push_warning(
                    "code_rule_non_string_skipped",
                    format!(
                        "extract rule #{} (code={code}, parameter={parameter}) skipped {count} non-string target value(s) (first: `{first_type}` at {first_ctx})",
                        rule_idx + 1
                    ),
                );
            }
        }
        for rule in &compiled_extract_rules {
            if telemetry
                .extract_rule_matches
                .get(rule.rule_index)
                .copied()
                .unwrap_or(0)
                == 0
            {
                telemetry.push_warning(
                    "extract_rule_zero_matches",
                    format!(
                        "extract rule #{} ({}) matched 0 units",
                        rule.rule_index + 1,
                        rule.selector_summary()
                    ),
                );
            }
        }
        for (idx, &hits) in telemetry.mv_dialogue_hits.clone().iter().enumerate() {
            if hits == 0 {
                telemetry.push_warning(
                    "mv_dialogue_rule_zero_matches",
                    format!("mv-dialogue rule #{} matched 0 dialogue lines", idx + 1),
                );
            }
        }

        let adapter_config_json = adapter_cfg.to_json_string()?;
        Ok(ExtractOutput {
            scopes,
            adapter_config_json,
            warnings: telemetry.warnings,
        })
    }

    fn write_back(&self, input: WriteBackInput<'_>) -> AttResult<WriteBackReport> {
        let (_canon_source, resolved_target) =
            validate_isolated_target_root(input.source_root, input.target_root, true)?;

        // 优先使用已持久化的 engine_flavor；仅在缺失时回退推断
        let flavor = match input.engine_flavor {
            Some(f) => f,
            None => infer_flavor_for_write_back(input.source_root, input.units)?,
        };
        let layout = probe_rpgm_layout(input.source_root, flavor)?;

        let mut units_by_file: BTreeMap<String, Vec<&ResolvedUnit>> = BTreeMap::new();
        let mut rule_mutations_by_file: BTreeMap<String, Vec<RuleWriteBackMutation>> =
            BTreeMap::new();
        let mut rule_units_by_file: BTreeMap<String, Vec<&ResolvedUnit>> = BTreeMap::new();
        let mut active_changed_files: HashSet<String> = HashSet::new();
        let mut units_fallback_source = 0usize;

        for u in input.units {
            let is_active = matches!(u.status, UnitStatus::Translated | UnitStatus::Patched);
            if !is_active {
                units_fallback_source += 1;
            }
            let loc_kind = u
                .locator_json
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("");
            if loc_kind == "rpgm_rule" {
                let rel_file = u
                    .locator_json
                    .get("file")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_locator",
                            format!("unit {} missing `locator_json.file`", u.unit_id),
                        )
                    })?
                    .to_string();
                let resolved_steps: Vec<ResolvedStep> = serde_json::from_value(
                    u.locator_json
                        .get("resolved_steps")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                )?;
                let decode_json = u
                    .locator_json
                    .get("decode_json")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let match_span = match u.locator_json.get("match_span") {
                    Some(Value::Array(arr)) if arr.len() == 2 => {
                        let s = arr[0].as_u64().ok_or_else(|| {
                            AttError::validation("invalid_locator", "invalid match_span[0]")
                        })? as usize;
                        let e = arr[1].as_u64().ok_or_else(|| {
                            AttError::validation("invalid_locator", "invalid match_span[1]")
                        })? as usize;
                        Some((s, e))
                    }
                    _ => None,
                };
                let literal_prefix = u
                    .locator_json
                    .get("literal_prefix")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let literal_suffix = u
                    .locator_json
                    .get("literal_suffix")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();

                let full_steps = if rel_file == "js/plugins.js" {
                    let p_idx = u
                        .locator_json
                        .get("plugin_index")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| {
                            AttError::validation("invalid_locator", "missing plugin_index")
                        })? as usize;
                    let mut v = vec![
                        ResolvedStep {
                            step: PhysStep::Index(p_idx),
                            json_decoded: false,
                        },
                        ResolvedStep {
                            step: PhysStep::Key("parameters".to_string()),
                            json_decoded: false,
                        },
                    ];
                    v.extend(resolved_steps);
                    v
                } else if let Some(cmd_idx) =
                    u.locator_json.get("cmd_index").and_then(Value::as_u64)
                {
                    let param_idx = u
                        .locator_json
                        .get("param_index")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| {
                            AttError::validation("invalid_locator", "missing param_index")
                        })? as usize;
                    let mut v = if let Some(ev_idx) = u
                        .locator_json
                        .get("event_index")
                        .or_else(|| u.locator_json.get("event_id"))
                        .and_then(Value::as_u64)
                    {
                        let page_idx = u
                            .locator_json
                            .get("page_index")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as usize;
                        vec![
                            ResolvedStep {
                                step: PhysStep::Key("events".to_string()),
                                json_decoded: false,
                            },
                            ResolvedStep {
                                step: PhysStep::Index(ev_idx as usize),
                                json_decoded: false,
                            },
                            ResolvedStep {
                                step: PhysStep::Key("pages".to_string()),
                                json_decoded: false,
                            },
                            ResolvedStep {
                                step: PhysStep::Index(page_idx),
                                json_decoded: false,
                            },
                            ResolvedStep {
                                step: PhysStep::Key("list".to_string()),
                                json_decoded: false,
                            },
                        ]
                    } else if let Some(ce_idx) = u
                        .locator_json
                        .get("common_event_index")
                        .and_then(Value::as_u64)
                    {
                        vec![
                            ResolvedStep {
                                step: PhysStep::Index(ce_idx as usize),
                                json_decoded: false,
                            },
                            ResolvedStep {
                                step: PhysStep::Key("list".to_string()),
                                json_decoded: false,
                            },
                        ]
                    } else if let Some(tr_idx) =
                        u.locator_json.get("troop_index").and_then(Value::as_u64)
                    {
                        let page_idx = u
                            .locator_json
                            .get("page_index")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as usize;
                        vec![
                            ResolvedStep {
                                step: PhysStep::Index(tr_idx as usize),
                                json_decoded: false,
                            },
                            ResolvedStep {
                                step: PhysStep::Key("pages".to_string()),
                                json_decoded: false,
                            },
                            ResolvedStep {
                                step: PhysStep::Index(page_idx),
                                json_decoded: false,
                            },
                            ResolvedStep {
                                step: PhysStep::Key("list".to_string()),
                                json_decoded: false,
                            },
                        ]
                    } else {
                        Vec::new()
                    };
                    v.push(ResolvedStep {
                        step: PhysStep::Index(cmd_idx as usize),
                        json_decoded: false,
                    });
                    v.push(ResolvedStep {
                        step: PhysStep::Key("parameters".to_string()),
                        json_decoded: false,
                    });
                    v.push(ResolvedStep {
                        step: PhysStep::Index(param_idx),
                        json_decoded: false,
                    });
                    v.extend(resolved_steps);
                    v
                } else {
                    resolved_steps
                };

                if is_active {
                    active_changed_files.insert(rel_file.clone());
                }
                rule_units_by_file
                    .entry(rel_file.clone())
                    .or_default()
                    .push(u);
                rule_mutations_by_file
                    .entry(rel_file)
                    .or_default()
                    .push(RuleWriteBackMutation {
                        resolved_steps: full_steps,
                        decode_json,
                        match_span,
                        literal_prefix,
                        literal_suffix,
                        source_text: u.source_text.clone(),
                        final_text: u.final_text.clone(),
                    });
            } else {
                let rel_file = normalize_unit_rel_file(u)?;
                if is_active {
                    active_changed_files.insert(rel_file.clone());
                }
                units_by_file.entry(rel_file).or_default().push(u);
            }
        }

        let mut all_modified_rel: BTreeSet<String> = BTreeSet::new();
        for k in units_by_file.keys() {
            all_modified_rel.insert(k.clone());
        }
        for k in rule_mutations_by_file.keys() {
            all_modified_rel.insert(k.clone());
        }

        let content_prefix = layout
            .content_root
            .strip_prefix(&layout.game_root)
            .unwrap_or(Path::new(""))
            .to_path_buf();
        let target_content_root = if content_prefix.as_os_str().is_empty() {
            resolved_target.clone()
        } else {
            resolved_target.join(&content_prefix)
        };

        let will_sync_title = units_by_file
            .get("data/System.json")
            .is_some_and(|sys_units| {
                sys_units.iter().any(|u| {
                    u.locator_json
                        .get("derived_title_sync")
                        .and_then(Value::as_bool)
                        == Some(true)
                        && matches!(u.status, UnitStatus::Translated | UnitStatus::Patched)
                })
            });
        let mut warnings: Vec<AdapterWarning> = Vec::new();
        let title_plan = if will_sync_title {
            let mut plan = plan_title_sync(&layout)?;
            warnings.extend(std::mem::take(&mut plan.warnings));
            Some(plan)
        } else {
            None
        };

        // 写盘前先在内存中完成全部源原文与指令结构核验并构造输出字节，确保出错时零写入目标目录
        struct PreparedWrite {
            dst_path: PathBuf,
            bytes: Vec<u8>,
            units_count: usize,
            is_plugins_js: bool,
        }
        let mut prepared_writes: Vec<PreparedWrite> = Vec::new();
        let mut synced_title_text: Option<String> = None;

        for rel_file in &all_modified_rel {
            let src_path = layout.content_root.join(rel_file);
            if !src_path.is_file() {
                return Err(AttError::validation(
                    "write_back_source_mismatch",
                    format!("source file `{rel_file}` is missing on disk; re-run `att extract`"),
                ));
            }
            let dst_path = target_content_root.join(rel_file);
            let dst_exists = fs::symlink_metadata(&dst_path).is_ok();
            let has_active_change = active_changed_files.contains(rel_file);
            let should_write = has_active_change || !dst_exists;

            if rel_file == "js/plugins.js" {
                let mut parsed = parse_plugins_js(&src_path)?;
                let rule_units = rule_units_by_file
                    .get(rel_file)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                verify_plugin_rule_targets(&parsed.plugins, rule_units)?;
                let mut plugins_val = Value::Array(std::mem::take(&mut parsed.plugins));
                let muts = rule_mutations_by_file
                    .get(rel_file)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                apply_rule_mutations_to_value(&mut plugins_val, muts, "js/plugins.js")?;
                if should_write {
                    let serialized_arr = serde_json::to_string_pretty(&plugins_val)?;
                    let out_str = format!("{}{}{}", parsed.prefix, serialized_arr, parsed.suffix);
                    prepared_writes.push(PreparedWrite {
                        dst_path,
                        bytes: out_str.into_bytes(),
                        units_count: muts.len(),
                        is_plugins_js: true,
                    });
                }
                continue;
            }

            let mut root = read_rpgm_json(&src_path, rel_file)?;
            let file_units = units_by_file
                .get(rel_file)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let file_muts = rule_mutations_by_file
                .get(rel_file)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let file_rule_units = rule_units_by_file
                .get(rel_file)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            verify_code_rule_targets(&root, file_rule_units, rel_file)?;

            let basename = rel_file.strip_prefix("data/").unwrap_or(rel_file.as_str());
            let written_for_file = if EXTRACTABLE_ARRAY_DB_FILES.contains(&basename) {
                write_back_array_db(basename, &mut root, file_units, file_muts)?
            } else if basename == "System.json" {
                let (w, maybe_title) = write_back_system_json(&mut root, file_units, file_muts)?;
                synced_title_text = maybe_title;
                w
            } else if basename == "CommonEvents.json" {
                write_back_common_events(&mut root, file_units, file_muts, flavor)?
            } else if basename == "Troops.json" {
                write_back_troops(&mut root, file_units, file_muts, flavor)?
            } else if parse_canonical_map_id(basename).is_some() {
                write_back_map_json(basename, &mut root, file_units, file_muts, flavor)?
            } else {
                apply_rule_mutations_to_value(&mut root, file_muts, rel_file)?;
                file_muts.len()
            };

            if should_write {
                let serialized = serde_json::to_string(&root)?;
                prepared_writes.push(PreparedWrite {
                    dst_path,
                    bytes: serialized.into_bytes(),
                    units_count: written_for_file,
                    is_plugins_js: false,
                });
            }
        }

        let mut skip_rel_keys: HashSet<String> = HashSet::with_capacity(all_modified_rel.len() + 2);
        for rel_file in &all_modified_rel {
            let mut full_rel = content_prefix.clone();
            for seg in rel_file.split('/').filter(|s| !s.is_empty()) {
                full_rel.push(seg);
            }
            skip_rel_keys.insert(normalize_rel_key(&full_rel));
        }
        if let Some(ref plan) = title_plan {
            if let Some(ref pkg_rel) = plan.package_json_rel {
                skip_rel_keys.insert(normalize_rel_key(pkg_rel));
            }
            if let Some(ref html_rel) = plan.entry_html_rel {
                skip_rel_keys.insert(normalize_rel_key(html_rel));
            }
        }

        let files_copied = copy_tree_parallel(&layout.game_root, &resolved_target, &skip_rel_keys)?;

        let mut files_written = 0usize;
        let mut units_written = 0usize;
        let mut written_json_files: Vec<PathBuf> = Vec::new();
        let mut wrote_plugins_js = false;

        for item in prepared_writes {
            atomic_write_bytes(&item.dst_path, &item.bytes)?;
            files_written += 1;
            units_written += item.units_count;
            if item.is_plugins_js {
                wrote_plugins_js = true;
            } else {
                written_json_files.push(item.dst_path);
            }
        }

        let mut synced_title_files = None;
        if let (Some(title), Some(plan)) = (&synced_title_text, title_plan) {
            let files = apply_title_sync_plan(&layout, &resolved_target, plan, title)?;
            if files.package_json_rel.is_some() {
                files_written += 1;
            }
            if files.entry_html_rel.is_some() {
                files_written += 1;
            }
            synced_title_files = Some(files);
        }

        // 对 target_root 下每个已修改文件执行回读自检
        for json_path in &written_json_files {
            read_rpgm_json(json_path, &json_path.to_string_lossy()).map_err(|err| {
                AttError::fatal(
                    "write_back_roundtrip_failed",
                    format!(
                        "roundtrip check failed for `{}`: {err}",
                        json_path.display()
                    ),
                )
            })?;
        }
        if wrote_plugins_js {
            let dst_plugins = target_content_root.join("js").join("plugins.js");
            parse_plugins_js(&dst_plugins).map_err(|err| {
                AttError::fatal(
                    "write_back_roundtrip_failed",
                    format!("roundtrip check failed for `js/plugins.js`: {err}"),
                )
            })?;
        }
        if let (Some(title), Some(files)) = (&synced_title_text, &synced_title_files) {
            verify_synced_title(&resolved_target, files, title)?;
        }

        Ok(WriteBackReport {
            files_written,
            units_written,
            files_copied,
            units_fallback_source,
            roundtrip_verified: true,
            warnings,
        })
    }
}

fn verify_plugin_rule_targets(plugins: &[Value], rule_units: &[&ResolvedUnit]) -> AttResult<()> {
    for u in rule_units {
        let p_idx = u
            .locator_json
            .get("plugin_index")
            .and_then(Value::as_u64)
            .ok_or_else(|| AttError::validation("invalid_locator", "missing plugin_index"))?
            as usize;
        let expected_name = u
            .locator_json
            .get("plugin_name")
            .and_then(Value::as_str)
            .ok_or_else(|| AttError::validation("invalid_locator", "missing plugin_name"))?;
        let p_obj = plugins
            .get(p_idx)
            .and_then(Value::as_object)
            .ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!(
                        "`js/plugins.js` missing plugin index {p_idx} (expected `{expected_name}`); re-run `att extract`"
                    ),
                )
            })?;
        let actual_name = p_obj.get("name").and_then(Value::as_str).unwrap_or("");
        if actual_name != expected_name {
            return Err(AttError::validation(
                "write_back_source_mismatch",
                format!(
                    "`js/plugins.js[{p_idx}]` plugin name mismatch: expected `{expected_name}`, found `{actual_name}`; re-run `att extract`"
                ),
            ));
        }
        if !p_obj.get("parameters").is_some_and(Value::is_object) {
            return Err(AttError::validation(
                "write_back_source_mismatch",
                format!(
                    "`js/plugins.js[{p_idx}]` plugin `{expected_name}` missing object `parameters`"
                ),
            ));
        }
    }
    Ok(())
}

fn verify_code_rule_targets(
    root: &Value,
    rule_units: &[&ResolvedUnit],
    rel_file: &str,
) -> AttResult<()> {
    for u in rule_units {
        let Some(cmd_idx) = u.locator_json.get("cmd_index").and_then(Value::as_u64) else {
            continue;
        };
        let cmd_idx = cmd_idx as usize;
        let expected_code = u.locator_json.get("code").and_then(Value::as_i64);
        let cmd_val = if let Some(ev_idx) = u
            .locator_json
            .get("event_index")
            .or_else(|| u.locator_json.get("event_id"))
            .and_then(Value::as_u64)
        {
            let page_idx = u
                .locator_json
                .get("page_index")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let ev_obj = root
                .get("events")
                .and_then(Value::as_array)
                .and_then(|arr| arr.get(ev_idx as usize))
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    AttError::validation(
                        "write_back_source_mismatch",
                        format!("`{rel_file}` missing event index {ev_idx}; re-run `att extract`"),
                    )
                })?;
            if let Some(expected_ev_id) = u.locator_json.get("event_id").and_then(Value::as_u64)
                && let Some(actual_ev_id) = ev_obj.get("id").and_then(Value::as_u64)
                && actual_ev_id != expected_ev_id
            {
                return Err(AttError::validation(
                    "write_back_source_mismatch",
                    format!(
                        "`{rel_file}` events[{ev_idx}] event id mismatch: expected {expected_ev_id}, found {actual_ev_id}"
                    ),
                ));
            }
            ev_obj
                .get("pages")
                .and_then(Value::as_array)
                .and_then(|p| p.get(page_idx))
                .and_then(Value::as_object)
                .and_then(|p| p.get("list"))
                .and_then(Value::as_array)
                .and_then(|list| list.get(cmd_idx))
        } else if let Some(ce_idx) = u
            .locator_json
            .get("common_event_index")
            .and_then(Value::as_u64)
        {
            root.as_array()
                .and_then(|arr| arr.get(ce_idx as usize))
                .and_then(Value::as_object)
                .and_then(|o| o.get("list"))
                .and_then(Value::as_array)
                .and_then(|list| list.get(cmd_idx))
        } else if let Some(tr_idx) = u.locator_json.get("troop_index").and_then(Value::as_u64) {
            let page_idx = u
                .locator_json
                .get("page_index")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            root.as_array()
                .and_then(|arr| arr.get(tr_idx as usize))
                .and_then(Value::as_object)
                .and_then(|o| o.get("pages"))
                .and_then(Value::as_array)
                .and_then(|p| p.get(page_idx))
                .and_then(Value::as_object)
                .and_then(|p| p.get("list"))
                .and_then(Value::as_array)
                .and_then(|list| list.get(cmd_idx))
        } else {
            None
        };

        let cmd_obj = cmd_val.and_then(Value::as_object).ok_or_else(|| {
            AttError::validation(
                "write_back_source_mismatch",
                format!("`{rel_file}` missing command at index {cmd_idx}; re-run `att extract`"),
            )
        })?;
        if let Some(exp_code) = expected_code {
            let actual_code = cmd_obj.get("code").and_then(Value::as_i64);
            if actual_code != Some(exp_code) {
                return Err(AttError::validation(
                    "write_back_source_mismatch",
                    format!(
                        "`{rel_file}` cmd {cmd_idx} code mismatch: expected {exp_code}, found {actual_code:?}; re-run `att extract`"
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_file_rule_to_groups(
    rule: &CompiledExtractRule,
    root: &Value,
    source_file: &str,
    flavor: EngineFlavor,
    collisions: &mut CollisionRegistry,
    telemetry: &mut ExtractTelemetry,
    groups_out: &mut Vec<IrGroup>,
) -> AttResult<()> {
    let matches = evaluate_compiled_rule(rule, root, &[], source_file)?;
    telemetry.record_extract_rule_match(rule.rule_index, matches.len());
    let mut by_terminal: BTreeMap<Vec<PhysStep>, Vec<rules::EvaluatedTerminalMatch>> =
        BTreeMap::new();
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

    let pat_suffix = rule.pattern_hash_suffix();
    for (_term_path, term_matches) in by_terminal {
        let steps_id = format_resolved_steps_id(&term_matches[0].resolved_steps);
        let mut units = Vec::with_capacity(term_matches.len());
        for (m_idx, m) in term_matches.into_iter().enumerate() {
            let unit_key = format!("m{m_idx}");
            let source_hash = compute_source_hash(&unit_key, rule.role, &m.extracted_text);
            let contract =
                infer_file_rule_control_contract(source_file, root, &m.resolved_steps, flavor);
            let mut loc_map = Map::new();
            loc_map.insert("kind".to_string(), json!("rpgm_rule"));
            loc_map.insert("rule_index".to_string(), json!(rule.rule_index));
            loc_map.insert("source_type".to_string(), json!("file"));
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
            write_control_contract_to_locator(&mut loc_map, contract);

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
            group_key: format!("file:{steps_id}{pat_suffix}"),
            group_ordinal: groups_out.len() as u32,
            kind: rule.kind,
            context_note: String::new(),
            metadata_json: json!({}),
            units,
        });
    }
    Ok(())
}

fn normalize_unit_rel_file(u: &ResolvedUnit) -> AttResult<String> {
    if !u.source_file.trim().is_empty() {
        return Ok(u.source_file.clone());
    }
    let f = u
        .locator_json
        .get("file")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            AttError::validation(
                "invalid_locator",
                format!("unit {} missing `locator_json.file`", u.unit_id),
            )
        })?;
    if f.starts_with("data/") || f.starts_with("js/") {
        Ok(f.to_string())
    } else {
        Ok(format!("data/{f}"))
    }
}

fn infer_flavor_for_write_back(
    source_root: &Path,
    units: &[ResolvedUnit],
) -> AttResult<EngineFlavor> {
    if units
        .iter()
        .any(|u| u.locator_json.get("speaker_mode").and_then(Value::as_str) == Some("mz_param4"))
    {
        return Ok(EngineFlavor::Mz);
    }
    let www_data = source_root.join("www").join("data");
    if www_data.is_dir() {
        return Ok(EngineFlavor::Mv);
    }
    if source_root.join("js").join("rmmz_core.js").is_file() {
        return Ok(EngineFlavor::Mz);
    }
    if source_root.join("js").join("rpg_core.js").is_file() {
        return Ok(EngineFlavor::Mv);
    }
    // 检查 System.json 的 `advanced` 键（MZ 特有）
    let sys = source_root.join("data").join("System.json");
    if sys.is_file()
        && let Ok(val) = read_rpgm_json(&sys, "data/System.json")
        && val
            .get("advanced")
            .and_then(Value::as_object)
            .is_some_and(|adv| adv.contains_key("mainFontFilename"))
    {
        return Ok(EngineFlavor::Mz);
    }
    Ok(EngineFlavor::Mv)
}

fn normalize_rel_key(rel: &Path) -> String {
    let joined = rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    #[cfg(windows)]
    {
        joined.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        joined
    }
}

fn clear_readonly_if_exists(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn copy_tree_parallel(
    src_root: &Path,
    dst_root: &Path,
    skip_rel_keys: &HashSet<String>,
) -> AttResult<usize> {
    fs::create_dir_all(dst_root)?;
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    collect_tree_entries(src_root, src_root, &mut dirs, &mut files)?;

    for rel_dir in dirs {
        fs::create_dir_all(dst_root.join(rel_dir))?;
    }

    let files_to_copy: Vec<PathBuf> = files
        .into_iter()
        .filter(|rel| {
            !skip_rel_keys.contains(&normalize_rel_key(rel))
                && fs::symlink_metadata(dst_root.join(rel)).is_err()
        })
        .collect();

    files_to_copy
        .par_iter()
        .try_for_each(|rel_file| -> AttResult<()> {
            let src = src_root.join(rel_file);
            let dst = dst_root.join(rel_file);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            clear_readonly_if_exists(&dst);
            fs::copy(&src, &dst)?;
            clear_readonly_if_exists(&dst);
            Ok(())
        })?;

    Ok(files_to_copy.len())
}

fn collect_tree_entries(
    root: &Path,
    cur: &Path,
    dirs: &mut Vec<PathBuf>,
    files: &mut Vec<PathBuf>,
) -> AttResult<()> {
    let mut entries: Vec<_> = fs::read_dir(cur)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|err| AttError::fatal("io_error", err.to_string()))?
            .to_path_buf();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            dirs.push(rel);
            collect_tree_entries(root, &path, dirs, files)?;
        } else if ft.is_file() {
            files.push(rel);
        } else if ft.is_symlink() {
            if path.is_dir() {
                dirs.push(rel);
                collect_tree_entries(root, &path, dirs, files)?;
            } else if path.is_file() {
                files.push(rel);
            }
        }
    }
    Ok(())
}
