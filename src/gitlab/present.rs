//! Review presentation for a dependency merge request.
//!
//! The raw `upd update --format json` report stays the canonical record; this
//! module derives a bounded model from it (the `upd-presentation.json`
//! artifact), a concise title and the Markdown description a reviewer reads.
//!
//! Report text is untrusted: package names, versions and messages come from
//! manifests and registries. Every such value passes through [`clean`] before
//! it enters the model and through [`md`] before it enters Markdown, so it can
//! neither break a table nor inject markup.
//!
//! The report is read loosely where a missing or oddly shaped section simply
//! means "nothing here", and strictly where a shape cannot be interpreted: a
//! file entry that is not an object is an error rather than an empty row.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::Value;

mod security;

pub use security::{Security, SecurityCounts};

/// Largest description, in bytes, sent to GitLab before falling back to the
/// compact summary.
pub const DESCRIPTION_BUDGET: usize = 32 * 1024;

/// The hidden line naming the commit a merge request proposes. It lets a
/// later run recognise that commit as automation's own after the configured
/// commit identity or message has changed.
pub fn commit_record(commit: &str) -> String {
    format!("<!-- upd-commit: {commit} -->")
}

const UNKNOWN_DEPENDENCY: &str = "unknown dependency";
const UNKNOWN_FILE: &str = "unknown file";
const UNKNOWN: &str = "unknown";
const BUMP_CEILING: &str = "bump ceiling";

const BRAND: &str = "<p><a href=\"https://github.com/rvben/upd\"><img src=\"https://raw.githubusercontent.com/rvben/upd/84109eaf36c739dc11af0452c6218abb7e47a8e3/assets/logo-wide.svg\" alt=\"upd\" width=\"96\"></a></p>";

/// A report shape the presentation cannot interpret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportShapeError(pub String);

impl std::fmt::Display for ReportShapeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unexpected update report shape: {}", self.0)
    }
}

impl std::error::Error for ReportShapeError {}

type Shaped<T> = Result<T, ReportShapeError>;

/// Which merge request a presentation describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane<'a> {
    /// The only merge request.
    Ordinary,
    /// The ordinary merge request of a project whose major-version upgrades
    /// have a merge request of their own, whose open merge requests
    /// `merge_requests` lists.
    BesideMajor {
        branch: &'a str,
        merge_requests: &'a str,
    },
    /// The major-upgrade merge request, which upd never merges.
    Major,
}

/// The default-branch commit a proposal is built on, as it stands when the
/// proposal is published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base<'a> {
    /// The default branch's current head.
    Latest,
    /// This earlier commit; the default branch has moved since.
    Behind(&'a str),
}

/// An ecosystem a run leaves as it found it, because lock mode cannot
/// regenerate its lockfiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeftOut {
    /// The `--lang` name of the ecosystem.
    pub ecosystem: String,
    /// Its lockfiles an update would have left stale, by repository path.
    pub lockfiles: Vec<String>,
    /// The lock tool the lock job lacked; absent when lock mode cannot
    /// check lockfiles of this kind at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_tool: Option<String>,
}

/// A `go.mod` whose `go` line a relock raised: building the project then
/// needs that Go version or newer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoRaise {
    /// The `go.mod`, by repository path.
    pub path: String,
    /// The `go` line before the relock; absent when there was none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub to: String,
}

/// Job facts the presentation needs beyond the report itself.
#[derive(Debug, Clone)]
pub struct Context<'a> {
    pub lane: Lane<'a>,
    /// Freshness input as configured; empty defers to repository configuration.
    pub min_age: &'a str,
    /// Bump ceiling as configured; empty defers to repository configuration.
    pub max_bump: &'a str,
    pub lock: bool,
    pub auto_merge: bool,
    pub validation_configured: bool,
    /// Whether the staged tree differs from the default branch.
    pub changed: bool,
    /// Repository paths the staged tree changes.
    pub changed_paths: &'a [String],
    /// What the security step changed, when it ran.
    pub security: Option<&'a Security>,
    /// Ecosystems neither updated nor given security fixes.
    pub left_out: &'a [LeftOut],
    pub base: Base<'a>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdateRow {
    pub package: String,
    pub current: String,
    pub latest: String,
    pub bump: String,
    pub path: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnnotationRow {
    pub package: String,
    pub version: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NormalizedRow {
    pub package: String,
    pub previous: String,
    pub new: String,
    pub version: String,
    pub path: String,
    /// Carried through from the report unchanged; it orders rows only.
    pub line: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PolicyRow {
    pub kind: String,
    pub package: String,
    pub selected: String,
    pub available: String,
    pub path: String,
    /// A major-version release the bump ceiling held back.
    #[serde(skip)]
    pub capped_major: bool,
}

/// How a merge request relates to the major-upgrade lane.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum MajorLane {
    /// This merge request proposes the major-version upgrades.
    Proposal,
    /// This is the ordinary merge request; the major-version releases its
    /// ceiling held back, `held`, are left to the major lane on `branch`.
    Linked {
        branch: String,
        merge_requests: String,
        held: Vec<PolicyRow>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BlockedRow {
    pub package: String,
    pub current: String,
    pub reason: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Counts {
    pub updates: usize,
    pub updates_major: usize,
    pub updates_minor: usize,
    pub updates_patch: usize,
    pub updates_revision: usize,
    pub updates_review_worthy: usize,
    pub updates_quiet: usize,
    pub annotations: usize,
    pub normalized: usize,
    pub files_changed: usize,
    /// Every policy hold, including those left to the major lane.
    pub policy_holds: usize,
    pub blocked: usize,
    /// Copied from the report summary as found.
    pub warnings: Value,
    /// Copied from the report summary as found.
    pub not_examined: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Policy {
    pub min_age: String,
    pub max_bump: String,
    pub lockfile_regeneration: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Validation {
    pub repository_command_configured: bool,
    pub proposal_integrity_passed: bool,
}

/// The bounded review model written to `upd-presentation.json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Presentation {
    pub schema: u32,
    pub state: &'static str,
    pub changed: bool,
    pub updates: Vec<UpdateRow>,
    pub annotations: Vec<AnnotationRow>,
    pub normalized: Vec<NormalizedRow>,
    pub policy_holds: Vec<PolicyRow>,
    pub blocked: Vec<BlockedRow>,
    pub changed_paths: Vec<String>,
    pub counts: Counts,
    pub policy: Policy,
    pub validation: Validation,
    pub auto_merge_requested: bool,
    pub title: String,
    /// Absent when the project has no major lane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub major_lane: Option<MajorLane>,
    /// Absent when security remediation did not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<Security>,
    /// Ecosystems neither updated nor given security fixes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<LeftOut>,
    /// Each `go.mod` whose `go` line the relock raised.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub go_raised: Vec<GoRaise>,
    /// The default-branch commit the proposal is built on; absent when that
    /// is the branch's current head.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub built_from: Option<String>,
}

impl Presentation {
    /// Builds the model from an update report.
    pub fn from_report(report: &Value, context: &Context<'_>) -> Shaped<Self> {
        let updates = update_rows(report)?;
        let annotations = annotation_rows(report)?;
        let normalized = normalized_rows(report)?;
        let mut policy_holds = policy_rows(report)?;
        let mut blocked = blocked_rows(report)?;
        let security = context.security.cloned();
        if let Some(security) = &security {
            blocked.extend(security.attention.iter().cloned());
            blocked.sort_by(|a, b| {
                (&a.package, &a.path, &a.reason).cmp(&(&b.package, &b.path, &b.reason))
            });
        }
        let major_lane = match context.lane {
            Lane::Ordinary => None,
            Lane::BesideMajor {
                branch,
                merge_requests,
            } => {
                let (held, kept) = policy_holds.into_iter().partition(|row| row.capped_major);
                policy_holds = kept;
                Some(MajorLane::Linked {
                    branch: clean_str(branch, 160),
                    merge_requests: merge_requests.to_string(),
                    held,
                })
            }
            // Everything this lane's level held back is the ordinary lane's
            // to propose, so none of it is saved for later here.
            Lane::Major => {
                policy_holds.retain(|row| row.kind != BUMP_CEILING);
                Some(MajorLane::Proposal)
            }
        };
        let linked_holds = match &major_lane {
            Some(MajorLane::Linked { held, .. }) => held.len(),
            _ => 0,
        };

        let mut changed_paths: Vec<String> = context
            .changed_paths
            .iter()
            .map(|path| clean_str(path, 160))
            .collect();
        changed_paths.sort();
        changed_paths.dedup();

        let summary = field(report, "summary")?;
        let bump_count = |level: &str| {
            updates
                .iter()
                .filter(|row| row.bump.to_ascii_lowercase() == level)
                .count()
        };
        let updates_patch = bump_count("patch");
        let counts = Counts {
            updates: updates.len(),
            updates_major: bump_count("major"),
            updates_minor: bump_count("minor"),
            updates_patch,
            updates_revision: bump_count("revision"),
            updates_review_worthy: updates.len() - updates_patch,
            updates_quiet: updates_patch,
            annotations: annotations.len(),
            normalized: normalized.len(),
            files_changed: context.changed_paths.len(),
            policy_holds: policy_holds.len() + linked_holds,
            blocked: blocked.len(),
            warnings: or_else(field(summary, "warnings")?, Value::from(0)),
            not_examined: or_else(field(summary, "not_examined")?, Value::from(0)),
        };

        let state = if context.changed {
            "ready"
        } else if !blocked.is_empty() {
            "blocked_no_change"
        } else {
            "clean"
        };

        let mut presentation = Self {
            schema: 1,
            state,
            changed: context.changed,
            updates,
            annotations,
            normalized,
            policy_holds,
            blocked,
            changed_paths,
            counts,
            policy: Policy {
                min_age: configured_or_repository(context.min_age, 80),
                max_bump: match context.lane {
                    Lane::Major => "major only".to_string(),
                    _ => configured_or_repository(context.max_bump, 32),
                },
                lockfile_regeneration: context.lock,
            },
            validation: Validation {
                repository_command_configured: context.validation_configured,
                proposal_integrity_passed: !context.changed,
            },
            auto_merge_requested: context.auto_merge,
            title: String::new(),
            major_lane,
            security,
            left_out: context
                .left_out
                .iter()
                .map(|left| LeftOut {
                    ecosystem: clean_str(&left.ecosystem, 32),
                    lockfiles: left
                        .lockfiles
                        .iter()
                        .map(|path| clean_str(path, 160))
                        .collect(),
                    missing_tool: left.missing_tool.as_deref().map(|tool| clean_str(tool, 32)),
                })
                .collect(),
            go_raised: Vec::new(),
            built_from: match context.base {
                Base::Latest => None,
                Base::Behind(commit) => Some(clean_str(commit, 64)),
            },
        };
        presentation.title = presentation.derive_title();
        Ok(presentation)
    }

    /// Records the `go` lines the relock raised, cleaned as the rest of the
    /// presentation is.
    pub fn set_go_raised(&mut self, raised: &[GoRaise]) {
        self.go_raised = raised
            .iter()
            .map(|raise| GoRaise {
                path: clean_str(&raise.path, 160),
                from: raise.from.as_deref().map(|from| clean_str(from, 32)),
                to: clean_str(&raise.to, 32),
            })
            .collect();
    }

    /// Pretty JSON artifact, newline-terminated.
    pub fn to_artifact(&self) -> String {
        let mut json = serde_json::to_string_pretty(self)
            .expect("presentation is plain data and always serializes");
        json.push('\n');
        json
    }

    fn derive_title(&self) -> String {
        let workflow_only = !self.changed_paths.is_empty()
            && self
                .changed_paths
                .iter()
                .all(|path| path.starts_with(".github/workflows/"));
        let prefix = if workflow_only {
            "ci(deps)"
        } else {
            "chore(deps)"
        };
        let counts = &self.counts;
        if self.major_lane == Some(MajorLane::Proposal) {
            let title = match self.updates.as_slice() {
                [] => format!("{prefix}: upgrade dependencies across a major version"),
                [only] if is_title_package(&only.package) && is_title_version(&only.latest) => {
                    format!("{prefix}: upgrade {} to {}", only.package, only.latest)
                }
                [_] => format!("{prefix}: upgrade a dependency across a major version"),
                rows => format!(
                    "{prefix}: upgrade {} dependencies across a major version",
                    rows.len()
                ),
            };
            return clean_str(&title, 72);
        }
        if let Some(title) = self.security_title() {
            return clean_str(&title, 72);
        }
        let title = if counts.updates == 1 && counts.normalized == 0 {
            let update = &self.updates[0];
            if is_title_package(&update.package) && is_title_version(&update.latest) {
                format!("{prefix}: refresh {} to {}", update.package, update.latest)
            } else {
                format!("{prefix}: refresh dependency")
            }
        } else if counts.updates > 0 && counts.normalized > 0 {
            format!(
                "{prefix}: prepare {} dependency changes",
                counts.updates + counts.normalized
            )
        } else if counts.updates > 1 {
            format!("{prefix}: refresh {} dependencies", counts.updates)
        } else if counts.normalized == 1 {
            if is_title_package(&self.normalized[0].package) {
                format!(
                    "{prefix}: normalize {} specifier",
                    self.normalized[0].package
                )
            } else {
                format!("{prefix}: normalize dependency specifier")
            }
        } else if counts.normalized > 1 {
            format!(
                "{prefix}: normalize {} dependency specifiers",
                counts.normalized
            )
        } else if counts.annotations == 1 {
            format!("{prefix}: annotate dependency metadata")
        } else if counts.annotations > 1 {
            format!(
                "{prefix}: annotate {} dependency declarations",
                counts.annotations
            )
        } else {
            format!("{prefix}: refresh dependency metadata")
        };
        clean_str(&title, 72)
    }

    /// A `fix(security)` title for a merge request carrying security fixes,
    /// naming the advisories it resolves when it resolves any.
    fn security_title(&self) -> Option<String> {
        let security = self
            .security
            .as_ref()
            .filter(|found| !found.fixes.is_empty())?;
        let advisories = security.counts.advisories;
        // "update" names every package a fix moved; "resolve ... in" names
        // only those left with no vulnerable occurrence, the ones whose
        // advisories are counted.
        let vulnerable = match security.fixed_packages().as_slice() {
            [only] if is_title_package(only) => format!("vulnerable {only}"),
            [_] => "a vulnerable dependency".to_string(),
            many => format!("{} vulnerable dependencies", many.len()),
        };
        let within = match security.resolved_packages().as_slice() {
            [only] if is_title_package(only) => (*only).to_string(),
            [_] => "a dependency".to_string(),
            many => format!("{} dependencies", many.len()),
        };
        let refreshes = self.counts.updates > 0 || self.counts.normalized > 0;
        let title = match (advisories, refreshes) {
            (0, false) => format!("fix(security): update {vulnerable}"),
            (0, true) => format!("fix(security): update {vulnerable} and refresh dependencies"),
            (1, false) => format!("fix(security): resolve advisory in {within}"),
            (1, true) => "fix(security): resolve an advisory and refresh dependencies".to_string(),
            (count, false) => format!("fix(security): resolve {count} advisories in {within}"),
            (count, true) => {
                format!("fix(security): resolve {count} advisories and refresh dependencies")
            }
        };
        Some(title)
    }

    /// Security fixes this merge request carries.
    fn security_fixes(&self) -> usize {
        self.security
            .as_ref()
            .map_or(0, |security| security.counts.fixes)
    }

    /// Releases the security fixes' relocks locked inside the cooldown.
    fn young_releases(&self) -> usize {
        self.security
            .as_ref()
            .map_or(0, |security| security.counts.young)
    }

    /// Fixed dependencies the update moved back to a vulnerable release.
    fn reintroduced(&self) -> usize {
        self.security
            .as_ref()
            .map_or(0, |security| security.counts.reintroduced)
    }

    /// Warnings the security audits reported about what they could not
    /// check.
    fn audit_warnings(&self) -> usize {
        self.security
            .as_ref()
            .map_or(0, |security| security.counts.audit_warnings)
    }

    /// Advisories no release resolves, listed apart from Needs attention.
    fn unfixable(&self) -> usize {
        self.security
            .as_ref()
            .map_or(0, |security| security.counts.unfixable)
    }

    /// Security findings listed under Needs attention beside the blocked
    /// decisions.
    fn security_attention(&self) -> usize {
        self.young_releases() + self.reintroduced() + self.audit_warnings()
    }

    /// The header's pointers to the security findings listed under Needs
    /// attention, each starting with its separating space; empty when there
    /// are none.
    fn attention_note(&self) -> String {
        let mut note = String::new();
        let reintroduced = self.reintroduced();
        if reintroduced > 0 {
            note.push_str(&format!(
                " The dependency update moved {reintroduced} fixed {} back to a vulnerable release, listed under Needs attention.",
                plural(reintroduced, "dependency", "dependencies"),
            ));
        }
        let young = self.young_releases();
        if young > 0 {
            note.push_str(&format!(
                " A fix's relock also locked {young} {} inside the freshness window, listed under Needs attention.",
                plural(young, "release", "releases"),
            ));
        }
        let warnings = self.audit_warnings();
        if warnings > 0 {
            note.push_str(&format!(
                " The security audits reported {warnings} {} about what they could not check, listed under Needs attention.",
                plural(warnings, "warning", "warnings"),
            ));
        }
        note
    }

    /// The merge-request description proposing `commit`: the full review
    /// when it fits the budget, otherwise a compact summary pointing at the
    /// pipeline artifact, and either way ending with the commit's record.
    /// Newline-terminated, as written to `upd-mr-description.md`.
    pub fn description(&self, commit: &str) -> String {
        let record = commit_record(commit);
        let full = format!("{}\n\n{record}\n", self.full_description());
        if full.len() > DESCRIPTION_BUDGET {
            format!("{}\n\n{record}\n", self.fallback_description())
        } else {
            full
        }
    }

    fn full_description(&self) -> String {
        let security = self.security.as_ref();
        let changes = [
            security.map(Security::fixes_section).unwrap_or_default(),
            self.changes(),
        ]
        .into_iter()
        .filter(|section| !section.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        format!(
            "{BRAND}\n\n{}{}{}{}\n\n{}\n\n{changes}\n\n{}{}{}{}\n\n{}\n\n> {} The project pipeline remains the final merge boundary.\n\n---\nPrepared by [upd](https://github.com/rvben/upd).",
            self.header(),
            self.never_merged_notice(),
            self.go_raised_notice(),
            self.left_out_notice(),
            self.facts(),
            self.confidence(),
            self.held(),
            self.blocked_section(),
            security
                .map(Security::unfixable_section)
                .unwrap_or_default(),
            self.evidence(),
            self.base_note(),
        )
    }

    /// Names each ecosystem the merge request does not cover, so a reviewer
    /// does not read its silence as "up to date".
    fn left_out_notice(&self) -> String {
        self.left_out
            .iter()
            .map(|left| {
                let shown = left
                    .lockfiles
                    .iter()
                    .take(3)
                    .map(|path| code(path))
                    .collect::<Vec<_>>()
                    .join(", ");
                let more = match left.lockfiles.len().saturating_sub(3) {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                let reason = match &left.missing_tool {
                    Some(tool) => format!(
                        "the lock image has no {} to regenerate {shown}{more}",
                        code(tool)
                    ),
                    None => format!("lock mode cannot regenerate {shown}{more}"),
                };
                format!(
                    "\n\n> **Not covered: {}.** upd has updates for it, but {reason}. Its updates and security fixes are not part of this merge request.",
                    code(&left.ecosystem),
                )
            })
            .collect()
    }

    /// Names each `go.mod` whose `go` line the relock raised, since merging
    /// raises the Go version every build of the project needs.
    fn go_raised_notice(&self) -> String {
        self.go_raised
            .iter()
            .map(|raise| {
                let from = match &raise.from {
                    Some(from) => format!(" from {}", code(from)),
                    None => String::new(),
                };
                format!(
                    "\n\n> **Go version raised.** Regenerating {} raised its `go` line{from} to {}. `go mod tidy` raises it when a module the project requires declares a newer one, so building the project after this merge needs Go {} or newer.",
                    code(&raise.path),
                    code(&raise.to),
                    md(&raise.to),
                )
            })
            .collect()
    }

    /// Which default-branch commit the proposal is built on.
    fn base_note(&self) -> String {
        match &self.built_from {
            None => "Rebuilt from the latest default branch.".to_string(),
            Some(commit) => format!(
                "Built from {}; the default branch has moved since, and the next scheduled run rebuilds this merge request on it.",
                code(&commit.chars().take(8).collect::<String>())
            ),
        }
    }

    fn result_summary(&self) -> String {
        let counts = &self.counts;
        let mut parts = Vec::new();
        let security = self.security_fixes();
        if security > 0 {
            parts.push(format!(
                "{security} security {}",
                plural(security, "fix", "fixes")
            ));
        }
        if counts.updates > 0 {
            parts.push(format!(
                "{} dependency {}",
                counts.updates,
                plural(counts.updates, "update", "updates")
            ));
        }
        if counts.normalized > 0 {
            parts.push(format!(
                "{} normalized {}",
                counts.normalized,
                plural(counts.normalized, "specifier", "specifiers")
            ));
        }
        if parts.is_empty() {
            format!(
                "{} dependency metadata {}",
                counts.annotations,
                plural(counts.annotations, "annotation", "annotations")
            )
        } else {
            parts.join(" and ")
        }
    }

    fn validation_phrase(&self) -> &'static str {
        if self.validation.repository_command_configured {
            "passed project validation and proposal-integrity checks"
        } else {
            "passed proposal-integrity checks"
        }
    }

    fn version_boundary(&self) -> String {
        const SECURITY: &str = "Security fixes move to the lowest release that resolves their advisories, whatever the freshness and bump policy.";
        if self.security_fixes() == 0 {
            return self.ordinary_boundary(false);
        }
        let counts = &self.counts;
        if counts.updates == 0 && counts.normalized == 0 {
            SECURITY.to_string()
        } else {
            format!("{SECURITY} {}", self.ordinary_boundary(true))
        }
    }

    /// The version boundary of the updates and normalized specifiers;
    /// `beside_fixes` when security fixes are described alongside them.
    fn ordinary_boundary(&self, beside_fixes: bool) -> String {
        const NORMALIZED: &str = "Normalized specifiers are replaced as a whole; see the Normalized specifiers section for the versions written.";
        let counts = &self.counts;
        if counts.updates == 0 && counts.normalized > 0 {
            return NORMALIZED.to_string();
        }
        let majors = if counts.updates_major == 0 {
            "No major-version jumps".to_string()
        } else {
            format!(
                "Includes {} major-version {}",
                counts.updates_major,
                plural(counts.updates_major, "jump", "jumps")
            )
        };
        if counts.normalized > 0 {
            format!("{majors} among ordinary updates. {NORMALIZED}")
        } else if beside_fixes {
            format!("{majors} among ordinary updates.")
        } else {
            format!("{majors}.")
        }
    }

    fn files_phrase(&self) -> String {
        let files = self.counts.files_changed;
        format!("{files} {}", plural(files, "file", "files"))
    }

    /// For the major lane, the paragraph saying the merge request waits for a
    /// person; empty otherwise.
    fn never_merged_notice(&self) -> &'static str {
        if self.major_lane == Some(MajorLane::Proposal) {
            "\n\n> **upd never merges this merge request.** Each change crosses a major version, so it waits for a person to review the breaking changes and merge it by hand. A run that finds auto-merge armed on it cancels it."
        } else {
            ""
        }
    }

    fn header(&self) -> String {
        let counts = &self.counts;
        if counts.blocked == 0 && self.major_lane == Some(MajorLane::Proposal) {
            return format!(
                "> **A major upgrade, prepared for a deliberate review.** upd prepared {} across {} and {}. {}",
                self.result_summary(),
                self.files_phrase(),
                self.validation_phrase(),
                self.version_boundary(),
            );
        }
        let security = self.security_fixes();
        if counts.blocked == 0 && security > 0 {
            return format!(
                "> **{}, already prepared.** upd prepared {} across {} and {}. {}{}",
                if security == 1 {
                    "A security fix"
                } else {
                    "Security fixes"
                },
                self.result_summary(),
                self.files_phrase(),
                self.validation_phrase(),
                self.version_boundary(),
                self.attention_note(),
            );
        }
        if counts.blocked > 0 {
            format!(
                "> **A careful upgrade, with follow-up.** upd prepared {} across {} and {}. It stopped short of {} {} it could not change safely.{}",
                self.result_summary(),
                self.files_phrase(),
                self.validation_phrase(),
                counts.blocked,
                plural(counts.blocked, "dependency", "dependencies"),
                self.attention_note(),
            )
        } else {
            format!(
                "> **A tidy upgrade, already prepared.** upd prepared {} across {} and {}. {}{}",
                self.result_summary(),
                self.files_phrase(),
                self.validation_phrase(),
                self.version_boundary(),
                self.attention_note(),
            )
        }
    }

    fn facts(&self) -> String {
        let counts = &self.counts;
        let mut facts = Vec::new();
        let security = self.security_fixes();
        if security > 0 {
            facts.push(format!(
                "{security} security {}",
                plural(security, "fix", "fixes")
            ));
        }
        if counts.updates > 0 {
            facts.push(format!("{} moved forward", counts.updates));
        }
        if counts.updates_review_worthy > 0 {
            facts.push(format!("{} worth a look", counts.updates_review_worthy));
        }
        if counts.updates_quiet > 0 {
            facts.push(format!(
                "{} quiet {}",
                counts.updates_quiet,
                plural(counts.updates_quiet, "patch", "patches")
            ));
        }
        if counts.normalized > 0 {
            facts.push(format!("{} normalized", counts.normalized));
        }
        if counts.policy_holds > 0 {
            facts.push(format!("{} saved for later", counts.policy_holds));
        }
        if counts.blocked > 0 {
            facts.push(format!(
                "{} {} attention",
                counts.blocked,
                plural(counts.blocked, "needs", "need")
            ));
        }
        let reintroduced = self.reintroduced();
        if reintroduced > 0 {
            facts.push(format!("{reintroduced} vulnerable again"));
        }
        let young = self.young_releases();
        if young > 0 {
            facts.push(format!("{young} inside the freshness window"));
        }
        let warnings = self.audit_warnings();
        if warnings > 0 {
            facts.push(format!(
                "{warnings} security audit {}",
                plural(warnings, "warning", "warnings")
            ));
        }
        let unfixable = self.unfixable();
        if unfixable > 0 {
            facts.push(format!("{unfixable} without a fix"));
        }
        facts
            .iter()
            .map(|fact| format!("**{fact}**"))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn changes(&self) -> String {
        let review: Vec<&UpdateRow> = self
            .updates
            .iter()
            .filter(|row| !row.bump.eq_ignore_ascii_case("patch"))
            .collect();
        let quiet: Vec<&UpdateRow> = self
            .updates
            .iter()
            .filter(|row| row.bump.eq_ignore_ascii_case("patch"))
            .collect();
        let update_line = |row: &&UpdateRow| {
            format!(
                "| {} | {} | {} | {} | {} |",
                code(&row.package),
                code(&row.current),
                code(&row.latest),
                md(&row.bump),
                code(&row.path)
            )
        };

        // Security fixes have their own section; only annotations can remain.
        let fixes_only =
            self.security_fixes() > 0 && self.counts.updates == 0 && self.counts.normalized == 0;
        let mut out = if fixes_only {
            String::new()
        } else if !review.is_empty() {
            let mut section = String::from(
                "### Worth a look\n\nYour attention is best spent on these non-patch updates.\n\n| Dependency | Before | After | Change | File |\n|---|---:|---:|---|---|\n",
            );
            section.push_str(&table(&review, 12, update_line));
            if review.len() > 12 {
                section.push_str(&format!(
                    "\n\n_{} more review-worthy updates are preserved in the pipeline artifact._",
                    review.len() - 12
                ));
            }
            section
        } else if self.counts.updates > 0 {
            let rows: Vec<&UpdateRow> = self.updates.iter().collect();
            let mut section = String::from(
                "### What changed\n\n| Dependency | Before | After | Change | File |\n|---|---:|---:|---|---|\n",
            );
            section.push_str(&table(&rows, 12, update_line));
            if self.counts.updates > 12 {
                section.push_str(&format!(
                    "\n\n_{} more updates are preserved in the pipeline artifact._",
                    self.counts.updates - 12
                ));
            }
            section
        } else if self.counts.normalized > 0 {
            String::from(
                "### What changed\n\nupd rewrote dependency specifiers into the configured shape. See the Normalized specifiers section for the versions written.",
            )
        } else {
            String::from(
                "### What changed\n\nupd added or refreshed dependency metadata without changing selected versions.",
            )
        };

        if !review.is_empty() && !quiet.is_empty() {
            out.push_str(&format!(
                "\n\n<details>\n<summary><strong>Quiet patch updates ({})</strong></summary>\n\n| Dependency | Before | After | File |\n|---|---:|---:|---|\n",
                quiet.len()
            ));
            out.push_str(&table(&quiet, 20, |row| {
                format!(
                    "| {} | {} | {} | {} |",
                    code(&row.package),
                    code(&row.current),
                    code(&row.latest),
                    code(&row.path)
                )
            }));
            if quiet.len() > 20 {
                out.push_str(&format!(
                    "\n\n_{} more patch updates are preserved in the pipeline artifact._",
                    quiet.len() - 20
                ));
            }
            out.push_str("\n\n</details>");
        }

        if self.counts.normalized > 0 {
            out.push_str(
                "\n\n### Normalized specifiers\n\nEach specifier below was replaced as a whole, including any range or ceiling it carried.\n\n| Dependency | Before | After | Version | File |\n|---|---:|---:|---:|---|\n",
            );
            out.push_str(&table(&self.normalized, 20, |row| {
                format!(
                    "| {} | {} | {} | {} | {} |",
                    code(&row.package),
                    code(&row.previous),
                    code(&row.new),
                    code(&row.version),
                    code(&row.path)
                )
            }));
            if self.counts.normalized > 20 {
                out.push_str(&format!(
                    "\n\n_{} more normalized specifiers are preserved in the pipeline artifact._",
                    self.counts.normalized - 20
                ));
            }
        }

        if self.counts.annotations > 0 {
            out.push_str(&format!(
                "\n\n<details>\n<summary><strong>Dependency metadata ({})</strong></summary>\n\n| Dependency | Version | File |\n|---|---:|---|\n",
                self.counts.annotations
            ));
            out.push_str(&table(&self.annotations, 20, |row| {
                format!(
                    "| {} | {} | {} |",
                    code(&row.package),
                    code(&row.version),
                    code(&row.path)
                )
            }));
            out.push_str("\n\n</details>");
        }
        match out.strip_prefix("\n\n") {
            Some(rest) => rest.to_string(),
            None => out,
        }
    }

    fn held(&self) -> String {
        let holds = self.counts.policy_holds;
        if holds == 0 {
            return String::new();
        }
        let mut out = format!(
            "\n\n<details>\n<summary><strong>Saved for a deliberate upgrade ({holds})</strong></summary>\n\n"
        );
        if let Some(MajorLane::Linked {
            branch,
            merge_requests,
            held,
        }) = &self.major_lane
            && !held.is_empty()
        {
            out.push_str(&format!(
                "{} major-version {} above this merge request\u{2019}s bump ceiling {} left to the major-upgrade lane on {}, whose merge request upd never merges: [open major-upgrade merge requests]({merge_requests}).",
                held.len(),
                plural(held.len(), "release", "releases"),
                plural(held.len(), "is", "are"),
                code(branch),
            ));
            if self.policy_holds.is_empty() {
                out.push_str("\n\n</details>");
                return out;
            }
            out.push_str("\n\n");
        }
        out.push_str(
            "upd left these releases unchanged because they sit outside this project\u{2019}s current update policy.\n\n| Dependency | Selected | Available | Policy | File |\n|---|---:|---:|---|---|\n",
        );
        out.push_str(&table(&self.policy_holds, 20, |row| {
            format!(
                "| {} | {} | {} | {} | {} |",
                code(&row.package),
                code(&row.selected),
                code(&row.available),
                md(&row.kind),
                code(&row.path)
            )
        }));
        if self.policy_holds.len() > 20 {
            out.push_str(&format!(
                "\n\n_{} more policy decisions are preserved in the pipeline artifact._",
                self.policy_holds.len() - 20
            ));
        }
        out.push_str("\n\n</details>");
        out
    }

    fn blocked_section(&self) -> String {
        let blocked = self.counts.blocked;
        let young = self
            .security
            .as_ref()
            .map(|security| {
                format!(
                    "{}{}{}",
                    security.reintroduced_section(),
                    security.young_section(),
                    security.audit_warnings_section()
                )
            })
            .unwrap_or_default();
        if blocked == 0 {
            return if young.is_empty() {
                String::new()
            } else {
                format!("\n\n### Needs attention{young}")
            };
        }
        let mut out = String::from(
            "\n\n### Needs attention\n\n> These dependencies were not changed because upd could not do so safely.\n\n| Dependency | Current | Reason | File |\n|---|---:|---|---|\n",
        );
        out.push_str(&table(&self.blocked, 12, |row| {
            format!(
                "| {} | {} | {} | {} |",
                code(&row.package),
                code(&row.current),
                md(&row.reason),
                code(&row.path)
            )
        }));
        if blocked > 12 {
            out.push_str(&format!(
                "\n\n_{} more blocked decisions are preserved in the pipeline artifact._",
                blocked - 12
            ));
        }
        out.push_str(&young);
        out
    }

    fn evidence(&self) -> String {
        let counts = &self.counts;
        let auto_merge = if self.major_lane == Some(MajorLane::Proposal) {
            "never; a run that finds it armed cancels it"
        } else if self.auto_merge_requested {
            "requested; project requirements still control readiness"
        } else {
            "off"
        };
        let security = match &self.security {
            Some(security) if !security.is_empty() => security.evidence_lines(),
            _ => String::new(),
        };
        format!(
            "<details>\n<summary><strong>Proof and provenance</strong></summary>\n\n{security}- Applied updates: {}\n- Change mix: {} major, {} minor, {} patch, {} revision\n- Normalized specifiers: {}\n- Dependency annotations: {}\n- Held back by policy: {}\n- Blocked: {}\n- Not examined: {}\n- Warnings: {}\n- Auto-merge: {auto_merge}\n- Full update {}report and presentation model retained in the pipeline artifact\n\n</details>",
            counts.updates,
            counts.updates_major,
            counts.updates_minor,
            counts.updates_patch,
            counts.updates_revision,
            counts.normalized,
            counts.annotations,
            counts.policy_holds,
            counts.blocked,
            interpolate(&counts.not_examined),
            interpolate(&counts.warnings),
            if security.is_empty() {
                ""
            } else {
                "report, security "
            },
        )
    }

    fn scope(&self) -> String {
        let files = self.counts.files_changed;
        let paths = |take: usize| {
            self.changed_paths
                .iter()
                .take(take)
                .map(|path| code(path))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if files == 0 {
            "No repository files changed".to_string()
        } else if files <= 3 {
            paths(usize::MAX)
        } else {
            format!("{} and {} more", paths(3), files - 3)
        }
    }

    fn confidence(&self) -> String {
        let counts = &self.counts;
        let configured = self.validation.repository_command_configured;
        // An advisory no release resolves leaves the tree vulnerable, however
        // clean the rest of the change is.
        let unfixable = self.unfixable();
        let heading = if counts.blocked == 0
            && self.security_attention() == 0
            && unfixable == 0
            && counts.updates_major == 0
            && configured
        {
            "Why this is a comfortable review"
        } else {
            "What upd verified"
        };
        let validation = if configured {
            "Project validation passed"
        } else {
            "No project-specific command was configured"
        };
        let lockfiles = if self.policy.lockfile_regeneration {
            "on"
        } else {
            "off"
        };
        let security = match &self.security {
            Some(security) if security.counts.fixes > 0 => {
                let advisories = security.counts.advisories;
                format!(
                    "\n- **Security:** {advisories} {} resolved; security fixes follow the advisories, not the update policy.",
                    plural(advisories, "advisory", "advisories"),
                )
            }
            _ => String::new(),
        };
        format!(
            "### {heading}\n\n- **Validation:** {validation}; proposal integrity passed.\n- **Scope:** {}.\n- **Version boundary:** {}\n- **Policy:** Freshness {}; maximum bump {}; lockfile regeneration {lockfiles}.{security}",
            self.scope(),
            self.version_boundary(),
            code(&self.policy.min_age),
            code(&self.policy.max_bump),
        )
    }

    fn fallback_description(&self) -> String {
        let counts = &self.counts;
        let security = self.security_fixes();
        let changes = security + counts.updates + counts.normalized;
        let files = self.files_phrase();
        let header = if counts.blocked > 0 {
            format!(
                "> **A careful upgrade, with follow-up.** upd prepared {changes} dependency {}; {} {} attention.",
                plural(changes, "change", "changes"),
                counts.blocked,
                plural(counts.blocked, "dependency needs", "dependencies need"),
            )
        } else if security > 0 {
            format!(
                "> **{}, prepared for review.** upd prepared {changes} dependency {} across {files}, including {security} security {}.",
                if security == 1 {
                    "A security fix"
                } else {
                    "Security fixes"
                },
                plural(changes, "change", "changes"),
                plural(security, "fix", "fixes"),
            )
        } else if counts.updates_major > 0 {
            format!(
                "> **A substantial upgrade, prepared for review.** upd moved {} dependencies forward, including {} major-version {}.",
                counts.updates,
                counts.updates_major,
                plural(counts.updates_major, "jump", "jumps"),
            )
        } else if counts.updates == 0 && counts.normalized > 0 {
            format!(
                "> **A tidy normalization, already prepared.** upd normalized {} dependency {} across {files}.",
                counts.normalized,
                plural(counts.normalized, "specifier", "specifiers"),
            )
        } else if self.validation.repository_command_configured {
            format!(
                "> **A tidy upgrade, already prepared.** upd moved {} dependency {} forward across {files}.",
                counts.updates,
                plural(counts.updates, "update", "updates"),
            )
        } else {
            format!(
                "> **A dependency upgrade, prepared for review.** upd moved {} dependency {} forward across {files}.",
                counts.updates,
                plural(counts.updates, "update", "updates"),
            )
        };
        let validation = if self.validation.repository_command_configured {
            "project validation and proposal integrity passed"
        } else {
            "proposal integrity passed; no project-specific command was configured"
        };
        let major_lane = match &self.major_lane {
            Some(MajorLane::Linked {
                branch,
                merge_requests,
                held,
            }) if !held.is_empty() => format!(
                "\n- Left to the major-upgrade lane on {}: {} ([open major-upgrade merge requests]({merge_requests}))",
                code(branch),
                held.len(),
            ),
            _ => String::new(),
        };
        let security = match &self.security {
            Some(security) if !security.is_empty() => security.evidence_lines(),
            _ => String::new(),
        };
        format!(
            "{BRAND}\n\n{header}{}{}{}\n\n{security}- Major-version jumps: {}\n- Normalized specifiers: {}\n- Saved for a deliberate upgrade: {}{major_lane}\n- Needs attention: {}\n- Validation: {validation}\n\nThe detailed presentation exceeded the configured body budget, so complete decisions and evidence are retained in the pipeline artifact.\n\n> Review the project pipeline before merging.",
            self.never_merged_notice(),
            self.go_raised_notice(),
            self.left_out_notice(),
            counts.updates_major,
            counts.normalized,
            counts.policy_holds,
            counts.blocked + self.security_attention(),
        )
    }
}

/// One-line account of an update report for the job log.
pub fn summary_line(report: &Value) -> Shaped<String> {
    let summary = field(report, "summary")?;
    let value = |key: &str| field(summary, key).map(interpolate);
    let or_zero =
        |key: &str| field(summary, key).map(|value| interpolate(&or_else(value, 0.into())));
    Ok(format!(
        "upd: {} update(s), {} normalized specifier(s), {} changed file(s), {} held back, {} capped, {} error(s)",
        value("updates_total")?,
        or_zero("normalized")?,
        value("files_with_changes")?,
        or_zero("held_back")?,
        or_zero("capped")?,
        value("errors")?,
    ))
}

/// Whether the report records no errors. An absent count means none.
pub fn report_is_error_free(report: &Value) -> Shaped<bool> {
    let errors = or_else(field(field(report, "summary")?, "errors")?, 0.into());
    Ok(errors.as_f64() == Some(0.0))
}

/// The error kind of a lookup a registry throttled.
const RATE_LIMIT: &str = "rate_limit";

/// The dependencies a registry's rate limit left unchecked, when those are
/// the only errors the update reports; `None` when it reports none, or any
/// other. A throttled lookup says nothing about its dependency, which stays
/// as it was found, while every other error leaves the rest of the report in
/// doubt.
pub fn rate_limited_only(report: &Value) -> Shaped<Option<Vec<BlockedRow>>> {
    let mut rows = Vec::new();
    let mut listed = 0usize;
    for file in each_optional(field(report, "files")?) {
        let path = clean_or(field(file, "path")?, UNKNOWN_FILE, 160);
        for error in each_or_empty(field(file, "errors")?)? {
            listed += 1;
            if field(error, "kind")?.as_str() != Some(RATE_LIMIT) {
                return Ok(None);
            }
            rows.push(BlockedRow {
                package: clean_or(field(error, "package")?, UNKNOWN_DEPENDENCY, 160),
                current: UNKNOWN.to_string(),
                reason: format!(
                    "not checked: {}",
                    clean_or(
                        field(error, "message")?,
                        "the registry rate limited the lookup",
                        220
                    )
                ),
                path: path.clone(),
            });
        }
    }
    // The summary counts every error of the run, so a count the files do not
    // account for is an error of another kind.
    let counted = field(field(report, "summary")?, "errors")?.as_f64();
    if rows.is_empty() || counted != Some(listed as f64) {
        return Ok(None);
    }
    unique_by(&mut rows, |row| {
        (row.package.clone(), row.reason.clone(), row.path.clone())
    });
    Ok(Some(rows))
}

fn update_rows(report: &Value) -> Shaped<Vec<UpdateRow>> {
    let mut rows = Vec::new();
    for file in each_optional(field(report, "files")?) {
        let path = clean_or(field(file, "path")?, UNKNOWN_FILE, 160);
        for update in each_optional(field(file, "updates")?) {
            let status = field(update, "status")?;
            let listed = status.is_null()
                || status.as_str() == Some("applied")
                || status.as_str() == Some("pending_relock");
            if !listed {
                continue;
            }
            rows.push(UpdateRow {
                package: clean_or(field(update, "package")?, UNKNOWN_DEPENDENCY, 160),
                current: clean_or(field(update, "current")?, UNKNOWN, 160),
                latest: clean_or(field(update, "latest")?, UNKNOWN, 160),
                bump: clean_or(field(update, "bump")?, UNKNOWN, 32),
                path: path.clone(),
                status: clean_or(status, "applied", 32),
            });
        }
    }
    unique_by(&mut rows, |row| {
        (
            row.package.clone(),
            row.current.clone(),
            row.latest.clone(),
            row.path.clone(),
            row.status.clone(),
        )
    });
    rows.sort_by(|a, b| {
        (&a.package, &a.path, &a.current, &a.latest)
            .cmp(&(&b.package, &b.path, &b.current, &b.latest))
    });
    Ok(rows)
}

fn annotation_rows(report: &Value) -> Shaped<Vec<AnnotationRow>> {
    let mut rows = Vec::new();
    for file in each_optional(field(report, "files")?) {
        let path = clean_or(field(file, "path")?, UNKNOWN_FILE, 160);
        for annotation in each_optional(field(file, "annotations")?) {
            rows.push(AnnotationRow {
                package: clean_or(field(annotation, "package")?, UNKNOWN_DEPENDENCY, 160),
                version: clean_or(field(annotation, "version")?, UNKNOWN, 160),
                path: path.clone(),
            });
        }
    }
    unique_by(&mut rows, |row| {
        (row.package.clone(), row.version.clone(), row.path.clone())
    });
    rows.sort_by(|a, b| (&a.package, &a.path).cmp(&(&b.package, &b.path)));
    Ok(rows)
}

fn normalized_rows(report: &Value) -> Shaped<Vec<NormalizedRow>> {
    let mut rows = Vec::new();
    for file in each_optional(field(report, "files")?) {
        let path = clean_or(field(file, "path")?, UNKNOWN_FILE, 160);
        for entry in each_optional(field(file, "normalized")?) {
            let previous = field(entry, "previous_spec")?;
            rows.push(NormalizedRow {
                package: clean_or(field(entry, "package")?, UNKNOWN_DEPENDENCY, 160),
                previous: if previous.is_null() {
                    "(no specifier)".to_string()
                } else {
                    clean(previous, 160)
                },
                new: clean_or(field(entry, "new_spec")?, UNKNOWN, 160),
                version: clean_or(field(entry, "version")?, UNKNOWN, 160),
                path: path.clone(),
                line: field(entry, "line")?.clone(),
            });
        }
    }
    rows.sort_by(|a, b| {
        a.package
            .cmp(&b.package)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| jq_cmp(&a.line, &b.line))
    });
    Ok(rows)
}

fn policy_rows(report: &Value) -> Shaped<Vec<PolicyRow>> {
    let mut rows = Vec::new();
    let files = each_optional(field(report, "files")?);
    for file in &files {
        let path = clean_or(field(file, "path")?, UNKNOWN_FILE, 160);
        for held in each_or_empty(field(file, "held_back")?)? {
            let chosen = field(held, "chosen")?;
            let selected = if truthy(chosen) {
                chosen
            } else {
                field(held, "current")?
            };
            rows.push(PolicyRow {
                kind: "cooldown".to_string(),
                package: clean_or(field(held, "package")?, UNKNOWN_DEPENDENCY, 160),
                selected: clean_or(selected, UNKNOWN, 160),
                available: clean_or(field(held, "skipped_latest")?, UNKNOWN, 160),
                path: path.clone(),
                capped_major: false,
            });
        }
        for skipped in each_or_empty(field(file, "skipped_by_cooldown")?)? {
            rows.push(PolicyRow {
                kind: "cooldown".to_string(),
                package: clean_or(field(skipped, "package")?, UNKNOWN_DEPENDENCY, 160),
                selected: clean_or(field(skipped, "current")?, UNKNOWN, 160),
                available: clean_or(field(skipped, "skipped_latest")?, UNKNOWN, 160),
                path: path.clone(),
                capped_major: false,
            });
        }
        for capped in each_or_empty(field(file, "capped")?)? {
            rows.push(PolicyRow {
                kind: BUMP_CEILING.to_string(),
                package: clean_or(field(capped, "package")?, UNKNOWN_DEPENDENCY, 160),
                selected: clean_or(field(capped, "current")?, UNKNOWN, 160),
                available: clean_or(field(capped, "available")?, UNKNOWN, 160),
                path: path.clone(),
                // The report classifies the step by the ecosystem's own
                // rules; a hold `--strict-bump` made is never a major the
                // ceiling held.
                capped_major: field(capped, "bump")?.as_str() == Some("major")
                    && field(capped, "reason")?.is_null(),
            });
        }
    }
    unique_by(&mut rows, |row| {
        (
            row.kind.clone(),
            row.package.clone(),
            row.selected.clone(),
            row.available.clone(),
            row.path.clone(),
        )
    });
    for file in &files {
        let path = clean_or(field(file, "path")?, UNKNOWN_FILE, 160);
        for entry in each_or_empty(field(file, "normalized")?)? {
            let skipped_latest = field(entry, "skipped_latest")?;
            if skipped_latest.is_null() {
                continue;
            }
            rows.push(PolicyRow {
                kind: "cooldown".to_string(),
                package: clean_or(field(entry, "package")?, UNKNOWN_DEPENDENCY, 160),
                selected: clean_or(field(entry, "version")?, UNKNOWN, 160),
                available: clean(skipped_latest, 160),
                path: path.clone(),
                capped_major: false,
            });
        }
    }
    rows.sort_by(|a, b| (&a.kind, &a.package, &a.path).cmp(&(&b.kind, &b.package, &b.path)));
    Ok(rows)
}

fn blocked_rows(report: &Value) -> Shaped<Vec<BlockedRow>> {
    let mut rows = Vec::new();
    let files = each_optional(field(report, "files")?);
    for file in &files {
        let path = clean_or(field(file, "path")?, UNKNOWN_FILE, 160);
        for skipped in each_or_empty(field(file, "skipped")?)? {
            if field(skipped, "status")?.as_str() != Some("blocked") {
                continue;
            }
            let message = field(skipped, "message")?;
            let reason = if truthy(message) {
                message
            } else {
                field(skipped, "reason")?
            };
            rows.push(BlockedRow {
                package: clean_or(field(skipped, "package")?, UNKNOWN_DEPENDENCY, 160),
                current: clean_or(field(skipped, "current")?, UNKNOWN, 160),
                reason: clean_or(reason, "blocked by a safety condition", 240),
                path: path.clone(),
            });
        }
    }
    for file in &files {
        let path = clean_or(field(file, "path")?, UNKNOWN_FILE, 160);
        for update in each_optional(field(file, "updates")?) {
            let status = field(update, "status")?.as_str();
            if status != Some("unfixable") && status != Some("skipped") {
                continue;
            }
            rows.push(BlockedRow {
                package: clean_or(field(update, "package")?, UNKNOWN_DEPENDENCY, 160),
                current: clean_or(field(update, "current")?, UNKNOWN, 160),
                reason: clean_or(
                    field(update, "error")?,
                    "upd could not apply this update safely",
                    240,
                ),
                path: path.clone(),
            });
        }
    }
    rows.extend(rate_limited_only(report)?.unwrap_or_default());
    unique_by(&mut rows, |row| {
        (
            row.package.clone(),
            row.current.clone(),
            row.reason.clone(),
            row.path.clone(),
        )
    });
    rows.sort_by(|a, b| (&a.package, &a.path, &a.reason).cmp(&(&b.package, &b.path, &b.reason)));
    Ok(rows)
}

fn configured_or_repository(value: &str, limit: usize) -> String {
    if value.is_empty() {
        "repository configuration".to_string()
    } else {
        clean_str(value, limit)
    }
}

/// Reads `key` from an object. An absent key, or a null container, reads as
/// null; any other container cannot have fields and is a shape error.
fn field<'a>(value: &'a Value, key: &str) -> Shaped<&'a Value> {
    static NULL: Value = Value::Null;
    match value {
        Value::Object(map) => Ok(map.get(key).unwrap_or(&NULL)),
        Value::Null => Ok(&NULL),
        other => Err(ReportShapeError(format!(
            "expected an object with \"{key}\", found {}",
            type_name(other)
        ))),
    }
}

/// Members of an optional collection: array elements or object values, and
/// nothing for anything else.
fn each_optional(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(map) => map.values().collect(),
        _ => Vec::new(),
    }
}

/// Members of a collection that may be absent (null or false) but must
/// otherwise be an array or object.
fn each_or_empty(value: &Value) -> Shaped<Vec<&Value>> {
    match value {
        Value::Null | Value::Bool(false) => Ok(Vec::new()),
        Value::Array(_) | Value::Object(_) => Ok(each_optional(value)),
        other => Err(ReportShapeError(format!(
            "expected a list, found {}",
            type_name(other)
        ))),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Anything but null and false.
fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

fn or_else(value: &Value, fallback: Value) -> Value {
    if truthy(value) {
        value.clone()
    } else {
        fallback
    }
}

fn clean_or(value: &Value, fallback: &str, limit: usize) -> String {
    if truthy(value) {
        clean(value, limit)
    } else {
        clean_str(fallback, limit)
    }
}

/// Text form used when a value is spliced into prose: strings as they are,
/// anything else as compact JSON.
fn interpolate(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Single-line, bounded text for a value: null becomes empty, control and
/// bidirectional-override characters become spaces, whitespace runs collapse
/// to one space, the ends are trimmed, and the result keeps at most `limit`
/// characters.
pub fn clean(value: &Value, limit: usize) -> String {
    match value {
        Value::Null => String::new(),
        other => clean_str(&interpolate(other), limit),
    }
}

fn clean_str(text: &str, limit: usize) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        let ch = if is_neutralized(ch) { ' ' } else { ch };
        if is_space(ch) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(ch);
            in_space = false;
        }
    }
    let trimmed = collapsed.strip_prefix(' ').unwrap_or(&collapsed);
    let trimmed = trimmed.strip_suffix(' ').unwrap_or(trimmed);
    trimmed.chars().take(limit).collect()
}

/// Controls and the bidirectional embedding, override and isolate characters.
fn is_neutralized(ch: char) -> bool {
    matches!(ch, '\u{00}'..='\u{1f}' | '\u{7f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The whitespace class runs are collapsed over: ASCII whitespace and the
/// Unicode space separators, including line and paragraph separators.
fn is_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n'
            | '\u{0b}'
            | '\u{0c}'
            | '\r'
            | ' '
            | '\u{85}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// Escapes text for a Markdown table cell: HTML-significant characters and
/// every Markdown character that could start emphasis, code, a link or a cell
/// boundary become character references.
pub fn md(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            '`' => out.push_str("&#96;"),
            '*' => out.push_str("&#42;"),
            '_' => out.push_str("&#95;"),
            '[' => out.push_str("&#91;"),
            ']' => out.push_str("&#93;"),
            '|' => out.push_str("&#124;"),
            '\\' => out.push_str("&#92;"),
            other => out.push(other),
        }
    }
    out
}

fn code(text: &str) -> String {
    format!("<code>{}</code>", md(text))
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

fn table<T>(rows: &[T], limit: usize, line: impl Fn(&T) -> String) -> String {
    rows.iter()
        .take(limit)
        .map(line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// `[A-Za-z0-9@][A-Za-z0-9._@/+-]{0,79}`: a package name safe to put in a
/// commit-style title verbatim.
fn is_title_package(text: &str) -> bool {
    title_token(
        text,
        |c| c.is_ascii_alphanumeric() || c == '@',
        |c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '/' | '+' | '-'),
    )
}

/// `[A-Za-z0-9][A-Za-z0-9._:+-]{0,79}`: a version safe to put in a title.
fn is_title_version(text: &str) -> bool {
    title_token(
        text,
        |c| c.is_ascii_alphanumeric(),
        |c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '+' | '-'),
    )
}

fn title_token(text: &str, first: impl Fn(char) -> bool, rest: impl Fn(char) -> bool) -> bool {
    let mut chars = text.chars();
    let Some(head) = chars.next() else {
        return false;
    };
    first(head) && text.chars().count() <= 80 && chars.all(rest)
}

/// Keeps the first row of each key, leaving rows sorted by that key.
fn unique_by<T, K: Ord>(rows: &mut Vec<T>, key: impl Fn(&T) -> K) {
    rows.sort_by_key(|row| key(row));
    rows.dedup_by(|later, earlier| key(later) == key(earlier));
}

/// Total order over JSON values: null, false, true, numbers, strings, arrays,
/// objects; arrays element by element, objects by their sorted keys and then
/// their values.
fn jq_cmp(a: &Value, b: &Value) -> Ordering {
    fn rank(value: &Value) -> u8 {
        match value {
            Value::Null => 0,
            Value::Bool(false) => 1,
            Value::Bool(true) => 2,
            Value::Number(_) => 3,
            Value::String(_) => 4,
            Value::Array(_) => 5,
            Value::Object(_) => 6,
        }
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0));
            x.partial_cmp(&y).unwrap_or(Ordering::Equal)
        }
        (Value::String(x), Value::String(y)) => x.cmp(y),
        (Value::Array(x), Value::Array(y)) => x
            .iter()
            .zip(y)
            .map(|(x, y)| jq_cmp(x, y))
            .find(|order| order.is_ne())
            .unwrap_or_else(|| x.len().cmp(&y.len())),
        (Value::Object(x), Value::Object(y)) => {
            let mut x_keys: Vec<&String> = x.keys().collect();
            let mut y_keys: Vec<&String> = y.keys().collect();
            x_keys.sort();
            y_keys.sort();
            x_keys.cmp(&y_keys).then_with(|| {
                x_keys
                    .iter()
                    .map(|key| jq_cmp(&x[*key], &y[*key]))
                    .find(|order| order.is_ne())
                    .unwrap_or(Ordering::Equal)
            })
        }
        _ => rank(a).cmp(&rank(b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clean_neutralizes_controls_and_collapses_whitespace() {
        assert_eq!(clean(&json!("  a\tb\u{202e}c\n\n d  "), 160), "a b c d");
        assert_eq!(clean(&json!("a\u{00a0}\u{3000}b"), 160), "a b");
        assert_eq!(clean(&json!(null), 160), "");
        assert_eq!(clean(&json!(3), 160), "3");
        assert_eq!(clean(&json!(true), 160), "true");
    }

    #[test]
    fn clean_keeps_zero_width_characters_that_are_not_whitespace() {
        assert_eq!(
            clean(&json!("a\u{200b}b\u{feff}c"), 160),
            "a\u{200b}b\u{feff}c"
        );
    }

    #[test]
    fn clean_truncates_by_character_not_byte() {
        assert_eq!(clean(&json!("héllo😀wörld"), 6), "héllo😀");
    }

    #[test]
    fn md_escapes_markup_and_table_syntax() {
        assert_eq!(
            md("<a href='x'>&\"`*_[]|\\"),
            "&lt;a href=&apos;x&apos;&gt;&amp;&quot;&#96;&#42;&#95;&#91;&#93;&#124;&#92;"
        );
    }

    #[test]
    fn jq_order_ranks_types_then_values() {
        let mut values = vec![
            json!({"a": 1}),
            json!([1]),
            json!("b"),
            json!("B"),
            json!(10),
            json!(2),
            json!(true),
            json!(false),
            json!(null),
        ];
        values.sort_by(jq_cmp);
        assert_eq!(
            values,
            vec![
                json!(null),
                json!(false),
                json!(true),
                json!(2),
                json!(10),
                json!("B"),
                json!("b"),
                json!([1]),
                json!({"a": 1}),
            ]
        );
    }

    /// An update report whose one file lists `errors`, counted as `counted`.
    fn report_with_errors(errors: Value, counted: u64) -> Value {
        json!({
            "files": [{"path": "Dockerfile", "errors": errors}],
            "summary": {"errors": counted},
        })
    }

    fn throttled(package: &str) -> Value {
        json!({
            "file": "Dockerfile",
            "package": package,
            "kind": "rate_limit",
            "message": format!("{package}: GitHub rate limit reached"),
        })
    }

    #[test]
    fn a_report_of_only_rate_limited_lookups_names_each_unchecked_dependency() {
        let report = report_with_errors(json!([throttled("acme/tool"), throttled("acme/lib")]), 2);
        let rows = rate_limited_only(&report).unwrap().expect("tolerated");
        let listed: Vec<_> = rows
            .iter()
            .map(|row| (row.package.as_str(), row.reason.as_str(), row.path.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                (
                    "acme/lib",
                    "not checked: acme/lib: GitHub rate limit reached",
                    "Dockerfile"
                ),
                (
                    "acme/tool",
                    "not checked: acme/tool: GitHub rate limit reached",
                    "Dockerfile"
                ),
            ]
        );
        let blocked = blocked_rows(&report).unwrap();
        assert_eq!(blocked.len(), 2, "the unchecked rows need attention");
    }

    #[test]
    fn an_error_of_another_kind_beside_a_rate_limit_is_not_tolerated() {
        let other = json!({"file": "Dockerfile", "kind": "registry", "message": "HTTP 403"});
        let report = report_with_errors(json!([throttled("acme/tool"), other]), 2);
        assert!(rate_limited_only(&report).unwrap().is_none());
        assert!(blocked_rows(&report).unwrap().is_empty());
    }

    #[test]
    fn an_error_the_files_do_not_list_is_not_tolerated() {
        let report = report_with_errors(json!([throttled("acme/tool")]), 2);
        assert!(rate_limited_only(&report).unwrap().is_none());
    }

    #[test]
    fn a_report_without_errors_has_no_unchecked_dependencies() {
        let report = report_with_errors(json!([]), 0);
        assert!(rate_limited_only(&report).unwrap().is_none());
    }

    #[test]
    fn unique_by_keeps_the_first_row_of_each_key() {
        let mut rows = vec![("b", 1), ("a", 2), ("b", 3), ("a", 4)];
        unique_by(&mut rows, |row| row.0);
        assert_eq!(rows, vec![("a", 2), ("b", 1)]);
    }

    #[test]
    fn title_tokens_follow_the_commit_title_alphabet() {
        assert!(is_title_package("@scope/name"));
        assert!(!is_title_package("-leading"));
        assert!(!is_title_package(&"a".repeat(81)));
        assert!(is_title_package(&"a".repeat(80)));
        assert!(is_title_version("1.2.3+build"));
        assert!(!is_title_version("v1 2"));
    }

    #[test]
    fn a_file_entry_that_is_not_an_object_is_a_shape_error() {
        let context = Context {
            min_age: "",
            max_bump: "",
            lock: false,
            auto_merge: false,
            validation_configured: false,
            changed: true,
            changed_paths: &[],
            lane: Lane::Ordinary,
            security: None,
            left_out: &[],
            base: Base::Latest,
        };
        let report = json!({"files": ["dependency.txt"], "summary": {}});
        assert!(Presentation::from_report(&report, &context).is_err());
        let report = json!({"files": [{"held_back": "x"}], "summary": {}});
        assert!(Presentation::from_report(&report, &context).is_err());
    }

    #[test]
    fn missing_sections_read_as_empty() {
        let context = Context {
            min_age: "7d",
            max_bump: "",
            lock: false,
            auto_merge: false,
            validation_configured: false,
            changed: false,
            changed_paths: &[],
            lane: Lane::Ordinary,
            security: None,
            left_out: &[],
            base: Base::Latest,
        };
        let report = json!({"files": "none", "summary": {"warnings": 2}});
        let presentation = Presentation::from_report(&report, &context).unwrap();
        assert_eq!(presentation.state, "clean");
        assert_eq!(presentation.counts.warnings, json!(2));
        assert_eq!(presentation.counts.not_examined, json!(0));
        assert_eq!(presentation.policy.min_age, "7d");
        assert_eq!(presentation.policy.max_bump, "repository configuration");
        assert_eq!(
            presentation.title,
            "chore(deps): refresh dependency metadata"
        );
    }

    #[test]
    fn summary_line_defaults_optional_counts_to_zero() {
        let report = json!({"summary": {"updates_total": 2, "files_with_changes": 1, "errors": 0}});
        assert_eq!(
            summary_line(&report).unwrap(),
            "upd: 2 update(s), 0 normalized specifier(s), 1 changed file(s), 0 held back, 0 capped, 0 error(s)"
        );
    }

    #[test]
    fn error_gate_treats_only_a_zero_count_as_clean() {
        assert!(report_is_error_free(&json!({"summary": {"errors": 0}})).unwrap());
        assert!(report_is_error_free(&json!({"summary": {}})).unwrap());
        assert!(!report_is_error_free(&json!({"summary": {"errors": 1}})).unwrap());
        assert!(!report_is_error_free(&json!({"summary": {"errors": "0"}})).unwrap());
    }

    fn security_title(fixes: Value, vulnerabilities: Value, refreshes: bool) -> String {
        with_security(fixes, vulnerabilities, refreshes).title
    }

    fn with_security(fixes: Value, vulnerabilities: Value, refreshes: bool) -> Presentation {
        let security = Security::from_report(
            &json!({
                "vulnerabilities": vulnerabilities,
                "fixes": fixes,
            }),
            true,
        )
        .unwrap();
        let files = if refreshes {
            json!([{"path": "dependency.txt", "updates": [
                {"package": "example", "current": "1.0.0", "latest": "1.1.0", "bump": "minor"}
            ]}])
        } else {
            json!([])
        };
        let context = Context {
            min_age: "7d",
            max_bump: "minor",
            lock: false,
            auto_merge: false,
            validation_configured: false,
            changed: true,
            changed_paths: &["package.json".to_string()],
            lane: Lane::Ordinary,
            security: Some(&security),
            left_out: &[],
            base: Base::Latest,
        };
        Presentation::from_report(&json!({"files": files, "summary": {}}), &context).unwrap()
    }

    #[test]
    fn a_security_title_resolves_only_in_packages_left_with_no_vulnerable_occurrence() {
        let title = security_title(
            json!([
                applied("lru"),
                {"package": "lru", "from_version": "0.16.0", "path": "Cargo.lock", "status": "blocked"},
                applied("time"),
            ]),
            json!([advisory("lru", "RUSTSEC-1"), advisory("time", "RUSTSEC-2")]),
            false,
        );
        assert_eq!(title, "fix(security): resolve advisory in time");
    }

    #[test]
    fn the_fallback_description_keeps_the_pending_relock_caveat() {
        let presentation = with_security(
            json!([{"package": "lodash", "from_version": "1.0.0", "to_version": "1.0.1",
                    "path": "package.json", "status": "pending_relock"}]),
            json!([advisory("lodash", "GHSA-1")]),
            false,
        );
        let fallback = presentation.fallback_description();
        assert!(
            fallback.contains(
                "- Security fixes: 1 (1 awaiting lockfile regeneration)\n- Advisories resolved: 1\n- Advisories without a fix: 0\n"
            ),
            "{fallback}"
        );
    }

    /// A raised `go` line and a missing lock tool reach both descriptions
    /// and the artifact, with repository text escaped.
    #[test]
    fn a_raised_go_line_and_a_missing_lock_tool_are_named() {
        let left_out = [LeftOut {
            ecosystem: "go".to_string(),
            lockfiles: vec!["svc/go.sum".to_string()],
            missing_tool: Some("go".to_string()),
        }];
        let context = Context {
            min_age: "",
            max_bump: "",
            lock: true,
            auto_merge: false,
            validation_configured: false,
            changed: true,
            changed_paths: &[],
            lane: Lane::Ordinary,
            security: None,
            left_out: &left_out,
            base: Base::Latest,
        };
        let report = json!({"files": [], "summary": {}});
        let mut presentation = Presentation::from_report(&report, &context).unwrap();
        presentation.set_go_raised(&[
            GoRaise {
                path: "app/go.mod".to_string(),
                from: Some("1.22".to_string()),
                to: "1.26.0".to_string(),
            },
            GoRaise {
                path: "<b>x</b>/go.mod".to_string(),
                from: None,
                to: "1.21".to_string(),
            },
        ]);
        let raised = "> **Go version raised.** Regenerating <code>app/go.mod</code> raised its `go` line from <code>1.22</code> to <code>1.26.0</code>. `go mod tidy` raises it when a module the project requires declares a newer one, so building the project after this merge needs Go 1.26.0 or newer.";
        let missing = "> **Not covered: <code>go</code>.** upd has updates for it, but the lock image has no <code>go</code> to regenerate <code>svc/go.sum</code>.";
        for description in [
            presentation.full_description(),
            presentation.fallback_description(),
        ] {
            assert!(description.contains(raised), "{description}");
            assert!(description.contains(missing), "{description}");
            assert!(
                description.contains("raised its `go` line to <code>1.21</code>"),
                "{description}"
            );
            assert!(!description.contains("<b>"), "{description}");
        }
        let artifact: Value = serde_json::from_str(&presentation.to_artifact()).unwrap();
        assert_eq!(artifact["left_out"][0]["missing_tool"], "go");
        assert_eq!(
            artifact["go_raised"][0],
            json!({"path": "app/go.mod", "from": "1.22", "to": "1.26.0"})
        );
        assert!(artifact["go_raised"][1].get("from").is_none());
    }

    fn applied(package: &str) -> Value {
        json!({"package": package, "from_version": "1.0.0", "to_version": "1.0.1",
               "path": "package.json", "status": "applied"})
    }

    fn advisory(package: &str, id: &str) -> Value {
        json!({"package": package, "id": id, "severity": "High"})
    }

    #[test]
    fn a_security_title_counts_resolved_advisories_and_names_a_lone_package() {
        let lodash = json!([applied("lodash")]);
        assert_eq!(
            security_title(lodash.clone(), json!([advisory("lodash", "GHSA-1")]), false),
            "fix(security): resolve advisory in lodash"
        );
        assert_eq!(
            security_title(
                lodash.clone(),
                json!([advisory("lodash", "GHSA-1"), advisory("lodash", "GHSA-2")]),
                false
            ),
            "fix(security): resolve 2 advisories in lodash"
        );
        assert_eq!(
            security_title(
                json!([applied("a"), applied("b")]),
                json!([advisory("a", "GHSA-1"), advisory("b", "GHSA-2")]),
                false
            ),
            "fix(security): resolve 2 advisories in 2 dependencies"
        );
        assert_eq!(
            security_title(lodash, json!([advisory("lodash", "GHSA-1")]), true),
            "fix(security): resolve an advisory and refresh dependencies"
        );
    }

    #[test]
    fn a_security_title_without_a_resolved_advisory_names_the_update_only() {
        assert_eq!(
            security_title(json!([applied("lodash")]), json!([]), false),
            "fix(security): update vulnerable lodash"
        );
        assert_eq!(
            security_title(json!([applied("lodash")]), json!([]), true),
            "fix(security): update vulnerable lodash and refresh dependencies"
        );
        assert_eq!(
            security_title(json!([applied("<b>x</b>")]), json!([]), false),
            "fix(security): update a vulnerable dependency"
        );
    }

    #[test]
    fn a_security_step_without_fixes_leaves_the_ordinary_title() {
        let title = security_title(
            json!([{"package": "gone", "from_version": "1.0.0", "status": "unfixable"}]),
            json!([advisory("gone", "GHSA-1")]),
            true,
        );
        assert_eq!(title, "chore(deps): refresh example to 1.1.0");
    }

    /// The verification heading of a validated refresh whose security step
    /// found `fixes` for the advisory in `gone`.
    fn validated_heading(fixes: Value) -> String {
        let security = Security::from_report(
            &json!({"vulnerabilities": [advisory("gone", "GHSA-1")], "fixes": fixes}),
            true,
        )
        .unwrap();
        let context = Context {
            min_age: "7d",
            max_bump: "minor",
            lock: false,
            auto_merge: false,
            validation_configured: true,
            changed: true,
            changed_paths: &["dependency.txt".to_string()],
            lane: Lane::Ordinary,
            security: Some(&security),
            left_out: &[],
            base: Base::Latest,
        };
        let files = json!([{"path": "dependency.txt", "updates": [
            {"package": "example", "current": "1.0.0", "latest": "1.0.1", "bump": "patch"}
        ]}]);
        let presentation =
            Presentation::from_report(&json!({"files": files, "summary": {}}), &context).unwrap();
        presentation
            .confidence()
            .lines()
            .next()
            .unwrap()
            .to_string()
    }

    #[test]
    fn an_advisory_without_a_fix_is_not_a_comfortable_review() {
        assert_eq!(
            validated_heading(json!([
                {"package": "gone", "from_version": "1.0.0", "status": "unfixable"}
            ])),
            "### What upd verified"
        );
        assert_eq!(
            validated_heading(json!([applied("gone")])),
            "### Why this is a comfortable review"
        );
    }
}
