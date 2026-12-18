//! JSON output format for `--format json`.
//!
//! Defines the stable schema emitted by `upd update`, `upd align`, and
//! `upd audit` when `--format json` is passed. The schema is part of the
//! public CLI contract: additive changes are allowed, field renames are
//! breaking.

use crate::align::{PackageAlignment, PackageOccurrence};
use crate::annotation::AnnotationSource;
use crate::audit::{AuditResult, Vulnerability};
use crate::cooldown::CooldownPolicy;
use crate::path_display::display_path;
use crate::updater::{FileType, UpdateResult, cooldown_lang_key, ecosystem_key};
use chrono::Duration;
use serde::Serialize;
use std::path::Path;

/// A structured error entry in the JSON output.
///
/// Replaces the former `errors: Vec<String>` with typed objects so that
/// consumers can programmatically distinguish network failures from parse
/// errors without string-matching.
#[derive(Debug, Serialize, Clone)]
pub struct ErrorEntry {
    /// Path of the file being processed when the error occurred, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Package name involved in the error, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Machine-readable error category.
    pub kind: &'static str,
    /// Human-readable error description.
    pub message: String,
}

impl ErrorEntry {
    /// Construct an error with a known file path.
    ///
    /// The `kind` argument is one of the documented error categories:
    /// `"network"`, `"rate_limit"` (a registry throttled the lookup, which
    /// says nothing about the dependency), `"parse"`, `"registry"`, `"io"`,
    /// `"lockfile"` (the file's lockfile could not be refreshed under
    /// `--lock`), or `"other"`.
    pub fn with_file(
        file: impl Into<String>,
        kind: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            file: Some(file.into()),
            package: None,
            kind,
            message: message.into(),
        }
    }
}

/// One update error of a file, classified, naming its dependency when the
/// message is a throttled lookup of the form `<dependency>: <rate limit>`.
fn update_error(file: String, message: &str) -> ErrorEntry {
    let kind = classify_update_error(message);
    let package = (kind == "rate_limit")
        .then(|| {
            let (package, _) = message
                .split_once(&format!(": {}", crate::registry::GITHUB_RATE_LIMIT))
                .or_else(|| message.split_once(": Rate limited while fetching"))?;
            (!package.is_empty() && !package.contains(": ")).then(|| package.to_string())
        })
        .flatten();
    ErrorEntry {
        file: Some(file),
        package,
        kind,
        message: message.to_string(),
    }
}

fn classify_update_error(message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if message.contains(crate::registry::GITHUB_RATE_LIMIT)
        || message.contains("Rate limited while fetching")
    {
        "rate_limit"
    } else if lower.contains("error sending request")
        || lower.contains("timed out")
        || lower.contains("connection")
    {
        "network"
    } else if lower.contains("http ")
        || lower.contains("registry")
        || lower.contains("failed to resolve target sha")
        || lower.contains("failed to verify current sha pin")
        || lower.contains("ref not found")
    {
        "registry"
    } else if lower.contains("parse")
        || lower.contains("invalid version")
        || lower.contains("cannot normalize")
    {
        "parse"
    } else if lower.contains("permission denied") || lower.contains("failed to read") {
        "io"
    } else {
        "other"
    }
}

/// Wire-level representation of a dependency file and what `upd update`
/// would or did do to it.
#[derive(Debug, Serialize)]
pub struct UpdateFileReport {
    pub path: String,
    pub file_type: &'static str,
    pub lang: &'static str,
    pub updates: Vec<UpdateEntry>,
    pub pinned: Vec<PinnedEntry>,
    pub ignored: Vec<IgnoredEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checksum_updates: Vec<ChecksumEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_back: Vec<HeldBackEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_by_cooldown: Vec<SkippedByCooldownEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capped: Vec<CappedEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<AnnotationEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub normalized: Vec<NormalizedEntry>,
    pub errors: Vec<ErrorEntry>,
    pub warnings: Vec<String>,
}

/// A checksum edit belonging to one version update, with its release provenance.
#[derive(Debug, Serialize)]
pub struct ChecksumEntry {
    /// Distinguishes an edit from an unchanged companion verified for the new release.
    pub change: &'static str,
    pub package: String,
    pub version_line: usize,
    pub line: usize,
    pub asset: String,
    pub tag: String,
    pub source: String,
    pub current: String,
    pub latest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
}

/// What a failed lockfile refresh under `--lock` made of the writes in the
/// refreshed directory. Neither status counts as an applied update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockWriteStatus {
    /// Every file in the directory is back at its pre-run bytes, so the
    /// writes are gone.
    RolledBack,
    /// A file in the directory could not be put back, so the directory holds
    /// neither its pre-run bytes nor a consistent update. The error names the
    /// file that was not restored.
    Failed,
}

impl LockWriteStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            LockWriteStatus::RolledBack => "rolled_back",
            LockWriteStatus::Failed => "failed",
        }
    }
}

impl UpdateFileReport {
    /// Record that this file's lockfile could not be refreshed under
    /// `--lock`. Every write the file reports takes `status`, so the report
    /// claims neither an edit the file no longer carries nor one that sits
    /// ahead of a lockfile that was never refreshed.
    pub fn record_lock_failure(&mut self, message: &str, status: LockWriteStatus) {
        self.errors.push(ErrorEntry::with_file(
            self.path.clone(),
            "lockfile",
            message,
        ));
        for update in &mut self.updates {
            update.status = Some(status.as_str());
            update.error = Some(message.to_string());
        }
        for pinned in &mut self.pinned {
            pinned.status = Some(status.as_str());
        }
        for checksum in &mut self.checksum_updates {
            checksum.status = Some(status.as_str());
        }
        for normalized in &mut self.normalized {
            normalized.status = Some(status.as_str());
        }
    }
}

/// A dependency whose identity was written into the file without its version
/// changing.
///
/// Separate from `updates`, which records a version moving, and from the
/// up-to-date tally, which counts dependencies the run left as it found them.
/// An annotated dependency is at the same release before and after; what changed
/// is that the file now says which one that is.
#[derive(Debug, Serialize)]
pub struct AnnotationEntry {
    pub package: String,
    /// The release the dependency was found to be at, written as the comment.
    pub version: String,
    /// The immutable reference the annotation describes.
    pub commit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// A complete dependency specifier rewritten to a configured shape.
#[derive(Debug, Serialize)]
pub struct NormalizedEntry {
    pub package: String,
    /// Exact pyproject array containing this declaration.
    pub section: String,
    pub previous_spec: Option<String>,
    pub new_spec: String,
    pub version: String,
    pub pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_latest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_published_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// `"rolled_back"` when a failed lockfile refresh put the file back, so
    /// this rewrite is no longer in it; `"failed"` when a file in its
    /// directory could not be put back (see `LockWriteStatus`). Absent
    /// otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
}

/// `CappedEntry::reason` for a write `--strict-bump` held.
pub const STRICT_BUMP_REASON: &str = "strict-bump";

/// An available update the bump ceiling refused to write.
///
/// Separate from `skipped`, whose entries could not be updated at all, and from
/// the up-to-date tally, which counts dependencies with nothing waiting. `bump`
/// names the step that exceeded the ceiling, so a reader can see what raising
/// `--max-bump` would let through.
///
/// Under `--strict-bump` the same channel carries every write that is not a
/// selected bump (a configured pin, a moved revision, a reshape): `reason` is
/// then `strict-bump` and `write` names the kind of write held. Both are
/// absent for an entry the ceiling held. `bump` is absent only for a held
/// write that steps from no version to another (a reshape, an annotation or
/// an unanchored rewrite).
#[derive(Debug, Serialize)]
pub struct CappedEntry {
    pub package: String,
    pub current: String,
    pub available: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bump: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Annotation source token for an entry whose ecosystem is per-line rather
    /// than per-file. Absent for every entry in a file `upd` has a parser for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct UpdateEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_spec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_spec: Option<String>,
    pub package: String,
    pub current: String,
    pub latest: String,
    pub bump: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Fix method for a version floor (`"uv-constraint"`, `"npm-override"`,
    /// `"cargo-precise"`); absent for a plain manifest update.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<&'static str>,
    /// Outcome status for a version floor (see `FixStatus::as_str`), or for a
    /// manifest update whose lockfile refresh failed under `--lock` (see
    /// `LockWriteStatus`). Absent for a plain manifest update that stands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    /// Guidance for an unfixable floor; resolver stderr for a failed or
    /// rolled-back floor; the refresh error, what was put back and what was
    /// not for a manifest update whose lockfile refresh failed. Absent for a
    /// plain manifest update that stands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Annotation source token for an entry whose ecosystem is per-line rather
    /// than per-file. Absent for every entry in a file `upd` has a parser for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    /// Reference style for ecosystem-specific immutable updates. Present as
    /// `"sha"` for verified GitHub Actions SHA-pin updates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_commit: Option<String>,
}

/// A dependency deliberately left untouched. `status` says which kind of
/// decision that was: `"blocked"` when a safety prerequisite was not satisfied,
/// `"not-examined"` when the dependency was never checked because the feature
/// that reads its kind of pin is off. `reason` is the machine-readable
/// condition callers should branch on within a status.
#[derive(Debug, Serialize)]
pub struct SkippedEntry {
    pub package: String,
    pub current: String,
    pub status: &'static str,
    pub reason: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// A package update held back by cooldown - the chosen version is older than
/// the absolute latest, which was too new.
#[derive(Debug, Serialize)]
pub struct HeldBackEntry {
    pub package: String,
    pub current: String,
    /// The version that was actually written (old enough to pass the cooldown).
    pub chosen: String,
    /// The absolute latest held for being too new or lacking a trusted date.
    pub skipped_latest: String,
    /// RFC 3339 timestamp of when `skipped_latest` was published, or null when unknown.
    pub skipped_published_at: Option<String>,
    /// Cooldown duration that caused the hold-back, in seconds.
    pub cooldown_seconds: i64,
    /// Annotation source token for an entry whose ecosystem is per-line rather
    /// than per-file. Absent for every entry in a file `upd` has a parser for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
}

/// A package skipped by cooldown entirely - every newer version is too new,
/// so the current version is kept.
#[derive(Debug, Serialize)]
pub struct SkippedByCooldownEntry {
    pub package: String,
    pub current: String,
    /// The latest held for being too new or lacking a trustworthy publication date.
    pub skipped_latest: String,
    /// RFC 3339 timestamp of when `skipped_latest` was published, or null when
    /// the registry does not report one. Serialized even when absent so a
    /// consumer can tell "date unknown" from "field not produced".
    pub skipped_published_at: Option<String>,
    /// Cooldown duration that caused the skip, in seconds.
    pub cooldown_seconds: i64,
    /// Annotation source token for an entry whose ecosystem is per-line rather
    /// than per-file. Absent for every entry in a file `upd` has a parser for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct PinnedEntry {
    pub package: String,
    pub current: String,
    pub pinned_to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Annotation source token for an entry whose ecosystem is per-line rather
    /// than per-file. Absent for every entry in a file `upd` has a parser for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    /// `"rolled_back"` when a failed lockfile refresh put the file back, so
    /// this pin is no longer in it; `"failed"` when a file in its directory
    /// could not be put back (see `LockWriteStatus`). Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct IgnoredEntry {
    pub package: String,
    pub current: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Annotation source token for an entry whose ecosystem is per-line rather
    /// than per-file. Absent for every entry in a file `upd` has a parser for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct UpdateSummary {
    pub files_scanned: usize,
    pub files_with_changes: usize,
    pub updates_total: usize,
    pub updates_major: usize,
    pub updates_minor: usize,
    pub updates_patch: usize,
    /// References whose target moved while the reference itself did not: Nix
    /// flake inputs and container image digests. Disjoint from the three
    /// version levels.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub updates_revision: usize,
    /// Dependencies with nothing to update. Always present:
    /// a run that looked at nothing has to read differently from one that found
    /// everything current.
    pub up_to_date: usize,
    pub pinned: usize,
    pub ignored: usize,
    pub errors: usize,
    pub warnings: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub held_back: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_by_cooldown: usize,
    /// Dependencies examined and left alone by a safety condition.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped: usize,
    /// Dependencies never examined, because the feature that reads their kind
    /// of pin is off. Disjoint from `skipped`; both appear in `files[].skipped`
    /// and are told apart there by `status`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub not_examined: usize,
    /// Available updates held back by the `--only-bump` / `--max-bump` ceiling.
    /// Disjoint from every other count here, and never folded into the
    /// up-to-date tally: something is waiting for each one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub capped: usize,
    /// Dependencies whose identity was written into the file without their
    /// version changing, detailed in `files[].annotations[]`. Disjoint from
    /// `updates_total`: nothing moved. Counted as pending work all the same,
    /// because an `--apply` run writes them, so a `--check` run that found any
    /// exits 1.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub annotations: usize,
    /// Specifiers rewritten to the configured `[normalize.pyproject]` shape.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub normalized: usize,
    /// Newer releases `upd` found but has no mechanism to write, each visible
    /// in `files[].updates[]` with `status: "unfixable"` and an `error` naming
    /// the reason. Never folded into the up-to-date tally: a release is
    /// waiting, it just needs a human. Disjoint from `updates_total`, which
    /// counts only entries reflecting an actual or would-be write.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unfixable: usize,
    /// Version floors `upd` has a mechanism to write but was told not to,
    /// each visible in `files[].updates[]` with `status: "skipped"` and an
    /// `error` naming what to drop. Never folded into the up-to-date tally: a
    /// newer release is waiting, and rerunning without the flag that blocked it
    /// writes it. Disjoint from `skipped`, which counts `files[].skipped[]`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_floors: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Serialize)]
pub struct UpdateReport {
    pub command: &'static str,
    pub mode: &'static str,
    pub files: Vec<UpdateFileReport>,
    pub summary: UpdateSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cooldown_notes: Vec<String>,
    /// Run-level selection or discovery warnings, such as an unmatched package
    /// glob or an ancestor lockfile outside the scanned paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Releases a lockfile refresh locked inside the cooldown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lockfile_cooldown: Vec<LockfileCooldownEntry>,
    /// Crates a lockfile refresh locked inside the cooldown and upd moved back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lockfile_holds: Vec<LockfileHold>,
    /// Nested Cargo workspaces (the cargo-fuzz layout: their own `[workspace]`
    /// table and a path dependency back into the root) re-synced, or an
    /// attempt made, after a root Cargo lockfile refresh they depend on
    /// transitively.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested_lockfiles: Vec<NestedLockfileEntry>,
}

/// One nested Cargo workspace's lockfile sync, attempted after a root
/// refresh changed a package it shares through a `path` dependency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NestedLockfileEntry {
    pub manifest: String,
    pub lockfile: String,
    /// `"synced"` or `"blocked"`.
    pub status: &'static str,
    /// Cargo's own reason the sync could not complete; present only when
    /// `status` is `"blocked"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One release a lockfile refresh locked although it was published inside
/// the cooldown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LockfileCooldownEntry {
    pub lockfile: String,
    pub package: String,
    pub version: String,
    pub published_at: chrono::DateTime<chrono::Utc>,
    pub cooldown: String,
    /// Why the release could not be moved back, where upd tried.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A crate moved back in `Cargo.lock` because the refresh locked a release
/// published inside the cooldown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LockfileHold {
    pub lockfile: String,
    pub package: String,
    /// The release the refresh locked.
    pub from: String,
    /// The release it is held at.
    pub to: String,
    /// When `from` was published.
    pub published_at: chrono::DateTime<chrono::Utc>,
    pub cooldown: String,
}

#[derive(Debug, Serialize)]
pub struct AlignOccurrence {
    pub path: String,
    pub file_type: &'static str,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub has_upper_bound: bool,
    pub is_misaligned: bool,
}

#[derive(Debug, Serialize)]
pub struct AlignPackage {
    pub package: String,
    pub lang: &'static str,
    pub highest_version: String,
    pub is_misaligned: bool,
    pub occurrences: Vec<AlignOccurrence>,
}

#[derive(Debug, Serialize)]
pub struct AlignSummary {
    pub files_scanned: usize,
    pub packages: usize,
    pub misaligned_packages: usize,
    pub misaligned_occurrences: usize,
}

#[derive(Debug, Serialize)]
pub struct AlignReport {
    pub command: &'static str,
    pub packages: Vec<AlignPackage>,
    pub summary: AlignSummary,
}

#[derive(Debug, Serialize)]
pub struct AuditVulnerability {
    pub package: String,
    pub version: String,
    pub ecosystem: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixed_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Alternate advisory ids (CVE-*, PYSEC-*, ...) for cross-referencing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Advisory database prefix of `id` (GHSA, PYSEC, GO, RUSTSEC, ...).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
}

#[derive(Debug, Serialize)]
pub struct AuditSummary {
    pub packages_checked: usize,
    pub vulnerable_packages: usize,
    /// Unresolved findings only: suppressed ones are counted in `suppressed`.
    pub vulnerabilities: usize,
    pub errors: usize,
    /// Findings the configuration accepts; omitted when there are none.
    #[serde(skip_serializing_if = "is_zero")]
    pub suppressed: usize,
}

/// A finding accepted by `[audit] ignore-advisories`: the vulnerability as
/// `vulnerabilities[]` names it, plus the reason it was accepted.
#[derive(Debug, Serialize)]
pub struct SuppressedVulnerability {
    #[serde(flatten)]
    pub vulnerability: AuditVulnerability,
    pub reason: String,
    /// Last day the suppression applies (`YYYY-MM-DD`); absent when it never
    /// expires.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
}

/// One `--fix-audit` outcome: either an applied/planned/skipped/rolled-back
/// [`crate::fix::apply::AppliedFix`], or an unfixable
/// [`crate::fix::UnfixableTarget`] reported with `status: "unfixable"`.
#[derive(Debug, Serialize)]
pub struct FixEntry {
    pub package: String,
    /// OSV ecosystem of `package`, as its `vulnerabilities[]` entries name it.
    pub ecosystem: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_key: Option<String>,
    pub from_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AuditReport {
    pub command: &'static str,
    /// `"complete"` when every scanned package was checked successfully;
    /// `"incomplete"` when the audit could not run (e.g. network failure).
    pub status: &'static str,
    pub vulnerabilities: Vec<AuditVulnerability>,
    /// Findings the configuration accepts; omitted when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suppressed: Vec<SuppressedVulnerability>,
    /// Expired suppressions and suppressions that matched nothing; omitted
    /// when there are none. They do not make `status` incomplete.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suppression_warnings: Vec<String>,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub summary: AuditSummary,
    /// `--fix-audit` outcomes; empty (and omitted) when `--fix-audit` was
    /// not requested.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fixes: Vec<FixEntry>,
    /// Releases published inside the cooldown that a `--fix-audit` relock
    /// locked besides the fixes; empty (and omitted) when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lockfile_cooldown: Vec<LockfileCooldownEntry>,
}

/// Map `apply_fix_targets` outcomes and routing's unfixable targets into the
/// JSON report's `fixes[]` list: one entry per [`crate::fix::apply::AppliedFix`],
/// plus one `status: "unfixable"` entry per [`crate::fix::UnfixableTarget`].
pub fn build_fix_entries(
    outcomes: &[crate::fix::apply::AppliedFix],
    unfixable: &[crate::fix::UnfixableTarget],
) -> Vec<FixEntry> {
    let mut entries: Vec<FixEntry> = outcomes
        .iter()
        .map(|outcome| FixEntry {
            package: outcome.target.package.clone(),
            ecosystem: outcome.target.ecosystem.as_str(),
            dependency_key: outcome.target.dependency_key.clone(),
            from_version: outcome.target.from_version.clone(),
            to_version: Some(outcome.target.to_version.clone()),
            method: Some(outcome.target.kind.method()),
            path: Some(display_path(&outcome.target.path)),
            status: outcome.status.as_str(),
            error: outcome.error.clone(),
        })
        .collect();
    entries.extend(unfixable.iter().map(|u| FixEntry {
        package: u.package.clone(),
        ecosystem: u.ecosystem.as_str(),
        dependency_key: u.dependency_key.clone(),
        from_version: u.from_version.clone(),
        to_version: u.to_version.clone(),
        method: u.method,
        path: u.path.as_deref().map(display_path),
        status: "unfixable",
        error: Some(u.reason.clone()),
    }));
    entries
}

/// Effective cooldown for one reported entry. `entry_source` comes from
/// `UpdateResult::entry_ecosystem` and contributes its `registry_name()`;
/// `file_type` supplies the fallback ecosystem and the language key. Zero when
/// neither names an ecosystem, which is what the per-file computation this
/// replaced produced.
///
/// The language reaches the policy through `cooldown_lang_key`, the same helper
/// `apply_cooldown` uses, so what is reported is what was decided. An annotated
/// line resolved by another registry keeps the file's language out of its
/// answer, because that key belongs to the file's own registry.
pub fn entry_cooldown(
    policy: Option<&CooldownPolicy>,
    entry_source: Option<AnnotationSource>,
    file_type: FileType,
) -> Duration {
    let Some(policy) = policy else {
        return Duration::zero();
    };
    match entry_source
        .map(AnnotationSource::registry_name)
        .or_else(|| ecosystem_key(file_type))
    {
        Some(ecosystem) => policy.effective_for(
            ecosystem,
            cooldown_lang_key(Some(file_type.lang()), ecosystem),
        ),
        None => Duration::zero(),
    }
}

/// Build an [`UpdateFileReport`] from internal per-file data.
///
/// `cooldown_policy` is the policy in force for this file, or `None` when
/// cooldown is disabled. Each entry resolves its own cooldown and source
/// through `entry_cooldown`, so a file whose lines span several ecosystems
/// reports each one correctly.
pub fn build_update_file_report(
    path: &Path,
    file_type: FileType,
    result: &UpdateResult,
    cooldown_policy: Option<&CooldownPolicy>,
    classify: impl Fn(&str, &str) -> &'static str,
) -> UpdateFileReport {
    let source_of = |package: &str| result.entry_ecosystem.get(package).copied();
    let source_at = |package: &str, line: Option<usize>| {
        line.and_then(|line| result.annotation_sources.get(&line).copied())
            .or_else(|| {
                if !result.annotation_sources.is_empty()
                    && matches!(file_type, FileType::Dockerfile | FileType::GithubActions)
                {
                    None
                } else {
                    source_of(package)
                }
            })
    };

    let updates = result
        .updated
        .iter()
        .enumerate()
        .map(|(index, (name, old, new, line))| {
            let context = result.update_context.get(&index);
            let sha = result.action_sha_updates.iter().find(|change| {
                change.package == *name
                    && change.current_version == *old
                    && change.new_version == *new
                    && change.line_number == *line
            });
            let frozen = result.pre_commit_edits.iter().find(|edit| {
                edit.frozen_tag.is_some()
                    && edit.package == *name
                    && edit.current == *old
                    && edit.new == *new
                    && edit.line == *line
            });
            UpdateEntry {
                section: context.and_then(|c| c.section.clone()),
                previous_spec: context.and_then(|c| c.previous_spec.clone()),
                new_spec: context.and_then(|c| c.new_spec.clone()),
                package: name.clone(),
                current: old.clone(),
                latest: new.clone(),
                bump: context.map_or_else(
                    || classify(old, new),
                    |_| bump_name(result.update_bump(index)),
                ),
                line: *line,
                method: None,
                status: None,
                error: None,
                source: context
                    .and_then(|c| {
                        AnnotationSource::ALL
                            .into_iter()
                            .find(|s| s.lang() == c.lang)
                    })
                    .filter(|_| file_type == FileType::PreCommitConfig)
                    .or_else(|| source_at(name, *line))
                    .map(AnnotationSource::token),
                reference_kind: (sha.is_some() || frozen.is_some()).then_some("sha"),
                current_commit: sha.map(|change| change.current_commit.clone()).or_else(|| {
                    frozen.and_then(|edit| {
                        edit.frozen_tag
                            .as_ref()
                            .map(|tag| tag.current_commit.clone())
                    })
                }),
                latest_commit: sha.map(|change| change.new_commit.clone()).or_else(|| {
                    frozen
                        .and_then(|edit| edit.frozen_tag.as_ref().map(|tag| tag.new_commit.clone()))
                }),
            }
        })
        .collect();

    let pinned = result
        .pinned
        .iter()
        .enumerate()
        .map(|(index, (name, old, new, line))| PinnedEntry {
            package: name.clone(),
            current: old.clone(),
            pinned_to: new.clone(),
            line: *line,
            source: result
                .pre_commit_edits
                .iter()
                .filter(|edit| edit.pinned)
                .nth(index)
                .and_then(|edit| edit.source)
                .or_else(|| source_at(name, *line))
                .map(AnnotationSource::token),
            status: None,
        })
        .collect();

    let ignored = result
        .ignored
        .iter()
        .map(|(name, current, line)| IgnoredEntry {
            package: name.clone(),
            current: current.clone(),
            line: *line,
            source: source_at(name, *line).map(AnnotationSource::token),
        })
        .collect();

    let held_back = result
        .held_back
        .iter()
        .enumerate()
        .map(|(index, (name, old, chosen, skipped, pub_at))| {
            let source = result
                .held_back_sources
                .get(&index)
                .copied()
                .or_else(|| source_of(name));
            HeldBackEntry {
                package: name.clone(),
                current: old.clone(),
                chosen: chosen.clone(),
                skipped_latest: skipped.clone(),
                skipped_published_at: pub_at.map(|t| t.to_rfc3339()),
                cooldown_seconds: entry_cooldown(cooldown_policy, source, file_type).num_seconds(),
                source: source.map(AnnotationSource::token),
            }
        })
        .collect();

    let skipped_by_cooldown = result
        .skipped_by_cooldown
        .iter()
        .enumerate()
        .map(|(index, (name, current, skipped, pub_at))| {
            let source = result
                .cooldown_skip_sources
                .get(&index)
                .copied()
                .or_else(|| source_of(name));
            SkippedByCooldownEntry {
                package: name.clone(),
                current: current.clone(),
                skipped_latest: skipped.clone(),
                skipped_published_at: pub_at.map(|t| t.to_rfc3339()),
                cooldown_seconds: entry_cooldown(cooldown_policy, source, file_type).num_seconds(),
                source: source.map(AnnotationSource::token),
            }
        })
        .collect();

    let skipped = result
        .skipped
        .iter()
        .map(|entry| SkippedEntry {
            package: entry.package.clone(),
            current: entry.current.clone(),
            status: entry.status.token(),
            reason: entry.reason,
            message: entry.message.clone(),
            line: entry.line_number,
        })
        .collect();

    let capped = result
        .capped
        .iter()
        .map(|entry| CappedEntry {
            package: entry.package.clone(),
            current: entry.current.clone(),
            available: entry.available.clone(),
            bump: match entry.strict {
                Some(held) if held.names_no_step() => None,
                Some(crate::updater::HeldWrite::Revision) => {
                    Some(bump_name(crate::updater::BumpKind::Revision))
                }
                _ => Some(entry.lang.map_or_else(
                    || classify(&entry.current, &entry.available),
                    |lang| {
                        bump_name(crate::updater::classify_bump_for(
                            lang,
                            &entry.current,
                            &entry.available,
                        ))
                    },
                )),
            },
            reason: entry.strict.map(|_| STRICT_BUMP_REASON),
            write: entry.strict.map(crate::updater::HeldWrite::token),
            line: entry.line_number,
            source: entry
                .lang
                .and_then(|lang| AnnotationSource::ALL.into_iter().find(|s| s.lang() == lang))
                .filter(|_| file_type == FileType::PreCommitConfig)
                .or_else(|| source_of(&entry.package))
                .map(AnnotationSource::token),
        })
        .collect();

    let annotations = result
        .annotations
        .iter()
        .map(|entry| AnnotationEntry {
            package: entry.package.clone(),
            version: entry.version.clone(),
            commit: entry.commit.clone(),
            line: entry.line_number,
        })
        .collect();

    let normalized = result
        .normalized
        .iter()
        .map(|entry| NormalizedEntry {
            package: entry.package.clone(),
            section: entry.section.clone(),
            previous_spec: entry.previous_spec.clone(),
            new_spec: entry.new_spec.clone(),
            version: entry.version.clone(),
            pinned: entry.pinned,
            skipped_latest: entry
                .held_back_from
                .as_ref()
                .map(|(version, _)| version.clone()),
            skipped_published_at: entry
                .held_back_from
                .as_ref()
                .and_then(|(_, at)| at.map(|t| t.to_rfc3339())),
            line: entry.line_number,
            status: None,
        })
        .collect();

    let path_str = display_path(path);
    let errors = result
        .errors
        .iter()
        .map(|msg| update_error(path_str.clone(), msg))
        .collect();

    UpdateFileReport {
        path: path_str,
        file_type: file_type.as_str(),
        lang: file_type.lang().as_str(),
        updates,
        pinned,
        ignored,
        held_back,
        skipped_by_cooldown,
        skipped,
        capped,
        annotations,
        normalized,
        errors,
        warnings: result.warnings.clone(),
        checksum_updates: result
            .checksum_updates
            .iter()
            .map(|edit| ChecksumEntry {
                change: if edit
                    .current_checksum
                    .eq_ignore_ascii_case(&edit.latest_checksum)
                {
                    "verified_unchanged"
                } else {
                    "changed"
                },
                package: edit.package.clone(),
                version_line: edit.version_line,
                line: edit.line,
                asset: edit.asset.clone(),
                tag: edit.tag.clone(),
                source: edit.source.clone(),
                current: edit.current_checksum.clone(),
                latest: edit.latest_checksum.clone(),
                status: None,
            })
            .collect(),
    }
}

/// Build an [`AlignPackage`] from an internal [`PackageAlignment`].
pub fn build_align_package(alignment: &PackageAlignment) -> AlignPackage {
    let occurrences = alignment
        .occurrences
        .iter()
        .map(|o| occurrence_to_json(o, alignment))
        .collect();

    AlignPackage {
        package: alignment.package_name.clone(),
        lang: alignment.lang.as_str(),
        highest_version: alignment.highest_version.clone(),
        is_misaligned: alignment.has_misalignment(),
        occurrences,
    }
}

fn occurrence_to_json(o: &PackageOccurrence, alignment: &PackageAlignment) -> AlignOccurrence {
    let misaligned = alignment.is_misaligned(o);
    AlignOccurrence {
        path: display_path(&o.file_path),
        file_type: o.file_type.as_str(),
        version: o.version.clone(),
        line: o.line_number,
        has_upper_bound: o.has_upper_bound,
        is_misaligned: misaligned,
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// SARIF 2.1.0 types
// ──────────────────────────────────────────────────────────────────────────────

/// Top-level SARIF 2.1.0 log document.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifLog {
    #[serde(rename = "$schema")]
    pub schema: &'static str,
    pub version: &'static str,
    pub runs: Vec<SarifRun>,
}

/// A single tool run within a SARIF log.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifRun {
    pub tool: SarifTool,
    pub results: Vec<SarifResult>,
    /// Run-level metadata; present only when findings were accepted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<SarifRunProperties>,
}

/// Run-level properties. GitHub code scanning reads neither these nor a
/// result's `suppressions`, so accepted findings are kept out of `results`
/// (their alerts close on upload) and listed here for other SARIF consumers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifRunProperties {
    pub suppressed_advisories: Vec<SarifSuppressedAdvisory>,
}

/// One finding accepted by `[audit] ignore-advisories`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifSuppressedAdvisory {
    pub rule_id: String,
    pub package: String,
    pub version: String,
    pub ecosystem: String,
    pub justification: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
}

/// Tool metadata for a SARIF run.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifTool {
    pub driver: SarifDriver,
}

/// SARIF tool driver (the analysis tool itself).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifDriver {
    pub name: &'static str,
    pub version: String,
    pub information_uri: &'static str,
    pub rules: Vec<SarifRule>,
}

/// A SARIF rule entry (one per unique vulnerability ID).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifRule {
    pub id: String,
    pub name: String,
    pub short_description: SarifMessage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help_uri: Option<String>,
    pub default_configuration: SarifRuleConfiguration,
}

/// SARIF rule default configuration.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifRuleConfiguration {
    pub level: &'static str,
}

/// A SARIF result (one finding).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifResult {
    pub rule_id: String,
    pub level: &'static str,
    pub message: SarifMessage,
    pub locations: Vec<SarifLocation>,
    pub properties: SarifResultProperties,
}

/// A plain text message in SARIF.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifMessage {
    pub text: String,
}

/// A location within a SARIF result.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifLocation {
    pub physical_location: SarifPhysicalLocation,
}

/// Physical file location within SARIF.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifPhysicalLocation {
    pub artifact_location: SarifArtifactLocation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<SarifRegion>,
}

/// Artifact (file) location in SARIF.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifArtifactLocation {
    pub uri: String,
}

/// Line/column region within a SARIF artifact.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifRegion {
    pub start_line: usize,
}

/// Additional metadata attached to a SARIF result.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SarifResultProperties {
    pub package: String,
    pub version: String,
    pub ecosystem: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixed_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Map an OSV severity label to a SARIF level string.
///
/// SARIF levels are: `"error"`, `"warning"`, `"note"`, `"none"`.
fn osv_severity_to_sarif_level(severity: Option<&str>) -> &'static str {
    match severity {
        Some(s) if s.eq_ignore_ascii_case("critical") || s.eq_ignore_ascii_case("high") => "error",
        Some(s) if s.eq_ignore_ascii_case("medium") => "warning",
        Some(s) if s.eq_ignore_ascii_case("low") => "note",
        _ => "warning",
    }
}

/// Maps `(package_name, version, ecosystem)` to the list of `(file_path, line)`
/// where that exact pin appears. Used as input to [`build_sarif_audit_report`].
pub type SarifOccurrenceMap =
    std::collections::HashMap<(String, String, String), Vec<(String, Option<usize>)>>;

/// Build a [`SarifLog`] from an [`AuditResult`] and package location data.
///
/// The `occurrences` parameter maps each `(package_name, version, ecosystem)`
/// triple to the list of `(file_path, line_number)` pairs where that exact pin
/// appears. The caller is responsible for building this mapping from the
/// already-scanned package data.
pub fn build_sarif_audit_report(audit: &AuditResult, occurrences: &SarifOccurrenceMap) -> SarifLog {
    // Collect deduplicated rules (one per unique vulnerability ID).
    let mut rules: Vec<SarifRule> = Vec::new();
    let mut seen_rule_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

    for pkg_result in &audit.vulnerable {
        for vuln in &pkg_result.vulnerabilities {
            if seen_rule_ids.insert(vuln.id.clone()) {
                let level = osv_severity_to_sarif_level(vuln.severity.as_deref());
                let description = vuln.summary.clone().unwrap_or_else(|| {
                    format!(
                        "Vulnerability in {} {}",
                        pkg_result.package.name, pkg_result.package.version
                    )
                });
                rules.push(SarifRule {
                    id: vuln.id.clone(),
                    name: vuln.id.clone(),
                    short_description: SarifMessage { text: description },
                    help_uri: vuln.url.clone(),
                    default_configuration: SarifRuleConfiguration { level },
                });
            }
        }
    }

    // Build one result per (vulnerability, file occurrence).
    let mut results: Vec<SarifResult> = Vec::new();

    for pkg_result in &audit.vulnerable {
        let eco = pkg_result.package.ecosystem.as_str().to_string();
        let lookup_key = (
            pkg_result.package.name.clone(),
            pkg_result.package.version.clone(),
            eco.clone(),
        );
        let file_locations: &[(String, Option<usize>)] = occurrences
            .get(&lookup_key)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);

        for vuln in &pkg_result.vulnerabilities {
            let level = osv_severity_to_sarif_level(vuln.severity.as_deref());
            let message_text = vuln.summary.clone().unwrap_or_else(|| {
                format!(
                    "Vulnerability in {} {}",
                    pkg_result.package.name, pkg_result.package.version
                )
            });

            // Emit one location per file where the package is pinned, or a
            // placeholder location when no file occurrence data is available.
            let sarif_locations: Vec<SarifLocation> = if file_locations.is_empty() {
                vec![SarifLocation {
                    physical_location: SarifPhysicalLocation {
                        artifact_location: SarifArtifactLocation { uri: String::new() },
                        region: None,
                    },
                }]
            } else {
                file_locations
                    .iter()
                    .map(|(path, line)| SarifLocation {
                        physical_location: SarifPhysicalLocation {
                            artifact_location: SarifArtifactLocation { uri: path.clone() },
                            region: line.map(|l| SarifRegion { start_line: l }),
                        },
                    })
                    .collect()
            };

            results.push(SarifResult {
                rule_id: vuln.id.clone(),
                level,
                message: SarifMessage { text: message_text },
                locations: sarif_locations,
                properties: SarifResultProperties {
                    package: pkg_result.package.name.clone(),
                    version: pkg_result.package.version.clone(),
                    ecosystem: eco.clone(),
                    fixed_version: vuln.fixed_version.clone(),
                    url: vuln.url.clone(),
                },
            });
        }
    }

    SarifLog {
        schema: "https://json.schemastore.org/sarif-2.1.0.json",
        version: "2.1.0",
        runs: vec![SarifRun {
            tool: SarifTool {
                driver: SarifDriver {
                    name: "upd",
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    information_uri: "https://github.com/rvben/upd",
                    rules,
                },
            },
            results,
            properties: (!audit.suppressed.is_empty()).then(|| SarifRunProperties {
                suppressed_advisories: audit
                    .suppressed
                    .iter()
                    .map(|finding| SarifSuppressedAdvisory {
                        rule_id: finding.vulnerability.id.clone(),
                        package: finding.package.name.clone(),
                        version: finding.package.version.clone(),
                        ecosystem: finding.package.ecosystem.as_str().to_string(),
                        justification: finding.reason.clone(),
                        expires: finding.expires.map(|date| date.to_string()),
                    })
                    .collect(),
            }),
        }],
    }
}

/// Build an [`AuditReport`] from an internal [`AuditResult`].
pub fn build_audit_report(
    audit: &AuditResult,
    ecosystems_audited: usize,
    status: &'static str,
    fixes: Vec<FixEntry>,
) -> AuditReport {
    let mut vulnerabilities = Vec::new();
    for pkg in &audit.vulnerable {
        for v in &pkg.vulnerabilities {
            vulnerabilities.push(build_vulnerability(
                &pkg.package.name,
                &pkg.package.version,
                pkg.package.ecosystem.as_str(),
                v,
            ));
        }
    }

    // Sort the flattened list by severity descending so JSON output is
    // deterministic and consistent with the text output order.
    vulnerabilities.sort_by_key(|v| crate::audit::severity_sort_key(v.severity.as_deref()));

    let packages_checked = audit.vulnerable.len() + audit.safe_count;
    let vulnerability_count = vulnerabilities.len();

    let suppressed: Vec<SuppressedVulnerability> = audit
        .suppressed
        .iter()
        .map(|finding| SuppressedVulnerability {
            vulnerability: build_vulnerability(
                &finding.package.name,
                &finding.package.version,
                finding.package.ecosystem.as_str(),
                &finding.vulnerability,
            ),
            reason: finding.reason.clone(),
            expires: finding.expires.map(|date| date.to_string()),
        })
        .collect();

    AuditReport {
        command: "audit",
        status,
        vulnerabilities,
        suppression_warnings: audit.suppression_warnings.clone(),
        errors: audit.errors.clone(),
        warnings: audit.warnings.clone(),
        summary: AuditSummary {
            packages_checked,
            vulnerable_packages: audit.vulnerable.len(),
            vulnerabilities: vulnerability_count,
            errors: audit.errors.len(),
            suppressed: suppressed.len(),
        },
        suppressed,
        fixes,
        lockfile_cooldown: Vec::new(),
    }
    .with_ecosystem_noop(ecosystems_audited)
}

impl AuditReport {
    fn with_ecosystem_noop(self, _ecosystems: usize) -> Self {
        // Reserved for future schema expansion (e.g. skipped ecosystems).
        self
    }
}

fn build_vulnerability(
    package: &str,
    version: &str,
    ecosystem: &str,
    v: &Vulnerability,
) -> AuditVulnerability {
    AuditVulnerability {
        package: package.to_string(),
        version: version.to_string(),
        ecosystem: ecosystem.to_string(),
        id: v.id.clone(),
        summary: v.summary.clone(),
        severity: v.severity.clone(),
        fixed_version: v.fixed_version.clone(),
        url: v.url.clone(),
        aliases: v.aliases.clone(),
        source: v.source.clone(),
    }
}

fn bump_name(bump: crate::updater::BumpKind) -> &'static str {
    match bump {
        crate::updater::BumpKind::Major => "major",
        crate::updater::BumpKind::Minor => "minor",
        crate::updater::BumpKind::Patch => "patch",
        crate::updater::BumpKind::Revision => "revision",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::{PackageAlignment, PackageOccurrence};
    use crate::audit::{Ecosystem, Package, PackageAuditResult};
    use crate::updater::{FileType, Lang, NormalizedSpec, UpdateResult};
    use std::path::PathBuf;

    fn stub_classify(old: &str, new: &str) -> &'static str {
        if old == new {
            "patch"
        } else if new.starts_with("2") && old.starts_with("1") {
            "major"
        } else if new.ends_with(".1.0") {
            "minor"
        } else {
            "patch"
        }
    }

    fn policy_of(default_seconds: i64, overrides: &[(&str, i64)]) -> CooldownPolicy {
        CooldownPolicy {
            default: Duration::seconds(default_seconds),
            per_ecosystem: overrides
                .iter()
                .map(|(k, v)| ((*k).to_string(), Duration::seconds(*v)))
                .collect(),
            strict: false,
            force_override: None,
        }
    }

    #[test]
    fn entry_cooldown_prefers_the_entry_source_over_the_file_ecosystem() {
        let policy = policy_of(0, &[("pypi", 3), ("crates.io", 7)]);
        assert_eq!(
            entry_cooldown(
                Some(&policy),
                Some(AnnotationSource::Crates),
                FileType::PyProject
            ),
            Duration::seconds(7)
        );
    }

    #[test]
    fn entry_cooldown_falls_back_to_the_file_ecosystem() {
        let policy = policy_of(0, &[("pypi", 3)]);
        assert_eq!(
            entry_cooldown(Some(&policy), None, FileType::PyProject),
            Duration::seconds(3)
        );
    }

    #[test]
    fn entry_cooldown_is_zero_when_nothing_names_an_ecosystem() {
        let policy = policy_of(9, &[]);
        assert_eq!(
            entry_cooldown(Some(&policy), None, FileType::Annotated),
            Duration::zero()
        );
        assert_eq!(
            entry_cooldown(None, None, FileType::PyProject),
            Duration::zero()
        );
    }

    #[test]
    fn update_file_report_serializes_all_sections() {
        let result = UpdateResult {
            updated: vec![("react".into(), "18.2.0".into(), "19.0.0".into(), Some(7))],
            pinned: vec![("lodash".into(), "4.17.0".into(), "4.17.21".into(), Some(12))],
            ignored: vec![("chalk".into(), "5.0.0".into(), Some(20))],
            errors: vec!["lookup failed: foo".into()],
            warnings: vec![
                "skipping bar: current version \"%version%\" is not a valid PEP 440 version".into(),
            ],
            unchanged: 4,
            ..Default::default()
        };
        let report = build_update_file_report(
            Path::new("package.json"),
            FileType::PackageJson,
            &result,
            None,
            |old, new| {
                if old == "18.2.0" && new == "19.0.0" {
                    "major"
                } else {
                    "patch"
                }
            },
        );

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["path"], "package.json");
        assert_eq!(json["file_type"], "package_json");
        assert_eq!(json["lang"], "node");
        assert_eq!(json["updates"][0]["package"], "react");
        assert_eq!(json["updates"][0]["current"], "18.2.0");
        assert_eq!(json["updates"][0]["latest"], "19.0.0");
        assert_eq!(json["updates"][0]["bump"], "major");
        assert_eq!(json["updates"][0]["line"], 7);
        assert_eq!(json["pinned"][0]["pinned_to"], "4.17.21");
        assert_eq!(json["ignored"][0]["package"], "chalk");
        assert_eq!(json["errors"][0]["message"], "lookup failed: foo");
        assert_eq!(json["errors"][0]["kind"], "other");
        assert_eq!(json["errors"][0]["file"], "package.json");
        assert_eq!(
            json["warnings"][0],
            "skipping bar: current version \"%version%\" is not a valid PEP 440 version"
        );
    }

    fn python_result_with_every_write_kind() -> UpdateResult {
        let mut result = UpdateResult {
            updated: vec![("requests".into(), "2.31.0".into(), "2.32.0".into(), Some(4))],
            pinned: vec![("urllib3".into(), "2.0.0".into(), "2.2.0".into(), Some(5))],
            ..Default::default()
        };
        result.normalized.push(NormalizedSpec {
            package: "click".to_string(),
            section: "project.dependencies".to_string(),
            previous_spec: None,
            new_spec: ">=8.2.1".to_string(),
            version: "8.2.1".to_string(),
            previous_version: None,
            pinned: false,
            held_back_from: None,
            line_number: Some(6),
        });
        result
    }

    /// A rolled-back manifest carries none of the writes its scan reported,
    /// so every entry is marked and the file gets one lockfile error.
    #[test]
    fn a_lock_failure_marks_every_write_of_a_rolled_back_file() {
        let result = python_result_with_every_write_kind();
        let mut report = build_update_file_report(
            Path::new("pyproject.toml"),
            FileType::PyProject,
            &result,
            None,
            |_, _| "minor",
        );
        let message = "Failed to regenerate uv.lock: resolver blew up\nrolled back pyproject.toml and uv.lock";

        report.record_lock_failure(message, LockWriteStatus::RolledBack);

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["updates"][0]["status"], "rolled_back", "{json}");
        assert_eq!(json["updates"][0]["error"], message, "{json}");
        assert_eq!(json["pinned"][0]["status"], "rolled_back", "{json}");
        assert_eq!(json["normalized"][0]["status"], "rolled_back", "{json}");
        assert_eq!(json["errors"].as_array().unwrap().len(), 1, "{json}");
        assert_eq!(json["errors"][0]["kind"], "lockfile", "{json}");
        assert_eq!(json["errors"][0]["file"], "pyproject.toml", "{json}");
        assert_eq!(json["errors"][0]["message"], message, "{json}");
    }

    /// A manifest in a directory that could not be put back is ahead of a
    /// lockfile that was never refreshed, so every write is marked `failed`
    /// and carries the error that names the unrestored file.
    #[test]
    fn a_lock_failure_that_left_a_file_unrestored_marks_every_write_failed() {
        let result = python_result_with_every_write_kind();
        let mut report = build_update_file_report(
            Path::new("pyproject.toml"),
            FileType::PyProject,
            &result,
            None,
            |_, _| "minor",
        );
        let message = "Failed to regenerate uv.lock: resolver blew up\nrolled back uv.lock\npyproject.toml was not restored: Permission denied (os error 13)";

        report.record_lock_failure(message, LockWriteStatus::Failed);

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["updates"][0]["status"], "failed", "{json}");
        assert_eq!(json["updates"][0]["error"], message, "{json}");
        assert_eq!(json["pinned"][0]["status"], "failed", "{json}");
        assert_eq!(json["normalized"][0]["status"], "failed", "{json}");
        assert_eq!(json["errors"].as_array().unwrap().len(), 1, "{json}");
        assert_eq!(json["errors"][0]["kind"], "lockfile", "{json}");
        assert_eq!(json["errors"][0]["message"], message, "{json}");
    }

    #[test]
    fn update_file_report_identifies_sha_updates_and_blocked_pins() {
        use crate::updater::{ActionShaUpdate, SkipStatus, SkippedUpdate};

        let old_sha = "1111111111111111111111111111111111111111";
        let new_sha = "2222222222222222222222222222222222222222";
        let result = UpdateResult {
            updated: vec![(
                "actions/checkout".into(),
                "v4.2.2".into(),
                "v5.0.0".into(),
                Some(4),
            )],
            action_sha_updates: vec![ActionShaUpdate {
                package: "actions/checkout".into(),
                current_version: "v4.2.2".into(),
                new_version: "v5.0.0".into(),
                current_commit: old_sha.into(),
                new_commit: new_sha.into(),
                line_number: Some(4),
            }],
            skipped: vec![SkippedUpdate {
                package: "rvben/clispec".into(),
                current: old_sha.into(),
                status: SkipStatus::Blocked,
                reason: "missing-version-comment",
                message: "add a concrete version comment".into(),
                line_number: Some(9),
            }],
            ..Default::default()
        };

        let report = build_update_file_report(
            Path::new(".github/workflows/ci.yml"),
            FileType::GithubActions,
            &result,
            None,
            stub_classify,
        );
        let json = serde_json::to_value(report).unwrap();

        assert_eq!(json["updates"][0]["reference_kind"], "sha");
        assert_eq!(json["updates"][0]["current_commit"], old_sha);
        assert_eq!(json["updates"][0]["latest_commit"], new_sha);
        assert_eq!(json["skipped"][0]["status"], "blocked");
        assert_eq!(json["skipped"][0]["reason"], "missing-version-comment");
    }

    /// A pin nobody looked at carries its own status, so a consumer branching on
    /// `"blocked"` is not told a safety check failed when none ran.
    #[test]
    fn update_file_report_marks_unchecked_sha_pins_not_examined() {
        use crate::updater::{SkipStatus, SkippedUpdate};

        let result = UpdateResult {
            skipped: vec![SkippedUpdate {
                package: "rvben/clispec".into(),
                current: "1111111111111111111111111111111111111111".into(),
                status: SkipStatus::NotExamined,
                reason: "action-sha-updates-off",
                message: "SHA pin updates are turned off by --no-update-action-shas".into(),
                line_number: Some(17),
            }],
            ..Default::default()
        };

        let report = build_update_file_report(
            Path::new(".github/workflows/ci.yml"),
            FileType::GithubActions,
            &result,
            None,
            stub_classify,
        );
        let json = serde_json::to_value(report).unwrap();

        assert_eq!(json["skipped"][0]["status"], "not-examined");
        assert_eq!(json["skipped"][0]["reason"], "action-sha-updates-off");
        assert_eq!(json["skipped"][0]["line"], 17);
    }

    #[test]
    fn update_file_report_classifies_sha_resolution_failures() {
        let result = UpdateResult {
            errors: vec![
                "actions/checkout@v4.2.2: failed to verify current SHA pin: HTTP 404".into(),
                "actions/setup-node@v6.0.0: failed to resolve target SHA: error sending request"
                    .into(),
            ],
            ..Default::default()
        };
        let report = build_update_file_report(
            Path::new(".github/workflows/ci.yml"),
            FileType::GithubActions,
            &result,
            None,
            stub_classify,
        );
        let json = serde_json::to_value(report).unwrap();

        assert_eq!(json["errors"][0]["kind"], "registry");
        assert_eq!(json["errors"][1]["kind"], "network");
    }

    #[test]
    fn update_file_report_marks_a_rate_limited_lookup_and_names_its_dependency() {
        let limit = crate::registry::GITHUB_RATE_LIMIT;
        let result = UpdateResult {
            errors: vec![
                format!("acme/tool: {limit} while fetching Repository 'acme/tool' (HTTP 403)."),
                "example: Rate limited while fetching Package 'example' (HTTP 429).".into(),
                format!("acme/action@v1: failed to resolve target SHA: {limit} (HTTP 403)."),
                "acme/private: Access denied for Repository 'acme/private' (HTTP 403).".into(),
            ],
            ..Default::default()
        };
        let report = build_update_file_report(
            Path::new("Dockerfile"),
            FileType::Dockerfile,
            &result,
            None,
            stub_classify,
        );
        let json = serde_json::to_value(report).unwrap();
        let errors = json["errors"].as_array().unwrap();

        assert_eq!(errors[0]["kind"], "rate_limit");
        assert_eq!(errors[0]["package"], "acme/tool");
        assert_eq!(errors[1]["kind"], "rate_limit");
        assert_eq!(errors[1]["package"], "example");
        // A throttled step of a longer check is still a rate limit, but the
        // text before it is not a dependency name.
        assert_eq!(errors[2]["kind"], "rate_limit");
        assert!(errors[2].get("package").is_none(), "{}", errors[2]);
        assert_eq!(errors[3]["kind"], "registry");
        assert!(errors[3].get("package").is_none(), "{}", errors[3]);
    }

    #[test]
    fn update_file_report_serializes_cooldown_entries() {
        use chrono::{TimeZone, Utc};
        let published = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let result = UpdateResult {
            held_back: vec![(
                "serde".into(),
                "1.0.0".into(),
                "1.0.1".into(),
                "1.0.2".into(),
                Some(published),
            )],
            skipped_by_cooldown: vec![(
                "tokio".into(),
                "1.0.0".into(),
                "1.0.1".into(),
                Some(published),
            )],
            ..Default::default()
        };
        let policy = policy_of(604_800, &[]);
        let report = build_update_file_report(
            Path::new("Cargo.toml"),
            FileType::CargoToml,
            &result,
            Some(&policy),
            stub_classify,
        );
        let json = serde_json::to_value(&report).unwrap();

        assert_eq!(json["held_back"][0]["package"], "serde");
        assert_eq!(json["held_back"][0]["current"], "1.0.0");
        assert_eq!(json["held_back"][0]["chosen"], "1.0.1");
        assert_eq!(json["held_back"][0]["skipped_latest"], "1.0.2");
        assert_eq!(json["held_back"][0]["cooldown_seconds"], 604_800);
        assert!(
            json["held_back"][0]["skipped_published_at"]
                .as_str()
                .unwrap()
                .starts_with("2026-01-01"),
            "skipped_published_at must be RFC 3339 starting with the ISO date"
        );

        assert_eq!(json["skipped_by_cooldown"][0]["package"], "tokio");
        assert_eq!(json["skipped_by_cooldown"][0]["current"], "1.0.0");
        assert_eq!(json["skipped_by_cooldown"][0]["skipped_latest"], "1.0.1");
        assert_eq!(json["skipped_by_cooldown"][0]["cooldown_seconds"], 604_800);
        assert!(
            json["skipped_by_cooldown"][0]["skipped_published_at"]
                .as_str()
                .unwrap()
                .starts_with("2026-01-01"),
            "a known publish date must serialize as its RFC 3339 timestamp"
        );
    }

    /// A skipped version the registry gave no publish date for serializes as an
    /// explicit null. Omitting the key would leave a consumer unable to tell an
    /// unknown date from a field this version of `upd` does not emit, and any
    /// stand-in timestamp would be a fabricated fact.
    #[test]
    fn update_file_report_reports_a_missing_publish_date_as_null() {
        let result = UpdateResult {
            skipped_by_cooldown: vec![("tokio".into(), "1.0.0".into(), "1.0.1".into(), None)],
            ..Default::default()
        };
        let policy = policy_of(604_800, &[]);
        let report = build_update_file_report(
            Path::new("Cargo.toml"),
            FileType::CargoToml,
            &result,
            Some(&policy),
            stub_classify,
        );
        let json = serde_json::to_value(&report).unwrap();

        let entry = &json["skipped_by_cooldown"][0];
        assert_eq!(entry["skipped_latest"], "1.0.1");
        assert!(
            entry.get("skipped_published_at").is_some(),
            "the key must be present so its absence is not confused with an older upd"
        );
        assert!(
            entry["skipped_published_at"].is_null(),
            "an unknown publish date must serialize as null, got {}",
            entry["skipped_published_at"]
        );
    }

    #[test]
    fn update_file_report_omits_cooldown_entries_when_empty() {
        let result = UpdateResult::default();
        let report = build_update_file_report(
            Path::new("Cargo.toml"),
            FileType::CargoToml,
            &result,
            None,
            stub_classify,
        );
        let json = serde_json::to_value(&report).unwrap();
        assert!(
            json.get("held_back").is_none(),
            "held_back should be omitted from JSON when empty"
        );
        assert!(
            json.get("skipped_by_cooldown").is_none(),
            "skipped_by_cooldown should be omitted from JSON when empty"
        );
    }

    #[test]
    fn update_file_report_omits_absent_line_numbers() {
        let result = UpdateResult {
            updated: vec![("flask".into(), "2.0".into(), "2.1.0".into(), None)],
            ..Default::default()
        };
        let report = build_update_file_report(
            Path::new("requirements.txt"),
            FileType::Requirements,
            &result,
            None,
            stub_classify,
        );
        let json = serde_json::to_value(&report).unwrap();
        assert!(
            json["updates"][0].get("line").is_none(),
            "line should be omitted when None"
        );
    }

    #[test]
    fn per_entry_sources_reach_the_report_and_their_own_cooldowns() {
        use chrono::Utc;
        let mut result = UpdateResult::default();
        result.updated.push((
            "ruff".to_string(),
            "0.1.0".to_string(),
            "0.2.0".to_string(),
            Some(3),
        ));
        result.held_back.push((
            "serde".to_string(),
            "1.0.0".to_string(),
            "1.0.1".to_string(),
            "1.0.2".to_string(),
            Some(Utc::now()),
        ));
        result
            .entry_ecosystem
            .insert("ruff".to_string(), AnnotationSource::PyPi);
        result
            .entry_ecosystem
            .insert("serde".to_string(), AnnotationSource::Crates);

        let policy = policy_of(0, &[("pypi", 3), ("crates.io", 7)]);
        let report = build_update_file_report(
            Path::new("Makefile"),
            FileType::Requirements,
            &result,
            Some(&policy),
            stub_classify,
        );

        assert_eq!(report.updates[0].source, Some("pypi"));
        // `crates`, the annotation token, not `crates.io`, the registry name.
        assert_eq!(report.held_back[0].source, Some("crates"));
        assert_eq!(report.held_back[0].cooldown_seconds, 7);
    }

    #[test]
    fn a_non_annotated_report_omits_source_entirely() {
        let mut result = UpdateResult::default();
        result.updated.push((
            "ruff".to_string(),
            "0.1.0".to_string(),
            "0.2.0".to_string(),
            Some(3),
        ));
        let report = build_update_file_report(
            Path::new("requirements.txt"),
            FileType::Requirements,
            &result,
            None,
            stub_classify,
        );
        let json = serde_json::to_value(&report).unwrap();
        assert!(
            json["updates"][0].get("source").is_none(),
            "source must not serialize for a non-annotated entry: {json}"
        );
    }

    #[test]
    fn align_package_classifies_misaligned_occurrences() {
        let alignment = PackageAlignment {
            package_name: "react".into(),
            highest_version: "19.0.0".into(),
            lang: Lang::Node,
            full_precision: false,
            occurrences: vec![
                PackageOccurrence {
                    file_path: PathBuf::from("app/package.json"),
                    file_type: FileType::PackageJson,
                    version: "18.2.0".into(),
                    line_number: Some(4),
                    has_upper_bound: false,
                    original_name: "react".into(),
                    is_bumpable: true,
                    ..Default::default()
                },
                PackageOccurrence {
                    file_path: PathBuf::from("api/package.json"),
                    file_type: FileType::PackageJson,
                    version: "19.0.0".into(),
                    line_number: Some(5),
                    has_upper_bound: false,
                    original_name: "react".into(),
                    is_bumpable: true,
                    ..Default::default()
                },
                PackageOccurrence {
                    file_path: PathBuf::from("legacy/package.json"),
                    file_type: FileType::PackageJson,
                    version: "17.0.0".into(),
                    line_number: Some(6),
                    has_upper_bound: true,
                    original_name: "react".into(),
                    is_bumpable: true,
                    ..Default::default()
                },
            ],
        };
        let pkg = build_align_package(&alignment);
        let json = serde_json::to_value(&pkg).unwrap();
        assert_eq!(json["package"], "react");
        assert_eq!(json["lang"], "node");
        assert_eq!(json["highest_version"], "19.0.0");
        assert_eq!(json["is_misaligned"], true);
        assert_eq!(json["occurrences"][0]["is_misaligned"], true);
        assert_eq!(json["occurrences"][1]["is_misaligned"], false);
        assert_eq!(
            json["occurrences"][2]["is_misaligned"], false,
            "upper-bound constrained occurrence is not misaligned"
        );
    }

    #[test]
    fn an_occurrence_align_cannot_rewrite_is_not_reported_misaligned() {
        let occurrence = |path: &str, version: &str, is_bumpable: bool| PackageOccurrence {
            file_path: PathBuf::from(path),
            file_type: FileType::PackageJson,
            version: version.into(),
            line_number: Some(2),
            has_upper_bound: false,
            original_name: "lodash".into(),
            is_bumpable,
            ..Default::default()
        };
        // "4.17" in the manifest, read at its floor for audit; align never
        // edits it, so neither the report nor its count may call it
        // misaligned.
        let alignment = PackageAlignment {
            package_name: "lodash".into(),
            highest_version: "4.17.21".into(),
            lang: Lang::Node,
            full_precision: false,
            occurrences: vec![
                occurrence("range/package.json", "4.17.0", false),
                occurrence("old/package.json", "4.17.5", true),
                occurrence("new/package.json", "4.17.21", true),
            ],
        };
        let json = serde_json::to_value(build_align_package(&alignment)).unwrap();
        assert_eq!(json["is_misaligned"], true);
        assert_eq!(json["occurrences"][0]["is_misaligned"], false);
        assert_eq!(json["occurrences"][1]["is_misaligned"], true);
        assert_eq!(json["occurrences"][2]["is_misaligned"], false);
    }

    #[test]
    fn align_package_reads_a_cargo_version_with_build_metadata_as_its_release() {
        let occurrence = |path: &str, version: &str| PackageOccurrence {
            file_path: PathBuf::from(path),
            file_type: FileType::CargoToml,
            version: version.into(),
            line_number: Some(2),
            has_upper_bound: false,
            original_name: "foo".into(),
            is_bumpable: true,
            ..Default::default()
        };
        let alignment = PackageAlignment {
            package_name: "foo".into(),
            highest_version: "1.0.0+build.1".into(),
            lang: Lang::Rust,
            full_precision: false,
            occurrences: vec![
                occurrence("bare/Cargo.toml", "1.0.0"),
                occurrence("built/Cargo.toml", "1.0.0+build.1"),
                occurrence("older/Cargo.toml", "0.9.0"),
            ],
        };
        let json = serde_json::to_value(build_align_package(&alignment)).unwrap();
        assert_eq!(json["is_misaligned"], true);
        assert_eq!(json["occurrences"][0]["is_misaligned"], false);
        assert_eq!(json["occurrences"][1]["is_misaligned"], false);
        assert_eq!(json["occurrences"][2]["is_misaligned"], true);
    }

    #[test]
    fn audit_report_flattens_vulnerabilities() {
        let audit = AuditResult {
            vulnerable: vec![PackageAuditResult {
                package: Package {
                    name: "lodash".into(),
                    version: "4.17.20".into(),
                    ecosystem: Ecosystem::Npm,
                },
                vulnerabilities: vec![
                    Vulnerability {
                        id: "GHSA-abc".into(),
                        summary: Some("Prototype pollution".into()),
                        severity: Some("High".into()),
                        url: Some("https://example/abc".into()),
                        fixed_version: Some("4.17.21".into()),
                        aliases: Vec::new(),
                        source: String::new(),
                        affected: Vec::new(),
                    },
                    Vulnerability {
                        id: "CVE-2020-1234".into(),
                        summary: None,
                        severity: Some("Unknown".into()),
                        url: None,
                        fixed_version: None,
                        aliases: Vec::new(),
                        source: String::new(),
                        affected: Vec::new(),
                    },
                ],
            }],
            safe_count: 5,
            errors: Vec::new(),
            warnings: Vec::new(),
            ..Default::default()
        };
        let report = build_audit_report(&audit, 2, "complete", Vec::new());
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["command"], "audit");
        assert_eq!(json["status"], "complete");
        assert_eq!(json["vulnerabilities"].as_array().unwrap().len(), 2);
        assert_eq!(json["vulnerabilities"][0]["ecosystem"], "npm");
        assert_eq!(json["vulnerabilities"][0]["id"], "GHSA-abc");
        assert_eq!(json["vulnerabilities"][0]["severity"], "High");
        assert_eq!(
            json["vulnerabilities"][1]["severity"], "Unknown",
            "vulnerabilities with no severity data must serialize as Unknown"
        );
        assert_eq!(json["summary"]["packages_checked"], 6);
        assert_eq!(json["summary"]["vulnerable_packages"], 1);
        assert_eq!(json["summary"]["vulnerabilities"], 2);
    }

    #[test]
    fn audit_report_incomplete_when_errors_present() {
        let audit = AuditResult {
            vulnerable: Vec::new(),
            safe_count: 0,
            errors: vec!["network error".into()],
            warnings: Vec::new(),
            ..Default::default()
        };
        let report = build_audit_report(&audit, 0, "incomplete", Vec::new());
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["status"], "incomplete");
        assert_eq!(json["errors"][0], "network error");
        assert_eq!(json["summary"]["errors"], 1);
    }

    // ──────────────────────────────────────────────────────────────────────────
    // SARIF output unit tests
    // ──────────────────────────────────────────────────────────────────────────

    fn make_audit_with_vuln() -> AuditResult {
        AuditResult {
            vulnerable: vec![PackageAuditResult {
                package: Package {
                    name: "requests".into(),
                    version: "2.27.0".into(),
                    ecosystem: Ecosystem::PyPI,
                },
                vulnerabilities: vec![
                    Vulnerability {
                        id: "GHSA-abcd-1234-efgh".into(),
                        summary: Some("Remote code execution in requests".into()),
                        severity: Some("High".into()),
                        url: Some("https://osv.dev/vulnerability/GHSA-abcd-1234-efgh".into()),
                        fixed_version: Some("2.28.0".into()),
                        aliases: Vec::new(),
                        source: String::new(),
                        affected: Vec::new(),
                    },
                    Vulnerability {
                        id: "CVE-2023-99999".into(),
                        summary: None,
                        severity: Some("Medium".into()),
                        url: None,
                        fixed_version: None,
                        aliases: Vec::new(),
                        source: String::new(),
                        affected: Vec::new(),
                    },
                ],
            }],
            safe_count: 2,
            errors: Vec::new(),
            warnings: Vec::new(),
            ..Default::default()
        }
    }

    #[test]
    fn sarif_report_includes_schema_and_version() {
        let audit = make_audit_with_vuln();
        let occurrences = std::collections::HashMap::new();
        let log = build_sarif_audit_report(&audit, &occurrences);

        assert_eq!(log.schema, "https://json.schemastore.org/sarif-2.1.0.json");
        assert_eq!(log.version, "2.1.0");
        assert_eq!(log.runs.len(), 1);

        let json = serde_json::to_value(&log).unwrap();
        assert_eq!(
            json["$schema"],
            "https://json.schemastore.org/sarif-2.1.0.json"
        );
        assert_eq!(json["version"], "2.1.0");
        assert_eq!(json["runs"][0]["tool"]["driver"]["name"], "upd");
        assert_eq!(
            json["runs"][0]["tool"]["driver"]["informationUri"],
            "https://github.com/rvben/upd"
        );
    }

    #[test]
    fn sarif_rules_deduplicated_by_id() {
        // Two vulnerabilities with the same ID across different packages should
        // produce only one rule entry.
        let audit = AuditResult {
            vulnerable: vec![
                PackageAuditResult {
                    package: Package {
                        name: "pkg-a".into(),
                        version: "1.0.0".into(),
                        ecosystem: Ecosystem::Npm,
                    },
                    vulnerabilities: vec![Vulnerability {
                        id: "GHSA-dup-test".into(),
                        summary: Some("Shared vuln".into()),
                        severity: Some("High".into()),
                        url: None,
                        fixed_version: None,
                        aliases: Vec::new(),
                        source: String::new(),
                        affected: Vec::new(),
                    }],
                },
                PackageAuditResult {
                    package: Package {
                        name: "pkg-b".into(),
                        version: "2.0.0".into(),
                        ecosystem: Ecosystem::Npm,
                    },
                    vulnerabilities: vec![Vulnerability {
                        id: "GHSA-dup-test".into(),
                        summary: Some("Shared vuln".into()),
                        severity: Some("High".into()),
                        url: None,
                        fixed_version: None,
                        aliases: Vec::new(),
                        source: String::new(),
                        affected: Vec::new(),
                    }],
                },
            ],
            safe_count: 0,
            errors: Vec::new(),
            warnings: Vec::new(),
            ..Default::default()
        };

        let occurrences = std::collections::HashMap::new();
        let log = build_sarif_audit_report(&audit, &occurrences);
        let rules = &log.runs[0].tool.driver.rules;

        assert_eq!(
            rules.len(),
            1,
            "duplicate rule ID must appear only once; got {} rules",
            rules.len()
        );
        assert_eq!(rules[0].id, "GHSA-dup-test");
    }

    #[test]
    fn sarif_severity_mapping_critical_high_medium_low() {
        for (sev, expected_level) in [
            ("Critical", "error"),
            ("High", "error"),
            ("Medium", "warning"),
            ("Low", "note"),
            ("Unknown", "warning"),
        ] {
            let level = osv_severity_to_sarif_level(Some(sev));
            assert_eq!(
                level, expected_level,
                "severity '{}' should map to '{}'",
                sev, expected_level
            );
        }
        // None maps to warning
        assert_eq!(osv_severity_to_sarif_level(None), "warning");
    }

    #[test]
    fn sarif_result_locations_from_file_occurrences() {
        let audit = make_audit_with_vuln();

        let mut occurrences = std::collections::HashMap::new();
        occurrences.insert(
            (
                "requests".to_string(),
                "2.27.0".to_string(),
                "PyPI".to_string(),
            ),
            vec![
                ("requirements.txt".to_string(), Some(5usize)),
                ("setup.cfg".to_string(), None),
            ],
        );

        let log = build_sarif_audit_report(&audit, &occurrences);
        let results = &log.runs[0].results;

        // Two vulns × two locations each = 4 results total.
        // Each result for the first vuln should have two locations.
        let first_result = &results[0];
        assert_eq!(first_result.locations.len(), 2);

        let loc0 = &first_result.locations[0].physical_location;
        assert_eq!(loc0.artifact_location.uri, "requirements.txt");
        assert_eq!(loc0.region.as_ref().unwrap().start_line, 5);

        let loc1 = &first_result.locations[1].physical_location;
        assert_eq!(loc1.artifact_location.uri, "setup.cfg");
        assert!(
            loc1.region.is_none(),
            "line-less occurrence should have no region"
        );
    }

    #[test]
    fn sarif_result_properties_include_fixed_version() {
        let audit = make_audit_with_vuln();
        let occurrences = std::collections::HashMap::new();
        let log = build_sarif_audit_report(&audit, &occurrences);
        let json = serde_json::to_value(&log).unwrap();

        let first_result = &json["runs"][0]["results"][0];
        assert_eq!(first_result["properties"]["package"], "requests");
        assert_eq!(first_result["properties"]["version"], "2.27.0");
        assert_eq!(first_result["properties"]["ecosystem"], "PyPI");
        assert_eq!(first_result["properties"]["fixedVersion"], "2.28.0");
        assert_eq!(
            first_result["properties"]["url"],
            "https://osv.dev/vulnerability/GHSA-abcd-1234-efgh"
        );

        // Second vuln has no fixed_version - field should be absent.
        let second_result = &json["runs"][0]["results"][1];
        assert!(
            second_result["properties"].get("fixedVersion").is_none()
                || second_result["properties"]["fixedVersion"].is_null(),
            "fixedVersion must be absent when not set"
        );
    }

    #[test]
    fn audit_vulnerability_serializes_aliases_and_source_only_when_present() {
        let v = AuditVulnerability {
            package: "starlette".to_string(),
            version: "0.40.0".to_string(),
            ecosystem: "PyPI".to_string(),
            id: "GHSA-82w8-qh3p-5jfq".to_string(),
            summary: None,
            severity: None,
            fixed_version: None,
            url: None,
            aliases: vec!["CVE-2026-54283".to_string()],
            source: "GHSA".to_string(),
        };
        let json = serde_json::to_value(&v).unwrap();
        assert_eq!(json["aliases"][0], "CVE-2026-54283");
        assert_eq!(json["source"], "GHSA");

        let empty = AuditVulnerability {
            package: "starlette".to_string(),
            version: "0.40.0".to_string(),
            ecosystem: "PyPI".to_string(),
            id: "GHSA-82w8-qh3p-5jfq".to_string(),
            summary: None,
            severity: None,
            fixed_version: None,
            url: None,
            aliases: vec![],
            source: String::new(),
        };
        let json = serde_json::to_value(&empty).unwrap();
        assert!(
            json.get("aliases").is_none(),
            "empty aliases must be omitted"
        );
        assert!(json.get("source").is_none(), "empty source must be omitted");
    }

    #[test]
    fn normalized_specs_have_a_distinct_json_channel() {
        let mut result = UpdateResult::default();
        result.normalized.push(NormalizedSpec {
            package: "click".to_string(),
            section: "project.dependencies".to_string(),
            previous_spec: None,
            new_spec: ">=8.2.1".to_string(),
            version: "8.2.1".to_string(),
            previous_version: None,
            pinned: false,
            held_back_from: None,
            line_number: Some(4),
        });
        let report = build_update_file_report(
            Path::new("pyproject.toml"),
            FileType::PyProject,
            &result,
            None,
            |_, _| "minor",
        );
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["normalized"][0]["package"], "click");
        assert_eq!(json["normalized"][0]["section"], "project.dependencies");
        assert!(json["normalized"][0]["previous_spec"].is_null());
        assert_eq!(json["normalized"][0]["new_spec"], ">=8.2.1");
        assert_eq!(json["normalized"][0]["line"], 4);
    }
}
