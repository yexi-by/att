use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use url::Url;

use crate::adapter::rpg_maker::RpgmLayout;
use crate::adapter::{AdapterWarning, atomic_write_bytes};
use crate::error::{AttError, AttResult};

#[derive(Debug, Clone)]
pub struct TitleSyncFiles {
    pub package_json_rel: Option<PathBuf>,
    pub entry_html_rel: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct TitleSyncPlan {
    pub package_json_rel: Option<PathBuf>,
    package_json_val: Option<Value>,
    pub entry_html_rel: Option<PathBuf>,
    entry_html_str: Option<String>,
    pub warnings: Vec<AdapterWarning>,
}

pub fn plan_title_sync(layout: &RpgmLayout) -> AttResult<TitleSyncPlan> {
    let mut pkg_candidates: Vec<PathBuf> = vec![PathBuf::from("package.json")];
    if layout.content_root != layout.game_root {
        pkg_candidates.push(PathBuf::from("www").join("package.json"));
    }

    let mut warnings: Vec<AdapterWarning> = Vec::new();
    let mut selected_pkg_rel: Option<PathBuf> = None;
    let mut selected_pkg_val: Option<Value> = None;
    let mut selected_pkg_main_issue: Option<String> = None;
    let mut entry_html_rel: Option<PathBuf> = None;

    let canon_game_root = fs::canonicalize(&layout.game_root)?;

    for rel in &pkg_candidates {
        let src_pkg = layout.game_root.join(rel);
        if !src_pkg.is_file() {
            continue;
        }
        let rel_label = rel.to_string_lossy().into_owned();
        let bytes = match fs::read(&src_pkg) {
            Ok(b) => b,
            Err(err) => {
                warnings.push(AdapterWarning::new(
                    "title_sync_package_skipped",
                    format!("failed to read `{rel_label}` for title sync: {err}"),
                ));
                continue;
            }
        };
        let text = match decode_optional_bom(&bytes, &rel_label) {
            Ok(s) => s,
            Err(err) => {
                warnings.push(AdapterWarning::new(
                    "title_sync_package_skipped",
                    format!("{err}; skipped `{rel_label}` title sync"),
                ));
                continue;
            }
        };
        let val: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(err) => {
                warnings.push(AdapterWarning::new(
                    "title_sync_package_skipped",
                    format!("`{rel_label}` is not valid JSON ({err}); skipped title sync"),
                ));
                continue;
            }
        };
        if !val.is_object() {
            warnings.push(AdapterWarning::new(
                "title_sync_package_skipped",
                format!("`{rel_label}` must be a JSON object; skipped title sync"),
            ));
            continue;
        }

        let main_field = val.get("main");
        let main_issue: Option<String> = match main_field {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(main_raw)) => {
                match resolve_package_main(&src_pkg, &canon_game_root, main_raw.trim(), &rel_label)
                {
                    Ok(resolved_src_html) => {
                        if resolved_src_html.is_file() {
                            match resolved_src_html.strip_prefix(&canon_game_root) {
                                Ok(rel_html) => {
                                    selected_pkg_rel = Some(rel.clone());
                                    selected_pkg_val = Some(val);
                                    selected_pkg_main_issue = None;
                                    entry_html_rel = Some(rel_html.to_path_buf());
                                    break;
                                }
                                Err(err) => Some(format!(
                                    "`{rel_label}` main entry escaped game root: {err}"
                                )),
                            }
                        } else {
                            Some(format!(
                                "`{rel_label}` points `main` to missing entry HTML `{}`",
                                main_raw.trim()
                            ))
                        }
                    }
                    Err(err) => Some(err.to_string()),
                }
            }
            Some(other) => Some(format!(
                "`{rel_label}` field `main` must be a string, got {other}"
            )),
        };

        if selected_pkg_rel.is_none() {
            selected_pkg_rel = Some(rel.clone());
            selected_pkg_val = Some(val);
            selected_pkg_main_issue = main_issue;
        }
    }

    // Validate `window` object on the selected package.json; gracefully skip package sync if invalid.
    if let (Some(pkg_rel), Some(pkg_val)) = (&selected_pkg_rel, &selected_pkg_val)
        && let Some(window_val) = pkg_val.get("window")
        && !window_val.is_object()
    {
        warnings.push(AdapterWarning::new(
            "title_sync_package_skipped",
            format!(
                "`{}` field `window` must be a JSON object, got {window_val}; skipped package.json title sync",
                pkg_rel.display()
            ),
        ));
        selected_pkg_rel = None;
        selected_pkg_val = None;
    }

    // If package.json declared an invalid or missing `main`, warn and skip HTML title sync.
    if entry_html_rel.is_none() {
        if let Some(issue) = selected_pkg_main_issue {
            warnings.push(AdapterWarning::new(
                "title_sync_html_skipped",
                format!("{issue}; skipped entry HTML `<title>` sync"),
            ));
        } else {
            let fallback = if layout.content_root != layout.game_root {
                PathBuf::from("www").join("index.html")
            } else {
                PathBuf::from("index.html")
            };
            if layout.game_root.join(&fallback).is_file() {
                entry_html_rel = Some(fallback);
            } else {
                warnings.push(AdapterWarning::new(
                    "title_sync_html_skipped",
                    format!(
                        "entry HTML `{}` does not exist; skipped HTML `<title>` sync",
                        fallback.display()
                    ),
                ));
            }
        }
    }

    let mut entry_html_str = None;
    if let Some(ref html_rel) = entry_html_rel.clone() {
        let src_html = layout.game_root.join(html_rel);
        let html_label = html_rel.to_string_lossy().into_owned();
        match fs::read(&src_html) {
            Ok(bytes) => match decode_optional_bom(&bytes, &html_label) {
                Ok(html_str) => match find_unique_title_bounds(html_str, &html_label) {
                    Ok(_) => {
                        entry_html_str = Some(html_str.to_string());
                    }
                    Err(err) => {
                        warnings.push(AdapterWarning::new(
                            "title_sync_html_skipped",
                            format!("{err}; skipped `{html_label}` title sync"),
                        ));
                        entry_html_rel = None;
                    }
                },
                Err(err) => {
                    warnings.push(AdapterWarning::new(
                        "title_sync_html_skipped",
                        format!("{err}; skipped `{html_label}` title sync"),
                    ));
                    entry_html_rel = None;
                }
            },
            Err(err) => {
                warnings.push(AdapterWarning::new(
                    "title_sync_html_skipped",
                    format!("failed to read `{html_label}` ({err}); skipped title sync"),
                ));
                entry_html_rel = None;
            }
        }
    }

    Ok(TitleSyncPlan {
        package_json_rel: selected_pkg_rel,
        package_json_val: selected_pkg_val,
        entry_html_rel,
        entry_html_str,
        warnings,
    })
}

pub fn apply_title_sync_plan(
    _layout: &RpgmLayout,
    target_root: &Path,
    plan: TitleSyncPlan,
    new_title: &str,
) -> AttResult<TitleSyncFiles> {
    if let (Some(pkg_rel), Some(mut pkg_val)) = (&plan.package_json_rel, plan.package_json_val) {
        let pkg_obj = pkg_val.as_object_mut().expect("verified object");
        match pkg_obj.get_mut("window") {
            Some(Value::Object(win)) => {
                win.insert("title".to_string(), Value::String(new_title.to_string()));
            }
            None => {
                let mut win = Map::new();
                win.insert("title".to_string(), Value::String(new_title.to_string()));
                pkg_obj.insert("window".to_string(), Value::Object(win));
            }
            Some(other) => {
                return Err(AttError::validation(
                    "invalid_package_json",
                    format!(
                        "`{}` field `window` must be a JSON object, got {other}",
                        pkg_rel.display()
                    ),
                ));
            }
        }
        let serialized = serde_json::to_string_pretty(&pkg_val)?;
        atomic_write_bytes(&target_root.join(pkg_rel), serialized.as_bytes())?;
    }

    if let (Some(html_rel), Some(html_str)) = (&plan.entry_html_rel, &plan.entry_html_str) {
        let updated_html = replace_unique_title(html_str, new_title, &html_rel.to_string_lossy())?;
        atomic_write_bytes(&target_root.join(html_rel), updated_html.as_bytes())?;
    }

    Ok(TitleSyncFiles {
        package_json_rel: plan.package_json_rel,
        entry_html_rel: plan.entry_html_rel,
    })
}

pub fn sync_derived_title(
    layout: &RpgmLayout,
    target_root: &Path,
    new_title: &str,
) -> AttResult<TitleSyncFiles> {
    let plan = plan_title_sync(layout)?;
    apply_title_sync_plan(layout, target_root, plan, new_title)
}

pub fn verify_synced_title(
    target_root: &Path,
    synced: &TitleSyncFiles,
    expected_title: &str,
) -> AttResult<()> {
    if let Some(pkg_rel) = &synced.package_json_rel {
        let path = target_root.join(pkg_rel);
        let bytes = fs::read(&path).map_err(|err| {
            AttError::fatal(
                "write_back_roundtrip_failed",
                format!("failed to re-read `{}`: {err}", path.display()),
            )
        })?;
        let text = decode_optional_bom(&bytes, &pkg_rel.to_string_lossy())
            .map_err(|err| AttError::fatal("write_back_roundtrip_failed", err.to_string()))?;
        let val: Value = serde_json::from_str(text).map_err(|err| {
            AttError::fatal(
                "write_back_roundtrip_failed",
                format!("written `{}` is invalid JSON: {err}", path.display()),
            )
        })?;
        let actual = val
            .get("window")
            .and_then(|w| w.get("title"))
            .and_then(Value::as_str);
        if actual != Some(expected_title) {
            return Err(AttError::fatal(
                "write_back_roundtrip_failed",
                format!(
                    "`{}` window.title mismatch after write-back",
                    pkg_rel.display()
                ),
            ));
        }
    }

    if let Some(html_rel) = &synced.entry_html_rel {
        let path = target_root.join(html_rel);
        let bytes = fs::read(&path).map_err(|err| {
            AttError::fatal(
                "write_back_roundtrip_failed",
                format!("failed to re-read `{}`: {err}", path.display()),
            )
        })?;
        let html = decode_optional_bom(&bytes, &html_rel.to_string_lossy())
            .map_err(|err| AttError::fatal("write_back_roundtrip_failed", err.to_string()))?;
        let expected_escaped = escape_html_text(expected_title);
        let actual_tag_inner = extract_unique_title(html, &html_rel.to_string_lossy())
            .map_err(|err| AttError::fatal("write_back_roundtrip_failed", err.to_string()))?;
        if actual_tag_inner != expected_escaped {
            return Err(AttError::fatal(
                "write_back_roundtrip_failed",
                format!("`{}` <title> mismatch after write-back", html_rel.display()),
            ));
        }
    }

    Ok(())
}

fn resolve_package_main(
    src_pkg: &Path,
    canon_game_root: &Path,
    main_raw: &str,
    pkg_label: &str,
) -> AttResult<PathBuf> {
    if main_raw.contains("://") || main_raw.starts_with("//") {
        return Err(AttError::validation(
            "unsafe_package_main",
            format!("`{pkg_label}` main entry cannot be a remote URL: `{main_raw}`"),
        ));
    }
    if let Ok(url) = Url::parse(main_raw)
        && (!url.scheme().is_empty() || url.host().is_some())
    {
        return Err(AttError::validation(
            "unsafe_package_main",
            format!("`{pkg_label}` main entry cannot be a URL with scheme/host: `{main_raw}`"),
        ));
    }

    let path_part = main_raw.split(['?', '#']).next().unwrap_or(main_raw);
    let decoded = percent_decode_utf8(path_part, pkg_label)?;
    let pkg_dir = src_pkg.parent().unwrap_or(canon_game_root);
    let candidate = pkg_dir.join(Path::new(&decoded));
    if !candidate.exists() {
        return Ok(candidate);
    }
    let canon_candidate = fs::canonicalize(&candidate)?;
    if !canon_candidate.starts_with(canon_game_root) {
        return Err(AttError::validation(
            "unsafe_package_main",
            format!(
                "`{pkg_label}` main entry `{main_raw}` escapes game root `{}`",
                canon_game_root.display()
            ),
        ));
    }
    Ok(canon_candidate)
}

fn percent_decode_utf8(input: &str, label: &str) -> AttResult<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(AttError::validation(
                    "invalid_package_json",
                    format!("`{label}` main entry contains truncated percent escape"),
                ));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| {
                AttError::validation(
                    "invalid_package_json",
                    format!("`{label}` main entry contains invalid percent escape"),
                )
            })?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| {
                AttError::validation(
                    "invalid_package_json",
                    format!("`{label}` main entry contains invalid percent escape `%{hex}`"),
                )
            })?;
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| {
        AttError::validation(
            "invalid_package_json",
            format!("`{label}` main entry decoded to invalid UTF-8"),
        )
    })
}

fn replace_unique_title(html: &str, new_title: &str, label: &str) -> AttResult<String> {
    let (inner_start, inner_end) = find_unique_title_bounds(html, label)?;
    let escaped = escape_html_text(new_title);
    let mut out = String::with_capacity(html.len() + escaped.len());
    out.push_str(&html[..inner_start]);
    out.push_str(&escaped);
    out.push_str(&html[inner_end..]);
    Ok(out)
}

fn extract_unique_title<'a>(html: &'a str, label: &str) -> AttResult<&'a str> {
    let (inner_start, inner_end) = find_unique_title_bounds(html, label)?;
    Ok(&html[inner_start..inner_end])
}

fn find_unique_title_bounds(html: &str, label: &str) -> AttResult<(usize, usize)> {
    let matches = find_all_title_bounds(html);
    if matches.len() != 1 {
        return Err(AttError::validation(
            "invalid_entry_html_title",
            format!(
                "`{label}` must contain exactly one valid `<title>...</title>` element, found {}",
                matches.len()
            ),
        ));
    }
    Ok(matches[0])
}

/// 轻量 HTML 词法扫描器：跳过 `<!-- ... -->`、`<![CDATA[...]]>`、`<script>`、`<style>`、
/// `<textarea>`、`<template>`（含嵌套）以及标签引号属性值中的诱饵 `<title>`，
/// 并大小写不敏感地定位所有真实 `<title ...>...</title>` 元素的内容字节区间。
fn find_all_title_bounds(html: &str) -> Vec<(usize, usize)> {
    let bytes = html.as_bytes();
    let mut matches = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let Some(rel_lt) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        let lt = i + rel_lt;

        if bytes[lt..].starts_with(b"<!--") {
            if let Some(end_rel) = find_subslice(&bytes[lt + 4..], b"-->") {
                i = lt + 4 + end_rel + 3;
                continue;
            }
            break;
        }
        if bytes[lt..].starts_with(b"<![CDATA[") {
            if let Some(end_rel) = find_subslice(&bytes[lt + 9..], b"]]>") {
                i = lt + 9 + end_rel + 3;
                continue;
            }
            break;
        }
        if bytes.get(lt + 1) == Some(&b'!') || bytes.get(lt + 1) == Some(&b'?') {
            if let Some(gt) = find_tag_end(bytes, lt + 2) {
                i = gt + 1;
                continue;
            }
            break;
        }
        if bytes.get(lt + 1) == Some(&b'/') {
            if let Some(rel_gt) = bytes[lt + 2..].iter().position(|&b| b == b'>') {
                i = lt + 2 + rel_gt + 1;
                continue;
            }
            break;
        }

        if let Some((tag_name, name_end)) = read_open_tag_name(bytes, lt) {
            let Some(gt) = find_tag_end(bytes, name_end) else {
                break;
            };
            let self_closing = is_self_closing_tag(bytes, name_end, gt);
            let tag_lower = tag_name.to_ascii_lowercase();
            match tag_lower.as_str() {
                "script" | "style" | "textarea" => {
                    if self_closing {
                        i = gt + 1;
                    } else {
                        i = skip_raw_text_element(bytes, gt + 1, tag_lower.as_bytes());
                    }
                }
                "template" => {
                    if self_closing {
                        i = gt + 1;
                    } else {
                        i = skip_template_element(bytes, gt + 1);
                    }
                }
                "title" => {
                    if self_closing {
                        i = gt + 1;
                    } else {
                        let inner_start = gt + 1;
                        if let Some((close_start, close_end)) =
                            find_title_close_tag(bytes, inner_start)
                        {
                            matches.push((inner_start, close_start));
                            i = close_end;
                        } else {
                            break;
                        }
                    }
                }
                _ => {
                    i = gt + 1;
                }
            }
        } else {
            i = lt + 1;
        }
    }

    matches
}

fn read_open_tag_name(bytes: &[u8], lt: usize) -> Option<(&str, usize)> {
    let first = *bytes.get(lt + 1)?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let start = lt + 1;
    let mut end = start + 1;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b':' | b'_'))
    {
        end += 1;
    }
    // 标签名后必须紧跟空白、`>` 或 `/`
    let next = *bytes.get(end)?;
    if !(next.is_ascii_whitespace() || next == b'>' || next == b'/') {
        return None;
    }
    let name = std::str::from_utf8(&bytes[start..end]).ok()?;
    Some((name, end))
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(i),
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn is_self_closing_tag(bytes: &[u8], name_end: usize, gt: usize) -> bool {
    let mut i = gt;
    while i > name_end {
        i -= 1;
        if bytes[i].is_ascii_whitespace() {
            continue;
        }
        return bytes[i] == b'/';
    }
    false
}

fn skip_raw_text_element(bytes: &[u8], start: usize, tag_lower: &[u8]) -> usize {
    let mut i = start;
    while i + 2 + tag_lower.len() < bytes.len() {
        let Some(rel_lt) = bytes[i..].iter().position(|&b| b == b'<') else {
            return bytes.len();
        };
        let lt = i + rel_lt;
        if bytes.get(lt + 1) == Some(&b'/')
            && lt + 2 + tag_lower.len() <= bytes.len()
            && bytes[lt + 2..lt + 2 + tag_lower.len()].eq_ignore_ascii_case(tag_lower)
        {
            let after = lt + 2 + tag_lower.len();
            if bytes
                .get(after)
                .is_some_and(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
                && let Some(rel_gt) = bytes[after..].iter().position(|&b| b == b'>')
            {
                return after + rel_gt + 1;
            }
        }
        i = lt + 1;
    }
    bytes.len()
}

fn skip_template_element(bytes: &[u8], start: usize) -> usize {
    let mut depth = 1usize;
    let mut i = start;
    while i < bytes.len() && depth > 0 {
        let Some(rel_lt) = bytes[i..].iter().position(|&b| b == b'<') else {
            return bytes.len();
        };
        let lt = i + rel_lt;
        if bytes[lt..].starts_with(b"<!--") {
            if let Some(end_rel) = find_subslice(&bytes[lt + 4..], b"-->") {
                i = lt + 4 + end_rel + 3;
                continue;
            }
            return bytes.len();
        }
        if bytes[lt..].starts_with(b"<![CDATA[") {
            if let Some(end_rel) = find_subslice(&bytes[lt + 9..], b"]]>") {
                i = lt + 9 + end_rel + 3;
                continue;
            }
            return bytes.len();
        }
        if bytes.get(lt + 1) == Some(&b'/') {
            let tpl = b"template";
            if lt + 2 + tpl.len() <= bytes.len()
                && bytes[lt + 2..lt + 2 + tpl.len()].eq_ignore_ascii_case(tpl)
            {
                let after = lt + 2 + tpl.len();
                if bytes
                    .get(after)
                    .is_some_and(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
                {
                    if let Some(rel_gt) = bytes[after..].iter().position(|&b| b == b'>') {
                        depth -= 1;
                        i = after + rel_gt + 1;
                        continue;
                    }
                    return bytes.len();
                }
            }
            if let Some(rel_gt) = bytes[lt + 2..].iter().position(|&b| b == b'>') {
                i = lt + 2 + rel_gt + 1;
            } else {
                return bytes.len();
            }
            continue;
        }
        if let Some((tag_name, name_end)) = read_open_tag_name(bytes, lt) {
            let Some(gt) = find_tag_end(bytes, name_end) else {
                return bytes.len();
            };
            let self_closing = is_self_closing_tag(bytes, name_end, gt);
            let tag_lower = tag_name.to_ascii_lowercase();
            match tag_lower.as_str() {
                "template" if !self_closing => {
                    depth += 1;
                    i = gt + 1;
                }
                "script" | "style" | "textarea" if !self_closing => {
                    i = skip_raw_text_element(bytes, gt + 1, tag_lower.as_bytes());
                }
                _ => {
                    i = gt + 1;
                }
            }
        } else {
            i = lt + 1;
        }
    }
    i
}

fn find_title_close_tag(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut i = start;
    while i + 7 < bytes.len() {
        let rel_lt = bytes[i..].iter().position(|&b| b == b'<')?;
        let lt = i + rel_lt;
        if bytes.get(lt + 1) == Some(&b'/')
            && lt + 7 <= bytes.len()
            && bytes[lt + 2..lt + 7].eq_ignore_ascii_case(b"title")
        {
            let mut j = lt + 7;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'>') {
                return Some((lt, j + 1));
            }
        }
        i = lt + 1;
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn escape_html_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn decode_optional_bom<'a>(bytes: &'a [u8], label: &str) -> AttResult<&'a str> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        AttError::validation(
            "invalid_utf8",
            format!("`{label}` is not valid UTF-8: {err}"),
        )
    })?;
    Ok(text.strip_prefix('\u{FEFF}').unwrap_or(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexer_skips_comment_script_style_textarea_template_and_attr_decoys() {
        let html = concat!(
            "<!doctype html><html><head>",
            "<!-- <title>comment decoy</title> -->",
            "<meta content=\"<title>attr decoy</title>\">",
            "<style>/* <title>style decoy</title> */</style>",
            "<script>const t = '<TITLE>script decoy</TITLE>';</script>",
            "<textarea><title>textarea decoy</title></textarea>",
            "<template><template></template><title>nested template decoy</title></template>",
            "<title2>wrong tag</title2>",
            "<TITLE lang=\"ja\">Real Title</TITLE>",
            "</head><body></body></html>"
        );
        let bounds = find_all_title_bounds(html);
        assert_eq!(bounds.len(), 1);
        assert_eq!(&html[bounds[0].0..bounds[0].1], "Real Title");

        let replaced = replace_unique_title(html, "新标题 & <测试>", "index.html").unwrap();
        assert!(replaced.contains("<TITLE lang=\"ja\">新标题 &amp; &lt;测试&gt;</TITLE>"));
        assert!(replaced.contains("<!-- <title>comment decoy</title> -->"));
        assert!(replaced.contains("const t = '<TITLE>script decoy</TITLE>';"));
    }

    #[test]
    fn lexer_detects_multiple_real_titles_and_missing_titles() {
        let dup = "<html><head><title>A</title><TITLE>B</TITLE></head></html>";
        assert_eq!(find_all_title_bounds(dup).len(), 2);
        assert!(find_unique_title_bounds(dup, "index.html").is_err());

        let only_decoy =
            "<html><head><!-- <title>A</title> --><script><title>B</title></script></head></html>";
        assert_eq!(find_all_title_bounds(only_decoy).len(), 0);
        assert!(find_unique_title_bounds(only_decoy, "index.html").is_err());
    }
}
