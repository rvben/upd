//! Alignment module for ensuring consistent package versions across a repository.
//!
//! This module provides functionality to find the highest version of each package
//! used across multiple dependency files and update all occurrences to that version.

use crate::registry::docker::TagPattern;
use crate::updater::{
    AnnotatedUpdater, CargoTomlUpdater, CsprojUpdater, DockerUpdater, FileType, GemfileUpdater,
    GithubActionsUpdater, GoModUpdater, Lang, MiseUpdater, PackageJsonUpdater, ParseWarnings,
    ParsedDependency, PreCommitUpdater, PyProjectUpdater, RegistryRoute, RequirementsUpdater,
    TerraformUpdater, Updater,
};
use crate::version::compare::compare_loose;
use crate::version::{TagVersion, is_stable_pep440};
use anyhow::Result;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Represents a single occurrence of a package in a file
#[derive(Debug, Clone)]
pub struct PackageOccurrence {
    /// Path to the file containing this package
    pub file_path: PathBuf,
    /// Type of the dependency file
    pub file_type: FileType,
    /// Version string as it appears in the file
    pub version: String,
    /// Line number where the package is defined (if available)
    pub line_number: Option<usize>,
    /// Whether this package has upper bound constraints (e.g., <3.0)
    pub has_upper_bound: bool,
    /// Package name with its original casing as it appears in the file.
    ///
    /// The HashMap key in `scan_packages` is lowercased for case-insensitive
    /// deduplication, but OSV NuGet lookups are case-sensitive. This field
    /// carries the un-normalized name so audit queries reach the right advisory.
    pub original_name: String,
    /// Whether this occurrence can be bumped to a newer version.
    ///
    /// `false` for commit-pinned references such as Go pseudo-versions.  These
    /// are still included so the audit path can inspect them, but they must not
    /// participate in alignment comparisons or update attempts.
    pub is_bumpable: bool,
    /// The registry the occurrence resolves through, when its file routes
    /// entries between several registries; `None` on a single-registry file.
    ///
    /// Carried over from [`ParsedDependency::registry`]. Audit routes on it:
    /// a deno.json's `npm:` specifiers audit as npm, its `jsr:` ones name
    /// packages no OSV ecosystem covers and are reported as not audited.
    pub registry: Option<RegistryRoute>,
    /// Canonical GitHub owner/repo for Blood alignment. A local name alone
    /// does not identify a dependency across manifests.
    pub github_repo: Option<String>,
}

impl Default for PackageOccurrence {
    fn default() -> Self {
        // Only a base for struct-update syntax in tests; `file_type` has no
        // meaningful default and is always stated at a real construction.
        Self {
            file_path: PathBuf::new(),
            file_type: FileType::Requirements,
            version: String::new(),
            line_number: None,
            has_upper_bound: false,
            original_name: String::new(),
            is_bumpable: true,
            registry: None,
            github_repo: None,
        }
    }
}

/// Result of alignment analysis for a single package
#[derive(Debug, Clone)]
pub struct PackageAlignment {
    /// Name of the package
    pub package_name: String,
    /// The highest version found across all occurrences
    pub highest_version: String,
    /// All occurrences of this package
    pub occurrences: Vec<PackageOccurrence>,
    /// Language/ecosystem of this package
    pub lang: Lang,
    /// Whether the run writes a version whole rather than at the precision the
    /// declaration already uses. It decides whether two declarations differing
    /// only in precision are a misalignment: by default they cannot be written
    /// apart, and under `--full-precision` they can.
    pub full_precision: bool,
}

impl PackageAlignment {
    /// Whether raising `occurrence` to the highest version would change its file.
    ///
    /// A declaration is raised by writing a new string into it, and a writer
    /// keeps the precision and `v` prefix the declaration already uses. Two
    /// declarations a writer cannot express apart (`1.0` against `1.0.0`)
    /// therefore already agree, and an edit between them would write the bytes
    /// that are already there. Cargo ignores semver build metadata in a
    /// requirement and upd writes a Cargo version without it, so a Cargo
    /// declaration is compared as the release it names.
    pub fn is_at_highest(&self, occurrence: &PackageOccurrence) -> bool {
        let target = crate::version::written_version(
            occurrence.file_type,
            &occurrence.version,
            &self.highest_version,
            self.full_precision,
        );
        match self.lang {
            Lang::Rust => target == crate::version::without_build_metadata(&occurrence.version),
            _ => target == occurrence.version,
        }
    }

    /// Whether align would rewrite `occurrence`: it is below the highest
    /// version, carries no upper bound, and names a version align can edit.
    pub fn is_misaligned(&self, occurrence: &PackageOccurrence) -> bool {
        occurrence.is_bumpable && !occurrence.has_upper_bound && !self.is_at_highest(occurrence)
    }

    /// Returns true if any occurrence is misaligned (not at highest version)
    pub fn has_misalignment(&self) -> bool {
        self.occurrences.iter().any(|o| self.is_misaligned(o))
    }

    /// Returns only the misaligned occurrences (excluding those at highest version, with constraints, or not bumpable)
    pub fn misaligned_occurrences(&self) -> Vec<&PackageOccurrence> {
        self.occurrences
            .iter()
            .filter(|o| self.is_misaligned(o))
            .collect()
    }
}

/// Overall result of alignment analysis
#[derive(Debug, Default)]
pub struct AlignResult {
    /// All packages found with their alignments
    pub packages: Vec<PackageAlignment>,
    /// Total count of misaligned package occurrences
    pub misaligned_count: usize,
    /// Total number of files scanned
    pub total_files: usize,
}

/// Get the appropriate updater for a file type
fn get_updater(file_type: FileType, warnings: ParseWarnings) -> Box<dyn Updater> {
    match file_type {
        FileType::Requirements => Box::new(RequirementsUpdater::new()),
        FileType::PyProject => Box::new(PyProjectUpdater::new()),
        FileType::PackageJson => Box::new(PackageJsonUpdater::new()),
        // Parse-only: alignment never resolves, so no JSR client is built
        // here — the pattern MiseUpdater::new_parse_only() follows.
        FileType::DenoJson => Box::new(crate::updater::DenoUpdater::new_parse_only()),
        FileType::PackageBlood => Box::new(crate::updater::BloodUpdater::new_parse_only()),
        FileType::CargoToml => Box::new(CargoTomlUpdater::new()),
        FileType::GoMod => Box::new(GoModUpdater::new()),
        FileType::Gemfile => Box::new(GemfileUpdater::new()),
        FileType::Csproj => Box::new(CsprojUpdater::new()),
        FileType::GradleCatalog | FileType::GradleScript | FileType::GradleWrapper => {
            Box::new(crate::updater::GradleUpdater::new())
        }
        FileType::GithubActions => Box::new(GithubActionsUpdater::new()),
        FileType::PreCommitConfig => Box::new(PreCommitUpdater::new()),
        FileType::MiseToml | FileType::ToolVersions => Box::new(MiseUpdater::new_parse_only()),
        FileType::TerraformTf => Box::new(TerraformUpdater::new()),
        FileType::Dockerfile | FileType::DockerCompose => Box::new(DockerUpdater::new()),
        FileType::FlakeLock => Box::new(crate::updater::FlakeLockUpdater::new()),
        FileType::Annotated => Box::new(AnnotatedUpdater::new_parse_only(warnings)),
    }
}

/// Convert from updater's ParsedDependency to PackageOccurrence
fn to_occurrence(dep: &ParsedDependency, path: &Path, file_type: FileType) -> PackageOccurrence {
    PackageOccurrence {
        file_path: path.to_path_buf(),
        file_type,
        version: dep.version.clone(),
        line_number: dep.line_number,
        has_upper_bound: dep.has_upper_bound,
        original_name: dep.name.clone(),
        is_bumpable: dep.is_bumpable,
        registry: dep.registry,
        github_repo: dep.github_repo.clone(),
    }
}

/// Scan all dependency files and collect package versions grouped by package name and language
pub fn scan_packages(
    files: &[(PathBuf, FileType)],
    langs: &[Lang],
    warnings: ParseWarnings,
) -> Result<HashMap<(String, Lang), Vec<PackageOccurrence>>> {
    let mut packages: HashMap<(String, Lang), Vec<PackageOccurrence>> = HashMap::new();

    for (path, file_type) in files {
        let updater = get_updater(*file_type, warnings);
        let deps = updater.parse_dependencies(path)?;
        let lang = file_type.lang();

        for dep in deps {
            if !langs.is_empty() && !langs.contains(&lang) {
                continue;
            }
            let key = (dep.name.to_lowercase(), lang);
            packages
                .entry(key)
                .or_default()
                .push(to_occurrence(&dep, path, *file_type));
        }
    }

    Ok(packages)
}

/// Find the highest version for each package and identify misalignments
pub fn find_alignments(
    packages: HashMap<(String, Lang), Vec<PackageOccurrence>>,
    full_precision: bool,
) -> AlignResult {
    let mut result = AlignResult::default();

    let groups = packages
        .into_iter()
        .flat_map(|((name, lang), occurrences)| {
            by_channel(occurrences, lang)
                .into_iter()
                .map(move |occurrences| (name.clone(), lang, occurrences))
        });
    for (package_name, lang, occurrences) in groups {
        // Annotated lines carry their own per-line source; two lines that share a
        // package name may resolve against different registries, so aligning them
        // would write one ecosystem's release into another's pin.
        if lang == Lang::Annotated {
            continue;
        }

        // Skip packages that only appear once (already "aligned")
        if occurrences.len() <= 1 {
            continue;
        }

        // Find highest version, only considering non-constrained occurrences
        let highest = find_highest_version(&occurrences, lang);

        if let Some(highest_version) = highest {
            let alignment = PackageAlignment {
                package_name: package_name.clone(),
                highest_version: highest_version.clone(),
                occurrences,
                lang,
                full_precision,
            };

            if alignment.has_misalignment() {
                result.misaligned_count += alignment.misaligned_occurrences().len();
            }

            result.packages.push(alignment);
        }
    }

    // Sort by package name for consistent output
    result.packages.sort_by(|a, b| {
        (&a.package_name, &a.highest_version).cmp(&(&b.package_name, &b.highest_version))
    });

    result
}

/// Only compare releases of the same Git repository or image variant.
/// An unresolved Blood URL cannot establish a shared source.
fn by_channel(occurrences: Vec<PackageOccurrence>, lang: Lang) -> Vec<Vec<PackageOccurrence>> {
    if lang == Lang::Blood {
        let mut repos: BTreeMap<String, Vec<PackageOccurrence>> = BTreeMap::new();
        for occurrence in occurrences {
            if let Some(repo) = &occurrence.github_repo {
                repos.entry(repo.clone()).or_default().push(occurrence);
            }
        }
        return repos.into_values().collect();
    }
    if lang != Lang::Docker {
        return vec![occurrences];
    }
    let mut channels: BTreeMap<(String, String), Vec<PackageOccurrence>> = BTreeMap::new();
    for occurrence in occurrences {
        let channel = TagPattern::parse(&occurrence.version).map_or_else(
            || (String::new(), occurrence.version.clone()),
            |tag| (tag.prefix, tag.suffix),
        );
        channels.entry(channel).or_default().push(occurrence);
    }
    channels.into_values().collect()
}

/// Find the highest stable version among occurrences
fn find_highest_version(occurrences: &[PackageOccurrence], lang: Lang) -> Option<String> {
    occurrences
        .iter()
        .filter(|o| o.is_bumpable) // Skip commit-pinned refs (e.g. Go pseudo-versions)
        .filter(|o| !o.has_upper_bound) // Skip constrained versions
        .filter(|o| is_stable_version(&o.version, lang)) // Skip pre-releases
        // Release segments compare with implicit trailing zeros, so `v4` and
        // `v4.0.0` name one release and compare Equal. `max_by` keeps the last
        // of several equal maxima, which would leave the winner resting on
        // whichever file the walk reached last. Breaking the tie toward the
        // more precise declaration keeps the result independent of walk order,
        // and stops a raise from ever shortening a declaration.
        .max_by(|a, b| {
            compare_versions(&a.version, &b.version, lang)
                .then_with(|| release_segments(&a.version).cmp(&release_segments(&b.version)))
        })
        .map(|o| o.version.clone())
}

/// How precisely a version names its release: the number of dot-separated
/// segments, ignoring a `v` prefix, pre-release suffix and build metadata.
fn release_segments(version: &str) -> usize {
    let bare = version.strip_prefix('v').unwrap_or(version);
    let release = crate::version::without_build_metadata(bare);
    let release = release.split('-').next().unwrap_or(release);
    release.split('.').count()
}

/// Check if a version is stable (not a pre-release)
pub(crate) fn is_stable_version(version: &str, lang: Lang) -> bool {
    match lang {
        Lang::Python => is_stable_pep440(version),
        Lang::Gradle => !crate::version::gradle::is_prerelease(version),
        Lang::Node | Lang::Deno | Lang::Rust | Lang::Go | Lang::DotNet => {
            // Semver pre-release indicator: a hyphen before any build
            // metadata, which may itself contain hyphens (`+spec-1.1.0`)
            !crate::version::without_build_metadata(version).contains('-')
        }
        // A locked commit is not a release, so it is never a prerelease.
        Lang::Nix => true,
        Lang::Ruby => {
            let v = version.to_lowercase();
            !v.contains(".pre")
                && !v.contains(".rc")
                && !v.contains(".beta")
                && !v.contains(".alpha")
        }
        Lang::Docker => {
            let tag = version.to_ascii_lowercase();
            !["-alpha", "-beta", "-rc", "-pre"]
                .iter()
                .any(|marker| tag.contains(marker))
        }
        Lang::Actions
        | Lang::PreCommit
        | Lang::Mise
        | Lang::Terraform
        | Lang::GithubReleases
        | Lang::Blood
        | Lang::Annotated => {
            // Tags follow no single grammar: a hyphen after the `+` can
            // still mark an early-access build (`23+25-ea-leyden`)
            let v = version.strip_prefix('v').unwrap_or(version);
            !v.contains('-')
        }
    }
}

/// Compare two versions within the same ecosystem.
///
/// Returns `Ordering::Greater` if `a` is newer than `b`, `Ordering::Less` if older,
/// and `Ordering::Equal` if they are the same version. Used by updaters to enforce
/// the no-downgrade invariant before writing any version change.
pub(crate) fn compare_versions(a: &str, b: &str, lang: Lang) -> std::cmp::Ordering {
    match lang {
        Lang::Python => compare_pep440(a, b),
        Lang::Gradle => crate::version::gradle::compare(a, b),
        Lang::Node | Lang::Deno | Lang::Rust | Lang::Ruby | Lang::DotNet => compare_semver(a, b),
        Lang::Go => compare_go_version(a, b),
        // Commits carry no order of their own.
        Lang::Nix => std::cmp::Ordering::Equal,
        Lang::Actions
        | Lang::PreCommit
        | Lang::Mise
        | Lang::Terraform
        | Lang::GithubReleases
        | Lang::Blood
        | Lang::Annotated
        | Lang::Docker => {
            let clean_a = a.trim_start_matches('v');
            let clean_b = b.trim_start_matches('v');
            compare_semver(clean_a, clean_b)
        }
    }
}

/// Whether `declared` names a release no older than `requested`.
///
/// Release segments compare with implicit trailing zeros, so a declaration that
/// differs from the request only in precision (`1.0` against `1.0.0`) names the
/// same release and satisfies it. A shorter string is not automatically a
/// satisfied one, though: `3.2` against a requested `3.2.1` is an earlier
/// release spelled at lower precision, not the same one spelled shorter.
///
/// Callers outside this module write version strings into files and need to
/// know whether an edit is still owed, which is the question this answers. The
/// comparator itself stays private so that the ecosystem rules it encodes have
/// one entry point.
pub fn names_release_at_least(declared: &str, requested: &str, lang: Lang) -> bool {
    compare_versions(declared, requested, lang) != std::cmp::Ordering::Less
}

/// Whether `declared` names a release no older than `requested`, when both
/// name a single release in `lang`.
///
/// An exact-equality operator (`==2.28.0` in Python, `=1.2.3` in Cargo and
/// npm) still names a single release. `None` when either is a range
/// (`>=1.0,<2`, `^1.2`, `==2.28.*`) or otherwise not a version: the
/// comparator orders such strings as text, and operators sort above digits,
/// so its answer there says nothing about the releases involved.
pub fn release_at_least(declared: &str, requested: &str, lang: Lang) -> Option<bool> {
    let (declared, requested) = (
        single_release(declared, lang)?,
        single_release(requested, lang)?,
    );
    Some(names_release_at_least(declared, requested, lang))
}

/// The release `version` names, without an exact-equality operator, when it
/// names exactly one.
fn single_release(version: &str, lang: Lang) -> Option<&str> {
    let exact = if lang == Lang::Python { "==" } else { "=" };
    let version = version.strip_prefix(exact).unwrap_or(version).trim();
    let names_release = match lang {
        Lang::Python => pep440_rs::Version::from_str(version).is_ok(),
        Lang::Gradle | Lang::Nix => false,
        // `TagVersion` reads anything after a prerelease hyphen as the tag,
        // so a range behind one (`3.0.0-alpha || 1.0.0`) would pass it;
        // a single release has no characters beyond a version's own.
        _ => {
            version
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
                && TagVersion::parse(version).is_some()
        }
    };
    names_release.then_some(version)
}

/// Compare PEP 440 versions
fn compare_pep440(a: &str, b: &str) -> std::cmp::Ordering {
    match (
        pep440_rs::Version::from_str(a),
        pep440_rs::Version::from_str(b),
    ) {
        (Ok(va), Ok(vb)) => va.cmp(&vb),
        _ => a.cmp(b), // Fallback to string comparison
    }
}

/// Compare semver versions. Falls back to `TagVersion` (N-segment numeric
/// ordering) when strict semver parsing fails, so callers handling git-tag
/// style versions with 4+ release segments don't collapse to lexical compare.
fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    // Clean up version strings (remove ^, ~, =, v prefixes)
    let clean_a = a.trim_start_matches(['^', '~', '=', 'v']);
    let clean_b = b.trim_start_matches(['^', '~', '=', 'v']);

    // Strict semver path - preserves prerelease ordering for ecosystems
    // that rely on it (Node, Rust, Ruby, .NET, Go).
    if let (Ok(va), Ok(vb)) = (
        semver::Version::parse(clean_a),
        semver::Version::parse(clean_b),
    ) {
        return va.cmp(&vb);
    }

    // Fallback for N-segment tags and other loose version strings.
    match (TagVersion::parse(clean_a), TagVersion::parse(clean_b)) {
        (Some(ta), Some(tb)) => ta.cmp(&tb),
        _ => compare_loose(clean_a, clean_b),
    }
}

/// Compare Go module versions
fn compare_go_version(a: &str, b: &str) -> std::cmp::Ordering {
    // Go uses semver with 'v' prefix
    let clean_a = a.trim_start_matches('v');
    let clean_b = b.trim_start_matches('v');
    compare_semver(clean_a, clean_b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Precision is measured on the release alone. Counting raw dots would rank
    /// `1.0.0+build.1` above `1.0.0` and hand every metadata-carrying
    /// declaration the tie, which installs a different arbitrary winner rather
    /// than removing one.
    #[test]
    fn precision_counts_release_segments_only() {
        assert_eq!(release_segments("1.0"), 2);
        assert_eq!(release_segments("1.0.0"), 3);
        assert_eq!(release_segments("v1.0.0"), 3, "a v prefix is not a segment");
        assert_eq!(
            release_segments("1.0.0+build.1"),
            3,
            "build metadata must not inflate precision"
        );
        assert_eq!(
            release_segments("23+38"),
            1,
            "build metadata must not inflate precision"
        );
        assert_eq!(
            release_segments("1.0.0-rc.1"),
            3,
            "a pre-release suffix is not a segment"
        );
    }

    /// A shorter version string is two different things depending on what it
    /// omits, and a writer deciding whether an edit is still owed has to tell
    /// them apart. `1.0` omits zeros it implies, so it already names `1.0.0`.
    /// `3.2` omits a `1` it does not imply, so it names an earlier release than
    /// `3.2.1` and the edit is still outstanding.
    #[test]
    fn a_declaration_satisfies_a_request_only_when_it_is_not_an_earlier_release() {
        assert!(
            names_release_at_least("1.0", "1.0.0", Lang::Rust),
            "trailing zeros are implied, so these name one release"
        );
        assert!(
            names_release_at_least("1.0.0", "1.0", Lang::Rust),
            "the same holds with the operands the other way round"
        );
        assert!(
            !names_release_at_least("3.2", "3.2.1", Lang::Python),
            "3.2 is an earlier release than 3.2.1, not 3.2.1 spelled shorter"
        );
        assert!(
            names_release_at_least("3.3", "3.2.1", Lang::Python),
            "a later release satisfies the request"
        );
        assert!(
            names_release_at_least("v4", "v4.0.0", Lang::Actions),
            "a v prefix does not change which release a string names"
        );
        assert!(
            !names_release_at_least("v4.0.0", "v4.1.0", Lang::Actions),
            "a v prefix does not excuse an earlier release either"
        );
    }

    /// `1.0` and `1.0.0` name one release, so neither is higher and the order
    /// occurrences arrive in must not decide the winner. The more precise
    /// spelling wins, which also gives a genuinely lower declaration a target
    /// that keeps every segment it declared: `0.9.5` is raised to `1.0.0`,
    /// not written down to `1.0`.
    #[test]
    fn a_precision_tie_is_won_by_the_more_precise_declaration_in_either_order() {
        let occurrence = |path: &str, version: &str| PackageOccurrence {
            file_path: PathBuf::from(path),
            file_type: FileType::CargoToml,
            version: version.into(),
            line_number: Some(1),
            has_upper_bound: false,
            original_name: "serde".into(),
            is_bumpable: true,
            ..Default::default()
        };
        let highest = |occurrences: Vec<PackageOccurrence>| {
            find_alignments(
                HashMap::from([(("serde".to_string(), Lang::Rust), occurrences)]),
                false,
            )
            .packages[0]
                .highest_version
                .clone()
        };

        assert_eq!(
            highest(vec![
                occurrence("a/Cargo.toml", "1.0"),
                occurrence("b/Cargo.toml", "1.0.0"),
            ]),
            "1.0.0"
        );
        assert_eq!(
            highest(vec![
                occurrence("a/Cargo.toml", "1.0.0"),
                occurrence("b/Cargo.toml", "1.0"),
            ]),
            "1.0.0",
            "the winner must not depend on which declaration is seen last"
        );
        assert_eq!(
            highest(vec![
                occurrence("a/Cargo.toml", "0.9.5"),
                occurrence("b/Cargo.toml", "1.0"),
                occurrence("c/Cargo.toml", "1.0.0"),
            ]),
            "1.0.0",
            "a lower declaration must be raised to the more precise spelling"
        );
    }

    /// A PEP 440 local version selects a different artifact (`+cpu`), so unlike
    /// Cargo build metadata it keeps two Python declarations apart.
    #[test]
    fn a_python_local_version_is_not_its_public_release() {
        let occurrence = |path: &str, version: &str| PackageOccurrence {
            file_path: PathBuf::from(path),
            file_type: FileType::PyProject,
            version: version.into(),
            line_number: Some(1),
            has_upper_bound: false,
            original_name: "torch".into(),
            is_bumpable: true,
            ..Default::default()
        };
        let result = find_alignments(
            HashMap::from([(
                ("torch".to_string(), Lang::Python),
                vec![
                    occurrence("a/pyproject.toml", "2.1.0"),
                    occurrence("b/pyproject.toml", "2.1.0+cpu"),
                ],
            )]),
            false,
        );
        assert_eq!(result.packages[0].highest_version, "2.1.0+cpu");
        let misaligned: Vec<&str> = result.packages[0]
            .misaligned_occurrences()
            .iter()
            .map(|o| o.version.as_str())
            .collect();
        assert_eq!(misaligned, ["2.1.0"]);
    }

    #[test]
    fn test_is_stable_version_python() {
        assert!(is_stable_version("1.0.0", Lang::Python));
        assert!(is_stable_version("2.31.0", Lang::Python));
        assert!(!is_stable_version("1.0.0a1", Lang::Python));
        assert!(!is_stable_version("1.0.0b2", Lang::Python));
        assert!(!is_stable_version("1.0.0rc1", Lang::Python));
        assert!(!is_stable_version("1.0.0dev1", Lang::Python));
        assert!(!is_stable_version("1.0.0alpha", Lang::Python));
        assert!(!is_stable_version("1.0.0beta", Lang::Python));
    }

    #[test]
    fn test_is_stable_version_semver() {
        assert!(is_stable_version("1.0.0", Lang::Node));
        assert!(is_stable_version("4.17.21", Lang::Rust));
        assert!(!is_stable_version("1.0.0-alpha", Lang::Node));
        assert!(!is_stable_version("1.0.0-beta.1", Lang::Rust));
        assert!(!is_stable_version("1.0.0-rc.1", Lang::Go));
    }

    /// Semver build metadata may carry hyphens (`0.25.13+spec-1.1.0`); only a
    /// hyphen before the `+` marks a pre-release.
    #[test]
    fn a_hyphen_in_build_metadata_is_not_a_prerelease() {
        for lang in [Lang::Node, Lang::Rust, Lang::Go, Lang::DotNet] {
            assert!(is_stable_version("0.25.13+spec-1.1.0", lang), "{lang:?}");
            assert!(!is_stable_version("1.0.0-rc.1+build-2", lang), "{lang:?}");
        }

        let occurrence = |version: &str| PackageOccurrence {
            file_path: PathBuf::from("Cargo.toml"),
            file_type: FileType::CargoToml,
            version: version.into(),
            line_number: Some(1),
            has_upper_bound: false,
            original_name: "toml_edit".into(),
            is_bumpable: true,
            ..Default::default()
        };
        let occurrences = [occurrence("0.25.10"), occurrence("0.25.13+spec-1.1.0")];
        for lang in [Lang::Rust, Lang::Node] {
            assert_eq!(
                find_highest_version(&occurrences, lang).as_deref(),
                Some("0.25.13+spec-1.1.0"),
                "{lang:?}"
            );
        }
    }

    /// Tags follow no single grammar, and a hyphen after the `+` can still mark
    /// an early-access build: BellSoft publishes `23+25-ea-leyden` beside the
    /// release `23+38`. The release stays the alignment target.
    #[test]
    fn a_tag_suffix_after_the_build_number_still_marks_an_early_access_build() {
        for lang in [
            Lang::Actions,
            Lang::PreCommit,
            Lang::Mise,
            Lang::Terraform,
            Lang::GithubReleases,
        ] {
            assert!(is_stable_version("23+38", lang), "{lang:?}");
            assert!(!is_stable_version("23+25-ea-leyden", lang), "{lang:?}");
        }

        let occurrence = |version: &str| PackageOccurrence {
            file_path: PathBuf::from(".mise.toml"),
            file_type: FileType::MiseToml,
            version: version.into(),
            line_number: Some(1),
            has_upper_bound: false,
            original_name: "github:bell-sw/Liberica".into(),
            is_bumpable: true,
            ..Default::default()
        };
        let occurrences = [occurrence("23+38"), occurrence("23+25-ea-leyden")];
        assert_eq!(
            find_highest_version(&occurrences, Lang::Mise).as_deref(),
            Some("23+38")
        );
    }

    #[test]
    fn test_compare_versions_semver() {
        use std::cmp::Ordering;
        assert_eq!(compare_semver("1.0.0", "2.0.0"), Ordering::Less);
        assert_eq!(compare_semver("2.0.0", "1.0.0"), Ordering::Greater);
        assert_eq!(compare_semver("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_semver("1.5.0", "1.10.0"), Ordering::Less);
        assert_eq!(compare_semver("^1.0.0", "^2.0.0"), Ordering::Less);
    }

    #[test]
    fn test_package_alignment_has_misalignment() {
        let alignment = PackageAlignment {
            package_name: "requests".to_string(),
            highest_version: "2.31.0".to_string(),
            lang: Lang::Python,
            full_precision: false,
            occurrences: vec![
                PackageOccurrence {
                    file_path: PathBuf::from("requirements.txt"),
                    file_type: FileType::Requirements,
                    version: "2.28.0".to_string(),
                    line_number: Some(1),
                    has_upper_bound: false,
                    original_name: "requests".to_string(),
                    is_bumpable: true,
                    ..Default::default()
                },
                PackageOccurrence {
                    file_path: PathBuf::from("requirements-dev.txt"),
                    file_type: FileType::Requirements,
                    version: "2.31.0".to_string(),
                    line_number: Some(1),
                    has_upper_bound: false,
                    original_name: "requests".to_string(),
                    is_bumpable: true,
                    ..Default::default()
                },
            ],
        };

        assert!(alignment.has_misalignment());
        assert_eq!(alignment.misaligned_occurrences().len(), 1);
    }

    #[test]
    fn test_package_alignment_skips_constrained() {
        let alignment = PackageAlignment {
            package_name: "django".to_string(),
            highest_version: "4.2.0".to_string(),
            lang: Lang::Python,
            full_precision: false,
            occurrences: vec![
                PackageOccurrence {
                    file_path: PathBuf::from("requirements.txt"),
                    file_type: FileType::Requirements,
                    version: "3.2.0".to_string(),
                    line_number: Some(1),
                    has_upper_bound: true, // Has constraint, should be skipped
                    original_name: "django".to_string(),
                    is_bumpable: true,
                    ..Default::default()
                },
                PackageOccurrence {
                    file_path: PathBuf::from("requirements-dev.txt"),
                    file_type: FileType::Requirements,
                    version: "4.2.0".to_string(),
                    line_number: Some(1),
                    has_upper_bound: false,
                    original_name: "django".to_string(),
                    is_bumpable: true,
                    ..Default::default()
                },
            ],
        };

        // No misalignment because the lower version has upper bound constraint
        assert!(!alignment.has_misalignment());
    }

    /// scan_packages must preserve the original package-name casing in each
    /// PackageOccurrence so that OSV audit queries use the correct name.
    ///
    /// OSV's NuGet ecosystem is case-sensitive: querying with "newtonsoft.json"
    /// returns no results, but "Newtonsoft.Json" returns CVE advisories. The
    /// HashMap key is intentionally lowercased for deduplication; the
    /// original_name field carries the un-lowercased form for audit queries.
    #[test]
    fn test_scan_packages_preserves_original_name_casing() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Create a minimal .csproj with a mixed-case NuGet package name
        let mut f = NamedTempFile::with_suffix(".csproj").unwrap();
        write!(
            f,
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <ItemGroup>
    <PackageReference Include="Newtonsoft.Json" Version="12.0.1" />
  </ItemGroup>
</Project>"#
        )
        .unwrap();

        let path = f.path().to_path_buf();
        let files = vec![(path, FileType::Csproj)];

        let packages = scan_packages(&files, &[], ParseWarnings::Suppress).unwrap();

        // The HashMap key must be lowercased for deduplication
        let key = ("newtonsoft.json".to_string(), Lang::DotNet);
        let occurrences = packages
            .get(&key)
            .expect("package not found under lowercased key");
        assert_eq!(occurrences.len(), 1);

        // The occurrence must carry the original, un-lowercased name for OSV queries
        assert_eq!(
            occurrences[0].original_name, "Newtonsoft.Json",
            "original_name must preserve casing; lowercased name fails OSV NuGet lookups"
        );
    }

    /// When the same Go module appears as a pseudo-version in one go.mod and as a
    /// semver release in another, `find_alignments` must NOT report a misalignment.
    /// Pseudo-versions are commit pins, not version choices, so they must be excluded
    /// from alignment comparisons.
    #[test]
    fn test_find_alignments_no_misalignment_for_pseudo_version() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        let mut file_a = NamedTempFile::with_suffix(".mod").unwrap();
        write!(
            file_a,
            "module example.com/a\n\nrequire golang.org/x/crypto v0.0.0-20200115085410-6d4e4cb37c7d\n"
        )
        .unwrap();

        let mut file_b = NamedTempFile::with_suffix(".mod").unwrap();
        write!(
            file_b,
            "module example.com/b\n\nrequire golang.org/x/crypto v0.17.0\n"
        )
        .unwrap();

        // We use scan_packages on actual go.mod files to get real ParsedDependency values.
        // The file extension is .mod, not go.mod, so we specify the FileType directly.
        let files = vec![
            (file_a.path().to_path_buf(), FileType::GoMod),
            (file_b.path().to_path_buf(), FileType::GoMod),
        ];
        let packages = scan_packages(&files, &[], ParseWarnings::Suppress).unwrap();
        let result = find_alignments(packages, false);

        // There must be no misaligned occurrences - the pseudo-version is a pin, not
        // a version choice that should be aligned to v0.17.0.
        assert_eq!(
            result.misaligned_count, 0,
            "pseudo-version occurrence must not be counted as misaligned"
        );

        // The package may appear in result.packages (with highest_version = v0.17.0),
        // but has_misalignment must be false.
        if let Some(alignment) = result
            .packages
            .iter()
            .find(|p| p.package_name == "golang.org/x/crypto")
        {
            assert!(
                !alignment.has_misalignment(),
                "has_misalignment must be false when the only lower occurrence is a pseudo-version"
            );
        }
    }

    #[test]
    fn pre_commit_sha_pins_and_unreadable_refs_are_visible_but_never_aligned() {
        let dir = tempfile::tempdir().unwrap();
        let yaml = dir.path().join(".pre-commit-config.yaml");
        let toml = dir.path().join("prek.toml");
        let sha = "1234567890abcdef1234567890abcdef12345678";
        for rev in [sha, "main"] {
            std::fs::write(
                &yaml,
                format!(
                    "repos:\n- repo: https://github.com/owner/repo\n  rev: {rev} # frozen: v1.0.0\n"
                ),
            )
            .unwrap();
            std::fs::write(
                &toml,
                "[[repos]]\nrepo = 'https://github.com/owner/repo'\nrev = 'v2.0.0'\n",
            )
            .unwrap();
            let files = vec![
                (yaml.clone(), FileType::PreCommitConfig),
                (toml.clone(), FileType::PreCommitConfig),
            ];
            let packages = scan_packages(&files, &[], ParseWarnings::Suppress).unwrap();
            let occurrences = &packages[&("owner/repo".into(), Lang::PreCommit)];
            assert_eq!(occurrences.len(), 2);
            assert!(
                !occurrences
                    .iter()
                    .find(|o| o.version == rev)
                    .unwrap()
                    .is_bumpable
            );
            let result = find_alignments(packages, false);
            assert_eq!(result.misaligned_count, 0);
            assert_eq!(result.packages[0].highest_version, "v2.0.0");
        }
    }

    /// scan_packages must include pseudo-version Go dependencies so that the audit path
    /// can see them. The occurrence must carry `is_bumpable: false`.
    #[test]
    fn test_scan_packages_includes_pseudo_version_with_is_bumpable_false() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        let mut f = NamedTempFile::with_suffix(".mod").unwrap();
        write!(
            f,
            "module example.com/mymodule\n\nrequire golang.org/x/crypto v0.0.0-20200115085410-6d4e4cb37c7d\n"
        )
        .unwrap();

        let files = vec![(f.path().to_path_buf(), FileType::GoMod)];
        let packages = scan_packages(&files, &[], ParseWarnings::Suppress).unwrap();

        let key = ("golang.org/x/crypto".to_string(), Lang::Go);
        let occurrences = packages
            .get(&key)
            .expect("pseudo-version package not found by scan_packages");
        assert_eq!(occurrences.len(), 1);
        assert_eq!(occurrences[0].version, "v0.0.0-20200115085410-6d4e4cb37c7d");
        assert!(
            !occurrences[0].is_bumpable,
            "pseudo-version occurrence must have is_bumpable == false"
        );
    }

    /// A PEP 440 prefix match names a series, not a release, so alignment must
    /// neither carry another file's version into it nor take it as the version
    /// to carry. `pyyaml==6.*` was reported as misaligned against a sibling
    /// `pyyaml==6.0.3` and rewritten to `==6.0`, which resolves lower than the
    /// range it replaced.
    #[test]
    fn test_scan_packages_marks_a_prefix_match_not_bumpable() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // One prefix match per PEP 508 section a Python file offers, so no one
        // of them can go back to being alignable unnoticed.
        let mut toml = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            toml,
            r#"[project]
name = "demo"
dependencies = ["pyyaml==6.*"]

[project.optional-dependencies]
dev = ["pyyaml==6.0.*"]
"#
        )
        .unwrap();
        let mut txt = NamedTempFile::with_suffix(".txt").unwrap();
        writeln!(txt, "pyyaml==6.*").unwrap();
        let mut anchor = NamedTempFile::with_suffix(".txt").unwrap();
        writeln!(anchor, "pyyaml==6.0.3").unwrap();

        let files = vec![
            (toml.path().to_path_buf(), FileType::PyProject),
            (txt.path().to_path_buf(), FileType::Requirements),
            (anchor.path().to_path_buf(), FileType::Requirements),
        ];
        let packages = scan_packages(&files, &[], ParseWarnings::Suppress).unwrap();

        let occurrences = packages
            .get(&("pyyaml".to_string(), Lang::Python))
            .expect("pyyaml not found by scan_packages");
        let prefix_matches: Vec<&PackageOccurrence> = occurrences
            .iter()
            .filter(|o| o.version.ends_with('*'))
            .collect();
        assert_eq!(
            prefix_matches.len(),
            3,
            "every prefix match must stay visible to the audit path: {occurrences:?}"
        );
        for occurrence in &prefix_matches {
            assert!(
                !occurrence.is_bumpable,
                "a prefix match names no release alignment can raise: {occurrence:?}"
            );
        }

        let alignment = PackageAlignment {
            package_name: "pyyaml".to_string(),
            highest_version: find_highest_version(occurrences, Lang::Python).unwrap(),
            occurrences: occurrences.clone(),
            lang: Lang::Python,
            full_precision: false,
        };
        assert_eq!(alignment.highest_version, "6.0.3");
        assert!(
            !alignment.has_misalignment(),
            "each '==6.*' already admits 6.0.3, so there is nothing to align"
        );
    }

    /// Poetry writes its own wildcard as the whole requirement, so `pkg = "*"`
    /// arrives as a version string that names no release. Alignment took it for
    /// one, both as an occurrence to raise and as a candidate to raise others to.
    #[test]
    fn test_scan_packages_marks_a_poetry_wildcard_not_bumpable() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        let mut toml = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            toml,
            r#"[tool.poetry.dependencies]
python = "^3.11"
pyyaml = "*"
click = "^8.1.0"
"#
        )
        .unwrap();

        let files = vec![(toml.path().to_path_buf(), FileType::PyProject)];
        let packages = scan_packages(&files, &[], ParseWarnings::Suppress).unwrap();

        let wildcard = &packages
            .get(&("pyyaml".to_string(), Lang::Python))
            .expect("pyyaml not found by scan_packages")[0];
        assert_eq!(wildcard.version, "*");
        assert!(
            !wildcard.is_bumpable,
            "'*' names no release alignment can raise"
        );

        let caret = &packages
            .get(&("click".to_string(), Lang::Python))
            .expect("click not found by scan_packages")[0];
        assert_eq!(caret.version, "8.1.0");
        assert!(caret.is_bumpable, "a caret requirement still names a floor");
    }

    /// Regression: compare_semver must not fall back to lexical string compare
    /// for 4-segment versions. "0.9.0.10" > "0.9.0.2" numerically, but
    /// lexically "0.9.0.10" < "0.9.0.2".
    #[test]
    fn test_compare_semver_four_segment_avoids_lexical_trap() {
        use std::cmp::Ordering;
        assert_eq!(
            compare_semver("0.9.0.10", "0.9.0.2"),
            Ordering::Greater,
            "lexical fallback would incorrectly return Less"
        );
        assert_eq!(compare_semver("0.9.0.2", "0.9.0.10"), Ordering::Less);
    }

    /// Downgrade guard for pre-commit hooks with 4-segment tags.
    #[test]
    fn test_compare_versions_precommit_four_segment_downgrade() {
        use std::cmp::Ordering;
        // If the registry returns a lower version, PreCommitUpdater must treat it
        // as a downgrade and refuse to write the change.
        assert_eq!(
            compare_versions("v0.0.2", "v0.8.0.4", Lang::PreCommit),
            Ordering::Less,
        );
        assert_eq!(
            compare_versions("v0.11.0.1", "v0.8.0.4", Lang::PreCommit),
            Ordering::Greater,
        );
    }

    /// compare_semver must preserve strict semver ordering for prereleases in the
    /// 3-segment case - this is what Node, Rust, Ruby, .NET depend on.
    #[test]
    fn test_compare_semver_preserves_prerelease_ordering() {
        use std::cmp::Ordering;
        // Strict semver: 1.0.0-alpha < 1.0.0-alpha.1 < 1.0.0-beta < 1.0.0
        assert_eq!(
            compare_semver("1.0.0-alpha", "1.0.0-alpha.1"),
            Ordering::Less
        );
        assert_eq!(
            compare_semver("1.0.0-alpha.1", "1.0.0-beta"),
            Ordering::Less
        );
        assert_eq!(compare_semver("1.0.0-beta", "1.0.0"), Ordering::Less);
    }

    fn occ_for_test(version: &str) -> PackageOccurrence {
        PackageOccurrence {
            file_path: PathBuf::from("Makefile"),
            file_type: FileType::Requirements,
            version: version.to_string(),
            line_number: Some(1),
            has_upper_bound: false,
            original_name: "foo".to_string(),
            is_bumpable: true,
            ..Default::default()
        }
    }

    fn tool_occurrence(file_type: FileType, version: &str) -> PackageOccurrence {
        PackageOccurrence {
            file_path: PathBuf::from(match file_type {
                FileType::ToolVersions => ".tool-versions",
                _ => ".mise.toml",
            }),
            file_type,
            version: version.to_string(),
            line_number: Some(1),
            has_upper_bound: false,
            original_name: "go".to_string(),
            is_bumpable: true,
            ..Default::default()
        }
    }

    /// A `v` is part of how a tool version is written, not of the release it
    /// names, so `1.22.3` and `v1.22.3` already agree in either order.
    #[test]
    fn a_tool_version_with_and_without_a_v_prefix_is_aligned() {
        for (first, second) in [
            (FileType::ToolVersions, FileType::MiseToml),
            (FileType::MiseToml, FileType::ToolVersions),
        ] {
            let mut packages = HashMap::new();
            packages.insert(
                ("go".to_string(), Lang::Mise),
                vec![
                    tool_occurrence(first, "1.22.3"),
                    tool_occurrence(second, "v1.22.3"),
                ],
            );

            let result = find_alignments(packages, false);

            assert_eq!(
                result.misaligned_count, 0,
                "{first:?}/{second:?}: {result:?}"
            );
        }
    }

    #[test]
    fn a_v_prefixed_tool_version_is_raised_with_its_prefix() {
        let mut packages = HashMap::new();
        packages.insert(
            ("node".to_string(), Lang::Mise),
            vec![
                tool_occurrence(FileType::MiseToml, "v22.5"),
                tool_occurrence(FileType::MiseToml, "v22.6.0"),
            ],
        );

        let result = find_alignments(packages, false);

        assert_eq!(result.misaligned_count, 1, "{result:?}");
        let alignment = &result.packages[0];
        let misaligned = alignment.misaligned_occurrences();
        assert_eq!(misaligned[0].version, "v22.5");
        assert_eq!(
            crate::version::written_version(
                misaligned[0].file_type,
                &misaligned[0].version,
                &alignment.highest_version,
                false,
            ),
            "v22.6"
        );
    }

    #[test]
    fn find_alignments_skips_annotated_groups() {
        let mut packages: HashMap<(String, Lang), Vec<PackageOccurrence>> = HashMap::new();
        packages.insert(
            ("foo".to_string(), Lang::Annotated),
            vec![occ_for_test("1.0.0"), occ_for_test("2.0.0")],
        );

        let result = find_alignments(packages, false);

        assert!(
            result.packages.is_empty(),
            "annotated groups must never produce an alignment: {:?}",
            result.packages
        );
        assert_eq!(result.misaligned_count, 0);
    }

    #[test]
    fn find_alignments_reports_non_annotated_groups() {
        let mut packages: HashMap<(String, Lang), Vec<PackageOccurrence>> = HashMap::new();
        packages.insert(
            ("foo".to_string(), Lang::Python),
            vec![occ_for_test("1.0.0"), occ_for_test("2.0.0")],
        );

        let result = find_alignments(packages, false);

        assert_eq!(result.packages.len(), 1);
        assert_eq!(result.packages[0].highest_version, "2.0.0");
        assert_eq!(result.misaligned_count, 1);
    }

    /// Two annotated files pinning the same package name at different versions
    /// form one `Lang::Annotated` group in the occurrence map, and that group
    /// must never reach the alignment report. The map assertion is a
    /// precondition, not decoration: a scan that produced no occurrences at all
    /// also produces no alignment, and would pass the second half alone.
    #[test]
    fn a_real_scan_of_two_annotated_files_produces_one_group_and_no_alignment() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        let mut a = NamedTempFile::with_suffix(".mk").unwrap();
        writeln!(a, "TOOL ?= 1.2.0  # upd: pypi widget").unwrap();
        let mut b = NamedTempFile::with_suffix(".mk").unwrap();
        writeln!(b, "TOOL ?= 3.4.0  # upd: pypi widget").unwrap();

        let files = vec![
            (a.path().to_path_buf(), FileType::Annotated),
            (b.path().to_path_buf(), FileType::Annotated),
        ];
        let packages = scan_packages(&files, &[], ParseWarnings::Suppress).unwrap();

        let key = ("widget".to_string(), Lang::Annotated);
        assert_eq!(
            packages.get(&key).map(Vec::len),
            Some(2),
            "expected one two-occurrence Annotated group, got keys {:?}",
            packages.keys().collect::<Vec<_>>()
        );

        let result = find_alignments(packages, false);

        assert!(
            result.packages.is_empty(),
            "annotated groups must never reach the alignment report: {:?}",
            result.packages
        );
        assert_eq!(result.misaligned_count, 0);
    }

    #[test]
    fn image_variants_are_aligned_apart_from_each_other() {
        let image = |version: &str| PackageOccurrence {
            file_type: FileType::Dockerfile,
            version: version.to_string(),
            original_name: "nginx".to_string(),
            ..Default::default()
        };
        let packages = HashMap::from([(
            ("nginx".to_string(), Lang::Docker),
            ["1.24-alpine", "1.25.3-alpine", "1.27", "1.26"]
                .map(image)
                .to_vec(),
        )]);
        let result = find_alignments(packages, false);
        let raised: Vec<(&str, &str)> = result
            .packages
            .iter()
            .flat_map(|package| {
                package
                    .misaligned_occurrences()
                    .into_iter()
                    .map(|o| (o.version.as_str(), package.highest_version.as_str()))
            })
            .collect();
        assert_eq!(raised, [("1.24-alpine", "1.25.3-alpine"), ("1.26", "1.27")]);
    }

    #[test]
    fn a_number_glued_to_its_variant_is_compared_as_a_number() {
        for (a, b) in [("9jdk", "10jdk"), ("10jdk", "9jdk")] {
            let occurrences = [a, b].map(|version| PackageOccurrence {
                file_type: FileType::Dockerfile,
                version: version.to_string(),
                original_name: "acme/app".to_string(),
                ..Default::default()
            });
            assert_eq!(
                find_highest_version(&occurrences, Lang::Docker).as_deref(),
                Some("10jdk")
            );
        }
    }
}
