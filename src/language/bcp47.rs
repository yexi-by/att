use crate::error::{AttError, AttResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedLangTag {
    pub primary: String,
    pub script: Option<String>,
}

/// Normalize and validate a BCP-47 language tag (e.g. `ja`, `en-US`, `zh-Hans`).
pub fn normalize_bcp47(tag: &str) -> AttResult<String> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return Err(AttError::validation(
            "invalid_bcp47",
            "BCP-47 language tag cannot be empty",
        ));
    }
    if !trimmed.is_ascii() {
        return Err(AttError::validation(
            "invalid_bcp47",
            format!("BCP-47 language tag `{trimmed}` must be ASCII"),
        ));
    }

    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return Err(AttError::validation(
            "invalid_bcp47",
            format!("BCP-47 language tag `{trimmed}` contains empty subtag"),
        ));
    }

    let primary = parts[0];
    if !(2..=8).contains(&primary.len()) || !primary.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err(AttError::validation(
            "invalid_bcp47",
            format!("BCP-47 language tag `{trimmed}` has invalid primary language subtag"),
        ));
    }
    if primary.eq_ignore_ascii_case("und") {
        return Err(AttError::validation(
            "invalid_bcp47",
            format!("BCP-47 language tag `{trimmed}` cannot use undefined primary language `und`"),
        ));
    }

    let mut normalized = Vec::with_capacity(parts.len());
    normalized.push(primary.to_ascii_lowercase());

    let mut in_private_use = false;
    let mut expect_extension_value = false;
    let mut seen_extensions = Vec::<u8>::new();

    for (idx, part) in parts.iter().enumerate().skip(1) {
        if !part.chars().all(|c| c.is_ascii_alphanumeric()) || part.len() > 8 {
            return Err(AttError::validation(
                "invalid_bcp47",
                format!("BCP-47 language tag `{trimmed}` has invalid subtag `{part}`"),
            ));
        }
        if in_private_use {
            normalized.push(part.to_ascii_lowercase());
            continue;
        }
        if part.len() == 1 {
            if expect_extension_value {
                return Err(AttError::validation(
                    "invalid_bcp47",
                    format!(
                        "BCP-47 language tag `{trimmed}` has bare singleton subtag before `{part}`"
                    ),
                ));
            }
            if idx + 1 >= parts.len() {
                return Err(AttError::validation(
                    "invalid_bcp47",
                    format!(
                        "BCP-47 language tag `{trimmed}` has dangling singleton subtag `{part}`"
                    ),
                ));
            }
            let singleton = part.as_bytes()[0].to_ascii_lowercase();
            if singleton == b'x' {
                in_private_use = true;
                normalized.push("x".to_string());
            } else {
                if seen_extensions.contains(&singleton) {
                    return Err(AttError::validation(
                        "invalid_bcp47",
                        format!(
                            "BCP-47 language tag `{trimmed}` contains duplicate extension singleton `{part}`"
                        ),
                    ));
                }
                seen_extensions.push(singleton);
                expect_extension_value = true;
                normalized.push((singleton as char).to_string());
            }
            continue;
        }

        expect_extension_value = false;

        if !seen_extensions.is_empty() {
            normalized.push(part.to_ascii_lowercase());
        } else if part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
            let mut chars = part.chars();
            let first = chars.next().expect("non-empty").to_ascii_uppercase();
            let rest: String = chars.map(|c| c.to_ascii_lowercase()).collect();
            normalized.push(format!("{first}{rest}"));
        } else if part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic()) {
            normalized.push(part.to_ascii_uppercase());
        } else {
            normalized.push(part.to_ascii_lowercase());
        }
    }

    Ok(normalized.join("-"))
}

pub(crate) fn parse_lang_tag_lossy(tag: &str) -> ParsedLangTag {
    if let Ok(norm) = normalize_bcp47(tag) {
        let mut parts = norm.split('-');
        let primary = parts.next().unwrap_or_default().to_string();
        let mut script = None;
        for part in parts {
            if part.len() == 1 {
                break;
            }
            if part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
                script = Some(part.to_string());
                break;
            }
        }
        return ParsedLangTag { primary, script };
    }

    let trimmed = tag.trim();
    let primary = trimmed
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    ParsedLangTag {
        primary,
        script: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_tags_and_extracts_script() {
        assert_eq!(normalize_bcp47("JA").unwrap(), "ja");
        assert_eq!(normalize_bcp47("EN-us").unwrap(), "en-US");
        assert_eq!(normalize_bcp47("zh-hans").unwrap(), "zh-Hans");
        assert_eq!(normalize_bcp47("zh-hant-tw").unwrap(), "zh-Hant-TW");
        assert_eq!(normalize_bcp47("sr-latn").unwrap(), "sr-Latn");
        assert_eq!(
            normalize_bcp47("ja-x-custom-FOO").unwrap(),
            "ja-x-custom-foo"
        );
        assert_eq!(
            normalize_bcp47("zh-Hans-u-ca-iso8601").unwrap(),
            "zh-Hans-u-ca-iso8601"
        );

        let parsed = parse_lang_tag_lossy("zh-hant-tw");
        assert_eq!(parsed.primary, "zh");
        assert_eq!(parsed.script.as_deref(), Some("Hant"));

        let ext = parse_lang_tag_lossy("en-u-latn");
        assert_eq!(ext.primary, "en");
        assert_eq!(ext.script, None);
    }

    #[test]
    fn rejects_invalid_tags() {
        for bad in [
            "",
            "   ",
            "en_US",
            "en--US",
            "-en",
            "en-",
            "und",
            "UND-Latn",
            "en-x",
            "en-u",
            "en-a-b",
            "en-u-foo-u-bar",
            "日本語",
            "a",
            "abcdefghi",
        ] {
            let err = normalize_bcp47(bad).unwrap_err();
            assert_eq!(err.exit_code(), 2, "tag={bad:?}");
        }
    }
}
