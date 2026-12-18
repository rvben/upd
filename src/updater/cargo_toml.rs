use super::{
    FileType, ParsedDependency, UpdateOptions, UpdateResult, Updater, cargo_admits,
    downgrade_warning, read_file_safe, specifier_floor, unpinnable_error, unreadable_error,
    unrewritable_warning, write_file_atomic,
};
use crate::align::compare_versions;
use crate::registry::{CratesIoRegistry, Registry};
use crate::updater::Lang;
use crate::version::{
    is_prerelease_semver, is_stable_semver, match_cargo_precision, without_build_metadata,
};
use anyhow::{Result, anyhow};
use futures::future::join_all;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use toml_edit::{DocumentMut, Formatted, Item, Table, Value};

pub struct CargoTomlUpdater;

#[derive(Default)]
struct CargoTomlLineIndex {
    lines_by_section: HashMap<String, HashMap<String, usize>>,
}

struct DependencyLookup {
    key: String,
    package: String,
    req: ReqSpec,
    current_version: String,
    registry_name: Option<String>,
    line_num: Option<usize>,
}

/// A Cargo version requirement, with the position of the version its floor
/// sits at.
///
/// A requirement can carry more than one comma-separated clause, and the floor
/// is the lower bound wherever the author wrote it. Rewriting through the
/// recorded position rather than rebuilding from a prefix is what keeps the
/// clauses an update did not touch: `>=1.0, <2.0` becomes `>=1.5.0, <2.0` and
/// not `>=1.5.0`, which would drop a ceiling the author put there on purpose.
#[derive(Clone, Debug)]
struct ReqSpec {
    text: String,
    floor: std::ops::Range<usize>,
    /// Whether the recorded position holds a version this requirement admits,
    /// which is what makes it one an update may carry forward. See
    /// [`specifier_floor`].
    raisable: bool,
}

impl ReqSpec {
    /// Handles `1.0`, `^1.0`, `~1.0`, `>=1.0`, `=1.0`, `>=1.0, <2.0` and
    /// `<2.0, >=1.0`. A requirement with no readable version, such as `*`,
    /// records an empty floor at the first digit so it reads as versionless,
    /// and is never raisable: there is no version in it to move. Neither is
    /// a wildcard such as `1.0.*` or `1.x`: it admits a whole range rather
    /// than naming one release, and writing a release over it turns the
    /// range's ceiling into a caret's.
    fn parse(version_req: &str) -> Self {
        let text = version_req.trim().to_string();
        match specifier_floor(&text, 0) {
            Some(floor) => {
                let wildcard = text[floor.range.clone()]
                    .split('.')
                    .any(|part| matches!(part, "*" | "x" | "X"));
                Self {
                    text,
                    floor: floor.range,
                    raisable: floor.raisable && !wildcard,
                }
            }
            None => {
                let start = text
                    .find(|c: char| c.is_ascii_digit())
                    .unwrap_or(text.len());
                let floor = start..text.len();
                Self {
                    text,
                    floor,
                    raisable: false,
                }
            }
        }
    }

    /// The version this requirement floors the package at.
    fn version(&self) -> &str {
        &self.text[self.floor.clone()]
    }

    /// This requirement with its floor moved to `version`, or `None` when it has
    /// no floor to move.
    ///
    /// Returning the rewrite rather than performing it unconditionally is what
    /// keeps `<2.0` from becoming `<4.18.1` and `*` from becoming `*1.5.0`: the
    /// caller cannot write a requirement this type refuses to build.
    fn with_version(&self, version: &str) -> Option<String> {
        if !self.raisable {
            return None;
        }
        let mut out = self.text.clone();
        out.replace_range(self.floor.clone(), version);
        Some(out)
    }

    /// Whether this requirement bounds the versions above, so a lookup has to
    /// respect it rather than take the registry's newest release. `^3.0.0`
    /// stays below 4, and `>=1.0, <2.0` stays below 2.
    fn bounds_above(&self) -> bool {
        self.text.contains('<') || self.text.starts_with(['^', '~'])
    }
}

impl CargoTomlUpdater {
    pub(crate) async fn update_hook_requirement(
        &self,
        package: &str,
        requirement: &str,
        registry: &dyn Registry,
        options: &UpdateOptions,
    ) -> (UpdateResult, String) {
        let mut table = Table::new();
        table.insert(package, toml_edit::value(requirement));
        let mut result = UpdateResult::default();
        self.update_deps_table(
            &mut table,
            registry,
            &HashMap::new(),
            &mut HashMap::new(),
            &mut result,
            &CargoTomlLineIndex::default(),
            "dependencies",
            options,
        )
        .await;
        let updated = table
            .get(package)
            .and_then(Item::as_str)
            .unwrap()
            .to_string();
        (result, updated)
    }

    pub fn new() -> Self {
        Self
    }

    /// Extract registries defined in Cargo.toml [registries.name] sections
    /// Returns a map of registry name -> index URL
    fn extract_registries(doc: &DocumentMut) -> HashMap<String, String> {
        let mut registries = HashMap::new();

        if let Some(Item::Table(regs)) = doc.get("registries") {
            for (name, item) in regs.iter() {
                // Handle [registries.name] table format
                if let Item::Table(reg_table) = item
                    && let Some(Item::Value(Value::String(index))) = reg_table.get("index")
                {
                    registries.insert(name.to_string(), index.value().clone());
                // Handle inline table format: name = { index = "url" }
                } else if let Item::Value(Value::InlineTable(inline)) = item
                    && let Some(Value::String(index)) = inline.get("index")
                {
                    registries.insert(name.to_string(), index.value().clone());
                }
            }
        }

        registries
    }

    /// Get the registry name from a dependency item (if specified)
    fn get_registry_name(item: &Item) -> Option<String> {
        match item {
            Item::Value(Value::InlineTable(t)) => t
                .get("registry")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            Item::Table(t) => t
                .get("registry")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            _ => None,
        }
    }

    /// Create a registry for a named registry defined in Cargo.toml or config.toml
    fn create_registry_for_name(
        name: &str,
        cargo_toml_registries: &HashMap<String, String>,
    ) -> Option<Arc<dyn Registry + Send + Sync>> {
        // First check Cargo.toml [registries] section
        if let Some(index_url) = cargo_toml_registries.get(name) {
            let api_url = Self::sparse_index_to_api_url(index_url);
            let credentials = CratesIoRegistry::detect_credentials(name);
            return Some(Arc::new(
                CratesIoRegistry::with_registry_url_and_credentials(api_url, credentials),
            ));
        }

        // Fall back to ~/.cargo/config.toml
        CratesIoRegistry::for_named_registry(name)
            .map(|r| Arc::new(r) as Arc<dyn Registry + Send + Sync>)
    }

    /// Convert a sparse registry index URL to an API URL
    fn sparse_index_to_api_url(index_url: &str) -> String {
        let url = index_url
            .strip_prefix("sparse+")
            .unwrap_or(index_url)
            .trim_end_matches('/');

        // Remove /index suffix if present
        let base = url.strip_suffix("/index").unwrap_or(url);

        format!("{}/api/v1/crates", base)
    }

    /// Extract version string from a dependency item
    /// Handles: "1.0" (string), { version = "1.0", ... } (inline table), [dependencies.foo] table
    fn get_version(item: &Item) -> Option<String> {
        match item {
            Item::Value(Value::String(s)) => Some(s.value().clone()),
            Item::Value(Value::InlineTable(t)) => t
                .get("version")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            Item::Table(t) => t
                .get("version")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            _ => None,
        }
    }

    /// Extract the real package name from a dependency item, for renamed deps
    /// (e.g. `old_serde = { package = "serde", version = "1.0" }`). Returns
    /// `None` when the item carries no `package` key, so callers fall back
    /// to the TOML key as the name.
    fn get_package_name(item: &Item) -> Option<String> {
        match item {
            Item::Value(Value::InlineTable(t)) => t
                .get("package")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            Item::Table(t) => t
                .get("package")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            _ => None,
        }
    }

    /// Resolve a registry dependency's local keys and one-based source lines.
    /// Parse the complete document so multiline values retain their meaning.
    pub fn dependency_keys(content: &str, package: &str) -> Vec<(String, usize)> {
        fn find(
            table: &Table,
            section: &str,
            index: &CargoTomlLineIndex,
            package: &str,
            found: &mut Vec<(String, usize)>,
        ) {
            if CargoTomlUpdater::is_dependency_section_path(section) {
                for (key, item) in table.iter() {
                    let name =
                        CargoTomlUpdater::get_package_name(item).unwrap_or_else(|| key.to_string());
                    if name == package
                        && CargoTomlUpdater::get_version(item).is_some()
                        && let Some(line) = index.line_for(section, key)
                    {
                        found.push((key.to_string(), line));
                    }
                }
                return;
            }
            for (key, item) in table.iter() {
                if let Some(table) = item.as_table() {
                    let path = if section.is_empty() {
                        key.to_string()
                    } else {
                        format!("{section}.{key}")
                    };
                    find(table, &path, index, package, found);
                }
            }
        }
        let Ok(doc) = content.parse::<DocumentMut>() else {
            return Vec::new();
        };
        let mut found = Vec::new();
        find(
            doc.as_table(),
            "",
            &CargoTomlLineIndex::from_content(content),
            package,
            &mut found,
        );
        found
    }

    /// Set version on a dependency item, preserving structure
    fn set_version(item: &mut Item, new_version: &str) {
        match item {
            Item::Value(Value::String(s)) => {
                let decor = s.decor().clone();
                let mut new_formatted = Formatted::new(new_version.to_string());
                *new_formatted.decor_mut() = decor;
                *s = new_formatted;
            }
            Item::Value(Value::InlineTable(t)) => {
                if let Some(Value::String(s)) = t.get_mut("version") {
                    let decor = s.decor().clone();
                    let mut new_formatted = Formatted::new(new_version.to_string());
                    *new_formatted.decor_mut() = decor;
                    *s = new_formatted;
                }
            }
            Item::Table(t) => {
                if let Some(Item::Value(Value::String(s))) = t.get_mut("version") {
                    let decor = s.decor().clone();
                    let mut new_formatted = Formatted::new(new_version.to_string());
                    *new_formatted.decor_mut() = decor;
                    *s = new_formatted;
                }
            }
            _ => {}
        }
    }

    fn normalize_section_path(section: &str) -> String {
        section
            .split('.')
            .map(|segment| segment.trim_matches('"').trim_matches('\''))
            .collect::<Vec<_>>()
            .join(".")
    }

    fn is_dependency_section_path(section: &str) -> bool {
        matches!(
            section,
            "dependencies" | "dev-dependencies" | "build-dependencies" | "workspace.dependencies"
        ) || (section.starts_with("target.")
            && (section.ends_with(".dependencies")
                || section.ends_with(".dev-dependencies")
                || section.ends_with(".build-dependencies")))
    }

    fn dependency_assignment_key(line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            return None;
        }

        let key = trimmed.split('=').next()?.trim();
        if key.is_empty() {
            return None;
        }

        Some(key.trim_matches('"').trim_matches('\'').to_string())
    }

    /// Update dependencies in a table (e.g., [dependencies], [dev-dependencies])
    #[allow(clippy::too_many_arguments)]
    async fn update_deps_table(
        &self,
        table: &mut Table,
        default_registry: &dyn Registry,
        cargo_toml_registries: &HashMap<String, String>,
        registry_cache: &mut HashMap<String, Arc<dyn Registry + Send + Sync>>,
        result: &mut UpdateResult,
        line_index: &CargoTomlLineIndex,
        section_path: &str,
        options: &UpdateOptions,
    ) {
        // First pass: collect dependencies and separate by config status
        let mut ignored_deps: Vec<(String, String, Option<usize>)> = Vec::new();
        let mut pinned_deps: Vec<(DependencyLookup, String)> = Vec::new();
        let mut deps_to_check: Vec<DependencyLookup> = Vec::new();

        for (key, item) in table.iter() {
            // Skip path/git dependencies (they have no version to update from registry)
            if let Item::Value(Value::InlineTable(t)) = item
                && (t.contains_key("path") || t.contains_key("git"))
            {
                continue;
            }
            if let Item::Table(t) = item
                && (t.contains_key("path") || t.contains_key("git"))
            {
                continue;
            }

            let Some(version_req) = Self::get_version(item) else {
                continue;
            };

            let registry_name = Self::get_registry_name(item);
            let req = ReqSpec::parse(&version_req);
            let current_version = req.version().to_string();
            let package = Self::get_package_name(item).unwrap_or_else(|| key.to_string());
            let line_num = line_index.line_for(section_path, key);

            if options.is_package_filtered_out(&package) && options.is_package_filtered_out(key) {
                continue;
            }

            // Check if package should be ignored
            if options.should_ignore(&package) || options.should_ignore(key) {
                ignored_deps.push((package, current_version, line_num));
                continue;
            }

            // Check if package has a pinned version
            if let Some(pinned_version) = options
                .get_pinned_version(key)
                .or_else(|| options.get_pinned_version(&package))
            {
                pinned_deps.push((
                    DependencyLookup {
                        key: key.to_string(),
                        package,
                        req,
                        current_version,
                        registry_name,
                        line_num,
                    },
                    pinned_version.to_string(),
                ));
                continue;
            }

            deps_to_check.push(DependencyLookup {
                key: key.to_string(),
                package,
                req,
                current_version,
                registry_name,
                line_num,
            });
        }

        // Record ignored packages
        for (package, version, line_num) in ignored_deps {
            result.ignored.push((package, version, line_num));
        }

        // Process pinned packages (no registry fetch needed)
        for (
            DependencyLookup {
                key,
                package,
                req,
                current_version,
                line_num,
                ..
            },
            pinned_version,
        ) in pinned_deps
        {
            let current_release = without_build_metadata(&current_version);
            let pinned_release = without_build_metadata(&pinned_version);
            let matched_version = if options.full_precision {
                pinned_release.to_string()
            } else {
                match_cargo_precision(current_release, pinned_release)
            };

            if matched_version == current_release {
                result.unchanged += 1;
            } else if result.hold_strict_pin(
                options,
                &package,
                &current_version,
                &matched_version,
                line_num,
            ) {
            } else if let Some(new_version_req) = req.with_version(&matched_version) {
                if let Some(item) = table.get_mut(&key) {
                    Self::set_version(item, &new_version_req);
                }
                result
                    .pinned
                    .push((package.clone(), current_version, matched_version, line_num));
            } else {
                // The pin was configured and cannot be written, so the manifest
                // does not say what the config says it should. That is a failed
                // instruction, not a note.
                result
                    .errors
                    .push(unpinnable_error(&package, &pinned_version, &req.text));
            }
        }

        // Ensure custom registries are created and cached
        for dep in &deps_to_check {
            if let Some(name) = &dep.registry_name
                && !registry_cache.contains_key(name)
                && let Some(reg) = Self::create_registry_for_name(name, cargo_toml_registries)
            {
                registry_cache.insert(name.clone(), reg);
            }
        }

        // Fetch all versions in parallel for non-ignored, non-pinned packages
        let version_futures: Vec<_> = deps_to_check
            .iter()
            .map(
                |DependencyLookup {
                     package,
                     req,
                     current_version,
                     registry_name,
                     ..
                 }| {
                    let effective_registry: &dyn Registry = if let Some(name) = registry_name {
                        registry_cache
                            .get(name)
                            .map(|r| r.as_ref())
                            .unwrap_or(default_registry)
                    } else {
                        default_registry
                    };

                    async move {
                        if !req.raisable {
                            // Nothing here can be rewritten, so the only question
                            // left is whether the newest release is one this
                            // requirement already admits. Asking for the newest
                            // release *matching* it would answer that with itself.
                            effective_registry.get_latest_version(package).await
                        } else if !is_stable_semver(current_version) {
                            effective_registry
                                .get_latest_version_including_prereleases(package)
                                .await
                        } else if req.bounds_above() {
                            // Honor an explicit ceiling: select the highest version
                            // satisfying the original requirement, never crossing
                            // the range the author asked for.
                            effective_registry
                                .get_latest_version_matching(package, &req.text)
                                .await
                        } else {
                            effective_registry.get_latest_version(package).await
                        }
                    }
                },
            )
            .collect();

        let version_results = join_all(version_futures).await;

        // Process results
        for (
            DependencyLookup {
                key,
                package,
                req,
                current_version,
                registry_name,
                line_num,
            },
            version_result,
        ) in deps_to_check.into_iter().zip(version_results)
        {
            let effective_registry: &dyn Registry = if let Some(ref name) = registry_name {
                registry_cache
                    .get(name)
                    .map(|r| r.as_ref())
                    .unwrap_or(default_registry)
            } else {
                default_registry
            };

            match version_result {
                Ok(latest_version) if !req.raisable => {
                    // A requirement with no floor to raise is still a
                    // requirement upd can read: saying whether it is current is
                    // the difference between one doing its job and one that has
                    // quietly frozen a dependency.
                    match cargo_admits(&req.text, &latest_version) {
                        Some(true) => result.unchanged += 1,
                        Some(false) => result.warnings.push(unrewritable_warning(
                            &package,
                            &latest_version,
                            &req.text,
                        )),
                        None => result.errors.push(unreadable_error(&package, &req.text)),
                    }
                }
                Ok(latest_version) => {
                    // When the current version is a pre-release, we fetched the latest
                    // pre-release. If the registry returned a stable version instead
                    // (no newer pre-release exists), refuse silent promotion to stable.
                    let current_is_prerelease = is_prerelease_semver(&current_version);
                    if current_is_prerelease && !is_prerelease_semver(&latest_version) {
                        result.unchanged += 1;
                        continue;
                    }

                    // A version differing from the requirement only in build
                    // metadata is the required release: current, with nothing
                    // newer for cooldown to hold back. Cooldown's own ordering
                    // ranks it above the requirement, so it is settled here.
                    let current_release = without_build_metadata(&current_version);
                    if without_build_metadata(&latest_version) == current_release {
                        result.unchanged += 1;
                        continue;
                    }

                    let (outcome, note) = crate::updater::apply_cooldown(
                        effective_registry,
                        &package,
                        &current_version,
                        &latest_version,
                        None,
                        current_is_prerelease,
                        options,
                    )
                    .await;
                    if let Some(msg) = note {
                        options.note_cooldown_unavailable(&msg);
                    }
                    let (latest_version, held_back_record) = match outcome {
                        crate::updater::CooldownOutcome::Unchanged(v) => (v, None),
                        // Held back to the required release published with other
                        // build metadata: no newer release is old enough yet.
                        crate::updater::CooldownOutcome::HeldBack {
                            chosen,
                            skipped_version,
                            skipped_published_at,
                        } if without_build_metadata(&chosen) == current_release => {
                            result.skipped_by_cooldown.push((
                                package,
                                current_version,
                                skipped_version,
                                skipped_published_at,
                            ));
                            continue;
                        }
                        crate::updater::CooldownOutcome::HeldBack {
                            chosen,
                            skipped_version,
                            skipped_published_at,
                        } => (chosen, Some((skipped_version, skipped_published_at))),
                        crate::updater::CooldownOutcome::LookupFailed { error } => {
                            result.errors.push(error);
                            continue;
                        }
                        crate::updater::CooldownOutcome::Skipped {
                            skipped_version,
                            skipped_published_at,
                        } => {
                            result.skipped_by_cooldown.push((
                                package,
                                current_version,
                                skipped_version,
                                skipped_published_at,
                            ));
                            continue;
                        }
                    };

                    let latest_release = without_build_metadata(&latest_version);
                    // Match the precision of the original version (unless full precision requested)
                    let matched_version = if options.full_precision {
                        latest_release.to_string()
                    } else {
                        match_cargo_precision(current_release, latest_release)
                    };
                    if matched_version != current_release {
                        // Refuse to write a downgrade.
                        if compare_versions(&matched_version, current_release, Lang::Rust)
                            != std::cmp::Ordering::Greater
                        {
                            result.warnings.push(downgrade_warning(
                                &package,
                                &matched_version,
                                &current_version,
                            ));
                            result.unchanged += 1;
                        } else if !options.allows_bump(current_release, &matched_version) {
                            // Bump level exceeds the --only-bump/--max-bump ceiling:
                            // leave the dependency untouched, and record that a
                            // newer release is waiting on a human.
                            result.record_capped(
                                &package,
                                &current_version,
                                &matched_version,
                                line_num,
                            );
                        } else if let Some(new_version_req) = req.with_version(&matched_version) {
                            if let Some(item) = table.get_mut(&key) {
                                Self::set_version(item, &new_version_req);
                            }
                            result.updated.push((
                                package.clone(),
                                current_version.clone(),
                                matched_version.clone(),
                                line_num,
                            ));
                            if let Some((skipped_version, skipped_published_at)) = held_back_record
                            {
                                result.held_back.push((
                                    package,
                                    current_version,
                                    matched_version,
                                    skipped_version,
                                    skipped_published_at,
                                ));
                            }
                        } else {
                            // `raisable` routed this requirement here and the
                            // rewrite refused it, so the two disagree about it
                            // and neither reading can be trusted.
                            result.errors.push(format!(
                                "{package}: '{}' was read as a requirement with a floor to raise, but it has none",
                                req.text
                            ));
                        }
                    } else {
                        result.unchanged += 1;
                    }
                }
                Err(e) => {
                    result.errors.push(format!("{}: {}", package, e));
                }
            }
        }
    }

    /// Update dependencies in an inline table within another table
    /// Used for [workspace.dependencies]
    #[allow(clippy::too_many_arguments)]
    async fn update_workspace_deps(
        &self,
        deps_item: &mut Item,
        default_registry: &dyn Registry,
        cargo_toml_registries: &HashMap<String, String>,
        registry_cache: &mut HashMap<String, Arc<dyn Registry + Send + Sync>>,
        result: &mut UpdateResult,
        line_index: &CargoTomlLineIndex,
        section_path: &str,
        options: &UpdateOptions,
    ) {
        let table = match deps_item {
            Item::Table(t) => t,
            _ => return,
        };

        self.update_deps_table(
            table,
            default_registry,
            cargo_toml_registries,
            registry_cache,
            result,
            line_index,
            section_path,
            options,
        )
        .await;
    }
}

impl CargoTomlLineIndex {
    fn from_content(content: &str) -> Self {
        let section_re =
            regex::Regex::new(r#"^\s*\[([^\]]+)\]\s*$"#).expect("Invalid Cargo.toml section regex");
        let mut lines_by_section: HashMap<String, HashMap<String, usize>> = HashMap::new();
        let mut current_section: Option<String> = None;

        for (line_idx, line) in content.lines().enumerate() {
            if let Some(caps) = section_re.captures(line) {
                let normalized =
                    CargoTomlUpdater::normalize_section_path(caps.get(1).unwrap().as_str());
                current_section = None;

                if let Some((parent, package)) = normalized.rsplit_once('.')
                    && CargoTomlUpdater::is_dependency_section_path(parent)
                {
                    lines_by_section
                        .entry(parent.to_string())
                        .or_default()
                        .entry(package.to_string())
                        .or_insert(line_idx + 1);
                    continue;
                }

                if CargoTomlUpdater::is_dependency_section_path(&normalized) {
                    current_section = Some(normalized);
                }

                continue;
            }

            if let Some(section) = current_section.as_ref()
                && let Some(package) = CargoTomlUpdater::dependency_assignment_key(line)
            {
                lines_by_section
                    .entry(section.clone())
                    .or_default()
                    .entry(package)
                    .or_insert(line_idx + 1);
            }
        }

        Self { lines_by_section }
    }

    fn line_for(&self, section_path: &str, package: &str) -> Option<usize> {
        self.lines_by_section
            .get(section_path)
            .and_then(|section_lines| section_lines.get(package).copied())
    }
}

impl Default for CargoTomlUpdater {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl Updater for CargoTomlUpdater {
    async fn update(
        &self,
        path: &Path,
        registry: &dyn Registry,
        options: UpdateOptions,
    ) -> Result<UpdateResult> {
        let content = read_file_safe(path)?;
        let mut doc: DocumentMut = content.parse().map_err(|e: toml_edit::TomlError| {
            anyhow!(
                "Failed to parse {}:\n  {}",
                crate::path_display::display_path(path),
                e.to_string().replace('\n', "\n  ")
            )
        })?;

        let mut result = UpdateResult::default();
        let line_index = CargoTomlLineIndex::from_content(&content);

        // Extract registries defined in Cargo.toml
        let cargo_toml_registries = Self::extract_registries(&doc);
        // Cache for registry instances (reused across dependency tables)
        let mut registry_cache: HashMap<String, Arc<dyn Registry + Send + Sync>> = HashMap::new();

        // Update [dependencies]
        if let Some(Item::Table(deps)) = doc.get_mut("dependencies") {
            self.update_deps_table(
                deps,
                registry,
                &cargo_toml_registries,
                &mut registry_cache,
                &mut result,
                &line_index,
                "dependencies",
                &options,
            )
            .await;
        }

        // Update [dev-dependencies]
        if let Some(Item::Table(deps)) = doc.get_mut("dev-dependencies") {
            self.update_deps_table(
                deps,
                registry,
                &cargo_toml_registries,
                &mut registry_cache,
                &mut result,
                &line_index,
                "dev-dependencies",
                &options,
            )
            .await;
        }

        // Update [build-dependencies]
        if let Some(Item::Table(deps)) = doc.get_mut("build-dependencies") {
            self.update_deps_table(
                deps,
                registry,
                &cargo_toml_registries,
                &mut registry_cache,
                &mut result,
                &line_index,
                "build-dependencies",
                &options,
            )
            .await;
        }

        // Update [workspace.dependencies]
        if let Some(Item::Table(workspace)) = doc.get_mut("workspace")
            && let Some(deps) = workspace.get_mut("dependencies")
        {
            self.update_workspace_deps(
                deps,
                registry,
                &cargo_toml_registries,
                &mut registry_cache,
                &mut result,
                &line_index,
                "workspace.dependencies",
                &options,
            )
            .await;
        }

        // Update [target.'cfg(...)'.dependencies] sections
        if let Some(Item::Table(target)) = doc.get_mut("target") {
            let target_keys: Vec<String> = target.iter().map(|(k, _)| k.to_string()).collect();

            for target_key in target_keys {
                if let Some(Item::Table(target_table)) = target.get_mut(&target_key) {
                    // Update dependencies for this target
                    if let Some(Item::Table(deps)) = target_table.get_mut("dependencies") {
                        let section_path = format!("target.{}.dependencies", target_key);
                        self.update_deps_table(
                            deps,
                            registry,
                            &cargo_toml_registries,
                            &mut registry_cache,
                            &mut result,
                            &line_index,
                            &section_path,
                            &options,
                        )
                        .await;
                    }
                    if let Some(Item::Table(deps)) = target_table.get_mut("dev-dependencies") {
                        let section_path = format!("target.{}.dev-dependencies", target_key);
                        self.update_deps_table(
                            deps,
                            registry,
                            &cargo_toml_registries,
                            &mut registry_cache,
                            &mut result,
                            &line_index,
                            &section_path,
                            &options,
                        )
                        .await;
                    }
                    if let Some(Item::Table(deps)) = target_table.get_mut("build-dependencies") {
                        let section_path = format!("target.{}.build-dependencies", target_key);
                        self.update_deps_table(
                            deps,
                            registry,
                            &cargo_toml_registries,
                            &mut registry_cache,
                            &mut result,
                            &line_index,
                            &section_path,
                            &options,
                        )
                        .await;
                    }
                }
            }
        }

        if (!result.updated.is_empty() || !result.pinned.is_empty()) && !options.dry_run {
            write_file_atomic(path, &doc.to_string())?;
        }

        Ok(result)
    }

    fn handles(&self, file_type: FileType) -> bool {
        file_type == FileType::CargoToml
    }

    fn parse_dependencies(&self, path: &Path) -> Result<Vec<ParsedDependency>> {
        let content = read_file_safe(path)?;
        let doc: DocumentMut = content.parse().map_err(|e: toml_edit::TomlError| {
            anyhow!(
                "Failed to parse {}:\n  {}",
                crate::path_display::display_path(path),
                e.to_string().replace('\n', "\n  ")
            )
        })?;

        let mut deps = Vec::new();

        // Helper to parse dependencies from a table
        let line_index = CargoTomlLineIndex::from_content(&content);

        let parse_table =
            |table: &toml_edit::Table, section_path: &str, deps: &mut Vec<ParsedDependency>| {
                for (key, item) in table.iter() {
                    // Skip path/git dependencies
                    if let Item::Value(Value::InlineTable(t)) = item
                        && (t.contains_key("path") || t.contains_key("git"))
                    {
                        continue;
                    }
                    if let Item::Table(t) = item
                        && (t.contains_key("path") || t.contains_key("git"))
                    {
                        continue;
                    }

                    if let Some(version_req) = Self::get_version(item) {
                        let version = ReqSpec::parse(&version_req).version().to_string();
                        let line_num = line_index.line_for(section_path, key);
                        let name = Self::get_package_name(item).unwrap_or_else(|| key.to_string());
                        // Cargo.toml has no Python-style upper-bound syntax.
                        deps.push(ParsedDependency::new(name, version, line_num));
                    }
                }
            };

        // Parse [dependencies]
        if let Some(Item::Table(table)) = doc.get("dependencies") {
            parse_table(table, "dependencies", &mut deps);
        }

        // Parse [dev-dependencies]
        if let Some(Item::Table(table)) = doc.get("dev-dependencies") {
            parse_table(table, "dev-dependencies", &mut deps);
        }

        // Parse [build-dependencies]
        if let Some(Item::Table(table)) = doc.get("build-dependencies") {
            parse_table(table, "build-dependencies", &mut deps);
        }

        // Parse [workspace.dependencies]
        if let Some(Item::Table(workspace)) = doc.get("workspace")
            && let Some(Item::Table(table)) = workspace.get("dependencies")
        {
            parse_table(table, "workspace.dependencies", &mut deps);
        }

        // Parse [target.'cfg(...)'.dependencies] sections
        if let Some(Item::Table(target)) = doc.get("target") {
            for (target_key, target_item) in target.iter() {
                if let Item::Table(target_table) = target_item {
                    if let Some(Item::Table(table)) = target_table.get("dependencies") {
                        let section_path = format!("target.{}.dependencies", target_key);
                        parse_table(table, &section_path, &mut deps);
                    }
                    if let Some(Item::Table(table)) = target_table.get("dev-dependencies") {
                        let section_path = format!("target.{}.dev-dependencies", target_key);
                        parse_table(table, &section_path, &mut deps);
                    }
                    if let Some(Item::Table(table)) = target_table.get("build-dependencies") {
                        let section_path = format!("target.{}.build-dependencies", target_key);
                        parse_table(table, &section_path, &mut deps);
                    }
                }
            }
        }

        Ok(deps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::MockRegistry;
    use std::fs;
    use std::io::Write;
    use tempfile::NamedTempFile;
    use toml_edit::InlineTable;

    #[test]
    fn a_requirement_reports_the_version_it_floors_at() {
        for (req, floor) in [
            ("1.0.0", "1.0.0"),
            ("^1.0.0", "1.0.0"),
            ("~1.0.0", "1.0.0"),
            (">=1.0.0", "1.0.0"),
            ("=1.0.0", "1.0.0"),
            (">=1.0, <2.0", "1.0"),
            ("<2.0, >=1.0", "1.0"),
        ] {
            assert_eq!(ReqSpec::parse(req).version(), floor, "{req}");
        }
    }

    /// A rewrite moves the floor and leaves every other clause standing. The
    /// ceiling in a two-clause requirement is the author's, not the updater's,
    /// and rebuilding the requirement from its leading operator would drop it.
    #[test]
    fn a_rewritten_requirement_keeps_the_clauses_it_did_not_move() {
        for (req, rewritten) in [
            ("1.0.0", "1.5.0"),
            ("^1.0.0", "^1.5.0"),
            (">=1.0, <2.0", ">=1.5.0, <2.0"),
            ("<2.0, >=1.0", "<2.0, >=1.5.0"),
            (">=1.0,!=1.2,<2.0", ">=1.5.0,!=1.2,<2.0"),
        ] {
            assert_eq!(
                ReqSpec::parse(req).with_version("1.5.0").as_deref(),
                Some(rewritten),
                "{req}"
            );
        }
    }

    /// A requirement with no floor to raise refuses the rewrite instead of
    /// splicing the new version into whatever it does hold. `*` has no version
    /// at all and used to answer `*1.5.0`, which cargo cannot parse; `<2.0` and
    /// `>1.0` hold versions that are not floors, and moving either writes a
    /// requirement that no longer means what its author wrote.
    #[test]
    fn a_requirement_with_no_floor_refuses_the_rewrite() {
        let star = ReqSpec::parse("*");
        assert_eq!(star.version(), "");
        assert_eq!(star.with_version("1.5.0"), None);

        for req in [
            "<2.0",
            "<=2.0",
            ">1.0",
            ">1.0, <2.0",
            "<2.0, >1.0",
            "1.0.*",
            "1.*",
            "1.x",
            "1.2.X",
            "=1.0.*",
        ] {
            assert_eq!(ReqSpec::parse(req).with_version("1.5.0"), None, "{req}");
        }

        // The inclusive forms are untouched: naming a version the requirement
        // admits is exactly what makes it movable.
        for req in ["1.0", "^1.0", "~1.0", ">=1.0", "=1.0", ">=1.0, <2.0"] {
            assert!(ReqSpec::parse(req).with_version("1.5.0").is_some(), "{req}");
        }
    }

    #[test]
    fn a_requirement_knows_whether_it_bounds_above() {
        for (req, bounds) in [
            ("1.0.0", false),
            (">=1.0.0", false),
            ("^1.0.0", true),
            ("~1.0.0", true),
            (">=1.0, <2.0", true),
            ("<2.0, >=1.0", true),
        ] {
            assert_eq!(ReqSpec::parse(req).bounds_above(), bounds, "{req}");
        }
    }

    #[test]
    fn test_get_version_string() {
        let item = Item::Value(Value::String(Formatted::new("1.0.0".to_string())));
        assert_eq!(
            CargoTomlUpdater::get_version(&item),
            Some("1.0.0".to_string())
        );
    }

    #[test]
    fn test_get_version_inline_table() {
        let mut table = InlineTable::new();
        table.insert(
            "version",
            Value::String(Formatted::new("1.0.0".to_string())),
        );
        table.insert("features", Value::Array(toml_edit::Array::new()));

        let item = Item::Value(Value::InlineTable(table));
        assert_eq!(
            CargoTomlUpdater::get_version(&item),
            Some("1.0.0".to_string())
        );
    }

    #[test]
    fn parse_dependencies_uses_package_name_for_renamed_deps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Cargo.toml");
        std::fs::write(
            &path,
            r#"[package]
name = "t"
version = "0.1.0"

[dependencies]
plain = "1.0"
old_serde = { package = "serde", version = "1.0" }
"#,
        )
        .unwrap();
        let updater = CargoTomlUpdater::new();
        let deps = updater.parse_dependencies(&path).unwrap();
        let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"plain"));
        assert!(
            names.contains(&"serde"),
            "renamed dep must be reported under its real package name, got {names:?}"
        );
        assert!(!names.contains(&"old_serde"));
    }

    #[tokio::test]
    async fn renamed_dependencies_use_registry_names_and_keep_local_keys() {
        for declaration in [
            "[dev-dependencies]\ncriterion = { package = \"codspeed-criterion-compat\", version = \"5.0.2\", features = [\"html_reports\"] }\n",
            "[dependencies.criterion]\npackage = \"codspeed-criterion-compat\"\nversion = \"5.0.2\"\n",
            "[workspace.dependencies]\ncriterion = { version = \"5.0.2\", package = \"codspeed-criterion-compat\" }\n",
            "[target.'cfg(unix)'.build-dependencies]\ncriterion = { package = \"codspeed-criterion-compat\", version = \"5.0.2\" }\n",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("Cargo.toml");
            fs::write(&path, declaration).unwrap();
            let registry = MockRegistry::new("crates.io")
                .with_version("criterion", "0.8.2")
                .with_version("codspeed-criterion-compat", "6.0.0");
            let result = CargoTomlUpdater::new()
                .update(&path, &registry, UpdateOptions::new(false, false))
                .await
                .unwrap();
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            assert!(result.warnings.is_empty(), "{:?}", result.warnings);
            assert_eq!(result.updated.len(), 1, "{declaration}");
            assert_eq!(result.updated[0].0, "codspeed-criterion-compat");
            assert_eq!(result.updated[0].2, "6.0.0");
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                declaration.replace("5.0.2", "6.0.0")
            );
        }
    }

    #[tokio::test]
    async fn renamed_dependencies_accept_real_names_and_local_keys_for_policies() {
        for (pinned, selector) in [
            (false, "real-crate"),
            (true, "real-crate"),
            (false, "local"),
            (true, "local"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("Cargo.toml");
            let original =
                "[dependencies]\nlocal = { package = \"real-crate\", version = \"1.0.0\" }\n";
            fs::write(&path, original).unwrap();
            let config = if pinned {
                crate::config::UpdConfig {
                    pin: HashMap::from([(selector.to_string(), "1.2.0".to_string())]),
                    ..Default::default()
                }
            } else {
                crate::config::UpdConfig {
                    ignore: vec![selector.to_string()],
                    ..Default::default()
                }
            };
            let result = CargoTomlUpdater::new()
                .update(
                    &path,
                    &MockRegistry::new("crates.io"),
                    UpdateOptions::new(false, false).with_config(Arc::new(config)),
                )
                .await
                .unwrap();
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            if pinned {
                assert_eq!(result.pinned[0].0, "real-crate");
                assert_eq!(
                    fs::read_to_string(&path).unwrap(),
                    original.replace("1.0.0", "1.2.0")
                );
            } else {
                assert_eq!(result.ignored[0].0, "real-crate");
                assert_eq!(fs::read_to_string(&path).unwrap(), original);
            }
        }
    }

    #[tokio::test]
    async fn renamed_dependencies_apply_cooldown_to_the_registry_package() {
        use chrono::{Duration, TimeZone, Utc};
        let now = Utc.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Cargo.toml");
        let original = "[dev-dependencies]\ncriterion = { package = \"codspeed-criterion-compat\", version = \"5.0.2\" }\n";
        fs::write(&path, original).unwrap();
        let registry = MockRegistry::new("crates.io")
            .with_version("codspeed-criterion-compat", "6.0.0")
            .with_version_meta(
                "codspeed-criterion-compat",
                "5.0.2",
                Some(now - Duration::days(30)),
                false,
                false,
            )
            .with_version_meta(
                "codspeed-criterion-compat",
                "6.0.0",
                Some(now - Duration::days(1)),
                false,
                false,
            );
        let policy = crate::cooldown::CooldownPolicy {
            default: Duration::days(7),
            per_ecosystem: HashMap::new(),
            strict: true,
            force_override: None,
        };
        let result = CargoTomlUpdater::new()
            .update(
                &path,
                &registry,
                UpdateOptions::new(false, false).with_cooldown_policy(policy, now),
            )
            .await
            .unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.skipped_by_cooldown.len(), 1);
        assert_eq!(result.skipped_by_cooldown[0].0, "codspeed-criterion-compat");
        assert_eq!(fs::read_to_string(path).unwrap(), original);
    }

    #[tokio::test]
    async fn test_update_cargo_toml_file() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test-crate"
version = "0.1.0"

[dependencies]
serde = "1.0.0"
tokio = {{ version = "1.28.0", features = ["full"] }}
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("serde", "1.0.195")
            .with_version("tokio", "1.35.0");

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false);

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 2);
        assert_eq!(result.unchanged, 0);

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains("1.0.195"));
        assert!(content.contains("1.35.0"));
    }

    #[tokio::test]
    async fn test_update_cargo_toml_dry_run() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        let original = r#"[package]
name = "test-crate"
version = "0.1.0"

[dependencies]
serde = "1.0.0"
"#;
        write!(file, "{}", original).unwrap();

        let registry = MockRegistry::new("crates.io").with_version("serde", "1.0.195");

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(true, false);

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 1);

        // Verify file was NOT updated (dry run)
        let content = fs::read_to_string(file.path()).unwrap();
        assert_eq!(content, original);
    }

    #[tokio::test]
    async fn test_update_cargo_toml_preserves_prefix() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
caret = "^1.0.0"
tilde = "~1.0.0"
exact = "=1.0.0"
gte = ">=1.0.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("caret", "2.0.0")
            .with_version("tilde", "2.0.0")
            .with_version("exact", "2.0.0")
            .with_version("gte", "2.0.0");

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false);

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 4);

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains("\"^2.0.0\""));
        assert!(content.contains("\"~2.0.0\""));
        assert!(content.contains("\"=2.0.0\""));
        assert!(content.contains("\">=2.0.0\""));
    }

    #[tokio::test]
    async fn test_update_cargo_toml_honors_caret_and_tilde_bounds() {
        // Explicit caret/tilde must not cross the version range they imply:
        // `^3.0.0` stays in 3.x and `~3.0.0` stays in 3.0.x, even when a newer
        // major/minor exists. The registry's range-matching returns the highest
        // in-range version; the updater must consult it rather than the latest.
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
clap = "^3.0.0"
rand = "~3.0.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("clap", "4.6.1")
            .with_constrained("clap", "^3.0.0", "3.2.25")
            .with_version("rand", "3.5.0")
            .with_constrained("rand", "~3.0.0", "3.0.9");

        let updater = CargoTomlUpdater::new();
        let result = updater
            .update(file.path(), &registry, UpdateOptions::new(false, false))
            .await
            .unwrap();
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(
            content.contains("clap = \"^3.2.25\""),
            "caret must stay within 3.x (expected ^3.2.25); got: {content}"
        );
        assert!(
            content.contains("rand = \"~3.0.9\""),
            "tilde must stay within 3.0.x (expected ~3.0.9); got: {content}"
        );
        assert!(
            !content.contains("4.6.1") && !content.contains("3.5.0"),
            "must not cross the caret/tilde bound; got: {content}"
        );
    }

    /// A requirement with no floor is left exactly as written. `<2.0` was
    /// rewritten to `<4.18.1`, deleting the ceiling the author asked for; `*`
    /// became `*1.5.0`, which cargo cannot parse at all.
    #[tokio::test]
    async fn a_requirement_with_no_floor_is_left_exactly_as_written() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
anyhow = "<2.0"
serde = "*"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("anyhow", "1.0.229")
            .with_version("serde", "1.5.0");

        let result = CargoTomlUpdater::new()
            .update(file.path(), &registry, UpdateOptions::new(false, false))
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 0);
        assert_eq!(result.unchanged, 2, "both requirements admit their newest");
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!(result.errors.is_empty(), "{:?}", result.errors);

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains(r#"anyhow = "<2.0""#), "{content}");
        assert!(content.contains(r#"serde = "*""#), "{content}");
    }

    /// A wildcard admits a whole range, so it names no one release to carry
    /// forward. Writing the newest release over it turns `1.0.*` (below 1.1)
    /// into `1.0.230`, a caret requirement that admits every 1.x release, so
    /// it is read and reported instead.
    #[tokio::test]
    async fn a_wildcard_requirement_is_reported_and_never_rewritten() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
serde = "1.0.*"
regex = "1.*"
libc = "0.1.*"
log = "0.4.x"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("serde", "1.0.230")
            .with_version("regex", "1.13.0")
            .with_version("libc", "0.2.191")
            .with_version("log", "0.4.29");

        let result = CargoTomlUpdater::new()
            .update(file.path(), &registry, UpdateOptions::new(false, false))
            .await
            .unwrap();

        assert!(result.updated.is_empty(), "{:?}", result.updated);
        assert_eq!(result.unchanged, 3, "three wildcards admit their newest");
        assert_eq!(
            result.warnings,
            vec![unrewritable_warning("libc", "0.2.191", "0.1.*")]
        );
        assert!(result.errors.is_empty(), "{:?}", result.errors);

        let content = fs::read_to_string(file.path()).unwrap();
        for line in [
            r#"serde = "1.0.*""#,
            r#"regex = "1.*""#,
            r#"libc = "0.1.*""#,
            r#"log = "0.4.x""#,
        ] {
            assert!(content.contains(line), "{content}");
        }
    }

    /// A ceiling has frozen the crate below the newest major, and upd says so
    /// without touching it. The constrained answer is what a lookup *matching*
    /// the requirement would return, and it is inside the ceiling by
    /// construction: asking that question of a requirement upd cannot rewrite
    /// answers it with itself and reports a frozen crate as current.
    #[tokio::test]
    async fn a_ceiling_the_newest_release_is_outside_is_reported() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
anyhow = "<2.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("anyhow", "2.5.0")
            .with_constrained("anyhow", "<2.0", "1.0.229");

        let result = CargoTomlUpdater::new()
            .update(file.path(), &registry, UpdateOptions::new(false, false))
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 0);
        assert_eq!(result.unchanged, 0, "2.5.0 is outside '<2.0', not current");
        assert_eq!(
            result.warnings,
            vec!["anyhow: 2.5.0 is available, but '<2.0' is a range upd does not rewrite"]
        );

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains(r#"anyhow = "<2.0""#), "{content}");
    }

    /// Cargo reads a partial bound with its own rules: `>1.0` is
    /// `Comparator { op: Greater, major: 1, minor: Some(0), patch: None }`,
    /// which admits 1.1.0 but no 1.0.x release at all. So the newest 1.0.229 is
    /// outside a requirement that looks like it should hold it, and saying so is
    /// the only useful thing upd can do with a bound it must not move.
    #[tokio::test]
    async fn an_exclusive_lower_bound_the_newest_release_is_outside_is_reported() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
serde = ">1.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io").with_version("serde", "1.0.229");

        let result = CargoTomlUpdater::new()
            .update(file.path(), &registry, UpdateOptions::new(false, false))
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 0);
        assert_eq!(result.unchanged, 0);
        assert_eq!(
            result.warnings,
            vec!["serde: 1.0.229 is available, but '>1.0' is a range upd does not rewrite"]
        );

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains(r#"serde = ">1.0""#), "{content}");
    }

    /// A configured pin is an instruction. When the requirement has no floor to
    /// write it into, the manifest does not say what the config says it should,
    /// so the run reports a failure rather than passing silently.
    #[tokio::test]
    async fn a_pin_a_requirement_cannot_hold_is_an_error() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
anyhow = "<2.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io").with_version("anyhow", "1.0.229");

        let mut pin = HashMap::new();
        pin.insert("anyhow".to_string(), "1.0.100".to_string());
        let config = UpdConfig {
            pin,
            ..Default::default()
        };

        let result = CargoTomlUpdater::new()
            .update(
                file.path(),
                &registry,
                UpdateOptions::new(false, false).with_config(Arc::new(config)),
            )
            .await
            .unwrap();

        assert!(result.pinned.is_empty());
        assert_eq!(
            result.errors,
            vec!["cannot pin 'anyhow' to '1.0.100': '<2.0' has no lower bound that version fits"]
        );

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains(r#"anyhow = "<2.0""#), "{content}");
    }

    fn updated_versions(result: &UpdateResult) -> Vec<(&str, &str, &str)> {
        result
            .updated
            .iter()
            .map(|(name, old, new, _)| (name.as_str(), old.as_str(), new.as_str()))
            .collect()
    }

    /// Build metadata says how a release was built, not which release it is.
    /// Cargo ignores it in a requirement and warns on every build that reads
    /// one, and toml_edit publishes every release with it
    /// (`0.25.13+spec-1.1.0`), so what is written is the release alone.
    #[tokio::test]
    async fn a_release_published_with_build_metadata_is_written_without_it() {
        for full_precision in [false, true] {
            let mut file = NamedTempFile::with_suffix(".toml").unwrap();
            write!(
                file,
                r#"[dependencies]
toml_edit = "0.25.12"
toml = "^0.9.5"
"#
            )
            .unwrap();

            let registry = MockRegistry::new("crates.io")
                .with_version("toml_edit", "0.25.13+spec-1.1.0")
                .with_version("toml", "0.9.8+spec-1.1.0")
                .with_constrained("toml", "^0.9.5", "0.9.8+spec-1.1.0");

            let result = CargoTomlUpdater::new()
                .update(
                    file.path(),
                    &registry,
                    UpdateOptions::new(false, full_precision),
                )
                .await
                .unwrap();

            assert!(result.warnings.is_empty(), "{:?}", result.warnings);
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let mut updated = updated_versions(&result);
            updated.sort();
            assert_eq!(
                updated,
                vec![
                    ("toml", "0.9.5", "0.9.8"),
                    ("toml_edit", "0.25.12", "0.25.13")
                ],
                "full_precision {full_precision}"
            );

            let content = fs::read_to_string(file.path()).unwrap();
            assert!(content.contains(r#"toml_edit = "0.25.13""#), "{content}");
            assert!(content.contains(r#"toml = "^0.9.8""#), "{content}");
            assert!(!content.contains('+'), "{content}");
        }
    }

    /// A requirement that already carries build metadata is on the release it
    /// names. The same release published without the metadata, or with it, is
    /// neither an update nor a downgrade, and a newer release replaces the
    /// metadata along with the version it was attached to.
    #[tokio::test]
    async fn a_requirement_carrying_build_metadata_reads_as_its_release() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
same = "0.25.13+spec-1.1.0"
bare = "0.25.13+spec-1.1.0"
newer = "0.25.13+spec-1.1.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("same", "0.25.13+spec-1.1.0")
            .with_version("bare", "0.25.13")
            .with_version("newer", "0.25.15+spec-1.1.0");

        let result = CargoTomlUpdater::new()
            .update(file.path(), &registry, UpdateOptions::new(false, false))
            .await
            .unwrap();

        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.unchanged, 2);
        assert_eq!(
            updated_versions(&result),
            vec![("newer", "0.25.13+spec-1.1.0", "0.25.15")]
        );

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(
            content.contains(r#"same = "0.25.13+spec-1.1.0""#),
            "{content}"
        );
        assert!(
            content.contains(r#"bare = "0.25.13+spec-1.1.0""#),
            "{content}"
        );
        assert!(content.contains(r#"newer = "0.25.15""#), "{content}");
    }

    /// A pin names a release, so a pin copied from a registry listing with its
    /// build metadata writes the release alone, the same as an update would.
    #[tokio::test]
    async fn a_pin_carrying_build_metadata_is_written_without_it() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
toml_edit = "0.25.12"
winnow = "0.7.13+build.1"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io");
        let mut pin = HashMap::new();
        pin.insert("toml_edit".to_string(), "0.25.13+spec-1.1.0".to_string());
        pin.insert("winnow".to_string(), "0.7.13".to_string());
        let config = UpdConfig {
            pin,
            ..Default::default()
        };

        let result = CargoTomlUpdater::new()
            .update(
                file.path(),
                &registry,
                UpdateOptions::new(false, false).with_config(Arc::new(config)),
            )
            .await
            .unwrap();

        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let pinned: Vec<_> = result
            .pinned
            .iter()
            .map(|(name, old, new, _)| (name.as_str(), old.as_str(), new.as_str()))
            .collect();
        assert_eq!(pinned, vec![("toml_edit", "0.25.12", "0.25.13")]);
        assert_eq!(
            result.unchanged, 1,
            "winnow is already on the pinned release"
        );

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains(r#"toml_edit = "0.25.13""#), "{content}");
        assert!(
            content.contains(r#"winnow = "0.7.13+build.1""#),
            "{content}"
        );
    }

    /// Cooldown holds back newer releases, and a version differing from the
    /// required one only in build metadata is the same release, not a newer
    /// one. A requirement already on the latest release is current however
    /// fresh that release is, and one waiting on a fresh release reports that
    /// release as skipped whether or not it spells its own build metadata.
    #[tokio::test]
    async fn cooldown_reads_a_release_published_with_build_metadata_as_that_release() {
        use chrono::{Duration, TimeZone, Utc};

        let now = Utc.with_ymd_and_hms(2026, 9, 14, 12, 0, 0).unwrap();
        let fresh = now - Duration::days(1);
        let settled = now - Duration::days(30);

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
current = "0.25.15"
waiting = "0.25.13"
built = "0.25.13+spec-1.1.0"
"#
        )
        .unwrap();

        let mut registry = MockRegistry::new("crates.io")
            .with_version("current", "0.25.15+spec-1.1.0")
            .with_version_meta("current", "0.25.15+spec-1.1.0", Some(fresh), false, false);
        for package in ["waiting", "built"] {
            registry = registry
                .with_version(package, "0.25.15+spec-1.1.0")
                .with_version_meta(package, "0.25.13+spec-1.1.0", Some(settled), false, false)
                .with_version_meta(package, "0.25.15+spec-1.1.0", Some(fresh), false, false);
        }
        let policy = crate::cooldown::CooldownPolicy {
            default: Duration::days(7),
            per_ecosystem: HashMap::new(),
            strict: false,
            force_override: None,
        };

        let result = CargoTomlUpdater::new()
            .update(
                file.path(),
                &registry,
                UpdateOptions::new(false, false).with_cooldown_policy(policy, now),
            )
            .await
            .unwrap();

        assert!(result.updated.is_empty(), "{:?}", result.updated);
        assert!(result.held_back.is_empty(), "{:?}", result.held_back);
        assert_eq!(result.unchanged, 1);
        let mut skipped = result.skipped_by_cooldown.clone();
        skipped.sort();
        assert_eq!(
            skipped,
            vec![
                (
                    "built".to_string(),
                    "0.25.13+spec-1.1.0".to_string(),
                    "0.25.15+spec-1.1.0".to_string(),
                    Some(fresh),
                ),
                (
                    "waiting".to_string(),
                    "0.25.13".to_string(),
                    "0.25.15+spec-1.1.0".to_string(),
                    Some(fresh),
                ),
            ]
        );
    }

    /// A semver pre-release cannot be written at a shorter precision, so the
    /// whole pre-release is written however many dots the current requirement
    /// happens to contain. Cutting `1.0.1-nightly.1` to `1.0.1-nightly` writes
    /// an exact requirement that excludes the release it was chosen for.
    #[tokio::test]
    async fn a_prerelease_is_written_whole_whatever_the_current_precision() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
plain = "=1.0.0-nightly"
built = "=1.0.0-nightly+build.1"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_prerelease("plain", "0.9.0", "1.0.1-nightly.1")
            .with_prerelease("built", "0.9.0", "1.0.1-nightly.1+build.2");

        let result = CargoTomlUpdater::new()
            .update(file.path(), &registry, UpdateOptions::new(false, false))
            .await
            .unwrap();

        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let mut updated = updated_versions(&result);
        updated.sort();
        assert_eq!(
            updated,
            vec![
                ("built", "1.0.0-nightly+build.1", "1.0.1-nightly.1"),
                ("plain", "1.0.0-nightly", "1.0.1-nightly.1"),
            ]
        );

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(
            content.contains(r#"plain = "=1.0.1-nightly.1""#),
            "{content}"
        );
        assert!(
            content.contains(r#"built = "=1.0.1-nightly.1""#),
            "{content}"
        );
    }

    /// A pin follows the same rule as an update: a pre-release is written
    /// whole, and a stable release still takes the current precision. Both
    /// lose their build metadata.
    #[tokio::test]
    async fn a_pin_to_a_prerelease_is_written_whole() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
nightly = "1.0.0-nightly"
short = "1.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io");
        let mut pin = HashMap::new();
        pin.insert("nightly".to_string(), "1.0.1-nightly.1+build.2".to_string());
        pin.insert("short".to_string(), "1.2.3+build.4".to_string());
        let config = UpdConfig {
            pin,
            ..Default::default()
        };

        let result = CargoTomlUpdater::new()
            .update(
                file.path(),
                &registry,
                UpdateOptions::new(false, false).with_config(Arc::new(config)),
            )
            .await
            .unwrap();

        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let content = fs::read_to_string(file.path()).unwrap();
        assert!(
            content.contains(r#"nightly = "1.0.1-nightly.1""#),
            "{content}"
        );
        assert!(content.contains(r#"short = "1.2""#), "{content}");
    }

    #[tokio::test]
    async fn test_update_cargo_toml_dev_dependencies() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dev-dependencies]
tempfile = "3.8.0"
criterion = "0.5.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("tempfile", "3.10.0")
            .with_version("criterion", "0.5.1");

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false);

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 2);

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains("3.10.0"));
        assert!(content.contains("0.5.1"));
    }

    #[tokio::test]
    async fn test_update_cargo_toml_skips_path_and_git() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
local-crate = {{ path = "../local" }}
git-crate = {{ git = "https://github.com/user/repo" }}
normal-crate = "1.0.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io").with_version("normal-crate", "2.0.0");

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false);

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        // Only normal-crate should be updated
        assert_eq!(result.updated.len(), 1);
        assert_eq!(result.updated[0].0, "normal-crate");
    }

    #[tokio::test]
    async fn test_update_cargo_toml_workspace_dependencies() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[workspace]
members = ["crate-a", "crate-b"]

[workspace.dependencies]
serde = "1.0.0"
tokio = "1.28.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("serde", "1.0.195")
            .with_version("tokio", "1.35.0");

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false);

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 2);

        let content = fs::read_to_string(file.path()).unwrap();
        assert!(content.contains("1.0.195"));
        assert!(content.contains("1.35.0"));
    }

    #[tokio::test]
    async fn test_update_cargo_toml_preserves_formatting() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test-crate"
version = "0.1.0"

# This is a comment
[dependencies]
serde = "1.0.0"  # inline comment
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io").with_version("serde", "1.0.195");

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false);

        updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        let content = fs::read_to_string(file.path()).unwrap();
        // Comments should be preserved
        assert!(content.contains("# This is a comment"));
    }

    #[tokio::test]
    async fn test_update_cargo_toml_registry_error() {
        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[dependencies]
nonexistent-crate = "1.0.0"
"#
        )
        .unwrap();

        // Registry without the crate
        let registry = MockRegistry::new("crates.io");

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(true, false);

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        assert_eq!(result.updated.len(), 0);
        assert_eq!(result.errors.len(), 1);
        assert!(result.errors[0].contains("nonexistent-crate"));
    }

    #[test]
    fn test_extract_registries_table_format() {
        let content = r#"
[registries.my-registry]
index = "sparse+https://my-registry.example.com/index"

[registries.another-registry]
index = "https://another.example.com/index"
"#;
        let doc: DocumentMut = content.parse().unwrap();
        let registries = CargoTomlUpdater::extract_registries(&doc);

        assert_eq!(registries.len(), 2);
        assert_eq!(
            registries.get("my-registry"),
            Some(&"sparse+https://my-registry.example.com/index".to_string())
        );
        assert_eq!(
            registries.get("another-registry"),
            Some(&"https://another.example.com/index".to_string())
        );
    }

    #[test]
    fn test_extract_registries_inline_format() {
        let content = r#"
[registries]
my-registry = { index = "sparse+https://my-registry.example.com/index" }
"#;
        let doc: DocumentMut = content.parse().unwrap();
        let registries = CargoTomlUpdater::extract_registries(&doc);

        assert_eq!(registries.len(), 1);
        assert_eq!(
            registries.get("my-registry"),
            Some(&"sparse+https://my-registry.example.com/index".to_string())
        );
    }

    #[test]
    fn test_extract_registries_empty() {
        let content = r#"
[package]
name = "test"
"#;
        let doc: DocumentMut = content.parse().unwrap();
        let registries = CargoTomlUpdater::extract_registries(&doc);

        assert!(registries.is_empty());
    }

    #[test]
    fn test_get_registry_name_inline_table() {
        let mut table = InlineTable::new();
        table.insert(
            "version",
            Value::String(Formatted::new("1.0.0".to_string())),
        );
        table.insert(
            "registry",
            Value::String(Formatted::new("my-registry".to_string())),
        );
        let item = Item::Value(Value::InlineTable(table));

        assert_eq!(
            CargoTomlUpdater::get_registry_name(&item),
            Some("my-registry".to_string())
        );
    }

    #[test]
    fn test_get_registry_name_table() {
        let content = r#"
[dependencies.my-crate]
version = "1.0.0"
registry = "my-registry"
"#;
        let doc: DocumentMut = content.parse().unwrap();
        let deps = doc.get("dependencies").unwrap();
        let my_crate = deps.get("my-crate").unwrap();

        assert_eq!(
            CargoTomlUpdater::get_registry_name(my_crate),
            Some("my-registry".to_string())
        );
    }

    #[test]
    fn test_get_registry_name_none() {
        let item = Item::Value(Value::String(Formatted::new("1.0.0".to_string())));
        assert_eq!(CargoTomlUpdater::get_registry_name(&item), None);
    }

    #[test]
    fn test_sparse_index_to_api_url() {
        // Sparse prefix
        assert_eq!(
            CargoTomlUpdater::sparse_index_to_api_url(
                "sparse+https://my-registry.example.com/index"
            ),
            "https://my-registry.example.com/api/v1/crates"
        );

        // No sparse prefix
        assert_eq!(
            CargoTomlUpdater::sparse_index_to_api_url("https://my-registry.example.com/index"),
            "https://my-registry.example.com/api/v1/crates"
        );

        // Trailing slash
        assert_eq!(
            CargoTomlUpdater::sparse_index_to_api_url(
                "sparse+https://my-registry.example.com/index/"
            ),
            "https://my-registry.example.com/api/v1/crates"
        );

        // No /index suffix
        assert_eq!(
            CargoTomlUpdater::sparse_index_to_api_url("sparse+https://my-registry.example.com"),
            "https://my-registry.example.com/api/v1/crates"
        );
    }

    // Tests for config-based ignore/pin functionality

    #[tokio::test]
    async fn test_update_cargo_toml_with_config_ignore() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test"
version = "0.1.0"

[dependencies]
serde = "1.0.0"
tokio = "1.0.0"
anyhow = "1.0.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("serde", "1.0.200")
            .with_version("tokio", "1.37.0")
            .with_version("anyhow", "1.0.83");

        // Create config that ignores tokio
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["tokio".to_string()],
            pin: std::collections::HashMap::new(),
            cooldown: None,
            ..Default::default()
        };

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        // 2 packages updated (serde, anyhow), 1 ignored (tokio)
        assert_eq!(result.updated.len(), 2);
        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].0, "tokio");
        assert_eq!(result.ignored[0].1, "1.0.0");

        // Verify file was updated only for non-ignored packages
        let content = std::fs::read_to_string(file.path()).unwrap();
        assert!(content.contains("serde = \"1.0.200\""));
        assert!(content.contains("tokio = \"1.0.0\"")); // unchanged
        assert!(content.contains("anyhow = \"1.0.83\""));
    }

    #[tokio::test]
    async fn test_update_cargo_toml_with_config_pin() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test"
version = "0.1.0"

[dependencies]
serde = "1.0.0"
tokio = "1.0.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("serde", "1.0.200")
            .with_version("tokio", "1.37.0");

        // Create config that pins serde to 1.0.150
        let mut pin = std::collections::HashMap::new();
        pin.insert("serde".to_string(), "1.0.150".to_string());
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: Vec::new(),
            pin,
            cooldown: None,
            ..Default::default()
        };

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        // 1 package updated from registry (tokio), 1 pinned (serde)
        assert_eq!(result.updated.len(), 1);
        assert_eq!(result.updated[0].0, "tokio");
        assert_eq!(result.pinned.len(), 1);
        assert_eq!(result.pinned[0].0, "serde");
        assert_eq!(result.pinned[0].1, "1.0.0"); // old
        assert_eq!(result.pinned[0].2, "1.0.150"); // new (pinned)

        // Verify file was updated with pinned version
        let content = std::fs::read_to_string(file.path()).unwrap();
        assert!(content.contains("serde = \"1.0.150\""));
        assert!(content.contains("tokio = \"1.37.0\""));
    }

    #[tokio::test]
    async fn test_update_cargo_toml_duplicate_dependency_names_keep_occurrence_line_numbers() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test"
version = "0.1.0"

[dependencies]
serde = "1.0.0"

[dev-dependencies]
serde = "1.0.1"
"#
        )
        .unwrap();

        let mut pin = std::collections::HashMap::new();
        pin.insert("serde".to_string(), "1.0.150".to_string());
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: Vec::new(),
            pin,
            cooldown: None,
            ..Default::default()
        };

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));

        let result = updater
            .update(file.path(), &MockRegistry::new("crates.io"), options)
            .await
            .unwrap();

        assert!(result.updated.is_empty());
        assert_eq!(result.pinned.len(), 2);

        let mut line_numbers: Vec<_> = result
            .pinned
            .iter()
            .map(|(_, _, _, line_num)| line_num.unwrap())
            .collect();
        line_numbers.sort_unstable();
        assert_eq!(line_numbers, vec![6, 9]);
    }

    #[tokio::test]
    async fn test_update_cargo_toml_with_config_ignore_and_pin() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test"
version = "0.1.0"

[dependencies]
serde = "1.0.0"
tokio = "1.0.0"
anyhow = "1.0.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("serde", "1.0.200")
            .with_version("tokio", "1.37.0")
            .with_version("anyhow", "1.0.83");

        // Config: ignore tokio, pin serde to 1.0.150
        let mut pin = std::collections::HashMap::new();
        pin.insert("serde".to_string(), "1.0.150".to_string());
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["tokio".to_string()],
            pin,
            cooldown: None,
            ..Default::default()
        };

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        // 1 updated from registry (anyhow), 1 ignored (tokio), 1 pinned (serde)
        assert_eq!(result.updated.len(), 1);
        assert_eq!(result.updated[0].0, "anyhow");
        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].0, "tokio");
        assert_eq!(result.pinned.len(), 1);
        assert_eq!(result.pinned[0].0, "serde");
        assert_eq!(result.pinned[0].2, "1.0.150");

        let content = std::fs::read_to_string(file.path()).unwrap();
        assert!(content.contains("serde = \"1.0.150\"")); // pinned
        assert!(content.contains("tokio = \"1.0.0\"")); // ignored
        assert!(content.contains("anyhow = \"1.0.83\"")); // registry
    }

    #[tokio::test]
    async fn test_update_cargo_toml_dev_deps_with_config() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test"
version = "0.1.0"

[dev-dependencies]
assert_cmd = "2.0.0"
tempfile = "3.0.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("assert_cmd", "2.0.14")
            .with_version("tempfile", "3.10.1");

        // Config: ignore tempfile
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["tempfile".to_string()],
            pin: std::collections::HashMap::new(),
            cooldown: None,
            ..Default::default()
        };

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        // 1 updated (assert_cmd), 1 ignored (tempfile)
        assert_eq!(result.updated.len(), 1);
        assert_eq!(result.updated[0].0, "assert_cmd");
        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].0, "tempfile");

        let content = std::fs::read_to_string(file.path()).unwrap();
        assert!(content.contains("assert_cmd = \"2.0.14\""));
        assert!(content.contains("tempfile = \"3.0.0\"")); // unchanged
    }

    #[tokio::test]
    async fn test_update_cargo_toml_pin_preserves_prefix() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test"
version = "0.1.0"

[dependencies]
serde = "^1.0.0"
tokio = "~1.0.0"
anyhow = "=1.0.0"
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("serde", "1.0.200")
            .with_version("tokio", "1.37.0")
            .with_version("anyhow", "1.0.83");

        // Pin all with specific versions
        let mut pin = std::collections::HashMap::new();
        pin.insert("serde".to_string(), "1.0.150".to_string());
        pin.insert("tokio".to_string(), "1.20.0".to_string());
        pin.insert("anyhow".to_string(), "1.0.70".to_string());
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: Vec::new(),
            pin,
            cooldown: None,
            ..Default::default()
        };

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        assert_eq!(result.pinned.len(), 3);

        let content = std::fs::read_to_string(file.path()).unwrap();
        // Prefixes should be preserved
        assert!(content.contains("serde = \"^1.0.150\""));
        assert!(content.contains("tokio = \"~1.20.0\""));
        assert!(content.contains("anyhow = \"=1.0.70\""));
    }

    #[tokio::test]
    async fn test_update_cargo_toml_inline_table_with_config() {
        use crate::config::UpdConfig;

        let mut file = NamedTempFile::with_suffix(".toml").unwrap();
        write!(
            file,
            r#"[package]
name = "test"
version = "0.1.0"

[dependencies]
serde = {{ version = "1.0.0", features = ["derive"] }}
tokio = {{ version = "1.0.0", features = ["full"] }}
"#
        )
        .unwrap();

        let registry = MockRegistry::new("crates.io")
            .with_version("serde", "1.0.200")
            .with_version("tokio", "1.37.0");

        // Config: ignore serde
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["serde".to_string()],
            pin: std::collections::HashMap::new(),
            cooldown: None,
            ..Default::default()
        };

        let updater = CargoTomlUpdater::new();
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));

        let result = updater
            .update(file.path(), &registry, options)
            .await
            .unwrap();

        // 1 updated (tokio), 1 ignored (serde)
        assert_eq!(result.updated.len(), 1);
        assert_eq!(result.updated[0].0, "tokio");
        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].0, "serde");

        let content = std::fs::read_to_string(file.path()).unwrap();
        // serde should be unchanged, tokio should be updated
        assert!(content.contains("serde = { version = \"1.0.0\""));
        assert!(content.contains("tokio = { version = \"1.37.0\""));
    }
}
