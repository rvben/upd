pub mod compare;
pub mod gradle;
pub mod pep440;
pub mod semver_util;
pub mod tag;

pub use compare::compare_versions;
pub use pep440::{is_prerelease_pep440, is_stable_pep440};
pub use semver_util::{
    is_prerelease_semver, is_stable_semver, match_cargo_precision, without_build_metadata,
};
pub use tag::TagVersion;

use crate::updater::FileType;

/// Match `latest` to the precision and `v` prefix that `current` declares.
///
/// A git ref names a tag, so the `v` belongs to the declaration rather than to
/// the release: shortening `v4.1.2` to `4` names a ref the repository does not
/// publish. Both parts of the declaration's shape therefore survive the rewrite.
pub fn match_precision_with_prefix(current: &str, latest: &str, full_precision: bool) -> String {
    let bare_current = current.strip_prefix('v').unwrap_or(current);
    let bare_latest = latest.strip_prefix('v').unwrap_or(latest);
    let matched = if full_precision {
        bare_latest.to_string()
    } else {
        match_version_precision(bare_current, bare_latest)
    };
    crate::annotation::reapply_v_prefix(current, &matched)
}

/// The string a writer puts in a file of `file_type` when raising `original` to
/// `new_version`.
///
/// Writing a version is the only way to raise one, so this answers what any
/// caller proposing an edit would actually produce. Asking it before scheduling
/// an edit is what keeps a report of pending work and the work itself the same
/// question: a target equal to what is already declared is no edit at all.
pub fn written_version(
    file_type: FileType,
    original: &str,
    new_version: &str,
    full_precision: bool,
) -> String {
    match (file_type, full_precision) {
        // One rule for both Cargo writers; see `match_cargo_precision`.
        (FileType::CargoToml, true) => without_build_metadata(new_version).to_string(),
        (FileType::CargoToml, false) => match_cargo_precision(original, new_version),
        // A Blood tag is a literal Git ref, including its prefix and every segment.
        (FileType::PackageBlood, _) => new_version.to_string(),
        // Gradle versions are written whole, by a writer that takes the target
        // before any precision matching.
        (FileType::GradleCatalog | FileType::GradleScript | FileType::GradleWrapper, _) => {
            new_version.to_string()
        }
        (FileType::Dockerfile | FileType::DockerCompose, false) => {
            match_tag_precision(original, new_version)
        }
        // Refs carry their own prefix.
        (FileType::GithubActions | FileType::PreCommitConfig, _) => {
            match_precision_with_prefix(original, new_version, full_precision)
        }
        // A `v` is how the declaration is written, not part of the release.
        (FileType::Annotated | FileType::MiseToml | FileType::ToolVersions, true) => {
            crate::annotation::reapply_v_prefix(original, new_version)
        }
        (FileType::Annotated | FileType::MiseToml | FileType::ToolVersions, false) => {
            crate::annotation::reapply_v_prefix(
                original,
                &match_version_precision(original, new_version),
            )
        }
        (_, true) => new_version.to_string(),
        (_, false) => match_version_precision(original, new_version),
    }
}

/// Match an image tag's number of release segments, keeping the variant that
/// follows them: `1.24-alpine` raised to `1.25.3-alpine` is `1.25-alpine`.
fn match_tag_precision(original: &str, new_version: &str) -> String {
    use crate::registry::docker::TagPattern;

    match (TagPattern::parse(original), TagPattern::parse(new_version)) {
        (Some(old), Some(new)) if old.segments.len() < new.segments.len() => {
            let segments: Vec<String> = new.segments[..old.segments.len()]
                .iter()
                .map(u64::to_string)
                .collect();
            format!("{}{}{}", new.prefix, segments.join("."), new.suffix)
        }
        _ => new_version.to_string(),
    }
}

/// Match the precision of a new version to the original version's precision.
///
/// For PEP 440 versions (Python), the release segment length is determined by
/// parsing with `pep440_rs`, so post-release (`.post1`), dev (`.dev0`), and
/// pre-release (`a1`, `b1`, `rc1`) suffixes are not counted as release segments
/// and are preserved when the release segment count matches.
///
/// For other version schemes (semver, Go, Ruby…) that `pep440_rs` cannot parse,
/// only the dotted numbers of the release are counted, so a suffix such as
/// `-dev.20261217.1` is likewise preserved when the release segment count
/// matches.
///
/// Examples:
/// - ("2.0", "3.0.5") → "3.0"
/// - ("2.0.0", "3.0.5") → "3.0.5"
/// - ("2", "3.0.5") → "3"
/// - ("1.2.3.4", "5.6.7.8") → "5.6.7.8" (preserve all parts)
/// - ("2.1117.0", "2.1117.0.post1") → "2.1117.0.post1" (post-release preserved)
/// - ("5.0.0-beta", "7.2.0-dev.1") → "7.2.0-dev.1" (pre-release preserved)
pub fn match_version_precision(original: &str, new_version: &str) -> String {
    use pep440_rs::Version;

    // Try PEP 440 parsing first; `.release()` returns only the numeric
    // release tuple, correctly excluding pre/post/dev labels.
    if let (Ok(orig), Ok(new)) = (original.parse::<Version>(), new_version.parse::<Version>()) {
        let orig_len = orig.release().len();
        let new_len = new.release().len();

        return if orig_len >= new_len {
            // Same or fewer release segments - keep the full new version string
            // (including any post/pre/dev suffix) as written by the caller.
            new_version.to_string()
        } else {
            // More release segments than original - truncate to original precision.
            // Any post/pre/dev suffix on the new version is intentionally dropped
            // since it belongs to a more specific release than we're tracking.
            new.release()[..orig_len]
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(".")
        };
    }

    // Every other scheme (semver, Go modules, RubyGems, prefixed tool versions).
    let precision = numeric_release(original).1.split('.').count();
    let (prefix, release) = numeric_release(new_version);
    let components: Vec<&str> = release.split('.').collect();
    if precision >= components.len() {
        new_version.to_string()
    } else {
        format!("{prefix}{}", components[..precision].join("."))
    }
}

/// Split off what stands before a version's dotted numeric release, and that
/// release: `temurin-21.0.5+11.0.LTS` gives `("temurin-", "21.0.5")`.
///
/// The release is the first dotted number, because a name before it may hold a
/// digit of its own (`java17-22.3`), or the first number when none is dotted.
/// What follows it (a pre-release, build metadata, RubyGems' lettered segments)
/// may hold dots too, which separate identifiers and not release components.
fn numeric_release(version: &str) -> (&str, &str) {
    let without_build = version.split('+').next().unwrap_or(version);
    let mut first = None;
    let mut searched = 0;
    while let Some(offset) = without_build[searched..].find(|c: char| c.is_ascii_digit()) {
        let start = searched + offset;
        let end = start + dotted_number_len(&without_build[start..]);
        let number = (&version[..start], &version[start..end]);
        if number.1.contains('.') {
            return number;
        }
        first.get_or_insert(number);
        searched = end;
    }
    first.unwrap_or((version, ""))
}

/// Length of the dot-separated numbers `text` starts with.
fn dotted_number_len(text: &str) -> usize {
    let mut end = 0;
    for component in text.split('.') {
        let digits = component.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            break;
        }
        // Every component after the first is preceded by a dot.
        end += usize::from(end > 0) + digits;
        if digits < component.len() {
            break;
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    /// mise and asdf accept a tool version written with or without a `v`, so a
    /// declaration keeps the form it was written in whichever form the target
    /// carries.
    #[test]
    fn a_tool_version_keeps_the_v_prefix_it_was_written_with() {
        for file_type in [FileType::MiseToml, FileType::ToolVersions] {
            for (original, target, full_precision, written) in [
                ("v22.5", "22.6.0", false, "v22.6"),
                ("v22.5", "v22.6.0", false, "v22.6"),
                ("v22.5", "22.6.0", true, "v22.6.0"),
                ("1.22.3", "v1.22.3", false, "1.22.3"),
                ("1.22", "v1.23.1", true, "1.23.1"),
                ("1.22", "1.23.1", false, "1.23"),
            ] {
                assert_eq!(
                    written_version(file_type, original, target, full_precision),
                    written,
                    "{file_type:?} {original} -> {target} (full precision: {full_precision})"
                );
            }
        }
    }

    #[test]
    fn an_image_tag_keeps_its_variant_at_any_precision() {
        for (original, target, written) in [
            ("1.24-alpine", "1.25.3-alpine", "1.25-alpine"),
            ("1.24", "1.25.3", "1.25"),
            ("v1", "v2.3.4", "v2"),
            ("1.24.1-alpine", "1.25.3-alpine", "1.25.3-alpine"),
        ] {
            for file_type in [FileType::Dockerfile, FileType::DockerCompose] {
                assert_eq!(written_version(file_type, original, target, false), written);
            }
        }
    }

    /// Dots inside a pre-release or build suffix separate identifiers of that
    /// suffix, not release components, so they never shorten a version.
    #[test]
    fn dots_in_a_suffix_are_not_release_components() {
        for (file_type, original, target, written) in [
            (
                FileType::PackageJson,
                "5.0.0-beta",
                "7.2.0-dev.20261217.1",
                "7.2.0-dev.20261217.1",
            ),
            (
                FileType::DenoJson,
                "1.0.0-nightly",
                "1.0.1-nightly.1",
                "1.0.1-nightly.1",
            ),
            (
                FileType::GoMod,
                "v1.0.0-nightly",
                "v1.1.0-nightly.2",
                "v1.1.0-nightly.2",
            ),
            (
                FileType::Gemfile,
                "1.0.0.beta1",
                "1.0.0.rc.1.2",
                "1.0.0.rc.1.2",
            ),
            (
                FileType::Csproj,
                "9.0.0",
                "10.0.0-preview.7.25380.108",
                "10.0.0-preview.7.25380.108",
            ),
            (
                FileType::TerraformTf,
                "1.0.0",
                "1.1.0-alpha.20261217",
                "1.1.0-alpha.20261217",
            ),
            (
                FileType::MiseToml,
                "temurin-21.0.2",
                "temurin-21.0.5+11.0.LTS",
                "temurin-21.0.5+11.0.LTS",
            ),
            (
                FileType::PreCommitConfig,
                "v1.0.0-nightly",
                "v1.1.0-nightly.2",
                "v1.1.0-nightly.2",
            ),
            (
                FileType::Annotated,
                "v1.0.0-nightly",
                "v1.1.0-nightly.2",
                "v1.1.0-nightly.2",
            ),
        ] {
            assert_eq!(
                written_version(file_type, original, target, false),
                written,
                "{file_type:?}: {original} -> {target}"
            );
        }
    }

    /// A declaration shorter than the release still shortens it, suffix and all.
    #[test]
    fn a_shorter_declaration_drops_components_and_the_suffix() {
        for (original, target, written) in [
            ("21", "21.0.5+11.0.LTS", "21"),
            ("1.0", "1.1.0-nightly.2", "1.1"),
            ("v1", "v2.1.0-nightly.2", "v2"),
            ("temurin-21", "temurin-25.0.1+8.0.LTS", "temurin-25"),
            ("1.2.3-nightly", "1.2.4.5-nightly.1", "1.2.4"),
            ("foo2-v1.0", "foo2-v1.1.3", "foo2-v1.1"),
            ("foo2-v1", "foo2-v2.1.3", "foo2-v2"),
            (
                "graalvm-ce-java17-22.3",
                "graalvm-ce-java17-23.0.1",
                "graalvm-ce-java17-23.0",
            ),
            ("temurin-20", "temurin-21+35.1", "temurin-21+35.1"),
        ] {
            assert_eq!(
                match_version_precision(original, target),
                written,
                "{original} -> {target}"
            );
        }
    }

    #[test]
    fn test_match_version_precision() {
        // Major.minor only
        assert_eq!(match_version_precision("2.0", "3.0.5"), "3.0");
        assert_eq!(match_version_precision("2.8", "3.1.2"), "3.1");

        // Full precision
        assert_eq!(match_version_precision("2.0.0", "3.0.5"), "3.0.5");
        assert_eq!(match_version_precision("1.2.3", "4.5.6"), "4.5.6");

        // Major only
        assert_eq!(match_version_precision("2", "3.0.5"), "3");

        // New version has fewer parts than original (edge case)
        assert_eq!(match_version_precision("2.0.0", "3.0"), "3.0");
        assert_eq!(match_version_precision("2.0.0.0", "3.0.5"), "3.0.5");

        // Same precision
        assert_eq!(match_version_precision("1.0.0", "2.0.0"), "2.0.0");

        // PEP 440 post-release suffix must be preserved when release precision matches
        assert_eq!(
            match_version_precision("2.1117.0", "2.1117.0.post1"),
            "2.1117.0.post1"
        );
        assert_eq!(
            match_version_precision("1.0.0", "1.0.0.post2"),
            "1.0.0.post2"
        );

        // PEP 440 pre-release labels (no dot separator) are also preserved
        assert_eq!(match_version_precision("2.0.0", "2.0.1a1"), "2.0.1a1");
        assert_eq!(match_version_precision("2.0.0", "2.0.1b1"), "2.0.1b1");
        assert_eq!(match_version_precision("2.0.0", "2.0.1rc1"), "2.0.1rc1");

        // PEP 440 dev releases are also preserved
        assert_eq!(match_version_precision("2.0.0", "2.0.0.dev1"), "2.0.0.dev1");

        // Truncation path: suffix is dropped when original has lower precision
        assert_eq!(match_version_precision("2.0", "3.0.5.post1"), "3.0");
    }
}
