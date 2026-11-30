use std::fs;
use std::path::{Path, PathBuf};

use pcre2::bytes::RegexBuilder as Pcre2RegexBuilder;
use serde_json::{Map, Value};
use url::Url;

use crate::adapter::atomic_write_bytes;
use crate::adapter::rpg_maker::RpgmLayout;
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
}

pub fn plan_title_sync(layout: &RpgmLayout) -> AttResult<TitleSyncPlan> {
    let mut pkg_candidates: Vec<PathBuf> = vec![PathBuf::from("package.json")];
    if layout.content_root != layout.game_root {
        pkg_candidates.push(PathBuf::from("www").join("package.json"));
    }

    let mut selected_pkg_rel: Option<PathBuf> = None;
    let mut selected_pkg_val: Option<Value> = None;
    let mut entry_html_rel: Option<PathBuf> = None;

    let canon_game_root = fs::canonicalize(&layout.game_root)?;

    for rel in &pkg_candidates {
        let src_pkg = layout.game_root.join(rel);
        if !src_pkg.is_file() {
            continue;
        }
        let bytes = fs::read(&src_pkg)?;
        let text = decode_optional_bom(&bytes, &rel.to_string_lossy())?;
        let val: Value = serde_json::from_str(text).map_err(|err| {
            AttError::validation(
                "invalid_package_json",
                format!("`{}` is not valid JSON: {err}", rel.display()),
            )
        })?;
        if !val.is_object() {
            return Err(AttError::validation(
                "invalid_package_json",
                format!("`{}` must be a JSON object", rel.display()),
            ));
        }
        if selected_pkg_rel.is_none() {
            selected_pkg_rel = Some(rel.clone());
            selected_pkg_val = Some(val.clone());
        }

        if let Some(main_raw) = val.get("main").and_then(Value::as_str)
            && !main_raw.trim().is_empty()
        {
            let resolved_src_html = resolve_package_main(
                &src_pkg,
                &canon_game_root,
                main_raw.trim(),
                &rel.to_string_lossy(),
            )?;
            if resolved_src_html.is_file() {
                let rel_html = resolved_src_html
                    .strip_prefix(&canon_game_root)
                    .map_err(|err| {
                        AttError::validation(
                            "unsafe_package_main",
                            format!("`{}` main entry escaped game root: {err}", rel.display()),
                        )
                    })?
                    .to_path_buf();
                selected_pkg_rel = Some(rel.clone());
                selected_pkg_val = Some(val);
                entry_html_rel = Some(rel_html);
                break;
            }
        }
    }

    // If a package.json existed with an explicit `main` that did not resolve to any existing file:
    if let (Some(pkg_rel), Some(pkg_val)) = (&selected_pkg_rel, &selected_pkg_val)
        && entry_html_rel.is_none()
        && let Some(main_raw) = pkg_val.get("main").and_then(Value::as_str)
        && !main_raw.trim().is_empty()
    {
        return Err(AttError::validation(
            "missing_entry_html",
            format!(
                "`{}` points `main` to missing entry HTML `{}`",
                pkg_rel.display(),
                main_raw
            ),
        ));
    }

    if entry_html_rel.is_none() {
        let fallback = if layout.content_root != layout.game_root {
            PathBuf::from("www").join("index.html")
        } else {
            PathBuf::from("index.html")
        };
        if layout.game_root.join(&fallback).is_file() {
            entry_html_rel = Some(fallback);
        }
    }

    if let (Some(pkg_rel), Some(pkg_val)) = (&selected_pkg_rel, &selected_pkg_val)
        && let Some(window_val) = pkg_val.get("window")
        && !window_val.is_object()
    {
        return Err(AttError::validation(
            "invalid_package_json",
            format!(
                "`{}` field `window` must be a JSON object, got {window_val}",
                pkg_rel.display()
            ),
        ));
    }

    let entry_html_str = if let Some(ref html_rel) = entry_html_rel {
        let src_html = layout.game_root.join(html_rel);
        let bytes = fs::read(&src_html)?;
        let html_label = html_rel.to_string_lossy();
        let html_str = decode_optional_bom(&bytes, &html_label)?;
        find_unique_lowercase_title_bounds(html_str, &html_label)?;
        Some(html_str.to_string())
    } else {
        None
    };

    Ok(TitleSyncPlan {
        package_json_rel: selected_pkg_rel,
        package_json_val: selected_pkg_val,
        entry_html_rel,
        entry_html_str,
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
        let updated_html =
            replace_unique_lowercase_title(html_str, new_title, &html_rel.to_string_lossy())?;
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
        let expected_tag_inner = extract_unique_lowercase_title(html, &html_rel.to_string_lossy())
            .map_err(|err| AttError::fatal("write_back_roundtrip_failed", err.to_string()))?;
        if expected_tag_inner != expected_escaped {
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

fn replace_unique_lowercase_title(html: &str, new_title: &str, label: &str) -> AttResult<String> {
    let (inner_start, inner_end) = find_unique_lowercase_title_bounds(html, label)?;
    let escaped = escape_html_text(new_title);
    let mut out = String::with_capacity(html.len() + escaped.len());
    out.push_str(&html[..inner_start]);
    out.push_str(&escaped);
    out.push_str(&html[inner_end..]);
    Ok(out)
}

fn extract_unique_lowercase_title<'a>(html: &'a str, label: &str) -> AttResult<&'a str> {
    let (inner_start, inner_end) = find_unique_lowercase_title_bounds(html, label)?;
    Ok(&html[inner_start..inner_end])
}

fn find_unique_lowercase_title_bounds(html: &str, label: &str) -> AttResult<(usize, usize)> {
    let re = Pcre2RegexBuilder::new()
        .utf(true)
        .ucp(true)
        .caseless(true)
        .dotall(true)
        .build(r"<title(?:\s[^>]*)?>.*?</title>")
        .expect("valid title regex");

    let mut matches = Vec::new();
    for cap_res in re.captures_iter(html.as_bytes()) {
        let caps = cap_res.map_err(|err| {
            AttError::validation(
                "invalid_entry_html_title",
                format!("`{label}` failed scanning `<title>`: {err}"),
            )
        })?;
        if let Some(m) = caps.get(0) {
            matches.push((m.start(), m.end()));
        }
    }

    if matches.len() != 1 {
        return Err(AttError::validation(
            "invalid_entry_html_title",
            format!(
                "`{label}` must contain exactly one `<title>...</title>` element, found {}",
                matches.len()
            ),
        ));
    }

    let (start, end) = matches[0];
    let slice = &html[start..end];
    if !slice.starts_with("<title") || !slice.ends_with("</title>") {
        return Err(AttError::validation(
            "invalid_entry_html_title",
            format!("`{label}` `<title>...</title>` element must be strictly lowercase"),
        ));
    }
    let open_close = slice.find('>').ok_or_else(|| {
        AttError::validation(
            "invalid_entry_html_title",
            format!("`{label}` malformed `<title>` opening tag"),
        )
    })?;
    let tag_prefix = &slice[..open_close];
    let after_name = &tag_prefix["<title".len()..];
    if !after_name.is_empty() && !after_name.chars().next().is_some_and(char::is_whitespace) {
        return Err(AttError::validation(
            "invalid_entry_html_title",
            format!("`{label}` malformed `<title>` opening tag"),
        ));
    }

    let inner_start = start + open_close + 1;
    let inner_end = end - "</title>".len();
    Ok((inner_start, inner_end))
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
