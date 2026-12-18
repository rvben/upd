//! Configuration file support for upd
//!
//! Supports `.updrc.toml` and `upd.toml` configuration files.
//!
//! # Schema
//!
//! Configuration starts with top-level keys and tables:
//!
//! ```toml
//! # Packages to ignore (never update or align) - top-level array
//! ignore = [
//!     "some-legacy-package",
//!     "pinned-for-compatibility",
//! ]
//!
//! # Paths to exclude from discovery (glob patterns) - top-level array
//! exclude = [
//!     "**/archive/**",
//!     "**/vendored/requirements.txt",
//! ]
//!
//! # Otherwise-unknown files to scan for `upd:` annotations - top-level array
//! include = [
//!     "ansible/roles/*/vars/*.yml",
//!     "docker-compose.yml",
//! ]
//!
//! # Leave SHA-pinned GitHub Actions alone; updating them is the default
//! update_action_shas = false
//!
//! # Repository automation
//!
//! Scheduled write automation is opt-in:
//!
//! [automation]
//! security_remediation = true
//! dependency_updates = true  # GitLab organization rolling merge request
//! auto_merge = false         # consent to the organization's auto-merge
//! major_mr = false           # consent to the organization's major-upgrade merge request
//! lock = false               # consent to relocking in the organization's lock jobs
//! lock_build = false         # let those lock jobs build Python sdists
//!
//! # Accept a known advisory in `upd audit`, with a reason and an optional expiry
//! [audit]
//! ignore-advisories = [
//!   { id = "RUSTSEC-2026-0543", reason = "no maintained successor release", expires = "2027-05-31" },
//! ]
//!
//! # Pin packages to specific versions or constraints - top-level table
//! [pin]
//! requests = "2.28.0"  # Pin to exact version
//! django = ">=3.2,<4"  # Pin to version range
//!
//! # Rewrite whole specifiers to one shape, per pyproject section (opt-in):
//! # exact (==), at-least (>=), or at-most (<=), at the policy-selected release
//! [normalize.pyproject]
//! dependencies = "at-least"
//! dependency-groups = "exact"
//!
//! # Follow an npm dist-tag other than `latest` for a package
//! [npm.dist-tags]
//! "htmx.org" = "next"
//! ```
//!
//! Unknown top-level keys produce a warning on stderr but do not stop execution.
//! A common mistake is writing `[ignore]` (table) instead of `ignore = [...]` (array).
//!
//! Keys that mirror a command-line flag, such as `update_action_shas`, set the
//! default for the repository; the flag still wins when it is passed.
//!
//! # Minimum release age (cooldown)
//!
//! Opt-in cooldown policy delays updates to versions published
//! within a configurable window (e.g. 7 days). Overrides:
//!
//! ```toml
//! [cooldown]
//! default = "7d"
//!
//! [cooldown.ecosystem]
//! npm = "14d"
//! "crates.io" = "3d"
//! pre-commit = "30d"
//! ```
//!
//! An ecosystem key names a registry or a language, spelled the way `--lang`
//! spells it. The language is the narrower key and wins where both are set,
//! which is how one of the four languages github-releases answers for gets a
//! window of its own. `--min-age` overrides both.
//!
//! Valid duration units: `s`, `m`, `h`, `d`, `w`. Use `"0"` to disable.

use chrono::NaiveDate;
use colored::Colorize;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Maximum size for config files (1 MB) to prevent DoS
const MAX_CONFIG_FILE_SIZE: u64 = 1024 * 1024;

/// All valid top-level keys in the config schema.
const KNOWN_KEYS: &[&str] = &[
    "ignore",
    "include",
    "exclude",
    "pin",
    "cooldown",
    "update_action_shas",
    "automation",
    "audit",
    "normalize",
    "update",
    "ecosystems",
    "npm",
];

/// Repository-level policy for unattended automation.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AutomationConfig {
    /// Whether scheduled security remediation may publish or clean up its
    /// rolling pull request. `None` is distinct from an explicit `false` so
    /// configuration merging can preserve a parent policy.
    #[serde(default)]
    pub security_remediation: Option<bool>,
    /// Whether a GitLab organization run may keep a rolling dependency merge
    /// request open in this repository.
    #[serde(default)]
    pub dependency_updates: Option<bool>,
    /// Whether this repository consents to the organization run asking GitLab
    /// to merge its dependency merge request once the pipeline passes.
    #[serde(default)]
    pub auto_merge: Option<bool>,
    /// Consent to lowering approvals on the ordinary auto-merged GitLab MR.
    #[serde(default)]
    pub ignore_approvals: Option<bool>,
    /// Whether this repository consents to the organization run keeping a
    /// separate merge request for major-version upgrades open.
    #[serde(default)]
    pub major_mr: Option<bool>,
    /// Whether this repository consents to the organization run relocking
    /// its lockfiles in a separate job that runs repository code without
    /// the group token.
    #[serde(default)]
    pub lock: Option<bool>,
    /// Whether those lock jobs may build Python source distributions, which
    /// runs their build backends; off, uv resolves from wheels only.
    #[serde(default)]
    pub lock_build: Option<bool>,
}

/// `[audit]`: settings for `upd audit` and `--fix-audit`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditConfig {
    /// Advisories accepted as known, each with the reason and an optional
    /// expiry. An entry that cannot be read is a configuration error, never a
    /// suppression.
    #[serde(default, rename = "ignore-advisories")]
    pub ignore_advisories: Vec<AdvisorySuppression>,
}

/// One accepted advisory under `[audit] ignore-advisories`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdvisorySuppression {
    /// The advisory's id (`RUSTSEC-2026-0543`) or one of its aliases (a CVE or
    /// GHSA id), matched case-insensitively and exactly.
    pub id: String,
    /// Why the advisory is accepted. Required, so the next reader of the
    /// configuration knows what was decided.
    pub reason: String,
    /// Last day the suppression applies, as `YYYY-MM-DD`. From the next day
    /// the advisory is reported again. Absent means it never expires.
    #[serde(default, deserialize_with = "deserialize_expiry")]
    pub expires: Option<NaiveDate>,
}

/// Read `expires` as a TOML date or a `YYYY-MM-DD` string, and nothing else:
/// a date-time or another spelling would leave its end of day ambiguous.
fn deserialize_expiry<'de, D>(deserializer: D) -> Result<Option<NaiveDate>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = match toml::Value::deserialize(deserializer)? {
        toml::Value::String(text) => text,
        toml::Value::Datetime(date) => date.to_string(),
        other => {
            return Err(serde::de::Error::custom(format!(
                "`expires` must be a date written YYYY-MM-DD, not {}",
                other.type_str()
            )));
        }
    };
    // chrono's `%Y`, `%m` and `%d` also accept signs, spaces, unpadded numbers
    // and expanded years, so the shape is fixed to ASCII digits first.
    let shaped = text.len() == 10
        && text.bytes().enumerate().all(|(i, byte)| match i {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    match NaiveDate::parse_from_str(&text, "%Y-%m-%d") {
        Ok(date) if shaped => Ok(Some(date)),
        _ => Err(serde::de::Error::custom(format!(
            "`expires` must be a date written YYYY-MM-DD, not `{text}`"
        ))),
    }
}

impl AuditConfig {
    /// Reject what deserialization accepts but cannot honor: an id that
    /// cannot name an advisory, a blank reason, or one id given twice.
    fn validate(&self, source_label: &str) -> Result<(), String> {
        let mut seen: Vec<String> = Vec::new();
        for entry in &self.ignore_advisories {
            let id = entry.id.trim();
            if id.is_empty()
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
            {
                return Err(format!(
                    "Invalid [audit] ignore-advisories entry in config file {source_label}: \
                     `id` must be one advisory id such as RUSTSEC-2026-0543 (no spaces or wildcards), not `{}`",
                    entry.id
                ));
            }
            if entry.reason.trim().is_empty() {
                return Err(format!(
                    "Invalid [audit] ignore-advisories entry for {id} in config file \
                     {source_label}: `reason` must say why the advisory is accepted"
                ));
            }
            let key = id.to_ascii_uppercase();
            if seen.contains(&key) {
                return Err(format!(
                    "Invalid [audit] ignore-advisories in config file {source_label}: \
                     {id} is listed more than once"
                ));
            }
            seen.push(key);
        }
        Ok(())
    }
}

/// Every key `[automation]` accepts.
const AUTOMATION_KEYS: &[&str] = &[
    "security_remediation",
    "dependency_updates",
    "auto_merge",
    "ignore_approvals",
    "major_mr",
    "lock",
    "lock_build",
];

/// Raw cooldown config as written in the TOML file. Parsed into a
/// `crate::cooldown::CooldownPolicy` at runtime via `UpdConfig::to_cooldown_policy`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CooldownConfig {
    /// Require provider-recorded publication dates; missing or failed lookups hold updates.
    #[serde(default)]
    pub strict: bool,
    /// Default cooldown applied to all ecosystems (e.g. "7d").
    #[serde(default)]
    pub default: Option<String>,
    /// Per-ecosystem overrides, keyed by registry name.
    #[serde(default)]
    pub ecosystem: HashMap<String, String>,
}

/// The operator `[normalize.pyproject]` writes in front of the chosen version.
/// Config uses descriptive words rather than punctuation so the resulting
/// policy is clear when rendered by `--show-config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SpecifierOperator {
    Exact,
    AtLeast,
    AtMost,
}

impl SpecifierOperator {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "==",
            Self::AtLeast => ">=",
            Self::AtMost => "<=",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::AtLeast => "at-least",
            Self::AtMost => "at-most",
        }
    }
}

/// Per-section normalization for pyproject dependency locations: the project
/// arrays and the standardized top-level dependency groups.
/// An omitted section preserves every specifier in that section as written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PyprojectNormalize {
    #[serde(default)]
    pub dependencies: Option<SpecifierOperator>,
    #[serde(default, rename = "optional-dependencies")]
    pub optional_dependencies: Option<SpecifierOperator>,
    #[serde(default, rename = "dependency-groups")]
    pub dependency_groups: Option<SpecifierOperator>,
}

impl PyprojectNormalize {
    pub fn entries(&self) -> [(&'static str, Option<SpecifierOperator>); 3] {
        [
            ("dependencies", self.dependencies),
            ("optional-dependencies", self.optional_dependencies),
            ("dependency-groups", self.dependency_groups),
        ]
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizeConfig {
    #[serde(default)]
    pub pyproject: Option<PyprojectNormalize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EcosystemsConfig {
    pub enable: Option<Vec<String>>,
    pub disable: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PyprojectUpdate {
    #[serde(rename = "exact-pins")]
    pub exact_pins: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateConfig {
    pub pyproject: Option<PyprojectUpdate>,
}

/// Settings for packages resolved through the npm registry.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NpmConfig {
    /// The dist-tag each package follows instead of `latest` (name -> tag).
    #[serde(default, rename = "dist-tags")]
    pub dist_tags: HashMap<String, String>,
}

impl NpmConfig {
    /// Refuse a package name that TOML read as nested tables.
    ///
    /// An unquoted `htmx.org = "next"` is the key `org` inside a table `htmx`.
    /// Serde's answer to that is a type mismatch that never mentions quoting,
    /// and dotted names are common on npm.
    fn check_quoting(raw: &toml::Value, source_label: &str) -> Result<(), String> {
        let Some(tags) = raw
            .get("npm")
            .and_then(|npm| npm.get("dist-tags"))
            .and_then(toml::Value::as_table)
        else {
            return Ok(());
        };
        for (key, value) in tags {
            let mut name = key.clone();
            let mut value = value;
            while let Some((part, inner)) = value.as_table().and_then(|table| table.iter().next()) {
                name = format!("{name}.{part}");
                value = inner;
            }
            if name != *key {
                return Err(format!(
                    "Invalid [npm.dist-tags] in config file {source_label}: \
                     quote a package name that contains a dot, as in \"{name}\" = {value}"
                ));
            }
        }
        Ok(())
    }

    /// Refuse a tag npm could never publish.
    ///
    /// A tag shares its position with a version range, so npm rejects a tag
    /// that reads as one. Such a value here is someone asking for a version,
    /// which is what `[pin]` does.
    fn validate(&self, source_label: &str) -> Result<(), String> {
        for (package, tag) in &self.dist_tags {
            if crate::npm_range::parse_npm_range(tag).is_some() {
                return Err(format!(
                    "Invalid [npm.dist-tags] in config file {source_label}: \
                     '{tag}' for '{package}' is a version, not a dist-tag; use [pin] to hold a version"
                ));
            }
            let well_formed = !tag.is_empty()
                && tag
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            if !well_formed {
                return Err(format!(
                    "Invalid [npm.dist-tags] in config file {source_label}: \
                     '{tag}' for '{package}' is not a dist-tag name"
                ));
            }
        }
        Ok(())
    }
}

/// Configuration loaded from .updrc.toml or upd.toml
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdConfig {
    #[serde(default)]
    pub ecosystems: EcosystemsConfig,
    #[serde(default)]
    pub update: UpdateConfig,
    /// Package names to ignore (never update or align)
    #[serde(default)]
    pub ignore: Vec<String>,

    /// Path glob patterns that add otherwise-unknown files to discovery as
    /// annotated files.
    ///
    /// A detected manifest type always wins, and `exclude` takes precedence.
    /// Explicit file-path CLI arguments already work as annotated files and do
    /// not need to be listed here.
    #[serde(default)]
    pub include: Vec<String>,

    /// Path glob patterns to exclude from file discovery.
    ///
    /// Matched against each discovered dependency file path (e.g.
    /// `**/archive/**`). Because this is honored during discovery, it applies
    /// uniformly to every subcommand that scans for files (align, update,
    /// audit). Explicit file-path CLI arguments bypass it.
    #[serde(default)]
    pub exclude: Vec<String>,

    /// Package versions to pin (name -> version constraint)
    #[serde(default)]
    pub pin: HashMap<String, String>,

    /// Optional cooldown (minimum release age) policy.
    #[serde(default)]
    pub cooldown: Option<CooldownConfig>,

    /// Whether to update fully SHA-pinned GitHub Actions that carry a verified
    /// version comment (for example `# v4.2.2`).
    ///
    /// `None` means the file does not say, leaving the built-in default in
    /// place. `--update-action-shas` and `--no-update-action-shas` override
    /// whatever is written here.
    #[serde(default)]
    pub update_action_shas: Option<bool>,

    /// Opt-in policy for unattended repository automation.
    #[serde(default)]
    pub automation: AutomationConfig,

    /// Opt-in specifier normalization. `None` preserves dependency shapes.
    #[serde(default)]
    pub normalize: Option<NormalizeConfig>,

    /// Settings for `upd audit` and `--fix-audit`.
    #[serde(default)]
    pub audit: AuditConfig,

    /// Settings for packages resolved through the npm registry.
    #[serde(default)]
    pub npm: NpmConfig,
}

impl UpdConfig {
    pub fn update_exact_pins(&self) -> bool {
        self.update
            .pyproject
            .and_then(|p| p.exact_pins)
            .unwrap_or(true)
    }

    /// An absent selection means all ecosystems; an explicitly empty selection
    /// means none. CLI selections replace both configured lists; `excluded`
    /// then removes ecosystems from whatever was selected.
    pub fn selected_ecosystems(
        &self,
        cli: &[crate::updater::Lang],
        excluded: &[crate::updater::Lang],
    ) -> Result<Option<Vec<crate::updater::Lang>>, String> {
        use crate::updater::Lang;
        use clap::ValueEnum;
        let parse = |names: &Option<Vec<String>>| -> Result<Option<Vec<Lang>>, String> {
            names.as_ref().map(|names| names.iter().map(|name| {
                <Lang as ValueEnum>::from_str(name, false).map_err(|_| format!("unknown ecosystem '{name}' in [ecosystems]; use names accepted by --lang"))
            }).collect()).transpose()
        };
        let enabled = parse(&self.ecosystems.enable)?;
        let disabled = parse(&self.ecosystems.disable)?.unwrap_or_default();
        let mut selected = if !cli.is_empty() {
            cli.to_vec()
        } else if enabled.is_none() && self.ecosystems.disable.is_none() {
            if excluded.is_empty() {
                return Ok(None);
            }
            Lang::value_variants().to_vec()
        } else {
            let mut selected = enabled.unwrap_or_else(|| Lang::value_variants().to_vec());
            selected.retain(|lang| !disabled.contains(lang));
            selected
        };
        selected.retain(|lang| !excluded.contains(lang));
        selected.dedup();
        Ok(Some(selected))
    }

    /// Discover the nearest config file, walking up from `start_dir`.
    ///
    /// Returns `Ok(None)` when no config file exists. A config file that is
    /// present but fails to parse is a hard error (`Err`): silently falling back
    /// to defaults would drop the user's `ignore`/`pin` rules and let unwanted
    /// updates through.
    pub fn discover(start_dir: &Path) -> Result<Option<(Self, PathBuf)>, String> {
        let mut current = Some(start_dir);
        while let Some(dir) = current {
            for name in CONFIG_FILE_NAMES {
                let config_path = dir.join(name);
                if config_path.exists() {
                    let (config, warnings) = Self::load_with_warnings(&config_path)?;
                    for w in &warnings {
                        eprintln!("warning: {w}");
                    }
                    return Ok(Some((config, config_path)));
                }
            }
            current = dir.parent();
        }

        Ok(None)
    }

    /// Load configuration from a specific file path.
    ///
    /// Parse errors are printed to stderr so the user can see that their config
    /// was ignored. Warnings for unknown keys are also printed to stderr.
    pub fn load_from_path(path: &Path) -> Option<Self> {
        match Self::load_with_warnings(path) {
            Ok((config, warnings)) => {
                for w in &warnings {
                    eprintln!("warning: {w}");
                }
                Some(config)
            }
            Err(e) => {
                eprintln!(
                    "{} failed to parse {}: {}",
                    "error:".red(),
                    crate::path_display::display_path(path),
                    e
                );
                None
            }
        }
    }

    /// Load configuration from a specific file path with detailed error messages.
    ///
    /// Warnings for unknown keys are printed to stderr.
    pub fn load_from_path_with_error(path: &Path) -> Result<Self, String> {
        let (config, warnings) = Self::load_with_warnings(path)?;
        for w in &warnings {
            eprintln!("warning: {w}");
        }
        Ok(config)
    }

    /// Load configuration and return any unknown-key warnings alongside the parsed config.
    ///
    /// The caller decides how to surface warnings (print to stderr, collect, etc.).
    pub fn load_with_warnings(path: &Path) -> Result<(Self, Vec<String>), String> {
        // Check if file exists
        if !path.exists() {
            return Err(format!(
                "Config file not found: {}",
                crate::path_display::display_path(path)
            ));
        }

        // Check file size to prevent DoS
        match std::fs::metadata(path) {
            Ok(metadata) => {
                if metadata.len() > MAX_CONFIG_FILE_SIZE {
                    return Err(format!(
                        "Config file too large: {} bytes (max {} MB). Consider splitting into multiple files.",
                        metadata.len(),
                        MAX_CONFIG_FILE_SIZE / 1024 / 1024
                    ));
                }
            }
            Err(e) => {
                return Err(format!(
                    "Cannot read config file metadata: {}. Check file permissions.",
                    e
                ));
            }
        }

        // Read file content
        let content = std::fs::read_to_string(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                format!(
                    "Permission denied reading config file: {}. Check file permissions.",
                    crate::path_display::display_path(path)
                )
            } else {
                format!(
                    "Failed to read config file {}: {}",
                    crate::path_display::display_path(path),
                    e
                )
            }
        })?;

        let source_label = crate::path_display::display_path(path);
        Self::parse_with_warnings(&content, &source_label)
    }

    /// Parse config TOML content, collecting warnings for unknown top-level keys.
    ///
    /// `source_label` is used in warning messages (typically the file path).
    pub fn parse_with_warnings(
        content: &str,
        source_label: &str,
    ) -> Result<(Self, Vec<String>), String> {
        // Parse as generic TOML Value to detect unknown keys before deserializing
        // into the typed struct. This lets us warn without hard-rejecting.
        let raw: toml::Value = toml::from_str(content)
            .map_err(|e| format!("Invalid TOML in config file {}:\n  {}", source_label, e))?;

        let mut warnings = Vec::new();
        if let toml::Value::Table(table) = &raw {
            for key in table.keys() {
                if !KNOWN_KEYS.contains(&key.as_str()) {
                    warnings.push(format!(
                        "unknown key `{}` in config file {}; valid keys are: {}. \
                         Run `upd --show-config` to see the expected schema.",
                        key,
                        source_label,
                        KNOWN_KEYS.join(", ")
                    ));
                }
            }
        }

        if let Some(cooldown) = raw.get("cooldown").and_then(toml::Value::as_table) {
            for key in cooldown.keys() {
                if !["default", "strict", "ecosystem"].contains(&key.as_str()) {
                    warnings.push(format!("unknown key `{key}` in [cooldown] in config file {source_label}; valid keys are: default, strict, ecosystem"));
                }
            }
        }

        // Warn on unknown ecosystem keys inside [cooldown.ecosystem]. Derived
        // from the languages themselves so a new one is spellable the day it
        // exists, in both the registry name and the narrower language name.
        let known_ecosystems = crate::updater::cooldown_ecosystem_keys();
        if let toml::Value::Table(table) = &raw
            && let Some(toml::Value::Table(cooldown)) = table.get("cooldown")
            && let Some(toml::Value::Table(ecosystem)) = cooldown.get("ecosystem")
        {
            for key in ecosystem.keys() {
                if !known_ecosystems.contains(&key.as_str()) {
                    warnings.push(format!(
                        "unknown ecosystem `{}` in [cooldown.ecosystem] in config file {}; \
                         valid ecosystems are: {}. Run `upd --show-config` for the expected schema.",
                        key,
                        source_label,
                        known_ecosystems.join(", ")
                    ));
                }
            }
        }

        warnings.extend(automation_warnings(&raw, source_label));

        NpmConfig::check_quoting(&raw, source_label)?;

        // Parse into typed struct (uses the already-validated TOML)
        let config: Self = raw
            .try_into()
            .map_err(|e| format!("Invalid TOML in config file {}:\n  {}", source_label, e))?;

        config.selected_ecosystems(&[], &[])?;
        config.audit.validate(source_label)?;
        config.npm.validate(source_label)?;
        Ok((config, warnings))
    }

    /// Parse config TOML content for a decision to write to the repository,
    /// where a mistake in `[automation]` must not be read as either answer.
    ///
    /// An unknown key inside `[automation]`, which the lenient parse only
    /// warns about, is an error here: a misspelled opt-in must not silently
    /// read as `false`. Other warnings are returned as usual.
    pub fn parse_for_automation(
        content: &str,
        source_label: &str,
    ) -> Result<(Self, Vec<String>), String> {
        let raw: toml::Value = toml::from_str(content)
            .map_err(|e| format!("Invalid TOML in config file {}:\n  {}", source_label, e))?;
        if let Some(problem) = automation_warnings(&raw, source_label).into_iter().next() {
            return Err(problem);
        }
        Self::parse_with_warnings(content, source_label)
    }

    /// Return the canonical schema as a TOML string.
    ///
    /// Used by `--show-config` to help users understand the expected format.
    pub fn schema_toml() -> &'static str {
        r#"# upd configuration schema
# File names: .updrc.toml, upd.toml, or .updrc
# Searched from the current directory upward.

# ignore: packages that upd should never update or align (top-level array of
# strings). Names are compared case-insensitively using PEP 503 normalization
# (lowercased; runs of `-`, `_`, and `.` are treated as equivalent).
ignore = []

# include: path glob patterns that add otherwise-unknown files to discovery as
# annotated files (top-level array of strings). A detected manifest type always
# wins, so this never reinterprets files such as Terraform or GitHub Actions.
# Patterns are relative to the scanned directory. `exclude` takes precedence.
include = [
    # "ansible/roles/*/vars/*.yml",
    # "docker-compose.yml",
]

# exclude: path glob patterns dropped during file discovery (top-level array of
# strings). Honored by every subcommand that scans for files (align, update,
# audit). Patterns are matched against the discovered file path; a leading
# `**/` makes them depth-independent. Explicit file-path CLI arguments bypass
# this list.
exclude = [
    # "**/archive/**",
    # "**/vendored/requirements.txt",
]

# pin: packages pinned to a specific version or constraint (top-level table)
[pin]
# example-package = "1.2.3"
# another-package = ">=2.0,<3"

# npm.dist-tags: follow a dist-tag other than `latest` for an npm package.
# upd moves the package to whatever the tag names, prereleases included, and
# reports an error when the package does not publish the tag. ignore and [pin]
# still win. Quote names that contain a dot.
[npm.dist-tags]
# "htmx.org" = "next"

# cooldown: minimum release age before upd will update to a version.
# Accepts durations like "0" (disabled), "72h", "7d", "2w".
[cooldown]
# default = "7d"         # applied to every ecosystem unless overridden below
# strict = true          # hold candidates without provider-recorded publication dates

# Per-ecosystem overrides. A key names a registry (pypi, npm, crates.io,
# go-proxy, rubygems, nuget, gradle, github-releases, terraform, docker) or a
# language, spelled as --lang spells it (python, node, rust, go, ruby, dotnet,
# gradle, actions, pre-commit, mise, github-releases, terraform, docker).
# The language is the narrower key and wins where both are set.
[cooldown.ecosystem]
# npm = "14d"
# pypi = "14d"
# "crates.io" = "3d"
# pre-commit = "30d"     # hooks only, not the Actions pins sharing the registry

# Ecosystem selection uses --lang names. Omitted enable means all; [] means none.
# disable wins over enable. An explicit --lang replaces both lists.
[ecosystems]
# enable = ["python", "rust", "actions"]
# disable = ["node"]

# Preserve concrete == pins during automatic updates and normalization when false.
# Explicit [pin] entries still win. === and prefix ==1.* are unaffected.
[update.pyproject]
exact-pins = true

# normalize: rewrite every registry-backed dependency in a selected
# pyproject.toml section to one clause at the policy-selected release, in full precision.
# Omitted sections preserve their existing operator and constraint shape.
[normalize.pyproject]
# dependencies = "at-least"
# optional-dependencies = "at-least"
# dependency-groups = "exact"

# audit: settings for `upd audit` and `--fix-audit`.
# ignore-advisories accepts an advisory instead of failing on it: it is not
# counted as vulnerable and --fix-audit leaves it alone, but every audit still
# lists it with its reason. `id` is the advisory id or one of its aliases;
# `reason` is required; `expires` (YYYY-MM-DD, the last day it applies) is
# optional, and an expired entry is reported as expired and no longer applies.
# A malformed entry is a configuration error. An entry that matches nothing in
# the audited dependencies is reported so it can be removed.
[audit]
# ignore-advisories = [
#   { id = "RUSTSEC-2026-0543", reason = "chrono has no maintained successor release", expires = "2027-05-31" },
# ]

# automation: opt-in policy for unattended repository writes. Every key is
# disabled when absent or false.
[automation]
# Scheduled security remediation may publish its rolling pull request.
security_remediation = false
# A GitLab organization run may keep a rolling dependency merge request open.
dependency_updates = false
# The organization run may ask GitLab to auto-merge that merge request.
auto_merge = false
# With central consent and auto-merge, lower approvals on the ordinary GitLab MR.
ignore_approvals = false
# The organization run may keep a separate major-upgrade merge request open.
major_mr = false
# The organization run may relock lockfiles in a job without the group token.
lock = false
# Those lock jobs may build Python source distributions (runs build backends).
lock_build = false
"#
    }

    /// Resolve the raw config into a `CooldownPolicy`.
    ///
    /// `cli_override` corresponds to the `--min-age` CLI flag; when set it
    /// becomes the policy's `force_override` and wins over all config values.
    /// `floor` corresponds to `--min-age-floor`: every configured window,
    /// including the zero default of an unconfigured repository, is raised
    /// to at least that duration, and longer windows stay as configured.
    pub fn to_cooldown_policy(
        &self,
        cli_override: Option<&str>,
        floor: Option<&str>,
    ) -> anyhow::Result<crate::cooldown::CooldownPolicy> {
        use crate::cooldown::{CooldownPolicy, parse_duration};

        let default = match self.cooldown.as_ref().and_then(|c| c.default.as_deref()) {
            Some(s) => parse_duration(s)
                .map_err(|e| anyhow::anyhow!("invalid [cooldown] default '{s}': {e}"))?,
            None => chrono::Duration::zero(),
        };

        let mut per_ecosystem = std::collections::HashMap::new();
        if let Some(cc) = self.cooldown.as_ref() {
            for (ecosystem, raw) in &cc.ecosystem {
                let d = parse_duration(raw).map_err(|e| {
                    anyhow::anyhow!("invalid [cooldown.ecosystem.{ecosystem}] '{raw}': {e}")
                })?;
                per_ecosystem.insert(ecosystem.clone(), d);
            }
        }

        let force_override = match cli_override {
            Some(s) => Some(
                parse_duration(s).map_err(|e| anyhow::anyhow!("invalid --min-age '{s}': {e}"))?,
            ),
            None => None,
        };

        let (default, per_ecosystem) = match floor {
            Some(s) => {
                let floor = parse_duration(s)
                    .map_err(|e| anyhow::anyhow!("invalid --min-age-floor '{s}': {e}"))?;
                let per_ecosystem = per_ecosystem
                    .into_iter()
                    .map(|(ecosystem, window)| (ecosystem, window.max(floor)))
                    .collect();
                (default.max(floor), per_ecosystem)
            }
            None => (default, per_ecosystem),
        };

        Ok(CooldownPolicy {
            strict: self.cooldown.as_ref().is_some_and(|c| c.strict),
            default,
            per_ecosystem,
            force_override,
        })
    }

    /// Check if a package should be ignored.
    ///
    /// Comparison is case-insensitive and uses PEP 503 normalization on both
    /// the configured entries and the queried name (lowercased; runs of `-`,
    /// `_`, and `.` collapse to a single `-`). This makes `ignore = ["NumPy"]`
    /// match `numpy` and treats Python's `foo_bar`/`foo.bar`/`foo-bar`
    /// spellings as one package. Normalization is applied uniformly across
    /// ecosystems so the denylist behaves predictably regardless of registry.
    pub fn should_ignore(&self, package: &str) -> bool {
        let target = normalize_package_name(package);
        self.ignore
            .iter()
            .any(|p| normalize_package_name(p) == target)
    }

    /// Get the pinned version for a package (if any).
    ///
    /// Matching is case-insensitive and PEP 503 separator-normalized, identical
    /// to `should_ignore`, so a `flask` pin applies to `Flask` in the manifest.
    /// Surrounding whitespace in the configured value is ignored.
    pub fn get_pinned_version(&self, package: &str) -> Option<&str> {
        // Fast path: exact key hit (the common case).
        if let Some(v) = self.pin.get(package) {
            return Some(v.trim());
        }
        let target = normalize_package_name(package);
        self.pin
            .iter()
            .find(|(k, _)| normalize_package_name(k) == target)
            .map(|(_, v)| v.trim())
    }

    /// The npm dist-tag configured for a package (if any).
    ///
    /// The name has to match exactly: `lodash.merge` and `lodash-merge` are
    /// different packages on npm, so a separator is never folded.
    pub fn npm_dist_tag(&self, package: &str) -> Option<&str> {
        self.npm.dist_tags.get(package).map(String::as_str)
    }

    /// Check if any configuration is present
    pub fn has_config(&self) -> bool {
        !self.ignore.is_empty()
            || !self.include.is_empty()
            || !self.exclude.is_empty()
            || !self.pin.is_empty()
            || !self.npm.dist_tags.is_empty()
            || self.cooldown.is_some()
            || self.automation.security_remediation.is_some()
            || self.automation.dependency_updates.is_some()
            || self.automation.auto_merge.is_some()
            || self.automation.ignore_approvals.is_some()
            || self.automation.major_mr.is_some()
            || self.automation.lock.is_some()
            || self.automation.lock_build.is_some()
            || self.normalize.is_some()
            || !self.audit.ignore_advisories.is_empty()
            || self.update.pyproject.is_some()
            || self.ecosystems.enable.is_some()
            || self.ecosystems.disable.is_some()
    }

    /// Merge another configuration into this one (other takes precedence)
    pub fn merge(&mut self, other: Self) {
        if other.ecosystems.enable.is_some() {
            self.ecosystems.enable = other.ecosystems.enable;
        }
        if other.ecosystems.disable.is_some() {
            self.ecosystems.disable = other.ecosystems.disable;
        }
        if let Some(value) = other.update.pyproject.and_then(|p| p.exact_pins) {
            self.update.pyproject.get_or_insert_default().exact_pins = Some(value);
        }
        // Extend ignore list
        for pkg in other.ignore {
            if !self.ignore.contains(&pkg) {
                self.ignore.push(pkg);
            }
        }
        // Extend include list
        for pattern in other.include {
            if !self.include.contains(&pattern) {
                self.include.push(pattern);
            }
        }
        // Extend exclude list
        for pattern in other.exclude {
            if !self.exclude.contains(&pattern) {
                self.exclude.push(pattern);
            }
        }
        // Override pinned versions
        for (pkg, version) in other.pin {
            self.pin.insert(pkg, version);
        }
        // Override npm dist-tags per package
        self.npm.dist_tags.extend(other.npm.dist_tags);
        // Child cooldown overrides parent entirely when set
        if other.cooldown.is_some() {
            self.cooldown = other.cooldown;
        }
        // Child SHA-pin choice overrides parent only when the child states one
        if other.update_action_shas.is_some() {
            self.update_action_shas = other.update_action_shas;
        }
        // Child automation choices override parent choices only when stated.
        if other.automation.security_remediation.is_some() {
            self.automation.security_remediation = other.automation.security_remediation;
        }
        if other.automation.dependency_updates.is_some() {
            self.automation.dependency_updates = other.automation.dependency_updates;
        }
        if other.automation.auto_merge.is_some() {
            self.automation.auto_merge = other.automation.auto_merge;
        }
        if other.automation.ignore_approvals.is_some() {
            self.automation.ignore_approvals = other.automation.ignore_approvals;
        }
        if other.automation.major_mr.is_some() {
            self.automation.major_mr = other.automation.major_mr;
        }
        if other.automation.lock.is_some() {
            self.automation.lock = other.automation.lock;
        }
        if other.automation.lock_build.is_some() {
            self.automation.lock_build = other.automation.lock_build;
        }
        // An advisory the child accepts replaces the parent's entry for it.
        for entry in other.audit.ignore_advisories {
            match self
                .audit
                .ignore_advisories
                .iter_mut()
                .find(|existing| existing.id.eq_ignore_ascii_case(&entry.id))
            {
                Some(existing) => *existing = entry,
                None => self.audit.ignore_advisories.push(entry),
            }
        }
        if let Some(other_normalize) = other.normalize
            && let Some(other_pyproject) = other_normalize.pyproject
        {
            let normalize = self.normalize.get_or_insert_default();
            let pyproject = normalize.pyproject.get_or_insert_default();
            if other_pyproject.dependencies.is_some() {
                pyproject.dependencies = other_pyproject.dependencies;
            }
            if other_pyproject.optional_dependencies.is_some() {
                pyproject.optional_dependencies = other_pyproject.optional_dependencies;
            }
            if other_pyproject.dependency_groups.is_some() {
                pyproject.dependency_groups = other_pyproject.dependency_groups;
            }
        }
    }

    /// Whether scheduled security remediation is explicitly enabled.
    pub fn security_remediation_enabled(&self) -> bool {
        self.automation.security_remediation.unwrap_or(false)
    }

    /// Whether an organization run may maintain a dependency merge request.
    pub fn dependency_updates_enabled(&self) -> bool {
        self.automation.dependency_updates.unwrap_or(false)
    }

    /// Whether the repository consents to approval overrides on its rolling MR.
    pub fn ignore_approvals_enabled(&self) -> bool {
        self.automation.ignore_approvals.unwrap_or(false)
    }

    /// Whether the repository consents to auto-merge by an organization run.
    pub fn auto_merge_enabled(&self) -> bool {
        self.automation.auto_merge.unwrap_or(false)
    }

    /// Whether the repository consents to a major-upgrade merge request kept
    /// by an organization run.
    pub fn major_mr_enabled(&self) -> bool {
        self.automation.major_mr.unwrap_or(false)
    }

    /// Whether the repository consents to an organization run relocking it
    /// in a job without the group token.
    pub fn lock_enabled(&self) -> bool {
        self.automation.lock.unwrap_or(false)
    }

    /// Whether those lock jobs may build Python source distributions.
    pub fn lock_build_enabled(&self) -> bool {
        self.automation.lock_build.unwrap_or(false)
    }
}

/// Configuration file names in discovery order; in each directory the first
/// that exists is the configuration.
pub const CONFIG_FILE_NAMES: [&str; 3] = [".updrc.toml", "upd.toml", ".updrc"];

/// Warnings for `[automation]` keys the schema does not define.
fn automation_warnings(raw: &toml::Value, source_label: &str) -> Vec<String> {
    let Some(automation) = raw.get("automation") else {
        return Vec::new();
    };
    let Some(table) = automation.as_table() else {
        // The typed parse rejects a non-table `automation` with its own error.
        return Vec::new();
    };
    table
        .keys()
        .filter(|key| !AUTOMATION_KEYS.contains(&key.as_str()))
        .map(|key| {
            format!(
                "unknown key `{}` in [automation] in config file {}; valid keys are: {}. \
                 Run `upd --show-config` for the expected schema.",
                key,
                source_label,
                AUTOMATION_KEYS.join(", ")
            )
        })
        .collect()
}

/// Normalize a package name to PEP 503 canonical form for ignore comparison.
///
/// Lowercases the name and collapses any run of `-`, `_`, or `.` into a single
/// `-`. Applied to both sides of an ignore-list comparison so spellings that
/// differ only in case or separator are treated as the same package.
pub(crate) fn normalize_package_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_separator = false;
    for ch in name.chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !prev_separator {
                out.push('-');
                prev_separator = true;
            }
        } else {
            out.extend(ch.to_lowercase());
            prev_separator = false;
        }
    }
    out
}

/// Render the resolved cooldown for human display in `--show-config`.
pub fn render_cooldown_for_show_config(policy: &crate::cooldown::CooldownPolicy) -> String {
    fn fmt_dur(d: chrono::Duration) -> String {
        let secs = d.num_seconds();
        if secs == 0 {
            return "disabled".to_string();
        }
        let days = d.num_days();
        if days * 86_400 == secs {
            return format!("{days}d");
        }
        let hours = d.num_hours();
        if hours * 3600 == secs {
            return format!("{hours}h");
        }
        let minutes = d.num_minutes();
        if minutes * 60 == secs {
            return format!("{minutes}m");
        }
        format!("{secs}s")
    }

    let mut out = String::from("cooldown:\n");
    out.push_str(&format!("  strict: {}\n", policy.strict));
    if let Some(d) = policy.force_override {
        out.push_str(&format!("  (--min-age override active: {})\n", fmt_dur(d)));
    }
    out.push_str(&format!("  default: {}\n", fmt_dur(policy.default)));
    if policy.per_ecosystem.is_empty() {
        out.push_str("  ecosystem: (no overrides)\n");
    } else {
        out.push_str("  ecosystem:\n");
        let mut entries: Vec<_> = policy.per_ecosystem.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        for (name, dur) in entries {
            out.push_str(&format!("    {name}: {}\n", fmt_dur(*dur)));
        }
    }
    out
}

/// The settings a run will actually use, resolved from the config file plus the
/// command line.
///
/// `--show-config` answers "what will upd do here", so it reports resolved
/// values rather than the file's raw contents: `update_action_shas` folds in the
/// command line and the built-in default, and the cooldown policy folds in
/// `--min-age`.
pub struct EffectiveConfig<'a> {
    /// The config file that was loaded, or `None` when no file was found and
    /// built-in defaults are in force.
    pub source: Option<&'a Path>,
    /// True when the source came from `--config` rather than from discovery.
    pub explicit: bool,
    pub config: &'a UpdConfig,
    pub cooldown: &'a crate::cooldown::CooldownPolicy,
    /// Resolved value of `update_action_shas` after command line, config file
    /// and built-in default.
    pub update_action_shas: bool,
}

impl EffectiveConfig<'_> {
    /// Render the resolved settings for human display.
    ///
    /// Every list is shown even when empty: "ignore: (none)" tells the reader
    /// that nothing is ignored, whereas an omitted section leaves them unable to
    /// distinguish "nothing configured" from "this tool does not report it",
    /// which is the confusion this command exists to remove.
    pub fn render_text(&self) -> String {
        let mut out = String::new();

        match self.source {
            Some(path) => {
                let origin = if self.explicit {
                    " (from --config)"
                } else {
                    " (discovered)"
                };
                out.push_str(&format!(
                    "config file: {}{}\n",
                    crate::path_display::display_path(path),
                    origin
                ));
            }
            None => out.push_str("config file: (none found; built-in defaults)\n"),
        }

        out.push_str(&format!(
            "update.pyproject.exact-pins: {}\n",
            self.config.update_exact_pins()
        ));
        out.push_str(&format!(
            "ecosystems.enable: {}\n",
            self.config
                .ecosystems
                .enable
                .as_ref()
                .map(|v| format!("{v:?}"))
                .unwrap_or_else(|| "(all)".into())
        ));
        out.push_str(&format!(
            "ecosystems.disable: {:?}\n",
            self.config
                .ecosystems
                .disable
                .as_deref()
                .unwrap_or_default()
        ));
        out.push_str(&render_list("ignore", &self.config.ignore));
        out.push_str(&render_list("include", &self.config.include));
        out.push_str(&render_list("exclude", &self.config.exclude));

        out.push_str(&render_map("pin", &self.config.pin));
        out.push_str(&render_map("npm.dist-tags", &self.config.npm.dist_tags));

        out.push_str(&format!(
            "update_action_shas: {}\n",
            self.update_action_shas
        ));
        match self.config.normalize.and_then(|n| n.pyproject) {
            None => out.push_str("normalize: (off)\n"),
            Some(pyproject) => {
                out.push_str("normalize:\n  pyproject:\n");
                for (section, operator) in pyproject.entries() {
                    let shown = operator.map_or("(as written)", SpecifierOperator::name);
                    out.push_str(&format!("    {section}: {shown}\n"));
                }
            }
        }
        if self.config.audit.ignore_advisories.is_empty() {
            out.push_str("audit.ignore-advisories: (none)\n");
        } else {
            out.push_str("audit.ignore-advisories:\n");
            for entry in &self.config.audit.ignore_advisories {
                let expires = entry
                    .expires
                    .map_or("never".to_string(), |date| date.to_string());
                out.push_str(&format!(
                    "  {} (expires {expires}): {}\n",
                    entry.id, entry.reason
                ));
            }
        }
        out.push_str("automation:\n");
        out.push_str(&format!(
            "  security_remediation: {}\n",
            self.config.security_remediation_enabled()
        ));
        out.push_str(&format!(
            "  dependency_updates: {}\n",
            self.config.dependency_updates_enabled()
        ));
        out.push_str(&format!(
            "  auto_merge: {}\n",
            self.config.auto_merge_enabled()
        ));
        out.push_str(&format!(
            "  ignore_approvals: {}\n",
            self.config.ignore_approvals_enabled()
        ));
        out.push_str(&format!("  major_mr: {}\n", self.config.major_mr_enabled()));
        out.push_str(&format!("  lock: {}\n", self.config.lock_enabled()));
        out.push_str(&format!(
            "  lock_build: {}\n",
            self.config.lock_build_enabled()
        ));
        out.push_str(&render_cooldown_for_show_config(self.cooldown));

        out
    }

    /// Render the resolved settings as JSON for machine consumers.
    pub fn to_json(&self) -> serde_json::Value {
        let mut ecosystem = serde_json::Map::new();
        let mut cooldown_entries: Vec<_> = self.cooldown.per_ecosystem.iter().collect();
        cooldown_entries.sort_by(|a, b| a.0.cmp(b.0));
        for (name, duration) in cooldown_entries {
            ecosystem.insert(
                name.clone(),
                serde_json::Value::from(duration.num_seconds()),
            );
        }

        serde_json::json!({
            "config_file": self.source.map(crate::path_display::display_path),
            "config_file_explicit": self.explicit,
            "update": {"pyproject": {"exact-pins": self.config.update_exact_pins()}},
            "ecosystems": {"enable": self.config.ecosystems.enable, "disable": self.config.ecosystems.disable},
            "ignore": self.config.ignore,
            "include": self.config.include,
            "exclude": self.config.exclude,
            "pin": sorted(&self.config.pin),
            "npm": {"dist-tags": sorted(&self.config.npm.dist_tags)},
            "update_action_shas": self.update_action_shas,
            "normalize": self.config.normalize.and_then(|n| n.pyproject).map(|pyproject| {
                let mut sections = serde_json::Map::new();
                for (section, operator) in pyproject.entries() {
                    sections.insert(
                        section.to_string(),
                        operator.map_or(serde_json::Value::Null, |op| {
                            serde_json::Value::String(op.name().to_string())
                        }),
                    );
                }
                serde_json::json!({ "pyproject": sections })
            }),
            "audit": {
                "ignore-advisories": self.config.audit.ignore_advisories.iter().map(|entry| {
                    serde_json::json!({
                        "id": entry.id,
                        "reason": entry.reason,
                        "expires": entry.expires.map(|date| date.to_string()),
                    })
                }).collect::<Vec<_>>(),
            },
            "automation": {
                "security_remediation": self.config.security_remediation_enabled(),
                "dependency_updates": self.config.dependency_updates_enabled(),
                "auto_merge": self.config.auto_merge_enabled(),
                "ignore_approvals": self.config.ignore_approvals_enabled(),
                "major_mr": self.config.major_mr_enabled(),
                "lock": self.config.lock_enabled(),
                "lock_build": self.config.lock_build_enabled(),
            },
            "cooldown": {
                "strict": self.cooldown.strict,
                "default_seconds": self.cooldown.default.num_seconds(),
                "min_age_override_seconds": self.cooldown
                    .force_override
                    .map(|d| d.num_seconds()),
                "ecosystem_seconds": ecosystem,
            },
        })
    }
}

/// A package map in name order, so two runs print it identically.
fn sorted(map: &HashMap<String, String>) -> std::collections::BTreeMap<&str, &str> {
    map.iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

/// Render one package map, naming emptiness explicitly rather than omitting it.
fn render_map(label: &str, map: &HashMap<String, String>) -> String {
    if map.is_empty() {
        return format!("{label}: (none)\n");
    }
    let mut out = format!("{label}:\n");
    for (name, value) in sorted(map) {
        out.push_str(&format!("  {name} = {value}\n"));
    }
    out
}

/// Render one named list, naming emptiness explicitly rather than omitting it.
fn render_list(label: &str, values: &[String]) -> String {
    if values.is_empty() {
        return format!("{label}: (none)\n");
    }
    let mut out = format!("{label}:\n");
    for value in values {
        out.push_str(&format!("  {value}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn parse_audit(toml: &str) -> Result<UpdConfig, String> {
        UpdConfig::parse_with_warnings(toml, "test.toml").map(|(config, _)| config)
    }

    #[test]
    fn npm_dist_tags_parse_and_match_the_exact_npm_name() {
        let config = parse_audit(
            "[npm.dist-tags]\n\"htmx.org\" = \"next\"\nreact = \"0.14-stable\"\nangular = \"v19-lts\"\n",
        )
        .unwrap();
        assert_eq!(config.npm_dist_tag("htmx.org"), Some("next"));
        assert_eq!(config.npm_dist_tag("htmx-org"), None);
        assert_eq!(config.npm_dist_tag("react"), Some("0.14-stable"));
        assert_eq!(config.npm_dist_tag("angular"), Some("v19-lts"));
        assert_eq!(config.npm_dist_tag("vue"), None);
        assert!(config.has_config());
    }

    #[test]
    fn npm_dist_tags_refuses_an_unquoted_dotted_name_by_naming_the_fix() {
        let error = parse_audit("[npm.dist-tags]\nhtmx.org = \"next\"\n").unwrap_err();
        assert!(error.contains("\"htmx.org\" = \"next\""), "{error}");
    }

    #[test]
    fn npm_dist_tags_refuses_values_that_cannot_be_tags() {
        for (value, expected) in [
            ("4.0.0", "use [pin]"),
            ("^4", "use [pin]"),
            ("", "not a dist-tag name"),
            ("ne xt", "not a dist-tag name"),
            ("a/b", "not a dist-tag name"),
        ] {
            let error = parse_audit(&format!("[npm.dist-tags]\nvue = \"{value}\"\n")).unwrap_err();
            assert!(error.contains(expected), "{value}: {error}");
        }
        assert!(parse_audit("[npm]\ndist_tags = {}\n").is_err());
    }

    #[test]
    fn npm_dist_tags_merge_per_package_and_show_in_config() {
        let mut config =
            parse_audit("[npm.dist-tags]\nvue = \"beta\"\nreact = \"next\"\n").unwrap();
        config.merge(parse_audit("[npm.dist-tags]\nreact = \"canary\"\n").unwrap());
        assert_eq!(config.npm_dist_tag("vue"), Some("beta"));
        assert_eq!(config.npm_dist_tag("react"), Some("canary"));

        let cooldown = config.to_cooldown_policy(None, None).unwrap();
        let effective = EffectiveConfig {
            source: None,
            explicit: false,
            config: &config,
            cooldown: &cooldown,
            update_action_shas: true,
        };
        assert!(
            effective
                .render_text()
                .contains("npm.dist-tags:\n  react = canary\n  vue = beta\n")
        );
        assert_eq!(
            effective.to_json()["npm"]["dist-tags"],
            serde_json::json!({"react": "canary", "vue": "beta"})
        );
    }

    #[test]
    fn ignore_advisories_parses_reason_and_either_date_form() {
        let config = parse_audit(
            r#"
[audit]
ignore-advisories = [
  { id = "RUSTSEC-2026-0543", reason = "no successor", expires = "2027-05-31" },
  { id = "GHSA-aaaa-bbbb-cccc", reason = "not reachable", expires = 2027-06-30 },
  { id = "CVE-2026-1", reason = "accepted" },
]
"#,
        )
        .unwrap();
        let entries = &config.audit.ignore_advisories;
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[0].expires,
            chrono::NaiveDate::from_ymd_opt(2027, 5, 31)
        );
        assert_eq!(
            entries[1].expires,
            chrono::NaiveDate::from_ymd_opt(2027, 6, 30)
        );
        assert_eq!(entries[2].expires, None);
    }

    #[test]
    fn a_child_suppression_replaces_the_parents_entry_for_the_same_advisory() {
        let mut parent = parse_audit(
            "[audit]\nignore-advisories = [{ id = \"RUSTSEC-1\", reason = \"old\" }, { id = \"RUSTSEC-2\", reason = \"keep\" }]\n",
        )
        .unwrap();
        let child = parse_audit(
            "[audit]\nignore-advisories = [{ id = \"rustsec-1\", reason = \"new\" }]\n",
        )
        .unwrap();
        parent.merge(child);
        let entries = &parent.audit.ignore_advisories;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].reason, "new");
        assert_eq!(entries[1].reason, "keep");
    }

    #[test]
    fn ignore_advisories_rejects_what_it_cannot_honor() {
        for bad in [
            r#"{ id = "RUSTSEC-1" }"#,
            r#"{ id = "RUSTSEC-1", reason = "" }"#,
            r#"{ id = "RUSTSEC-1", reason = "   " }"#,
            r#"{ id = "", reason = "x" }"#,
            r#"{ id = "RUSTSEC-*", reason = "x" }"#,
            r#"{ id = "A B", reason = "x" }"#,
            r#"{ id = "RUSTSEC-1", reason = "x", expires = "soon" }"#,
            r#"{ id = "RUSTSEC-1", reason = "x", expires = "2027-5-1" }"#,
            r#"{ id = "RUSTSEC-1", reason = "x", expires = "+2999-1-01" }"#,
            r#"{ id = "RUSTSEC-1", reason = "x", expires = "2999- 1-01" }"#,
            r#"{ id = "RUSTSEC-1", reason = "x", expires = "+10000-01-01" }"#,
            r#"{ id = "RUSTSEC-1", reason = "x", expiry = "2027-05-01" }"#,
        ] {
            let toml = format!("[audit]\nignore-advisories = [{bad}]\n");
            assert!(parse_audit(&toml).is_err(), "must reject {bad}");
        }
        let duplicate = r#"[audit]
ignore-advisories = [{ id = "RUSTSEC-1", reason = "a" }, { id = "rustsec-1", reason = "b" }]
"#;
        assert!(
            parse_audit(duplicate)
                .unwrap_err()
                .contains("listed more than once")
        );
    }

    #[test]
    fn test_load_config_from_toml() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join(".updrc.toml");

        let content = r#"
ignore = ["legacy-package", "old-lib"]

[pin]
requests = "2.28.0"
django = ">=3.2,<4"
"#;
        fs::write(&config_path, content).unwrap();

        let config = UpdConfig::load_from_path(&config_path).unwrap();

        assert_eq!(config.ignore.len(), 2);
        assert!(config.ignore.contains(&"legacy-package".to_string()));
        assert!(config.ignore.contains(&"old-lib".to_string()));

        assert_eq!(config.pin.len(), 2);
        assert_eq!(config.pin.get("requests"), Some(&"2.28.0".to_string()));
        assert_eq!(config.pin.get("django"), Some(&">=3.2,<4".to_string()));
    }

    #[test]
    fn test_should_ignore() {
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["pkg-a".to_string(), "pkg-b".to_string()],
            pin: HashMap::new(),
            cooldown: None,
            ..Default::default()
        };

        assert!(config.should_ignore("pkg-a"));
        assert!(config.should_ignore("pkg-b"));
        assert!(!config.should_ignore("pkg-c"));
    }

    #[test]
    fn test_should_ignore_is_case_insensitive_and_pep503_normalized() {
        let config = UpdConfig {
            ignore: vec!["NumPy".to_string(), "foo.bar".to_string()],
            ..Default::default()
        };

        // Case-insensitive (the primary motivating case).
        assert!(config.should_ignore("numpy"));
        assert!(config.should_ignore("NUMPY"));

        // PEP 503 separators: `-`, `_`, `.` are equivalent.
        assert!(config.should_ignore("foo_bar"));
        assert!(config.should_ignore("foo-bar"));
        assert!(config.should_ignore("FOO.BAR"));

        // Distinct names still differ.
        assert!(!config.should_ignore("numpyy"));
        assert!(!config.should_ignore("foobar"));
    }

    #[test]
    fn test_get_pinned_version_is_case_insensitive_and_pep503_normalized() {
        let mut pin = std::collections::HashMap::new();
        pin.insert("flask".to_string(), "2.3.0".to_string());
        pin.insert("foo.bar".to_string(), "1.0.0".to_string());
        let config = UpdConfig {
            pin,
            ..Default::default()
        };

        // Case-insensitive: a `flask` pin must apply to `Flask` in the manifest.
        assert_eq!(config.get_pinned_version("Flask"), Some("2.3.0"));
        assert_eq!(config.get_pinned_version("FLASK"), Some("2.3.0"));
        // PEP 503 separator equivalence, matching `should_ignore`.
        assert_eq!(config.get_pinned_version("foo_bar"), Some("1.0.0"));
        assert_eq!(config.get_pinned_version("FOO-BAR"), Some("1.0.0"));
        // Distinct names still miss.
        assert_eq!(config.get_pinned_version("flasky"), None);
    }

    #[test]
    fn test_normalize_package_name_collapses_separator_runs() {
        assert_eq!(normalize_package_name("Foo__Bar.._Baz"), "foo-bar-baz");
        assert_eq!(normalize_package_name("a-b_c.d"), "a-b-c-d");
        // Non-separator characters (e.g. the `/` in actions) are preserved.
        assert_eq!(
            normalize_package_name("Actions/Checkout"),
            "actions/checkout"
        );
    }

    #[test]
    fn test_exclude_parses_and_is_a_known_key() {
        let content = r#"
exclude = ["**/archive/**", "**/vendored/requirements.txt"]
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(
            warnings.is_empty(),
            "exclude must be a known top-level key (no warning); got: {warnings:?}"
        );
        assert_eq!(config.exclude.len(), 2);
        assert!(config.exclude.contains(&"**/archive/**".to_string()));
    }

    #[test]
    fn test_include_parses_and_is_a_known_key() {
        let content = r#"
include = ["ansible/roles/*/vars/*.yml", "docker-compose.yml"]
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(
            warnings.is_empty(),
            "include must be a known top-level key (no warning); got: {warnings:?}"
        );
        assert_eq!(
            config.include,
            vec![
                "ansible/roles/*/vars/*.yml".to_string(),
                "docker-compose.yml".to_string()
            ]
        );
    }

    #[test]
    fn test_has_config_true_with_only_include() {
        let config = UpdConfig {
            include: vec!["versions.yml".to_string()],
            ..Default::default()
        };
        assert!(config.has_config());
    }

    #[test]
    fn test_merge_extends_include_without_duplicates() {
        let mut base = UpdConfig {
            include: vec!["a.yml".to_string()],
            ..Default::default()
        };
        base.merge(UpdConfig {
            include: vec!["a.yml".to_string(), "b.yml".to_string()],
            ..Default::default()
        });
        assert_eq!(base.include, vec!["a.yml".to_string(), "b.yml".to_string()]);
    }

    #[test]
    fn test_has_config_true_with_only_exclude() {
        let config = UpdConfig {
            exclude: vec!["**/archive/**".to_string()],
            ..Default::default()
        };
        assert!(config.has_config());
    }

    #[test]
    fn test_merge_extends_exclude_without_duplicates() {
        let mut base = UpdConfig {
            exclude: vec!["**/a/**".to_string()],
            ..Default::default()
        };
        let other = UpdConfig {
            exclude: vec!["**/a/**".to_string(), "**/b/**".to_string()],
            ..Default::default()
        };
        base.merge(other);
        assert_eq!(
            base.exclude,
            vec!["**/a/**".to_string(), "**/b/**".to_string()]
        );
    }

    #[test]
    fn test_schema_toml_documents_exclude() {
        let schema = UpdConfig::schema_toml();
        assert!(
            schema.contains("exclude"),
            "schema must document the exclude key: {schema}"
        );
    }

    #[test]
    fn test_schema_toml_documents_include() {
        let schema = UpdConfig::schema_toml();
        assert!(
            schema.contains("include") && schema.contains("docker-compose.yml"),
            "schema must document the include key: {schema}"
        );
    }

    #[test]
    fn test_get_pinned_version() {
        let mut pin = HashMap::new();
        pin.insert("requests".to_string(), "2.28.0".to_string());
        pin.insert("django".to_string(), ">=3.2,<4".to_string());

        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: vec![],
            pin,
            cooldown: None,
            ..Default::default()
        };

        assert_eq!(config.get_pinned_version("requests"), Some("2.28.0"));
        assert_eq!(config.get_pinned_version("django"), Some(">=3.2,<4"));
        assert_eq!(config.get_pinned_version("flask"), None);
    }

    #[test]
    fn test_discover_config_in_current_dir() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join(".updrc.toml");

        let content = r#"
ignore = ["test-pkg"]
"#;
        fs::write(&config_path, content).unwrap();

        let result = UpdConfig::discover(temp_dir.path()).unwrap();
        assert!(result.is_some());
        let (config, path) = result.unwrap();
        assert_eq!(config.ignore.len(), 1);
        assert_eq!(path, config_path);
    }

    #[test]
    fn test_discover_config_in_parent_dir() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join(".updrc.toml");
        let subdir = temp_dir.path().join("subdir");
        fs::create_dir(&subdir).unwrap();

        let content = r#"
ignore = ["parent-pkg"]
"#;
        fs::write(&config_path, content).unwrap();

        let result = UpdConfig::discover(&subdir).unwrap();
        assert!(result.is_some());
        let (config, path) = result.unwrap();
        assert_eq!(config.ignore.len(), 1);
        assert!(config.should_ignore("parent-pkg"));
        assert_eq!(path, config_path);
    }

    #[test]
    fn test_discover_prefers_closer_config() {
        let temp_dir = TempDir::new().unwrap();

        // Parent config
        let parent_config = temp_dir.path().join(".updrc.toml");
        fs::write(&parent_config, "ignore = [\"parent-pkg\"]").unwrap();

        // Child directory with its own config
        let subdir = temp_dir.path().join("subdir");
        fs::create_dir(&subdir).unwrap();
        let child_config = subdir.join(".updrc.toml");
        fs::write(&child_config, "ignore = [\"child-pkg\"]").unwrap();

        let result = UpdConfig::discover(&subdir).unwrap();
        assert!(result.is_some());
        let (config, path) = result.unwrap();
        // Should find the child config, not the parent
        assert!(config.should_ignore("child-pkg"));
        assert!(!config.should_ignore("parent-pkg"));
        assert_eq!(path, child_config);
    }

    #[test]
    fn test_discover_no_config() {
        let temp_dir = TempDir::new().unwrap();
        let result = UpdConfig::discover(temp_dir.path()).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_empty_config() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join(".updrc.toml");

        let content = "";
        fs::write(&config_path, content).unwrap();

        let config = UpdConfig::load_from_path(&config_path).unwrap();
        assert!(config.ignore.is_empty());
        assert!(config.pin.is_empty());
        assert!(!config.has_config());
    }

    #[test]
    fn test_has_config() {
        let empty = UpdConfig::default();
        assert!(!empty.has_config());

        let with_ignore = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["pkg".to_string()],
            pin: HashMap::new(),
            cooldown: None,
            ..Default::default()
        };
        assert!(with_ignore.has_config());

        let mut pin = HashMap::new();
        pin.insert("pkg".to_string(), "1.0".to_string());
        let with_pin = UpdConfig {
            exclude: Vec::new(),
            ignore: vec![],
            pin,
            cooldown: None,
            ..Default::default()
        };
        assert!(with_pin.has_config());
    }

    #[test]
    fn test_merge_configs() {
        let mut base = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["pkg-a".to_string()],
            pin: {
                let mut m = HashMap::new();
                m.insert("requests".to_string(), "2.0.0".to_string());
                m
            },
            cooldown: None,
            ..Default::default()
        };

        let other = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["pkg-b".to_string()],
            pin: {
                let mut m = HashMap::new();
                m.insert("requests".to_string(), "2.28.0".to_string()); // Override
                m.insert("django".to_string(), "3.2".to_string()); // New
                m
            },
            cooldown: None,
            ..Default::default()
        };

        base.merge(other);

        assert_eq!(base.ignore.len(), 2);
        assert!(base.should_ignore("pkg-a"));
        assert!(base.should_ignore("pkg-b"));

        // Other's pin takes precedence
        assert_eq!(base.get_pinned_version("requests"), Some("2.28.0"));
        assert_eq!(base.get_pinned_version("django"), Some("3.2"));
    }

    #[test]
    fn test_upd_toml_alternative_name() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("upd.toml");

        let content = r#"
ignore = ["alt-config-pkg"]
"#;
        fs::write(&config_path, content).unwrap();

        let result = UpdConfig::discover(temp_dir.path()).unwrap();
        assert!(result.is_some());
        let (config, _) = result.unwrap();
        assert!(config.should_ignore("alt-config-pkg"));
    }

    #[test]
    fn test_updrc_without_extension() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join(".updrc");

        let content = r#"
ignore = ["no-ext-pkg"]
"#;
        fs::write(&config_path, content).unwrap();

        let result = UpdConfig::discover(temp_dir.path()).unwrap();
        assert!(result.is_some());
        let (config, _) = result.unwrap();
        assert!(config.should_ignore("no-ext-pkg"));
    }

    // ==================== Integration Tests ====================

    /// Integration test: Config discovery with UpdateOptions
    #[test]
    fn test_config_integration_with_update_options() {
        use crate::updater::UpdateOptions;
        use std::sync::Arc;

        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join(".updrc.toml");

        let content = r#"
ignore = ["legacy-package", "deprecated-lib"]

[pin]
requests = "2.28.0"
flask = "2.0.0"
"#;
        fs::write(&config_path, content).unwrap();

        // Discover and load config
        let result = UpdConfig::discover(temp_dir.path()).unwrap();
        assert!(result.is_some());
        let (config, discovered_path) = result.unwrap();

        // Verify config was discovered from correct location
        assert_eq!(discovered_path, config_path);

        // Create UpdateOptions with config
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));

        // Verify UpdateOptions methods work correctly
        assert!(options.should_ignore("legacy-package"));
        assert!(options.should_ignore("deprecated-lib"));
        assert!(!options.should_ignore("some-other-package"));

        assert_eq!(options.get_pinned_version("requests"), Some("2.28.0"));
        assert_eq!(options.get_pinned_version("flask"), Some("2.0.0"));
        assert_eq!(options.get_pinned_version("django"), None);
    }

    /// Integration test: Config in subdirectory inherits from parent
    #[test]
    fn test_config_subdirectory_discovery_integration() {
        use crate::updater::UpdateOptions;
        use std::sync::Arc;

        let temp_dir = TempDir::new().unwrap();

        // Create parent config
        let parent_config = temp_dir.path().join(".updrc.toml");
        fs::write(
            &parent_config,
            r#"
ignore = ["parent-ignored"]
[pin]
parent-pkg = "1.0.0"
"#,
        )
        .unwrap();

        // Create subdirectory for a hypothetical project
        let project_dir = temp_dir.path().join("my-project");
        fs::create_dir(&project_dir).unwrap();

        // Discover from subdirectory (should find parent config)
        let result = UpdConfig::discover(&project_dir).unwrap();
        assert!(result.is_some());
        let (config, discovered_path) = result.unwrap();

        // Should have found the parent config
        assert_eq!(discovered_path, parent_config);

        // Verify config values
        let options = UpdateOptions::new(false, false).with_config(Arc::new(config));
        assert!(options.should_ignore("parent-ignored"));
        assert_eq!(options.get_pinned_version("parent-pkg"), Some("1.0.0"));
    }

    /// Integration test: Full update cycle with config (using mock updater scenario)
    #[tokio::test]
    async fn test_full_config_workflow_with_requirements() {
        use crate::registry::MockRegistry;
        use crate::updater::{RequirementsUpdater, UpdateOptions, Updater};
        use std::io::Write;
        use std::sync::Arc;
        use tempfile::NamedTempFile;

        // Create requirements file
        let mut req_file = NamedTempFile::new().unwrap();
        writeln!(req_file, "requests>=2.20.0").unwrap();
        writeln!(req_file, "flask>=1.0.0").unwrap();
        writeln!(req_file, "django>=3.0.0").unwrap();
        req_file.flush().unwrap();

        // Create config
        let config = UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["requests".to_string()],
            pin: {
                let mut m = HashMap::new();
                m.insert("flask".to_string(), "2.0.0".to_string());
                m
            },
            cooldown: None,
            ..Default::default()
        };

        // Create mock registry
        let registry = MockRegistry::new("pypi")
            .with_version("requests", "2.31.0")
            .with_version("flask", "3.0.0")
            .with_version("django", "4.2.0");

        // Create updater with config
        let updater = RequirementsUpdater::new();
        let options = UpdateOptions::new(true, false).with_config(Arc::new(config));

        let result = updater
            .update(req_file.path(), &registry, options)
            .await
            .unwrap();

        // Verify results:
        // - requests should be ignored
        // - flask should be pinned to 2.0.0
        // - django should be updated to 4.2.0

        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].0, "requests");

        assert_eq!(result.pinned.len(), 1);
        assert_eq!(result.pinned[0].0, "flask");
        assert_eq!(result.pinned[0].2, "2.0.0"); // New version is pinned version

        assert_eq!(result.updated.len(), 1);

        // Verify contents by checking all updated packages
        let updated_names: Vec<&str> = result
            .updated
            .iter()
            .map(|(n, _, _, _)| n.as_str())
            .collect();
        assert!(updated_names.contains(&"django"));
        assert!(!updated_names.contains(&"flask"));
    }

    /// Integration test: Config with all supported file types
    #[tokio::test]
    async fn test_config_applies_to_multiple_file_types() {
        use crate::registry::MockRegistry;
        use crate::updater::{
            CargoTomlUpdater, PackageJsonUpdater, RequirementsUpdater, UpdateOptions, Updater,
        };
        use std::io::Write;
        use std::sync::Arc;
        use tempfile::NamedTempFile;

        // Shared config
        let config = Arc::new(UpdConfig {
            exclude: Vec::new(),
            ignore: vec!["ignored-pkg".to_string()],
            pin: {
                let mut m = HashMap::new();
                m.insert("pinned-pkg".to_string(), "1.5.0".to_string());
                m
            },
            cooldown: None,
            ..Default::default()
        });

        // Test Requirements
        // RequirementsUpdater: pinned packages appear only in pinned
        {
            let mut file = NamedTempFile::new().unwrap();
            writeln!(file, "ignored-pkg>=1.0.0").unwrap();
            writeln!(file, "pinned-pkg>=1.0.0").unwrap();
            writeln!(file, "other-pkg>=1.0.0").unwrap();
            file.flush().unwrap();

            let registry = MockRegistry::new("pypi")
                .with_version("ignored-pkg", "2.0.0")
                .with_version("pinned-pkg", "2.0.0")
                .with_version("other-pkg", "2.0.0");

            let updater = RequirementsUpdater::new();
            let options = UpdateOptions::new(true, false).with_config(Arc::clone(&config));
            let result = updater
                .update(file.path(), &registry, options)
                .await
                .unwrap();

            assert_eq!(result.ignored.len(), 1);
            assert_eq!(result.pinned.len(), 1);
            assert_eq!(result.updated.len(), 1); // other-pkg only
        }

        // Test package.json
        // PackageJsonUpdater: pinned packages appear ONLY in pinned
        {
            let mut file = NamedTempFile::new().unwrap();
            write!(
                file,
                r#"{{
  "dependencies": {{
    "ignored-pkg": "^1.0.0",
    "pinned-pkg": "^1.0.0",
    "other-pkg": "^1.0.0"
  }}
}}"#
            )
            .unwrap();
            file.flush().unwrap();

            let registry = MockRegistry::new("npm")
                .with_version("ignored-pkg", "2.0.0")
                .with_version("pinned-pkg", "2.0.0")
                .with_version("other-pkg", "2.0.0");

            let updater = PackageJsonUpdater::new();
            let options = UpdateOptions::new(true, false).with_config(Arc::clone(&config));
            let result = updater
                .update(file.path(), &registry, options)
                .await
                .unwrap();

            assert_eq!(result.ignored.len(), 1);
            assert_eq!(result.pinned.len(), 1);
            // PackageJsonUpdater counts pinned packages only in pinned, not updated
            assert_eq!(result.updated.len(), 1); // only other-pkg
        }

        // Test Cargo.toml
        // CargoTomlUpdater: pinned packages appear ONLY in pinned
        {
            let mut file = NamedTempFile::new().unwrap();
            write!(
                file,
                r#"[package]
name = "test"
version = "0.1.0"

[dependencies]
ignored-pkg = "1.0"
pinned-pkg = "1.0"
other-pkg = "1.0"
"#
            )
            .unwrap();
            file.flush().unwrap();

            let registry = MockRegistry::new("crates-io")
                .with_version("ignored-pkg", "2.0.0")
                .with_version("pinned-pkg", "2.0.0")
                .with_version("other-pkg", "2.0.0");

            let updater = CargoTomlUpdater::new();
            let options = UpdateOptions::new(true, false).with_config(Arc::clone(&config));
            let result = updater
                .update(file.path(), &registry, options)
                .await
                .unwrap();

            assert_eq!(result.ignored.len(), 1);
            assert_eq!(result.pinned.len(), 1);
            // CargoTomlUpdater counts pinned packages only in pinned, not updated
            assert_eq!(result.updated.len(), 1); // only other-pkg
        }
    }

    // ==================== Unknown Key / Schema Validation Tests ====================

    #[test]
    fn test_valid_config_parses_cleanly_no_warnings() {
        // Regression guard: a fully-valid config produces zero warnings.
        let content = r#"
ignore = ["legacy-package", "old-lib"]

[pin]
requests = "2.28.0"
django = ">=3.2,<4"
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(
            warnings.is_empty(),
            "no warnings expected for valid config; got: {warnings:?}"
        );
        assert_eq!(config.ignore.len(), 2);
        assert_eq!(config.pin.len(), 2);
    }

    #[test]
    fn test_update_action_shas_key_parses_without_warning() {
        let content = r#"
update_action_shas = true
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(
            warnings.is_empty(),
            "update_action_shas is a known key; got: {warnings:?}"
        );
        assert_eq!(config.update_action_shas, Some(true));
    }

    #[test]
    fn approval_consent_defaults_off_and_merges_explicit_values() {
        let (mut config, _) = UpdConfig::parse_with_warnings("", "t").unwrap();
        assert!(!config.ignore_approvals_enabled());
        for enabled in [true, false] {
            let (child, warnings) = UpdConfig::parse_with_warnings(
                &format!("[automation]\nignore_approvals = {enabled}\n"),
                "t",
            )
            .unwrap();
            assert!(warnings.is_empty());
            assert!(child.has_config());
            config.merge(child);
            assert_eq!(config.ignore_approvals_enabled(), enabled);
        }
        assert!(
            UpdConfig::parse_with_warnings("[automation]\nignore_approvals = \"true\"\n", "t")
                .is_err()
        );
    }

    #[test]
    fn test_security_remediation_is_explicit_and_disabled_by_default() {
        let (absent, warnings) =
            UpdConfig::parse_with_warnings("ignore = []", "test.toml").unwrap();
        assert!(warnings.is_empty());
        assert_eq!(absent.automation.security_remediation, None);
        assert!(!absent.security_remediation_enabled());

        let content = "[automation]\nsecurity_remediation = true\n";
        let (enabled, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(warnings.is_empty());
        assert_eq!(enabled.automation.security_remediation, Some(true));
        assert!(enabled.security_remediation_enabled());
        assert!(enabled.has_config());
    }

    #[test]
    fn test_merge_security_remediation_only_when_child_states_one() {
        let mut base = UpdConfig {
            automation: AutomationConfig {
                security_remediation: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        base.merge(UpdConfig::default());
        assert!(base.security_remediation_enabled());

        base.merge(UpdConfig {
            automation: AutomationConfig {
                security_remediation: Some(false),
                ..Default::default()
            },
            ..Default::default()
        });
        assert!(!base.security_remediation_enabled());
    }

    #[test]
    fn test_unknown_automation_key_warns_without_dropping_known_policy() {
        let content = r#"
[automation]
security_remediation = true
security_remedation = false
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(config.security_remediation_enabled());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("security_remedation"));
        assert!(warnings[0].contains("[automation]"));
    }

    #[test]
    fn test_organization_automation_keys_are_explicit_and_disabled_by_default() {
        let (absent, _) = UpdConfig::parse_with_warnings("ignore = []", "test.toml").unwrap();
        assert!(!absent.dependency_updates_enabled());
        assert!(!absent.auto_merge_enabled());

        let content = "[automation]\ndependency_updates = true\nauto_merge = true\n";
        let (enabled, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(enabled.dependency_updates_enabled());
        assert!(enabled.auto_merge_enabled());
        assert!(!enabled.security_remediation_enabled());
        assert!(enabled.has_config());

        let mut merged = enabled.clone();
        merged.merge(UpdConfig::default());
        assert!(merged.dependency_updates_enabled() && merged.auto_merge_enabled());
        merged.merge(
            UpdConfig::parse_with_warnings("[automation]\nauto_merge = false\n", "t")
                .unwrap()
                .0,
        );
        assert!(merged.dependency_updates_enabled());
        assert!(!merged.auto_merge_enabled());
    }

    #[test]
    fn test_major_mr_is_an_explicit_automation_key_merged_like_the_others() {
        let (absent, _) = UpdConfig::parse_with_warnings("ignore = []", "test.toml").unwrap();
        assert!(!absent.major_mr_enabled());

        let content = "[automation]\ndependency_updates = true\nmajor_mr = true\n";
        let (enabled, warnings) = UpdConfig::parse_for_automation(content, "test.toml").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(enabled.major_mr_enabled());
        assert!(!enabled.auto_merge_enabled());
        let (only, _) =
            UpdConfig::parse_with_warnings("[automation]\nmajor_mr = true\n", "t").unwrap();
        assert!(only.has_config());

        let mut merged = enabled.clone();
        merged.merge(UpdConfig::default());
        assert!(merged.major_mr_enabled());
        merged.merge(
            UpdConfig::parse_with_warnings("[automation]\nmajor_mr = false\n", "t")
                .unwrap()
                .0,
        );
        assert!(merged.dependency_updates_enabled() && !merged.major_mr_enabled());

        // Anywhere but [automation] it is not a key upd knows.
        let elsewhere = "major_mr = true\n[automation]\ndependency_updates = true\n";
        let (config, warnings) = UpdConfig::parse_for_automation(elsewhere, "t").unwrap();
        assert!(!config.major_mr_enabled());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            UpdConfig::parse_for_automation("[automation]\nmajor_mr = \"yes\"\n", "t").is_err()
        );
    }

    #[test]
    fn test_lock_and_lock_build_are_explicit_automation_keys_merged_like_the_others() {
        let (absent, _) = UpdConfig::parse_with_warnings("ignore = []", "test.toml").unwrap();
        assert!(!absent.lock_enabled() && !absent.lock_build_enabled());

        let content = "[automation]\ndependency_updates = true\nlock = true\n";
        let (lock, warnings) = UpdConfig::parse_for_automation(content, "test.toml").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(lock.lock_enabled() && !lock.lock_build_enabled());
        for key in ["lock", "lock_build"] {
            let (only, _) =
                UpdConfig::parse_with_warnings(&format!("[automation]\n{key} = true\n"), "t")
                    .unwrap();
            assert!(only.has_config(), "{key}");
        }

        let mut merged = lock.clone();
        merged.merge(
            UpdConfig::parse_with_warnings("[automation]\nlock_build = true\n", "t")
                .unwrap()
                .0,
        );
        assert!(merged.lock_enabled() && merged.lock_build_enabled());
        merged.merge(
            UpdConfig::parse_with_warnings("[automation]\nlock = false\n", "t")
                .unwrap()
                .0,
        );
        assert!(!merged.lock_enabled() && merged.lock_build_enabled());

        let elsewhere = "lock = true\n[automation]\ndependency_updates = true\n";
        let (config, warnings) = UpdConfig::parse_for_automation(elsewhere, "t").unwrap();
        assert!(!config.lock_enabled());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(UpdConfig::parse_for_automation("[automation]\nlock_build = 1\n", "t").is_err());

        let shown = UpdConfig::schema_toml();
        assert!(shown.contains("\nlock = false\n") && shown.contains("\nlock_build = false\n"));
    }

    #[test]
    fn test_automation_parse_refuses_what_the_lenient_parse_warns_about() {
        let typo = "[automation]\ndependecy_updates = true\n";
        let (lenient, warnings) = UpdConfig::parse_with_warnings(typo, "test.toml").unwrap();
        assert!(!lenient.dependency_updates_enabled());
        assert_eq!(warnings.len(), 1);

        let error = UpdConfig::parse_for_automation(typo, "test.toml").unwrap_err();
        assert!(error.contains("dependecy_updates"), "{error}");
        assert!(error.contains("dependency_updates"), "{error}");

        let wrong_type = "[automation]\ndependency_updates = \"true\"\n";
        assert!(UpdConfig::parse_for_automation(wrong_type, "test.toml").is_err());

        let elsewhere = "unknown_top = 1\n[automation]\ndependency_updates = true\n";
        let (config, warnings) = UpdConfig::parse_for_automation(elsewhere, "test.toml").unwrap();
        assert!(config.dependency_updates_enabled());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("unknown_top"));
    }

    #[test]
    fn test_security_remediation_rejects_non_boolean_values() {
        let result = UpdConfig::parse_with_warnings(
            "[automation]\nsecurity_remediation = \"yes\"\n",
            "test.toml",
        );
        let error = result.expect_err("a string must not enable write automation");
        assert!(error.contains("Invalid TOML"));
        assert!(error.contains("security_remediation"));
    }

    /// Absent and `false` are different answers: absent leaves the built-in
    /// default in place, `false` overrides a parent config that turned it on.
    #[test]
    fn test_update_action_shas_absent_is_not_false() {
        let (absent, _) = UpdConfig::parse_with_warnings("ignore = []", "test.toml").unwrap();
        assert_eq!(absent.update_action_shas, None);

        let (explicit, _) =
            UpdConfig::parse_with_warnings("update_action_shas = false", "test.toml").unwrap();
        assert_eq!(explicit.update_action_shas, Some(false));
    }

    #[test]
    fn test_merge_update_action_shas_only_when_child_states_one() {
        let mut base = UpdConfig {
            update_action_shas: Some(true),
            ..Default::default()
        };
        base.merge(UpdConfig::default());
        assert_eq!(
            base.update_action_shas,
            Some(true),
            "a child that says nothing must not silently disable the parent's choice"
        );

        base.merge(UpdConfig {
            update_action_shas: Some(false),
            ..Default::default()
        });
        assert_eq!(base.update_action_shas, Some(false));
    }

    #[test]
    fn normalize_pyproject_is_opt_in_and_section_specific() {
        let content = r#"
[normalize.pyproject]
dependencies = "at-least"
optional-dependencies = "at-most"
dependency-groups = "exact"
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let policy = config.normalize.unwrap().pyproject.unwrap();
        assert_eq!(policy.dependencies, Some(SpecifierOperator::AtLeast));
        assert_eq!(
            policy.optional_dependencies,
            Some(SpecifierOperator::AtMost)
        );
        assert_eq!(policy.dependency_groups, Some(SpecifierOperator::Exact));

        let (absent, _) = UpdConfig::parse_with_warnings("ignore = []", "test.toml").unwrap();
        assert!(absent.normalize.is_none());
    }

    #[test]
    fn normalize_rejects_operator_punctuation_and_unknown_sections() {
        let operator_error = UpdConfig::parse_with_warnings(
            "[normalize.pyproject]\ndependencies = \"==\"",
            "test.toml",
        )
        .unwrap_err();
        for accepted in ["exact", "at-least", "at-most"] {
            assert!(operator_error.contains(accepted), "{operator_error}");
        }

        let key_error = UpdConfig::parse_with_warnings(
            "[normalize.pyproject]\ndependency_groups = \"exact\"",
            "test.toml",
        )
        .unwrap_err();
        assert!(key_error.contains("dependency_groups"), "{key_error}");
    }

    #[test]
    fn normalize_merges_and_counts_as_configuration() {
        let parent = NormalizeConfig {
            pyproject: Some(PyprojectNormalize {
                dependencies: Some(SpecifierOperator::Exact),
                ..Default::default()
            }),
        };
        let mut config = UpdConfig {
            normalize: Some(parent),
            ..Default::default()
        };
        config.merge(UpdConfig::default());
        assert_eq!(config.normalize, Some(parent));
        assert!(config.has_config());

        let child = NormalizeConfig {
            pyproject: Some(PyprojectNormalize {
                dependency_groups: Some(SpecifierOperator::AtLeast),
                ..Default::default()
            }),
        };
        config.merge(UpdConfig {
            normalize: Some(child),
            ..Default::default()
        });
        assert_eq!(
            config.normalize,
            Some(NormalizeConfig {
                pyproject: Some(PyprojectNormalize {
                    dependencies: Some(SpecifierOperator::Exact),
                    dependency_groups: Some(SpecifierOperator::AtLeast),
                    ..Default::default()
                })
            })
        );
    }

    #[test]
    fn show_config_renders_normalization_policy() {
        let policy = crate::cooldown::CooldownPolicy {
            default: chrono::Duration::zero(),
            per_ecosystem: HashMap::new(),
            strict: false,
            force_override: None,
        };
        let config = UpdConfig {
            normalize: Some(NormalizeConfig {
                pyproject: Some(PyprojectNormalize {
                    dependencies: Some(SpecifierOperator::AtLeast),
                    dependency_groups: Some(SpecifierOperator::Exact),
                    ..Default::default()
                }),
            }),
            ..Default::default()
        };
        let effective = EffectiveConfig {
            source: None,
            explicit: false,
            config: &config,
            cooldown: &policy,
            update_action_shas: true,
        };
        let text = effective.render_text();
        assert!(text.contains("dependencies: at-least"), "{text}");
        assert!(text.contains("dependency-groups: exact"), "{text}");
        assert_eq!(
            effective.to_json()["normalize"]["pyproject"]["dependencies"],
            "at-least"
        );
        assert!(effective.to_json()["normalize"]["pyproject"]["optional-dependencies"].is_null());
    }

    #[test]
    fn test_unknown_top_level_key_produces_warning_config_still_loads() {
        // A config with an unknown key should emit a warning but still load correctly.
        // The classic mistake: `[ignore] packages = [...]` creates a TABLE called ignore.
        let content = r#"
ignore = ["valid-pkg"]

[unknown_section]
foo = "bar"
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();

        assert_eq!(
            warnings.len(),
            1,
            "expected exactly one warning; got: {warnings:?}"
        );
        assert!(
            warnings[0].contains("unknown"),
            "warning should mention 'unknown': {}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("unknown_section"),
            "warning should name the offending key: {}",
            warnings[0]
        );
        // Config still loaded the valid parts
        assert_eq!(config.ignore.len(), 1);
        assert!(config.should_ignore("valid-pkg"));
    }

    #[test]
    fn test_multiple_unknown_keys_produce_multiple_warnings() {
        let content = r#"
ignore = ["pkg-a"]

[typo_ignore]
packages = ["pkg-b"]

[extras]
foo = "bar"
"#;
        let (_, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert_eq!(
            warnings.len(),
            2,
            "expected two warnings; got: {warnings:?}"
        );
        let all = warnings.join("\n");
        assert!(
            all.contains("typo_ignore"),
            "should mention typo_ignore: {all}"
        );
        assert!(all.contains("extras"), "should mention extras: {all}");
    }

    #[test]
    fn test_show_config_hint_in_warning() {
        // Warnings must reference --show-config so users know how to get help.
        let content = r#"
[wrong_section]
foo = "bar"
"#;
        let (_, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(!warnings.is_empty());
        assert!(
            warnings[0].contains("show-config"),
            "warning should mention --show-config: {}",
            warnings[0]
        );
    }

    #[test]
    fn test_classic_wrong_format_warns_and_loads_empty() {
        // [ignore] packages = [...] is the documented wrong format.
        // It creates a TABLE under `ignore`, which our struct can't deserialize as Vec<String>.
        // The raw table parse should detect `ignore` is a table (unknown shape) but since
        // `ignore` IS a known key name, it won't produce an unknown-key warning.
        // However, the deserialization into Vec<String> will fail with a type error.
        let content = r#"
[ignore]
packages = ["some-package"]
"#;
        // This should fail to parse since ignore is expected to be an array
        let result = UpdConfig::parse_with_warnings(content, "test.toml");
        assert!(result.is_err(), "wrong format should produce a parse error");
        let err = result.unwrap_err();
        assert!(
            err.contains("Invalid TOML"),
            "error should mention 'Invalid TOML': {err}"
        );
    }

    // ==================== Error Handling Tests ====================

    #[test]
    fn test_load_from_path_with_error_file_not_found() {
        let temp_dir = TempDir::new().unwrap();
        let nonexistent = temp_dir.path().join("nonexistent.toml");

        let result = UpdConfig::load_from_path_with_error(&nonexistent);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("not found"),
            "Error should mention 'not found': {}",
            err
        );
    }

    #[test]
    fn test_load_from_path_with_error_invalid_toml() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("invalid.toml");

        // Invalid TOML syntax
        fs::write(&config_path, "ignore = [invalid syntax").unwrap();

        let result = UpdConfig::load_from_path_with_error(&config_path);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("Invalid TOML"),
            "Error should mention 'Invalid TOML': {}",
            err
        );
    }

    #[test]
    fn test_load_from_path_with_error_wrong_type() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("wrong_type.toml");

        // Wrong type: ignore should be array, not string
        fs::write(&config_path, "ignore = \"not-an-array\"").unwrap();

        let result = UpdConfig::load_from_path_with_error(&config_path);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("Invalid TOML"),
            "Error should mention 'Invalid TOML': {}",
            err
        );
    }

    #[test]
    fn test_load_from_path_with_error_success() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("valid.toml");

        fs::write(&config_path, "ignore = [\"pkg1\", \"pkg2\"]").unwrap();

        let result = UpdConfig::load_from_path_with_error(&config_path);
        assert!(result.is_ok());
        let config = result.unwrap();
        assert_eq!(config.ignore.len(), 2);
    }

    // ==================== Cooldown Config Tests ====================

    #[test]
    fn test_config_parses_cooldown_default() {
        let content = r#"
[cooldown]
default = "7d"
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        let cooldown = config.cooldown.as_ref().expect("cooldown section");
        assert_eq!(cooldown.default.as_deref(), Some("7d"));
        assert!(cooldown.ecosystem.is_empty());
    }

    #[test]
    fn test_config_parses_cooldown_ecosystem_overrides() {
        let content = r#"
[cooldown]
default = "7d"

[cooldown.ecosystem]
npm = "14d"
"crates.io" = "3d"
"#;
        let (config, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        let cooldown = config.cooldown.unwrap();
        assert_eq!(cooldown.default.as_deref(), Some("7d"));
        assert_eq!(
            cooldown.ecosystem.get("npm").map(String::as_str),
            Some("14d")
        );
        assert_eq!(
            cooldown.ecosystem.get("crates.io").map(String::as_str),
            Some("3d")
        );
    }

    #[test]
    fn test_config_warns_on_unknown_ecosystem_key() {
        let content = r#"
[cooldown.ecosystem]
pipy = "7d"
"#;
        let (_, warnings) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        assert_eq!(warnings.len(), 1, "expected one warning, got: {warnings:?}");
        assert!(
            warnings[0].contains("pipy"),
            "warning should name the bad key: {}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("ecosystem"),
            "warning should mention ecosystem context: {}",
            warnings[0]
        );
    }

    /// Every language `--lang` accepts is also a `[cooldown.ecosystem]` key,
    /// because that is the whole point of the language keys: naming the one
    /// language whose cooldown differs from the registry answering for it.
    /// Warning on a spelling the tool itself uses would read as a rejection.
    #[test]
    fn every_language_and_registry_name_is_a_valid_ecosystem_key() {
        let keys = crate::updater::cooldown_ecosystem_keys();
        assert!(
            keys.contains(&"pre-commit") && keys.contains(&"actions") && keys.contains(&"docker"),
            "expected the language and registry names, got: {keys:?}"
        );
        let content = keys
            .iter()
            .map(|key| format!("\"{key}\" = \"7d\""))
            .collect::<Vec<_>>()
            .join("\n");
        let content = format!("[cooldown.ecosystem]\n{content}\n");
        let (_, warnings) = UpdConfig::parse_with_warnings(&content, "test.toml").unwrap();
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    }

    /// The language a file is written in is the key `cooldown_lang_key` hands
    /// the policy, so the accepted spellings have to be exactly those.
    #[test]
    fn the_accepted_keys_are_the_ones_the_lookup_uses() {
        let keys = crate::updater::cooldown_ecosystem_keys();
        for lang in <crate::updater::Lang as clap::ValueEnum>::value_variants() {
            let Some(ecosystem) = lang.ecosystem_key() else {
                continue;
            };
            let key = crate::updater::cooldown_lang_key(Some(*lang), ecosystem)
                .expect("a language keys its own registry");
            assert!(keys.contains(&key), "{key} is not an accepted config key");
            assert!(
                keys.contains(&ecosystem),
                "{ecosystem} is not an accepted config key"
            );
        }
    }

    #[test]
    fn test_config_to_cooldown_policy_empty() {
        let config = UpdConfig::default();
        let policy = config.to_cooldown_policy(None, None).unwrap();
        assert_eq!(policy.default, chrono::Duration::zero());
        assert!(policy.per_ecosystem.is_empty());
        assert!(policy.force_override.is_none());
    }

    #[test]
    fn test_config_to_cooldown_policy_parses_durations() {
        let content = r#"
[cooldown]
default = "7d"

[cooldown.ecosystem]
npm = "14d"
"#;
        let (config, _) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        let policy = config.to_cooldown_policy(None, None).unwrap();
        assert_eq!(policy.default, chrono::Duration::days(7));
        assert_eq!(
            policy.per_ecosystem.get("npm"),
            Some(&chrono::Duration::days(14))
        );
    }

    #[test]
    fn test_config_to_cooldown_policy_honours_cli_override() {
        let content = r#"
[cooldown]
default = "7d"
"#;
        let (config, _) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        let policy = config.to_cooldown_policy(Some("0"), None).unwrap();
        assert_eq!(policy.force_override, Some(chrono::Duration::zero()));
    }

    #[test]
    fn test_min_age_floor_lifts_short_windows_and_keeps_long_ones() {
        let content = r#"
[cooldown]
default = "3d"

[cooldown.ecosystem]
npm = "30d"
pypi = "1d"
"#;
        let (config, _) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        let policy = config.to_cooldown_policy(None, Some("7d")).unwrap();
        let days = chrono::Duration::days;
        assert_eq!(policy.default, days(7));
        assert_eq!(policy.per_ecosystem.get("npm"), Some(&days(30)));
        assert_eq!(policy.per_ecosystem.get("pypi"), Some(&days(7)));
        assert!(policy.force_override.is_none());
        assert_eq!(policy.effective_for("crates.io", None), days(7));
        assert_eq!(policy.effective_for("npm", Some("node")), days(30));

        let unconfigured = UpdConfig::default()
            .to_cooldown_policy(None, Some("7d"))
            .unwrap();
        assert_eq!(unconfigured.effective_for("pypi", None), days(7));

        let error = UpdConfig::default()
            .to_cooldown_policy(None, Some("soon"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("--min-age-floor"), "{error}");
    }

    #[test]
    fn test_config_to_cooldown_policy_rejects_bad_duration() {
        let content = r#"
[cooldown]
default = "nope"
"#;
        let (config, _) = UpdConfig::parse_with_warnings(content, "test.toml").unwrap();
        let err = config
            .to_cooldown_policy(None, None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("cooldown"),
            "error should mention cooldown: {err}"
        );
    }

    // ==================== schema_toml / render_cooldown_for_show_config Tests ====================

    #[test]
    fn test_schema_toml_includes_cooldown_section() {
        let schema = UpdConfig::schema_toml();
        assert!(
            schema.contains("[cooldown]"),
            "schema should document [cooldown]: {schema}"
        );
        assert!(
            schema.contains("default ="),
            "schema should show `default =`: {schema}"
        );
        assert!(
            schema.contains("[cooldown.ecosystem]"),
            "schema should document per-ecosystem overrides: {schema}"
        );
    }

    #[test]
    fn test_render_cooldown_for_show_config_formats_durations() {
        let mut per = std::collections::HashMap::new();
        per.insert("npm".to_string(), chrono::Duration::days(14));
        let policy = crate::cooldown::CooldownPolicy {
            default: chrono::Duration::days(7),
            per_ecosystem: per,
            strict: false,
            force_override: None,
        };
        let rendered = render_cooldown_for_show_config(&policy);
        assert!(rendered.contains("default: 7d"), "{rendered}");
        assert!(rendered.contains("npm: 14d"), "{rendered}");
    }

    #[test]
    fn test_render_cooldown_for_show_config_shows_override() {
        let policy = crate::cooldown::CooldownPolicy {
            default: chrono::Duration::days(7),
            per_ecosystem: std::collections::HashMap::new(),
            strict: false,
            force_override: Some(chrono::Duration::zero()),
        };
        let rendered = render_cooldown_for_show_config(&policy);
        assert!(
            rendered.contains("--min-age override active: disabled"),
            "should note override: {rendered}"
        );
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    use crate::updater::Lang;
    #[test]
    fn selections_validate_and_preserve_empty_lists_and_cli_precedence() {
        let (config, warnings) = UpdConfig::parse_with_warnings("[ecosystems]\nenable = ['python', 'rust']\ndisable = ['rust']\n[update.pyproject]\nexact-pins = false", "test").unwrap();
        assert!(warnings.is_empty());
        assert_eq!(
            config.selected_ecosystems(&[], &[]).unwrap(),
            Some(vec![Lang::Python])
        );
        assert_eq!(
            config.selected_ecosystems(&[Lang::Rust], &[]).unwrap(),
            Some(vec![Lang::Rust])
        );
        assert!(!config.update_exact_pins());
        assert!(config.has_config());
        for text in [
            "[ecosystems]\nenable=['pypi']",
            "[ecosystems]\nenabled=['python']",
            "[update.pyproject]\nexact-pins='false'",
            "[update.pyproject]\nexact-pin=false",
        ] {
            assert!(
                UpdConfig::parse_with_warnings(text, "test").is_err(),
                "{text}"
            );
        }
        let (none, _) = UpdConfig::parse_with_warnings("[ecosystems]\nenable=[]", "test").unwrap();
        assert_eq!(none.selected_ecosystems(&[], &[]).unwrap(), Some(vec![]));
        assert_eq!(
            UpdConfig::default().selected_ecosystems(&[], &[]).unwrap(),
            None
        );
    }
    #[test]
    fn exclusions_apply_after_every_other_selection() {
        use clap::ValueEnum;
        let all_but_nix: Vec<Lang> = Lang::value_variants()
            .iter()
            .copied()
            .filter(|lang| *lang != Lang::Nix)
            .collect();
        assert_eq!(
            UpdConfig::default()
                .selected_ecosystems(&[], &[Lang::Nix])
                .unwrap(),
            Some(all_but_nix)
        );
        let (config, _) = UpdConfig::parse_with_warnings(
            "[ecosystems]\nenable = ['python', 'nix', 'rust']\ndisable = ['rust']",
            "test",
        )
        .unwrap();
        assert_eq!(
            config.selected_ecosystems(&[], &[Lang::Nix]).unwrap(),
            Some(vec![Lang::Python])
        );
        assert_eq!(
            config
                .selected_ecosystems(&[Lang::Nix, Lang::Go], &[Lang::Nix])
                .unwrap(),
            Some(vec![Lang::Go])
        );
        assert_eq!(
            config
                .selected_ecosystems(&[Lang::Nix], &[Lang::Nix])
                .unwrap(),
            Some(vec![])
        );
    }
    #[test]
    fn child_config_only_overrides_explicit_values() {
        let mut parent = UpdConfig::parse_with_warnings("[update.pyproject]\nexact-pins=false\n[ecosystems]\nenable=['python']\ndisable=['rust']", "test").unwrap().0;
        parent.merge(UpdConfig::default());
        assert!(!parent.update_exact_pins());
        parent.merge(
            UpdConfig::parse_with_warnings(
                "[update.pyproject]\nexact-pins=true\n[ecosystems]\nenable=[]",
                "test",
            )
            .unwrap()
            .0,
        );
        assert!(parent.update_exact_pins());
        assert_eq!(parent.selected_ecosystems(&[], &[]).unwrap(), Some(vec![]));
        assert_eq!(parent.ecosystems.disable.unwrap(), ["rust"]);
    }
}

#[cfg(test)]
mod strict_cooldown_config_tests {
    use super::*;

    #[test]
    fn a_misspelled_strict_option_is_reported() {
        let (_, warnings) =
            UpdConfig::parse_with_warnings("[cooldown]\nstict = true\n", "fixture.toml").unwrap();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("unknown key `stict` in [cooldown]"))
        );
    }

    #[test]
    fn strict_is_opt_in_and_zero_override_still_wins() {
        assert!(
            !UpdConfig::default()
                .to_cooldown_policy(None, None)
                .unwrap()
                .strict
        );
        let config: UpdConfig = toml::from_str(
            "[cooldown]\ndefault = '7d'\nstrict = true\n[cooldown.ecosystem]\npre-commit = '30d'\n",
        )
        .unwrap();
        let policy = config.to_cooldown_policy(Some("0"), Some("14d")).unwrap();
        assert!(policy.strict);
        assert_eq!(
            policy.effective_for("github-releases", Some("pre-commit")),
            chrono::Duration::zero()
        );
        assert!(render_cooldown_for_show_config(&policy).contains("strict: true"));
        assert!(toml::from_str::<UpdConfig>("[cooldown]\nstrict = 'yes'\n").is_err());
    }
}
