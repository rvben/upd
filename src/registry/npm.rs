use super::utils::home_dir;
use super::{Registry, VersionMeta, get_with_retry, http_error_message};
use crate::npm_range;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use reqwest::Client;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::io::BufRead;
use std::path::PathBuf;
use std::time::Duration;

/// Credentials for authenticating with an npm registry
#[derive(Clone)]
pub struct NpmCredentials {
    /// Bearer token for authentication
    pub token: String,
}

impl std::fmt::Debug for NpmCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NpmCredentials")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

pub struct NpmRegistry {
    client: Client,
    registry_url: String,
}

/// Abbreviated npm response (smaller, faster)
/// Uses Accept: application/vnd.npm.install-v1+json
#[derive(Debug, Deserialize)]
struct NpmAbbreviatedResponse {
    #[serde(rename = "dist-tags")]
    dist_tags: HashMap<String, Option<String>>,
    /// Version keys only (we parse them dynamically to avoid large struct)
    versions: Value,
}

/// Per-version metadata from the full npm package document.
#[derive(Debug, Clone, Deserialize)]
struct NpmVersionMetaDe {
    #[serde(default)]
    deprecated: Option<Deprecation>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Deprecation {
    Flag(bool),
    Message(String),
}

impl Deprecation {
    fn is_deprecated(&self) -> bool {
        match self {
            Self::Flag(flag) => *flag,
            Self::Message(message) => !message.is_empty(),
        }
    }
}

/// Full npm package metadata, used for `list_versions`.
/// The full document (no `Accept: application/vnd.npm.install-v1+json`) includes
/// the `time` map that carries per-version publish timestamps.
#[derive(Debug, Clone, Deserialize)]
struct NpmPackageMetadata {
    #[serde(default)]
    versions: std::collections::HashMap<String, NpmVersionMetaDe>,
    #[serde(default)]
    time: std::collections::HashMap<String, String>,
}

/// Scoped registry configuration from .npmrc
#[derive(Debug, Clone, Default)]
pub struct NpmrcConfig {
    /// Scope-to-registry mappings (e.g., @mycompany -> https://npm.mycompany.com)
    pub scoped_registries: std::collections::HashMap<String, String>,
    /// Default registry URL (if specified)
    pub default_registry: Option<String>,
}

/// Read scoped registry configuration from .npmrc files
/// Format: @scope:registry=https://registry.example.com
pub fn read_npmrc_config() -> NpmrcConfig {
    let mut config = NpmrcConfig::default();

    let mut search_paths = Vec::new();

    // Check current directory first
    if let Ok(cwd) = std::env::current_dir() {
        search_paths.push(cwd.join(".npmrc"));
    }

    // Check user's home directory
    if let Some(home) = home_dir() {
        search_paths.push(home.join(".npmrc"));
    }

    // Check NPM_CONFIG_USERCONFIG environment variable
    if let Ok(config_path) = std::env::var("NPM_CONFIG_USERCONFIG") {
        search_paths.push(PathBuf::from(config_path));
    }

    for path in search_paths {
        if let Some(parsed) = read_npmrc_config_from_path(&path) {
            // Merge: first value wins for scoped registries
            for (scope, url) in parsed.scoped_registries {
                config.scoped_registries.entry(scope).or_insert(url);
            }
            // First default registry wins
            if config.default_registry.is_none() {
                config.default_registry = parsed.default_registry;
            }
        }
    }

    config
}

/// Read scoped registry configuration from a specific .npmrc file
fn read_npmrc_config_from_path(path: &PathBuf) -> Option<NpmrcConfig> {
    let file = std::fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);

    let mut config = NpmrcConfig::default();

    for line in reader.lines().map_while(Result::ok) {
        let line = line.trim();

        // Skip comments and empty lines
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }

        // Parse @scope:registry=url format
        if line.starts_with('@') && line.contains(":registry=") {
            if let Some((scope_part, url)) = line.split_once(":registry=") {
                let scope = scope_part.trim().to_string();
                let url = url.trim().to_string();
                if !scope.is_empty() && !url.is_empty() {
                    config.scoped_registries.insert(scope, url);
                }
            }
        }
        // Parse registry=url format (default registry)
        else if let Some(url) = line.strip_prefix("registry=") {
            let url = url.trim().to_string();
            if !url.is_empty() && config.default_registry.is_none() {
                config.default_registry = Some(url);
            }
        }
    }

    if !config.scoped_registries.is_empty() || config.default_registry.is_some() {
        Some(config)
    } else {
        None
    }
}

/// Read token from .npmrc files
/// .npmrc format supports registry-scoped tokens:
/// //registry.npmjs.org/:_authToken=token-value
/// //custom.registry.com/:_authToken=token-value
fn read_npmrc_token(registry_url: &str) -> Option<NpmCredentials> {
    // Extract host from registry URL
    let url = url::Url::parse(registry_url).ok()?;
    let host = url.host_str()?;
    let path = url.path();
    let registry_pattern = format!("//{}{}", host, path.trim_end_matches('/'));

    // Search paths for .npmrc
    let mut search_paths = Vec::new();

    // Check current directory first
    if let Ok(cwd) = std::env::current_dir() {
        search_paths.push(cwd.join(".npmrc"));
    }

    // Check user's home directory
    if let Some(home) = home_dir() {
        search_paths.push(home.join(".npmrc"));
    }

    // Check NPM_CONFIG_USERCONFIG environment variable
    if let Ok(config_path) = std::env::var("NPM_CONFIG_USERCONFIG") {
        search_paths.push(PathBuf::from(config_path));
    }

    for path in search_paths {
        if let Some(token) = read_token_from_npmrc(&path, &registry_pattern) {
            return Some(NpmCredentials { token });
        }
    }

    None
}

/// Parse a single .npmrc file looking for the token
fn read_token_from_npmrc(path: &PathBuf, registry_pattern: &str) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);

    for line in reader.lines().map_while(Result::ok) {
        let line = line.trim();

        // Skip comments and empty lines
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }

        // Look for _authToken entries
        // Format: //registry.npmjs.org/:_authToken=token-value
        if let Some(rest) = line.strip_prefix(registry_pattern)
            && let Some(token_part) = rest.strip_prefix("/:_authToken=")
        {
            let token = token_part.trim();
            if !token.is_empty() {
                // Handle environment variable references like ${NPM_TOKEN}
                if token.starts_with("${") && token.ends_with('}') {
                    let var_name = &token[2..token.len() - 1];
                    if let Ok(resolved) = std::env::var(var_name) {
                        return Some(resolved);
                    }
                } else {
                    return Some(token.to_string());
                }
            }
        }

        // Also check for a global _authToken (no registry prefix)
        if let Some(token) = line.strip_prefix("_authToken=") {
            let token = token.trim();
            if !token.is_empty() {
                // Handle environment variable references
                if token.starts_with("${") && token.ends_with('}') {
                    let var_name = &token[2..token.len() - 1];
                    if let Ok(resolved) = std::env::var(var_name) {
                        return Some(resolved);
                    }
                } else {
                    return Some(token.to_string());
                }
            }
        }
    }

    None
}

impl NpmRegistry {
    pub fn new() -> Self {
        Self::with_registry_url("https://registry.npmjs.org".to_string())
    }

    pub fn with_registry_url(registry_url: String) -> Self {
        Self::with_registry_url_and_credentials(registry_url, None)
    }

    pub fn with_registry_url_and_credentials(
        registry_url: String,
        credentials: Option<NpmCredentials>,
    ) -> Self {
        let mut headers = HeaderMap::new();

        // Add Bearer token if credentials are provided
        if let Some(ref creds) = credentials
            && let Ok(header_value) = HeaderValue::from_str(&format!("Bearer {}", creds.token))
        {
            headers.insert(AUTHORIZATION, header_value);
        }

        let client = crate::http::apply(
            Client::builder()
                .gzip(true)
                .user_agent(concat!("upd/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(30))
                .connect_timeout(Duration::from_secs(10))
                .default_headers(headers),
        )
        .build()
        .expect("Failed to create HTTP client. This usually indicates a TLS/SSL configuration issue on your system.");

        // Package paths are joined as `{registry_url}/{package}`, so a
        // conventional trailing slash would put an empty segment before them.
        Self {
            client,
            registry_url: registry_url.trim_end_matches('/').to_string(),
        }
    }

    /// Detect custom registry URL from environment or .npmrc
    /// The registry unscoped packages are read from.
    pub fn registry_url(&self) -> &str {
        &self.registry_url
    }

    pub fn detect_registry_url() -> Option<String> {
        // Check environment variable first
        if let Ok(url) = std::env::var("NPM_REGISTRY")
            && !url.is_empty()
        {
            return Some(url);
        }

        // Check .npmrc for default registry
        let config = read_npmrc_config();
        config.default_registry
    }

    /// Get the registry URL for a specific package (handles scoped packages)
    /// For @scope/package, looks up the scoped registry from .npmrc
    /// Returns None if the package should use the default registry
    pub fn get_scoped_registry_url(package: &str) -> Option<String> {
        if !package.starts_with('@') {
            return None;
        }

        // Extract scope from @scope/package
        let scope = package.split('/').next()?;
        if scope.is_empty() {
            return None;
        }

        let config = read_npmrc_config();
        config.scoped_registries.get(scope).cloned()
    }

    /// Create a registry for a specific scoped package
    /// Returns a new NpmRegistry configured for the scope's registry, or None for default
    pub fn for_scoped_package(package: &str) -> Option<Self> {
        let scoped_url = Self::get_scoped_registry_url(package)?;
        let credentials = Self::detect_credentials(&scoped_url);
        Some(Self::with_registry_url_and_credentials(
            scoped_url,
            credentials,
        ))
    }

    /// Detect credentials from environment variables or .npmrc
    pub fn detect_credentials(registry_url: &str) -> Option<NpmCredentials> {
        // Try NPM_TOKEN environment variable first
        if let Ok(token) = std::env::var("NPM_TOKEN")
            && !token.is_empty()
        {
            return Some(NpmCredentials { token });
        }

        // Try NODE_AUTH_TOKEN environment variable (used by GitHub Actions)
        if let Ok(token) = std::env::var("NODE_AUTH_TOKEN")
            && !token.is_empty()
        {
            return Some(NpmCredentials { token });
        }

        // Try reading from .npmrc
        read_npmrc_token(registry_url)
    }

    /// Fetch abbreviated package metadata from npm
    /// Uses the install-v1 format which is smaller and faster
    async fn fetch_package(&self, package: &str) -> Result<NpmAbbreviatedResponse> {
        let url = format!("{}/{}", self.registry_url, package);

        // Use abbreviated metadata format (much smaller for large packages like react)
        let response = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.npm.install-v1+json")
            .send()
            .await
            .map_err(|e| crate::http::wrap_send_err(e, &url))?;

        if !response.status().is_success() {
            return Err(anyhow!(http_error_message(
                response.status(),
                "Package",
                package,
                Some("For private npm, add authToken to ~/.npmrc or set NPM_TOKEN.")
            )));
        }

        response
            .json()
            .await
            .map_err(|e| anyhow!("Failed to parse npm response for '{}': {}", package, e))
    }

    /// Get all stable (non-prerelease) versions sorted descending.
    /// Note: abbreviated metadata doesn't include deprecated info, but dist-tags.latest
    /// is authoritative for the recommended version.
    fn get_stable_versions(data: &NpmAbbreviatedResponse) -> Vec<(semver::Version, String)> {
        let versions_obj = match data.versions.as_object() {
            Some(obj) => obj,
            None => return Vec::new(),
        };

        let mut versions: Vec<_> = versions_obj
            .keys()
            .filter_map(|ver_str| {
                semver::Version::parse(ver_str).ok().and_then(|v| {
                    // Skip pre-release versions
                    if v.pre.is_empty() {
                        Some((v, ver_str.clone()))
                    } else {
                        None
                    }
                })
            })
            .collect();

        versions.sort_by(|a, b| b.0.cmp(&a.0));
        versions
    }

    /// Get all versions (including pre-releases) sorted descending.
    fn get_all_versions(data: &NpmAbbreviatedResponse) -> Vec<(semver::Version, String)> {
        let versions_obj = match data.versions.as_object() {
            Some(obj) => obj,
            None => return Vec::new(),
        };

        let mut versions: Vec<_> = versions_obj
            .keys()
            .filter_map(|ver_str| {
                semver::Version::parse(ver_str)
                    .ok()
                    .map(|v| (v, ver_str.clone()))
            })
            .collect();

        versions.sort_by(|a, b| b.0.cmp(&a.0));
        versions
    }

    async fn fetch_package_with_scope_resolution(
        &self,
        package: &str,
    ) -> Result<NpmAbbreviatedResponse> {
        if let Some(scoped_registry) = Self::for_scoped_package(package) {
            return scoped_registry.fetch_package(package).await;
        }

        self.fetch_package(package).await
    }

    /// Fetch full package metadata (not the abbreviated install-v1 format).
    /// Resolves scoped packages to their configured private registry so the
    /// correct endpoint and auth headers are used for `@scope/pkg` packages.
    /// Uses retry-with-backoff consistent with other registry fetch paths.
    async fn fetch_full_metadata(
        &self,
        package: &str,
    ) -> Result<(reqwest::StatusCode, Option<NpmPackageMetadata>)> {
        // For scoped packages, read from the scoped-registry instance so that
        // its configured registry URL and auth headers are used. That instance
        // reads the package directly: resolving the scope a second time would
        // hand the same package back here and never terminate.
        if let Some(scoped_registry) = Self::for_scoped_package(package) {
            return scoped_registry.fetch_full_metadata_direct(package).await;
        }

        self.fetch_full_metadata_direct(package).await
    }

    /// Fetch full package metadata from this registry, whatever registry the
    /// package's scope is configured to use.
    async fn fetch_full_metadata_direct(
        &self,
        package: &str,
    ) -> Result<(reqwest::StatusCode, Option<NpmPackageMetadata>)> {
        let url = format!("{}/{}", self.registry_url, package);
        // The `time` publish-date map is only present on the full metadata document.
        let response = get_with_retry(&self.client, &url).await?;
        let status = response.status();
        if !status.is_success() {
            return Ok((status, None));
        }
        let meta: NpmPackageMetadata = response
            .json()
            .await
            .map_err(|e| anyhow!("Failed to parse npm response for '{}': {}", package, e))?;
        Ok((status, Some(meta)))
    }

    /// Return true when `version` contains a pre-release identifier.
    /// npm follows semver: a hyphen after the version triplet signals pre-release.
    fn is_prerelease(version: &str) -> bool {
        semver::Version::parse(version)
            .map(|v| !v.pre.is_empty())
            .unwrap_or_else(|_| version.contains('-'))
    }
}

impl Default for NpmRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Registry for NpmRegistry {
    async fn python_releases(
        &self,
        _package: &str,
    ) -> anyhow::Result<Vec<crate::registry::PythonRelease>> {
        anyhow::bail!("registry does not expose Python compatibility metadata")
    }

    async fn get_latest_version(&self, package: &str) -> Result<String> {
        let data = self.fetch_package_with_scope_resolution(package).await?;

        // Use the 'latest' dist-tag (this is the authoritative answer from npm)
        if let Some(Some(latest)) = data.dist_tags.get("latest")
            && let Ok(v) = semver::Version::parse(latest)
            && v.pre.is_empty()
        {
            return Ok(latest.clone());
        }

        // Fall back to finding the latest stable version from the versions list
        let versions = Self::get_stable_versions(&data);
        versions.first().map(|(_, s)| s.clone()).ok_or_else(|| {
            anyhow!(
                "Package '{}' exists but has no stable versions. Only pre-releases are available.",
                package
            )
        })
    }

    async fn get_latest_version_including_prereleases(&self, package: &str) -> Result<String> {
        let data = self.fetch_package_with_scope_resolution(package).await?;
        let versions = Self::get_all_versions(&data);
        versions
            .first()
            .map(|(_, s)| s.clone())
            .ok_or_else(|| anyhow!("Package '{}' exists but has no versions.", package))
    }

    async fn get_latest_version_matching(
        &self,
        package: &str,
        constraints: &str,
    ) -> Result<String> {
        let data = self.fetch_package_with_scope_resolution(package).await?;
        // The range is the gate here, so it does the filtering: a comparator
        // admits a prerelease only when it names the same major.minor.patch and
        // carries a prerelease of its own, which is node-semver's rule and the
        // semver crate's alike. Dropping prereleases before the range is read
        // instead leaves a range written over them (`1.0.0-beta.1 -
        // 1.0.0-beta.5`) with nothing to choose from, and upd answers a range
        // whose author asked for exactly those releases with "no version
        // matches".
        let versions = Self::get_all_versions(&data);

        // npm's range grammar is not the semver crate's: a space means AND
        // where the crate wants a comma, and `1.2.x`, `1.2.3 - 2.0.0` and
        // `^1 || ^2` have no spelling in it at all. Handing the raw spec to
        // VersionReq::parse rejects most real ranges, so translate first.
        let reqs = npm_range::parse_npm_range(constraints).ok_or_else(|| {
            anyhow!(
                "Failed to parse version constraints '{}' for '{}'",
                constraints,
                package
            )
        })?;

        // Versions are sorted descending, so the first match is the newest one
        // the range admits.
        for (version, version_str) in versions {
            if reqs.iter().any(|req| req.matches(&version)) {
                return Ok(version_str);
            }
        }

        Err(anyhow!(
            "No version of '{}' matches constraints '{}'",
            package,
            constraints
        ))
    }

    async fn get_dist_tag_version(&self, package: &str, tag: &str) -> Result<String> {
        let data = self.fetch_package_with_scope_resolution(package).await?;
        let version = data.dist_tags.get(tag).cloned().flatten().ok_or_else(|| {
            anyhow!(
                "the registry has no dist-tag '{tag}' for this package \
                 (`npm dist-tag ls {package}` lists the ones it has)"
            )
        })?;
        semver::Version::parse(&version)
            .map_err(|e| anyhow!("dist-tag '{tag}' names '{version}', not a version: {e}"))?;
        Ok(version)
    }

    // Publication timestamps come from the registry's own upload metadata.
    async fn list_versions_for_cooldown(
        &self,
        package: &str,
        _strict: bool,
    ) -> Result<Vec<VersionMeta>> {
        self.list_versions(package).await
    }

    async fn list_versions(&self, package: &str) -> Result<Vec<VersionMeta>> {
        let (status, meta) = self.fetch_full_metadata(package).await?;

        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            return Err(anyhow!(http_error_message(
                status,
                "Package",
                package,
                Some("For private npm, add authToken to ~/.npmrc or set NPM_TOKEN.")
            )));
        }

        let Some(meta) = meta else {
            return Ok(Vec::new());
        };

        let mut out = Vec::new();
        for (ver, v_meta) in meta.versions.iter() {
            let yanked = v_meta
                .deprecated
                .as_ref()
                .is_some_and(Deprecation::is_deprecated);
            let published_at = meta
                .time
                .get(ver)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&chrono::Utc));
            let prerelease = Self::is_prerelease(ver);
            out.push(VersionMeta {
                version: ver.clone(),
                published_at,
                yanked,
                prerelease,
            });
        }
        Ok(out)
    }

    /// npm packages are not pinned to Git refs.
    async fn list_ref_names(&self, _package: &str) -> Result<Vec<String>> {
        super::no_ref_names()
    }

    /// npm packages are not pinned to Git refs.
    async fn resolve_ref_to_commit(&self, package: &str, reference: &str) -> Result<String> {
        Err(super::ref_resolution_unsupported(
            self.name(),
            package,
            reference,
        ))
    }

    async fn tags_at_commit(&self, _package: &str, _commit: &str) -> Result<super::TagsAtCommit> {
        super::tags_at_commit_unsupported()
    }

    fn name(&self) -> &'static str {
        "npm"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_get_stable_versions() {
        // Create a mock response with versions
        let json = serde_json::json!({
            "dist-tags": {
                "latest": "2.0.0"
            },
            "versions": {
                "1.0.0": {},
                "1.1.0": {},
                "2.0.0": {},
                "2.1.0-beta.1": {},
                "2.1.0-alpha.1": {}
            }
        });

        let response: NpmAbbreviatedResponse = serde_json::from_value(json).unwrap();
        let versions = NpmRegistry::get_stable_versions(&response);

        // Should only include stable versions, sorted descending
        assert_eq!(versions.len(), 3);
        assert_eq!(versions[0].1, "2.0.0");
        assert_eq!(versions[1].1, "1.1.0");
        assert_eq!(versions[2].1, "1.0.0");
    }

    #[test]
    fn test_get_stable_versions_filters_prereleases() {
        let json = serde_json::json!({
            "dist-tags": {
                "latest": "1.0.0"
            },
            "versions": {
                "1.0.0": {},
                "2.0.0-rc.1": {},
                "2.0.0-beta.5": {},
                "2.0.0-alpha.1": {}
            }
        });

        let response: NpmAbbreviatedResponse = serde_json::from_value(json).unwrap();
        let versions = NpmRegistry::get_stable_versions(&response);

        // Only stable version should be included
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].1, "1.0.0");
    }

    #[test]
    fn test_registry_name() {
        let registry = NpmRegistry::new();
        assert_eq!(registry.name(), "npm");
    }

    /// A scoped package's full metadata is read from the registry its scope
    /// maps to. Resolving the scope hands the package to a fetch that reads
    /// it, never back to the entry point that resolves the scope.
    #[tokio::test]
    #[serial_test::serial]
    async fn scoped_full_metadata_comes_from_the_scoped_registry() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/@updscope/widget"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "versions": {"1.2.3": {}},
                    "time": {"1.2.3": "2026-01-01T00:00:00Z"},
                })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut npmrc = NamedTempFile::new().unwrap();
        writeln!(npmrc, "@updscope:registry={}", server.uri()).unwrap();

        // SAFETY: `#[serial]` keeps every other env-touching test out of this
        // window.
        unsafe {
            std::env::set_var("NPM_CONFIG_USERCONFIG", npmrc.path());
        }
        let versions = NpmRegistry::new().list_versions("@updscope/widget").await;
        // SAFETY: Same `#[serial]` exclusivity as the set above.
        unsafe {
            std::env::remove_var("NPM_CONFIG_USERCONFIG");
        }

        let versions = versions.expect("the scoped registry answers");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].version, "1.2.3");
        assert!(versions[0].published_at.is_some(), "{versions:?}");
    }

    #[test]
    fn test_with_registry_url() {
        let registry = NpmRegistry::with_registry_url("https://custom.registry.com".to_string());
        assert_eq!(registry.registry_url, "https://custom.registry.com");
    }

    #[test]
    fn test_detect_credentials_from_env() {
        // SAFETY: Test runs in isolation
        unsafe {
            std::env::set_var("NPM_TOKEN", "test-token-123");
        }

        let creds = NpmRegistry::detect_credentials("https://registry.npmjs.org");
        assert!(creds.is_some());
        assert_eq!(creds.unwrap().token, "test-token-123");

        // SAFETY: Test runs in isolation
        unsafe {
            std::env::remove_var("NPM_TOKEN");
        }
    }

    #[test]
    fn test_read_token_from_npmrc_global() {
        // Create a temp .npmrc file
        let mut npmrc_file = NamedTempFile::new().unwrap();
        writeln!(npmrc_file, "_authToken=npmrc-token-value").unwrap();

        // Test reading directly from file (doesn't use env vars)
        let path = npmrc_file.path().to_path_buf();
        let token = read_token_from_npmrc(&path, "//registry.npmjs.org");
        assert!(token.is_some());
        assert_eq!(token.unwrap(), "npmrc-token-value");
    }

    #[test]
    fn test_read_token_from_npmrc_scoped() {
        // Create a temp .npmrc file with scoped registry token
        let mut npmrc_file = NamedTempFile::new().unwrap();
        writeln!(
            npmrc_file,
            "//registry.npmjs.org/:_authToken=scoped-token-value"
        )
        .unwrap();

        // Test reading directly from file (doesn't use env vars)
        let path = npmrc_file.path().to_path_buf();
        let token = read_token_from_npmrc(&path, "//registry.npmjs.org");
        assert!(token.is_some());
        assert_eq!(token.unwrap(), "scoped-token-value");
    }

    #[test]
    fn test_registry_with_credentials() {
        let creds = NpmCredentials {
            token: "test-token".to_string(),
        };
        // Just verify that the registry can be created with credentials
        let _registry = NpmRegistry::with_registry_url_and_credentials(
            "https://registry.npmjs.org".to_string(),
            Some(creds),
        );
    }

    #[test]
    fn test_read_npmrc_config_scoped_registries() {
        let mut npmrc_file = NamedTempFile::new().unwrap();
        writeln!(npmrc_file, "@mycompany:registry=https://npm.mycompany.com").unwrap();
        writeln!(npmrc_file, "@other:registry=https://npm.other.com").unwrap();

        let path = npmrc_file.path().to_path_buf();
        let config = read_npmrc_config_from_path(&path).unwrap();

        assert_eq!(config.scoped_registries.len(), 2);
        assert_eq!(
            config.scoped_registries.get("@mycompany"),
            Some(&"https://npm.mycompany.com".to_string())
        );
        assert_eq!(
            config.scoped_registries.get("@other"),
            Some(&"https://npm.other.com".to_string())
        );
    }

    #[test]
    fn test_read_npmrc_config_default_registry() {
        let mut npmrc_file = NamedTempFile::new().unwrap();
        writeln!(npmrc_file, "registry=https://custom.registry.com").unwrap();

        let path = npmrc_file.path().to_path_buf();
        let config = read_npmrc_config_from_path(&path).unwrap();

        assert_eq!(
            config.default_registry,
            Some("https://custom.registry.com".to_string())
        );
    }

    #[test]
    fn test_read_npmrc_config_mixed() {
        let mut npmrc_file = NamedTempFile::new().unwrap();
        writeln!(npmrc_file, "registry=https://default.registry.com").unwrap();
        writeln!(npmrc_file, "@private:registry=https://private.registry.com").unwrap();
        writeln!(
            npmrc_file,
            "//private.registry.com/:_authToken=secret-token"
        )
        .unwrap();

        let path = npmrc_file.path().to_path_buf();
        let config = read_npmrc_config_from_path(&path).unwrap();

        assert_eq!(
            config.default_registry,
            Some("https://default.registry.com".to_string())
        );
        assert_eq!(config.scoped_registries.len(), 1);
        assert_eq!(
            config.scoped_registries.get("@private"),
            Some(&"https://private.registry.com".to_string())
        );
    }

    #[test]
    fn test_read_npmrc_config_with_comments() {
        let mut npmrc_file = NamedTempFile::new().unwrap();
        writeln!(npmrc_file, "# This is a comment").unwrap();
        writeln!(npmrc_file, "; Another comment").unwrap();
        writeln!(npmrc_file, "@mycompany:registry=https://npm.mycompany.com").unwrap();

        let path = npmrc_file.path().to_path_buf();
        let config = read_npmrc_config_from_path(&path).unwrap();

        assert_eq!(config.scoped_registries.len(), 1);
        assert_eq!(
            config.scoped_registries.get("@mycompany"),
            Some(&"https://npm.mycompany.com".to_string())
        );
    }

    #[test]
    fn test_read_npmrc_config_empty_file() {
        let npmrc_file = NamedTempFile::new().unwrap();
        let path = npmrc_file.path().to_path_buf();
        let config = read_npmrc_config_from_path(&path);

        assert!(config.is_none());
    }

    #[tokio::test]
    async fn test_npm_list_versions_returns_publish_dates() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/lodash"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
              "name": "lodash",
              "dist-tags": {"latest": "4.17.21"},
              "versions": {
                "4.17.20": {"version": "4.17.20", "deprecated": false},
                "4.17.21": {"version": "4.17.21", "deprecated": "use later version"},
                "5.0.0-rc.1": {"version": "5.0.0-rc.1", "deprecated": true}
              },
              "time": {
                "created": "2010-01-01T00:00:00.000Z",
                "modified": "2024-01-01T00:00:00.000Z",
                "4.17.20": "2020-04-29T13:00:00.000Z",
                "4.17.21": "2021-02-20T13:00:00.000Z",
                "5.0.0-rc.1": "2024-05-01T00:00:00.000Z"
              }
            }"#,
            ))
            .mount(&mock_server)
            .await;

        let registry = NpmRegistry::with_registry_url(mock_server.uri());
        let versions = registry.list_versions("lodash").await.unwrap();

        assert_eq!(versions.len(), 3);

        let v_20 = versions.iter().find(|v| v.version == "4.17.20").unwrap();
        assert!(!v_20.yanked, "non-deprecated version should not be yanked");
        assert!(
            v_20.published_at.is_some(),
            "4.17.20 timestamp should parse"
        );

        let v_21 = versions.iter().find(|v| v.version == "4.17.21").unwrap();
        assert!(v_21.yanked, "deprecated should mark as yanked for cooldown");
        assert!(
            v_21.published_at.is_some(),
            "4.17.21 timestamp should parse"
        );

        let rc = versions.iter().find(|v| v.version == "5.0.0-rc.1").unwrap();
        assert!(rc.prerelease, "pre-release version should be flagged");
        assert!(rc.yanked);
        assert!(
            rc.published_at.is_some(),
            "5.0.0-rc.1 timestamp should parse"
        );
    }

    /// `.npmrc` registry URLs conventionally end in `/`; the package path is
    /// joined onto the registry root either way, never after an empty segment.
    #[tokio::test]
    async fn a_registry_url_ending_in_a_slash_reads_the_package_at_its_root() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/scoped/lodash"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
              "name": "lodash",
              "dist-tags": {"latest": "4.17.21"},
              "versions": {"4.17.21": {"version": "4.17.21"}}
            }"#,
            ))
            .mount(&mock_server)
            .await;

        let registry = NpmRegistry::with_registry_url(format!("{}/scoped/", mock_server.uri()));
        assert_eq!(
            registry.registry_url(),
            format!("{}/scoped", mock_server.uri())
        );
        let versions = registry.list_versions("lodash").await.unwrap();
        assert_eq!(versions.len(), 1, "{versions:?}");
        assert_eq!(
            registry.get_latest_version("lodash").await.unwrap(),
            "4.17.21"
        );
    }

    /// The registry is where the translation has to happen, and it is the one
    /// layer a `MockRegistry` test cannot see: every updater test above it
    /// answers from a map. Handing these ranges straight to
    /// `VersionReq::parse` is what made upd report a dependency as current
    /// without ever having looked it up.
    #[tokio::test]
    async fn a_range_in_npm_syntax_selects_the_newest_version_inside_it() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ranged"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
              "name": "ranged",
              "dist-tags": {"latest": "5.0.0"},
              "versions": {
                "4.17.0": {"version": "4.17.0"},
                "4.18.0": {"version": "4.18.0"},
                "4.19.0": {"version": "4.19.0"},
                "5.0.0": {"version": "5.0.0"}
              }
            }"#,
            ))
            .mount(&mock_server)
            .await;

        let registry = NpmRegistry::with_registry_url(mock_server.uri());
        for (constraint, expected) in [
            (">=4.17.0 <5.0.0", "4.19.0"),
            ("<5.0.0 >=4.17.0", "4.19.0"),
            ("4.17.0 - 4.18.0", "4.18.0"),
            ("4.18.x", "4.18.0"),
            ("^4.17.0 || ^5.0.0", "5.0.0"),
        ] {
            let picked = registry
                .get_latest_version_matching("ranged", constraint)
                .await
                .unwrap_or_else(|e| panic!("{constraint} was not evaluated: {e}"));
            assert_eq!(picked, expected, "constraint {constraint}");
        }

        // And a spec outside the grammar has to fail loudly rather than answer.
        let err = registry
            .get_latest_version_matching("ranged", ">=1.0.0 <<2")
            .await
            .expect_err("an unreadable range is not an empty match");
        assert!(err.to_string().contains(">=1.0.0 <<2"), "{err}");
    }

    /// A range written over prereleases is asking for prereleases. node-semver
    /// admits one only where a comparator names its own major.minor.patch and
    /// carries a prerelease itself, so the range decides and a filter in front
    /// of it can only take choices away: a window that holds nothing else is
    /// answered with "no version matches" while the releases its author named
    /// sit in the registry.
    #[tokio::test]
    async fn a_range_written_over_prereleases_selects_from_them() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pre"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
              "name": "pre",
              "dist-tags": {"latest": "2.0.0"},
              "versions": {
                "1.0.0-beta.1": {"version": "1.0.0-beta.1"},
                "1.0.0-beta.5": {"version": "1.0.0-beta.5"},
                "1.0.0-beta.9": {"version": "1.0.0-beta.9"},
                "1.0.0": {"version": "1.0.0"},
                "2.0.0-rc.1": {"version": "2.0.0-rc.1"},
                "2.0.0": {"version": "2.0.0"}
              }
            }"#,
            ))
            .mount(&mock_server)
            .await;

        let registry = NpmRegistry::with_registry_url(mock_server.uri());
        for (constraint, expected) in [
            (">=1.0.0-beta.1 <1.0.0", "1.0.0-beta.9"),
            ("1.0.0-beta.1 - 1.0.0-beta.5", "1.0.0-beta.5"),
            // A range that names no prerelease still admits none, so the
            // 2.0.0-rc.1 the registry holds is not what `<3.0.0` reaches.
            (">=1.0.0 <2.0.0", "1.0.0"),
            (">=1.0.0 <3.0.0", "2.0.0"),
            // The opt-in is per release, not per range: naming the 1.0.0
            // prereleases says nothing about 2.0.0's.
            (">=1.0.0-beta.1 <3.0.0", "2.0.0"),
        ] {
            let picked = registry
                .get_latest_version_matching("pre", constraint)
                .await
                .unwrap_or_else(|e| panic!("{constraint} was not evaluated: {e}"));
            assert_eq!(picked, expected, "constraint {constraint}");
        }
    }

    #[test]
    fn test_get_scoped_registry_url_non_scoped() {
        // Non-scoped packages should return None
        assert!(NpmRegistry::get_scoped_registry_url("lodash").is_none());
        assert!(NpmRegistry::get_scoped_registry_url("react").is_none());
    }

    #[test]
    fn test_get_scoped_registry_url_scoped_no_config() {
        // Scoped package but no config should return None
        // (can't easily test this without mocking file system)
        // This test just verifies the function doesn't crash
        let result = NpmRegistry::get_scoped_registry_url("@unknown/package");
        // Result depends on local .npmrc files, but shouldn't crash
        let _ = result;
    }

    #[tokio::test]
    async fn a_dist_tag_is_read_verbatim_and_a_missing_one_is_an_error() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/widget"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "dist-tags": {"latest": "2.0.0", "next": "4.0.0-rc.1", "odd": "soon"},
                    "versions": {"2.0.0": {}, "4.0.0-rc.1": {}, "5.0.0-dev.1": {}},
                })),
            )
            .mount(&server)
            .await;
        let registry = NpmRegistry::with_registry_url(server.uri());

        assert_eq!(
            registry
                .get_dist_tag_version("widget", "next")
                .await
                .unwrap(),
            "4.0.0-rc.1"
        );
        let missing = registry.get_dist_tag_version("widget", "beta").await;
        let message = missing.unwrap_err().to_string();
        assert!(message.contains("no dist-tag 'beta'"), "{message}");
        assert!(
            registry
                .get_dist_tag_version("widget", "odd")
                .await
                .is_err()
        );
    }
}
