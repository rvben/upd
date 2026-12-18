#[cfg(test)]
use super::utils::read_netrc_credentials_from_path;
use super::utils::{base64_encode, read_netrc_credentials, read_pip_config};
use super::{Registry, VersionMeta, VersionQuery, get_with_retry_and_headers, http_error_message};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use pep440_rs::{Version, VersionSpecifiers};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, Response};
use serde::Deserialize;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

/// Credentials for authenticating with a PyPI registry
#[derive(Clone)]
pub struct PyPiCredentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for PyPiCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PyPiCredentials")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Authentication method for PyPI registries
#[derive(Clone)]
pub enum PyPiAuth {
    /// Basic authentication with username and password
    Basic(PyPiCredentials),
    /// Bearer token authentication (GitLab, Azure, JFrog, etc.)
    Bearer(String),
}

pub struct PyPiRegistry {
    client: Client,
    index_url: String,
}

#[derive(Debug, Deserialize)]
struct PyPiResponse {
    releases: HashMap<String, Vec<ReleaseFile>>,
}

/// PEP 691 JSON Simple API response format
#[derive(Debug, Clone, Deserialize)]
struct SimpleApiResponse {
    files: Vec<SimpleApiFile>,
}

/// Deserialize the `yanked` field from PyPI's Simple API (PEP 592 / PEP 700).
/// The field can be:
/// - absent / `null`  → not yanked (false)
/// - `false`          → not yanked
/// - `true`           → yanked (rare)
/// - a non-empty string (the yank reason) → yanked
fn deserialize_yanked_flag<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct YankedVisitor;

    impl<'de> serde::de::Visitor<'de> for YankedVisitor {
        type Value = bool;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a boolean or yank-reason string")
        }

        fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<bool, E> {
            Ok(v)
        }

        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<bool, E> {
            Ok(!v.is_empty())
        }

        fn visit_string<E: serde::de::Error>(self, v: String) -> Result<bool, E> {
            Ok(!v.is_empty())
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<bool, E> {
            Ok(false)
        }
    }

    deserializer.deserialize_any(YankedVisitor)
}

#[derive(Debug, Clone, Deserialize)]
struct SimpleApiFile {
    #[serde(default, rename = "upload-time")]
    uploaded_at: Option<String>,
    #[serde(default, rename = "requires-python")]
    requires_python: Option<String>,
    filename: String,
    #[serde(default, deserialize_with = "deserialize_yanked_flag")]
    yanked: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct ReleaseFile {
    #[serde(default)]
    requires_python: Option<String>,
    #[serde(default, deserialize_with = "deserialize_yanked_flag")]
    yanked: bool,
    #[serde(default)]
    upload_time_iso_8601: Option<String>,
}

enum PackageResponse {
    Simple(SimpleApiResponse),
    Legacy(PyPiResponse),
}

impl PyPiRegistry {
    pub fn new() -> Self {
        Self::with_index_url("https://pypi.org".to_string())
    }

    pub fn with_index_url(index_url: String) -> Self {
        Self::with_index_url_and_credentials(index_url, None)
    }

    /// Convert a Simple API URL to JSON API URL format
    /// Strips "/simple" suffix since JSON API uses base path + /{package}/json
    /// e.g., "https://example.com/repository/pypi/simple" -> "https://example.com/repository/pypi"
    pub fn normalize_index_url(url: &str) -> String {
        let trimmed = url.trim_end_matches('/');
        if let Some(stripped) = trimmed.strip_suffix("/simple") {
            stripped.to_string()
        } else {
            trimmed.to_string()
        }
    }

    pub fn with_index_url_and_credentials(
        index_url: String,
        credentials: Option<PyPiCredentials>,
    ) -> Self {
        let auth = credentials.map(PyPiAuth::Basic);
        Self::with_index_url_and_auth(index_url, auth)
    }

    /// Create a registry with a bearer token for authentication
    pub fn with_index_url_and_bearer_token(index_url: String, token: String) -> Self {
        Self::with_index_url_and_auth(index_url, Some(PyPiAuth::Bearer(token)))
    }

    /// Create a registry with any authentication method
    pub fn with_index_url_and_auth(index_url: String, auth: Option<PyPiAuth>) -> Self {
        let mut headers = HeaderMap::new();

        // Add authentication header if provided
        if let Some(ref auth_method) = auth {
            match auth_method {
                PyPiAuth::Basic(creds) => {
                    let auth = format!("{}:{}", creds.username, creds.password);
                    let encoded = base64_encode(&auth);
                    if let Ok(header_value) = HeaderValue::from_str(&format!("Basic {}", encoded)) {
                        headers.insert(AUTHORIZATION, header_value);
                    }
                }
                PyPiAuth::Bearer(token) => {
                    if let Ok(header_value) = HeaderValue::from_str(&format!("Bearer {}", token)) {
                        headers.insert(AUTHORIZATION, header_value);
                    }
                }
            }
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

        Self { client, index_url }
    }

    /// Detect the custom default index from environment or config.
    /// Checks (in order): env vars, pip.conf/pip.ini files. `UV_DEFAULT_INDEX`
    /// is uv's current name for the deprecated `UV_INDEX_URL` and answers
    /// first; like a `UV_INDEX` entry it may name its index
    /// (`internal=https://...`).
    pub fn detect_default_index() -> Option<IndexEntry> {
        if let Ok(value) = std::env::var("UV_DEFAULT_INDEX")
            && !value.trim().is_empty()
        {
            return Some(IndexEntry::from_uv(value.trim()));
        }
        for var in ["UV_INDEX_URL", "PIP_INDEX_URL", "PYTHON_INDEX_URL"] {
            if let Ok(url) = std::env::var(var)
                && !url.is_empty()
            {
                return Some(IndexEntry { name: None, url });
            }
        }

        // Check pip.conf/pip.ini files
        read_pip_config()
            .index_url
            .map(|url| IndexEntry { name: None, url })
    }

    /// Create a registry from a URL that may contain embedded credentials
    /// Supports URLs like: <https://user:pass@private.pypi.com/simple>
    /// Also detects bearer tokens from environment variables
    /// Automatically converts Simple API URLs to JSON API format
    pub fn from_url(url: &str) -> Self {
        if let Ok(parsed) = url::Url::parse(url) {
            let username = parsed.username();
            let password = parsed.password().unwrap_or("");

            if !username.is_empty() {
                // URL has embedded credentials - extract them and create clean URL
                let mut clean_url = parsed.clone();
                clean_url.set_username("").ok();
                clean_url.set_password(None).ok();

                let credentials = PyPiCredentials {
                    username: username.to_string(),
                    password: password.to_string(),
                };

                let normalized = Self::normalize_index_url(clean_url.as_str());
                return Self::with_index_url_and_credentials(normalized, Some(credentials));
            }

            // No embedded credentials - try to detect auth (bearer token or basic auth)
            let normalized = Self::normalize_index_url(url);
            let auth = Self::detect_auth(&normalized);
            Self::with_index_url_and_auth(normalized, auth)
        } else {
            // Invalid URL - create without credentials
            Self::with_index_url(Self::normalize_index_url(url))
        }
    }

    /// uv names scope credentials to one declared index, never to fallback indexes.
    pub fn from_named_url(url: &str, name: Option<&str>) -> Self {
        if let Some(name) = name {
            let key: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            if let (Ok(username), Ok(password)) = (
                std::env::var(format!("UV_INDEX_{key}_USERNAME")),
                std::env::var(format!("UV_INDEX_{key}_PASSWORD")),
            ) {
                let clean = url::Url::parse(url)
                    .ok()
                    .map(|mut parsed| {
                        let _ = parsed.set_username("");
                        let _ = parsed.set_password(None);
                        parsed.to_string()
                    })
                    .unwrap_or_else(|| url.to_owned());
                return Self::with_index_url_and_credentials(
                    Self::normalize_index_url(&clean),
                    Some(PyPiCredentials { username, password }),
                );
            }
        }
        Self::from_url(url)
    }

    /// Get the index URL this registry is configured for
    pub fn index_url(&self) -> &str {
        &self.index_url
    }

    fn cache_identity(&self) -> String {
        let Ok(mut url) = url::Url::parse(&self.index_url) else {
            // Only the hash of this value is persisted. Invalid registry URLs
            // will fail at lookup time, but still must not share cache entries.
            return self.index_url.clone();
        };
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
        url.to_string()
    }

    /// Detect credentials from environment variables or netrc
    pub fn detect_credentials(index_url: &str) -> Option<PyPiCredentials> {
        // Try environment variables first (uv-style)
        if let (Ok(username), Ok(password)) = (
            std::env::var("UV_INDEX_USERNAME"),
            std::env::var("UV_INDEX_PASSWORD"),
        ) && !username.is_empty()
            && !password.is_empty()
        {
            return Some(PyPiCredentials { username, password });
        }

        // Try PIP-style environment variables
        if let (Ok(username), Ok(password)) = (
            std::env::var("PIP_INDEX_USERNAME"),
            std::env::var("PIP_INDEX_PASSWORD"),
        ) && !username.is_empty()
            && !password.is_empty()
        {
            return Some(PyPiCredentials { username, password });
        }

        // Extract host from index URL and try netrc
        if let Ok(url) = url::Url::parse(index_url)
            && let Some(host) = url.host_str()
            && let Some(creds) = read_netrc_credentials(host)
        {
            return Some(PyPiCredentials {
                username: creds.login,
                password: creds.password,
            });
        }

        None
    }

    /// Detect bearer token from environment variables
    /// Supports common environment variable names used by various tools:
    /// - UV_INDEX_TOKEN (uv)
    /// - PIP_INDEX_TOKEN (pip-like)
    /// - PYPI_TOKEN (generic)
    /// - POETRY_HTTP_BASIC_PYPI_PASSWORD with empty username (Poetry)
    pub fn detect_bearer_token() -> Option<String> {
        // Check common token environment variables
        for var in [
            "UV_INDEX_TOKEN",
            "PIP_INDEX_TOKEN",
            "PYPI_TOKEN",
            "POETRY_PYPI_TOKEN_PYPI",
        ] {
            if let Ok(token) = std::env::var(var)
                && !token.is_empty()
            {
                return Some(token);
            }
        }

        // Poetry uses POETRY_HTTP_BASIC_<NAME>_PASSWORD with empty username as token
        if let Ok(token) = std::env::var("POETRY_HTTP_BASIC_PYPI_PASSWORD")
            && !token.is_empty()
            && std::env::var("POETRY_HTTP_BASIC_PYPI_USERNAME")
                .map(|u| u.is_empty() || u == "__token__")
                .unwrap_or(true)
        {
            return Some(token);
        }

        None
    }

    /// Detect any form of authentication (Bearer token or Basic auth)
    /// Bearer tokens take precedence over Basic auth
    pub fn detect_auth(index_url: &str) -> Option<PyPiAuth> {
        // Check for bearer token first
        if let Some(token) = Self::detect_bearer_token() {
            return Some(PyPiAuth::Bearer(token));
        }

        // Fall back to basic auth
        Self::detect_credentials(index_url).map(PyPiAuth::Basic)
    }

    /// Execute a GET request with retry and authentication
    async fn get_with_retry(&self, url: &str) -> anyhow::Result<Response> {
        self.get_with_retry_and_headers(url, None).await
    }

    /// Execute a GET request with retry, authentication, and custom headers,
    /// delegating to the shared implementation so a 429 gets the same
    /// honored-`Retry-After` backoff every other registry gets, instead of a
    /// copy that treats it as an ordinary non-retryable 4xx.
    async fn get_with_retry_and_headers(
        &self,
        url: &str,
        headers: Option<HeaderMap>,
    ) -> anyhow::Result<Response> {
        get_with_retry_and_headers(&self.client, url, headers.as_ref()).await
    }

    fn is_stable_version(version_str: &str) -> bool {
        if let Ok(version) = version_str.parse::<Version>() {
            // Exclude pre-releases (alpha, beta, rc, dev)
            !version.is_pre() && !version.is_dev()
        } else {
            false
        }
    }

    /// Fetch all available stable versions for a package
    async fn fetch_versions(&self, package: &str) -> Result<Vec<(Version, String)>> {
        self.fetch_versions_internal(package, false).await
    }

    /// Fetch all versions including pre-releases
    async fn fetch_all_versions(&self, package: &str) -> Result<Vec<(Version, String)>> {
        self.fetch_versions_internal(package, true).await
    }

    /// Internal method to fetch versions with optional pre-release inclusion
    /// Tries Simple API with PEP 691 content negotiation first, falls back to legacy JSON API
    async fn fetch_versions_internal(
        &self,
        package: &str,
        include_prereleases: bool,
    ) -> Result<Vec<(Version, String)>> {
        match self.fetch_package(package).await? {
            PackageResponse::Simple(data) => {
                self.parse_simple_api_json_response(data, package, include_prereleases)
            }
            PackageResponse::Legacy(data) => self.parse_json_response(data, include_prereleases),
        }
    }

    fn upload_time(value: Option<&str>) -> Option<chrono::DateTime<chrono::Utc>> {
        chrono::DateTime::parse_from_rfc3339(value?)
            .ok()
            .map(|time| time.with_timezone(&chrono::Utc))
    }

    /// Every release the legacy JSON API lists; none when the index does not
    /// serve it.
    async fn legacy_versions(&self, package: &str) -> Result<Vec<VersionMeta>> {
        let normalized = package.to_lowercase().replace('_', "-");
        let json_url = format!("{}/pypi/{}/json", self.index_url, normalized);
        let response = self.get_with_retry(&json_url).await?;

        let status = response.status();
        if Self::not_served(status) {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            return Err(anyhow!(http_error_message(
                status,
                "Package",
                package,
                Some(
                    "For private PyPI, configure credentials in ~/.netrc or use UV_INDEX_URL with credentials."
                )
            )));
        }

        let data: PyPiResponse = response.json().await?;
        let mut out = Vec::new();
        for (version_str, files) in data.releases.iter() {
            // A release whose files were all yanked or deleted installs
            // nothing, so it is flagged the way a yanked release is: PyPI
            // keeps the version key with an empty file list after deletion.
            let all_yanked = files.iter().all(|f| f.yanked);
            // `releases` deserialises into a HashMap, so file order is
            // non-deterministic. Use the earliest upload timestamp across all
            // files - that's when the version first became fetchable.
            let published_at = files
                .iter()
                .filter_map(|f| Self::upload_time(f.upload_time_iso_8601.as_deref()))
                .min();
            let prerelease = !Self::is_stable_version(version_str);
            out.push(VersionMeta {
                version: version_str.clone(),
                published_at,
                yanked: all_yanked,
                prerelease,
            });
        }
        Ok(out)
    }

    /// Every release the Simple API lists, or `None` when no file there
    /// carries an upload time.
    async fn dated_simple_versions(&self, package: &str) -> Result<Option<Vec<VersionMeta>>> {
        let Some(data) = self.fetch_simple(package).await? else {
            return Ok(None);
        };
        let normalized = package.to_lowercase().replace('_', "-");
        let mut releases: HashMap<String, VersionMeta> = HashMap::new();
        for file in data.files {
            let Some(version) = Self::extract_version_from_filename(&file.filename, &normalized)
            else {
                continue;
            };
            let uploaded = Self::upload_time(file.uploaded_at.as_deref());
            let prerelease = !Self::is_stable_version(&version);
            let meta = releases
                .entry(version.clone())
                .or_insert_with(|| VersionMeta {
                    version,
                    published_at: None,
                    yanked: true,
                    prerelease,
                });
            // The first file to arrive made the release fetchable, and it
            // stays installable while one file is not yanked.
            meta.published_at = match (meta.published_at, uploaded) {
                (Some(known), Some(uploaded)) => Some(known.min(uploaded)),
                (known, uploaded) => known.or(uploaded),
            };
            meta.yanked &= file.yanked;
        }
        let releases: Vec<VersionMeta> = releases.into_values().collect();
        Ok(releases
            .iter()
            .any(|meta| meta.published_at.is_some())
            .then_some(releases))
    }

    /// Whether an index answered that it does not serve this page or format,
    /// which leaves its other API to ask.
    fn not_served(status: reqwest::StatusCode) -> bool {
        matches!(status.as_u16(), 404 | 405 | 406 | 415)
    }

    /// The index's Simple API page for `package`, or `None` when it serves
    /// none.
    async fn fetch_simple(&self, package: &str) -> Result<Option<SimpleApiResponse>> {
        let normalized = package.to_lowercase().replace('_', "-");

        // Try Simple API with PEP 691 content negotiation
        // Request JSON format, but accept HTML as fallback
        let simple_url = format!("{}/simple/{}/", self.index_url, normalized);

        let mut headers = HeaderMap::new();
        // PEP 691: Request JSON format with HTML fallback
        if let Ok(accept) = HeaderValue::from_str(
            "application/vnd.pypi.simple.v1+json, application/vnd.pypi.simple.v1+html;q=0.9, text/html;q=0.8",
        ) {
            headers.insert(reqwest::header::ACCEPT, accept);
        }

        let simple_response = self
            .get_with_retry_and_headers(&simple_url, Some(headers))
            .await
            .map_err(super::RegistryRequestError::new)?;

        if simple_response.status().is_success() {
            // Check Content-Type to determine response format
            let content_type = simple_response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");

            if content_type.contains("application/vnd.pypi.simple") && content_type.contains("json")
            {
                // PEP 691 JSON format
                let data: SimpleApiResponse = simple_response
                    .json()
                    .await
                    .map_err(|error| super::RegistryRequestError::new(error.into()))?;
                return Ok(Some(data));
            } else {
                // HTML format (standard Simple API or PEP 691 HTML)
                let html = simple_response
                    .text()
                    .await
                    .map_err(|error| super::RegistryRequestError::new(error.into()))?;
                return Ok(Some(SimpleApiResponse {
                    files: Self::html_files(&html),
                }));
            }
        }

        if !Self::not_served(simple_response.status()) {
            return Err(super::RegistryRequestError::new(anyhow!(http_error_message(
                simple_response.status(), "Package", package,
                Some("Check the project's index URL and UV_INDEX_<NAME>_USERNAME / UV_INDEX_<NAME>_PASSWORD credentials")
            ))).into());
        }

        Ok(None)
    }

    async fn fetch_package(&self, package: &str) -> Result<PackageResponse> {
        if let Some(data) = self.fetch_simple(package).await? {
            return Ok(PackageResponse::Simple(data));
        }

        // An absent/unsupported Simple endpoint may use the legacy JSON API.
        let normalized = package.to_lowercase().replace('_', "-");
        let json_url = format!("{}/pypi/{}/json", self.index_url, normalized);
        let response = self
            .get_with_retry(&json_url)
            .await
            .map_err(super::RegistryRequestError::new)?;

        if response.status().is_success() {
            let data: PyPiResponse = response
                .json()
                .await
                .map_err(|error| super::RegistryRequestError::new(error.into()))?;
            return Ok(PackageResponse::Legacy(data));
        }

        let error = anyhow!(http_error_message(
            response.status(),
            "Package",
            package,
            Some(
                "For private PyPI, configure credentials in ~/.netrc or use UV_INDEX_URL with credentials."
            )
        ));
        Err(if response.status() == reqwest::StatusCode::NOT_FOUND {
            error
        } else {
            super::RegistryRequestError::new(error).into()
        })
    }

    /// Parse JSON API response from PyPI
    fn parse_json_response(
        &self,
        data: PyPiResponse,
        include_prereleases: bool,
    ) -> Result<Vec<(Version, String)>> {
        let mut versions: Vec<(Version, String)> = data
            .releases
            .iter()
            .filter(|(ver_str, files)| {
                let is_yanked = files.iter().all(|f| f.yanked);
                if is_yanked {
                    return false;
                }
                include_prereleases || Self::is_stable_version(ver_str)
            })
            .filter_map(|(ver_str, _)| {
                ver_str
                    .parse::<Version>()
                    .ok()
                    .map(|v| (v, ver_str.clone()))
            })
            .collect();

        versions.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(versions)
    }

    /// Parse PEP 691 JSON Simple API response
    /// Extracts versions from file list, skipping yanked packages
    fn parse_simple_api_json_response(
        &self,
        data: SimpleApiResponse,
        package: &str,
        include_prereleases: bool,
    ) -> Result<Vec<(Version, String)>> {
        let mut versions: Vec<(Version, String)> = Vec::new();
        let normalized = package.to_lowercase().replace('_', "-");

        for file in &data.files {
            // Skip yanked packages
            if file.yanked {
                continue;
            }

            let Some(version_str) =
                Self::extract_version_from_filename(&file.filename, &normalized)
            else {
                continue;
            };

            if !include_prereleases && !Self::is_stable_version(&version_str) {
                continue;
            }

            let Ok(version) = version_str.parse::<Version>() else {
                continue;
            };

            // Avoid duplicates
            if !versions.iter().any(|(_, v)| v == &version_str) {
                versions.push((version, version_str));
            }
        }

        if versions.is_empty() {
            return Err(anyhow!(
                "Package '{}' exists but has no suitable versions. All releases may be yanked or pre-release.",
                package
            ));
        }

        versions.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(versions)
    }

    /// Parse Simple API HTML response (for private registries)
    /// Extracts versions from package filenames in anchor tags
    #[cfg(test)]
    fn parse_simple_api_response(
        &self,
        html: &str,
        package: &str,
        include_prereleases: bool,
    ) -> Result<Vec<(Version, String)>> {
        self.parse_simple_api_json_response(
            SimpleApiResponse {
                files: Self::html_files(html),
            },
            package,
            include_prereleases,
        )
    }

    fn html_files(html: &str) -> Vec<SimpleApiFile> {
        use std::sync::LazyLock;
        static ANCHOR: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r#"(?is)<a\b((?:"[^"]*"|'[^']*'|[^'">])*)>"#).unwrap()
        });
        static ATTR: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r#"(?is)([\w-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?"#)
                .unwrap()
        });
        ANCHOR
            .captures_iter(html)
            .filter_map(|tag| {
                let attrs: HashMap<String, String> = ATTR
                    .captures_iter(&tag[1])
                    .map(|attr| {
                        let value = attr
                            .get(2)
                            .or_else(|| attr.get(3))
                            .or_else(|| attr.get(4))
                            .map_or("", |m| m.as_str());
                        (
                            attr[1].to_ascii_lowercase(),
                            html_escape::decode_html_entities(value).into_owned(),
                        )
                    })
                    .collect();
                let href = attrs.get("href")?;
                let filename = href.split('#').next()?.rsplit('/').next()?.to_string();
                Some(SimpleApiFile {
                    filename,
                    uploaded_at: attrs.get("data-upload-time").cloned(),
                    yanked: attrs.contains_key("data-yanked"),
                    requires_python: attrs.get("data-requires-python").cloned(),
                })
            })
            .collect()
    }

    /// Extract version from a package filename
    /// Handles: package-1.0.0.tar.gz, package-1.0.0-py3-none-any.whl, etc.
    fn extract_version_from_filename(filename: &str, normalized_package: &str) -> Option<String> {
        // Remove file extension
        let name = filename
            .trim_end_matches(".tar.gz")
            .trim_end_matches(".zip")
            .trim_end_matches(".whl")
            .trim_end_matches(".egg");

        // Package name can have - or _ replaced, normalize for matching
        let name_lower = name.to_lowercase();
        let pkg_with_dash = normalized_package;
        let pkg_with_underscore = normalized_package.replace('-', "_");

        // Find where the version starts (after package name and separator)
        let version_start = if name_lower.starts_with(&format!("{}-", pkg_with_dash)) {
            Some(pkg_with_dash.len() + 1)
        } else if name_lower.starts_with(&format!("{}-", pkg_with_underscore)) {
            Some(pkg_with_underscore.len() + 1)
        } else {
            None
        };

        if let Some(start) = version_start {
            let rest = &name[start..];
            // For wheel files, version ends at first '-' after version
            // For source dists, version is the rest of the name
            let version = if filename.ends_with(".whl") {
                // Wheel format: {distribution}-{version}(-{build tag})?-{python tag}-{abi tag}-{platform tag}.whl
                rest.split('-').next().unwrap_or(rest)
            } else {
                rest
            };
            Some(version.to_string())
        } else {
            None
        }
    }
}

impl Default for PyPiRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// An index from the environment or pip configuration, with the name uv
/// scopes its credentials to when the entry carries one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub name: Option<String>,
    pub url: String,
}

impl IndexEntry {
    /// Read a uv index entry, `[name=]url`. A prefix holding ':' or '/' is
    /// part of the URL (a query string's '='), not a name.
    fn from_uv(entry: &str) -> Self {
        match entry.split_once('=') {
            Some((name, url)) if !name.contains([':', '/']) => Self {
                name: Some(name.to_owned()),
                url: url.to_owned(),
            },
            _ => Self {
                name: None,
                url: entry.to_owned(),
            },
        }
    }
}

impl PyPiRegistry {
    /// Detect extra indexes from environment variables and pip.conf
    /// Supports UV_INDEX, UV_EXTRA_INDEX_URL and PIP_EXTRA_INDEX_URL (space or
    /// newline separated). A `UV_INDEX` entry may name its index
    /// (`internal=https://...`), and the name selects the
    /// `UV_INDEX_<NAME>_USERNAME` / `_PASSWORD` credentials uv would use.
    pub fn detect_extra_indexes() -> Vec<IndexEntry> {
        let mut indexes: Vec<IndexEntry> = Vec::new();
        let mut push = |entry: IndexEntry| {
            if !entry.url.is_empty() && !indexes.iter().any(|known| known.url == entry.url) {
                indexes.push(entry);
            }
        };

        // Check environment variables first
        for var in ["UV_INDEX", "UV_EXTRA_INDEX_URL", "PIP_EXTRA_INDEX_URL"] {
            if let Ok(value) = std::env::var(var) {
                for entry in value.split([' ', '\n']) {
                    let trimmed = entry.trim();
                    push(if var == "UV_INDEX" {
                        IndexEntry::from_uv(trimmed)
                    } else {
                        IndexEntry {
                            name: None,
                            url: trimmed.to_owned(),
                        }
                    });
                }
            }
        }

        // Also check pip.conf/pip.ini files
        for url in read_pip_config().extra_index_urls {
            push(IndexEntry { name: None, url });
        }

        indexes
    }
}

/// A registry that queries multiple PyPI indexes using first-match strategy.
/// Queries indexes in order (primary first, then extras) and returns the first successful result.
/// This is safer than "highest version wins" as it avoids dependency confusion attacks.
pub struct MultiPyPiRegistry {
    registries: Vec<Arc<PyPiRegistry>>,
}

impl MultiPyPiRegistry {
    /// Create a new multi-index registry from a list of registries
    pub fn new(registries: Vec<Arc<PyPiRegistry>>) -> Self {
        Self { registries }
    }

    /// Create from a primary registry and the extra indexes the environment
    /// names, each carrying the credentials scoped to its name.
    pub fn from_primary_and_extra_indexes(primary: PyPiRegistry, extras: Vec<IndexEntry>) -> Self {
        let mut registries: Vec<Arc<PyPiRegistry>> = vec![Arc::new(primary)];
        for extra in extras {
            registries.push(Arc::new(PyPiRegistry::from_named_url(
                &extra.url,
                extra.name.as_deref(),
            )));
        }
        Self { registries }
    }

    /// Create from a primary registry and extra index URLs
    pub fn from_primary_and_extras(primary: PyPiRegistry, extra_urls: Vec<String>) -> Self {
        let mut registries: Vec<Arc<PyPiRegistry>> = vec![Arc::new(primary)];

        for url in extra_urls {
            registries.push(Arc::new(PyPiRegistry::from_url(&url)));
        }

        Self { registries }
    }

    /// Get all registries
    pub fn registries(&self) -> &[Arc<PyPiRegistry>] {
        &self.registries
    }

    /// Opaque identity of the ordered index chain used to namespace cached
    /// package answers. Authentication material and query strings are removed
    /// before hashing, so the on-disk cache contains neither credentials nor
    /// private registry URLs.
    pub fn cache_namespace(&self) -> String {
        let mut hasher = DefaultHasher::new();
        for registry in &self.registries {
            registry.cache_identity().hash(&mut hasher);
        }
        format!("indexes-{:016x}", hasher.finish())
    }
}

#[async_trait]
impl Registry for MultiPyPiRegistry {
    async fn python_releases(&self, package: &str) -> Result<Vec<super::PythonRelease>> {
        let mut last_error = anyhow!("No registries configured");
        for registry in &self.registries {
            match registry.python_releases(package).await {
                Ok(releases) => return Ok(releases),
                Err(error) if error.is::<super::RegistryRequestError>() => return Err(error),
                Err(error) => last_error = error,
            }
        }
        Err(last_error)
    }

    async fn get_latest_version(&self, package: &str) -> Result<String> {
        if self.registries.is_empty() {
            return Err(anyhow!("No registries configured"));
        }

        // First-match strategy: query indexes in order, return first success
        let mut last_error: Option<anyhow::Error> = None;

        for registry in &self.registries {
            match registry.get_latest_version(package).await {
                Ok(version) => return Ok(version),
                Err(e) => {
                    if e.is::<super::RegistryRequestError>() {
                        return Err(e);
                    }
                    last_error = Some(e);
                }
            }
        }

        Err(last_error.unwrap_or_else(|| anyhow!("No versions found for package '{}'", package)))
    }

    async fn get_latest_version_including_prereleases(&self, package: &str) -> Result<String> {
        if self.registries.is_empty() {
            return Err(anyhow!("No registries configured"));
        }

        let mut last_error: Option<anyhow::Error> = None;

        for registry in &self.registries {
            match registry
                .get_latest_version_including_prereleases(package)
                .await
            {
                Ok(version) => return Ok(version),
                Err(e) => {
                    if e.is::<super::RegistryRequestError>() {
                        return Err(e);
                    }
                    last_error = Some(e);
                }
            }
        }

        Err(last_error.unwrap_or_else(|| anyhow!("No versions found for package '{}'", package)))
    }

    async fn get_latest_version_matching(
        &self,
        package: &str,
        constraints: &str,
    ) -> Result<String> {
        if self.registries.is_empty() {
            return Err(anyhow!("No registries configured"));
        }

        let mut last_error: Option<anyhow::Error> = None;

        for registry in &self.registries {
            match registry
                .get_latest_version_matching(package, constraints)
                .await
            {
                Ok(version) => return Ok(version),
                Err(e) => {
                    if e.is::<super::RegistryRequestError>() {
                        return Err(e);
                    }
                    last_error = Some(e);
                }
            }
        }

        Err(last_error.unwrap_or_else(|| {
            anyhow!(
                "No version of '{}' matches constraints '{}'",
                package,
                constraints
            )
        }))
    }

    async fn revalidate_version(
        &self,
        package: &str,
        query: VersionQuery<'_>,
        stale_version: &str,
    ) -> Result<String> {
        if self.registries.is_empty() {
            return Err(anyhow!("No registries configured"));
        }

        let mut last_error = None;
        for registry in &self.registries {
            match registry
                .revalidate_version(package, query, stale_version)
                .await
            {
                Ok(version) => return Ok(version),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("No versions found for package '{}'", package)))
    }

    async fn list_versions_for_cooldown(
        &self,
        package: &str,
        strict: bool,
    ) -> Result<Vec<VersionMeta>> {
        self.list_versions_for_cooldown_query(package, strict, VersionQuery::Stable, None)
            .await
    }

    async fn list_versions_for_cooldown_query(
        &self,
        package: &str,
        strict: bool,
        query: VersionQuery<'_>,
        resolved: Option<&str>,
    ) -> Result<Vec<VersionMeta>> {
        if !strict {
            return self.list_versions(package).await;
        }
        let mut last_error = None;
        for registry in &self.registries {
            match query.run(registry.as_ref(), package).await {
                Ok(version) => {
                    if let Some(target) = resolved.filter(|target| {
                        crate::version::compare::compare_versions(&version, target)
                            != std::cmp::Ordering::Equal
                    }) {
                        let offered = registry.python_releases(package).await?;
                        if !offered.iter().any(|release| {
                            crate::version::compare::compare_versions(&release.version, target)
                                == std::cmp::Ordering::Equal
                        }) {
                            return Err(anyhow!(
                                "The answering index does not offer selected candidate '{target}'"
                            ));
                        }
                    }
                    return registry.list_versions_for_cooldown(package, true).await;
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("No index resolved '{package}'")))
    }

    fn publish_date_sources(&self, package: &str) -> Vec<String> {
        self.registries
            .iter()
            .flat_map(|registry| registry.publish_date_sources(package))
            .collect()
    }

    /// Normal mode retains first non-empty metadata lookup across indexes.
    /// Strict mode instead binds metadata to the index answering the query,
    /// including that index's empty answer or lookup failure.
    async fn list_versions(&self, package: &str) -> Result<Vec<VersionMeta>> {
        let mut last_error = None;
        for registry in &self.registries {
            match registry.list_versions(package).await {
                Ok(versions) if !versions.is_empty() => return Ok(versions),
                Ok(_) => {}
                Err(error) => last_error = Some(error),
            }
        }
        match last_error {
            Some(error) => Err(error),
            None => Ok(Vec::new()),
        }
    }

    /// Every index here is a `PyPiRegistry`, so the answer is a single index's:
    /// Python distributions are not pinned to Git refs. Declared rather than
    /// forwarded because the element type is concrete - a loop over the indexes
    /// could not return anything else.
    async fn list_ref_names(&self, _package: &str) -> Result<Vec<String>> {
        super::no_ref_names()
    }

    /// See `list_ref_names`: every index here is a `PyPiRegistry`.
    async fn resolve_ref_to_commit(&self, package: &str, reference: &str) -> Result<String> {
        Err(super::ref_resolution_unsupported(
            self.name(),
            package,
            reference,
        ))
    }

    /// See `list_ref_names`: every index here is a `PyPiRegistry`.
    async fn tags_at_commit(&self, _package: &str, _commit: &str) -> Result<super::TagsAtCommit> {
        super::tags_at_commit_unsupported()
    }

    fn name(&self) -> &'static str {
        "pypi"
    }
}

#[async_trait]
impl Registry for PyPiRegistry {
    async fn python_releases(&self, package: &str) -> Result<Vec<super::PythonRelease>> {
        let mut releases: HashMap<String, Vec<super::PythonArtifact>> = HashMap::new();
        match self.fetch_package(package).await? {
            PackageResponse::Simple(data) => {
                let normalized = package.to_lowercase().replace('_', "-");
                for file in data.files.into_iter().filter(|f| !f.yanked) {
                    if let Some(version) =
                        Self::extract_version_from_filename(&file.filename, &normalized)
                    {
                        releases
                            .entry(version)
                            .or_default()
                            .push(super::PythonArtifact {
                                requires_python: file.requires_python,
                                uploaded_at: file.uploaded_at,
                            });
                    }
                }
            }
            PackageResponse::Legacy(data) => {
                for (version, files) in data.releases {
                    let requirements: Vec<_> = files
                        .into_iter()
                        .filter(|f| !f.yanked)
                        .map(|f| super::PythonArtifact {
                            requires_python: f.requires_python,
                            uploaded_at: f.upload_time_iso_8601,
                        })
                        .collect();
                    if !requirements.is_empty() {
                        releases.insert(version, requirements);
                    }
                }
            }
        }
        Ok(releases
            .into_iter()
            .map(|(version, files)| super::PythonRelease {
                version,
                files,
                index: Some(super::uv_policy::index_identity(&self.index_url)),
            })
            .collect())
    }

    async fn get_latest_version(&self, package: &str) -> Result<String> {
        let versions = self.fetch_versions(package).await?;

        versions.first().map(|(_, s)| s.clone()).ok_or_else(|| {
            anyhow!(
                "Package '{}' exists but has no stable versions. Only pre-releases are available.",
                package
            )
        })
    }

    async fn get_latest_version_including_prereleases(&self, package: &str) -> Result<String> {
        let versions = self.fetch_all_versions(package).await?;

        versions.first().map(|(_, s)| s.clone()).ok_or_else(|| {
            anyhow!(
                "Package '{}' exists but has no versions available. All versions may be yanked.",
                package
            )
        })
    }

    async fn get_latest_version_matching(
        &self,
        package: &str,
        constraints: &str,
    ) -> Result<String> {
        let versions = self.fetch_versions(package).await?;

        // Parse constraints (e.g., ">=2.8.0,<9" or ">=1.0.0")
        let specifiers = VersionSpecifiers::from_str(constraints).map_err(|e| {
            anyhow!(
                "Failed to parse version constraints '{}': {}",
                constraints,
                e
            )
        })?;

        // Find the highest version that matches all constraints
        for (version, version_str) in versions {
            if specifiers.contains(&version) {
                return Ok(version_str);
            }
        }

        Err(anyhow!(
            "No version of '{}' matches constraints '{}'",
            package,
            constraints
        ))
    }

    // Publication timestamps come from the registry's own upload metadata.
    async fn list_versions_for_cooldown(
        &self,
        package: &str,
        _strict: bool,
    ) -> Result<Vec<VersionMeta>> {
        self.list_versions(package).await
    }

    /// Upload times come from the legacy JSON API, or from the Simple API's
    /// `upload-time` (PEP 700) when the index serves no legacy API or lists no
    /// time in it.
    async fn list_versions(&self, package: &str) -> Result<Vec<VersionMeta>> {
        let legacy = self.legacy_versions(package).await?;
        if legacy.iter().any(|meta| meta.published_at.is_some()) {
            return Ok(legacy);
        }
        Ok(self.dated_simple_versions(package).await?.unwrap_or(legacy))
    }

    fn publish_date_sources(&self, _package: &str) -> Vec<String> {
        let index = super::uv_policy::index_identity(&self.index_url);
        if index.is_empty() {
            Vec::new()
        } else {
            vec![index]
        }
    }

    /// Python distributions are not pinned to Git refs.
    async fn list_ref_names(&self, _package: &str) -> Result<Vec<String>> {
        super::no_ref_names()
    }

    /// Python distributions are not pinned to Git refs.
    async fn resolve_ref_to_commit(&self, package: &str, reference: &str) -> Result<String> {
        Err(super::ref_resolution_unsupported(
            self.name(),
            package,
            reference,
        ))
    }

    /// Python distributions are not pinned to Git refs.
    async fn tags_at_commit(&self, _package: &str, _commit: &str) -> Result<super::TagsAtCommit> {
        super::tags_at_commit_unsupported()
    }

    fn name(&self) -> &'static str {
        "pypi"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn cache_namespace_tracks_index_chain_without_credentials() {
        let first = MultiPyPiRegistry::from_primary_and_extras(
            PyPiRegistry::from_url("https://alice:secret@packages.example/simple"),
            vec!["https://pypi.org/simple".to_string()],
        );
        let same_indexes_different_credentials = MultiPyPiRegistry::from_primary_and_extras(
            PyPiRegistry::from_url("https://bob:different@packages.example/simple"),
            vec!["https://pypi.org/simple".to_string()],
        );
        let reversed = MultiPyPiRegistry::from_primary_and_extras(
            PyPiRegistry::from_url("https://pypi.org/simple"),
            vec!["https://packages.example/simple".to_string()],
        );

        assert_eq!(
            first.cache_namespace(),
            same_indexes_different_credentials.cache_namespace()
        );
        assert_ne!(first.cache_namespace(), reversed.cache_namespace());
    }

    #[test]
    fn test_stable_version_detection() {
        assert!(PyPiRegistry::is_stable_version("1.0.0"));
        assert!(PyPiRegistry::is_stable_version("2.31.0"));
        // Post-releases are stable releases that fix packaging issues
        assert!(PyPiRegistry::is_stable_version("1.0.0.post1"));
        assert!(PyPiRegistry::is_stable_version("2.1117.0.post1"));
        assert!(!PyPiRegistry::is_stable_version("1.0.0a1"));
        assert!(!PyPiRegistry::is_stable_version("1.0.0b2"));
        assert!(!PyPiRegistry::is_stable_version("1.0.0rc1"));
        assert!(!PyPiRegistry::is_stable_version("1.0.0.dev1"));
    }

    #[test]
    fn test_extract_version_from_filename() {
        // Source distributions
        assert_eq!(
            PyPiRegistry::extract_version_from_filename("my-package-1.2.3.tar.gz", "my-package"),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            PyPiRegistry::extract_version_from_filename("my_package-1.2.3.tar.gz", "my-package"),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            PyPiRegistry::extract_version_from_filename("requests-2.31.0.tar.gz", "requests"),
            Some("2.31.0".to_string())
        );

        // Wheel files
        assert_eq!(
            PyPiRegistry::extract_version_from_filename(
                "my_package-1.2.3-py3-none-any.whl",
                "my-package"
            ),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            PyPiRegistry::extract_version_from_filename(
                "requests-2.31.0-py3-none-any.whl",
                "requests"
            ),
            Some("2.31.0".to_string())
        );

        // Pre-release versions
        assert_eq!(
            PyPiRegistry::extract_version_from_filename("mypackage-1.0.0a1.tar.gz", "mypackage"),
            Some("1.0.0a1".to_string())
        );

        // Non-matching package
        assert_eq!(
            PyPiRegistry::extract_version_from_filename("other-package-1.0.0.tar.gz", "mypackage"),
            None
        );
    }

    #[test]
    fn test_parse_simple_api_response() {
        let registry = PyPiRegistry::new();
        let html = r#"
<!DOCTYPE html>
<html>
  <head><title>Links for my-package</title></head>
  <body>
    <a href="../../packages/my_package-1.0.0.tar.gz">my_package-1.0.0.tar.gz</a>
    <a href="../../packages/my_package-1.1.0.tar.gz">my_package-1.1.0.tar.gz</a>
    <a href="../../packages/my_package-1.2.0-py3-none-any.whl">my_package-1.2.0-py3-none-any.whl</a>
    <a href="../../packages/my_package-2.0.0a1.tar.gz">my_package-2.0.0a1.tar.gz</a>
  </body>
</html>
"#;
        // Stable versions only
        let versions = registry
            .parse_simple_api_response(html, "my-package", false)
            .unwrap();
        assert_eq!(versions.len(), 3);
        assert_eq!(versions[0].1, "1.2.0"); // Highest stable
        assert_eq!(versions[1].1, "1.1.0");
        assert_eq!(versions[2].1, "1.0.0");

        // Including prereleases
        let versions_with_pre = registry
            .parse_simple_api_response(html, "my-package", true)
            .unwrap();
        assert_eq!(versions_with_pre.len(), 4);
        assert_eq!(versions_with_pre[0].1, "2.0.0a1"); // Highest including prerelease
    }

    #[test]
    fn test_parse_simple_api_response_skips_yanked() {
        let registry = PyPiRegistry::new();
        let html = r#"
<!DOCTYPE html>
<html>
  <body>
    <a href="../../packages/my_package-1.0.0.tar.gz">my_package-1.0.0.tar.gz</a>
    <a href="../../packages/my_package-1.1.0.tar.gz" data-yanked="">my_package-1.1.0.tar.gz</a>
    <a href="../../packages/my_package-1.2.0.tar.gz" data-yanked="security issue">my_package-1.2.0.tar.gz</a>
    <a href="../../packages/my_package-1.3.0.tar.gz">my_package-1.3.0.tar.gz</a>
  </body>
</html>
"#;
        let versions = registry
            .parse_simple_api_response(html, "my-package", false)
            .unwrap();
        // Should only have 1.0.0 and 1.3.0 (1.1.0 and 1.2.0 are yanked)
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].1, "1.3.0");
        assert_eq!(versions[1].1, "1.0.0");
    }

    #[test]
    fn test_parse_simple_api_response_multiline_anchor_format() {
        // Some registries (e.g. Nexus Repository Manager) spread <a> attributes
        // across multiple lines, with the filename text on a separate line after
        // the closing '>'. Versions must be extracted from the href URL, not the
        // link text.
        let registry = PyPiRegistry::new();
        let html = r#"
<!DOCTYPE html>
<html lang="en">
<head><title>Links for my-package</title>
  <meta name="api-version" value="2"/>
</head>
<body>
  <h1>Links for my-package</h1>
    <a href="../../packages/my-package/2.0.0/my_package-2.0.0.tar.gz#sha256=abc123"
      rel="internal"
      data-requires-python="&gt;=3.10"

      >
        my_package-2.0.0.tar.gz
    </a>
    <br/>
    <a href="../../packages/my-package/2.0.0/my_package-2.0.0-py3-none-any.whl#sha256=def456"
      rel="internal"
      data-requires-python="&gt;=3.10"

      >
        my_package-2.0.0-py3-none-any.whl
    </a>
    <br/>
    <a href="../../packages/my-package/1.9.0/my_package-1.9.0-py3-none-any.whl#sha256=ghi789"
      rel="internal"
      data-requires-python="&gt;=3.10"
      data-yanked="superseded"
      >
        my_package-1.9.0-py3-none-any.whl
    </a>
</body>
</html>
"#;
        let versions = registry
            .parse_simple_api_response(html, "my-package", false)
            .unwrap();
        // 2.0.0 appears twice (tar.gz + whl) but should be deduplicated
        // 1.9.0 is yanked and should be excluded
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].1, "2.0.0");
    }

    #[test]
    fn test_parse_simple_api_json_response() {
        let registry = PyPiRegistry::new();
        let data = SimpleApiResponse {
            files: vec![
                SimpleApiFile {
                    uploaded_at: None,
                    requires_python: None,
                    filename: "my_package-1.0.0.tar.gz".to_string(),
                    yanked: false,
                },
                SimpleApiFile {
                    uploaded_at: None,
                    requires_python: None,
                    filename: "my_package-1.1.0.tar.gz".to_string(),
                    yanked: false,
                },
                SimpleApiFile {
                    uploaded_at: None,
                    requires_python: None,
                    filename: "my_package-1.2.0-py3-none-any.whl".to_string(),
                    yanked: false,
                },
                SimpleApiFile {
                    uploaded_at: None,
                    requires_python: None,
                    filename: "my_package-2.0.0a1.tar.gz".to_string(),
                    yanked: false,
                },
            ],
        };

        // Stable versions only
        let versions = registry
            .parse_simple_api_json_response(data.clone(), "my-package", false)
            .unwrap();
        assert_eq!(versions.len(), 3);
        assert_eq!(versions[0].1, "1.2.0"); // Highest stable
        assert_eq!(versions[1].1, "1.1.0");
        assert_eq!(versions[2].1, "1.0.0");

        // Including prereleases
        let versions_with_pre = registry
            .parse_simple_api_json_response(data, "my-package", true)
            .unwrap();
        assert_eq!(versions_with_pre.len(), 4);
        assert_eq!(versions_with_pre[0].1, "2.0.0a1"); // Highest including prerelease
    }

    #[test]
    fn test_parse_simple_api_json_response_skips_yanked() {
        let registry = PyPiRegistry::new();
        let data = SimpleApiResponse {
            files: vec![
                SimpleApiFile {
                    uploaded_at: None,
                    requires_python: None,
                    filename: "my_package-1.0.0.tar.gz".to_string(),
                    yanked: false,
                },
                SimpleApiFile {
                    uploaded_at: None,
                    requires_python: None,
                    filename: "my_package-1.1.0.tar.gz".to_string(),
                    yanked: true, // Yanked
                },
                SimpleApiFile {
                    uploaded_at: None,
                    requires_python: None,
                    filename: "my_package-1.2.0.tar.gz".to_string(),
                    yanked: true, // Yanked
                },
                SimpleApiFile {
                    uploaded_at: None,
                    requires_python: None,
                    filename: "my_package-1.3.0.tar.gz".to_string(),
                    yanked: false,
                },
            ],
        };

        let versions = registry
            .parse_simple_api_json_response(data, "my-package", false)
            .unwrap();
        // Should only have 1.0.0 and 1.3.0 (1.1.0 and 1.2.0 are yanked)
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].1, "1.3.0");
        assert_eq!(versions[1].1, "1.0.0");
    }

    #[test]
    fn test_parse_simple_api_json_response_string_yanked() {
        // PyPI can return yanked as a string (the yank reason) per PEP 592 / PEP 700.
        // Packages with string yanked values used to cause a serde deserialization
        // failure (Option<bool> vs String), which caused the entire response to be
        // discarded and fell through to the fallback registry with misleading 404 errors.
        let registry = PyPiRegistry::new();
        let json = r#"{
            "files": [
                {"filename": "my_package-1.0.0.tar.gz", "yanked": false},
                {"filename": "my_package-1.1.0.tar.gz", "yanked": "Backward compatibility bug"},
                {"filename": "my_package-1.2.0.tar.gz", "yanked": "security issue"},
                {"filename": "my_package-2.0.0.tar.gz", "yanked": false}
            ]
        }"#;
        let data: SimpleApiResponse = serde_json::from_str(json).unwrap();
        let versions = registry
            .parse_simple_api_json_response(data, "my-package", false)
            .unwrap();
        // 1.1.0 and 1.2.0 are yanked (string reason), should be skipped
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].1, "2.0.0");
        assert_eq!(versions[1].1, "1.0.0");
    }

    #[test]
    fn test_parse_simple_api_json_response_empty_string_yanked() {
        // yanked: "" is treated as not-yanked - an empty string carries no yank reason.
        // PyPI uses true (bool) for no-reason yanks; empty string is not a valid yank signal.
        let registry = PyPiRegistry::new();
        let json = r#"{
            "files": [
                {"filename": "my_package-1.0.0.tar.gz", "yanked": ""},
                {"filename": "my_package-2.0.0.tar.gz", "yanked": ""}
            ]
        }"#;
        let data: SimpleApiResponse = serde_json::from_str(json).unwrap();
        let versions = registry
            .parse_simple_api_json_response(data, "my-package", false)
            .unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].1, "2.0.0");
        assert_eq!(versions[1].1, "1.0.0");
    }

    #[test]
    fn test_parse_simple_api_json_response_null_yanked() {
        // yanked: null must be treated as not-yanked (visit_unit)
        let registry = PyPiRegistry::new();
        let json = r#"{
            "files": [
                {"filename": "my_package-1.0.0.tar.gz", "yanked": null},
                {"filename": "my_package-2.0.0.tar.gz", "yanked": null}
            ]
        }"#;
        let data: SimpleApiResponse = serde_json::from_str(json).unwrap();
        let versions = registry
            .parse_simple_api_json_response(data, "my-package", false)
            .unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].1, "2.0.0");
        assert_eq!(versions[1].1, "1.0.0");
    }

    #[test]
    fn test_parse_simple_api_json_response_absent_yanked() {
        // yanked field absent entirely must be treated as not-yanked (#[serde(default)])
        let registry = PyPiRegistry::new();
        let json = r#"{
            "files": [
                {"filename": "my_package-1.0.0.tar.gz"},
                {"filename": "my_package-2.0.0.tar.gz"}
            ]
        }"#;
        let data: SimpleApiResponse = serde_json::from_str(json).unwrap();
        let versions = registry
            .parse_simple_api_json_response(data, "my-package", false)
            .unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].1, "2.0.0");
        assert_eq!(versions[1].1, "1.0.0");
    }

    #[test]
    fn test_base64_encode() {
        assert_eq!(base64_encode("hello"), "aGVsbG8=");
        assert_eq!(base64_encode("user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64_encode("a"), "YQ==");
        assert_eq!(base64_encode("ab"), "YWI=");
        assert_eq!(base64_encode("abc"), "YWJj");
        assert_eq!(base64_encode(""), "");
    }

    #[test]
    fn test_read_netrc_credentials() {
        // Create a temp netrc file
        let mut netrc_file = NamedTempFile::new().unwrap();
        writeln!(
            netrc_file,
            "machine pypi.example.com login testuser password testpass"
        )
        .unwrap();
        writeln!(
            netrc_file,
            "machine other.example.com login other password otherpass"
        )
        .unwrap();

        let netrc_path = netrc_file.path().to_path_buf();

        let creds = read_netrc_credentials_from_path(&netrc_path, "pypi.example.com");
        assert!(creds.is_some());
        let creds = creds.unwrap();
        assert_eq!(creds.login, "testuser");
        assert_eq!(creds.password, "testpass");

        // Test non-existent host
        let creds = read_netrc_credentials_from_path(&netrc_path, "nonexistent.example.com");
        assert!(creds.is_none());
    }

    #[test]
    fn test_read_netrc_multiline() {
        // Create a temp netrc file with multiline format
        let mut netrc_file = NamedTempFile::new().unwrap();
        writeln!(netrc_file, "machine pypi.example.com").unwrap();
        writeln!(netrc_file, "  login testuser").unwrap();
        writeln!(netrc_file, "  password testpass").unwrap();

        let netrc_path = netrc_file.path().to_path_buf();

        let creds = read_netrc_credentials_from_path(&netrc_path, "pypi.example.com");
        assert!(creds.is_some());
        let creds = creds.unwrap();
        assert_eq!(creds.login, "testuser");
        assert_eq!(creds.password, "testpass");
    }

    #[test]
    #[serial]
    fn test_detect_credentials_from_env() {
        // Set UV_INDEX_* credentials
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::set_var("UV_INDEX_USERNAME", "uvuser");
            std::env::set_var("UV_INDEX_PASSWORD", "uvpass");
        }

        let creds = PyPiRegistry::detect_credentials("https://pypi.example.com/simple");
        assert!(creds.is_some());
        let creds = creds.unwrap();
        assert_eq!(creds.username, "uvuser");
        assert_eq!(creds.password, "uvpass");

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_INDEX_USERNAME");
            std::env::remove_var("UV_INDEX_PASSWORD");
        }
    }

    #[test]
    #[serial]
    fn test_detect_bearer_token_uv() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::set_var("UV_INDEX_TOKEN", "test-token-123");
            std::env::remove_var("PIP_INDEX_TOKEN");
            std::env::remove_var("PYPI_TOKEN");
        }

        let token = PyPiRegistry::detect_bearer_token();
        assert!(token.is_some());
        assert_eq!(token.unwrap(), "test-token-123");

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_INDEX_TOKEN");
        }
    }

    #[test]
    #[serial]
    fn test_detect_bearer_token_pip() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::remove_var("UV_INDEX_TOKEN");
            std::env::set_var("PIP_INDEX_TOKEN", "pip-token-456");
            std::env::remove_var("PYPI_TOKEN");
        }

        let token = PyPiRegistry::detect_bearer_token();
        assert!(token.is_some());
        assert_eq!(token.unwrap(), "pip-token-456");

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("PIP_INDEX_TOKEN");
        }
    }

    #[test]
    #[serial]
    fn test_detect_bearer_token_pypi() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::remove_var("UV_INDEX_TOKEN");
            std::env::remove_var("PIP_INDEX_TOKEN");
            std::env::set_var("PYPI_TOKEN", "pypi-token-789");
        }

        let token = PyPiRegistry::detect_bearer_token();
        assert!(token.is_some());
        assert_eq!(token.unwrap(), "pypi-token-789");

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("PYPI_TOKEN");
        }
    }

    #[test]
    #[serial]
    fn test_detect_bearer_token_none() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::remove_var("UV_INDEX_TOKEN");
            std::env::remove_var("PIP_INDEX_TOKEN");
            std::env::remove_var("PYPI_TOKEN");
            std::env::remove_var("POETRY_PYPI_TOKEN_PYPI");
            std::env::remove_var("POETRY_HTTP_BASIC_PYPI_PASSWORD");
        }

        let token = PyPiRegistry::detect_bearer_token();
        assert!(token.is_none());
    }

    #[test]
    #[serial]
    fn test_detect_auth_prefers_bearer() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            // Set both bearer token and basic auth
            std::env::set_var("UV_INDEX_TOKEN", "bearer-token");
            std::env::set_var("UV_INDEX_USERNAME", "username");
            std::env::set_var("UV_INDEX_PASSWORD", "password");
        }

        let auth = PyPiRegistry::detect_auth("https://pypi.example.com");
        assert!(matches!(auth, Some(PyPiAuth::Bearer(_))));

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_INDEX_TOKEN");
            std::env::remove_var("UV_INDEX_USERNAME");
            std::env::remove_var("UV_INDEX_PASSWORD");
        }
    }

    #[test]
    #[serial]
    fn test_detect_auth_falls_back_to_basic() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            // No bearer token, only basic auth
            std::env::remove_var("UV_INDEX_TOKEN");
            std::env::remove_var("PIP_INDEX_TOKEN");
            std::env::remove_var("PYPI_TOKEN");
            std::env::set_var("UV_INDEX_USERNAME", "username");
            std::env::set_var("UV_INDEX_PASSWORD", "password");
        }

        let auth = PyPiRegistry::detect_auth("https://pypi.example.com");
        assert!(matches!(auth, Some(PyPiAuth::Basic(_))));

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_INDEX_USERNAME");
            std::env::remove_var("UV_INDEX_PASSWORD");
        }
    }

    #[test]
    fn test_registry_with_bearer_token() {
        // Just verify that the registry can be created with a bearer token
        let _registry = PyPiRegistry::with_index_url_and_bearer_token(
            "https://pypi.example.com".to_string(),
            "test-token".to_string(),
        );
        // The token is used to set default headers in the client
    }

    #[test]
    fn test_registry_with_credentials() {
        let creds = PyPiCredentials {
            username: "testuser".to_string(),
            password: "testpass".to_string(),
        };
        // Just verify that the registry can be created with credentials
        let _registry = PyPiRegistry::with_index_url_and_credentials(
            "https://pypi.example.com/simple".to_string(),
            Some(creds),
        );
        // The credentials are used to set default headers in the client,
        // we can't easily verify them without making a request
    }

    #[test]
    fn test_from_url_with_embedded_credentials() {
        // URL with embedded credentials - /simple suffix stripped
        let registry = PyPiRegistry::from_url("https://user:pass@pypi.example.com/simple");
        // The URL should be cleaned (credentials removed) and normalized
        assert_eq!(registry.index_url(), "https://pypi.example.com");
    }

    #[test]
    fn test_from_url_without_credentials() {
        // URL without credentials - /simple suffix stripped
        let registry = PyPiRegistry::from_url("https://pypi.example.com/simple");
        assert_eq!(registry.index_url(), "https://pypi.example.com");
    }

    #[test]
    fn test_from_url_strips_trailing_slash() {
        let registry = PyPiRegistry::from_url("https://pypi.example.com/simple/");
        assert_eq!(registry.index_url(), "https://pypi.example.com");
    }

    #[test]
    fn test_from_url_already_json_api() {
        // URL already in JSON API format should not be changed
        let registry = PyPiRegistry::from_url("https://pypi.example.com/pypi");
        assert_eq!(registry.index_url(), "https://pypi.example.com/pypi");
    }

    #[test]
    fn test_from_url_nexus_style() {
        // Nexus Repository Manager style URL
        let registry =
            PyPiRegistry::from_url("https://nexus.example.com/repository/pypi-private/simple");
        assert_eq!(
            registry.index_url(),
            "https://nexus.example.com/repository/pypi-private"
        );
    }

    #[test]
    fn test_normalize_index_url() {
        // Simple API -> strips /simple suffix
        assert_eq!(
            PyPiRegistry::normalize_index_url("https://example.com/simple"),
            "https://example.com"
        );
        assert_eq!(
            PyPiRegistry::normalize_index_url("https://example.com/simple/"),
            "https://example.com"
        );
        // Nexus-style path
        assert_eq!(
            PyPiRegistry::normalize_index_url("https://nexus.example.com/repository/pypi/simple"),
            "https://nexus.example.com/repository/pypi"
        );
        // Already without /simple - unchanged
        assert_eq!(
            PyPiRegistry::normalize_index_url("https://example.com/pypi"),
            "https://example.com/pypi"
        );
        // Other paths - unchanged
        assert_eq!(
            PyPiRegistry::normalize_index_url("https://example.com/custom"),
            "https://example.com/custom"
        );
    }

    // Tests for extra index URLs functionality

    fn extra_urls() -> Vec<String> {
        PyPiRegistry::detect_extra_indexes()
            .into_iter()
            .map(|index| index.url)
            .collect()
    }

    #[test]
    #[serial]
    fn test_detect_extra_index_urls_empty() {
        // Ensure env vars are unset
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::remove_var("UV_EXTRA_INDEX_URL");
            std::env::remove_var("PIP_EXTRA_INDEX_URL");
        }

        let urls = extra_urls();
        assert!(urls.is_empty());
    }

    #[test]
    #[serial]
    fn test_detect_extra_index_urls_single() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::set_var("UV_EXTRA_INDEX_URL", "https://extra1.pypi.org/simple");
            std::env::remove_var("PIP_EXTRA_INDEX_URL");
        }

        let urls = extra_urls();
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0], "https://extra1.pypi.org/simple");

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_EXTRA_INDEX_URL");
        }
    }

    #[test]
    #[serial]
    fn test_detect_extra_index_urls_space_separated() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::set_var(
                "UV_EXTRA_INDEX_URL",
                "https://extra1.pypi.org/simple https://extra2.pypi.org/simple",
            );
            std::env::remove_var("PIP_EXTRA_INDEX_URL");
        }

        let urls = extra_urls();
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0], "https://extra1.pypi.org/simple");
        assert_eq!(urls[1], "https://extra2.pypi.org/simple");

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_EXTRA_INDEX_URL");
        }
    }

    #[test]
    #[serial]
    fn test_detect_extra_index_urls_newline_separated() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::set_var(
                "PIP_EXTRA_INDEX_URL",
                "https://extra1.pypi.org/simple\nhttps://extra2.pypi.org/simple",
            );
            std::env::remove_var("UV_EXTRA_INDEX_URL");
        }

        let urls = extra_urls();
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0], "https://extra1.pypi.org/simple");
        assert_eq!(urls[1], "https://extra2.pypi.org/simple");

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("PIP_EXTRA_INDEX_URL");
        }
    }

    #[test]
    #[serial]
    fn test_detect_extra_index_urls_combined() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::set_var("UV_EXTRA_INDEX_URL", "https://uv-extra.pypi.org/simple");
            std::env::set_var("PIP_EXTRA_INDEX_URL", "https://pip-extra.pypi.org/simple");
        }

        let urls = extra_urls();
        assert_eq!(urls.len(), 2);
        assert!(urls.contains(&"https://uv-extra.pypi.org/simple".to_string()));
        assert!(urls.contains(&"https://pip-extra.pypi.org/simple".to_string()));

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_EXTRA_INDEX_URL");
            std::env::remove_var("PIP_EXTRA_INDEX_URL");
        }
    }

    #[test]
    #[serial]
    fn test_detect_extra_index_urls_trims_whitespace() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::set_var(
                "UV_EXTRA_INDEX_URL",
                "  https://extra1.pypi.org/simple  \n  https://extra2.pypi.org/simple  ",
            );
            std::env::remove_var("PIP_EXTRA_INDEX_URL");
        }

        let urls = extra_urls();
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0], "https://extra1.pypi.org/simple");
        assert_eq!(urls[1], "https://extra2.pypi.org/simple");

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_EXTRA_INDEX_URL");
        }
    }

    /// uv's current names for its indexes: `UV_DEFAULT_INDEX` replaces
    /// `UV_INDEX_URL`, and `UV_INDEX` replaces `UV_EXTRA_INDEX_URL` with
    /// entries that may carry a `name=` prefix. A project configured only
    /// through them was checked against pypi.org instead of its own index.
    #[test]
    #[serial]
    fn uv_default_index_and_index_variables_are_read() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            for var in [
                "UV_INDEX_URL",
                "PIP_INDEX_URL",
                "PYTHON_INDEX_URL",
                "UV_EXTRA_INDEX_URL",
                "PIP_EXTRA_INDEX_URL",
            ] {
                std::env::remove_var(var);
            }
            std::env::set_var("UV_DEFAULT_INDEX", "https://default.example/simple");
            std::env::set_var(
                "UV_INDEX",
                "internal=https://internal.example/simple https://plain.example/simple?a=b",
            );
        }

        let primary = PyPiRegistry::detect_default_index();
        let extras = extra_urls();

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_DEFAULT_INDEX");
            std::env::remove_var("UV_INDEX");
        }

        assert_eq!(
            primary.map(|index| index.url).as_deref(),
            Some("https://default.example/simple")
        );
        assert_eq!(
            extras,
            vec![
                "https://internal.example/simple".to_string(),
                "https://plain.example/simple?a=b".to_string(),
            ]
        );
    }

    /// `UV_DEFAULT_INDEX` is the name uv reads first, so it answers over the
    /// deprecated `UV_INDEX_URL` when both are set.
    #[test]
    #[serial]
    fn uv_default_index_wins_over_the_deprecated_index_url() {
        // SAFETY: Test runs in isolation with #[serial]
        unsafe {
            std::env::set_var("UV_INDEX_URL", "https://old.example/simple");
            std::env::set_var("UV_DEFAULT_INDEX", "https://default.example/simple");
        }

        let primary = PyPiRegistry::detect_default_index();

        // SAFETY: Cleanup
        unsafe {
            std::env::remove_var("UV_INDEX_URL");
            std::env::remove_var("UV_DEFAULT_INDEX");
        }

        assert_eq!(
            primary.map(|index| index.url).as_deref(),
            Some("https://default.example/simple")
        );
    }

    // Tests for MultiPyPiRegistry

    #[test]
    fn test_multi_registry_from_primary_and_extras() {
        let primary = PyPiRegistry::new();
        let extras = vec![
            "https://extra1.pypi.org/simple".to_string(),
            "https://extra2.pypi.org/simple".to_string(),
        ];

        let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
        assert_eq!(multi.registries().len(), 3); // 1 primary + 2 extras
    }

    #[test]
    fn test_multi_registry_no_extras() {
        let primary = PyPiRegistry::new();
        let extras: Vec<String> = vec![];

        let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
        assert_eq!(multi.registries().len(), 1); // Just the primary
    }

    #[test]
    fn test_multi_registry_name() {
        let primary = PyPiRegistry::new();
        let multi = MultiPyPiRegistry::from_primary_and_extras(primary, vec![]);
        assert_eq!(multi.name(), "pypi");
    }

    mod multi_registry_integration {
        use super::*;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        #[tokio::test]
        async fn test_multi_registry_first_match_returns_primary() {
            let mock_server1 = MockServer::start().await;

            // Simple API returns 404 (fallback to JSON API)
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server1)
                .await;

            // Server 1 (primary) has version 1.0.0
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(r#"{"releases": {"1.0.0": [{"yanked": false}]}}"#),
                )
                .expect(1) // Should be called exactly once
                .mount(&mock_server1)
                .await;

            // Extra index URL that won't be queried (first-match stops at primary)
            let primary = PyPiRegistry::with_index_url(mock_server1.uri());
            let extras = vec!["https://unused-extra.example.com/simple".to_string()];

            let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
            let version = multi.get_latest_version("testpkg").await.unwrap();

            // First-match: returns primary's version, extra not queried
            assert_eq!(version, "1.0.0");
        }

        #[tokio::test]
        async fn test_multi_registry_falls_back_on_failure() {
            let mock_server1 = MockServer::start().await;
            let mock_server2 = MockServer::start().await;

            // Server 1 (primary): Simple API returns 404
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server1)
                .await;

            // Server 1 (primary): JSON API also returns 404 (package not found)
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(404))
                .expect(1) // Primary is tried first
                .mount(&mock_server1)
                .await;

            // Server 2 (extra): Simple API returns 404
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server2)
                .await;

            // Server 2 (extra): JSON API has version 1.5.0
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(r#"{"releases": {"1.5.0": [{"yanked": false}]}}"#),
                )
                .expect(1) // Falls back to extra when primary fails
                .mount(&mock_server2)
                .await;

            let primary = PyPiRegistry::with_index_url(mock_server1.uri());
            let extras = vec![mock_server2.uri()];

            let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
            let version = multi.get_latest_version("testpkg").await.unwrap();

            // First-match with fallback: returns extra's version when primary fails
            assert_eq!(version, "1.5.0");
        }

        #[tokio::test]
        async fn test_multi_registry_all_fail_returns_error() {
            let mock_server1 = MockServer::start().await;
            let mock_server2 = MockServer::start().await;

            // Both servers: Simple API returns 404, JSON API also returns 404
            for server in [&mock_server1, &mock_server2] {
                Mock::given(method("GET"))
                    .and(path("/simple/testpkg/"))
                    .respond_with(ResponseTemplate::new(404))
                    .mount(server)
                    .await;

                Mock::given(method("GET"))
                    .and(path("/pypi/testpkg/json"))
                    .respond_with(ResponseTemplate::new(404))
                    .mount(server)
                    .await;
            }

            let primary = PyPiRegistry::with_index_url(mock_server1.uri());
            let extras = vec![mock_server2.uri()];

            let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
            let result = multi.get_latest_version("testpkg").await;

            assert!(result.is_err());
        }

        #[tokio::test]
        async fn test_multi_registry_empty_fails() {
            let multi = MultiPyPiRegistry::new(vec![]);
            let result = multi.get_latest_version("testpkg").await;

            assert!(result.is_err());
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("No registries configured")
            );
        }

        #[tokio::test]
        async fn test_multi_registry_prereleases_first_match() {
            let mock_server1 = MockServer::start().await;

            // Simple API returns 404 (fallback to JSON API)
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server1)
                .await;

            // Server 1 (primary) has prerelease version
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(r#"{"releases": {"2.0.0a1": [{"yanked": false}]}}"#),
                )
                .expect(1)
                .mount(&mock_server1)
                .await;

            let primary = PyPiRegistry::with_index_url(mock_server1.uri());
            let extras = vec!["https://unused-extra.example.com/simple".to_string()];

            let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
            let version = multi
                .get_latest_version_including_prereleases("testpkg")
                .await
                .unwrap();

            assert_eq!(version, "2.0.0a1");
        }

        #[tokio::test]
        async fn test_multi_registry_prereleases_fallback() {
            let mock_server1 = MockServer::start().await;
            let mock_server2 = MockServer::start().await;

            // Server 1 (primary): Simple API returns 404
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server1)
                .await;

            // Server 1 (primary): JSON API returns 404
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(404))
                .expect(1)
                .mount(&mock_server1)
                .await;

            // Server 2 (extra): Simple API returns 404
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server2)
                .await;

            // Server 2 (extra): JSON API has prerelease version
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(r#"{"releases": {"3.0.0b2": [{"yanked": false}]}}"#),
                )
                .expect(1)
                .mount(&mock_server2)
                .await;

            let primary = PyPiRegistry::with_index_url(mock_server1.uri());
            let extras = vec![mock_server2.uri()];

            let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
            let version = multi
                .get_latest_version_including_prereleases("testpkg")
                .await
                .unwrap();

            assert_eq!(version, "3.0.0b2");
        }

        #[tokio::test]
        async fn test_multi_registry_matching_first_match() {
            let mock_server1 = MockServer::start().await;

            // Simple API returns 404 (fallback to JSON API)
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server1)
                .await;

            // Server 1 (primary) has versions 1.0.0 and 2.0.0
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(200).set_body_string(
                    r#"{"releases": {"1.0.0": [{"yanked": false}], "2.0.0": [{"yanked": false}]}}"#,
                ))
                .expect(1)
                .mount(&mock_server1)
                .await;

            let primary = PyPiRegistry::with_index_url(mock_server1.uri());
            let extras = vec!["https://unused-extra.example.com/simple".to_string()];

            let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
            let version = multi
                .get_latest_version_matching("testpkg", ">=1.0.0,<2.0.0")
                .await
                .unwrap();

            assert_eq!(version, "1.0.0");
        }

        #[tokio::test]
        async fn test_multi_registry_matching_fallback() {
            let mock_server1 = MockServer::start().await;
            let mock_server2 = MockServer::start().await;

            // Server 1 (primary): Simple API returns 404
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server1)
                .await;

            // Server 1 (primary): JSON API returns 404
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(404))
                .expect(1)
                .mount(&mock_server1)
                .await;

            // Server 2 (extra): Simple API returns 404
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock_server2)
                .await;

            // Server 2 (extra): JSON API has version that matches constraint
            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(200).set_body_string(
                    r#"{"releases": {"1.5.0": [{"yanked": false}], "3.0.0": [{"yanked": false}]}}"#,
                ))
                .expect(1)
                .mount(&mock_server2)
                .await;

            let primary = PyPiRegistry::with_index_url(mock_server1.uri());
            let extras = vec![mock_server2.uri()];

            let multi = MultiPyPiRegistry::from_primary_and_extras(primary, extras);
            let version = multi
                .get_latest_version_matching("testpkg", ">=1.0.0,<2.0.0")
                .await
                .unwrap();

            assert_eq!(version, "1.5.0");
        }

        /// The cooldown layer reads an empty version list as "this index holds
        /// no publish dates" and says so to the user. A later index answering
        /// empty must not erase the earlier failure, or a rate-limited PyPI
        /// behind a private index reports as a registry that cannot do cooldown.
        #[tokio::test]
        async fn a_failed_index_is_reported_even_when_a_later_index_answers_empty() {
            let failing = MockServer::start().await;
            let empty = MockServer::start().await;

            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(403))
                .expect(1)
                .mount(&failing)
                .await;

            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(404))
                .expect(1)
                .mount(&empty)
                .await;

            let multi = MultiPyPiRegistry::from_primary_and_extras(
                PyPiRegistry::with_index_url(failing.uri()),
                vec![empty.uri()],
            );

            let error = multi
                .list_versions("testpkg")
                .await
                .expect_err("a failed index must not be reported as an empty version list");
            assert!(
                error.to_string().contains("testpkg"),
                "the index's error must survive, got: {error}"
            );
        }

        /// An index answers empty only for a 404, which is "this package is not
        /// here" and says nothing about publish dates: an index that has the
        /// package but no upload timestamps answers with those versions and no
        /// dates on them. So an earlier empty must not suppress a later index's
        /// failure - no index that holds the package ever answered, which is the
        /// failure this reports rather than a registry that cannot do cooldown.
        #[tokio::test]
        async fn an_index_without_the_package_does_not_mask_a_later_failure() {
            let absent = MockServer::start().await;
            let failing = MockServer::start().await;

            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(404))
                .expect(1)
                .mount(&absent)
                .await;

            Mock::given(method("GET"))
                .and(path("/pypi/testpkg/json"))
                .respond_with(ResponseTemplate::new(403))
                .expect(1)
                .mount(&failing)
                .await;

            let multi = MultiPyPiRegistry::from_primary_and_extras(
                PyPiRegistry::with_index_url(absent.uri()),
                vec![failing.uri()],
            );

            multi
                .list_versions("testpkg")
                .await
                .expect_err("an earlier 404 is not an answer about publish dates");
        }

        /// Every index answering "no dates for this package" is an answer, so
        /// the set of them is still the empty list and not an error.
        #[tokio::test]
        async fn every_index_answering_empty_is_an_empty_answer() {
            let first = MockServer::start().await;
            let second = MockServer::start().await;

            for server in [&first, &second] {
                Mock::given(method("GET"))
                    .and(path("/pypi/testpkg/json"))
                    .respond_with(ResponseTemplate::new(404))
                    .expect(1)
                    .mount(server)
                    .await;
            }

            let multi = MultiPyPiRegistry::from_primary_and_extras(
                PyPiRegistry::with_index_url(first.uri()),
                vec![second.uri()],
            );

            assert!(
                multi.list_versions("testpkg").await.unwrap().is_empty(),
                "indexes that answer empty produce an empty answer, not an error"
            );
        }

        #[tokio::test]
        async fn test_pep691_json_format() {
            let mock_server = MockServer::start().await;

            // Server responds with PEP 691 JSON format
            // Use set_body_raw to properly set Content-Type (insert_header doesn't work after set_body_string)
            let json_body = r#"{"files": [{"filename": "testpkg-1.0.0.tar.gz", "yanked": false}, {"filename": "testpkg-2.0.0.tar.gz", "yanked": false}]}"#;
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(json_body.as_bytes(), "application/vnd.pypi.simple.v1+json"),
                )
                .expect(1)
                .mount(&mock_server)
                .await;

            let registry = PyPiRegistry::with_index_url(mock_server.uri());
            let version = registry.get_latest_version("testpkg").await.unwrap();

            assert_eq!(version, "2.0.0");
        }

        #[tokio::test]
        async fn test_pep691_json_skips_yanked() {
            let mock_server = MockServer::start().await;

            // Server responds with PEP 691 JSON format including yanked versions
            let json_body = r#"{"files": [{"filename": "testpkg-1.0.0.tar.gz", "yanked": false}, {"filename": "testpkg-2.0.0.tar.gz", "yanked": true}]}"#;
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(json_body.as_bytes(), "application/vnd.pypi.simple.v1+json"),
                )
                .expect(1)
                .mount(&mock_server)
                .await;

            let registry = PyPiRegistry::with_index_url(mock_server.uri());
            let version = registry.get_latest_version("testpkg").await.unwrap();

            // Should return 1.0.0 since 2.0.0 is yanked
            assert_eq!(version, "1.0.0");
        }

        #[tokio::test]
        async fn test_simple_api_html_fallback() {
            let mock_server = MockServer::start().await;

            // Server responds with HTML (no PEP 691 support)
            let html = r#"<!DOCTYPE html>
<html>
<body>
<a href="testpkg-1.0.0.tar.gz">testpkg-1.0.0.tar.gz</a>
<a href="testpkg-2.0.0.tar.gz">testpkg-2.0.0.tar.gz</a>
</body>
</html>"#;
            Mock::given(method("GET"))
                .and(path("/simple/testpkg/"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(html.as_bytes(), "text/html"))
                .expect(1)
                .mount(&mock_server)
                .await;

            let registry = PyPiRegistry::with_index_url(mock_server.uri());
            let version = registry.get_latest_version("testpkg").await.unwrap();

            assert_eq!(version, "2.0.0");
        }
    }

    #[tokio::test]
    async fn test_pypi_list_versions_returns_publish_dates() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/pypi/requests/json"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
              "releases": {
                "2.31.0": [{"yanked": false, "upload_time_iso_8601": "2024-05-20T10:00:00.000000Z"}],
                "2.30.0": [{"yanked": false, "upload_time_iso_8601": "2024-01-15T10:00:00.000000Z"}],
                "1.0.0": [{"yanked": true, "upload_time_iso_8601": "2020-01-01T10:00:00.000000Z"}]
              }
            }"#,
            ))
            .mount(&mock_server)
            .await;

        let registry = PyPiRegistry::with_index_url(mock_server.uri());
        let versions = registry.list_versions("requests").await.unwrap();

        assert_eq!(
            versions.len(),
            3,
            "should include yanked versions so caller can filter"
        );
        let v_2_31 = versions.iter().find(|v| v.version == "2.31.0").unwrap();
        assert!(v_2_31.published_at.is_some());
        assert!(!v_2_31.yanked);

        let v_1_0 = versions.iter().find(|v| v.version == "1.0.0").unwrap();
        assert!(v_1_0.yanked);
    }

    /// Mounts `/simple/requests/` answering `files` as PEP 691 JSON.
    async fn simple_page(server: &wiremock::MockServer, files: serde_json::Value) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("GET"))
            .and(path("/simple/requests/"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                serde_json::json!({"files": files}).to_string(),
                "application/vnd.pypi.simple.v1+json",
            ))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn upload_times_come_from_the_simple_api_without_a_dated_legacy_api() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let undated = r#"{"releases": {"2.31.0": [{"yanked": false}]}}"#;
        for legacy in [
            ResponseTemplate::new(404),
            ResponseTemplate::new(405),
            ResponseTemplate::new(200).set_body_string(undated),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/pypi/requests/json"))
                .respond_with(legacy)
                .mount(&server)
                .await;
            simple_page(
                &server,
                serde_json::json!([
                    {"filename": "requests-2.31.0.tar.gz", "upload-time": "2024-05-21T10:00:00Z"},
                    {"filename": "requests-2.31.0-py3-none-any.whl", "yanked": "broken",
                     "upload-time": "2024-05-20T10:00:00.123456Z"},
                    {"filename": "requests-2.30.0.tar.gz", "yanked": true,
                     "upload-time": "2024-01-15T10:00:00Z"},
                    {"filename": "requests-3.0.0rc1.tar.gz"}
                ]),
            )
            .await;

            let registry = PyPiRegistry::with_index_url(server.uri());
            let mut versions = registry.list_versions("requests").await.unwrap();
            versions.sort_by(|a, b| a.version.cmp(&b.version));
            let seen: Vec<_> = versions
                .iter()
                .map(|v| {
                    (
                        v.version.as_str(),
                        v.published_at.map(|t| t.date_naive().to_string()),
                        v.yanked,
                        v.prerelease,
                    )
                })
                .collect();
            assert_eq!(
                seen,
                vec![
                    ("2.30.0", Some("2024-01-15".to_string()), true, false),
                    ("2.31.0", Some("2024-05-20".to_string()), false, false),
                    ("3.0.0rc1", None, false, true),
                ]
            );
        }
    }

    /// An index that has the package but dates nothing stays out of the way of
    /// a later index that does.
    #[tokio::test]
    async fn an_undated_simple_page_leaves_the_dates_to_the_next_index() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mirror = MockServer::start().await;
        simple_page(
            &mirror,
            serde_json::json!([{"filename": "requests-2.31.0.tar.gz"}]),
        )
        .await;
        let dated = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pypi/requests/json"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"releases": {"2.31.0": [{"upload_time_iso_8601": "2024-05-20T10:00:00Z"}]}}"#,
            ))
            .mount(&dated)
            .await;
        let multi = MultiPyPiRegistry::from_primary_and_extras(
            PyPiRegistry::with_index_url(mirror.uri()),
            vec![dated.uri()],
        );
        let versions = multi.list_versions("requests").await.unwrap();
        assert!(versions[0].published_at.is_some(), "{versions:?}");
    }

    #[tokio::test]
    async fn an_unreadable_simple_page_is_not_an_answer_about_upload_times() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/simple/requests/"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        PyPiRegistry::with_index_url(server.uri())
            .list_versions("requests")
            .await
            .expect_err("the index refused the question");
    }

    #[test]
    fn publish_date_sources_name_every_index_without_credentials() {
        let multi = MultiPyPiRegistry::from_primary_and_extras(
            PyPiRegistry::with_index_url(
                "https://user:secret@one.example/api/pypi/main?token=secret".to_string(),
            ),
            vec!["https://user:secret@two.example/simple".to_string()],
        );
        assert_eq!(
            multi.publish_date_sources("requests"),
            ["https://one.example/api/pypi/main", "https://two.example"]
        );
    }

    #[tokio::test]
    async fn a_pypi_release_with_no_files_left_is_not_a_candidate() {
        // PyPI keeps a release's version key after its files are deleted:
        // requests 2.15.0 lists `[]`, and nothing installs from it.
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pypi/requests/json"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
              "releases": {
                "2.15.0": [],
                "2.15.1": [{"yanked": false, "upload_time_iso_8601": "2017-06-08T10:00:00.000000Z"}]
              }
            }"#,
            ))
            .mount(&mock_server)
            .await;

        let registry = PyPiRegistry::with_index_url(mock_server.uri());
        let versions = registry.list_versions("requests").await.unwrap();

        let emptied = versions.iter().find(|v| v.version == "2.15.0").unwrap();
        assert!(emptied.yanked, "a release with no files installs nothing");
        let live = versions.iter().find(|v| v.version == "2.15.1").unwrap();
        assert!(!live.yanked);
    }

    #[tokio::test]
    async fn test_pypi_list_versions_retries_on_rate_limit() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        let call_count = Arc::new(AtomicUsize::new(0));
        let call_count_clone = call_count.clone();

        // First call is rate limited, second succeeds. Before delegating to
        // the shared get_with_retry_and_headers, this registry's own retry
        // loop treated 429 as an ordinary non-retryable 4xx and returned it
        // immediately instead of backing off and trying again.
        Mock::given(method("GET"))
            .and(path("/pypi/requests/json"))
            .respond_with(move |_: &wiremock::Request| {
                let count = call_count_clone.fetch_add(1, Ordering::SeqCst);
                if count == 0 {
                    ResponseTemplate::new(429)
                } else {
                    ResponseTemplate::new(200).set_body_string(
                        r#"{
                          "releases": {
                            "2.31.0": [{"yanked": false, "upload_time_iso_8601": "2024-05-20T10:00:00.000000Z"}]
                          }
                        }"#,
                    )
                }
            })
            .expect(2)
            .mount(&mock_server)
            .await;

        let registry = PyPiRegistry::with_index_url(mock_server.uri());
        let versions = registry.list_versions("requests").await.unwrap();

        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].version, "2.31.0");
    }
}
