pub mod jsonl;
pub mod rpg_maker;

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use tempfile::NamedTempFile;

use crate::error::{AttError, AttResult};
use crate::ir::{AdapterKind, EngineFlavor, IrScope, ResolvedUnit};
use crate::kernel::placeholders::PlaceholderRules;

pub struct ExtractContext<'a> {
    pub source_root: &'a Path,
    pub engine_flavor: Option<EngineFlavor>,
    pub adapter_config_json: &'a str,
    pub extract_rules_json: Option<&'a Value>,
    pub placeholder_rules: Option<&'a PlaceholderRules>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AdapterWarning {
    pub code: String,
    pub message: String,
}

impl AdapterWarning {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn to_warning_line(&self) -> String {
        format!("[{}] {}", self.code, self.message)
    }
}

#[derive(Debug, Clone)]
pub struct ExtractOutput {
    pub scopes: Vec<IrScope>,
    pub adapter_config_json: String,
    pub warnings: Vec<AdapterWarning>,
}

pub struct WriteBackInput<'a> {
    pub source_root: &'a Path,
    pub target_root: &'a Path,
    pub engine_flavor: Option<EngineFlavor>,
    pub units: &'a [ResolvedUnit],
    pub adapter_config_json: &'a str,
}

#[derive(Debug, Clone, Serialize)]
pub struct WriteBackReport {
    pub files_written: usize,
    pub units_written: usize,
    pub files_copied: usize,
    pub units_fallback_source: usize,
    pub roundtrip_verified: bool,
    pub warnings: Vec<AdapterWarning>,
}

pub trait FormatAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn extract(&self, ctx: &ExtractContext<'_>) -> AttResult<ExtractOutput>;
    fn write_back(&self, input: WriteBackInput<'_>) -> AttResult<WriteBackReport>;
}

pub fn adapter_for(kind: AdapterKind) -> Box<dyn FormatAdapter> {
    match kind {
        AdapterKind::RpgMaker => Box::new(rpg_maker::RpgMakerAdapter),
        AdapterKind::Jsonl => Box::new(jsonl::JsonlAdapter),
    }
}

pub fn validate_isolated_target_root(
    source_root: &Path,
    target_root: &Path,
    source_must_be_dir: bool,
) -> AttResult<(PathBuf, PathBuf)> {
    if source_root.as_os_str().is_empty() || source_root.to_string_lossy().trim().is_empty() {
        return Err(AttError::validation(
            "invalid_source_root",
            "source_root cannot be empty",
        ));
    }
    if target_root.as_os_str().is_empty() || target_root.to_string_lossy().trim().is_empty() {
        return Err(AttError::validation(
            "invalid_target_root",
            "target `--out` path cannot be empty",
        ));
    }
    if !source_root.exists() {
        return Err(AttError::fatal(
            "source_not_found",
            format!("source root does not exist: {}", source_root.display()),
        ));
    }
    if source_must_be_dir && !source_root.is_dir() {
        return Err(AttError::validation(
            "invalid_source_root",
            format!("source root must be a directory: {}", source_root.display()),
        ));
    }

    if let Ok(meta) = fs::symlink_metadata(target_root)
        && meta.file_type().is_file()
    {
        return Err(AttError::validation(
            "invalid_target_root",
            format!(
                "target `--out` path points to an existing regular file: {}",
                target_root.display()
            ),
        ));
    }
    if target_root.exists() && target_root.is_file() {
        return Err(AttError::validation(
            "invalid_target_root",
            format!(
                "target `--out` path points to an existing regular file: {}",
                target_root.display()
            ),
        ));
    }

    let canon_source = fs::canonicalize(source_root)?;
    let resolved_target = resolve_target_path(target_root)?;

    let cmp_source = normalize_for_comparison(&canon_source);
    let cmp_target = normalize_for_comparison(&resolved_target);

    if cmp_target == cmp_source
        || cmp_target.starts_with(&cmp_source)
        || cmp_source.starts_with(&cmp_target)
    {
        return Err(AttError::validation(
            "unsafe_target_root",
            format!(
                "target `--out` ({}) must be isolated from source_root ({})",
                target_root.display(),
                source_root.display()
            ),
        ));
    }

    Ok((canon_source, resolved_target))
}

fn resolve_target_path(target_root: &Path) -> AttResult<PathBuf> {
    let abs = if target_root.is_absolute() {
        target_root.to_path_buf()
    } else {
        std::env::current_dir()?.join(target_root)
    };

    if abs.exists() {
        if abs.is_file() {
            return Err(AttError::validation(
                "invalid_target_root",
                format!(
                    "target `--out` path points to an existing file: {}",
                    target_root.display()
                ),
            ));
        }
        return Ok(fs::canonicalize(&abs)?);
    }

    let mut current = PathBuf::new();
    let comps: Vec<Component<'_>> = abs.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        match comp {
            Component::Prefix(p) => current.push(p.as_os_str()),
            Component::RootDir => current.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !current.pop() {
                    return Err(AttError::validation(
                        "invalid_target_root",
                        format!("invalid parent traversal in `{}`", target_root.display()),
                    ));
                }
            }
            Component::Normal(seg) => {
                current.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&current) {
                    if meta.file_type().is_file() {
                        return Err(AttError::validation(
                            "invalid_target_root",
                            format!(
                                "target `--out` traverses through existing file `{}`",
                                current.display()
                            ),
                        ));
                    }
                    // 规范化磁盘上已存在的目录或符号链接前缀，
                    // 以确保符号链接目标及后续的 `..` 路径段被准确解析。
                    if current.exists() {
                        if current.is_file() {
                            return Err(AttError::validation(
                                "invalid_target_root",
                                format!(
                                    "target `--out` traverses through existing file `{}`",
                                    current.display()
                                ),
                            ));
                        }
                        current = fs::canonicalize(&current)?;
                    } else if idx + 1 == comps.len() {
                        // 末级路径为失效符号链接
                        return Err(AttError::validation(
                            "invalid_target_root",
                            format!(
                                "target `--out` resolves to a broken symlink `{}`",
                                current.display()
                            ),
                        ));
                    }
                }
            }
        }
    }

    Ok(current)
}

fn normalize_for_comparison(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    #[cfg(windows)]
    {
        PathBuf::from(stripped.to_lowercase())
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(stripped)
    }
}

pub(crate) fn atomic_write_bytes(dest: &Path, bytes: &[u8]) -> AttResult<()> {
    const PERSIST_RETRY_DELAYS_MS: &[u64] = &[10, 20, 40, 60, 80, 100, 150];

    let parent = dest.parent().ok_or_else(|| {
        AttError::fatal(
            "io_error",
            format!("cannot resolve parent directory for `{}`", dest.display()),
        )
    })?;
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;

    let mut delay_idx = 0usize;
    loop {
        match tmp.persist(dest) {
            Ok(_) => return Ok(()),
            Err(err) => {
                if !is_transient_or_readonly_persist_error(&err.error)
                    || delay_idx >= PERSIST_RETRY_DELAYS_MS.len()
                {
                    return Err(AttError::fatal(
                        "io_error",
                        format!("persist `{}` failed: {}", dest.display(), err.error),
                    ));
                }
                if let Ok(meta) = fs::metadata(dest) {
                    if meta.is_dir() {
                        return Err(AttError::fatal(
                            "io_error",
                            format!("persist `{}` failed: {}", dest.display(), err.error),
                        ));
                    }
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        #[allow(clippy::permissions_set_readonly_false)]
                        perms.set_readonly(false);
                        let _ = fs::set_permissions(dest, perms);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(
                    PERSIST_RETRY_DELAYS_MS[delay_idx],
                ));
                delay_idx += 1;
                tmp = err.file;
            }
        }
    }
}

fn is_transient_or_readonly_persist_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(5 | 32 | 33)) {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn atomic_write_bytes_overwrites_existing_readonly_destination_file() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("readonly_target.json");
        fs::write(&dest, b"initial").unwrap();

        let mut perms = fs::metadata(&dest).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&dest, perms).unwrap();

        atomic_write_bytes(&dest, b"updated").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"updated");
    }
}
