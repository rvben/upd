//! npm floor writer: package.json `overrides` entries, spliced into the
//! original text so formatting and key order are preserved (serde_json
//! without preserve_order would reorder every key on re-serialization).

use super::{FloorWriteOutcome, NpmOverrideForm};
use crate::updater::{read_file_safe, write_file_atomic};
use anyhow::{Context, Result, bail};
use std::path::Path;

/// Brace depth at byte offset `at`, tracking JSON string/escape state so
/// braces inside string values never count.
fn depth_at(content: &str, at: usize) -> usize {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in content.char_indices() {
        if idx >= at {
            break;
        }
        if in_string {
            match ch {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
        } else {
            match ch {
                '"' => in_string = true,
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    depth
}

/// Byte span (index of `{` ..= index of matching `}`) of the object value
/// of the TOP-LEVEL key `key`. String-aware; a nested key of the same name
/// deeper in the tree is never matched.
fn top_level_object_span(content: &str, key: &str) -> Option<(usize, usize)> {
    let pattern = regex::Regex::new(&format!(r#""{}"\s*:\s*\{{"#, regex::escape(key)))
        .expect("static pattern");
    for m in pattern.find_iter(content) {
        if depth_at(content, m.start()) != 1 {
            continue;
        }
        let open = m.end() - 1;
        // Walk forward to the matching close brace, string-aware.
        let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
        for (idx, ch) in content[open..].char_indices() {
            if in_string {
                match ch {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => in_string = false,
                    _ => {}
                }
                continue;
            }
            match ch {
                '"' => in_string = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((open, open + idx));
                    }
                }
                _ => {}
            }
        }
        return None; // unbalanced; caller surfaces a parse error anyway
    }
    None
}

/// Minimum version of a simple npm spec: exact `1.2.3`, `>=1.2.3`,
/// `^1.2.3`, `~1.2.3`. None for everything else ($refs, ranges, ||, etc.).
fn npm_spec_min(spec: &str) -> Option<semver::Version> {
    let spec = spec.trim();
    let stripped = spec
        .strip_prefix(">=")
        .or_else(|| spec.strip_prefix('^'))
        .or_else(|| spec.strip_prefix('~'))
        .unwrap_or(spec);
    if stripped
        .contains(|c: char| c.is_whitespace() || c == '|' || c == ',' || c == '<' || c == '>')
    {
        return None;
    }
    semver::Version::parse(stripped).ok()
}

/// The caret-compatible branch of an installed version. Zero-major releases
/// use their minor (or patch for 0.0.x) as the compatibility boundary.
pub fn compatibility_range(version: &str) -> Option<String> {
    let v = semver::Version::parse(version).ok()?;
    if !v.pre.is_empty() {
        return None;
    }
    Some(if v.major > 0 {
        format!("^{}.0.0", v.major)
    } else if v.minor > 0 {
        format!("^0.{}.0", v.minor)
    } else {
        format!("^0.0.{}", v.patch)
    })
}

/// Scope a transitive override to its installed compatibility branch, so a
/// fix for 2.x cannot replace a sibling 5.x (or force 2.x callers onto 5.x).
pub fn write_compatible_npm_override_floor(
    package_json: &Path,
    package: &str,
    installed: &str,
    floor: &str,
    dry_run: bool,
) -> Result<FloorWriteOutcome> {
    let Some(range) = compatibility_range(installed) else {
        return Ok(FloorWriteOutcome::Unfixable(format!(
            "cannot determine a stable compatibility range for {package}@{installed}; update its parent dependency manually"
        )));
    };
    if crate::npm_range::admits(&range, floor) != Some(true) {
        return Ok(FloorWriteOutcome::Unfixable(format!(
            "fixing {package}@{installed} requires {floor}, outside {range}; update its parent dependency instead of forcing an incompatible override"
        )));
    }
    let content = read_file_safe(package_json)?;
    let doc: serde_json::Value = serde_json::from_str(&content)?;
    let selector = format!("{package}@{range}");
    if let Some(overrides) = doc.get("overrides").and_then(|o| o.as_object()) {
        // Existing broad, parent-scoped or overlapping selectors need a
        // deliberate merge. Do not silently shadow their user-owned policy.
        for (key, value) in overrides {
            if key == &selector {
                continue;
            }
            if key == package
                || key
                    .strip_prefix(&format!("{package}@"))
                    .is_some_and(|spec| {
                        // Only another canonical, disjoint compatibility
                        // branch is known not to overlap the new selector.
                        spec.strip_prefix('^')
                            .and_then(compatibility_range)
                            .is_none_or(|branch| branch != spec || branch == range)
                    })
                || contains_override(value, package)
            {
                return Ok(FloorWriteOutcome::Unfixable(format!(
                    "existing override {key} may affect {package}; reconcile it with {selector} manually"
                )));
            }
        }
    }
    let mut desired = format!("^{floor}");
    if let Some(existing) = doc.get("overrides").and_then(|o| o.get(&selector)) {
        let safe = existing.as_str().map(str::trim).is_some_and(|spec| {
            !spec.starts_with(">=")
                && npm_spec_min(spec).is_some_and(|min| {
                    crate::npm_range::admits(&range, &min.to_string()) == Some(true)
                })
        });
        if !safe {
            return Ok(FloorWriteOutcome::Unfixable(format!(
                "existing override {selector} has an unbounded, incompatible or complex value; reconcile it manually"
            )));
        }
        // Retain an existing exact pin or tilde's narrower policy.
        if let Some(spec) = existing.as_str().map(str::trim) {
            desired = if spec.starts_with('~') {
                format!("~{floor}")
            } else if spec.starts_with('^') {
                format!("^{floor}")
            } else {
                floor.to_string()
            };
        }
    }
    write_override(package_json, &selector, &desired, floor, dry_run)
}

fn contains_override(value: &serde_json::Value, package: &str) -> bool {
    value.as_object().is_some_and(|entries| {
        entries.iter().any(|(key, value)| {
            key == package
                || key.starts_with(&format!("{package}@"))
                || contains_override(value, package)
        })
    })
}

pub fn write_npm_override_floor(
    package_json: &Path,
    package: &str,
    floor: &str,
    form: NpmOverrideForm,
    dry_run: bool,
) -> Result<FloorWriteOutcome> {
    let desired = match form {
        NpmOverrideForm::Range => format!(">={floor}"),
        NpmOverrideForm::CompatibleRange => {
            bail!("compatible npm overrides require the installed version")
        }
        NpmOverrideForm::DollarName => format!("${package}"),
    };
    write_override(package_json, package, &desired, floor, dry_run)
}

fn write_override(
    package_json: &Path,
    package: &str,
    desired: &str,
    floor: &str,
    dry_run: bool,
) -> Result<FloorWriteOutcome> {
    let content = read_file_safe(package_json)?;
    let doc: serde_json::Value = serde_json::from_str(&content).with_context(|| {
        format!(
            "parsing {}",
            crate::path_display::display_path(package_json)
        )
    })?;
    if !doc.is_object() {
        bail!(
            "{}: root is not a JSON object",
            crate::path_display::display_path(package_json)
        );
    }
    // A malformed top-level overrides (string/array) must be refused, not
    // shadowed by a duplicate key: top_level_object_span would return None
    // for it and the create path would write a second "overrides".
    if let Some(overrides) = doc.get("overrides")
        && !overrides.is_object()
    {
        return Ok(FloorWriteOutcome::Unfixable(format!(
            "existing overrides value is not an object; refusing to rewrite it - add \"{package}\": \">={floor}\" manually"
        )));
    }

    let existing = doc.get("overrides").and_then(|o| o.get(package));
    let replace_from: Option<String> = match existing {
        None => None,
        Some(serde_json::Value::String(current)) => {
            if current == desired {
                return Ok(FloorWriteOutcome::AlreadySatisfied);
            }
            match npm_spec_min(current) {
                Some(min) => {
                    let floor_v = semver::Version::parse(floor)
                        .with_context(|| format!("floor version {floor} is not semver"))?;
                    if min >= floor_v {
                        return Ok(FloorWriteOutcome::AlreadySatisfied);
                    }
                    Some(current.clone())
                }
                None => {
                    return Ok(FloorWriteOutcome::Unfixable(format!(
                        "existing override \"{current}\" is not a simple form (exact/>=/^/~); refusing to replace it - ensure it floors {package} at >={floor}"
                    )));
                }
            }
        }
        Some(_) => {
            return Ok(FloorWriteOutcome::Unfixable(format!(
                "existing overrides entry for {package} is an object (nested override form); refusing to replace it - raise its floor to >={floor} manually"
            )));
        }
    };

    if dry_run {
        return Ok(FloorWriteOutcome::Written);
    }

    let new_content = match (top_level_object_span(&content, "overrides"), replace_from) {
        (Some((open, close)), Some(old_value)) => {
            // Replace the TOP-LEVEL entry inside the overrides span only. A
            // nested object inside overrides can hold a same-named key (and
            // may appear EARLIER in the file), so candidate matches are
            // filtered by depth relative to the span: the span starts at the
            // overrides `{`, so a direct member key sits at depth 1.
            let span = &content[open..=close];
            let entry_re = regex::Regex::new(&format!(
                r#""{}"\s*:\s*"{}""#,
                regex::escape(package),
                regex::escape(&old_value)
            ))
            .expect("escaped pattern");
            let m = entry_re
                .find_iter(span)
                .find(|m| depth_at(span, m.start()) == 1)
                .with_context(|| {
                    format!(
                        "could not locate top-level override entry for {package} in {}",
                        crate::path_display::display_path(package_json)
                    )
                })?;
            format!(
                "{}{}\"{package}\": \"{desired}\"{}",
                &content[..open],
                &span[..m.start()],
                &content[open + m.end()..]
            )
        }
        (Some((open, close)), None) => {
            // Insert a new entry right after the opening brace.
            let inner = &content[open + 1..close];
            let closing_indent = line_indent(&content, open);
            let indent = format!("{closing_indent}{}", root_member_indent(&content));
            if inner.trim().is_empty() {
                format!(
                    "{}{{\n{indent}\"{package}\": \"{desired}\"\n{closing_indent}}}{}",
                    &content[..open],
                    &content[close + 1..]
                )
            } else {
                format!(
                    "{}{{\n{indent}\"{package}\": \"{desired}\",{}{}",
                    &content[..open],
                    inner,
                    &content[close..]
                )
            }
        }
        (None, _) => {
            // Create the overrides object before the root closing brace.
            let root_close = content
                .rfind('}')
                .context("package.json has no closing brace")?;
            let before = content[..root_close].trim_end();
            let needs_comma = !before.ends_with('{');
            let comma = if needs_comma { "," } else { "" };
            let indent = root_member_indent(&content);
            format!(
                "{before}{comma}\n{indent}\"overrides\": {{\n{indent}{indent}\"{package}\": \"{desired}\"\n{indent}}}\n{}",
                &content[root_close..]
            )
        }
    };

    write_file_atomic(package_json, &new_content)?;
    Ok(FloorWriteOutcome::Written)
}

/// Indentation of the line holding the byte at `at`. An entry inside an
/// object opening there sits one indentation unit deeper.
fn line_indent(content: &str, at: usize) -> String {
    let line_start = content[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
    content[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// Indentation of the root object's first member (default two spaces), which
/// is also the file's indentation unit.
fn root_member_indent(content: &str) -> String {
    regex::Regex::new(r#"\n([ \t]+)""#)
        .expect("static pattern")
        .captures(content)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| "  ".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fix::{FloorWriteOutcome, NpmOverrideForm};

    fn write_pj(content: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("package.json");
        std::fs::write(&path, content).unwrap();
        (dir, path)
    }

    const BARE: &str = "{\n  \"name\": \"t\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"other\": \"^1.0.0\"\n  }\n}\n";

    /// An entry inserted into an existing `overrides` object is indented with
    /// the file's own unit, one level below the object. A fixed two-space step
    /// wrote `\t  "pkg"` into a tab-indented file and six spaces into a
    /// four-space one.
    #[test]
    fn an_inserted_override_uses_the_files_indentation() {
        for unit in ["\t", "    ", "  "] {
            for existing in ["", "\"other\": \">=1.0.0\""] {
                let body = if existing.is_empty() {
                    "{}".to_string()
                } else {
                    format!("{{\n{unit}{unit}{existing}\n{unit}}}")
                };
                let original =
                    format!("{{\n{unit}\"name\": \"t\",\n{unit}\"overrides\": {body}\n}}\n");
                let (_d, path) = write_pj(&original);
                write_npm_override_floor(&path, "lockonly", "2.5.0", NpmOverrideForm::Range, false)
                    .unwrap();
                let written = std::fs::read_to_string(&path).unwrap();
                let entries = if existing.is_empty() {
                    format!("{unit}{unit}\"lockonly\": \">=2.5.0\"\n")
                } else {
                    format!("{unit}{unit}\"lockonly\": \">=2.5.0\",\n{unit}{unit}{existing}\n")
                };
                let expected = format!(
                    "{{\n{unit}\"name\": \"t\",\n{unit}\"overrides\": {{\n{entries}{unit}}}\n}}\n"
                );
                assert_eq!(written, expected, "unit {unit:?}, existing {existing:?}");
            }
        }
    }

    #[test]
    fn existing_scoped_override_retains_its_range_operator() {
        for (old, expected) in [
            ("2.0.2", "2.1.4"),
            ("~2.0.2", "~2.1.4"),
            ("^2.0.2", "^2.1.4"),
        ] {
            let (_d, path) = write_pj(&format!(r#"{{"overrides": {{"pkg@^2.0.0": "{old}"}}}}"#));
            assert_eq!(
                write_compatible_npm_override_floor(&path, "pkg", "2.0.2", "2.1.4", false).unwrap(),
                FloorWriteOutcome::Written
            );
            let doc: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(doc["overrides"]["pkg@^2.0.0"], expected);
        }
    }

    #[test]
    fn compatible_overrides_preserve_parallel_major_branches_and_are_idempotent() {
        let (_d, path) = write_pj(BARE);
        let before = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            write_compatible_npm_override_floor(&path, "brace-expansion", "2.0.2", "2.1.4", true)
                .unwrap(),
            FloorWriteOutcome::Written
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        for (old, fixed) in [("2.0.2", "2.1.4"), ("5.0.7", "5.0.9")] {
            assert_eq!(
                write_compatible_npm_override_floor(&path, "brace-expansion", old, fixed, false)
                    .unwrap(),
                FloorWriteOutcome::Written
            );
        }
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["overrides"]["brace-expansion@^2.0.0"], "^2.1.4");
        assert_eq!(doc["overrides"]["brace-expansion@^5.0.0"], "^5.0.9");
        assert!(doc["overrides"].get("brace-expansion").is_none());
        let before = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            write_compatible_npm_override_floor(&path, "brace-expansion", "2.0.2", "2.1.4", false)
                .unwrap(),
            FloorWriteOutcome::AlreadySatisfied
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn incompatible_transitive_fixes_never_write() {
        for (old, fixed) in [
            ("2.0.2", "5.0.9"),
            ("0.2.1", "0.3.0"),
            ("0.0.1", "0.0.2"),
            ("1.0.0-beta.1", "1.0.0"),
        ] {
            let (_d, path) = write_pj(BARE);
            for dry_run in [true, false] {
                assert!(matches!(
                    write_compatible_npm_override_floor(&path, "pkg", old, fixed, dry_run).unwrap(),
                    FloorWriteOutcome::Unfixable(_)
                ));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), BARE);
            }
        }
    }

    #[test]
    fn scoped_packages_and_zero_major_branches() {
        let (_d, path) = write_pj(BARE);
        write_compatible_npm_override_floor(&path, "@scope/pkg", "0.2.1", "0.2.3", false).unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["overrides"]["@scope/pkg@^0.2.0"], "^0.2.3");
    }

    #[test]
    fn existing_override_policies_are_not_silently_shadowed() {
        for overrides in [
            r#"{"pkg": "^2.0.0"}"#,
            r#"{"parent": {"pkg": "^2.0.0"}}"#,
            r#"{"pkg@>=1": "^2.0.0"}"#,
            r#"{"pkg@>=2.2.0 <2.3.0": "2.2.5"}"#,
            r#"{"pkg@^2.0.0": ">=2.1.4"}"#,
            r#"{"pkg@^2.0.0": " >=2.1.4 "}"#,
            r#"{"pkg@^2.0.0": "^5.0.0"}"#,
        ] {
            let content = format!(r#"{{"overrides": {overrides}}}"#);
            let (_d, path) = write_pj(&content);
            for dry_run in [true, false] {
                assert!(matches!(
                    write_compatible_npm_override_floor(&path, "pkg", "2.0.2", "2.1.4", dry_run)
                        .unwrap(),
                    FloorWriteOutcome::Unfixable(_)
                ));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
            }
        }
    }

    #[test]
    fn creates_overrides_object_when_absent() {
        let (_d, path) = write_pj(BARE);
        let out =
            write_npm_override_floor(&path, "lockonly", "2.5.0", NpmOverrideForm::Range, false)
                .unwrap();
        assert_eq!(out, FloorWriteOutcome::Written);
        let content = std::fs::read_to_string(&path).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&content).expect("still valid JSON");
        assert_eq!(doc["overrides"]["lockonly"], ">=2.5.0");
        assert!(
            content.contains("\"dependencies\": {\n    \"other\": \"^1.0.0\"\n  }"),
            "existing formatting preserved verbatim: {content}"
        );
    }

    #[test]
    fn inserts_into_existing_overrides_preserving_other_entries() {
        let (_d, path) = write_pj(
            "{\n  \"name\": \"t\",\n  \"overrides\": {\n    \"keepme\": \"1.0.0\"\n  }\n}\n",
        );
        let out =
            write_npm_override_floor(&path, "lockonly", "2.5.0", NpmOverrideForm::Range, false)
                .unwrap();
        assert_eq!(out, FloorWriteOutcome::Written);
        let content = std::fs::read_to_string(&path).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(doc["overrides"]["lockonly"], ">=2.5.0");
        assert_eq!(doc["overrides"]["keepme"], "1.0.0");
        assert!(
            content.contains("\"keepme\": \"1.0.0\""),
            "untouched bytes: {content}"
        );
    }

    #[test]
    fn replaces_weaker_entry_and_writes_dollar_name_form() {
        let (_d, path) = write_pj(
            "{\n  \"name\": \"t\",\n  \"overrides\": {\n    \"examplepkg\": \">=1.0.0\"\n  }\n}\n",
        );
        let out = write_npm_override_floor(
            &path,
            "examplepkg",
            "2.5.0",
            NpmOverrideForm::DollarName,
            false,
        )
        .unwrap();
        assert_eq!(out, FloorWriteOutcome::Written);
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["overrides"]["examplepkg"], "$examplepkg");
    }

    #[test]
    fn equal_or_stricter_existing_is_already_satisfied_zero_writes() {
        for existing in [">=2.5.0", "2.5.0", "^2.5.0", "~2.6.0", ">=3.0.0"] {
            let (_d, path) = write_pj(&format!(
                "{{\n  \"overrides\": {{\n    \"examplepkg\": \"{existing}\"\n  }}\n}}\n"
            ));
            let before = std::fs::read_to_string(&path).unwrap();
            let out = write_npm_override_floor(
                &path,
                "examplepkg",
                "2.5.0",
                NpmOverrideForm::Range,
                false,
            )
            .unwrap();
            assert_eq!(
                out,
                FloorWriteOutcome::AlreadySatisfied,
                "existing {existing}"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        }
    }

    #[test]
    fn object_valued_entry_is_unfixable() {
        let (_d, path) =
            write_pj("{\n  \"overrides\": {\n    \"examplepkg\": { \".\": \">=1.0.0\" }\n  }\n}\n");
        let before = std::fs::read_to_string(&path).unwrap();
        match write_npm_override_floor(&path, "examplepkg", "2.5.0", NpmOverrideForm::Range, false)
            .unwrap()
        {
            FloorWriteOutcome::Unfixable(msg) => {
                assert!(msg.contains("object"), "{msg}");
                assert!(msg.contains("2.5.0"), "{msg}");
            }
            other => panic!("expected Unfixable, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn foreign_dollar_reference_is_unfixable() {
        let (_d, path) =
            write_pj("{\n  \"overrides\": {\n    \"examplepkg\": \"$otherpkg\"\n  }\n}\n");
        match write_npm_override_floor(&path, "examplepkg", "2.5.0", NpmOverrideForm::Range, false)
            .unwrap()
        {
            FloorWriteOutcome::Unfixable(msg) => {
                assert!(msg.contains("not a simple form"), "{msg}")
            }
            other => panic!("expected Unfixable, got {other:?}"),
        }
    }

    #[test]
    fn replace_targets_top_level_entry_not_nested_decoy() {
        // The nested decoy (same key, same old value) appears BEFORE the
        // real top-level entry; a naive first-match replace would hit it.
        let (_d, path) = write_pj(
            "{\n  \"overrides\": {\n    \"other\": {\n      \"examplepkg\": \">=1.0.0\"\n    },\n    \"examplepkg\": \">=1.0.0\"\n  }\n}\n",
        );
        let out =
            write_npm_override_floor(&path, "examplepkg", "2.5.0", NpmOverrideForm::Range, false)
                .unwrap();
        assert_eq!(out, FloorWriteOutcome::Written);
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            doc["overrides"]["examplepkg"], ">=2.5.0",
            "top-level entry replaced"
        );
        assert_eq!(
            doc["overrides"]["other"]["examplepkg"], ">=1.0.0",
            "nested decoy untouched"
        );
    }

    #[test]
    fn nested_overrides_key_inside_another_object_is_not_matched() {
        // Decoy: a "scripts" object containing an "overrides" key. The real
        // top-level overrides is absent, so the writer must CREATE one and
        // leave the decoy untouched.
        let (_d, path) = write_pj(
            "{\n  \"name\": \"t\",\n  \"scripts\": {\n    \"overrides\": \"echo hi\"\n  }\n}\n",
        );
        let out =
            write_npm_override_floor(&path, "lockonly", "2.5.0", NpmOverrideForm::Range, false)
                .unwrap();
        assert_eq!(out, FloorWriteOutcome::Written);
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["scripts"]["overrides"], "echo hi", "decoy untouched");
        assert_eq!(doc["overrides"]["lockonly"], ">=2.5.0");
    }

    #[test]
    fn non_object_top_level_overrides_is_unfixable() {
        let (_d, path) = write_pj("{\n  \"name\": \"t\",\n  \"overrides\": \"garbage\"\n}\n");
        let before = std::fs::read_to_string(&path).unwrap();
        match write_npm_override_floor(&path, "examplepkg", "2.5.0", NpmOverrideForm::Range, false)
            .unwrap()
        {
            FloorWriteOutcome::Unfixable(msg) => assert!(msg.contains("not an object"), "{msg}"),
            other => panic!("expected Unfixable, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "never a duplicate key"
        );
    }

    #[test]
    fn dry_run_reports_without_writing() {
        let (_d, path) = write_pj(BARE);
        let before = std::fs::read_to_string(&path).unwrap();
        let out =
            write_npm_override_floor(&path, "lockonly", "2.5.0", NpmOverrideForm::Range, true)
                .unwrap();
        assert_eq!(out, FloorWriteOutcome::Written);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }
}
