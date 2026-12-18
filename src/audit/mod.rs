//! Security vulnerability auditing via OSV (Open Source Vulnerabilities) API

pub mod cache;
pub mod cvss;
pub mod suppress;

#[cfg(test)]
mod concurrency_tests;

use crate::registry::{RetryPolicy, get_with_retry, send_with_retry};
use anyhow::Result;
use futures::stream::{self, StreamExt};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Default OSV API base URL (override via `OsvClient::with_base_url`).
const DEFAULT_OSV_API_URL: &str = "https://api.osv.dev/v1";

/// Maximum packages per batch request (OSV limit)
const BATCH_SIZE: usize = 1000;

/// Maximum in-flight detail requests across all packages and calls on one client
const MAX_CONCURRENT_REQUESTS: usize = 20;

/// Bound package futures separately from their shared HTTP request budget.
const MAX_CONCURRENT_PACKAGES: usize = 20;

/// Retries for the batch query. One failed query leaves its whole batch
/// unaudited, so it waits longer than a registry lookup does: 500ms, 1s, 2s
/// and 4s, which outlasts a short outage.
const BATCH_RETRY: RetryPolicy = RetryPolicy {
    attempts: 5,
    base_delay: Duration::from_millis(500),
};

/// Cap for how many bytes of a non-success OSV response body we surface in
/// an error message. A proxy or CDN can return arbitrarily large HTML error
/// pages on the failure path, so we bound the read at the network layer
/// (via `Response::chunk`) rather than buffering the whole body and then
/// truncating. 1 KiB comfortably fits typical OSV/proxy diagnostics.
const ERROR_BODY_LIMIT: usize = 1024;

/// Read up to `max` bytes from `response`'s body and return them as a
/// lossy UTF-8 string. Stops early at the first chunk that fills the cap
/// so an oversized or slow body cannot stall the call up to the client
/// timeout or balloon memory beyond `max` bytes.
async fn read_bounded_body(response: &mut reqwest::Response, max: usize) -> String {
    let mut buf: Vec<u8> = Vec::with_capacity(max);
    while buf.len() < max {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = max - buf.len();
                let take = chunk.len().min(remaining);
                buf.extend_from_slice(&chunk[..take]);
                if take < chunk.len() {
                    break;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Ecosystem names for OSV API
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ecosystem {
    PyPI,
    Npm,
    CratesIo,
    Go,
    RubyGems,
    NuGet,
    Maven,
}

impl Ecosystem {
    /// Convert to OSV API ecosystem string
    pub fn as_str(&self) -> &'static str {
        match self {
            Ecosystem::PyPI => "PyPI",
            Ecosystem::Npm => "npm",
            Ecosystem::CratesIo => "crates.io",
            Ecosystem::Go => "Go",
            Ecosystem::RubyGems => "RubyGems",
            Ecosystem::NuGet => "NuGet",
            Ecosystem::Maven => "Maven",
        }
    }
}

/// A package to check for vulnerabilities
#[derive(Debug, Clone)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub ecosystem: Ecosystem,
}

/// A vulnerability found in a package
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vulnerability {
    /// Unique vulnerability ID (e.g., GHSA-xxxx-xxxx-xxxx, CVE-xxxx-xxxx)
    pub id: String,
    /// Short summary of the vulnerability
    pub summary: Option<String>,
    /// Severity level if available
    pub severity: Option<String>,
    /// URL for more information
    pub url: Option<String>,
    /// Fixed version if available
    pub fixed_version: Option<String>,
    /// Alternate identifiers for the same advisory (CVE-*, PYSEC-*, ...),
    /// straight from the OSV record. Lets findings be cross-referenced with
    /// scanners that report CVE ids.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Advisory database prefix of `id` (GHSA, PYSEC, GO, RUSTSEC, CVE, ...).
    #[serde(default)]
    pub source: String,
    /// Every version window the advisory marks affected for this package,
    /// so a candidate fix can be checked against each branch the advisory
    /// covers, not only the one the queried version sits on. Empty when the
    /// record carries no window upd can compare.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected: Vec<AffectedRange>,
}

/// One window of versions an advisory marks affected: from `introduced`
/// (`"0"` for every version) up to but excluding `fixed`, or up to and
/// including `last_affected`, and open-ended when it names neither. A
/// range's `limit` caps each of its windows, exclusively. A version the
/// advisory lists explicitly is the window from it to itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectedRange {
    pub introduced: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_affected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<String>,
}

impl AffectedRange {
    /// True when `version` falls inside this window under `compare`, the
    /// ecosystem's version ordering.
    pub fn contains(&self, version: &str, compare: impl Fn(&str, &str) -> Ordering) -> bool {
        let started = self.introduced == "0" || compare(version, &self.introduced).is_ge();
        started
            && match (&self.fixed, &self.last_affected) {
                (Some(fixed), _) => compare(version, fixed).is_lt(),
                (None, Some(last)) => compare(version, last).is_le(),
                (None, None) => true,
            }
            && self
                .limit
                .as_deref()
                .is_none_or(|limit| compare(version, limit).is_lt())
    }
}

/// Result of checking a package for vulnerabilities
#[derive(Debug, Clone)]
pub struct PackageAuditResult {
    pub package: Package,
    pub vulnerabilities: Vec<Vulnerability>,
}

/// Overall audit result
#[derive(Debug, Default)]
pub struct AuditResult {
    /// Packages with vulnerabilities
    pub vulnerable: Vec<PackageAuditResult>,
    /// Packages that are safe
    pub safe_count: usize,
    /// Errors encountered during audit (drive exit code 2)
    pub errors: Vec<String>,
    /// Coverage warnings: the audit ran, but some inputs could not be fully
    /// covered (e.g. go.mod predating go 1.17). Mark the report incomplete
    /// without failing the run.
    pub warnings: Vec<String>,
    /// Findings the configuration accepts (`[audit] ignore-advisories`). They
    /// are not in `vulnerable`, so they neither fail the audit nor count as
    /// unresolved, and every report still lists them with their reason.
    pub suppressed: Vec<suppress::SuppressedFinding>,
    /// Problems with the suppressions themselves: expired entries and entries
    /// that matched nothing. Kept apart from `warnings`, which mark the audit
    /// itself incomplete.
    pub suppression_warnings: Vec<String>,
}

impl AuditResult {
    pub fn total_vulnerabilities(&self) -> usize {
        self.vulnerable
            .iter()
            .map(|p| p.vulnerabilities.len())
            .sum()
    }

    pub fn vulnerable_packages(&self) -> usize {
        self.vulnerable.len()
    }
}

/// Convert an OSV fixed version into the format the package's manifest expects.
///
/// OSV reports Go versions in canonical form without the `v` prefix
/// (e.g. `1.7.17`), but go.mod require directives need `v1.7.17`. Modules
/// pinned at a `+incompatible` version stay `+incompatible` after a bump, so
/// that suffix is carried over from the installed version when the advisory's
/// fixed version has no build metadata of its own. All other ecosystems use
/// the OSV string as-is.
pub(crate) fn manifest_fix_version(package: &Package, fixed: &str) -> String {
    match package.ecosystem {
        Ecosystem::Go => {
            let mut version = if fixed.starts_with('v') {
                fixed.to_string()
            } else {
                format!("v{fixed}")
            };
            if package.version.ends_with("+incompatible") && !version.contains('+') {
                version.push_str("+incompatible");
            }
            version
        }
        _ => fixed.to_string(),
    }
}

/// Return a sort key for a severity string such that Critical sorts first.
///
/// Lower numeric values sort earlier, so Critical = 0, Unknown = 5.
pub(crate) fn severity_sort_key(severity: Option<&str>) -> u8 {
    match severity {
        Some("Critical") => 0,
        Some("High") => 1,
        Some("Medium") => 2,
        Some("Low") => 3,
        Some("None") => 4,
        _ => 5, // Unknown or unexpected values sort last
    }
}

/// OSV API client for vulnerability checking
pub struct OsvClient {
    client: Client,
    base_url: String,
    batch_retry: RetryPolicy,
    detail_permits: tokio::sync::Semaphore,
}

impl OsvClient {
    pub fn new() -> Self {
        let base_url =
            std::env::var("OSV_API_URL").unwrap_or_else(|_| DEFAULT_OSV_API_URL.to_string());
        Self::with_base_url(base_url)
    }

    /// Create a client pointing at a custom base URL (used by tests).
    pub fn with_base_url(base_url: String) -> Self {
        Self {
            client: crate::http::apply(
                Client::builder().timeout(Duration::from_secs(30))
            )
            .build()
            .expect("Failed to create HTTP client. This usually indicates a TLS/SSL configuration issue on your system."),
            base_url,
            batch_retry: BATCH_RETRY,
            detail_permits: tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS),
        }
    }

    /// Keep the batch query's attempts but not its waits.
    #[cfg(test)]
    fn without_retry_delay(mut self) -> Self {
        self.batch_retry.base_delay = Duration::from_millis(1);
        self
    }

    /// Check a batch of packages for vulnerabilities
    pub async fn check_packages(&self, packages: &[Package]) -> Result<AuditResult> {
        self.check_packages_cached(packages, None, false).await
    }

    /// Check packages for vulnerabilities with optional disk-backed caching.
    ///
    /// - `cache`: when `Some`, fresh cache entries are returned directly and new
    ///   OSV responses are written back. Pass `None` to disable caching entirely
    ///   (equivalent to the previous `check_packages` behavior).
    /// - `offline`: when `true`, the cache is the only source of truth. Any
    ///   package whose cache entry is missing or expired is reported as an error
    ///   and contributes to exit-code 2. OSV is never contacted.
    pub async fn check_packages_cached(
        &self,
        packages: &[Package],
        cache: Option<&Arc<Mutex<cache::AuditCache>>>,
        offline: bool,
    ) -> Result<AuditResult> {
        use cache::AuditKey;

        let mut result = AuditResult::default();

        // Partition packages into cache-hits and misses.
        let mut uncached: Vec<Package> = Vec::new();

        for package in packages {
            let key = AuditKey::new(package.ecosystem.as_str(), &package.name, &package.version);

            // Try cache first (if enabled).
            if let Some(c) = cache
                && let Ok(guard) = c.lock()
                && let Some(entry) = guard.get(&key)
            {
                // Cache hit - replay the stored result.
                let mut vulns = entry.vulnerabilities.clone();
                if vulns.is_empty() {
                    result.safe_count += 1;
                } else {
                    vulns.sort_by_key(|v| severity_sort_key(v.severity.as_deref()));
                    result.vulnerable.push(PackageAuditResult {
                        package: package.clone(),
                        vulnerabilities: vulns,
                    });
                }
                continue;
            }

            // Cache miss.
            if offline {
                result.errors.push(format!(
                    "cache miss, cannot audit {}/{} {} offline",
                    package.ecosystem.as_str(),
                    package.name,
                    package.version
                ));
            } else {
                uncached.push(package.clone());
            }
        }

        // Query OSV for packages not satisfied by the cache.
        for chunk in uncached.chunks(BATCH_SIZE) {
            match self.query_batch(chunk).await {
                Ok(batch_results) => {
                    for (package, mut vulns, detail_errors) in batch_results {
                        let key = AuditKey::new(
                            package.ecosystem.as_str(),
                            &package.name,
                            &package.version,
                        );

                        // Write back to cache before sorting/consuming. An
                        // advisory read without its details is not cached, so
                        // the next run asks again instead of reusing the gap.
                        if detail_errors.is_empty()
                            && let Some(c) = cache
                            && let Ok(mut guard) = c.lock()
                        {
                            guard.set(&key, vulns.clone());
                        }
                        result.errors.extend(detail_errors);

                        if vulns.is_empty() {
                            result.safe_count += 1;
                        } else {
                            vulns.sort_by_key(|v| severity_sort_key(v.severity.as_deref()));
                            result.vulnerable.push(PackageAuditResult {
                                package,
                                vulnerabilities: vulns,
                            });
                        }
                    }
                }
                Err(e) => {
                    let pkg_names: Vec<&str> = chunk.iter().map(|p| p.name.as_str()).collect();
                    result.errors.push(format!(
                        "Batch query failed for [{}]: {e:#}",
                        pkg_names.join(", ")
                    ));
                }
            }
        }

        Ok(result)
    }

    /// Query OSV API for a batch of packages
    async fn query_batch(
        &self,
        packages: &[Package],
    ) -> Result<Vec<(Package, Vec<Vulnerability>, Vec<String>)>> {
        let queries: Vec<OsvQuery> = packages
            .iter()
            .map(|p| OsvQuery {
                package: OsvPackage {
                    name: p.name.clone(),
                    ecosystem: p.ecosystem.as_str().to_string(),
                },
                version: p.version.clone(),
            })
            .collect();

        let request = OsvBatchRequest { queries };

        let url = format!("{}/querybatch", self.base_url);
        let mut response = send_with_retry(self.batch_retry, &url, || {
            self.client.post(&url).json(&request)
        })
        .await?;

        if !response.status().is_success() {
            let status = response.status();
            let snippet = read_bounded_body(&mut response, ERROR_BODY_LIMIT).await;
            if snippet.is_empty() {
                anyhow::bail!("OSV API error: HTTP {}", status);
            } else {
                anyhow::bail!("OSV API error: HTTP {}: {}", status, snippet);
            }
        }

        let batch_response: OsvBatchResponse = response.json().await?;

        // OSV answers each query in order, one result per query. Any other
        // count leaves no way to tell which result belongs to which package, so
        // the whole batch is unanswered rather than partly read as clean.
        if batch_response.results.len() != packages.len() {
            anyhow::bail!(
                "OSV answered {} results for {} queries",
                batch_response.results.len(),
                packages.len()
            );
        }

        // Overlap packages without multiplying the detail request limit. Do not
        // let a slow early package prevent later packages from starting, but
        // restore input order before returning results to the cache/report path.
        let jobs = batch_response.results.into_iter().enumerate();
        let mut results: Vec<_> = stream::iter(jobs)
            .map(|(i, osv_result)| {
                let package = packages[i].clone();
                async move {
                    let (vulns, errors) = self
                        .fetch_vulnerability_details(&osv_result.vulns, &package)
                        .await;
                    (i, package, vulns, errors)
                }
            })
            .buffer_unordered(MAX_CONCURRENT_PACKAGES)
            .collect()
            .await;
        results.sort_unstable_by_key(|(i, ..)| *i);
        Ok(results
            .into_iter()
            .map(|(_, package, vulns, errors)| (package, vulns, errors))
            .collect())
    }

    /// Fetch full vulnerability details for a list of vulnerability IDs (in
    /// parallel). An advisory whose details cannot be read is still returned,
    /// by ID alone, so the package stays reported as affected; the second
    /// value names each such advisory, because its fix and severity are then
    /// unknown rather than absent.
    async fn fetch_vulnerability_details(
        &self,
        vuln_refs: &[OsvVulnRef],
        package: &Package,
    ) -> (Vec<Vulnerability>, Vec<String>) {
        // Owned IDs keep the nested request stream Send for spawned callers.
        let ids: Vec<_> = vuln_refs
            .iter()
            .map(|vuln_ref| vuln_ref.id.clone())
            .collect();
        let fetched: Vec<_> = stream::iter(ids)
            .map(|id| async move {
                match self.fetch_vuln_by_id(&id, package).await {
                    Ok(vuln) => (vuln, None),
                    Err(e) => {
                        let error = format!(
                            "Could not read advisory {id} for {}/{} {}: {e:#}",
                            package.ecosystem.as_str(),
                            package.name,
                            package.version
                        );
                        let vuln = Vulnerability {
                            id: id.clone(),
                            summary: None,
                            severity: None,
                            url: Some(format!("https://osv.dev/vulnerability/{}", id)),
                            fixed_version: None,
                            aliases: Vec::new(),
                            source: advisory_source(&id),
                            affected: Vec::new(),
                        };
                        (vuln, Some(error))
                    }
                }
            })
            .buffer_unordered(MAX_CONCURRENT_REQUESTS)
            .collect()
            .await;
        let mut errors = Vec::new();
        let vulns = fetched
            .into_iter()
            .map(|(vuln, error)| {
                errors.extend(error);
                vuln
            })
            .collect();
        (vulns, errors)
    }

    /// Fetch vulnerability details by ID
    async fn fetch_vuln_by_id(&self, id: &str, package: &Package) -> Result<Vulnerability> {
        let _permit = self.detail_permits.acquire().await?;
        let url = format!("{}/vulns/{}", self.base_url, id);
        let response = get_with_retry(&self.client, &url).await?;

        if !response.status().is_success() {
            anyhow::bail!(
                "Failed to fetch vulnerability {}: HTTP {}",
                id,
                response.status()
            );
        }

        let vuln: OsvVulnerability = response.json().await?;

        // Resolve severity: prefer database_specific label, then CVSS vector.
        // database_specific.severity takes priority because it is curated by
        // the advisory database and is often more accurate than a computed score.
        let db_severity = vuln
            .database_specific
            .as_ref()
            .and_then(|db| db.get("severity"))
            .and_then(|v| v.as_str());
        let cvss_vector = vuln
            .severity
            .as_ref()
            .and_then(|s| s.first())
            .map(|s| s.score.as_str());
        let resolved = cvss::resolve_severity(db_severity, cvss_vector);
        // All resolved labels, including "Unknown", are serialised so that
        // JSON consumers see a consistent schema regardless of whether
        // severity data was available. "Unknown" sorts last in the sort key,
        // matching the same position as None would have occupied.
        let severity = Some(resolved.as_severity_string());

        // Extract the fixed version from affected ranges, scoped to the
        // queried package and the range branch containing its version. See
        // `fixed_version_for` for why: a multi-package advisory can list
        // another package's fix, and a multi-branch advisory (LTS series)
        // can list a fix for a branch the installed version isn't on.
        let fixed_version = vuln
            .affected
            .as_deref()
            .and_then(|affected| fixed_version_for(affected, package));
        let affected = vuln
            .affected
            .as_deref()
            .map(|affected| affected_ranges_for(affected, package))
            .unwrap_or_default();

        // Get reference URL
        let url = vuln
            .references
            .as_ref()
            .and_then(|refs| refs.first())
            .map(|r| r.url.clone())
            .unwrap_or_else(|| format!("https://osv.dev/vulnerability/{}", id));

        let source = advisory_source(&vuln.id);
        Ok(Vulnerability {
            id: vuln.id,
            summary: vuln.summary,
            severity,
            url: Some(url),
            fixed_version,
            aliases: vuln.aliases.unwrap_or_default(),
            source,
            affected,
        })
    }
}

impl Default for OsvClient {
    fn default() -> Self {
        Self::new()
    }
}

// OSV API request/response types

#[derive(Debug, Serialize)]
struct OsvQuery {
    package: OsvPackage,
    version: String,
}

#[derive(Debug, Serialize)]
struct OsvPackage {
    name: String,
    ecosystem: String,
}

#[derive(Debug, Serialize)]
struct OsvBatchRequest {
    queries: Vec<OsvQuery>,
}

#[derive(Debug, Deserialize)]
struct OsvBatchResponse {
    results: Vec<OsvBatchResult>,
}

#[derive(Debug, Deserialize)]
struct OsvBatchResult {
    #[serde(default)]
    vulns: Vec<OsvVulnRef>,
}

#[derive(Debug, Deserialize)]
struct OsvVulnRef {
    id: String,
}

#[derive(Debug, Deserialize)]
struct OsvVulnerability {
    id: String,
    summary: Option<String>,
    #[serde(default)]
    aliases: Option<Vec<String>>,
    severity: Option<Vec<OsvSeverity>>,
    references: Option<Vec<OsvReference>>,
    affected: Option<Vec<OsvAffected>>,
    database_specific: Option<HashMap<String, serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
struct OsvSeverity {
    score: String,
}

#[derive(Debug, Deserialize)]
struct OsvReference {
    url: String,
}

#[derive(Debug, Deserialize)]
struct OsvAffected {
    #[serde(default)]
    package: Option<OsvAffectedPackage>,
    ranges: Option<Vec<OsvRange>>,
    /// Versions the advisory enumerates as affected, alongside or instead
    /// of `ranges`.
    #[serde(default)]
    versions: Option<Vec<String>>,
}

/// The `affected[].package` field of an OSV record: identifies which package
/// (name + ecosystem) an affected entry's ranges apply to. Multi-package
/// advisories carry one entry per package.
#[derive(Debug, Deserialize)]
struct OsvAffectedPackage {
    name: Option<String>,
    ecosystem: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OsvRange {
    /// OSV range type: `ECOSYSTEM`, `SEMVER`, or `GIT`. A `GIT` range's `fixed`
    /// event is a commit SHA, not an installable version.
    #[serde(rename = "type")]
    range_type: Option<String>,
    events: Option<Vec<OsvEvent>>,
}

/// Returns `true` when a string looks like a 40-character Git commit SHA, which
/// must never be treated as an installable package version.
fn looks_like_git_sha(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Advisory database prefix of an OSV id: the segment before the first `-`.
/// `GO-2026-5029` -> `GO`, `GHSA-x-y-z` -> `GHSA`, `CVE-2026-1` -> `CVE`.
pub fn advisory_source(id: &str) -> String {
    id.split('-').next().unwrap_or_default().to_string()
}

#[derive(Debug, Deserialize)]
struct OsvEvent {
    #[serde(default)]
    introduced: Option<String>,
    #[serde(default)]
    fixed: Option<String>,
    #[serde(default)]
    last_affected: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

/// True when an `affected[]` entry applies to the queried package. Entries
/// without a package field match defensively (single-package advisories from
/// some sources omit it). PyPI names compare PEP 503-normalized; all other
/// ecosystems compare exactly. Ecosystem strings compare case-insensitively.
fn affected_matches(affected_pkg: Option<&OsvAffectedPackage>, package: &Package) -> bool {
    let Some(ap) = affected_pkg else { return true };
    let eco_ok = ap
        .ecosystem
        .as_deref()
        .map(|e| e.eq_ignore_ascii_case(package.ecosystem.as_str()))
        .unwrap_or(true);
    let name_ok = ap
        .name
        .as_deref()
        .map(|n| match package.ecosystem {
            Ecosystem::PyPI => {
                crate::normalize::pep503_normalize(n)
                    == crate::normalize::pep503_normalize(&package.name)
            }
            _ => n == package.name,
        })
        .unwrap_or(true);
    eco_ok && name_ok
}

/// The fixed version for `package` from an advisory's `affected[]` entries.
/// Only entries matching the queried package are considered, and within them
/// only the range branch CONTAINING the queried version contributes its
/// `fixed` event - a multi-branch advisory (LTS series) must never yield a
/// fix from a different branch, or automated floors would write a
/// satisfiable-but-useless constraint. Returns `None` when the containing
/// branch has no installable fix.
fn fixed_version_for(affected: &[OsvAffected], package: &Package) -> Option<String> {
    use crate::version::compare::compare_versions;
    for entry in affected
        .iter()
        .filter(|a| affected_matches(a.package.as_ref(), package))
    {
        for range in entry.ranges.iter().flatten() {
            let version_typed = match range.range_type.as_deref() {
                Some(t) => t.eq_ignore_ascii_case("ECOSYSTEM") || t.eq_ignore_ascii_case("SEMVER"),
                None => true,
            };
            if !version_typed {
                continue;
            }
            // Walk events in order, tracking whether the queried version is
            // inside the currently open introduced..fixed window. The shared
            // comparator strips a leading `v` (Go) and is total, so every
            // comparison yields an Ordering.
            let mut in_window = false;
            for event in range.events.iter().flatten() {
                if let Some(intro) = event.introduced.as_deref() {
                    in_window =
                        intro == "0" || compare_versions(&package.version, intro) != Ordering::Less;
                } else if let Some(fix) = event.fixed.as_deref() {
                    if in_window
                        && !looks_like_git_sha(fix)
                        && compare_versions(&package.version, fix) == Ordering::Less
                    {
                        return Some(fix.to_string());
                    }
                    in_window = false;
                } else if event.last_affected.is_some() {
                    // Window closes with no fix; nothing to return from it.
                    in_window = false;
                }
            }
        }
    }
    None
}

/// Every window an advisory's `affected[]` entries mark affected for
/// `package`, across all of its branches, so that a release chosen as a fix
/// can be checked against the whole advisory rather than the one branch
/// `fixed_version_for` reads. Events are read in order, as there; a window
/// still open when its events run out, or closed by a Git commit rather
/// than a version, stays open-ended up to the range's `limit` (`*` is no
/// limit), since nothing else bounds it that upd can compare.
fn affected_ranges_for(affected: &[OsvAffected], package: &Package) -> Vec<AffectedRange> {
    let mut windows = Vec::new();
    for entry in affected
        .iter()
        .filter(|a| affected_matches(a.package.as_ref(), package))
    {
        for range in entry.ranges.iter().flatten() {
            let version_typed = match range.range_type.as_deref() {
                Some(t) => t.eq_ignore_ascii_case("ECOSYSTEM") || t.eq_ignore_ascii_case("SEMVER"),
                None => true,
            };
            if !version_typed {
                continue;
            }
            let limit = range
                .events
                .iter()
                .flatten()
                .find_map(|event| event.limit.as_deref())
                .filter(|limit| *limit != "*" && !looks_like_git_sha(limit));
            let mut open: Option<&str> = None;
            let close = |introduced: &str, fixed: Option<&str>, last: Option<&str>| AffectedRange {
                introduced: introduced.to_string(),
                fixed: fixed.map(str::to_string),
                last_affected: last.map(str::to_string),
                limit: limit.map(str::to_string),
            };
            for event in range.events.iter().flatten() {
                if let Some(intro) = event.introduced.as_deref() {
                    if let Some(start) = open.replace(intro) {
                        windows.push(close(start, None, None));
                    }
                } else if let Some(fix) = event.fixed.as_deref() {
                    if let Some(start) = open.take() {
                        let fix = (!looks_like_git_sha(fix)).then_some(fix);
                        windows.push(close(start, fix, None));
                    }
                } else if let Some(last) = event.last_affected.as_deref()
                    && let Some(start) = open.take()
                {
                    windows.push(close(start, None, Some(last)));
                }
            }
            if let Some(start) = open {
                windows.push(close(start, None, None));
            }
        }
        for version in entry.versions.iter().flatten() {
            windows.push(AffectedRange {
                introduced: version.clone(),
                fixed: None,
                last_affected: Some(version.clone()),
                limit: None,
            });
        }
    }
    windows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ecosystem_as_str() {
        assert_eq!(Ecosystem::PyPI.as_str(), "PyPI");
        assert_eq!(Ecosystem::Npm.as_str(), "npm");
        assert_eq!(Ecosystem::CratesIo.as_str(), "crates.io");
        assert_eq!(Ecosystem::Go.as_str(), "Go");
        assert_eq!(Ecosystem::RubyGems.as_str(), "RubyGems");
        // OSV schema uses "NuGet" (capital N, capital G) as the ecosystem
        // identifier: https://ossf.github.io/osv-schema/#affectedpackage-field
        assert_eq!(Ecosystem::NuGet.as_str(), "NuGet");
    }

    #[test]
    fn test_every_ecosystem_has_unique_osv_identifier() {
        // Protects against accidental collisions when new ecosystems are
        // added. All OSV ecosystem IDs must be distinct.
        let all = [
            Ecosystem::PyPI,
            Ecosystem::Npm,
            Ecosystem::CratesIo,
            Ecosystem::Go,
            Ecosystem::RubyGems,
            Ecosystem::NuGet,
            Ecosystem::Maven,
        ];
        let mut seen = std::collections::HashSet::new();
        for eco in all {
            assert!(
                seen.insert(eco.as_str()),
                "duplicate ecosystem identifier: {}",
                eco.as_str()
            );
        }
    }

    #[test]
    fn test_audit_result_counts() {
        let mut result = AuditResult {
            safe_count: 5,
            ..Default::default()
        };
        result.vulnerable.push(PackageAuditResult {
            package: Package {
                name: "test".to_string(),
                version: "1.0.0".to_string(),
                ecosystem: Ecosystem::PyPI,
            },
            vulnerabilities: vec![
                Vulnerability {
                    id: "CVE-2024-001".to_string(),
                    summary: Some("Test vuln".to_string()),
                    severity: Some("HIGH".to_string()),
                    url: None,
                    fixed_version: Some("1.0.1".to_string()),
                    aliases: Vec::new(),
                    source: String::new(),
                    affected: Vec::new(),
                },
                Vulnerability {
                    id: "CVE-2024-002".to_string(),
                    summary: None,
                    severity: None,
                    url: None,
                    fixed_version: None,
                    aliases: Vec::new(),
                    source: String::new(),
                    affected: Vec::new(),
                },
            ],
        });

        assert_eq!(result.total_vulnerabilities(), 2);
        assert_eq!(result.vulnerable_packages(), 1);
    }

    #[tokio::test]
    async fn test_check_packages_sends_nuget_ecosystem_and_reports_vulnerabilities() {
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        let expected_batch_body = serde_json::json!({
            "queries": [
                {
                    "package": { "name": "Newtonsoft.Json", "ecosystem": "NuGet" },
                    "version": "12.0.2"
                }
            ]
        });

        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .and(body_json(&expected_batch_body))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [
                    { "vulns": [{ "id": "GHSA-nuget-test" }] }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/vulns/GHSA-nuget-test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "GHSA-nuget-test",
                "summary": "test",
                "affected": [{
                    "ranges": [{
                        "events": [{ "introduced": "0" }, { "fixed": "13.0.1" }]
                    }]
                }],
                "references": [{ "url": "https://example/nuget" }]
            })))
            .mount(&server)
            .await;

        let client = OsvClient::with_base_url(server.uri());
        let audit = client
            .check_packages(&[Package {
                name: "Newtonsoft.Json".into(),
                version: "12.0.2".into(),
                ecosystem: Ecosystem::NuGet,
            }])
            .await
            .unwrap();

        assert_eq!(audit.vulnerable.len(), 1);
        assert_eq!(audit.vulnerable[0].package.name, "Newtonsoft.Json");
        assert_eq!(audit.vulnerable[0].vulnerabilities.len(), 1);
        assert_eq!(audit.vulnerable[0].vulnerabilities[0].id, "GHSA-nuget-test");
        assert_eq!(
            audit.vulnerable[0].vulnerabilities[0]
                .fixed_version
                .as_deref(),
            Some("13.0.1")
        );
    }

    #[tokio::test]
    async fn test_fixed_version_prefers_ecosystem_over_git_sha() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "vulns": [{ "id": "PYSEC-git-test" }] }]
            })))
            .mount(&server)
            .await;

        // OSV record where the GIT range (a commit SHA) is listed first and an
        // ECOSYSTEM range carries the real fixed version.
        Mock::given(method("GET"))
            .and(path("/vulns/PYSEC-git-test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "PYSEC-git-test",
                "summary": "test",
                "affected": [{
                    "ranges": [
                        { "type": "GIT", "events": [
                            { "introduced": "0" },
                            { "fixed": "c45d7c49ea75133e52ab22a8e9e13173938e36ff" }
                        ]},
                        { "type": "ECOSYSTEM", "events": [
                            { "introduced": "0" },
                            { "fixed": "2.20.0" }
                        ]}
                    ]
                }],
                "references": [{ "url": "https://example/git" }]
            })))
            .mount(&server)
            .await;

        let client = OsvClient::with_base_url(server.uri());
        let audit = client
            .check_packages(&[Package {
                name: "requests".into(),
                version: "2.19.0".into(),
                ecosystem: Ecosystem::PyPI,
            }])
            .await
            .unwrap();

        assert_eq!(audit.vulnerable.len(), 1);
        assert_eq!(
            audit.vulnerable[0].vulnerabilities[0]
                .fixed_version
                .as_deref(),
            Some("2.20.0"),
            "fixed_version must come from the ECOSYSTEM range, never the GIT commit SHA"
        );
    }

    #[tokio::test]
    async fn test_fixed_version_is_none_when_only_git_range() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "vulns": [{ "id": "PYSEC-git-only" }] }]
            })))
            .mount(&server)
            .await;

        // OSV record with only a GIT range: there is no installable version fix,
        // so fixed_version must be None (not a commit SHA).
        Mock::given(method("GET"))
            .and(path("/vulns/PYSEC-git-only"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "PYSEC-git-only",
                "summary": "test",
                "affected": [{
                    "ranges": [
                        { "type": "GIT", "events": [
                            { "fixed": "644124ecd0b6e417c527191f866daa05a5a2056d" }
                        ]}
                    ]
                }],
                "references": [{ "url": "https://example/git" }]
            })))
            .mount(&server)
            .await;

        let client = OsvClient::with_base_url(server.uri());
        let audit = client
            .check_packages(&[Package {
                name: "requests".into(),
                version: "2.19.0".into(),
                ecosystem: Ecosystem::PyPI,
            }])
            .await
            .unwrap();

        assert_eq!(audit.vulnerable.len(), 1);
        assert_eq!(
            audit.vulnerable[0].vulnerabilities[0]
                .fixed_version
                .as_deref(),
            None,
            "a GIT-only advisory has no installable version fix; must not surface the SHA"
        );
    }

    #[tokio::test]
    async fn test_check_packages_reports_safe_when_no_vulnerabilities() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "vulns": [] }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = OsvClient::with_base_url(server.uri());
        let audit = client
            .check_packages(&[Package {
                name: "Serilog".into(),
                version: "4.0.0".into(),
                ecosystem: Ecosystem::NuGet,
            }])
            .await
            .unwrap();

        assert!(audit.vulnerable.is_empty());
        assert_eq!(audit.safe_count, 1);
        assert!(audit.errors.is_empty());
    }

    /// Serve one batch answer with `results` entries for `asked` packages and
    /// return what `check_packages_cached` makes of it, with the cache used.
    async fn audit_with_batch_answer(
        results: usize,
        asked: usize,
    ) -> (
        AuditResult,
        std::sync::Arc<std::sync::Mutex<cache::AuditCache>>,
    ) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let answer: Vec<_> = (0..results)
            .map(|_| serde_json::json!({ "vulns": [] }))
            .collect();
        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "results": answer })),
            )
            .expect(1)
            .mount(&server)
            .await;

        let cache = cache::AuditCache::new_shared();
        let client = OsvClient::with_base_url(server.uri());
        let pkgs: Vec<_> = (0..asked)
            .map(|i| sample_package(&format!("pkg-{i}")))
            .collect();
        let result = client
            .check_packages_cached(&pkgs, Some(&cache), false)
            .await
            .unwrap();
        (result, cache)
    }

    #[tokio::test]
    async fn a_batch_answer_with_fewer_results_than_queries_checks_none_of_it() {
        let (result, cache) = audit_with_batch_answer(1, 3).await;

        assert_eq!(
            result.safe_count, 0,
            "no package of a mismatched batch may count as safe"
        );
        assert!(result.vulnerable.is_empty());
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        let err = &result.errors[0];
        assert!(err.contains("1 results for 3 queries"), "{err}");
        for name in ["pkg-0", "pkg-1", "pkg-2"] {
            assert!(err.contains(name), "the error must name {name}: {err}");
            let key = cache::AuditKey::new("PyPI", name, "1.0.0");
            assert!(
                cache.lock().unwrap().get(&key).is_none(),
                "{name} must not be cached from a mismatched batch"
            );
        }
    }

    #[tokio::test]
    async fn a_batch_answer_with_more_results_than_queries_checks_none_of_it() {
        let (result, _cache) = audit_with_batch_answer(3, 2).await;

        assert_eq!(result.safe_count, 0);
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(
            result.errors[0].contains("3 results for 2 queries"),
            "{}",
            result.errors[0]
        );
    }

    #[tokio::test]
    async fn a_batch_answer_with_one_result_per_query_is_used() {
        let (result, _cache) = audit_with_batch_answer(3, 3).await;

        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.safe_count, 3);
    }

    // ─── check_packages_cached unit tests ────────────────────────────────────

    fn sample_package(name: &str) -> Package {
        Package {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            ecosystem: Ecosystem::PyPI,
        }
    }

    #[tokio::test]
    async fn cached_offline_with_empty_cache_reports_error_per_package() {
        // With an empty cache and offline=true, every package should produce
        // one error and OSV should never be contacted (no mock server needed).
        let client = OsvClient::with_base_url("http://127.0.0.1:0".to_string());
        let cache = cache::AuditCache::new_shared();
        let pkgs = vec![sample_package("requests"), sample_package("flask")];

        let result = client
            .check_packages_cached(&pkgs, Some(&cache), true)
            .await
            .unwrap();

        assert_eq!(
            result.errors.len(),
            2,
            "one error per cache-miss package in offline mode"
        );
        assert!(result.vulnerable.is_empty());
        assert_eq!(result.safe_count, 0);
        for err in &result.errors {
            assert!(
                err.contains("cache miss"),
                "error message should mention 'cache miss': {err}"
            );
        }
    }

    #[tokio::test]
    async fn cached_offline_with_populated_cache_skips_osv() {
        use cache::{AuditCache, AuditKey};

        // Pre-populate cache with a known vulnerability entry.
        let cache = AuditCache::new_shared();
        {
            let mut guard = cache.lock().unwrap();
            let key = AuditKey::new("PyPI", "requests", "1.0.0");
            guard.set(
                &key,
                vec![Vulnerability {
                    id: "CVE-CACHED".to_string(),
                    summary: None,
                    severity: None,
                    url: None,
                    fixed_version: None,
                    aliases: Vec::new(),
                    source: String::new(),
                    affected: Vec::new(),
                }],
            );
        }

        // Point client at an unused address - if OSV were contacted, the test
        // would fail with a connection error.
        let client = OsvClient::with_base_url("http://127.0.0.1:0".to_string());
        let pkgs = vec![sample_package("requests")];

        let result = client
            .check_packages_cached(&pkgs, Some(&cache), true)
            .await
            .unwrap();

        assert!(
            result.errors.is_empty(),
            "no errors when cache is populated"
        );
        assert_eq!(result.vulnerable.len(), 1);
        assert_eq!(result.vulnerable[0].vulnerabilities[0].id, "CVE-CACHED");
    }

    #[tokio::test]
    async fn cached_online_miss_queries_osv_and_populates_cache() {
        use cache::{AuditCache, AuditKey};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "vulns": [] }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let cache = AuditCache::new_shared();
        let client = OsvClient::with_base_url(server.uri());
        let pkgs = vec![sample_package("safe-pkg")];

        let result = client
            .check_packages_cached(&pkgs, Some(&cache), false)
            .await
            .unwrap();

        assert!(result.errors.is_empty());
        assert_eq!(result.safe_count, 1);

        // Verify that the cache was populated.
        let guard = cache.lock().unwrap();
        let key = AuditKey::new("PyPI", "safe-pkg", "1.0.0");
        let entry = guard
            .get(&key)
            .expect("cache should be populated after OSV query");
        assert!(entry.vulnerabilities.is_empty());
    }

    #[tokio::test]
    async fn cached_online_hit_skips_osv() {
        use cache::{AuditCache, AuditKey};
        use wiremock::MockServer;

        // Start a mock server but mount NO mocks - any request would be unexpected.
        let server = MockServer::start().await;

        let cache = AuditCache::new_shared();
        {
            let mut guard = cache.lock().unwrap();
            let key = AuditKey::new("PyPI", "cached-pkg", "1.0.0");
            guard.set(&key, vec![]);
        }

        let client = OsvClient::with_base_url(server.uri());
        let pkgs = vec![Package {
            name: "cached-pkg".to_string(),
            version: "1.0.0".to_string(),
            ecosystem: Ecosystem::PyPI,
        }];

        let result = client
            .check_packages_cached(&pkgs, Some(&cache), false)
            .await
            .unwrap();

        assert!(result.errors.is_empty());
        assert_eq!(result.safe_count, 1);
        // wiremock will assert that no requests were received when the server drops.
    }

    // ─── batch failure error message ─────────────────────────────────────────

    #[tokio::test]
    async fn batch_failure_error_includes_package_names_status_and_body() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        // OSV returns a non-success response with a body. Both should surface
        // in the AuditResult error so operators can diagnose the failure.
        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .respond_with(
                ResponseTemplate::new(503).set_body_string("upstream temporarily unavailable"),
            )
            .mount(&server)
            .await;

        let client = OsvClient::with_base_url(server.uri()).without_retry_delay();
        let pkgs = vec![
            Package {
                name: "requests".into(),
                version: "2.0.0".into(),
                ecosystem: Ecosystem::PyPI,
            },
            Package {
                name: "boto3".into(),
                version: "1.0.0".into(),
                ecosystem: Ecosystem::PyPI,
            },
        ];

        let result = client.check_packages(&pkgs).await.unwrap();

        assert!(result.vulnerable.is_empty());
        assert_eq!(
            result.errors.len(),
            1,
            "one error for the failing batch, got {:?}",
            result.errors
        );
        let err = &result.errors[0];
        assert!(
            err.contains("requests") && err.contains("boto3"),
            "error should list the failing batch's package names: {err}"
        );
        assert!(
            err.contains("503"),
            "error should include the HTTP status: {err}"
        );
        assert!(
            err.contains("upstream temporarily unavailable"),
            "error should include the response body: {err}"
        );
    }

    #[tokio::test]
    async fn batch_failure_stops_reading_at_cap_when_body_stalls() {
        // Stand up a TCP server that lies about Content-Length: it claims
        // 1 MB but only delivers 2 KiB, then stalls forever. The bounded
        // read in query_batch must fill its 1 KiB cap from the head of
        // the body and return immediately. An unbounded read (e.g.
        // `response.text().await`) would block until either the rest of
        // the body arrives or the 30 s client timeout fires.
        use std::time::{Duration, Instant};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // The query is retried, so every connection gets the same answer and
        // is kept open without further bytes until the test aborts the task.
        let server = tokio::spawn(async move {
            let mut open = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();

                // Drain the request until we see the empty header line.
                let mut buf = [0u8; 4096];
                loop {
                    let n = match stream.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }

                // Headers promise 1 MB; we send only 2 KiB then stall.
                let head = b"HTTP/1.1 503 Service Unavailable\r\n\
                             Content-Type: text/plain\r\n\
                             Content-Length: 1000000\r\n\
                             Connection: close\r\n\r\n";
                let _ = stream.write_all(head).await;
                let _ = stream.write_all(&vec![b'x'; 2048]).await;
                let _ = stream.flush().await;
                open.push(stream);
            }
        });

        let client = OsvClient::with_base_url(format!("http://{}", addr)).without_retry_delay();
        let started = Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            client.check_packages(&[Package {
                name: "pkg".into(),
                version: "1.0.0".into(),
                ecosystem: Ecosystem::PyPI,
            }]),
        )
        .await;
        let elapsed = started.elapsed();

        server.abort();

        let result = outcome
            .expect(
                "OSV call must return promptly when the body stalls; \
                 if it didn't, the body is being read unbounded",
            )
            .unwrap();

        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        let err = &result.errors[0];
        assert!(err.contains("503"), "should include status: {err}");
        // 5 s leaves a >100x margin over the expected ~1 RTT return
        // time, while staying well under the 30 s client timeout that
        // the buggy implementation would hit.
        assert!(
            elapsed < Duration::from_secs(5),
            "bounded read should return promptly; took {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn batch_failure_error_includes_package_names_on_network_error() {
        // Point at a closed port so reqwest fails to connect. Package names
        // should still be embedded in the resulting error message.
        let client =
            OsvClient::with_base_url("http://127.0.0.1:1/".to_string()).without_retry_delay();
        let pkgs = vec![
            Package {
                name: "lonely-pkg".into(),
                version: "1.0.0".into(),
                ecosystem: Ecosystem::PyPI,
            },
            Package {
                name: "another-pkg".into(),
                version: "2.0.0".into(),
                ecosystem: Ecosystem::PyPI,
            },
        ];

        let result = client.check_packages(&pkgs).await.unwrap();

        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        let err = &result.errors[0];
        assert!(
            err.contains("lonely-pkg") && err.contains("another-pkg"),
            "network-level errors should still name the failing packages: {err}"
        );
        assert!(
            err.to_lowercase().contains("connect"),
            "the error should say what went wrong, not only that sending failed: {err}"
        );
    }

    // ─── transient failures ──────────────────────────────────────────────────

    fn one_package() -> [Package; 1] {
        [Package {
            name: "requests".into(),
            version: "2.0.0".into(),
            ecosystem: Ecosystem::PyPI,
        }]
    }

    /// An advisory for [`one_package`] fixed in 2.31.0.
    fn advisory() -> serde_json::Value {
        serde_json::json!({
            "id": "GHSA-transient",
            "affected": [{
                "package": {"name": "requests", "ecosystem": "PyPI"},
                "ranges": [{
                    "type": "ECOSYSTEM",
                    "events": [{"introduced": "0"}, {"fixed": "2.31.0"}]
                }]
            }]
        })
    }

    /// Answers `status` `failures` times, then `body`.
    async fn fail_then_answer(
        server: &wiremock::MockServer,
        on: wiremock::MockBuilder,
        status: u16,
        failures: u64,
        body: serde_json::Value,
    ) {
        use std::sync::atomic::{AtomicU64, Ordering};
        use wiremock::ResponseTemplate;
        let seen = AtomicU64::new(0);
        on.respond_with(move |_: &wiremock::Request| {
            if seen.fetch_add(1, Ordering::SeqCst) < failures {
                ResponseTemplate::new(status)
            } else {
                ResponseTemplate::new(200).set_body_json(body.clone())
            }
        })
        .expect(failures + 1)
        .mount(server)
        .await;
    }

    #[tokio::test]
    async fn a_batch_query_survives_transient_server_errors() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        for status in [429, 500, 503, 504] {
            let server = MockServer::start().await;
            fail_then_answer(
                &server,
                Mock::given(method("POST")).and(path("/querybatch")),
                status,
                4,
                serde_json::json!({"results": [{"vulns": []}]}),
            )
            .await;
            let client = OsvClient::with_base_url(server.uri()).without_retry_delay();
            let audit = client.check_packages(&one_package()).await.unwrap();
            assert!(audit.errors.is_empty(), "{status}: {:?}", audit.errors);
            assert_eq!(audit.safe_count, 1, "{status}");
        }
    }

    #[tokio::test]
    async fn a_batch_query_survives_a_dropped_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            // Closed before any answer, as a failing proxy does.
            drop(listener.accept().await.unwrap());
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await.unwrap();
            let body = r#"{"results":[{"vulns":[]}]}"#;
            let answer = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        });
        let client = OsvClient::with_base_url(format!("http://{addr}")).without_retry_delay();
        let audit = client.check_packages(&one_package()).await.unwrap();
        server.abort();
        assert!(audit.errors.is_empty(), "{:?}", audit.errors);
        assert_eq!(audit.safe_count, 1);
    }

    #[tokio::test]
    async fn a_batch_query_gives_up_after_its_last_attempt() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // A refused query cannot succeed on a repeat, an outage can.
        for (status, requests) in [(400, 1), (503, u64::from(BATCH_RETRY.attempts))] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/querybatch"))
                .respond_with(ResponseTemplate::new(status))
                .expect(requests)
                .mount(&server)
                .await;
            let client = OsvClient::with_base_url(server.uri()).without_retry_delay();
            let audit = client.check_packages(&one_package()).await.unwrap();
            assert_eq!(audit.errors.len(), 1, "{:?}", audit.errors);
            assert!(
                audit.errors[0].contains(&status.to_string()),
                "{:?}",
                audit.errors
            );
            assert_eq!(audit.safe_count, 0);
        }
    }

    #[tokio::test]
    async fn a_transient_detail_failure_keeps_the_fixed_version() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{"vulns": [{"id": "GHSA-transient"}]}]
            })))
            .mount(&server)
            .await;
        fail_then_answer(
            &server,
            Mock::given(method("GET")).and(path("/vulns/GHSA-transient")),
            503,
            1,
            advisory(),
        )
        .await;
        let client = OsvClient::with_base_url(server.uri());
        let audit = client.check_packages(&one_package()).await.unwrap();
        assert_eq!(
            audit.vulnerable[0].vulnerabilities[0]
                .fixed_version
                .as_deref(),
            Some("2.31.0")
        );
    }

    #[tokio::test]
    async fn an_advisory_whose_details_stay_unreadable_is_an_error_and_not_cached() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/querybatch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{"vulns": [{"id": "GHSA-transient"}]}]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/vulns/GHSA-transient"))
            .respond_with(ResponseTemplate::new(503))
            .expect(u64::from(crate::registry::RetryPolicy::REGISTRY.attempts))
            .mount(&server)
            .await;

        let cache = cache::AuditCache::new_shared();
        let client = OsvClient::with_base_url(server.uri());
        let audit = client
            .check_packages_cached(&one_package(), Some(&cache), false)
            .await
            .unwrap();

        assert_eq!(audit.errors.len(), 1, "{:?}", audit.errors);
        let err = &audit.errors[0];
        assert!(
            err.contains("GHSA-transient") && err.contains("requests") && err.contains("503"),
            "the error must name the advisory, the package and the cause: {err}"
        );
        assert_eq!(
            audit.vulnerable.len(),
            1,
            "the advisory is still known to affect the package"
        );
        assert_eq!(audit.safe_count, 0);
        let key = cache::AuditKey::new("PyPI", "requests", "2.0.0");
        assert!(
            cache.lock().unwrap().get(&key).is_none(),
            "an advisory read without its details must not be cached"
        );
    }

    #[test]
    fn advisory_source_is_id_prefix() {
        assert_eq!(advisory_source("GHSA-82w8-qh3p-5jfq"), "GHSA");
        assert_eq!(advisory_source("GO-2026-5029"), "GO");
        assert_eq!(advisory_source("PYSEC-2026-249"), "PYSEC");
        assert_eq!(advisory_source("RUSTSEC-2026-0001"), "RUSTSEC");
        assert_eq!(advisory_source("CVE-2026-25681"), "CVE");
        assert_eq!(advisory_source(""), "");
    }

    #[test]
    fn vulnerability_deserializes_without_new_fields() {
        // Old cache entries lack aliases/source; deserialization must not fail.
        let json = r#"{"id":"GO-2026-5029","summary":null,"severity":null,"url":null,"fixed_version":null}"#;
        let v: Vulnerability = serde_json::from_str(json).unwrap();
        assert!(v.aliases.is_empty());
        assert!(v.source.is_empty());
    }

    fn range(events: Vec<OsvEvent>) -> OsvRange {
        OsvRange {
            range_type: Some("ECOSYSTEM".to_string()),
            events: Some(events),
        }
    }

    fn introduced(v: &str) -> OsvEvent {
        OsvEvent {
            introduced: Some(v.to_string()),
            fixed: None,
            last_affected: None,
            limit: None,
        }
    }

    fn fixed(v: &str) -> OsvEvent {
        OsvEvent {
            introduced: None,
            fixed: Some(v.to_string()),
            last_affected: None,
            limit: None,
        }
    }

    fn last_affected(v: &str) -> OsvEvent {
        OsvEvent {
            introduced: None,
            fixed: None,
            last_affected: Some(v.to_string()),
            limit: None,
        }
    }

    fn limit(v: &str) -> OsvEvent {
        OsvEvent {
            introduced: None,
            fixed: None,
            last_affected: None,
            limit: Some(v.to_string()),
        }
    }

    fn affected_for(name: &str, ecosystem: &str, ranges: Vec<OsvRange>) -> OsvAffected {
        OsvAffected {
            package: Some(OsvAffectedPackage {
                name: Some(name.to_string()),
                ecosystem: Some(ecosystem.to_string()),
            }),
            ranges: Some(ranges),
            versions: None,
        }
    }

    fn pypi_pkg(name: &str, version: &str) -> Package {
        Package {
            name: name.to_string(),
            version: version.to_string(),
            ecosystem: Ecosystem::PyPI,
        }
    }

    #[test]
    fn fixed_version_ignores_other_packages_in_multi_package_advisory() {
        let affected = vec![
            affected_for(
                "otherpkg",
                "PyPI",
                vec![range(vec![introduced("0"), fixed("9.9.9")])],
            ),
            affected_for(
                "mypkg",
                "PyPI",
                vec![range(vec![introduced("0"), fixed("1.2.5")])],
            ),
        ];
        let got = fixed_version_for(&affected, &pypi_pkg("mypkg", "1.0.0"));
        assert_eq!(got.as_deref(), Some("1.2.5"));
    }

    #[test]
    fn fixed_version_comes_from_branch_containing_queried_version() {
        // Two branches in one range: 1.x fixed at 1.2.5, 2.x fixed at 2.1.3.
        let affected = vec![affected_for(
            "mypkg",
            "PyPI",
            vec![range(vec![
                introduced("1.0.0"),
                fixed("1.2.5"),
                introduced("2.0.0"),
                fixed("2.1.3"),
            ])],
        )];
        let v2 = fixed_version_for(&affected, &pypi_pkg("mypkg", "2.0.5"));
        assert_eq!(v2.as_deref(), Some("2.1.3"));
        let v1 = fixed_version_for(&affected, &pypi_pkg("mypkg", "1.1.0"));
        assert_eq!(v1.as_deref(), Some("1.2.5"));
    }

    #[test]
    fn fixed_version_none_when_containing_branch_has_no_fix() {
        // 1.x has a fix; the 2.x branch is introduced with no fixed event.
        let affected = vec![affected_for(
            "mypkg",
            "PyPI",
            vec![range(vec![
                introduced("1.0.0"),
                fixed("1.2.5"),
                introduced("2.0.0"),
            ])],
        )];
        let got = fixed_version_for(&affected, &pypi_pkg("mypkg", "2.0.5"));
        assert_eq!(got, None);
    }

    #[test]
    fn fixed_version_none_when_window_closed_by_last_affected() {
        // The 1.x branch closes via last_affected with no fixed event; the
        // queried version falls inside that window and must not get a fix
        // from a different branch.
        let affected = vec![affected_for(
            "mypkg",
            "PyPI",
            vec![range(vec![introduced("1.0.0"), last_affected("1.9.9")])],
        )];
        let got = fixed_version_for(&affected, &pypi_pkg("mypkg", "1.5.0"));
        assert_eq!(got, None);
    }

    #[test]
    fn fixed_version_branch_after_last_affected_still_selected() {
        // The 1.x branch closes unfixed via last_affected; a later 2.x
        // branch with its own fixed event must still match.
        let affected = vec![affected_for(
            "mypkg",
            "PyPI",
            vec![range(vec![
                introduced("1.0.0"),
                last_affected("1.9.9"),
                introduced("2.0.0"),
                fixed("2.1.3"),
            ])],
        )];
        let got = fixed_version_for(&affected, &pypi_pkg("mypkg", "2.0.5"));
        assert_eq!(got.as_deref(), Some("2.1.3"));
    }

    #[test]
    fn fixed_version_reset_after_last_affected_blocks_stale_window() {
        // The 1.x branch closes unfixed via last_affected; the fixed event
        // that follows belongs to a new window with no introduced event, so
        // it must not be attributed to the queried version stuck in the
        // already-closed 1.x branch.
        let affected = vec![affected_for(
            "mypkg",
            "PyPI",
            vec![range(vec![
                introduced("1.0.0"),
                last_affected("1.9.9"),
                fixed("9.9.9"),
            ])],
        )];
        let got = fixed_version_for(&affected, &pypi_pkg("mypkg", "1.5.0"));
        assert_eq!(got, None);
    }

    fn window(introduced: &str, fixed: Option<&str>, last: Option<&str>) -> AffectedRange {
        AffectedRange {
            introduced: introduced.to_string(),
            fixed: fixed.map(str::to_string),
            last_affected: last.map(str::to_string),
            limit: None,
        }
    }

    #[test]
    fn affected_ranges_keep_every_branch_not_only_the_queried_one() {
        let affected = vec![affected_for(
            "mypkg",
            "PyPI",
            vec![range(vec![
                introduced("1.0.0"),
                fixed("1.2.5"),
                introduced("2.0.0"),
                fixed("2.1.3"),
            ])],
        )];
        assert_eq!(
            affected_ranges_for(&affected, &pypi_pkg("mypkg", "1.1.0")),
            vec![
                window("1.0.0", Some("1.2.5"), None),
                window("2.0.0", Some("2.1.3"), None),
            ]
        );
    }

    #[test]
    fn affected_ranges_close_on_last_affected_and_leave_unbounded_windows_open() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let affected = vec![affected_for(
            "mypkg",
            "PyPI",
            vec![
                range(vec![
                    introduced("1.0.0"),
                    last_affected("1.9.9"),
                    introduced("3.0.0"),
                ]),
                range(vec![introduced("2.0.0"), fixed(sha)]),
            ],
        )];
        assert_eq!(
            affected_ranges_for(&affected, &pypi_pkg("mypkg", "1.0.0")),
            vec![
                window("1.0.0", None, Some("1.9.9")),
                window("3.0.0", None, None),
                window("2.0.0", None, None),
            ],
            "a window with no version to end it stays open-ended"
        );
    }

    #[test]
    fn a_range_limit_ends_every_window_it_bounds() {
        let affected = vec![affected_for(
            "mypkg",
            "PyPI",
            vec![
                range(vec![
                    introduced("0"),
                    fixed("1.0.1"),
                    introduced("2.0.0"),
                    limit("3.0.0"),
                ]),
                range(vec![introduced("5.0.0"), limit("*")]),
            ],
        )];
        let windows = affected_ranges_for(&affected, &pypi_pkg("mypkg", "1.0.0"));
        let affected_at = |version: &str| {
            windows.iter().any(|w| {
                w.contains(version, |a, b| {
                    crate::align::compare_versions(a, b, crate::Lang::Python)
                })
            })
        };
        assert!(affected_at("2.9.9"), "{windows:?}");
        assert!(!affected_at("3.0.0"), "a limit is exclusive: {windows:?}");
        assert!(!affected_at("4.0.0"), "{windows:?}");
        assert!(
            affected_at("9.0.0"),
            "a limit of * bounds nothing: {windows:?}"
        );
    }

    #[test]
    fn affected_ranges_add_listed_versions_and_skip_other_packages_and_git_ranges() {
        let affected = vec![
            affected_for(
                "otherpkg",
                "PyPI",
                vec![range(vec![introduced("0"), fixed("9.9.9")])],
            ),
            OsvAffected {
                package: Some(OsvAffectedPackage {
                    name: Some("mypkg".to_string()),
                    ecosystem: Some("PyPI".to_string()),
                }),
                ranges: Some(vec![OsvRange {
                    range_type: Some("GIT".to_string()),
                    events: Some(vec![introduced("0")]),
                }]),
                versions: Some(vec!["1.4.0".to_string()]),
            },
        ];
        assert_eq!(
            affected_ranges_for(&affected, &pypi_pkg("mypkg", "1.4.0")),
            vec![window("1.4.0", None, Some("1.4.0"))]
        );
    }

    #[test]
    fn a_window_holds_from_introduced_up_to_its_end() {
        let cmp = crate::version::compare::compare_versions;
        let fixed = window("1.0.0", Some("1.2.5"), None);
        assert!(!fixed.contains("0.9.0", cmp));
        assert!(fixed.contains("1.0.0", cmp));
        assert!(fixed.contains("1.2.4", cmp));
        assert!(
            !fixed.contains("1.2.5", cmp),
            "fixed is the first clear release"
        );

        let last = window("0", None, Some("1.9.9"));
        assert!(last.contains("0.0.1", cmp), "introduced 0 is every version");
        assert!(
            last.contains("1.9.9", cmp),
            "last_affected is still affected"
        );
        assert!(!last.contains("2.0.0", cmp));

        let open = window("3.0.0", None, None);
        assert!(!open.contains("2.9.9", cmp));
        assert!(open.contains("99.0.0", cmp));
    }

    #[test]
    fn fixed_version_matches_pypi_names_pep503_normalized() {
        let affected = vec![affected_for(
            "typing-extensions",
            "PyPI",
            vec![range(vec![introduced("0"), fixed("4.7.1")])],
        )];
        let got = fixed_version_for(&affected, &pypi_pkg("typing_extensions", "4.0.0"));
        assert_eq!(got.as_deref(), Some("4.7.1"));
    }

    #[test]
    fn fixed_version_entry_without_package_field_matches() {
        let affected = vec![OsvAffected {
            package: None,
            ranges: Some(vec![range(vec![introduced("0"), fixed("3.1.0")])]),
            versions: None,
        }];
        let got = fixed_version_for(&affected, &pypi_pkg("mypkg", "3.0.0"));
        assert_eq!(got.as_deref(), Some("3.1.0"));
    }

    #[test]
    fn fixed_version_rejects_git_sha_and_git_ranges() {
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let git_range = OsvRange {
            range_type: Some("GIT".to_string()),
            events: Some(vec![introduced("0"), fixed(sha)]),
        };
        let affected = vec![affected_for("mypkg", "PyPI", vec![git_range])];
        assert_eq!(
            fixed_version_for(&affected, &pypi_pkg("mypkg", "1.0.0")),
            None
        );
    }

    #[test]
    fn fixed_version_go_v_prefix_versions_compare() {
        let affected = vec![affected_for(
            "golang.org/x/net",
            "Go",
            vec![range(vec![introduced("0"), fixed("0.39.0")])],
        )];
        let pkg = Package {
            name: "golang.org/x/net".to_string(),
            version: "v0.30.0".to_string(),
            ecosystem: Ecosystem::Go,
        };
        assert_eq!(
            fixed_version_for(&affected, &pkg).as_deref(),
            Some("0.39.0")
        );
    }
}
