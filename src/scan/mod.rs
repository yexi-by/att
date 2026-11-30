use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use aho_corasick::{AhoCorasickBuilder, MatchKind};
use icu_properties::{
    CodePointMapData,
    props::{GeneralCategory, GeneralCategoryGroup, Script},
};
use pcre2::bytes::{Regex as Pcre2Regex, RegexBuilder as Pcre2RegexBuilder};
use rayon::prelude::*;
use serde::Serialize;
use serde_json::Value;

use crate::adapter::atomic_write_bytes;
use crate::adapter::rpg_maker::database::{ALL_STANDARD_DB_FILES, parse_canonical_map_id};
use crate::adapter::rpg_maker::rules::ExtractRules;
use crate::adapter::rpg_maker::{parse_plugins_js, read_rpgm_json};
use crate::error::{AttError, AttResult};
use crate::ir::EngineFlavor;
use crate::llm::prompt::{
    CharacterCard, CharacterCardsFile, CharacterGender, TermEntry, TermsFile,
};

#[derive(Debug, Clone, Serialize)]
pub struct CustomJsonCandidate {
    pub file: String,
    pub path: String,
    pub decode_json: bool,
    pub count: usize,
    pub samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginParamCandidate {
    pub plugin: String,
    pub path: String,
    pub decode_json: bool,
    pub count: usize,
    pub samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Event356Candidate {
    pub command_verb: String,
    pub count: usize,
    pub samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Event357Candidate {
    pub plugin: String,
    pub command: String,
    pub parameter: usize,
    pub path: String,
    pub decode_json: bool,
    pub count: usize,
    pub samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MvSpeakerPatternCandidate {
    pub pattern: String,
    pub label: String,
    pub count: usize,
    pub samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProperNounCandidate {
    pub text: String,
    pub count: usize,
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub flavor: EngineFlavor,
    pub source_root: String,
    pub content_root: String,
    pub files_scanned: usize,
    pub standard_data_files: Vec<String>,
    pub canonical_maps_count: usize,
    pub custom_json_candidates: Vec<CustomJsonCandidate>,
    pub total_plugins: usize,
    pub active_plugins: usize,
    pub plugin_candidates: Vec<PluginParamCandidate>,
    pub event_356_candidates: Vec<Event356Candidate>,
    pub event_357_candidates: Vec<Event357Candidate>,
    pub comment_108_408_blocks: usize,
    pub comment_108_408_samples: Vec<String>,
    pub script_355_655_blocks: usize,
    pub script_355_655_literals: Vec<String>,
    pub mv_speaker_patterns: Vec<MvSpeakerPatternCandidate>,
    pub proper_nouns: Vec<ProperNounCandidate>,
}

#[derive(Debug, Clone)]
struct ActorPreFill {
    index: usize,
    name: String,
    nickname: Option<String>,
    profile: Option<String>,
}

#[derive(Default)]
struct PerFileScanData {
    standard_file: Option<String>,
    is_canonical_map: bool,
    custom_hits: Vec<(String, String, bool, String)>,
    ev356_hits: Vec<(String, String)>,
    ev357_hits: Vec<(String, String, String, bool, String)>,
    comment_blocks: usize,
    comment_samples: Vec<String>,
    script_blocks: usize,
    script_literals: Vec<String>,
    mv_speaker_hits: Vec<(usize, String)>,
    noun_defs: Vec<(String, String)>,
    actors: Vec<ActorPreFill>,
    corpus_texts: Vec<String>,
}

const TECHNICAL_KEYS: &[&str] = &[
    "switchid",
    "switches",
    "variableid",
    "variables",
    "se",
    "bgm",
    "bgs",
    "me",
    "image",
    "images",
    "img",
    "picture",
    "icon",
    "color",
    "opacity",
    "x",
    "y",
    "width",
    "height",
    "volume",
    "pitch",
    "pan",
    "fontsize",
    "blendmode",
    "offsetx",
    "offsety",
    "commoneventid",
    "actorid",
    "skillid",
    "itemid",
    "weaponid",
    "armorid",
    "enemyid",
    "stateid",
    "mapid",
    "regionid",
    "enabled",
    "visible",
    "debug",
    "version",
];

pub fn scan_rpg_maker(
    source_root: &Path,
    flavor: Option<EngineFlavor>,
    emit_scaffold: Option<&Path>,
) -> AttResult<ScanReport> {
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

    let (resolved_flavor, content_root) = resolve_scan_layout(source_root, flavor)?;
    let data_dir = content_root.join("data");

    let mut data_json_files: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(&data_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.ends_with(".json") {
            continue;
        }
        data_json_files.push((name, path));
    }
    data_json_files.sort_by(|a, b| a.0.cmp(&b.0));

    let mv_patterns = build_mv_speaker_patterns();

    let per_file_results: Vec<PerFileScanData> = data_json_files
        .par_iter()
        .map(|(file_name, path)| {
            scan_single_data_file(file_name, path, resolved_flavor, &mv_patterns)
        })
        .collect::<AttResult<Vec<_>>>()?;

    type Ev357Key = (String, String, String, bool);
    type AggBucket = (usize, BTreeSet<String>);

    let mut standard_data_files = Vec::new();
    let mut canonical_maps_count = 0usize;
    let mut custom_agg: BTreeMap<(String, String, bool), AggBucket> = BTreeMap::new();
    let mut ev356_agg: BTreeMap<String, AggBucket> = BTreeMap::new();
    let mut ev357_agg: BTreeMap<Ev357Key, AggBucket> = BTreeMap::new();
    let mut comment_108_408_blocks = 0usize;
    let mut comment_samples_set: BTreeSet<String> = BTreeSet::new();
    let mut script_355_655_blocks = 0usize;
    let mut script_literals_set: BTreeSet<String> = BTreeSet::new();
    let mut mv_spk_agg: Vec<(usize, BTreeSet<String>)> =
        vec![(0, BTreeSet::new()); mv_patterns.len()];
    let mut noun_sources: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
    let mut actors: Vec<ActorPreFill> = Vec::new();
    let mut corpus_texts: Vec<String> = Vec::new();

    for res in per_file_results {
        if let Some(std_name) = res.standard_file {
            standard_data_files.push(std_name);
        }
        if res.is_canonical_map {
            canonical_maps_count += 1;
        }
        for (file, path_tmpl, decode_json, sample) in res.custom_hits {
            let entry = custom_agg
                .entry((file, path_tmpl, decode_json))
                .or_default();
            entry.0 += 1;
            if entry.1.len() < 5 {
                entry.1.insert(truncate_sample(&sample, 80));
            }
        }
        for (verb, sample) in res.ev356_hits {
            let entry = ev356_agg.entry(verb).or_default();
            entry.0 += 1;
            if entry.1.len() < 5 {
                entry.1.insert(truncate_sample(&sample, 80));
            }
        }
        for (plugin, command, path_tmpl, decode_json, sample) in res.ev357_hits {
            let entry = ev357_agg
                .entry((plugin, command, path_tmpl, decode_json))
                .or_default();
            entry.0 += 1;
            if entry.1.len() < 5 {
                entry.1.insert(truncate_sample(&sample, 80));
            }
        }
        comment_108_408_blocks += res.comment_blocks;
        for s in res.comment_samples {
            if comment_samples_set.len() < 10 {
                comment_samples_set.insert(s);
            }
        }
        script_355_655_blocks += res.script_blocks;
        for lit in res.script_literals {
            if script_literals_set.len() < 30 {
                script_literals_set.insert(lit);
            }
        }
        for (pat_idx, sample) in res.mv_speaker_hits {
            let entry = &mut mv_spk_agg[pat_idx];
            entry.0 += 1;
            if entry.1.len() < 5 {
                entry.1.insert(sample);
            }
        }
        for (noun, source_tag) in res.noun_defs {
            let entry = noun_sources.entry(noun).or_default();
            entry.0 += 1;
            entry.1.insert(source_tag);
        }
        actors.extend(res.actors);
        corpus_texts.extend(res.corpus_texts);
    }

    standard_data_files.sort();
    actors.sort_by_key(|a| a.index);

    // Scan js/plugins.js
    let mut files_scanned = data_json_files.len();
    let mut total_plugins = 0usize;
    let mut active_plugins = 0usize;
    let mut plugin_agg: BTreeMap<(String, String, bool), (usize, BTreeSet<String>)> =
        BTreeMap::new();

    let plugins_path = content_root.join("js").join("plugins.js");
    if plugins_path.is_file() {
        files_scanned += 1;
        let parsed = parse_plugins_js(&plugins_path)?;
        total_plugins = parsed.plugins.len();
        for p_val in &parsed.plugins {
            let p_obj = p_val.as_object().expect("validated object");
            let status = p_obj
                .get("status")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !status {
                continue;
            }
            active_plugins += 1;
            let name = p_obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let params = p_obj.get("parameters").expect("validated object");
            let mut hits = Vec::new();
            collect_candidate_paths(params, "", false, true, &mut hits);
            for (path_tmpl, decode_json, sample) in hits {
                let entry = plugin_agg
                    .entry((name.clone(), path_tmpl, decode_json))
                    .or_default();
                entry.0 += 1;
                if entry.1.len() < 5 {
                    entry.1.insert(truncate_sample(&sample, 80));
                }
            }
        }
    }

    // Count mention occurrences of proper nouns across collected corpus_texts using Aho-Corasick
    if !noun_sources.is_empty() && !corpus_texts.is_empty() {
        let patterns: Vec<String> = noun_sources.keys().cloned().collect();
        if let Ok(ac) = AhoCorasickBuilder::new()
            .match_kind(MatchKind::LeftmostLongest)
            .build(&patterns)
        {
            let mention_counts: Vec<usize> = corpus_texts
                .par_iter()
                .fold(
                    || vec![0usize; patterns.len()],
                    |mut acc, text| {
                        for mat in ac.find_iter(text) {
                            acc[mat.pattern().as_usize()] += 1;
                        }
                        acc
                    },
                )
                .reduce(
                    || vec![0usize; patterns.len()],
                    |mut a, b| {
                        for (x, y) in a.iter_mut().zip(b.iter()) {
                            *x += *y;
                        }
                        a
                    },
                );
            for (pat, m_cnt) in patterns.iter().zip(mention_counts) {
                if let Some(entry) = noun_sources.get_mut(pat) {
                    entry.0 += m_cnt;
                }
            }
        }
    }

    let custom_json_candidates: Vec<CustomJsonCandidate> = custom_agg
        .into_iter()
        .map(
            |((file, path, decode_json), (count, samples))| CustomJsonCandidate {
                file,
                path,
                decode_json,
                count,
                samples: samples.into_iter().collect(),
            },
        )
        .collect();

    let plugin_candidates: Vec<PluginParamCandidate> = plugin_agg
        .into_iter()
        .map(
            |((plugin, path, decode_json), (count, samples))| PluginParamCandidate {
                plugin,
                path,
                decode_json,
                count,
                samples: samples.into_iter().collect(),
            },
        )
        .collect();

    let event_356_candidates: Vec<Event356Candidate> = ev356_agg
        .into_iter()
        .map(|(command_verb, (count, samples))| Event356Candidate {
            command_verb,
            count,
            samples: samples.into_iter().collect(),
        })
        .collect();

    let event_357_candidates: Vec<Event357Candidate> = ev357_agg
        .into_iter()
        .map(
            |((plugin, command, path, decode_json), (count, samples))| Event357Candidate {
                plugin,
                command,
                parameter: 3,
                path,
                decode_json,
                count,
                samples: samples.into_iter().collect(),
            },
        )
        .collect();

    let mv_speaker_patterns: Vec<MvSpeakerPatternCandidate> = mv_patterns
        .into_iter()
        .zip(mv_spk_agg)
        .filter(|(_, (count, _))| *count > 0)
        .map(
            |((label, pattern, _), (count, samples))| MvSpeakerPatternCandidate {
                pattern: pattern.to_string(),
                label: label.to_string(),
                count,
                samples: samples.into_iter().collect(),
            },
        )
        .collect();

    let mut proper_nouns: Vec<ProperNounCandidate> = noun_sources
        .into_iter()
        .map(|(text, (count, sources))| ProperNounCandidate {
            text,
            count,
            sources: sources.into_iter().collect(),
        })
        .collect();
    proper_nouns.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.text.cmp(&b.text)));

    let report = ScanReport {
        flavor: resolved_flavor,
        source_root: source_root.to_string_lossy().into_owned(),
        content_root: content_root.to_string_lossy().into_owned(),
        files_scanned,
        standard_data_files,
        canonical_maps_count,
        custom_json_candidates,
        total_plugins,
        active_plugins,
        plugin_candidates,
        event_356_candidates,
        event_357_candidates,
        comment_108_408_blocks,
        comment_108_408_samples: comment_samples_set.into_iter().collect(),
        script_355_655_blocks,
        script_355_655_literals: script_literals_set.into_iter().collect(),
        mv_speaker_patterns,
        proper_nouns,
    };

    if let Some(scaffold_dir) = emit_scaffold {
        emit_scaffold_files(scaffold_dir, &report, &actors)?;
    }

    Ok(report)
}

fn resolve_scan_layout(
    source_root: &Path,
    flavor: Option<EngineFlavor>,
) -> AttResult<(EngineFlavor, PathBuf)> {
    let canon_source = fs::canonicalize(source_root)?;
    let www_dir = source_root.join("www");
    let www_data = www_dir.join("data");
    let root_data = source_root.join("data");

    let has_www_data = www_data.is_dir();
    let has_root_data = root_data.is_dir();
    let has_www_sys = www_data.join("System.json").is_file();
    let has_root_sys = root_data.join("System.json").is_file();

    let (resolved_flavor, content_root) = match flavor {
        Some(EngineFlavor::Mv) => {
            let content = if has_www_data {
                let canon_www = fs::canonicalize(&www_data)?;
                if !canon_www.starts_with(&canon_source) {
                    return Err(AttError::validation(
                        "invalid_rpgm_layout",
                        "MV `www/data` symlink escapes source_root",
                    ));
                }
                www_dir
            } else if has_root_data {
                let canon_data = fs::canonicalize(&root_data)?;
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
                        "MV source_root `{}` missing `www/data` and `data`",
                        source_root.display()
                    ),
                ));
            };
            let has_mv_core = content.join("js").join("rpg_core.js").is_file();
            let has_mz_core = content.join("js").join("rmmz_core.js").is_file();
            if has_mz_core && !has_mv_core {
                return Err(AttError::validation(
                    "flavor_mismatch",
                    "source directory contains `js/rmmz_core.js` (MZ), conflicting with `--flavor mv`",
                ));
            }
            (EngineFlavor::Mv, content)
        }
        Some(EngineFlavor::Mz) => {
            if !has_root_data {
                return Err(AttError::validation(
                    "invalid_rpgm_layout",
                    format!(
                        "MZ source_root `{}` missing `data` directory",
                        source_root.display()
                    ),
                ));
            }
            let canon_data = fs::canonicalize(&root_data)?;
            if !canon_data.starts_with(&canon_source) {
                return Err(AttError::validation(
                    "invalid_rpgm_layout",
                    "MZ `data` symlink escapes source_root",
                ));
            }
            let has_mv_core = source_root.join("js").join("rpg_core.js").is_file();
            let has_mz_core = source_root.join("js").join("rmmz_core.js").is_file();
            if has_mv_core && !has_mz_core {
                return Err(AttError::validation(
                    "flavor_mismatch",
                    "source directory contains `js/rpg_core.js` (MV), conflicting with `--flavor mz`",
                ));
            }
            (EngineFlavor::Mz, source_root.to_path_buf())
        }
        None => {
            if has_www_sys && has_root_sys {
                return Err(AttError::validation(
                    "ambiguous_rpgm_layout",
                    "both `www/data/System.json` and `data/System.json` exist; specify `--flavor`",
                ));
            }
            let content = if has_www_data {
                let canon_www = fs::canonicalize(&www_data)?;
                if !canon_www.starts_with(&canon_source) {
                    return Err(AttError::validation(
                        "invalid_rpgm_layout",
                        "MV `www/data` symlink escapes source_root",
                    ));
                }
                www_dir
            } else if has_root_data {
                let canon_data = fs::canonicalize(&root_data)?;
                if !canon_data.starts_with(&canon_source) {
                    return Err(AttError::validation(
                        "invalid_rpgm_layout",
                        "RPG Maker `data` symlink escapes source_root",
                    ));
                }
                source_root.to_path_buf()
            } else {
                return Err(AttError::validation(
                    "invalid_rpgm_layout",
                    format!(
                        "source_root `{}` missing `www/data` and `data`",
                        source_root.display()
                    ),
                ));
            };

            let has_mv_core = content.join("js").join("rpg_core.js").is_file();
            let has_mz_core = content.join("js").join("rmmz_core.js").is_file();
            if has_mv_core && has_mz_core {
                return Err(AttError::validation(
                    "ambiguous_rpgm_flavor",
                    "both `js/rpg_core.js` and `js/rmmz_core.js` exist; pass `--flavor` explicitly",
                ));
            }
            let inferred = if has_mz_core {
                EngineFlavor::Mz
            } else if has_mv_core || content != source_root {
                EngineFlavor::Mv
            } else {
                return Err(AttError::validation(
                    "missing_flavor",
                    "unable to infer MV vs MZ without core scripts or `www/`; pass `--flavor <mv|mz>`",
                ));
            };
            (inferred, content)
        }
    };

    let sys_path = content_root.join("data").join("System.json");
    if !sys_path.is_file() {
        return Err(AttError::validation(
            "missing_system_json",
            format!(
                "missing required `data/System.json` in `{}`",
                content_root.display()
            ),
        ));
    }
    let sys_val = read_rpgm_json(&sys_path, "data/System.json")?;
    if !sys_val.is_object() {
        return Err(AttError::validation(
            "invalid_system_json",
            "`data/System.json` must be a JSON object",
        ));
    }

    Ok((resolved_flavor, content_root))
}

fn build_mv_speaker_patterns() -> Vec<(&'static str, &'static str, Pcre2Regex)> {
    let defs = [
        ("backslash_N_angle", r"\A\\N<(?<speaker>[^>]*)>"),
        ("cjk_brackets_full_line", r"\A【(?<speaker>[^】]+)】\z"),
        ("ascii_brackets_prefix", r"\A\[(?<speaker>[^\]\r\n]+)\]"),
    ];
    defs.into_iter()
        .map(|(label, pat)| {
            let re = Pcre2RegexBuilder::new()
                .utf(true)
                .ucp(true)
                .build(pat)
                .expect("valid built-in speaker regex");
            (label, pat, re)
        })
        .collect()
}

fn scan_single_data_file(
    file_name: &str,
    path: &Path,
    flavor: EngineFlavor,
    mv_patterns: &[(&str, &str, Pcre2Regex)],
) -> AttResult<PerFileScanData> {
    let mut out = PerFileScanData::default();
    let val = read_rpgm_json(path, &format!("data/{file_name}"))?;

    if ALL_STANDARD_DB_FILES.contains(&file_name) {
        out.standard_file = Some(file_name.to_string());
        match file_name {
            "Actors.json" | "Classes.json" | "Skills.json" | "Items.json" | "Weapons.json"
            | "Armors.json" | "Enemies.json" | "States.json" => {
                if let Some(arr) = val.as_array() {
                    let src_tag = file_name
                        .strip_suffix(".json")
                        .unwrap_or(file_name)
                        .to_ascii_lowercase();
                    for (idx, item) in arr.iter().enumerate() {
                        let Some(obj) = item.as_object() else {
                            continue;
                        };
                        if let Some(name) = obj.get("name").and_then(Value::as_str)
                            && !name.trim().is_empty()
                            && has_natural_letter(name)
                        {
                            out.noun_defs
                                .push((name.trim().to_string(), src_tag.clone()));
                        }
                        if file_name == "Actors.json"
                            && let Some(name) = obj.get("name").and_then(Value::as_str)
                            && !name.trim().is_empty()
                        {
                            let nickname = obj
                                .get("nickname")
                                .and_then(Value::as_str)
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            let profile = obj
                                .get("profile")
                                .and_then(Value::as_str)
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            out.actors.push(ActorPreFill {
                                index: idx,
                                name: name.trim().to_string(),
                                nickname,
                                profile,
                            });
                        }
                        for field in [
                            "description",
                            "profile",
                            "message1",
                            "message2",
                            "message3",
                            "message4",
                        ] {
                            if let Some(text) = obj.get(field).and_then(Value::as_str)
                                && !text.trim().is_empty()
                            {
                                out.corpus_texts.push(text.to_string());
                            }
                        }
                    }
                }
            }
            "CommonEvents.json" => {
                if let Some(arr) = val.as_array() {
                    for item in arr {
                        if let Some(list) = item.get("list").and_then(Value::as_array) {
                            scan_event_list(list, flavor, mv_patterns, &mut out);
                        }
                    }
                }
            }
            "Troops.json" => {
                if let Some(arr) = val.as_array() {
                    for item in arr {
                        if let Some(pages) = item.get("pages").and_then(Value::as_array) {
                            for page in pages {
                                if let Some(list) = page.get("list").and_then(Value::as_array) {
                                    scan_event_list(list, flavor, mv_patterns, &mut out);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        return Ok(out);
    }

    if parse_canonical_map_id(file_name).is_some() {
        out.is_canonical_map = true;
        if let Some(events) = val.get("events").and_then(Value::as_array) {
            for ev in events {
                let Some(pages) = ev.get("pages").and_then(Value::as_array) else {
                    continue;
                };
                for page in pages {
                    if let Some(list) = page.get("list").and_then(Value::as_array) {
                        scan_event_list(list, flavor, mv_patterns, &mut out);
                    }
                }
            }
        }
        return Ok(out);
    }

    // Custom `.json` file in `data/`
    let mut hits = Vec::new();
    collect_candidate_paths(&val, "", false, false, &mut hits);
    for (path_tmpl, decode_json, sample) in hits {
        out.custom_hits
            .push((file_name.to_string(), path_tmpl, decode_json, sample));
    }

    Ok(out)
}

fn scan_event_list(
    list: &[Value],
    flavor: EngineFlavor,
    mv_patterns: &[(&str, &str, Pcre2Regex)],
    out: &mut PerFileScanData,
) {
    let mut i = 0usize;
    while i < list.len() {
        let Some(cmd) = list[i].as_object() else {
            i += 1;
            continue;
        };
        let Some(code) = cmd.get("code").and_then(Value::as_i64) else {
            i += 1;
            continue;
        };
        let params = cmd
            .get("parameters")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        match code {
            101 => {
                if flavor == EngineFlavor::Mz
                    && let Some(spk) = params.get(4).and_then(Value::as_str)
                    && !spk.trim().is_empty()
                {
                    out.noun_defs
                        .push((spk.trim().to_string(), "speaker".to_string()));
                }
                let mut scan = i + 1;
                let mut first_401: Option<&str> = None;
                while scan < list.len() {
                    let Some(c2) = list[scan].as_object() else {
                        break;
                    };
                    if c2.get("code").and_then(Value::as_i64) != Some(401) {
                        break;
                    }
                    if let Some(line) = c2
                        .get("parameters")
                        .and_then(Value::as_array)
                        .and_then(|p| p.first())
                        .and_then(Value::as_str)
                    {
                        if first_401.is_none() {
                            first_401 = Some(line);
                        }
                        if !line.trim().is_empty() {
                            out.corpus_texts.push(line.to_string());
                        }
                    }
                    scan += 1;
                }
                if flavor == EngineFlavor::Mv
                    && let Some(line0) = first_401
                {
                    for (pat_idx, (_, _, re)) in mv_patterns.iter().enumerate() {
                        if let Ok(Some(caps)) = re.captures(line0.as_bytes())
                            && let Some(ms) = caps.name("speaker")
                        {
                            let raw_spk = &line0[ms.start()..ms.end()];
                            let trimmed = raw_spk.trim();
                            if !trimmed.is_empty() {
                                out.mv_speaker_hits.push((pat_idx, trimmed.to_string()));
                                out.noun_defs
                                    .push((trimmed.to_string(), "speaker".to_string()));
                            }
                            break;
                        }
                    }
                }
                i = scan;
                continue;
            }
            102 => {
                if let Some(choices) = params.first().and_then(Value::as_array) {
                    for c in choices {
                        if let Some(s) = c.as_str()
                            && !s.trim().is_empty()
                        {
                            out.corpus_texts.push(s.to_string());
                        }
                    }
                }
            }
            105 => {
                let mut scan = i + 1;
                while scan < list.len() {
                    let Some(c2) = list[scan].as_object() else {
                        break;
                    };
                    if c2.get("code").and_then(Value::as_i64) != Some(405) {
                        break;
                    }
                    if let Some(line) = c2
                        .get("parameters")
                        .and_then(Value::as_array)
                        .and_then(|p| p.first())
                        .and_then(Value::as_str)
                        && !line.trim().is_empty()
                    {
                        out.corpus_texts.push(line.to_string());
                    }
                    scan += 1;
                }
                i = scan;
                continue;
            }
            356 => {
                if let Some(raw) = params.first().and_then(Value::as_str) {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        let verb = trimmed.split_whitespace().next().unwrap_or(trimmed);
                        out.ev356_hits.push((verb.to_string(), trimmed.to_string()));
                    }
                }
            }
            357 => {
                let plugin = params
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let command = params
                    .get(1)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(args_val) = params.get(3) {
                    let mut hits = Vec::new();
                    collect_candidate_paths(args_val, "", false, true, &mut hits);
                    for (path_tmpl, decode_json, sample) in hits {
                        out.ev357_hits.push((
                            plugin.clone(),
                            command.clone(),
                            path_tmpl,
                            decode_json,
                            sample,
                        ));
                    }
                }
            }
            108 => {
                let mut lines = Vec::new();
                if let Some(s) = params.first().and_then(Value::as_str) {
                    lines.push(s);
                }
                let mut scan = i + 1;
                while scan < list.len() {
                    let Some(c2) = list[scan].as_object() else {
                        break;
                    };
                    if c2.get("code").and_then(Value::as_i64) != Some(408) {
                        break;
                    }
                    if let Some(s) = c2
                        .get("parameters")
                        .and_then(Value::as_array)
                        .and_then(|p| p.first())
                        .and_then(Value::as_str)
                    {
                        lines.push(s);
                    }
                    scan += 1;
                }
                let joined = lines.join("\n");
                if has_natural_letter(&joined) {
                    out.comment_blocks += 1;
                    out.comment_samples.push(truncate_sample(&joined, 100));
                    out.corpus_texts.push(joined);
                }
                i = scan;
                continue;
            }
            355 => {
                let mut lines = Vec::new();
                if let Some(s) = params.first().and_then(Value::as_str) {
                    lines.push(s);
                }
                let mut scan = i + 1;
                while scan < list.len() {
                    let Some(c2) = list[scan].as_object() else {
                        break;
                    };
                    if c2.get("code").and_then(Value::as_i64) != Some(655) {
                        break;
                    }
                    if let Some(s) = c2
                        .get("parameters")
                        .and_then(Value::as_array)
                        .and_then(|p| p.first())
                        .and_then(Value::as_str)
                    {
                        lines.push(s);
                    }
                    scan += 1;
                }
                let joined = lines.join("\n");
                let lits = extract_js_string_literals(&joined);
                if !lits.is_empty() {
                    out.script_blocks += 1;
                    out.script_literals.extend(lits);
                }
                i = scan;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
}

fn collect_candidate_paths(
    val: &Value,
    cur_path: &str,
    from_json_string: bool,
    filter_tech_keys: bool,
    out: &mut Vec<(String, bool, String)>,
) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if filter_tech_keys && is_technical_key(k) {
                    continue;
                }
                let next_path = append_key_step(cur_path, k);
                collect_candidate_paths(v, &next_path, false, filter_tech_keys, out);
            }
        }
        Value::Array(arr) => {
            let next_path = format!("{cur_path}[]");
            for item in arr {
                collect_candidate_paths(item, &next_path, false, filter_tech_keys, out);
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return;
            }
            // Check if string is JSON-encoded object/array/string
            if !from_json_string
                && (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(inner) = serde_json::from_str::<Value>(trimmed)
                && matches!(inner, Value::Object(_) | Value::Array(_))
            {
                collect_candidate_paths(&inner, cur_path, true, filter_tech_keys, out);
                return;
            }
            if !from_json_string
                && trimmed.starts_with('"')
                && trimmed.ends_with('"')
                && let Ok(Value::String(decoded)) = serde_json::from_str::<Value>(trimmed)
                && is_natural_candidate_text(&decoded)
                && !cur_path.is_empty()
            {
                out.push((cur_path.to_string(), true, decoded));
                return;
            }
            if is_natural_candidate_text(trimmed) && !cur_path.is_empty() {
                out.push((cur_path.to_string(), false, trimmed.to_string()));
            }
        }
        _ => {}
    }
}

fn append_key_step(prefix: &str, key: &str) -> String {
    if is_bare_key(key) {
        if prefix.is_empty() {
            key.to_string()
        } else {
            format!("{prefix}.{key}")
        }
    } else {
        let json_key = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string());
        format!("{prefix}[{json_key}]")
    }
}

fn is_bare_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_technical_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if TECHNICAL_KEYS.contains(&lower.as_str()) {
        return true;
    }
    lower.ends_with("switchid")
        || lower.ends_with("variableid")
        || lower.ends_with("color")
        || lower.ends_with("opacity")
        || lower.ends_with("filename")
        || lower.ends_with("image")
        || lower.ends_with("icon")
}

fn is_natural_candidate_text(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if t.starts_with("http://")
        || t.starts_with("https://")
        || t.starts_with('#') && t[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".ogg")
        || lower.ends_with(".m4a")
        || lower.ends_with(".mp3")
        || lower.ends_with(".webm")
    {
        return false;
    }
    has_natural_letter(t)
}

fn has_natural_letter(s: &str) -> bool {
    let script_map = CodePointMapData::<Script>::new();
    let gc_map = CodePointMapData::<GeneralCategory>::new();
    for ch in s.chars() {
        if matches!(ch, 'ー' | 'ｰ' | '々') {
            continue;
        }
        let sc = script_map.get(ch);
        if matches!(
            sc,
            Script::Hiragana
                | Script::Katakana
                | Script::Han
                | Script::Hangul
                | Script::Latin
                | Script::Cyrillic
                | Script::Arabic
        ) && GeneralCategoryGroup::Letter.contains(gc_map.get(ch))
        {
            return true;
        }
    }
    false
}

fn extract_js_string_literals(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = script.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (_, ch) = chars[i];
        if ch == '"' || ch == '\'' || ch == '`' {
            let quote = ch;
            i += 1;
            let mut buf = String::new();
            let mut esc = false;
            while i < chars.len() {
                let (_, c) = chars[i];
                if esc {
                    buf.push(c);
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == quote {
                    break;
                } else {
                    buf.push(c);
                }
                i += 1;
            }
            if is_natural_candidate_text(&buf) {
                out.push(truncate_sample(&buf, 80));
            }
        }
        i += 1;
    }
    out
}

fn truncate_sample(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max_chars).collect();
        t.push_str("...");
        t
    }
}

fn emit_scaffold_files(dir: &Path, report: &ScanReport, actors: &[ActorPreFill]) -> AttResult<()> {
    fs::create_dir_all(dir)?;

    // 1. extract-rules.seed.toml
    let mut toml_buf = String::new();
    toml_buf.push_str(
        "# ATT 2.0 extract-rules.toml scaffold (generated by `att scan --emit-scaffold`)\n",
    );
    toml_buf.push_str(
        "# Uncomment candidate [[rule]] blocks below and remove `rule = []` when ready.\n\n",
    );
    toml_buf.push_str("version = 2\n");
    toml_buf.push_str("rule = []\n\n");

    for cand in &report.custom_json_candidates {
        let _ = writeln!(
            toml_buf,
            "# Custom JSON candidate (hits={}, samples={:?})",
            cand.count, cand.samples
        );
        let _ = writeln!(toml_buf, "# [[rule]]");
        let _ = writeln!(toml_buf, "# file = {}", toml_quote(&cand.file));
        let _ = writeln!(toml_buf, "# path = {}", toml_quote(&cand.path));
        if cand.decode_json {
            let _ = writeln!(toml_buf, "# decode_json = true");
        }
        let _ = writeln!(toml_buf, "# kind = 'database'");
        let _ = writeln!(toml_buf, "# role = 'text'\n");
    }

    for cand in &report.plugin_candidates {
        let _ = writeln!(
            toml_buf,
            "# Active plugin candidate (hits={}, samples={:?})",
            cand.count, cand.samples
        );
        let _ = writeln!(toml_buf, "# [[rule]]");
        let _ = writeln!(toml_buf, "# plugin = {}", toml_quote(&cand.plugin));
        let _ = writeln!(toml_buf, "# path = {}", toml_quote(&cand.path));
        if cand.decode_json {
            let _ = writeln!(toml_buf, "# decode_json = true");
        }
        let _ = writeln!(toml_buf, "# kind = 'plugin'");
        let _ = writeln!(toml_buf, "# role = 'text'\n");
    }

    for cand in &report.event_356_candidates {
        let _ = writeln!(
            toml_buf,
            "# Event code 356 candidate (hits={}, samples={:?})",
            cand.count, cand.samples
        );
        let pat = format!(
            r"\A{}\s+(?<text>.+)\z",
            escape_pcre_literal(&cand.command_verb)
        );
        let _ = writeln!(toml_buf, "# [[rule]]");
        let _ = writeln!(toml_buf, "# code = 356");
        let _ = writeln!(toml_buf, "# parameter = 0");
        let _ = writeln!(toml_buf, "# pattern = {}", toml_quote(&pat));
        let _ = writeln!(toml_buf, "# kind = 'plugin'");
        let _ = writeln!(toml_buf, "# role = 'message'\n");
    }

    for cand in &report.event_357_candidates {
        let _ = writeln!(
            toml_buf,
            "# Event code 357 candidate ({} / {}, hits={}, samples={:?})",
            cand.plugin, cand.command, cand.count, cand.samples
        );
        let _ = writeln!(toml_buf, "# [[rule]]");
        let _ = writeln!(toml_buf, "# code = 357");
        let _ = writeln!(toml_buf, "# parameter = {}", cand.parameter);
        let _ = writeln!(toml_buf, "# path = {}", toml_quote(&cand.path));
        if cand.decode_json {
            let _ = writeln!(toml_buf, "# decode_json = true");
        }
        let _ = writeln!(toml_buf, "# kind = 'plugin'");
        let _ = writeln!(toml_buf, "# role = 'text'\n");
    }

    if !report.mv_speaker_patterns.is_empty() {
        toml_buf.push_str("# Detected MV 401 speaker pattern candidates (for mv-dialogue.toml):\n");
        for sp in &report.mv_speaker_patterns {
            let _ = writeln!(
                toml_buf,
                "# - {} (hits={}): pattern = {}",
                sp.label,
                sp.count,
                toml_quote(&sp.pattern)
            );
        }
        toml_buf.push('\n');
    }

    if report.comment_108_408_blocks > 0 || report.script_355_655_blocks > 0 {
        let _ = writeln!(
            toml_buf,
            "# Non-standard inspection summary: 108/408 comments={}, 355/655 scripts={}",
            report.comment_108_408_blocks, report.script_355_655_blocks
        );
    }

    // Self-validate against ExtractRules v2 parser before writing
    ExtractRules::parse_toml(&toml_buf)?;
    atomic_write_bytes(&dir.join("extract-rules.seed.toml"), toml_buf.as_bytes())?;

    // 2. terms.seed.json
    let mut terms_entries = Vec::new();
    for noun in &report.proper_nouns {
        if noun.text.trim().is_empty() {
            continue;
        }
        terms_entries.push(TermEntry {
            source: noun.text.clone(),
            target: "[TODO]".to_string(),
            note: Some(format!(
                "sources={}; count={}",
                noun.sources.join(","),
                noun.count
            )),
        });
    }
    let mut terms_file = TermsFile {
        version: 1,
        terms: terms_entries,
    };
    terms_file.validate_and_sort()?;
    let terms_json = serde_json::to_string_pretty(&terms_file)?;
    TermsFile::parse_and_validate(&terms_json)?;
    atomic_write_bytes(&dir.join("terms.seed.json"), terms_json.as_bytes())?;

    // 3. character-cards.seed.json
    let mut characters = Vec::new();
    let mut covered_names: BTreeSet<String> = BTreeSet::new();
    for actor in actors {
        let mut names = vec![actor.name.clone()];
        covered_names.insert(actor.name.clone());
        if let Some(nick) = &actor.nickname
            && !names.contains(nick)
        {
            names.push(nick.clone());
            covered_names.insert(nick.clone());
        }
        characters.push(CharacterCard {
            id: format!("actor_{}", actor.index),
            source_names: names,
            zh_name: "[TODO]".to_string(),
            gender: Some(CharacterGender::Unknown),
            first_person: None,
            speech_style: None,
            personality: actor.profile.clone(),
            relationships: None,
            nsfw_register_notes: None,
        });
    }

    let mut spk_counter = 1usize;
    for noun in &report.proper_nouns {
        if noun.sources.iter().any(|s| s == "speaker") && !covered_names.contains(&noun.text) {
            covered_names.insert(noun.text.clone());
            characters.push(CharacterCard {
                id: format!("speaker_{spk_counter}"),
                source_names: vec![noun.text.clone()],
                zh_name: "[TODO]".to_string(),
                gender: Some(CharacterGender::Unknown),
                first_person: None,
                speech_style: None,
                personality: None,
                relationships: None,
                nsfw_register_notes: None,
            });
            spk_counter += 1;
        }
    }

    let mut cards_file = CharacterCardsFile {
        version: 1,
        characters,
    };
    cards_file.validate_and_sort()?;
    let cards_json = serde_json::to_string_pretty(&cards_file)?;
    CharacterCardsFile::parse_and_validate(&cards_json)?;
    atomic_write_bytes(
        &dir.join("character-cards.seed.json"),
        cards_json.as_bytes(),
    )?;

    Ok(())
}

fn toml_quote(s: &str) -> String {
    if !s.contains('\'') && !s.contains('\n') && !s.contains('\r') {
        format!("'{s}'")
    } else {
        serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
    }
}

fn escape_pcre_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}
