use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::adapter::{
    ExtractContext, ExtractOutput, FormatAdapter, WriteBackInput, WriteBackReport,
    atomic_write_bytes, validate_isolated_target_root,
};
use crate::error::{AttError, AttResult};
use crate::ir::{
    GroupKind, IrGroup, IrScope, IrUnit, ResolvedUnit, UnitRole, UnitStatus, compute_source_hash,
};

pub struct JsonlAdapter;

#[derive(Debug, Clone)]
struct ParsedJsonlUnit {
    unit_id: String,
    role: UnitRole,
    text: String,
}

#[derive(Debug, Clone)]
struct ParsedJsonlGroup {
    line_num: usize,
    scope: String,
    scope_title: Option<String>,
    group_id: String,
    kind: GroupKind,
    context_note: Option<String>,
    metadata: Option<Map<String, Value>>,
    units: Vec<ParsedJsonlUnit>,
}

#[derive(Debug, Clone)]
struct JsonlSourceFile {
    rel_path: String,
    abs_path: PathBuf,
    groups: Vec<ParsedJsonlGroup>,
}

impl FormatAdapter for JsonlAdapter {
    fn name(&self) -> &'static str {
        "jsonl"
    }

    fn extract(&self, ctx: &ExtractContext<'_>) -> AttResult<ExtractOutput> {
        if ctx.extract_rules_json.is_some() {
            return Err(AttError::validation(
                "unsupported_option",
                "`extract_rules` is not supported by the `jsonl` adapter",
            ));
        }
        let cfg = ctx.adapter_config_json.trim();
        if !cfg.is_empty() && cfg != "{}" {
            let parsed: Value = serde_json::from_str(cfg).map_err(|err| {
                AttError::validation(
                    "invalid_adapter_config",
                    format!("invalid `adapter_config_json` for `jsonl`: {err}"),
                )
            })?;
            if parsed != json!({}) {
                return Err(AttError::validation(
                    "invalid_adapter_config",
                    "`jsonl` adapter does not support non-empty `adapter_config_json`",
                ));
            }
        }

        let files = load_and_validate_jsonl_sources(ctx.source_root)?;
        let scopes = build_ir_scopes(&files);

        Ok(ExtractOutput {
            scopes,
            adapter_config_json: "{}".to_string(),
            warnings: Vec::new(),
        })
    }

    fn write_back(&self, input: WriteBackInput<'_>) -> AttResult<WriteBackReport> {
        let (_canon_source, resolved_target) =
            validate_isolated_target_root(input.source_root, input.target_root, false)?;

        let files = load_and_validate_jsonl_sources(input.source_root)?;

        let mut unit_lookup: HashMap<(&str, usize, &str, &str), &ResolvedUnit> =
            HashMap::with_capacity(input.units.len());
        for u in input.units {
            let loc_kind = u.locator_json.get("kind").and_then(Value::as_str);
            if loc_kind != Some("jsonl") {
                continue;
            }
            let file = u
                .locator_json
                .get("file")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    AttError::validation(
                        "invalid_locator",
                        format!("unit {} missing `locator_json.file`", u.unit_id),
                    )
                })?;
            let line = u
                .locator_json
                .get("line")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    AttError::validation(
                        "invalid_locator",
                        format!("unit {} missing `locator_json.line`", u.unit_id),
                    )
                })? as usize;
            let group_id = u
                .locator_json
                .get("group_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    AttError::validation(
                        "invalid_locator",
                        format!("unit {} missing `locator_json.group_id`", u.unit_id),
                    )
                })?;
            let unit_id = u
                .locator_json
                .get("unit_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    AttError::validation(
                        "invalid_locator",
                        format!("unit {} missing `locator_json.unit_id`", u.unit_id),
                    )
                })?;
            unit_lookup.insert((file, line, group_id, unit_id), u);
        }

        let mut units_written = 0usize;
        let mut units_fallback_source = 0usize;
        let mut pending_outputs: Vec<(PathBuf, String, usize)> = Vec::with_capacity(files.len());

        for src_file in &files {
            let raw_bytes = fs::read(&src_file.abs_path)?;
            let text = decode_strict_utf8_no_bom(&raw_bytes, &src_file.rel_path)?;
            let lines = split_jsonl_lines(text);
            let mut out_buf = String::with_capacity(text.len() + lines.len() * 64);

            for (idx, raw_line) in lines.iter().enumerate() {
                let line_num = idx + 1;
                let mut group_val: Value = serde_json::from_str(raw_line).map_err(|err| {
                    AttError::validation(
                        "invalid_jsonl",
                        format!("{}:{line_num}: invalid JSON: {err}", src_file.rel_path),
                    )
                })?;
                let group_obj = group_val.as_object_mut().ok_or_else(|| {
                    AttError::validation(
                        "invalid_jsonl",
                        format!("{}:{line_num}: expected JSON object", src_file.rel_path),
                    )
                })?;

                let group_id = group_obj
                    .get("group_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_jsonl",
                            format!("{}:{line_num}: missing `group_id`", src_file.rel_path),
                        )
                    })?
                    .to_string();

                let units_arr = group_obj
                    .get_mut("units")
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| {
                        AttError::validation(
                            "invalid_jsonl",
                            format!("{}:{line_num}: missing `units` array", src_file.rel_path),
                        )
                    })?;

                for unit_val in units_arr.iter_mut() {
                    let unit_obj = unit_val.as_object_mut().ok_or_else(|| {
                        AttError::validation(
                            "invalid_jsonl",
                            format!("{}:{line_num}: unit must be an object", src_file.rel_path),
                        )
                    })?;
                    let unit_id_str = unit_obj
                        .get("unit_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            AttError::validation(
                                "invalid_jsonl",
                                format!("{}:{line_num}: unit missing `unit_id`", src_file.rel_path),
                            )
                        })?
                        .to_string();
                    let current_text =
                        unit_obj
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                AttError::validation(
                                    "invalid_jsonl",
                                    format!(
                                        "{}:{line_num}: unit `{unit_id_str}` missing string `text`",
                                        src_file.rel_path
                                    ),
                                )
                            })?;

                    let resolved = unit_lookup
                        .get(&(
                            src_file.rel_path.as_str(),
                            line_num,
                            group_id.as_str(),
                            unit_id_str.as_str(),
                        ))
                        .copied()
                        .ok_or_else(|| {
                            AttError::validation(
                                "missing_extracted_unit",
                                format!(
                                    "source unit ({}, line {line_num}, {group_id}, {unit_id_str}) is not present in extracted database; re-run `att extract`",
                                    src_file.rel_path
                                ),
                            )
                        })?;

                    if current_text != resolved.source_text {
                        return Err(AttError::validation(
                            "write_back_source_mismatch",
                            format!(
                                "source text mismatch at {}:{line_num} (group `{group_id}`, unit `{unit_id_str}`): source file changed since `att extract`; re-run `att extract`",
                                src_file.rel_path
                            ),
                        ));
                    }

                    if !matches!(
                        resolved.status,
                        UnitStatus::Translated | UnitStatus::Patched
                    ) {
                        units_fallback_source += 1;
                    }
                    units_written += 1;

                    unit_obj.insert(
                        "translation".to_string(),
                        Value::String(resolved.final_text.clone()),
                    );
                    unit_obj.insert(
                        "status".to_string(),
                        Value::String(resolved.status.as_str().to_string()),
                    );
                    unit_obj.insert(
                        "review_flags".to_string(),
                        Value::Array(
                            resolved
                                .review_flags
                                .iter()
                                .cloned()
                                .map(Value::String)
                                .collect(),
                        ),
                    );
                }

                let serialized = serde_json::to_string(&group_val)?;
                out_buf.push_str(&serialized);
                out_buf.push('\n');
            }

            let dst_path = resolved_target.join(&src_file.rel_path);
            pending_outputs.push((dst_path, out_buf, lines.len()));
        }

        fs::create_dir_all(&resolved_target)?;
        let mut files_written = 0usize;
        let mut written_files: Vec<(PathBuf, usize)> = Vec::with_capacity(pending_outputs.len());
        for (dst_path, out_buf, line_count) in pending_outputs {
            atomic_write_bytes(&dst_path, out_buf.as_bytes())?;
            files_written += 1;
            written_files.push((dst_path, line_count));
        }

        verify_jsonl_roundtrip(&written_files)?;

        Ok(WriteBackReport {
            files_written,
            units_written,
            files_copied: 0,
            units_fallback_source,
            roundtrip_verified: true,
            warnings: Vec::new(),
        })
    }
}

fn load_and_validate_jsonl_sources(source_root: &Path) -> AttResult<Vec<JsonlSourceFile>> {
    if !source_root.exists() {
        return Err(AttError::fatal(
            "source_not_found",
            format!("source_root does not exist: {}", source_root.display()),
        ));
    }

    let mut discovered: Vec<(String, PathBuf)> = Vec::new();
    if source_root.is_file() {
        let file_name = source_root
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| {
                AttError::validation(
                    "invalid_jsonl_source",
                    format!("invalid source filename: {}", source_root.display()),
                )
            })?;
        if !file_name.ends_with(".jsonl") {
            return Err(AttError::validation(
                "invalid_jsonl_source",
                format!(
                    "single JSONL source file must have lowercase `.jsonl` extension: `{file_name}`"
                ),
            ));
        }
        discovered.push((file_name.to_string(), source_root.to_path_buf()));
    } else if source_root.is_dir() {
        collect_jsonl_files_recursive(source_root, source_root, &mut discovered)?;
        discovered.sort_by(|a, b| a.0.cmp(&b.0));
        if discovered.is_empty() {
            return Err(AttError::validation(
                "no_jsonl_files",
                format!(
                    "no `.jsonl` files found under directory `{}`",
                    source_root.display()
                ),
            ));
        }
    } else {
        return Err(AttError::validation(
            "invalid_jsonl_source",
            format!(
                "source_root must be a `.jsonl` file or directory: {}",
                source_root.display()
            ),
        ));
    }

    let mut seen_groups: HashSet<(String, String)> = HashSet::new();
    let mut parsed_files = Vec::with_capacity(discovered.len());

    for (rel_path, abs_path) in discovered {
        let raw_bytes = fs::read(&abs_path)?;
        let text = decode_strict_utf8_no_bom(&raw_bytes, &rel_path)?;
        let lines = split_jsonl_lines(text);
        if lines.is_empty() {
            return Err(AttError::validation(
                "empty_file",
                format!("JSONL file `{rel_path}` must contain at least one group record"),
            ));
        }

        let mut groups = Vec::with_capacity(lines.len());
        for (idx, line) in lines.iter().enumerate() {
            let line_num = idx + 1;
            if line.trim().is_empty() {
                return Err(AttError::validation(
                    "blank_line",
                    format!("{rel_path}:{line_num}: blank lines are not permitted in JSONL"),
                ));
            }
            let parsed = parse_and_validate_group_line(line, &rel_path, line_num)?;
            let pair = (parsed.scope.clone(), parsed.group_id.clone());
            if !seen_groups.insert(pair) {
                return Err(AttError::validation(
                    "duplicate_group_id",
                    format!(
                        "{rel_path}:{line_num}: duplicate `(scope, group_id)` pair (`{}`, `{}`)",
                        parsed.scope, parsed.group_id
                    ),
                ));
            }
            groups.push(parsed);
        }

        parsed_files.push(JsonlSourceFile {
            rel_path,
            abs_path,
            groups,
        });
    }

    Ok(parsed_files)
}

fn collect_jsonl_files_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> AttResult<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_jsonl_files_recursive(root, &path, out)?;
        } else if file_type.is_file() {
            let name = entry.file_name();
            if name.to_string_lossy().ends_with(".jsonl") {
                let rel = path.strip_prefix(root).map_err(|err| {
                    AttError::fatal("io_error", format!("strip_prefix failed: {err}"))
                })?;
                let rel_slash = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((rel_slash, path));
            }
        }
    }
    Ok(())
}

fn decode_strict_utf8_no_bom<'a>(bytes: &'a [u8], label: &str) -> AttResult<&'a str> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        AttError::validation(
            "invalid_utf8",
            format!("`{label}` is not valid UTF-8: {err}"),
        )
    })?;
    if text.starts_with('\u{FEFF}') {
        return Err(AttError::validation(
            "utf8_bom_forbidden",
            format!("`{label}` contains a UTF-8 BOM, which is forbidden for JSONL"),
        ));
    }
    Ok(text)
}

fn split_jsonl_lines(text: &str) -> Vec<&str> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let trimmed = if let Some(s) = text.strip_suffix("\r\n") {
        s
    } else if let Some(s) = text.strip_suffix('\n') {
        s
    } else {
        text
    };
    trimmed
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn parse_and_validate_group_line(
    line: &str,
    rel_path: &str,
    line_num: usize,
) -> AttResult<ParsedJsonlGroup> {
    let val: Value = serde_json::from_str(line).map_err(|err| {
        AttError::validation(
            "invalid_json",
            format!("{rel_path}:{line_num}: invalid JSON: {err}"),
        )
    })?;
    let obj = val.as_object().ok_or_else(|| {
        AttError::validation(
            "invalid_group_type",
            format!("{rel_path}:{line_num}: each JSONL line must be a JSON object"),
        )
    })?;

    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "scope" | "scope_title" | "group_id" | "kind" | "context_note" | "metadata" | "units"
        ) {
            return Err(AttError::validation(
                "unknown_property",
                format!("{rel_path}:{line_num}: unknown group property `{key}`"),
            ));
        }
    }

    let scope = match obj.get("scope") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => {
            return Err(AttError::validation(
                "invalid_scope",
                format!("{rel_path}:{line_num}: `scope` must be a non-empty non-whitespace string"),
            ));
        }
        None => {
            return Err(AttError::validation(
                "missing_required_property",
                format!("{rel_path}:{line_num}: missing required property `scope`"),
            ));
        }
    };

    let scope_title = match obj.get("scope_title") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(AttError::validation(
                "invalid_scope_title",
                format!("{rel_path}:{line_num}: `scope_title` must be a string"),
            ));
        }
    };

    let group_id = match obj.get("group_id") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => {
            return Err(AttError::validation(
                "invalid_group_id",
                format!(
                    "{rel_path}:{line_num}: `group_id` must be a non-empty non-whitespace string"
                ),
            ));
        }
        None => {
            return Err(AttError::validation(
                "missing_required_property",
                format!("{rel_path}:{line_num}: missing required property `group_id`"),
            ));
        }
    };

    let kind: GroupKind = match obj.get("kind") {
        Some(Value::String(s)) => s.parse().map_err(|_| {
            AttError::validation(
                "invalid_group_kind",
                format!("{rel_path}:{line_num}: invalid `kind` `{s}`"),
            )
        })?,
        Some(_) => {
            return Err(AttError::validation(
                "invalid_group_kind",
                format!("{rel_path}:{line_num}: `kind` must be a string"),
            ));
        }
        None => {
            return Err(AttError::validation(
                "missing_required_property",
                format!("{rel_path}:{line_num}: missing required property `kind`"),
            ));
        }
    };

    let context_note = match obj.get("context_note") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(AttError::validation(
                "invalid_context_note",
                format!("{rel_path}:{line_num}: `context_note` must be a string"),
            ));
        }
    };

    let metadata = match obj.get("metadata") {
        None => None,
        Some(Value::Object(m)) => Some(m.clone()),
        Some(_) => {
            return Err(AttError::validation(
                "invalid_metadata",
                format!("{rel_path}:{line_num}: `metadata` must be a JSON object"),
            ));
        }
    };

    let units_arr = match obj.get("units") {
        Some(Value::Array(arr)) if !arr.is_empty() => arr,
        Some(_) => {
            return Err(AttError::validation(
                "invalid_units",
                format!("{rel_path}:{line_num}: `units` must be a non-empty array"),
            ));
        }
        None => {
            return Err(AttError::validation(
                "missing_required_property",
                format!("{rel_path}:{line_num}: missing required property `units`"),
            ));
        }
    };

    let mut units = Vec::with_capacity(units_arr.len());
    let mut seen_unit_ids: HashSet<String> = HashSet::with_capacity(units_arr.len());

    for (u_idx, unit_val) in units_arr.iter().enumerate() {
        let u_obj = unit_val.as_object().ok_or_else(|| {
            AttError::validation(
                "invalid_unit_type",
                format!("{rel_path}:{line_num}: units[{u_idx}] must be a JSON object"),
            )
        })?;
        for key in u_obj.keys() {
            if !matches!(key.as_str(), "unit_id" | "role" | "text" | "meta") {
                return Err(AttError::validation(
                    "unknown_property",
                    format!("{rel_path}:{line_num}: unknown units[{u_idx}] property `{key}`"),
                ));
            }
        }

        let unit_id = match u_obj.get("unit_id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            Some(_) => {
                return Err(AttError::validation(
                    "invalid_unit_id",
                    format!(
                        "{rel_path}:{line_num}: units[{u_idx}].unit_id must be a non-empty non-whitespace string"
                    ),
                ));
            }
            None => {
                return Err(AttError::validation(
                    "missing_required_property",
                    format!("{rel_path}:{line_num}: units[{u_idx}] missing required `unit_id`"),
                ));
            }
        };
        if !seen_unit_ids.insert(unit_id.clone()) {
            return Err(AttError::validation(
                "duplicate_unit_id",
                format!(
                    "{rel_path}:{line_num}: duplicate `unit_id` `{unit_id}` within group `{group_id}`"
                ),
            ));
        }

        let role: UnitRole = match u_obj.get("role") {
            Some(Value::String(s)) => s.parse().map_err(|_| {
                AttError::validation(
                    "invalid_unit_role",
                    format!("{rel_path}:{line_num}: units[{u_idx}] invalid `role` `{s}`"),
                )
            })?,
            Some(_) => {
                return Err(AttError::validation(
                    "invalid_unit_role",
                    format!("{rel_path}:{line_num}: units[{u_idx}].role must be a string"),
                ));
            }
            None => {
                return Err(AttError::validation(
                    "missing_required_property",
                    format!("{rel_path}:{line_num}: units[{u_idx}] missing required `role`"),
                ));
            }
        };

        let text = match u_obj.get("text") {
            Some(Value::String(s)) => s.clone(),
            Some(_) => {
                return Err(AttError::validation(
                    "invalid_text_type",
                    format!("{rel_path}:{line_num}: units[{u_idx}].text must be a string"),
                ));
            }
            None => {
                return Err(AttError::validation(
                    "missing_required_property",
                    format!("{rel_path}:{line_num}: units[{u_idx}] missing required `text`"),
                ));
            }
        };

        if let Some(meta) = u_obj.get("meta")
            && !meta.is_object()
        {
            return Err(AttError::validation(
                "invalid_meta_type",
                format!("{rel_path}:{line_num}: units[{u_idx}].meta must be a JSON object"),
            ));
        }

        units.push(ParsedJsonlUnit {
            unit_id,
            role,
            text,
        });
    }

    Ok(ParsedJsonlGroup {
        line_num,
        scope,
        scope_title,
        group_id,
        kind,
        context_note,
        metadata,
        units,
    })
}

fn build_ir_scopes(files: &[JsonlSourceFile]) -> Vec<IrScope> {
    struct ScopeAccum {
        scope_key: String,
        title: String,
        source_file: String,
        groups: Vec<IrGroup>,
    }

    let mut order: Vec<String> = Vec::new();
    let mut by_scope: BTreeMap<String, ScopeAccum> = BTreeMap::new();

    for file in files {
        for g in &file.groups {
            let scope_key = format!("jsonl:{}", g.scope);
            let acc = by_scope.entry(scope_key.clone()).or_insert_with(|| {
                order.push(scope_key.clone());
                ScopeAccum {
                    scope_key,
                    title: g.scope_title.clone().unwrap_or_else(|| g.scope.clone()),
                    source_file: file.rel_path.clone(),
                    groups: Vec::new(),
                }
            });
            if acc.title == g.scope
                && let Some(t) = &g.scope_title
            {
                acc.title = t.clone();
            }

            let group_ordinal = acc.groups.len() as u32;
            let mut ir_units = Vec::with_capacity(g.units.len());
            for (u_idx, u) in g.units.iter().enumerate() {
                let source_hash = compute_source_hash(&u.unit_id, u.role, &u.text);
                ir_units.push(IrUnit {
                    unit_key: u.unit_id.clone(),
                    unit_ordinal: u_idx as u32,
                    role: u.role,
                    source_text: u.text.clone(),
                    source_hash,
                    locator_json: json!({
                        "kind": "jsonl",
                        "file": file.rel_path,
                        "line": g.line_num,
                        "group_id": g.group_id,
                        "unit_id": u.unit_id,
                    }),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                });
            }

            let metadata_json = g
                .metadata
                .as_ref()
                .map_or_else(|| json!({}), |m| Value::Object(m.clone()));

            acc.groups.push(IrGroup {
                group_key: g.group_id.clone(),
                group_ordinal,
                kind: g.kind,
                context_note: g.context_note.clone().unwrap_or_default(),
                metadata_json,
                units: ir_units,
            });
        }
    }

    order
        .into_iter()
        .enumerate()
        .map(|(scope_ordinal, key)| {
            let acc = by_scope.remove(&key).expect("scope key must exist");
            IrScope {
                scope_key: acc.scope_key,
                scope_ordinal: scope_ordinal as u32,
                title: acc.title,
                source_file: acc.source_file,
                metadata_json: json!({}),
                groups: acc.groups,
            }
        })
        .collect()
}

fn verify_jsonl_roundtrip(written_files: &[(PathBuf, usize)]) -> AttResult<()> {
    for (path, expected_lines) in written_files {
        let bytes = fs::read(path).map_err(|err| {
            AttError::fatal(
                "write_back_roundtrip_failed",
                format!(
                    "failed to re-read written JSONL `{}`: {err}",
                    path.display()
                ),
            )
        })?;
        let text = std::str::from_utf8(&bytes).map_err(|err| {
            AttError::fatal(
                "write_back_roundtrip_failed",
                format!("written JSONL `{}` invalid UTF-8: {err}", path.display()),
            )
        })?;
        if text.starts_with('\u{FEFF}') {
            return Err(AttError::fatal(
                "write_back_roundtrip_failed",
                format!("written JSONL `{}` unexpectedly has BOM", path.display()),
            ));
        }
        let lines = split_jsonl_lines(text);
        if lines.len() != *expected_lines {
            return Err(AttError::fatal(
                "write_back_roundtrip_failed",
                format!(
                    "written JSONL `{}` line count mismatch: expected {expected_lines}, got {}",
                    path.display(),
                    lines.len()
                ),
            ));
        }
        for (idx, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                return Err(AttError::fatal(
                    "write_back_roundtrip_failed",
                    format!("{}:{}: blank line in output", path.display(), idx + 1),
                ));
            }
            let val: Value = serde_json::from_str(line).map_err(|err| {
                AttError::fatal(
                    "write_back_roundtrip_failed",
                    format!(
                        "{}:{}: invalid JSON in output: {err}",
                        path.display(),
                        idx + 1
                    ),
                )
            })?;
            let units = val.get("units").and_then(Value::as_array).ok_or_else(|| {
                AttError::fatal(
                    "write_back_roundtrip_failed",
                    format!("{}:{}: missing `units` in output", path.display(), idx + 1),
                )
            })?;
            for u in units {
                let obj = u.as_object().ok_or_else(|| {
                    AttError::fatal(
                        "write_back_roundtrip_failed",
                        format!("{}:{}: unit is not an object", path.display(), idx + 1),
                    )
                })?;
                if !obj.get("translation").is_some_and(Value::is_string)
                    || !obj
                        .get("status")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.parse::<UnitStatus>().is_ok())
                    || !obj
                        .get("review_flags")
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.iter().all(Value::is_string))
                {
                    return Err(AttError::fatal(
                        "write_back_roundtrip_failed",
                        format!(
                            "{}:{}: output unit missing valid translation/status/review_flags",
                            path.display(),
                            idx + 1
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}
