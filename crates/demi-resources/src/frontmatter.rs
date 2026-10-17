mod bounded_yaml;

use serde::Deserialize;

use crate::{FRONTMATTER_LIMIT_BYTES, ResourceDiagnosticCode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Metadata {
    pub name: String,
    pub description: String,
    pub body_offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MetadataError {
    MissingOpeningFence,
    MissingClosingFence,
    HeaderTooLarge,
    InvalidUtf8,
    InvalidYaml,
    InvalidFields,
}

impl MetadataError {
    pub fn diagnostic_code(self) -> ResourceDiagnosticCode {
        match self {
            Self::MissingOpeningFence | Self::MissingClosingFence => {
                ResourceDiagnosticCode::MissingFrontmatter
            }
            Self::HeaderTooLarge => ResourceDiagnosticCode::FrontmatterTooLarge,
            Self::InvalidUtf8 => ResourceDiagnosticCode::InvalidFrontmatterUtf8,
            Self::InvalidYaml => ResourceDiagnosticCode::MalformedFrontmatter,
            Self::InvalidFields => ResourceDiagnosticCode::InvalidFrontmatterFields,
        }
    }
}

#[derive(Deserialize)]
struct RawMetadata {
    name: String,
    description: String,
}

/// Parse only the bounded YAML header. The caller may supply a prefix rather than the
/// complete Markdown file; `truncated` distinguishes an overlong header from a missing one.
pub(crate) fn parse(bytes: &[u8], truncated: bool) -> Result<Metadata, MetadataError> {
    let truncated = truncated || bytes.len() > FRONTMATTER_LIMIT_BYTES;
    let bytes = &bytes[..bytes.len().min(FRONTMATTER_LIMIT_BYTES)];
    let opening_end = if bytes.starts_with(b"---\n") {
        4
    } else if bytes.starts_with(b"---\r\n") {
        5
    } else {
        return Err(MetadataError::MissingOpeningFence);
    };

    let mut line_start = opening_end;
    let mut found = None;
    while line_start <= bytes.len() {
        let newline = bytes[line_start..].iter().position(|byte| *byte == b'\n');
        let line_end = newline.map_or(bytes.len(), |offset| line_start + offset);
        let mut line = &bytes[line_start..line_end];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        let after_line = newline.map_or(line_end, |_| line_end + 1);
        // An unterminated final line is a fence only at known actual EOF, never at
        // the end of a discovery prefix (including a prefix cut inside CRLF).
        if line == b"---" && (newline.is_some() || !truncated) {
            found = Some((line_start, after_line));
            break;
        }
        if newline.is_none() {
            break;
        }
        line_start = after_line;
    }

    let Some((header_end, body_offset)) = found else {
        return Err(if truncated || bytes.len() >= FRONTMATTER_LIMIT_BYTES {
            MetadataError::HeaderTooLarge
        } else {
            MetadataError::MissingClosingFence
        });
    };
    if body_offset > FRONTMATTER_LIMIT_BYTES {
        return Err(MetadataError::HeaderTooLarge);
    }
    let header = std::str::from_utf8(&bytes[opening_end..header_end])
        .map_err(|_| MetadataError::InvalidUtf8)?;
    // Derive's ignored-field path skips validation and complexity checks. Traverse *all*
    // YAML values first with shared depth/node/scalar budgets and duplicate-key detection.
    bounded_yaml::validate(header).map_err(|_| MetadataError::InvalidYaml)?;
    // Keep the existing typed scalar semantics (including YAML string coercion) only
    // after the complete document has passed the bounded validation.
    let raw: RawMetadata =
        serde_yaml_ng::from_str(header).map_err(|_| MetadataError::InvalidYaml)?;
    validate_fields(raw.name, raw.description, body_offset)
}

fn validate_fields(
    name: String,
    description: String,
    body_offset: usize,
) -> Result<Metadata, MetadataError> {
    if name.is_empty()
        || name.len() > 64
        || !name.bytes().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_alphanumeric()
            } else {
                byte.is_ascii_alphanumeric() || b"._-".contains(&byte)
            }
        })
        || description.trim().is_empty()
        || description.len() > 1024
        || description.chars().any(char::is_control)
    {
        return Err(MetadataError::InvalidFields);
    }
    Ok(Metadata {
        name,
        description,
        body_offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_extra(extra: &str) -> Vec<u8> {
        format!("---\nname: example\ndescription: fixture\n{extra}---\nbody").into_bytes()
    }

    #[test]
    fn review_r2_rejects_duplicate_unknown_keys_at_every_depth() {
        for extra in [
            "extra: one\nextra: two\n",
            "extra: {child: one, child: two}\n",
            "extra: {child: one, 'child': two}\n",
            "extra: {? [a, b]: one, ? [a, b]: two}\n",
        ] {
            assert_eq!(
                parse(&with_extra(extra), false),
                Err(MetadataError::InvalidYaml)
            );
        }
    }

    #[test]
    fn review_r2_rejects_deep_and_wide_ignored_values() {
        let deep = format!("extra: {}0{}\n", "[".repeat(3500), "]".repeat(3500));
        assert!(with_extra(&deep).len() < FRONTMATTER_LIMIT_BYTES);
        assert_eq!(
            parse(&with_extra(&deep), false),
            Err(MetadataError::InvalidYaml)
        );
        let wide = format!("extra: [{}]\n", vec!["0"; 1100].join(","));
        assert_eq!(
            parse(&with_extra(&wide), false),
            Err(MetadataError::InvalidYaml)
        );
    }

    #[test]
    fn review_r2_alias_expansion_charges_scalar_bytes_and_recursive_depth() {
        let scalar_aliases = format!(
            "extra: [&a '{}', {}]\n",
            "x".repeat(3000),
            ["*a"; 12].join(", ")
        );
        assert!(with_extra(&scalar_aliases).len() < FRONTMATTER_LIMIT_BYTES);
        assert_eq!(
            parse(&with_extra(&scalar_aliases), false),
            Err(MetadataError::InvalidYaml)
        );
        assert_eq!(
            parse(&with_extra("extra: &a [*a]\n"), false),
            Err(MetadataError::InvalidYaml)
        );
    }

    #[test]
    fn review_r2_duplicate_keys_via_alias_and_trailing_yaml_are_rejected() {
        for extra in [
            "extra: {&key child: one, *key: two}\n",
            "extra: one\n...\nname: another\ndescription: another\n",
            "extra: [!fixture [!fixture [one, two]], {unknown: [1, 2]}]\nextra: other\n",
        ] {
            assert_eq!(
                parse(&with_extra(extra), false),
                Err(MetadataError::InvalidYaml)
            );
        }
    }

    #[test]
    fn review_r2_healthy_ignored_yaml_still_supports_nested_values_tags_and_aliases() {
        let extra = "extra:\n  nested: [{quoted: 'hello: YAML', scalar: 1.5, flag: true, empty: null}]\n  label: !fixture text\n  anchor: &a [one, two]\n  alias: *a\n";
        assert_eq!(parse(&with_extra(extra), false).unwrap().name, "example");
    }

    #[test]
    fn review_r4_only_complete_lines_or_known_actual_eof_close_frontmatter() {
        for ending in ["---", "---\r"] {
            let mut prefix = "---\nname: example\ndescription: fixture\n#".to_owned();
            prefix.push_str(&"x".repeat(FRONTMATTER_LIMIT_BYTES - prefix.len() - 1 - ending.len()));
            prefix.push('\n');
            prefix.push_str(ending);
            assert_eq!(prefix.len(), FRONTMATTER_LIMIT_BYTES);
            assert_eq!(
                parse(prefix.as_bytes(), true),
                Err(MetadataError::HeaderTooLarge)
            );
            assert_eq!(
                parse(prefix.as_bytes(), false).unwrap().body_offset,
                FRONTMATTER_LIMIT_BYTES
            );
            // Even a complete supplied file must not treat the parser's bounded slice as EOF.
            let continued = prefix.clone() + "NOT_A_CLOSING_FENCE\n";
            assert_eq!(
                parse(continued.as_bytes(), false),
                Err(MetadataError::HeaderTooLarge)
            );
        }
        for ending in ["---", "---\n", "---\r\n"] {
            let complete = format!("---\r\nname: example\r\ndescription: fixture\r\n{ending}");
            assert_eq!(
                parse(complete.as_bytes(), false).unwrap().body_offset,
                complete.len()
            );
        }
    }

    #[test]
    fn review_r4_complete_boundary_newlines_are_valid_even_with_a_later_body() {
        for ending in ["---\n", "---\r\n"] {
            let mut prefix = "---\nname: example\ndescription: fixture\n#".to_owned();
            prefix.push_str(&"x".repeat(FRONTMATTER_LIMIT_BYTES - prefix.len() - 1 - ending.len()));
            prefix.push('\n');
            prefix.push_str(ending);
            assert_eq!(prefix.len(), FRONTMATTER_LIMIT_BYTES);
            assert_eq!(
                parse(prefix.as_bytes(), true).unwrap().body_offset,
                FRONTMATTER_LIMIT_BYTES
            );
            prefix.push_str("body after the bounded prefix");
            assert_eq!(
                parse(prefix.as_bytes(), false).unwrap().body_offset,
                FRONTMATTER_LIMIT_BYTES
            );
        }
    }

    #[test]
    fn parses_yaml_header_without_examining_trailing_body_bytes() {
        let header = b"---\nname: example\ndescription: a fixture\n---\n";
        let mut prefix = header.to_vec();
        prefix.extend_from_slice(&[0xff, 0xfe]);
        let parsed = parse(&prefix, true).unwrap();
        assert_eq!(parsed.name, "example");
        assert_eq!(parsed.description, "a fixture");
        assert_eq!(parsed.body_offset, header.len());
    }

    #[test]
    fn rejects_missing_and_malformed_frontmatter_without_echoing_input() {
        assert_eq!(
            parse(b"not frontmatter", false),
            Err(MetadataError::MissingOpeningFence)
        );
        assert_eq!(
            parse(b"---\nname: [broken\n---\nSECRET", false),
            Err(MetadataError::InvalidYaml)
        );
        assert_eq!(
            parse(b"---\nname: too-long\n", true),
            Err(MetadataError::HeaderTooLarge)
        );
    }
}
