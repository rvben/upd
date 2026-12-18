//! Mock registry for testing updaters without network calls.

use super::{RefNotFound, Registry, ResolvedGitTag, TagsAtCommit, VersionMeta};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};

/// A mock registry that returns pre-configured versions for testing.
pub struct MockRegistry {
    /// Map of package name to (stable_version, prerelease_version)
    versions: HashMap<String, (String, Option<String>)>,
    /// Map of package name + constraints to version
    constrained_versions: HashMap<(String, String), String>,
    /// Map of package name + dist-tag to the version it names
    dist_tags: HashMap<(String, String), String>,
    /// Map of package name to full version metadata entries
    version_metas: HashMap<String, Vec<VersionMeta>>,
    /// Map of package name to the ref names a consumer could pin to
    ref_names: HashMap<String, Vec<String>>,
    /// Packages whose ref-name listing fails rather than answering
    unavailable_ref_names: HashSet<String>,
    /// Packages whose version listing fails rather than answering
    unavailable_versions: HashSet<String>,
    /// Map of package name + ref to its immutable commit SHA
    resolved_refs: HashMap<(String, String), String>,
    tag_objects: HashMap<(String, String), String>,
    /// Refs whose lookup fails without answering whether they exist
    unavailable_refs: HashSet<(String, String)>,
    /// Commits whose tag lookup fails without answering which tags name them
    unavailable_commit_tags: HashSet<(String, String)>,
    /// Packages whose registry has no tag concept at all
    without_tag_concept: HashSet<String>,
    /// Map of package + ref + path to the file's bytes at that ref
    repo_files: HashMap<(String, String, String), Vec<u8>>,
    /// Map of package + tag + asset name to the release asset's bytes
    release_assets: HashMap<(String, String, String), Vec<u8>>,
    release_digests: HashMap<(String, String, String), String>,
    /// Registry name
    name: &'static str,
}

impl MockRegistry {
    /// Create a new mock registry with the given name.
    pub fn new(name: &'static str) -> Self {
        Self {
            versions: HashMap::new(),
            constrained_versions: HashMap::new(),
            dist_tags: HashMap::new(),
            version_metas: HashMap::new(),
            ref_names: HashMap::new(),
            unavailable_ref_names: HashSet::new(),
            unavailable_versions: HashSet::new(),
            resolved_refs: HashMap::new(),
            tag_objects: HashMap::new(),
            unavailable_refs: HashSet::new(),
            unavailable_commit_tags: HashSet::new(),
            without_tag_concept: HashSet::new(),
            repo_files: HashMap::new(),
            release_assets: HashMap::new(),
            release_digests: HashMap::new(),
            name,
        }
    }

    pub fn with_release_digest(
        mut self,
        package: &str,
        tag: &str,
        asset: &str,
        digest: &str,
    ) -> Self {
        self.release_digests
            .insert((package.into(), tag.into(), asset.into()), digest.into());
        self
    }

    /// Add a package with its latest stable version.
    pub fn with_version(mut self, package: &str, version: &str) -> Self {
        self.versions
            .insert(package.to_string(), (version.to_string(), None));
        self
    }

    /// Declare the version a dist-tag names.
    pub fn with_dist_tag(mut self, package: &str, tag: &str, version: &str) -> Self {
        self.dist_tags
            .insert((package.to_string(), tag.to_string()), version.to_string());
        self
    }

    /// Declare the ref names a package publishes, as `list_ref_names` reports
    /// them. Used to model a repo that ships `v4.1.2` without a floating `v4`.
    pub fn with_ref_names(mut self, package: &str, refs: &[&str]) -> Self {
        self.ref_names.insert(
            package.to_string(),
            refs.iter().map(|r| r.to_string()).collect(),
        );
        self
    }

    /// Declare a package whose ref-name listing fails without answering whether
    /// the repo publishes any refs, as a rate limit or an outage does. A package
    /// with no declared ref names answers with an empty list instead, which is
    /// the registry saying it has no ref concept.
    pub fn with_unavailable_ref_names(mut self, package: &str) -> Self {
        self.unavailable_ref_names.insert(package.to_string());
        self
    }

    /// Declare a package whose version listing fails without answering which
    /// versions exist or when they were published, as a rate limit or an outage
    /// does. A package with no declared metadata answers with an empty list
    /// instead, which is the registry saying it publishes no dates.
    pub fn with_unavailable_versions(mut self, package: &str) -> Self {
        self.unavailable_versions.insert(package.to_string());
        self
    }

    /// Declare the commit SHA a Git ref resolves to.
    pub fn with_resolved_ref(mut self, package: &str, reference: &str, commit_sha: &str) -> Self {
        self.resolved_refs.insert(
            (package.to_string(), reference.to_string()),
            commit_sha.to_string(),
        );
        self
    }

    pub fn with_tag_object(mut self, package: &str, tag: &str, object: &str) -> Self {
        self.tag_objects
            .insert((package.into(), tag.into()), object.into());
        self
    }

    /// Declare a ref whose lookup fails without saying whether it exists, as a
    /// rate limit or an outage does. An undeclared ref is reported missing
    /// instead, which is the registry answering the question.
    pub fn with_unavailable_ref(mut self, package: &str, reference: &str) -> Self {
        self.unavailable_refs
            .insert((package.to_string(), reference.to_string()));
        self
    }

    /// Declare a commit whose tag lookup fails without saying which tags name
    /// it, as a rate limit or an outage does. A commit with no declared refs is
    /// reported as tagged by nothing instead, which is the registry answering
    /// the question.
    pub fn with_unavailable_commit_tags(mut self, package: &str, commit: &str) -> Self {
        self.unavailable_commit_tags
            .insert((package.to_string(), commit.to_string()));
        self
    }

    /// Declare a package whose registry has no tag concept, so a commit lookup
    /// teaches the caller nothing rather than reporting the commit untagged.
    pub fn without_tag_concept(mut self, package: &str) -> Self {
        self.without_tag_concept.insert(package.to_string());
        self
    }

    /// Add a package with both stable and pre-release versions.
    pub fn with_prerelease(mut self, package: &str, stable: &str, prerelease: &str) -> Self {
        self.versions.insert(
            package.to_string(),
            (stable.to_string(), Some(prerelease.to_string())),
        );
        self
    }

    /// Add a full version metadata entry for a package.
    pub fn with_version_meta(
        mut self,
        package: &str,
        version: &str,
        published_at: Option<DateTime<Utc>>,
        yanked: bool,
        prerelease: bool,
    ) -> Self {
        self.version_metas
            .entry(package.to_string())
            .or_default()
            .push(VersionMeta {
                version: version.to_string(),
                published_at,
                yanked,
                prerelease,
            });
        self
    }

    /// Add a constrained version result for a package.
    pub fn with_constrained(mut self, package: &str, constraints: &str, version: &str) -> Self {
        self.constrained_versions.insert(
            (package.to_string(), constraints.to_string()),
            version.to_string(),
        );
        self
    }

    /// Declare the bytes of a file at a specific ref, as `repo_file_at_ref`
    /// reports them.
    pub fn with_repo_file(
        mut self,
        package: &str,
        reference: &str,
        path: &str,
        bytes: impl Into<Vec<u8>>,
    ) -> Self {
        self.repo_files.insert(
            (package.to_string(), reference.to_string(), path.to_string()),
            bytes.into(),
        );
        self
    }

    /// Declare the bytes of a release asset, as `release_asset` reports them.
    pub fn with_release_asset(
        mut self,
        package: &str,
        tag: &str,
        asset_name: &str,
        bytes: impl Into<Vec<u8>>,
    ) -> Self {
        self.release_assets.insert(
            (package.to_string(), tag.to_string(), asset_name.to_string()),
            bytes.into(),
        );
        self
    }
}

#[async_trait]
impl Registry for MockRegistry {
    async fn pre_commit_manifest(&self, package: &str, reference: &str) -> Result<String> {
        String::from_utf8(
            self.repo_file_at_ref(package, reference, ".pre-commit-hooks.yaml")
                .await?,
        )
        .map_err(Into::into)
    }

    async fn resolve_git_tag(&self, package: &str, tag: &str) -> Result<ResolvedGitTag> {
        let commit = self.resolve_ref_to_commit(package, tag).await?;
        let object = self
            .tag_objects
            .get(&(package.into(), tag.into()))
            .cloned()
            .unwrap_or_else(|| commit.clone());
        Ok(ResolvedGitTag { object, commit })
    }

    async fn python_releases(&self, package: &str) -> Result<Vec<super::PythonRelease>> {
        // Ordinary mock versions represent files with no interpreter restriction.
        let mut versions = HashSet::new();
        if let Some((stable, prerelease)) = self.versions.get(package) {
            versions.insert(stable.clone());
            versions.extend(prerelease.iter().cloned());
        }
        if let Some(metadata) = self.version_metas.get(package) {
            versions.extend(
                metadata
                    .iter()
                    .filter(|v| !v.yanked)
                    .map(|v| v.version.clone()),
            );
        }
        versions.extend(
            self.constrained_versions
                .iter()
                .filter(|((name, _), _)| name == package)
                .map(|(_, version)| version.clone()),
        );
        if versions.is_empty() {
            return Err(anyhow!("Package not found: {package}"));
        }
        Ok(versions
            .into_iter()
            .map(|version| super::PythonRelease {
                version,
                files: vec![super::PythonArtifact {
                    requires_python: None,
                    uploaded_at: None,
                }],
                index: None,
            })
            .collect())
    }

    async fn get_latest_version(&self, package: &str) -> Result<String> {
        self.versions
            .get(package)
            .map(|(stable, _)| stable.clone())
            .ok_or_else(|| anyhow!("Package not found: {}", package))
    }

    async fn get_latest_version_including_prereleases(&self, package: &str) -> Result<String> {
        self.versions
            .get(package)
            .map(|(stable, prerelease)| prerelease.clone().unwrap_or_else(|| stable.clone()))
            .ok_or_else(|| anyhow!("Package not found: {}", package))
    }

    async fn get_latest_version_matching(
        &self,
        package: &str,
        constraints: &str,
    ) -> Result<String> {
        // Check for explicit constrained version first
        if let Some(version) = self
            .constrained_versions
            .get(&(package.to_string(), constraints.to_string()))
        {
            return Ok(version.clone());
        }

        // Fall back to stable version
        self.get_latest_version(package).await
    }

    async fn get_dist_tag_version(&self, package: &str, tag: &str) -> Result<String> {
        self.dist_tags
            .get(&(package.to_string(), tag.to_string()))
            .cloned()
            .ok_or_else(|| anyhow!("no dist-tag '{tag}'"))
    }

    // Tests explicitly supply publication metadata for this synthetic provider.
    async fn list_versions_for_cooldown(
        &self,
        package: &str,
        _strict: bool,
    ) -> Result<Vec<VersionMeta>> {
        self.list_versions(package).await
    }

    async fn list_versions(&self, package: &str) -> Result<Vec<VersionMeta>> {
        if self.unavailable_versions.contains(package) {
            return Err(anyhow!("Version listing failed: {package}"));
        }
        Ok(self.version_metas.get(package).cloned().unwrap_or_default())
    }

    async fn list_ref_names(&self, package: &str) -> Result<Vec<String>> {
        if self.unavailable_ref_names.contains(package) {
            return Err(anyhow!("Ref listing failed: {package}"));
        }
        Ok(self.ref_names.get(package).cloned().unwrap_or_default())
    }

    async fn resolve_ref_to_commit(&self, package: &str, reference: &str) -> Result<String> {
        let key = (package.to_string(), reference.to_string());
        if self.unavailable_refs.contains(&key) {
            return Err(anyhow!("Ref lookup failed: {package}@{reference}"));
        }
        self.resolved_refs.get(&key).cloned().ok_or_else(|| {
            anyhow!(RefNotFound::new(format!(
                "Ref not found: {package}@{reference}"
            )))
        })
    }

    /// Derived from the declared refs rather than configured separately, so a
    /// fixture cannot state that `v1.2.3` resolves to one commit while claiming
    /// a different set of tags names it. A test that declares the resolution
    /// gets the inverse for free and the two can never drift apart. Likewise a
    /// package whose declared refs include no release answers `NoReleases`.
    async fn tags_at_commit(&self, package: &str, commit: &str) -> Result<TagsAtCommit> {
        if self.without_tag_concept.contains(package) {
            return super::tags_at_commit_unsupported();
        }
        if self
            .unavailable_commit_tags
            .contains(&(package.to_string(), commit.to_string()))
        {
            return Err(anyhow!("Tag lookup failed: {package}@{commit}"));
        }
        let mut tags: Vec<String> = self
            .resolved_refs
            .iter()
            .filter(|((pkg, _), sha)| pkg == package && sha.eq_ignore_ascii_case(commit))
            .map(|((_, reference), _)| reference.clone())
            .collect();
        // A HashMap yields its entries in an arbitrary order, which would make
        // the mock's answer differ between runs and hide an ordering bug in the
        // caller behind an intermittent test.
        tags.sort();
        let publishes_releases = self
            .resolved_refs
            .keys()
            .any(|(pkg, reference)| pkg == package && super::is_release_tag(reference));
        if !publishes_releases {
            return Ok(TagsAtCommit::NoReleases);
        }
        Ok(TagsAtCommit::Known(tags))
    }

    fn name(&self) -> &'static str {
        self.name
    }

    async fn repo_file_at_ref(
        &self,
        package: &str,
        reference: &str,
        path: &str,
    ) -> Result<Vec<u8>> {
        self.repo_files
            .get(&(package.to_string(), reference.to_string(), path.to_string()))
            .cloned()
            .ok_or_else(|| anyhow!("no repo file fixture for {package}@{reference}:{path}"))
    }

    async fn release_asset_metadata(
        &self,
        package: &str,
        tag: &str,
        asset: &str,
    ) -> Result<super::ReleaseAssetMetadata> {
        let key = (package.into(), tag.into(), asset.into());
        let digest = self.release_digests.get(&key).cloned();
        if digest.is_none() && !self.release_assets.contains_key(&key) {
            anyhow::bail!("no release asset fixture for {package}@{tag}:{asset}");
        }
        Ok(super::ReleaseAssetMetadata { sha256: digest })
    }

    async fn release_asset_digest(&self, package: &str, tag: &str, asset: &str) -> Result<String> {
        self.release_digests
            .get(&(package.into(), tag.into(), asset.into()))
            .cloned()
            .ok_or_else(|| anyhow!("no release digest fixture for {package}@{tag}:{asset}"))
    }

    async fn release_asset(&self, package: &str, tag: &str, asset_name: &str) -> Result<Vec<u8>> {
        self.release_assets
            .get(&(package.to_string(), tag.to_string(), asset_name.to_string()))
            .cloned()
            .ok_or_else(|| anyhow!("no release asset fixture for {package}@{tag}:{asset_name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mock_registry_basic() {
        let registry = MockRegistry::new("test")
            .with_version("requests", "2.31.0")
            .with_version("flask", "3.0.0");

        assert_eq!(
            registry.get_latest_version("requests").await.unwrap(),
            "2.31.0"
        );
        assert_eq!(registry.get_latest_version("flask").await.unwrap(), "3.0.0");
        assert!(registry.get_latest_version("nonexistent").await.is_err());
    }

    #[tokio::test]
    async fn test_mock_registry_prerelease() {
        let registry =
            MockRegistry::new("test").with_prerelease("mypackage", "1.0.0", "2.0.0-alpha.1");

        assert_eq!(
            registry.get_latest_version("mypackage").await.unwrap(),
            "1.0.0"
        );
        assert_eq!(
            registry
                .get_latest_version_including_prereleases("mypackage")
                .await
                .unwrap(),
            "2.0.0-alpha.1"
        );
    }

    #[tokio::test]
    async fn test_mock_registry_constrained() {
        let registry = MockRegistry::new("test")
            .with_version("django", "5.0.0")
            .with_constrained("django", ">=3.0,<4", "3.2.23");

        // Without constraints, returns latest
        assert_eq!(
            registry.get_latest_version("django").await.unwrap(),
            "5.0.0"
        );

        // With constraints, returns constrained version
        assert_eq!(
            registry
                .get_latest_version_matching("django", ">=3.0,<4")
                .await
                .unwrap(),
            "3.2.23"
        );
    }

    #[tokio::test]
    async fn test_mock_registry_name() {
        let registry = MockRegistry::new("PyPI");
        assert_eq!(registry.name(), "PyPI");
    }

    #[tokio::test]
    async fn test_mock_registry_list_versions_returns_added_metas() {
        use chrono::TimeZone;
        let published = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();
        let registry = MockRegistry::new("npm")
            .with_version_meta("lodash", "4.17.21", Some(published), false, false)
            .with_version_meta("lodash", "4.17.22", None, true, false);

        let versions = registry.list_versions("lodash").await.unwrap();
        assert_eq!(versions.len(), 2);
        assert!(versions.iter().any(|v| v.version == "4.17.21" && !v.yanked));
        assert!(versions.iter().any(|v| v.version == "4.17.22" && v.yanked));
        assert!(
            versions
                .iter()
                .any(|v| v.version == "4.17.21" && v.published_at == Some(published))
        );
        assert!(
            versions
                .iter()
                .any(|v| v.version == "4.17.22" && v.published_at.is_none())
        );
    }

    #[tokio::test]
    async fn test_mock_registry_list_versions_empty_for_unknown_package() {
        let registry = MockRegistry::new("npm");
        let versions = registry.list_versions("nonexistent").await.unwrap();
        assert!(versions.is_empty());
    }
}
