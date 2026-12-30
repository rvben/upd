//! Lockfile regeneration support
//!
//! After updating manifest files, this module can regenerate lockfiles
//! by invoking the appropriate package manager.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use colored::Colorize;

use crate::cargo_lock::undo_downgrades;
use crate::lockgate::{
    GateReport, GateStatus, RefreshGate, ReleaseAgeGate, condense, native, run_query, uv,
};
use crate::updater::{Lang, specifier_floor};

/// The outcome of attempting to regenerate a single lockfile.
#[derive(Debug)]
pub enum RegenOutcome {
    /// Lockfile was successfully regenerated.
    Ok(LockfileType),
    /// The required CLI tool was not found on PATH.
    ToolMissing {
        lockfile: LockfileType,
        /// Name of the missing tool (e.g. `"npm"`).
        tool: &'static str,
    },
    /// The tool ran but exited with a non-zero status.
    Failed {
        lockfile: LockfileType,
        message: String,
    },
}

impl RegenOutcome {
    /// Returns `true` if this outcome represents a hard error (tool missing or
    /// command failure), which should propagate to the process exit code.
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            RegenOutcome::ToolMissing { .. } | RegenOutcome::Failed { .. }
        )
    }

    /// Returns the error message for hard-error outcomes.
    pub fn error_message(&self) -> Option<String> {
        match self {
            RegenOutcome::Ok(_) => None,
            RegenOutcome::ToolMissing { lockfile, tool } => Some(format!(
                "{tool} not found on PATH - cannot regenerate {}\nhint: install {tool} or remove --lock",
                lockfile.filename()
            )),
            RegenOutcome::Failed { message, .. } => Some(message.clone()),
        }
    }
}

/// Lockfile variants supported by `upd --lock`. See `command()` for the
/// concrete invocation used per variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockfileType {
    PoetryLock,
    UvLock,
    PackageLockJson,
    NpmShrinkwrap,
    YarnLock,
    PnpmLock,
    /// bun's text lockfile, the default since bun 1.2.
    BunLock,
    /// bun's binary lockfile from before 1.2, still read when no `bun.lock`
    /// sits beside it.
    BunLockb,
    /// deno's lockfile, written by `deno install --lockfile-only` for a
    /// `deno.json`/`deno.jsonc` manifest.
    DenoLock,
    /// Blood's lockfile, written by `blood pkg lock` for a `package.blood`
    /// manifest (at the workspace root, in a workspace).
    BloodLock,
    CargoLock,
    GoSum,
    GemfileLock,
    PackagesLockJson,
    TerraformLock,
    ActionsLock,
}

impl LockfileType {
    /// Every lockfile format upd knows.
    pub const ALL: [LockfileType; 16] = [
        LockfileType::PoetryLock,
        LockfileType::UvLock,
        LockfileType::PackageLockJson,
        LockfileType::NpmShrinkwrap,
        LockfileType::YarnLock,
        LockfileType::PnpmLock,
        LockfileType::BunLock,
        LockfileType::BunLockb,
        LockfileType::DenoLock,
        LockfileType::BloodLock,
        LockfileType::CargoLock,
        LockfileType::GoSum,
        LockfileType::GemfileLock,
        LockfileType::PackagesLockJson,
        LockfileType::TerraformLock,
        LockfileType::ActionsLock,
    ];

    /// The format whose lockfile is called `name`, a file name without
    /// directories.
    pub fn from_filename(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.filename() == name)
    }

    /// Get the lockfile filename
    pub fn filename(&self) -> &'static str {
        match self {
            LockfileType::PoetryLock => "poetry.lock",
            LockfileType::UvLock => "uv.lock",
            LockfileType::PackageLockJson => "package-lock.json",
            LockfileType::NpmShrinkwrap => "npm-shrinkwrap.json",
            LockfileType::YarnLock => "yarn.lock",
            LockfileType::PnpmLock => "pnpm-lock.yaml",
            LockfileType::BunLock => "bun.lock",
            LockfileType::BunLockb => "bun.lockb",
            LockfileType::DenoLock => "deno.lock",
            LockfileType::BloodLock => "package.lock",
            LockfileType::CargoLock => "Cargo.lock",
            LockfileType::GoSum => "go.sum",
            LockfileType::GemfileLock => "Gemfile.lock",
            LockfileType::PackagesLockJson => "packages.lock.json",
            LockfileType::ActionsLock => "actions.lock",
            LockfileType::TerraformLock => ".terraform.lock.hcl",
        }
    }

    /// Returns the command + args to regenerate this lockfile.
    ///
    /// `changed` is the list of package names that `upd` just rewrote in the
    /// corresponding manifest. Ecosystems whose CLI supports a targeted form use
    /// it (`cargo update -p …`, `bundle lock --update …`). Ecosystems whose CLI
    /// supports a lockfile-only flag prefer that over a full install. Everything
    /// else falls back to the manifest-wide refresh command.
    ///
    /// The command is the one for an installed tool whose version is not
    /// known; see [`LockfileType::command_for`] for the version-aware form.
    pub fn command(&self, changed: &[String]) -> (&'static str, Vec<String>) {
        self.command_for(changed, None)
    }

    /// Like [`LockfileType::command`], with `tool_version` carrying what the
    /// tool printed for `--version` where the invocation depends on it.
    ///
    /// Poetry is the ecosystem where it matters: Poetry 2 removed
    /// `lock --no-update` and made its behaviour the default, so a bare
    /// `poetry lock` keeps every locked version the manifest still admits.
    /// Poetry 1 needs the flag for the same result. Without a readable version
    /// the flagged form is used, because on Poetry 2 it fails loudly where the
    /// bare form on Poetry 1 would silently refresh every package.
    pub fn command_for(
        &self,
        changed: &[String],
        tool_version: Option<&str>,
    ) -> (&'static str, Vec<String>) {
        match self {
            LockfileType::PoetryLock => {
                let mut args = vec!["lock".to_string()];
                let poetry_2_or_later = tool_version
                    .and_then(poetry_major)
                    .is_some_and(|major| major >= 2);
                if !poetry_2_or_later {
                    args.push("--no-update".to_string());
                }
                ("poetry", args)
            }
            LockfileType::UvLock => ("uv", vec!["lock".to_string()]),
            LockfileType::PackageLockJson | LockfileType::NpmShrinkwrap => (
                "npm",
                vec![
                    "install".to_string(),
                    "--package-lock-only".to_string(),
                    "--ignore-scripts".to_string(),
                ],
            ),
            // Yarn Berry (v2+) only: `--mode update-lockfile` is the only
            // documented form that refreshes `yarn.lock` without running
            // install scripts. Yarn 1 (Classic) does not accept `--mode` and
            // will error; Yarn 1 reached EOL in 2023 and is unsupported here.
            LockfileType::YarnLock => (
                "yarn",
                vec![
                    "install".to_string(),
                    "--mode".to_string(),
                    "update-lockfile".to_string(),
                ],
            ),
            LockfileType::PnpmLock => (
                "pnpm",
                vec!["install".to_string(), "--lockfile-only".to_string()],
            ),
            LockfileType::BunLock | LockfileType::BunLockb => (
                "bun",
                vec!["install".to_string(), "--lockfile-only".to_string()],
            ),
            LockfileType::DenoLock => (
                "deno",
                vec!["install".to_string(), "--lockfile-only".to_string()],
            ),
            LockfileType::BloodLock => ("blood", vec!["pkg".to_string(), "lock".to_string()]),
            LockfileType::CargoLock => {
                if changed.is_empty() {
                    (
                        "cargo",
                        vec!["update".to_string(), "--workspace".to_string()],
                    )
                } else {
                    let mut args = vec!["update".to_string()];
                    for pkg in changed {
                        args.push("-p".to_string());
                        args.push(pkg.clone());
                    }
                    ("cargo", args)
                }
            }
            LockfileType::GoSum => ("go", vec!["mod".to_string(), "tidy".to_string()]),
            LockfileType::GemfileLock => {
                if changed.is_empty() {
                    ("bundle", vec!["lock".to_string()])
                } else {
                    let mut args = vec!["lock".to_string(), "--update".to_string()];
                    args.extend(changed.iter().cloned());
                    ("bundle", args)
                }
            }
            LockfileType::PackagesLockJson => ("dotnet", vec!["restore".to_string()]),
            LockfileType::ActionsLock => (
                "gh",
                vec![
                    "actions-lock".into(),
                    "--no-narrow".into(),
                    "--no-interactive".into(),
                ],
            ),
            LockfileType::TerraformLock => (
                "terraform",
                vec!["providers".to_string(), "lock".to_string()],
            ),
        }
    }

    /// The ecosystem whose manifests this lockfile resolves.
    pub fn lang(&self) -> Lang {
        match self {
            LockfileType::PoetryLock | LockfileType::UvLock => Lang::Python,
            LockfileType::PackageLockJson
            | LockfileType::NpmShrinkwrap
            | LockfileType::YarnLock
            | LockfileType::PnpmLock
            | LockfileType::BunLock
            | LockfileType::BunLockb => Lang::Node,
            LockfileType::DenoLock => Lang::Deno,
            LockfileType::BloodLock => Lang::Blood,
            LockfileType::CargoLock => Lang::Rust,
            LockfileType::GoSum => Lang::Go,
            LockfileType::GemfileLock => Lang::Ruby,
            LockfileType::PackagesLockJson => Lang::DotNet,
            LockfileType::ActionsLock => Lang::Actions,
            LockfileType::TerraformLock => Lang::Terraform,
        }
    }

    /// Get the manifest file this lockfile corresponds to
    pub fn manifest(&self) -> &'static str {
        match self {
            LockfileType::PoetryLock | LockfileType::UvLock => "pyproject.toml",
            LockfileType::PackageLockJson
            | LockfileType::NpmShrinkwrap
            | LockfileType::YarnLock
            | LockfileType::PnpmLock
            | LockfileType::BunLock
            | LockfileType::BunLockb => "package.json",
            LockfileType::DenoLock => "deno.json",
            LockfileType::BloodLock => "package.blood",
            LockfileType::CargoLock => "Cargo.toml",
            LockfileType::GoSum => "go.mod",
            LockfileType::GemfileLock => "Gemfile",
            // .NET supports multiple manifest shapes; `.csproj` is the
            // canonical one but a central-management project may keep
            // versions in `Directory.Packages.props` or `Directory.Build.props`.
            LockfileType::PackagesLockJson => ".csproj",
            LockfileType::ActionsLock => ".yml",
            LockfileType::TerraformLock => ".tf",
        }
    }
}

/// True if this manifest is a .NET project file that can own a
/// `packages.lock.json` next to it.
fn is_dotnet_manifest(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    name.ends_with(".csproj")
        || name == "Directory.Packages.props"
        || name == "Directory.Build.props"
}

/// The directory containing `path`, safe to use as a working directory.
///
/// `Path::parent` returns `Some("")` for a bare file name such as
/// `Cargo.toml`, so an `unwrap_or(".")` fallback never fires and the empty
/// path leaks through. `Command::current_dir("")` then fails with the same
/// "No such file or directory" error a missing binary produces, which
/// misreports a perfectly runnable tool as absent. Map the empty parent to
/// `.` alongside the absent one.
pub fn containing_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// The lockfiles a lock refresh after editing `manifest` rewrites. A Cargo,
/// uv or Deno workspace member's lockfile is its workspace root's, so for a
/// member the root manifest is returned too, and nothing when the root has no
/// lockfile.
pub fn refreshed_lockfiles(
    manifest: &Path,
) -> anyhow::Result<(Option<PathBuf>, Vec<LockfileType>)> {
    if let Some(owner) = cargo_workspace_root(manifest)? {
        return Ok(if containing_dir(&owner).join("Cargo.lock").exists() {
            let lockfiles = detect_lockfiles(&owner);
            (Some(owner), lockfiles)
        } else {
            (None, Vec::new())
        });
    }
    if let Some(owner) = blood_workspace_root(manifest)? {
        return Ok(if containing_dir(&owner).join("package.lock").exists() {
            let lockfiles = detect_lockfiles(&owner);
            (Some(owner), lockfiles)
        } else {
            (None, Vec::new())
        });
    }
    if let Some(owner) = deno_workspace_root(manifest)? {
        return Ok(if containing_dir(&owner).join("deno.lock").exists() {
            let lockfiles = detect_lockfiles(&owner);
            (Some(owner), lockfiles)
        } else {
            (None, Vec::new())
        });
    }
    match uv_workspace_root(manifest)? {
        Some(root) => {
            let owner = root.join("pyproject.toml");
            if root.join("uv.lock").exists() {
                let lockfiles = detect_lockfiles(&owner);
                Ok((Some(owner), lockfiles))
            } else {
                Ok((None, Vec::new()))
            }
        }
        None => Ok((None, detect_lockfiles(manifest))),
    }
}

/// The root `Cargo.toml` of the Cargo workspace this member manifest belongs
/// to, or `None` when the manifest is a root itself or belongs to none.
///
/// Cargo keeps one `Cargo.lock` per workspace, beside the root manifest, so a
/// member's lock refresh runs against the root. A `package.workspace` key
/// names the root directly. Otherwise the root is the nearest ancestor whose
/// `[workspace]` does not exclude the member (exclusion is a path prefix, as
/// Cargo applies it), and it owns the member only when `members` selects its
/// directory. The search stops at a repository boundary.
pub fn cargo_workspace_root(manifest: &Path) -> anyhow::Result<Option<PathBuf>> {
    use anyhow::Context;
    if manifest.file_name().is_none_or(|name| name != "Cargo.toml") {
        return Ok(None);
    }
    let manifest = std::fs::canonicalize(manifest).with_context(|| {
        format!(
            "Cannot locate {} before lockfile refresh",
            manifest.display()
        )
    })?;
    let read = |path: &Path| -> anyhow::Result<toml::Value> {
        let text = std::fs::read_to_string(path)?;
        toml::from_str(&text).with_context(|| {
            format!(
                "Cannot determine workspace ownership from {}",
                path.display()
            )
        })
    };
    let own = read(&manifest)?;
    if own.get("workspace").is_some() {
        return Ok(None);
    }
    let directory = containing_dir(&manifest);
    if let Some(explicit) = own
        .get("package")
        .and_then(|p| p.get("workspace"))
        .and_then(|w| w.as_str())
    {
        let root = std::fs::canonicalize(directory.join(explicit)).with_context(|| {
            format!(
                "Cannot locate the workspace root '{explicit}' named by {}",
                manifest.display()
            )
        })?;
        return Ok(Some(root.join("Cargo.toml")));
    }
    if directory.join(".git").exists() {
        return Ok(None);
    }
    for root in directory.ancestors().skip(1) {
        let candidate = root.join("Cargo.toml");
        if candidate.try_exists()?
            && let Some(workspace) = read(&candidate)?.get("workspace")
        {
            let relative = directory.strip_prefix(root)?;
            let entries = |key: &str| -> Vec<String> {
                workspace
                    .get(key)
                    .and_then(|v| v.as_array())
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let excluded = entries("exclude")
                .iter()
                .any(|entry| relative.starts_with(entry.strip_prefix("./").unwrap_or(entry)));
            if !excluded {
                let members =
                    crate::lockscan::discover::workspace_globs(&entries("members"), "members")
                        .map_err(anyhow::Error::msg)?;
                let relative = relative
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
                return Ok(members.is_match(&relative).then_some(candidate));
            }
        }
        if root.join(".git").exists() {
            break;
        }
    }
    Ok(None)
}

/// Find a declared uv workspace that owns this pyproject. Merely being below
/// a lockfile is insufficient: member globs and exclusions are authoritative.
/// Canonical paths give a workspace one identity even through path aliases.
pub fn uv_workspace_root(manifest: &Path) -> anyhow::Result<Option<PathBuf>> {
    use crate::lockscan::discover::{workspace_globs, workspace_string_list};
    use anyhow::{Context, anyhow};
    if manifest
        .file_name()
        .is_none_or(|name| name != "pyproject.toml")
    {
        return Ok(None);
    }
    let manifest = std::fs::canonicalize(manifest).with_context(|| {
        format!(
            "Cannot locate {} before lockfile refresh",
            manifest.display()
        )
    })?;
    let directory = containing_dir(&manifest);
    for root in directory.ancestors() {
        let candidate = root.join("pyproject.toml");
        if candidate.try_exists()? {
            let text = std::fs::read_to_string(&candidate)?;
            let doc: toml::Value = toml::from_str(&text).with_context(|| {
                format!(
                    "Cannot determine workspace ownership from {}",
                    candidate.display()
                )
            })?;
            if let Some(workspace) = doc
                .get("tool")
                .and_then(|v| v.get("uv"))
                .and_then(|v| v.get("workspace"))
            {
                let workspace = workspace.as_table().ok_or_else(|| {
                    anyhow!(
                        "tool.uv.workspace must be a table in {}",
                        candidate.display()
                    )
                })?;
                let members =
                    workspace_string_list(workspace, "members").map_err(anyhow::Error::msg)?;
                let exclude =
                    workspace_string_list(workspace, "exclude").map_err(anyhow::Error::msg)?;
                // A transaction must be able to enumerate all its members.
                for pattern in members.iter().chain(&exclude) {
                    if Path::new(pattern).is_absolute()
                        || Path::new(pattern)
                            .components()
                            .any(|c| matches!(c, std::path::Component::ParentDir))
                    {
                        anyhow::bail!(
                            "Workspace pattern '{pattern}' in {} reaches outside its root; cannot safely plan lockfile rollback",
                            candidate.display()
                        );
                    }
                }
                let members = workspace_globs(&members, "members").map_err(anyhow::Error::msg)?;
                let exclude = workspace_globs(&exclude, "exclude").map_err(anyhow::Error::msg)?;
                let relative = directory
                    .strip_prefix(root)?
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
                return Ok((directory == root
                    || (members.is_match(&relative) && !exclude.is_match(&relative)))
                .then(|| root.to_path_buf()));
            }
        }
        if root.join(".git").exists() {
            break;
        }
    }
    Ok(None)
}

/// The root `deno.json`/`deno.jsonc` of the Deno workspace that declares this
/// manifest's directory a member, or `None` when no ancestor does.
///
/// Deno reads one lockfile per workspace, beside the root config, so this is
/// what a member's lock refresh runs against. Membership is what the root's
/// `"workspace"` list (or its `"members"` object form) says, globs included;
/// a workspace root itself is not its own member and is found the ordinary
/// way. The search stops at the first workspace declaration it meets and at
/// a repository boundary.
pub fn deno_workspace_root(manifest: &Path) -> anyhow::Result<Option<PathBuf>> {
    use anyhow::{Context, anyhow};
    const NAMES: [&str; 2] = ["deno.json", "deno.jsonc"];
    if manifest
        .file_name()
        .is_none_or(|name| !NAMES.iter().any(|n| name == *n))
    {
        return Ok(None);
    }
    let manifest = std::fs::canonicalize(manifest).with_context(|| {
        format!(
            "Cannot locate {} before lockfile refresh",
            manifest.display()
        )
    })?;
    let directory = containing_dir(&manifest);
    if directory.join(".git").exists() {
        return Ok(None);
    }
    for root in directory.ancestors().skip(1) {
        for name in NAMES {
            let candidate = root.join(name);
            if !candidate.try_exists()? {
                continue;
            }
            let text = std::fs::read_to_string(&candidate)?;
            let doc = crate::jsonc::parse(&text).with_context(|| {
                format!(
                    "Cannot determine workspace ownership from {}",
                    candidate.display()
                )
            })?;
            let Some(workspace) = doc.get("workspace") else {
                continue;
            };
            let members = workspace
                .as_array()
                .or_else(|| workspace.get("members").and_then(|m| m.as_array()))
                .ok_or_else(|| {
                    anyhow!(
                        "\"workspace\" must be a list of members in {}",
                        candidate.display()
                    )
                })?
                .iter()
                .map(|m| {
                    m.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                        anyhow!(
                            "\"workspace\" members must be strings in {}",
                            candidate.display()
                        )
                    })
                })
                .collect::<anyhow::Result<Vec<String>>>()?;
            let members =
                crate::lockscan::discover::workspace_globs(&members, "members").map_err(|_| {
                    anyhow!(
                        "Cannot read the \"workspace\" members of {}",
                        candidate.display()
                    )
                })?;
            let relative = directory
                .strip_prefix(root)?
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            return Ok(members.is_match(&relative).then_some(candidate));
        }
        if root.join(".git").exists() {
            break;
        }
    }
    Ok(None)
}

/// The root `package.blood` (which may not exist) of the Blood workspace
/// that declares this manifest's directory a member, or `None` when no
/// ancestor does.
///
/// Blood reads one `package.lock` per workspace, beside the root
/// `workspace.blood`, so this is what a member's lock refresh runs
/// against - the same shape as [`deno_workspace_root`]. Membership is
/// what the root's `members:` list says, globs (`pkg/*`, `pkg/**`)
/// included; a workspace root itself is not its own member and is found
/// the ordinary way. The search stops at the first `workspace.blood`
/// declaring members and at a repository boundary.
pub fn blood_workspace_root(manifest: &Path) -> anyhow::Result<Option<PathBuf>> {
    use anyhow::{Context, anyhow};
    if manifest
        .file_name()
        .is_none_or(|name| name != "package.blood")
    {
        return Ok(None);
    }
    let manifest = std::fs::canonicalize(manifest).with_context(|| {
        format!(
            "Cannot locate {} before lockfile refresh",
            manifest.display()
        )
    })?;
    let directory = containing_dir(&manifest);
    if directory.join(".git").exists() {
        return Ok(None);
    }
    for root in directory.ancestors().skip(1) {
        let candidate = root.join("workspace.blood");
        if candidate.try_exists()? {
            let text = std::fs::read_to_string(&candidate)?;
            if let Some(members) = crate::updater::blood_workspace_members(&text)
                .with_context(|| format!("Cannot read the members of {}", candidate.display()))?
            {
                let members = crate::lockscan::discover::workspace_globs(&members, "members")
                    .map_err(|_| anyhow!("Cannot read the `members` of {}", candidate.display()))?;
                let relative = directory
                    .strip_prefix(root)?
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
                return Ok(members
                    .is_match(&relative)
                    .then(|| root.join("package.blood")));
            }
        }
        if root.join(".git").exists() {
            break;
        }
    }
    Ok(None)
}

/// Detect lockfiles in the directory containing the given manifest file
pub fn detect_lockfiles(manifest_path: &Path) -> Vec<LockfileType> {
    let dir = containing_dir(manifest_path);
    let mut lockfiles = Vec::new();

    if crate::updater::FileType::detect(manifest_path)
        == Some(crate::updater::FileType::GithubActions)
        && dir.join("actions.lock").is_file()
    {
        lockfiles.push(LockfileType::ActionsLock);
    }

    // Check for Python lockfiles (only if manifest is pyproject.toml)
    if manifest_path
        .file_name()
        .map(|n| n == "pyproject.toml")
        .unwrap_or(false)
    {
        if dir.join("poetry.lock").exists() {
            lockfiles.push(LockfileType::PoetryLock);
        }
        if dir.join("uv.lock").exists() {
            lockfiles.push(LockfileType::UvLock);
        }
    }

    // Check for Node.js lockfiles (only if manifest is package.json)
    if manifest_path
        .file_name()
        .map(|n| n == "package.json")
        .unwrap_or(false)
    {
        // npm ignores package-lock.json when npm-shrinkwrap.json exists, so
        // shrinkwrap takes priority and package-lock.json is not also reported.
        if dir.join("npm-shrinkwrap.json").exists() {
            lockfiles.push(LockfileType::NpmShrinkwrap);
        } else if dir.join("package-lock.json").exists() {
            lockfiles.push(LockfileType::PackageLockJson);
        }
        if dir.join("yarn.lock").exists() {
            lockfiles.push(LockfileType::YarnLock);
        }
        if dir.join("pnpm-lock.yaml").exists() {
            lockfiles.push(LockfileType::PnpmLock);
        }
        // bun reads bun.lock when both formats exist, so the text lockfile
        // takes priority and the binary one is not also reported.
        if dir.join("bun.lock").exists() {
            lockfiles.push(LockfileType::BunLock);
        } else if dir.join("bun.lockb").exists() {
            lockfiles.push(LockfileType::BunLockb);
        }
    }

    // Deno's lockfile, only beside a deno.json/deno.jsonc manifest. Deno
    // reads the lockfile it finds there; there is exactly one format.
    if matches!(
        manifest_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .as_deref(),
        Some("deno.json") | Some("deno.jsonc")
    ) && dir.join("deno.lock").exists()
    {
        lockfiles.push(LockfileType::DenoLock);
    }

    // Blood's lockfile, only beside a package.blood manifest, as Deno's
    // is beside deno.json. In a workspace the one lockfile lives at the
    // root; `refreshed_lockfiles` reaches it through the root manifest.
    if manifest_path
        .file_name()
        .map(|n| n == "package.blood")
        .unwrap_or(false)
        && dir.join("package.lock").exists()
    {
        lockfiles.push(LockfileType::BloodLock);
    }

    // Check for Rust lockfile (only if manifest is Cargo.toml)
    if manifest_path
        .file_name()
        .map(|n| n == "Cargo.toml")
        .unwrap_or(false)
        && dir.join("Cargo.lock").exists()
    {
        lockfiles.push(LockfileType::CargoLock);
    }

    // Check for Go sum file (only if manifest is go.mod)
    if manifest_path
        .file_name()
        .map(|n| n == "go.mod")
        .unwrap_or(false)
        && dir.join("go.sum").exists()
    {
        lockfiles.push(LockfileType::GoSum);
    }

    // Check for Ruby lockfile (only if manifest is Gemfile)
    if manifest_path
        .file_name()
        .map(|n| n == "Gemfile")
        .unwrap_or(false)
        && dir.join("Gemfile.lock").exists()
    {
        lockfiles.push(LockfileType::GemfileLock);
    }

    // Check for .NET packages.lock.json (only if manifest is a .NET project file)
    if manifest_path
        .file_name()
        .map(is_dotnet_manifest)
        .unwrap_or(false)
        && dir.join("packages.lock.json").exists()
    {
        lockfiles.push(LockfileType::PackagesLockJson);
    }

    // Check for Terraform lockfile (only if manifest is a .tf file)
    if manifest_path
        .extension()
        .map(|ext| ext == "tf")
        .unwrap_or(false)
        && dir.join(".terraform.lock.hcl").exists()
    {
        lockfiles.push(LockfileType::TerraformLock);
    }

    lockfiles
}

/// The full paths of every lockfile [`detect_lockfiles`] maps for a
/// manifest, in detection order.
pub fn lockfile_paths_for(manifest_path: &Path) -> Vec<PathBuf> {
    let dir = containing_dir(manifest_path);
    detect_lockfiles(manifest_path)
        .into_iter()
        .map(|lockfile| dir.join(lockfile.filename()))
        .collect()
}

/// The major version in Poetry's `--version` line, which reads
/// `Poetry (version 2.2.1)` from 1.2 on and `Poetry version 1.1.15` before.
/// `None` when the line carries no version.
pub fn poetry_major(version_output: &str) -> Option<u64> {
    let (_, after) = version_output.split_once("version")?;
    after
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// What spawning `tool --version` found.
#[derive(Debug)]
pub enum ToolProbe {
    /// The OS could not find the binary on PATH.
    Missing,
    /// The binary exists; `version` is what it printed for `--version` when
    /// that succeeded, which not every tool supports.
    Present { version: Option<String> },
}

/// Probe for `tool` by spawning `tool --version`. Only `NotFound` counts as
/// missing: any other result, including a non-zero exit from `--version`
/// or an unexpected OS error, means the binary exists.
pub fn probe_tool(tool: &str) -> ToolProbe {
    probe_in(tool, None)
}

/// Environment variables that make uv operate on a project other than the
/// one in its working directory: `UV_PROJECT` picks the project to discover
/// and `UV_WORKING_DIR` changes directory before anything runs. upd chooses
/// the lockfile and runs uv in its directory, so an inherited value would
/// have uv rewrite a lockfile upd never selected, snapshotted or checked.
const UV_REDIRECTION: [&str; 2] = ["UV_PROJECT", "UV_WORKING_DIR"];

/// The command every lockfile tool spawn starts from. For uv it removes the
/// inherited project redirection, so uv works on the project in the
/// directory upd runs it in.
pub fn tool_command(tool: &str) -> Command {
    let mut command = Command::new(tool);
    if tool == "uv" {
        for variable in UV_REDIRECTION {
            command.env_remove(variable);
        }
    }
    command
}

/// [`probe_tool`] run in `dir`, where a version manager may select a
/// different release of the tool than the one outside the project.
fn probe_in(tool: &str, dir: Option<&Path>) -> ToolProbe {
    let mut command = tool_command(tool);
    // `go` has no `--version` flag; it prints its version for `go version`.
    command.arg(if tool == "go" { "version" } else { "--version" });
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    match command.output() {
        Ok(output) => ToolProbe::Present {
            version: output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
                .filter(|version| !version.is_empty()),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => ToolProbe::Missing,
        Err(_) => ToolProbe::Present { version: None },
    }
}

/// Returns `true` if `tool` is found on PATH.
pub fn tool_available(tool: &str) -> bool {
    !matches!(probe_tool(tool), ToolProbe::Missing)
}

/// What [`Snapshot::capture`] found at a path.
#[derive(Debug)]
enum Captured {
    /// The file existed with these bytes.
    Bytes(Vec<u8>),
    /// Nothing at the path, so restoring removes whatever a later step
    /// created there.
    Absent,
    /// Something is at the path but could not be read, so it can be neither
    /// rewritten nor removed with confidence; `restore` reports it instead.
    Unreadable(String),
}

/// A file a [`Snapshot`] could not put back, and why.
#[derive(Debug)]
pub struct RestoreFailure {
    pub path: PathBuf,
    pub reason: String,
}

impl std::fmt::Display for RestoreFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} was not restored: {}",
            crate::path_display::display_path(&self.path),
            self.reason
        )
    }
}

/// A pre-write byte capture of every file a lock transaction may touch, so
/// a failed refresh can put the manifest and its lockfiles back exactly as
/// the run found them.
#[derive(Debug, Default)]
pub struct Snapshot {
    files: Vec<(PathBuf, Captured)>,
}

impl Snapshot {
    /// Capture `paths` as they are now.
    pub fn capture(paths: &[PathBuf]) -> Self {
        let mut snapshot = Self::default();
        snapshot.extend(paths);
        snapshot
    }

    /// Capture the paths not yet held. A path already captured keeps the
    /// bytes from its first capture, so a manifest captured before the
    /// updaters write is not replaced by its rewritten form when the
    /// lockfiles beside it are captured later.
    pub fn extend(&mut self, paths: &[PathBuf]) {
        for path in paths {
            if self.files.iter().any(|(held, _)| held == path) {
                continue;
            }
            let captured = match std::fs::read(path) {
                Ok(bytes) => Captured::Bytes(bytes),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Captured::Absent,
                Err(e) => Captured::Unreadable(e.to_string()),
            };
            self.files.push((path.clone(), captured));
        }
    }

    /// Refuse to start writes when a pre-run file could not be captured.
    pub fn ensure_restorable(&self) -> anyhow::Result<()> {
        for (path, captured) in &self.files {
            if let Captured::Unreadable(reason) = captured {
                anyhow::bail!(
                    "Cannot safely refresh lockfiles: {} could not be captured before the run ({reason})",
                    path.display()
                );
            }
        }
        Ok(())
    }

    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.files.iter().map(|(path, _)| path)
    }

    /// Put every captured file back. A file whose bytes did not change is
    /// left alone rather than rewritten. Returns the files that could not
    /// be restored.
    pub fn restore(&self) -> Vec<RestoreFailure> {
        let mut failures = Vec::new();
        for (path, captured) in &self.files {
            let result = match captured {
                Captured::Bytes(bytes) => {
                    if std::fs::read(path).is_ok_and(|current| current == *bytes) {
                        continue;
                    }
                    std::fs::write(path, bytes)
                }
                Captured::Absent => match std::fs::remove_file(path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    other => other,
                },
                Captured::Unreadable(reason) => Err(io::Error::other(format!(
                    "it could not be read before the run ({reason})"
                ))),
            };
            if let Err(e) = result {
                failures.push(RestoreFailure {
                    path: path.clone(),
                    reason: e.to_string(),
                });
            }
        }
        failures
    }
}

/// What one lockfile refresh came to.
#[derive(Debug)]
pub struct Relock {
    pub outcome: RegenOutcome,
    /// How far a successful refresh under a cooldown kept to it; `None` when
    /// no cooldown applied or the refresh did not succeed.
    pub gate: Option<GateReport>,
}

/// One package manager command.
struct Invocation {
    cmd: &'static str,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

/// Why an [`Invocation`] failed.
struct ToolFailure {
    /// The command could not start because the tool was absent.
    missing: bool,
    /// The error entry for the refresh.
    message: String,
    /// What the tool itself said.
    detail: String,
}

impl Invocation {
    fn run(
        &self,
        lockfile_type: LockfileType,
        dir: &Path,
        verbose: bool,
    ) -> Result<(), ToolFailure> {
        if verbose {
            let env: String = self
                .env
                .iter()
                .map(|(key, value)| format!("{key}={value} "))
                .collect();
            println!(
                "{}",
                format!(
                    "Regenerating {} with `{env}{} {}`...",
                    lockfile_type.filename(),
                    self.cmd,
                    self.args.join(" ")
                )
                .cyan()
            );
        }

        let mut command = tool_command(self.cmd);
        if lockfile_type == LockfileType::ActionsLock {
            // Scope the extension to this workflow directory even in a nested
            // checkout or when the caller exports a different repository root.
            let root = containing_dir(containing_dir(dir));
            command
                .current_dir(root)
                .env("GH_ACTIONS_LOCK_REPO_ROOT", ".");
        } else {
            command.current_dir(dir);
        }
        let output = command
            .args(&self.args)
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .output()
            .map_err(|e| ToolFailure {
                missing: e.kind() == io::ErrorKind::NotFound,
                message: format!("Failed to run `{}`: {e}", self.cmd),
                detail: e.to_string(),
            })?;

        if output.status.success() {
            // Success reporting is the caller's job: this module cannot know
            // whether stdout is a JSON report that stray text would corrupt.
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(ToolFailure {
                missing: false,
                message: if lockfile_type == LockfileType::ActionsLock {
                    format!(
                        "Failed to regenerate actions.lock with `gh actions-lock` ({}): {stderr}\nhint: check that github/gh-actions-lock is installed and gh is authenticated",
                        output.status
                    )
                } else {
                    format!(
                        "Failed to regenerate {}: {stderr}",
                        lockfile_type.filename()
                    )
                },
                detail: stderr,
            })
        }
    }

    /// Run the command beside `lock_path`. After a cargo run, crates it moved
    /// to an older release without needing to are put back.
    fn refresh(
        &self,
        lockfile_type: LockfileType,
        lock_path: &Path,
        leaving: &[String],
        verbose: bool,
    ) -> Result<(), ToolFailure> {
        let before = match lockfile_type {
            LockfileType::CargoLock => std::fs::read(lock_path).ok(),
            _ => None,
        };
        self.run(lockfile_type, containing_dir(lock_path), verbose)?;
        match before {
            Some(before) => {
                undo_downgrades(lock_path, &before, leaving, verbose).map_err(|message| {
                    ToolFailure {
                        missing: false,
                        detail: message.clone(),
                        message,
                    }
                })
            }
            None => Ok(()),
        }
    }
}

/// Regenerate a single lockfile by running the appropriate package manager.
///
/// `changed` is the list of package names that `upd` just rewrote in the
/// corresponding manifest. This is forwarded to [`LockfileType::command`] so
/// ecosystems that support targeted commands (e.g. `cargo update -p …`) only
/// touch the packages that actually changed.
///
/// Under [`RefreshGate::Keep`] the refresh is handed the tool's own
/// release-age setting where it has one. When the tool refuses to resolve
/// under it, the lockfile is put back and refreshed without it, and the
/// returned [`GateReport`] says so, so the caller can read the result back
/// against the cooldown. Under [`RefreshGate::Report`] the refresh runs
/// without the cooldown and its report is [`GateStatus::Exempt`].
///
/// In a `Cargo.lock`, a crate the refresh moved to an older release of a
/// dependency without needing to is put back on the release it had.
pub fn regenerate_lockfile(
    manifest_path: &Path,
    lockfile_type: LockfileType,
    changed: &[String],
    gate: Option<RefreshGate>,
    verbose: bool,
) -> Relock {
    let lock_path = containing_dir(manifest_path).join(lockfile_type.filename());
    regenerate_at_lockfile(
        manifest_path,
        lockfile_type,
        lock_path,
        changed,
        &[],
        gate,
        verbose,
    )
}

/// Refresh the routed lockfile rather than assuming it is beside the manifest.
/// Cargo runs at its workspace root while dependency specs are selected from
/// the member whose declaration changed.
///
/// `leaving` names the crates whose locked release the refresh is there to get
/// rid of, so it does not return for a crate that could still use it.
pub(crate) fn regenerate_at_lockfile(
    manifest_path: &Path,
    lockfile_type: LockfileType,
    lock_path: PathBuf,
    changed: &[String],
    leaving: &[String],
    gate: Option<RefreshGate>,
    verbose: bool,
) -> Relock {
    let dir = containing_dir(&lock_path);
    // A plain refresh detects a missing tool when it starts the command.
    // Poetry needs its version to select flags. Gated refreshes can also
    // query configuration or select a strategy before running the command.
    let version = if gate.is_some() || lockfile_type == LockfileType::PoetryLock {
        let (tool, _) = lockfile_type.command(&[]);
        match probe_in(tool, Some(dir)) {
            ToolProbe::Missing => {
                return Relock {
                    outcome: RegenOutcome::ToolMissing {
                        lockfile: lockfile_type,
                        tool,
                    },
                    gate: None,
                };
            }
            ToolProbe::Present { version } => version,
        }
    } else {
        None
    };
    let (cmd, args) = match lockfile_type {
        LockfileType::CargoLock => {
            let specs = cargo_update_specs(manifest_path, &lock_path, changed);
            lockfile_type.command(&specs)
        }
        _ => lockfile_type.command_for(changed, version.as_deref()),
    };
    let plain = Invocation {
        cmd,
        args,
        env: Vec::new(),
    };

    // `go.sum` records checksums for the versions `go.mod` and minimal version
    // selection already name, so its refresh introduces no release of its own
    // choosing. The one exception is an import no requirement provides, which
    // `go mod tidy` resolves to the newest release; such a module fails
    // `go build` before upd touches it, so it is left ungated.
    let gate = match gate.filter(|_| lockfile_type != LockfileType::GoSum) {
        Some(RefreshGate::Keep(gate)) => gate,
        Some(RefreshGate::Report(gate)) => {
            let before = std::fs::read(&lock_path).ok();
            return match plain.refresh(lockfile_type, &lock_path, leaving, verbose) {
                Ok(()) => Relock {
                    outcome: RegenOutcome::Ok(lockfile_type),
                    gate: Some(GateReport {
                        lockfile: lock_path,
                        lockfile_type,
                        gate,
                        status: GateStatus::Exempt,
                        before,
                        keep: Vec::new(),
                    }),
                },
                Err(failure) => Relock {
                    outcome: RegenOutcome::Failed {
                        lockfile: lockfile_type,
                        message: failure.message,
                    },
                    gate: None,
                },
            };
        }
        None => {
            let outcome = match plain.refresh(lockfile_type, &lock_path, leaving, verbose) {
                Ok(()) => RegenOutcome::Ok(lockfile_type),
                Err(failure) if failure.missing => RegenOutcome::ToolMissing {
                    lockfile: lockfile_type,
                    tool: cmd,
                },
                Err(failure) => RegenOutcome::Failed {
                    lockfile: lockfile_type,
                    message: failure.message,
                },
            };
            return Relock {
                outcome,
                gate: None,
            };
        }
    };

    let refresh = GatedRefresh {
        lockfile_type,
        dir,
        gate,
        before: std::fs::read(&lock_path).ok(),
        snapshot: Snapshot::capture(std::slice::from_ref(&lock_path)),
        lock_path: lock_path.clone(),
        leaving,
        plain,
        verbose,
    };
    match lockfile_type {
        LockfileType::UvLock => refresh.uv(),
        _ => refresh.native(version.as_deref()),
    }
}

/// One lockfile refresh under a cooldown.
struct GatedRefresh<'a> {
    lockfile_type: LockfileType,
    dir: &'a Path,
    gate: ReleaseAgeGate,
    lock_path: PathBuf,
    leaving: &'a [String],
    before: Option<Vec<u8>>,
    snapshot: Snapshot,
    plain: Invocation,
    verbose: bool,
}

impl GatedRefresh<'_> {
    fn run(&self, invocation: &Invocation) -> Result<(), ToolFailure> {
        invocation.refresh(
            self.lockfile_type,
            &self.lock_path,
            self.leaving,
            self.verbose,
        )
    }

    /// The plain command with `extra_args` and `env` added.
    fn gated(&self, extra_args: Vec<String>, env: Vec<(String, String)>) -> Invocation {
        Invocation {
            cmd: self.plain.cmd,
            args: self.plain.args.iter().cloned().chain(extra_args).collect(),
            env,
        }
    }

    /// A failed refresh, leaving the lockfile as the tool left it: every
    /// caller of `regenerate_lockfile` restores its own snapshot on anything
    /// but `Ok`, which covers a partial write the tool made before failing.
    fn failed(&self, message: String) -> Relock {
        Relock {
            outcome: RegenOutcome::Failed {
                lockfile: self.lockfile_type,
                message,
            },
            gate: None,
        }
    }

    fn succeeded(self, status: GateStatus) -> Relock {
        Relock {
            outcome: RegenOutcome::Ok(self.lockfile_type),
            gate: Some(GateReport {
                lockfile: self.lock_path,
                lockfile_type: self.lockfile_type,
                gate: self.gate,
                status,
                before: self.before,
                keep: Vec::new(),
            }),
        }
    }

    /// Run the plain command and report it as keeping to the gate as far as
    /// `status` says.
    fn finish_plain(self, status: GateStatus) -> Relock {
        match self.run(&self.plain) {
            Ok(()) => self.succeeded(status),
            Err(failure) => self.failed(failure.message),
        }
    }

    /// Put the lockfile back after a gated run that cannot stand, and refresh
    /// it without the gate.
    fn fall_back(self, reason: String) -> Relock {
        let failures = self.snapshot.restore();
        if !failures.is_empty() {
            let failures = failures
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            return self.failed(format!(
                "Failed to regenerate {} under the {} cooldown ({reason}), and {failures}",
                self.lockfile_type.filename(),
                self.gate.humanized()
            ));
        }
        self.finish_plain(GateStatus::Bypassed { reason })
    }

    fn native(self, version: Option<&str>) -> Relock {
        match native::plan(self.lockfile_type, self.dir, version, self.gate) {
            Ok(Some(setting)) => {
                let gated = self.gated(setting.extra_args, setting.env);
                match self.run(&gated) {
                    Ok(()) => self.succeeded(GateStatus::Enforced),
                    Err(failure) => self.fall_back(refused(&failure)),
                }
            }
            Ok(None) => self.finish_plain(GateStatus::Enforced),
            Err(reason) => self.finish_plain(GateStatus::Unenforced { reason }),
        }
    }

    /// uv is gated in two passes, see [`uv_two_pass`]. A gated pass that
    /// cannot stand is undone and the lockfile refreshed without the gate.
    fn uv(self) -> Relock {
        match uv_two_pass(
            self.dir,
            &self.lock_path,
            self.before.as_deref(),
            self.gate,
            &self.plain.args,
            &self.plain,
            self.verbose,
        ) {
            Ok(status) => self.succeeded(status),
            Err(UvGateFailure::Unenforced(reason)) => {
                self.finish_plain(GateStatus::Unenforced { reason })
            }
            Err(UvGateFailure::Refused(reason)) => self.fall_back(reason),
            Err(UvGateFailure::Failed(message)) => self.failed(message),
        }
    }
}

/// Why a gated uv refresh did not complete.
enum UvGateFailure {
    /// The gate cannot be handed to this uv or project; nothing ran.
    Unenforced(String),
    /// The gated pass failed or locked something that cannot stand; the
    /// lockfile holds whatever that pass left.
    Refused(String),
    /// The confirming plain pass failed.
    Failed(String),
}

/// uv is gated in two passes. The first runs `upgrade` (the refresh's own
/// arguments) under `--exclude-newer`, exempting each locked package that
/// already has a release inside the cooldown so it is not moved back. The
/// cutoff it records in `uv.lock` is then removed, since `uv lock --locked`
/// rejects a lockfile whose cutoff the project does not configure, and
/// `confirm`, a plain `uv lock`, checks the result. Some uv releases resolve
/// again once the cutoff is gone, so a confirming pass that moves anything is
/// reported as not keeping to the gate.
fn uv_two_pass(
    dir: &Path,
    lock_path: &Path,
    before: Option<&[u8]>,
    gate: ReleaseAgeGate,
    upgrade: &[String],
    confirm: &Invocation,
    verbose: bool,
) -> Result<GateStatus, UvGateFailure> {
    let query = |cmd: &str, args: &[&str]| run_query(dir, cmd, args);
    let extra_args = uv::plan(dir, before, gate, &query, &|key| std::env::var_os(key))
        .map_err(UvGateFailure::Unenforced)?;
    let gated = Invocation {
        cmd: confirm.cmd,
        args: upgrade.iter().cloned().chain(extra_args).collect(),
        env: Vec::new(),
    };
    gated
        .run(LockfileType::UvLock, dir, verbose)
        .map_err(|failure| UvGateFailure::Refused(refused(&failure)))?;
    let gated = std::fs::read(lock_path).map_err(|e| {
        UvGateFailure::Refused(format!(
            "uv.lock could not be read back after the gated refresh ({e})"
        ))
    })?;
    if let Some(reason) = before.and_then(|before| uv::downgrade(before, &gated)) {
        return Err(UvGateFailure::Refused(reason));
    }
    let unpinned = uv::strip_cutoff(&gated).map_err(UvGateFailure::Refused)?;
    std::fs::write(lock_path, &unpinned).map_err(|e| {
        UvGateFailure::Refused(format!(
            "the cutoff could not be removed from uv.lock ({e})"
        ))
    })?;
    confirm
        .run(LockfileType::UvLock, dir, verbose)
        .map_err(|failure| UvGateFailure::Failed(failure.message))?;
    Ok(match std::fs::read(lock_path) {
        Ok(after) => uv::drift(&unpinned, &after).map_or(GateStatus::Enforced, |reason| {
            GateStatus::Bypassed { reason }
        }),
        Err(e) => GateStatus::Unenforced {
            reason: format!("uv.lock could not be read back after the refresh ({e})"),
        },
    })
}

/// Refresh the `uv.lock` in `dir` with `upgrade` (`lock --upgrade`, or
/// `lock` with `--upgrade-package` arguments) under `gate`, for lockfile
/// maintenance. Unlike a refresh after a manifest edit, nothing falls back
/// to an ungated run: every way the gate could not be kept is an error, and
/// the caller restores the lockfile. The report returned is for reading back
/// what the refresh introduced.
pub fn refresh_uv_lock_gated(
    dir: &Path,
    upgrade: Vec<String>,
    gate: ReleaseAgeGate,
    verbose: bool,
) -> Result<GateReport, String> {
    let lock_path = dir.join(LockfileType::UvLock.filename());
    let before = std::fs::read(&lock_path).ok();
    let confirm = Invocation {
        cmd: "uv",
        args: vec!["lock".to_string()],
        env: Vec::new(),
    };
    let cooldown = gate.humanized();
    match uv_two_pass(
        dir,
        &lock_path,
        before.as_deref(),
        gate,
        &upgrade,
        &confirm,
        verbose,
    ) {
        Ok(GateStatus::Enforced) => Ok(GateReport {
            lockfile: lock_path,
            lockfile_type: LockfileType::UvLock,
            gate,
            status: GateStatus::Enforced,
            before,
            keep: Vec::new(),
        }),
        Ok(GateStatus::Unenforced { reason } | GateStatus::Bypassed { reason })
        | Err(UvGateFailure::Refused(reason)) => Err(format!(
            "the refresh could not keep to the {cooldown} cooldown ({reason})"
        )),
        Ok(GateStatus::Exempt) => unreachable!("a two-pass refresh never runs exempt"),
        Err(UvGateFailure::Unenforced(reason)) => Err(format!(
            "the {cooldown} cooldown cannot be applied ({reason})"
        )),
        Err(UvGateFailure::Failed(message)) => Err(message),
    }
}

/// The reason a refresh ran without the gate after the tool refused it.
fn refused(failure: &ToolFailure) -> String {
    format!("the gated refresh failed: {}", condense(&failure.detail))
}

/// Cargo's semver-compatibility key: the position of the leading non-zero
/// component and its value, so `1.2.3` answers `(0, 1)` and `0.39.6` `(1, 39)`.
///
/// Two versions of one crate can only sit in the same lockfile when their keys
/// differ, which is what makes the key enough to tell locked entries apart.
/// Answers `None` for a version whose leading components are not numeric.
pub(crate) fn cargo_compat_key(version: &str) -> Option<(usize, u64)> {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    for (index, component) in core.split('.').take(3).enumerate() {
        let value: u64 = component.trim().parse().ok()?;
        if value != 0 {
            return Some((index, value));
        }
    }
    Some((2, 0))
}

/// What `Cargo.lock` records about the packages sharing one name.
#[derive(Default)]
struct LockedCrate {
    /// Every locked version, in the order the lockfile lists them.
    versions: Vec<String>,
    /// The versions a workspace member depends on, which are the edges the
    /// rewritten manifests own.
    direct: Vec<String>,
}

/// What `Cargo.lock` holds, keyed by package name.
///
/// An unreadable or unparseable lockfile answers empty, which leaves every
/// spec bare and hands the diagnosis to cargo.
fn locked_versions(lock_path: &Path, owner: Option<&str>) -> HashMap<String, LockedCrate> {
    #[derive(serde::Deserialize)]
    struct Lock {
        #[serde(default)]
        package: Vec<LockPackage>,
    }
    #[derive(serde::Deserialize)]
    struct LockPackage {
        name: String,
        version: String,
        source: Option<String>,
        #[serde(default)]
        dependencies: Vec<String>,
    }

    let Ok(text) = std::fs::read_to_string(lock_path) else {
        return HashMap::new();
    };
    let Ok(lock) = toml::from_str::<Lock>(&text) else {
        return HashMap::new();
    };

    let mut crates: HashMap<String, LockedCrate> = HashMap::new();
    for package in &lock.package {
        crates
            .entry(package.name.clone())
            .or_default()
            .versions
            .push(package.version.clone());
    }

    // A workspace member carries no source, so its dependency list is the set of
    // edges the manifests declare. Cargo writes an edge as a bare name and adds
    // the version only where the name alone would be ambiguous, which is exactly
    // the case a spec has to resolve. Only the package the rewritten manifest
    // defines counts: a sibling member reaching a different copy of the same
    // crate would otherwise look like a second edge of this one. A virtual
    // workspace root defines no package, and its `[workspace.dependencies]`
    // govern every member, so there all members count.
    for package in &lock.package {
        if package.source.is_some() || owner.is_some_and(|owner| owner != package.name) {
            continue;
        }
        for edge in &package.dependencies {
            let mut parts = edge.split_whitespace();
            let (Some(name), Some(version)) = (parts.next(), parts.next()) else {
                continue;
            };
            if let Some(entry) = crates.get_mut(name) {
                entry.direct.push(version.to_string());
            }
        }
    }
    crates
}

/// Every version `name` is required at by a parsed `Cargo.toml`, across the
/// normal, dev, build, target-specific and workspace dependency tables.
///
/// One crate can appear in several tables at incompatible majors, so the
/// answers are collected rather than stopping at the first.
fn manifest_requirements(manifest: &toml::Table, name: &str) -> Vec<String> {
    const TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

    fn requirement_of(table: &toml::Value, name: &str) -> Option<String> {
        match table.get(name)? {
            toml::Value::String(version) => Some(version.clone()),
            entry => entry.get("version")?.as_str().map(str::to_string),
        }
    }

    let mut scopes: Vec<&toml::Value> = vec![manifest.get("workspace")]
        .into_iter()
        .flatten()
        .collect();
    if let Some(toml::Value::Table(targets)) = manifest.get("target") {
        scopes.extend(targets.values());
    }

    let mut requirements = Vec::new();
    for table in TABLES {
        if let Some(deps) = manifest.get(table)
            && let Some(requirement) = requirement_of(deps, name)
        {
            requirements.push(requirement);
        }
    }
    for scope in scopes {
        for table in TABLES {
            if let Some(deps) = scope.get(table)
                && let Some(requirement) = requirement_of(deps, name)
            {
                requirements.push(requirement);
            }
        }
    }
    requirements
}

/// The locked versions `cargo update -p` should be pointed at for one crate.
///
/// A requirement identifies a locked entry by its compatibility key. When the
/// manifest declares the crate at several keys, the entries to move are the
/// ones their own requirement has outgrown, since those are the declarations
/// `upd` just rewrote; a declaration the lockfile still satisfies is left
/// alone. A declaration whose key the lockfile does not carry at all has just
/// crossed a compatibility boundary, and is anchored on the entry it left
/// behind, which the lockfile's own dependency edges name. Falls back to every
/// entry a declaration claims, and to nothing at all when even that is unclear,
/// so the caller can hand the ambiguity back to cargo rather than guess.
fn locked_entries_to_update<'a>(requirements: &[String], locked: &'a LockedCrate) -> Vec<&'a str> {
    let below = |floor: &str| -> Vec<&'a str> {
        let floor = floor.to_string();
        locked
            .versions
            .iter()
            .map(String::as_str)
            .filter(|version| {
                crate::version::compare::compare_versions(version, &floor)
                    == std::cmp::Ordering::Less
            })
            .collect()
    };
    let highest = |versions: Vec<&'a str>| -> Option<&'a str> {
        versions
            .into_iter()
            .max_by(|a, b| crate::version::compare::compare_versions(a, b))
    };
    let is_direct = |version: &&str| locked.direct.iter().any(|edge| edge == version);

    let mut matched: Vec<&str> = Vec::new();
    let mut stale: Vec<&str> = Vec::new();
    let mut unsatisfied: Vec<&str> = Vec::new();

    for requirement in requirements {
        // Only a declaration upd can rewrite can have outgrown its locked
        // entry, so only one of those anchors the update. A ceiling or an
        // exclusive bound is left standing by every updater, and reading its
        // version as a floor points `cargo update` at a compatibility key
        // nothing in this manifest moved.
        let Some(floor) = specifier_floor(requirement, 0).filter(|f| f.raisable) else {
            continue;
        };
        let floor = &requirement[floor.range];
        let Some(key) = cargo_compat_key(floor) else {
            continue;
        };
        let candidates: Vec<&str> = locked
            .versions
            .iter()
            .map(String::as_str)
            .filter(|version| cargo_compat_key(version) == Some(key))
            .collect();
        // More than one candidate means same-key entries from different sources,
        // which only a dependency edge can tell apart. Without one the choice
        // would be a guess, so the whole name goes back to cargo.
        let version = match candidates.as_slice() {
            [] => {
                unsatisfied.push(floor);
                continue;
            }
            [only] => *only,
            many => match many.iter().copied().filter(is_direct).collect::<Vec<_>>()[..] {
                [only] => only,
                _ => return Vec::new(),
            },
        };
        if !matched.contains(&version) {
            matched.push(version);
        }
        if crate::version::compare::compare_versions(version, floor) == std::cmp::Ordering::Less
            && !stale.contains(&version)
        {
            stale.push(version);
        }
    }

    // Cargo has to add a version no locked entry can satisfy whatever it is
    // told, so the spec only has to name an entry unambiguously enough for cargo
    // to re-resolve from. The entry the rewritten declaration moved off is the
    // one the lockfile still records as a direct edge; failing that, the version
    // nearest below the floor, preferring one no other declaration still claims
    // so an unchanged sibling declaration keeps its own entry.
    for floor in unsatisfied {
        let unclaimed: Vec<&str> = below(floor)
            .into_iter()
            .filter(|version| !matched.contains(version))
            .collect();
        let anchor = highest(unclaimed.iter().copied().filter(is_direct).collect())
            .or_else(|| highest(unclaimed))
            .or_else(|| highest(below(floor)));
        if let Some(anchor) = anchor
            && !stale.contains(&anchor)
        {
            stale.push(anchor);
        }
    }

    if !stale.is_empty() {
        return stale;
    }
    // Nothing moved, so every entry a declaration claims is named anyway: the
    // spec is unambiguous and cargo treats it as a no-op, where the bare name
    // would be refused outright.
    matched
}

/// Build the `-p` specs for `cargo update` from the names `upd` just rewrote.
///
/// A bare name is ambiguous when the lockfile carries two semver-incompatible
/// versions of one crate, a direct `2.x` beside a transitive `1.x`, and cargo
/// refuses the entire command rather than guess which one is meant. Those names
/// are qualified with the locked version the manifest asks for, or, when a
/// cross-major bump has left the manifest asking for a version the lockfile
/// does not carry at all, with the entry the lockfile still records as a direct
/// edge. Every other name stays bare, and so does one whose entry cannot be
/// singled out, leaving cargo to report the ambiguity itself.
fn cargo_update_specs(manifest_path: &Path, lock_path: &Path, changed: &[String]) -> Vec<String> {
    let manifest = std::fs::read_to_string(manifest_path)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok());
    let owner = manifest
        .as_ref()
        .and_then(|doc| doc.get("package")?.get("name")?.as_str());
    let locked = locked_versions(lock_path, owner);

    changed
        .iter()
        .flat_map(|name| {
            let Some(entry) = locked.get(name) else {
                return vec![name.clone()];
            };
            if entry.versions.len() < 2 {
                return vec![name.clone()];
            }
            let requirements = manifest
                .as_ref()
                .map(|doc| manifest_requirements(doc, name))
                .unwrap_or_default();

            match locked_entries_to_update(&requirements, entry).as_slice() {
                [] => vec![name.clone()],
                entries => entries
                    .iter()
                    .map(|version| format!("{name}@{version}"))
                    .collect(),
            }
        })
        .collect()
}

/// Build the `cargo update -p {package}@{locked} --precise {precise}` args.
///
/// Extracted so the arg construction can be asserted without spawning
/// `cargo`, mirroring how [`LockfileType::command`] is tested.
fn cargo_precise_args(package: &str, locked: &str, precise: &str) -> Vec<String> {
    vec![
        "update".to_string(),
        "-p".to_string(),
        format!("{package}@{locked}"),
        "--precise".to_string(),
        precise.to_string(),
    ]
}

/// Pin one transitive crate to an exact version with
/// `cargo update -p {package}@{locked} --precise {precise}`, run in
/// `lock_dir`. The `name@version` spec disambiguates duplicate versions of
/// the same crate in the dependency graph. Other crates the command moved to
/// an older release without needing to are put back. Returns the same
/// [`RegenOutcome`] shape as [`regenerate_lockfile`] so callers report
/// tool-missing and failure uniformly.
pub(crate) fn cargo_update_precise(
    lock_dir: &Path,
    package: &str,
    locked: &str,
    precise: &str,
    verbose: bool,
) -> RegenOutcome {
    let lockfile = LockfileType::CargoLock;
    let args = cargo_precise_args(package, locked, precise);

    if !tool_available("cargo") {
        return RegenOutcome::ToolMissing {
            lockfile,
            tool: "cargo",
        };
    }

    if verbose {
        println!(
            "{}",
            format!(
                "Running `cargo {}` in {}...",
                args.join(" "),
                crate::path_display::display_path(lock_dir)
            )
            .cyan()
        );
    }

    let lock_path = lock_dir.join(lockfile.filename());
    let before = std::fs::read(&lock_path).ok();
    let output = match tool_command("cargo")
        .args(&args)
        .current_dir(lock_dir)
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            return RegenOutcome::Failed {
                lockfile,
                message: format!("Failed to run `cargo`: {e}"),
            };
        }
    };

    if output.status.success() {
        let undone = before.map_or(Ok(()), |before| {
            undo_downgrades(&lock_path, &before, &[package.to_string()], verbose)
        });
        match undone {
            Ok(()) => RegenOutcome::Ok(lockfile),
            Err(message) => RegenOutcome::Failed { lockfile, message },
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        RegenOutcome::Failed {
            lockfile,
            message: format!(
                "Failed to run `cargo {}`: {}",
                args.join(" "),
                stderr.trim()
            ),
        }
    }
}

/// The result of running lockfile regeneration for a single manifest path.
#[derive(Debug, Default)]
pub struct LockfileRegenResult {
    /// Outcomes for each lockfile that was attempted (or found missing).
    pub outcomes: Vec<RegenOutcome>,
    /// True if the manifest had no associated lockfiles to regenerate.
    pub no_lockfiles: bool,
    /// How far each successful refresh under a cooldown kept to it.
    pub gates: Vec<GateReport>,
}

impl LockfileRegenResult {
    /// Returns all hard-error messages (tool missing or command failed).
    pub fn error_messages(&self) -> Vec<String> {
        self.outcomes
            .iter()
            .filter_map(|o| o.error_message())
            .collect()
    }
}

/// Regenerate all lockfiles for a manifest, returning a structured result.
///
/// `changed` is the list of package names that `upd` just rewrote in the
/// corresponding manifest. It is forwarded to each [`regenerate_lockfile`]
/// call so ecosystems that support targeted commands only touch the packages
/// that actually changed.
///
/// The refresh is there to get rid of the releases of `changed` that were
/// locked, as for a security fix, so a `Cargo.lock` does not keep one of them
/// for another crate that could still use it.
///
/// If no lockfiles are detected the caller is responsible for emitting the
/// `note:` skip message; this function sets `no_lockfiles = true` to signal
/// that.
pub fn regenerate_lockfiles(
    manifest_path: &Path,
    changed: &[String],
    gate: Option<RefreshGate>,
    verbose: bool,
) -> LockfileRegenResult {
    let lockfiles = detect_lockfiles(manifest_path);

    if lockfiles.is_empty() {
        return LockfileRegenResult {
            no_lockfiles: true,
            ..LockfileRegenResult::default()
        };
    }

    let mut result = LockfileRegenResult::default();
    for lockfile in lockfiles {
        let relock = regenerate_at_lockfile(
            manifest_path,
            lockfile,
            containing_dir(manifest_path).join(lockfile.filename()),
            changed,
            changed,
            gate,
            verbose,
        );
        result.outcomes.push(relock.outcome);
        result.gates.extend(relock.gate);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn uv_commands_drop_inherited_project_redirection() {
        let removed = |tool: &str| -> Vec<String> {
            tool_command(tool)
                .get_envs()
                .filter(|(_, value)| value.is_none())
                .map(|(key, _)| key.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(removed("uv"), ["UV_PROJECT", "UV_WORKING_DIR"]);
        assert!(removed("npm").is_empty());
        assert!(removed("cargo").is_empty());
    }

    /// Every lockfile tool spawn goes through [`tool_command`], so none can
    /// inherit a uv project redirection. A process spawn anywhere else in
    /// the crate must be one this list knows runs no lockfile tool.
    #[test]
    fn lockfile_tools_are_spawned_only_through_tool_command() {
        fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    out.push(path);
                }
            }
        }
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&src, &mut files);
        let needle = ["Command", "::new("].concat();
        let mut spawning: Vec<(String, usize)> = files
            .iter()
            .filter_map(|path| {
                let count = fs::read_to_string(path).unwrap().matches(&needle).count();
                let relative = path.strip_prefix(&src).unwrap().to_string_lossy();
                (count > 0).then(|| (relative.replace('\\', "/"), count))
            })
            .collect();
        spawning.sort();
        let expected: Vec<(String, usize)> = [
            // cli shim re-executing upd itself
            ("bin/upd-cli.rs", 2),
            // git and the job's shell commands
            ("gitlab/git.rs", 1),
            ("gitlab/plan.rs", 3),
            // tool_command itself, the one lockfile tool spawn
            ("lockfile.rs", 1),
            // cargo in the tests for nested Cargo lockfiles
            ("nested_lock.rs", 2),
            // docker credential helpers
            ("registry/docker_credentials.rs", 2),
            // gh auth token
            ("registry/github_releases.rs", 1),
            // nix flake lock
            ("updater/flake_lock.rs", 1),
        ]
        .into_iter()
        .map(|(path, count)| (path.to_string(), count))
        .collect();
        assert_eq!(spawning, expected);
    }

    #[test]
    fn every_format_is_listed_once_and_found_by_its_file_name() {
        // The match has no wildcard: a new variant stops this test from
        // compiling until it is counted here and added to ALL.
        let listed = |kind: LockfileType| match kind {
            LockfileType::PoetryLock
            | LockfileType::UvLock
            | LockfileType::PackageLockJson
            | LockfileType::NpmShrinkwrap
            | LockfileType::YarnLock
            | LockfileType::PnpmLock
            | LockfileType::BunLock
            | LockfileType::BunLockb
            | LockfileType::DenoLock
            | LockfileType::BloodLock
            | LockfileType::CargoLock
            | LockfileType::GoSum
            | LockfileType::GemfileLock
            | LockfileType::PackagesLockJson
            | LockfileType::TerraformLock
            | LockfileType::ActionsLock => 16,
        };
        let distinct: std::collections::HashSet<_> = LockfileType::ALL.into_iter().collect();
        assert_eq!(distinct.len(), listed(LockfileType::UvLock));
        for kind in LockfileType::ALL {
            assert_eq!(LockfileType::from_filename(kind.filename()), Some(kind));
        }
        assert_eq!(LockfileType::from_filename("pyproject.toml"), None);
        assert_eq!(LockfileType::from_filename("sub/uv.lock"), None);
    }

    /// Write a Cargo project whose lockfile holds two majors of `thiserror`
    /// and one `serde`, and answer the `-p` specs for updating both.
    fn specs_for(manifest_body: &str) -> Vec<String> {
        specs_for_lock(
            manifest_body,
            r#"version = 4

[[package]]
name = "serde"
version = "1.0.228"

[[package]]
name = "thiserror"
version = "1.0.69"

[[package]]
name = "thiserror"
version = "2.0.18"
"#,
        )
    }

    /// As [`specs_for`], with a lockfile the test writes itself.
    fn specs_for_lock(manifest_body: &str, lock_body: &str) -> Vec<String> {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        fs::write(&manifest, manifest_body).unwrap();
        fs::write(dir.path().join("Cargo.lock"), lock_body).unwrap();
        cargo_update_specs(
            &manifest,
            &dir.path().join("Cargo.lock"),
            &["serde".to_string(), "thiserror".to_string()],
        )
    }

    #[test]
    fn a_crate_locked_at_two_majors_is_qualified_by_the_one_its_manifest_admits() {
        let specs = specs_for("[dependencies]\nserde = \"1.0.229\"\nthiserror = \"2.0.20\"\n");
        // serde sits in the lockfile once, so the bare name is unambiguous.
        assert_eq!(specs, vec!["serde", "thiserror@2.0.18"]);
    }

    #[test]
    fn a_manifest_holding_the_older_major_qualifies_with_the_older_locked_entry() {
        // Guards against reading "ambiguous" as "take the newest": a manifest
        // deliberately on 1.x must move the 1.x entry, not the transitive 2.x.
        let specs = specs_for("[dependencies]\nserde = \"1.0.229\"\nthiserror = \"1.0.70\"\n");
        assert_eq!(specs, vec!["serde", "thiserror@1.0.69"]);
    }

    #[test]
    fn a_range_requirement_is_qualified_from_its_lower_bound() {
        let specs =
            specs_for("[dev-dependencies]\nserde = \"1.0.229\"\nthiserror = \">=1.0.70, <2.0\"\n");
        assert_eq!(specs, vec!["serde", "thiserror@1.0.69"]);
    }

    #[test]
    fn an_ambiguous_crate_absent_from_every_dependency_table_stays_bare() {
        let specs = specs_for("[dependencies]\nserde = \"1.0.229\"\n");
        assert_eq!(specs, vec!["serde", "thiserror"]);
    }

    #[test]
    fn a_crate_declared_at_two_majors_moves_only_the_declaration_the_lockfile_outgrew() {
        // `^1` is still satisfied by the locked 1.0.69, so the build-dependency
        // is the one that just moved and the only entry cargo should be given.
        let specs = specs_for(concat!(
            "[dependencies]\nserde = \"1.0.229\"\nthiserror = \"^1\"\n",
            "[build-dependencies]\nthiserror = \"2.0.20\"\n",
        ));
        assert_eq!(specs, vec!["serde", "thiserror@2.0.18"]);
    }

    #[test]
    fn a_crate_whose_every_declaration_moved_names_each_locked_entry() {
        let specs = specs_for(concat!(
            "[dependencies]\nserde = \"1.0.229\"\nthiserror = \"1.0.70\"\n",
            "[target.'cfg(unix)'.dependencies]\nthiserror = \"2.0.20\"\n",
        ));
        assert_eq!(specs, vec!["serde", "thiserror@1.0.69", "thiserror@2.0.18"]);
    }

    #[test]
    fn a_crate_whose_declarations_the_lockfile_already_satisfies_still_names_each_entry() {
        let specs = specs_for(concat!(
            "[dependencies]\nserde = \"1.0.228\"\nthiserror = \"1.0.69\"\n",
            "[build-dependencies]\nthiserror = \"2.0.18\"\n",
        ));
        assert_eq!(specs, vec!["serde", "thiserror@1.0.69", "thiserror@2.0.18"]);
    }

    #[test]
    fn an_unchanged_declaration_keeps_its_entry_when_a_sibling_crosses_a_major() {
        let specs = specs_for(concat!(
            "[dependencies]\nserde = \"1.0.228\"\nthiserror = \"2.0.18\"\n",
            "[build-dependencies]\nthiserror = \"3.0.1\"\n",
        ));
        assert_eq!(specs, vec!["serde", "thiserror@1.0.69"]);
    }

    /// A ceiling is left standing by every updater, so it cannot have outgrown
    /// its locked entry and must not name one. Read as a floor, `<3.0` asks for
    /// a compatibility key the lockfile does not carry, and the entry nearest
    /// below it gets updated on behalf of a declaration nothing rewrote.
    #[test]
    fn a_declaration_upd_cannot_rewrite_does_not_name_a_locked_entry() {
        let specs = specs_for(concat!(
            "[dependencies]\nserde = \"1.0.229\"\nthiserror = \"1.0.70\"\n",
            "[build-dependencies]\nthiserror = \"<3.0\"\n",
        ));
        assert_eq!(specs, vec!["serde", "thiserror@1.0.69"]);
    }

    /// Nor may one claim an entry, which would push a real cross-major jump onto
    /// a different entry: the `<2.0` build-dependency reads as claiming 2.0.18,
    /// leaving the 2.x -> 3.x bump anchored on the 1.x transitive copy.
    #[test]
    fn a_declaration_upd_cannot_rewrite_does_not_displace_a_major_jumps_anchor() {
        let specs = specs_for(concat!(
            "[dependencies]\nserde = \"1.0.229\"\nthiserror = \"3.0.1\"\n",
            "[build-dependencies]\nthiserror = \"<2.0\"\n",
        ));
        assert_eq!(specs, vec!["serde", "thiserror@2.0.18"]);
    }

    /// A lockfile whose workspace member depends on `thiserror` at the version
    /// `edge` names, beside a transitive copy of the other major.
    fn lock_with_direct_edge(edge: &str) -> String {
        format!(
            r#"version = 4

[[package]]
name = "fixture"
version = "0.1.0"
dependencies = [
 "serde",
 "thiserror {edge}",
]

[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "thiserror 2.0.18",
]

[[package]]
name = "thiserror"
version = "1.0.69"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "thiserror"
version = "2.0.18"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#
        )
    }

    #[test]
    fn a_major_jump_anchors_on_the_entry_the_lockfile_calls_direct() {
        let specs = specs_for_lock(
            "[dependencies]\nserde = \"1.0.228\"\nthiserror = \"3.0.1\"\n",
            &lock_with_direct_edge("1.0.69"),
        );
        // 2.0.18 sits nearer below 3.0.1, but 1.0.69 is the copy the manifest
        // declared before the jump, so the transitive 2.x is left alone.
        assert_eq!(specs, vec!["serde", "thiserror@1.0.69"]);
    }

    #[test]
    fn same_key_entries_are_told_apart_by_the_direct_edge() {
        let lock = r#"version = 4

[[package]]
name = "fixture"
version = "0.1.0"
dependencies = [
 "serde",
 "thiserror 1.1.0",
]

[[package]]
name = "sibling"
version = "0.1.0"
dependencies = [
 "thiserror 1.0.69",
]

[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "thiserror"
version = "1.0.69"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "thiserror"
version = "1.1.0"
source = "git+https://example.invalid/thiserror#0c0ffee"
"#;
        let specs = specs_for_lock(
            concat!(
                "[package]\nname = \"fixture\"\n",
                "[dependencies]\nserde = \"1.0.228\"\nthiserror = \"1.2.0\"\n",
            ),
            lock,
        );
        // The sibling member reaches the other copy, which is not this
        // manifest's edge to follow.
        assert_eq!(specs, vec!["serde", "thiserror@1.1.0"]);
    }

    #[test]
    fn a_sibling_members_edge_does_not_anchor_this_manifests_jump() {
        let lock = r#"version = 4

[[package]]
name = "fixture"
version = "0.1.0"
dependencies = [
 "serde",
 "thiserror 1.0.69",
]

[[package]]
name = "sibling"
version = "0.1.0"
dependencies = [
 "thiserror 2.0.18",
]

[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "thiserror"
version = "1.0.69"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "thiserror"
version = "2.0.18"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
        let specs = specs_for_lock(
            concat!(
                "[package]\nname = \"fixture\"\n",
                "[dependencies]\nserde = \"1.0.228\"\nthiserror = \"3.0.1\"\n",
            ),
            lock,
        );
        assert_eq!(specs, vec!["serde", "thiserror@1.0.69"]);
    }

    #[test]
    fn same_key_entries_no_edge_tells_apart_stay_bare() {
        let lock = r#"version = 4

[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "thiserror"
version = "1.0.69"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "thiserror"
version = "1.1.0"
source = "git+https://example.invalid/thiserror#0c0ffee"
"#;
        let specs = specs_for_lock(
            "[dependencies]\nserde = \"1.0.228\"\nthiserror = \"1.2.0\"\n",
            lock,
        );
        assert_eq!(specs, vec!["serde", "thiserror"]);
    }

    #[test]
    fn cargo_compat_key_separates_versions_that_can_share_a_lockfile() {
        assert_eq!(cargo_compat_key("1.0.69"), Some((0, 1)));
        assert_eq!(cargo_compat_key("2.0.18"), Some((0, 2)));
        assert_eq!(cargo_compat_key("0.39.6"), Some((1, 39)));
        assert_eq!(cargo_compat_key("0.38.1"), Some((1, 38)));
        assert_eq!(cargo_compat_key("0.0.5"), Some((2, 5)));
        assert_eq!(cargo_compat_key("2.0"), Some((0, 2)));
        assert_eq!(cargo_compat_key("1.0.0-rc.1"), Some((0, 1)));
        assert_eq!(cargo_compat_key("x.y.z"), None);
    }

    #[test]
    fn a_requirement_no_locked_major_satisfies_anchors_on_the_nearest_lower_entry() {
        let specs = specs_for(
            r#"[package]
name = "fixture"

[dependencies]
serde = "1.0.228"
thiserror = "3.0.1"
"#,
        );
        assert_eq!(specs, vec!["serde", "thiserror@2.0.18"]);
    }

    #[test]
    fn a_requirement_below_every_locked_entry_stays_bare() {
        let specs = specs_for(
            r#"[package]
name = "fixture"

[dependencies]
serde = "1.0.228"
thiserror = "0.9.1"
"#,
        );
        assert_eq!(specs, vec!["serde", "thiserror"]);
    }

    #[test]
    fn poetry_major_reads_both_version_line_shapes() {
        assert_eq!(poetry_major("Poetry (version 2.2.1)"), Some(2));
        assert_eq!(poetry_major("Poetry (version 1.8.5)\n"), Some(1));
        assert_eq!(poetry_major("Poetry version 1.1.15"), Some(1));
        assert_eq!(poetry_major(""), None);
        assert_eq!(poetry_major("poetry: command not found"), None);
        assert_eq!(poetry_major("Poetry (version unknown)"), None);
    }

    /// Poetry 2 removed `--no-update`, and no later major brings it back.
    #[test]
    fn poetry_2_and_later_lock_commands_drop_the_removed_no_update_flag() {
        for probe in ["Poetry (version 2.2.1)", "Poetry (version 3.0.0)"] {
            let (cmd, args) = LockfileType::PoetryLock.command_for(&[], Some(probe));
            assert_eq!(cmd, "poetry");
            assert_eq!(args, vec!["lock"], "{probe}");
        }
    }

    /// Poetry 1 needs `--no-update` to keep the lock minimal, and a version
    /// upd cannot read gets the same form: on Poetry 2 it fails loudly, where
    /// the bare `poetry lock` on Poetry 1 would silently refresh every package.
    #[test]
    fn poetry_1_and_an_unreadable_version_keep_no_update() {
        for probe in [Some("Poetry (version 1.8.5)"), Some("garbage"), None] {
            let (_, args) = LockfileType::PoetryLock.command_for(&[], probe);
            assert_eq!(args, vec!["lock", "--no-update"], "{probe:?}");
        }
    }

    #[test]
    fn bun_relock_only_writes_the_lockfile() {
        for lockfile in [LockfileType::BunLock, LockfileType::BunLockb] {
            let (cmd, args) = lockfile.command(&["react".to_string()]);
            assert_eq!(cmd, "bun", "{lockfile:?}");
            assert_eq!(args, vec!["install", "--lockfile-only"], "{lockfile:?}");
        }
    }

    #[test]
    fn detect_bun_text_lockfile() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        fs::write(&manifest, "{}").unwrap();
        fs::write(dir.path().join("bun.lock"), "{}").unwrap();

        assert_eq!(detect_lockfiles(&manifest), vec![LockfileType::BunLock]);
    }

    /// bun reads `bun.lock` when both formats exist, so only the text lockfile
    /// is reported and the refresh command runs once.
    #[test]
    fn detect_prefers_bun_text_lockfile_over_binary() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        fs::write(&manifest, "{}").unwrap();
        fs::write(dir.path().join("bun.lock"), "{}").unwrap();
        fs::write(dir.path().join("bun.lockb"), "").unwrap();

        assert_eq!(detect_lockfiles(&manifest), vec![LockfileType::BunLock]);
    }

    #[test]
    fn lockfile_paths_for_names_every_detected_lockfile_beside_the_manifest() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("pyproject.toml");
        fs::write(&manifest, "[project]\n").unwrap();
        fs::write(dir.path().join("poetry.lock"), "").unwrap();
        fs::write(dir.path().join("uv.lock"), "").unwrap();

        assert_eq!(
            lockfile_paths_for(&manifest),
            vec![dir.path().join("poetry.lock"), dir.path().join("uv.lock")]
        );
    }

    #[test]
    fn snapshot_restores_bytes_and_removes_files_it_captured_as_absent() {
        let dir = tempdir().unwrap();
        let present = dir.path().join("present");
        let absent = dir.path().join("absent");
        fs::write(&present, "before").unwrap();

        let snapshot = Snapshot::capture(&[present.clone(), absent.clone()]);
        fs::write(&present, "after").unwrap();
        fs::write(&absent, "created").unwrap();

        assert!(snapshot.restore().is_empty());
        assert_eq!(fs::read_to_string(&present).unwrap(), "before");
        assert!(!absent.exists(), "a file absent at capture is removed");
    }

    /// A file whose bytes never changed is not rewritten: restoring a
    /// group must not touch the manifests in it that the run left alone.
    /// A read-only file makes the difference observable, since a rewrite
    /// would fail on it.
    #[cfg(unix)]
    #[test]
    fn snapshot_does_not_rewrite_a_file_whose_bytes_did_not_change() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let untouched = dir.path().join("untouched");
        fs::write(&untouched, "same").unwrap();
        let snapshot = Snapshot::capture(std::slice::from_ref(&untouched));
        fs::set_permissions(&untouched, fs::Permissions::from_mode(0o444)).unwrap();

        let failures = snapshot.restore();

        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(fs::read_to_string(&untouched).unwrap(), "same");
    }

    /// A path already held keeps the bytes from its first capture: the
    /// manifest is captured before the updaters write and the lockfiles just
    /// before the refresh, and the later capture must not overwrite the
    /// earlier one with the rewritten manifest.
    #[test]
    fn snapshot_extend_keeps_the_first_capture_of_a_path() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("manifest");
        let lock = dir.path().join("lock");
        fs::write(&manifest, "v1").unwrap();
        fs::write(&lock, "lock-v1").unwrap();

        let mut snapshot = Snapshot::capture(std::slice::from_ref(&manifest));
        fs::write(&manifest, "v2").unwrap();
        snapshot.extend(&[manifest.clone(), lock.clone()]);
        fs::write(&manifest, "v3").unwrap();
        fs::write(&lock, "lock-v2").unwrap();

        assert!(snapshot.restore().is_empty());
        assert_eq!(fs::read_to_string(&manifest).unwrap(), "v1");
        assert_eq!(fs::read_to_string(&lock).unwrap(), "lock-v1");
    }

    /// A file that exists but cannot be read is neither deleted nor
    /// overwritten on restore; the failure is reported instead, because an
    /// unreadable file and an absent one are different facts.
    #[cfg(unix)]
    #[test]
    fn snapshot_leaves_a_file_it_could_not_read_alone_and_reports_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let secret = dir.path().join("secret");
        fs::write(&secret, "original").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&secret).is_ok() {
            // Running as root: the permission bits do not apply, so the
            // unreadable case cannot be produced here.
            return;
        }

        let snapshot = Snapshot::capture(std::slice::from_ref(&secret));
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&secret, "changed").unwrap();

        let failures = snapshot.restore();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(failures[0].path, secret);
        let rendered = failures[0].to_string();
        assert!(
            rendered.contains("secret was not restored: ")
                && rendered.contains("could not be read before the run"),
            "{rendered}"
        );
        assert_eq!(fs::read_to_string(&secret).unwrap(), "changed");
    }

    #[test]
    fn test_lockfile_type_filename() {
        assert_eq!(LockfileType::PoetryLock.filename(), "poetry.lock");
        assert_eq!(LockfileType::UvLock.filename(), "uv.lock");
        assert_eq!(
            LockfileType::PackageLockJson.filename(),
            "package-lock.json"
        );
        assert_eq!(LockfileType::YarnLock.filename(), "yarn.lock");
        assert_eq!(LockfileType::PnpmLock.filename(), "pnpm-lock.yaml");
        assert_eq!(LockfileType::BunLock.filename(), "bun.lock");
        assert_eq!(LockfileType::BunLockb.filename(), "bun.lockb");
        assert_eq!(LockfileType::CargoLock.filename(), "Cargo.lock");
        assert_eq!(LockfileType::GoSum.filename(), "go.sum");
    }

    #[test]
    fn test_lockfile_type_command() {
        let (cmd, args) = LockfileType::PoetryLock.command(&[]);
        assert_eq!(cmd, "poetry");
        assert_eq!(args, &["lock", "--no-update"]);

        let (cmd, args) = LockfileType::UvLock.command(&[]);
        assert_eq!(cmd, "uv");
        assert_eq!(args, &["lock"]);
    }

    #[test]
    fn test_cargo_precise_args() {
        let args = cargo_precise_args("examplecrate", "1.0.0", "1.2.0");
        assert_eq!(
            args,
            vec!["update", "-p", "examplecrate@1.0.0", "--precise", "1.2.0"]
        );
    }

    #[test]
    fn test_package_lock_json_uses_package_lock_only_flag() {
        let (cmd, args) = LockfileType::PackageLockJson.command(&["react".to_string()]);
        assert_eq!(cmd, "npm");
        assert_eq!(
            args,
            vec!["install", "--package-lock-only", "--ignore-scripts"]
        );
    }

    #[test]
    fn npm_relock_commands_ignore_scripts() {
        let (cmd, args) = LockfileType::PackageLockJson.command(&[]);
        assert_eq!(cmd, "npm");
        assert!(args.contains(&"--ignore-scripts".to_string()));
        let (cmd, args) = LockfileType::NpmShrinkwrap.command(&[]);
        assert_eq!(cmd, "npm");
        assert!(args.contains(&"--package-lock-only".to_string()));
        assert!(args.contains(&"--ignore-scripts".to_string()));
    }

    #[test]
    fn test_pnpm_lock_uses_lockfile_only_flag() {
        let (cmd, args) = LockfileType::PnpmLock.command(&["react".to_string()]);
        assert_eq!(cmd, "pnpm");
        assert_eq!(args, vec!["install", "--lockfile-only"]);
    }

    #[test]
    fn test_yarn_lock_uses_mode_update_lockfile_flag() {
        // Yarn Berry (2+) supports --mode update-lockfile; it is the only
        // documented flag that refreshes the lockfile without running install
        // scripts.
        let (cmd, args) = LockfileType::YarnLock.command(&["react".to_string()]);
        assert_eq!(cmd, "yarn");
        assert_eq!(args, vec!["install", "--mode", "update-lockfile"]);
    }

    #[test]
    fn test_cargo_lock_passes_each_changed_package_to_update_p() {
        let changed = vec!["serde".to_string(), "tokio".to_string()];
        let (cmd, args) = LockfileType::CargoLock.command(&changed);
        assert_eq!(cmd, "cargo");
        assert_eq!(args, vec!["update", "-p", "serde", "-p", "tokio"]);
    }

    #[test]
    fn test_cargo_lock_with_empty_changed_list_stays_workspace_broad() {
        // Defensive: an empty changed list should never reach command() from the
        // update path, but if it does (e.g. the `upd lock` subcommand) we emit the
        // broad workspace update so nothing silently regresses.
        let (cmd, args) = LockfileType::CargoLock.command(&[]);
        assert_eq!(cmd, "cargo");
        assert_eq!(args, vec!["update", "--workspace"]);
    }

    #[test]
    fn test_gemfile_lock_uses_bundle_lock_update_with_changed_packages() {
        let changed = vec!["rails".to_string(), "pg".to_string()];
        let (cmd, args) = LockfileType::GemfileLock.command(&changed);
        assert_eq!(cmd, "bundle");
        assert_eq!(args, vec!["lock", "--update", "rails", "pg"]);
    }

    #[test]
    fn test_gemfile_lock_with_empty_changed_list_uses_plain_bundle_lock() {
        // Without targeted packages, `bundle lock --update` would bump every gem;
        // we emit plain `bundle lock` (refreshes against the current Gemfile
        // without bumping anything).
        let (cmd, args) = LockfileType::GemfileLock.command(&[]);
        assert_eq!(cmd, "bundle");
        assert_eq!(args, vec!["lock"]);
    }

    #[test]
    fn test_go_sum_falls_back_to_mod_tidy_regardless_of_changed_list() {
        let (cmd, args) = LockfileType::GoSum.command(&["golang.org/x/net".to_string()]);
        assert_eq!(cmd, "go");
        assert_eq!(args, vec!["mod", "tidy"]);
    }

    #[test]
    fn test_packages_lock_json_falls_back_to_dotnet_restore() {
        let (cmd, args) = LockfileType::PackagesLockJson.command(&["Newtonsoft.Json".to_string()]);
        assert_eq!(cmd, "dotnet");
        assert_eq!(args, vec!["restore"]);
    }

    #[test]
    fn test_terraform_lock_falls_back_to_providers_lock() {
        let (cmd, args) = LockfileType::TerraformLock.command(&["hashicorp/aws".to_string()]);
        assert_eq!(cmd, "terraform");
        assert_eq!(args, vec!["providers", "lock"]);
    }

    #[test]
    fn test_lockfile_type_manifest() {
        assert_eq!(LockfileType::PoetryLock.manifest(), "pyproject.toml");
        assert_eq!(LockfileType::UvLock.manifest(), "pyproject.toml");
        assert_eq!(LockfileType::PackageLockJson.manifest(), "package.json");
        assert_eq!(LockfileType::YarnLock.manifest(), "package.json");
        assert_eq!(LockfileType::PnpmLock.manifest(), "package.json");
        assert_eq!(LockfileType::BunLock.manifest(), "package.json");
        assert_eq!(LockfileType::BunLockb.manifest(), "package.json");
        assert_eq!(LockfileType::CargoLock.manifest(), "Cargo.toml");
        assert_eq!(LockfileType::GoSum.manifest(), "go.mod");
    }

    #[test]
    fn test_detect_lockfiles_poetry() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("pyproject.toml");
        let lockfile = dir.path().join("poetry.lock");

        fs::write(&manifest, "[tool.poetry]").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0], LockfileType::PoetryLock);
    }

    #[test]
    fn test_detect_lockfiles_uv() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("pyproject.toml");
        let lockfile = dir.path().join("uv.lock");

        fs::write(&manifest, "[project]").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0], LockfileType::UvLock);
    }

    #[test]
    fn test_detect_lockfiles_npm() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        let lockfile = dir.path().join("package-lock.json");

        fs::write(&manifest, "{}").unwrap();
        fs::write(&lockfile, "{}").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0], LockfileType::PackageLockJson);
    }

    #[test]
    fn detect_prefers_shrinkwrap_over_package_lock() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        std::fs::write(&manifest, "{}").unwrap();
        std::fs::write(dir.path().join("package-lock.json"), "{}").unwrap();
        std::fs::write(dir.path().join("npm-shrinkwrap.json"), "{}").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert!(detected.contains(&LockfileType::NpmShrinkwrap));
        assert!(
            !detected.contains(&LockfileType::PackageLockJson),
            "npm ignores package-lock.json when a shrinkwrap exists"
        );
    }

    #[test]
    fn detect_shrinkwrap_alone() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        std::fs::write(&manifest, "{}").unwrap();
        std::fs::write(dir.path().join("npm-shrinkwrap.json"), "{}").unwrap();
        assert!(detect_lockfiles(&manifest).contains(&LockfileType::NpmShrinkwrap));
    }

    #[test]
    fn test_detect_lockfiles_yarn() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        let lockfile = dir.path().join("yarn.lock");

        fs::write(&manifest, "{}").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0], LockfileType::YarnLock);
    }

    #[test]
    fn test_detect_lockfiles_pnpm() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        let lockfile = dir.path().join("pnpm-lock.yaml");

        fs::write(&manifest, "{}").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0], LockfileType::PnpmLock);
    }

    #[test]
    fn detect_bun_binary_lockfile() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        let lockfile = dir.path().join("bun.lockb");

        fs::write(&manifest, "{}").unwrap();
        fs::write(&lockfile, "").unwrap();

        assert_eq!(detect_lockfiles(&manifest), vec![LockfileType::BunLockb]);
    }

    #[test]
    fn test_detect_lockfiles_cargo() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        let lockfile = dir.path().join("Cargo.lock");

        fs::write(&manifest, "[package]").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0], LockfileType::CargoLock);
    }

    #[test]
    fn test_detect_lockfiles_go() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("go.mod");
        let lockfile = dir.path().join("go.sum");

        fs::write(&manifest, "module example").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0], LockfileType::GoSum);
    }

    #[test]
    fn test_detect_lockfiles_multiple() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");

        fs::write(&manifest, "{}").unwrap();
        fs::write(dir.path().join("package-lock.json"), "{}").unwrap();
        fs::write(dir.path().join("yarn.lock"), "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 2);
        assert!(detected.contains(&LockfileType::PackageLockJson));
        assert!(detected.contains(&LockfileType::YarnLock));
    }

    #[test]
    fn test_detect_lockfiles_none() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("pyproject.toml");
        fs::write(&manifest, "[project]").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert!(detected.is_empty());
    }

    #[test]
    fn test_detect_lockfiles_wrong_manifest() {
        // poetry.lock should only be detected for pyproject.toml, not package.json
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        let lockfile = dir.path().join("poetry.lock");

        fs::write(&manifest, "{}").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert!(detected.is_empty());
    }

    #[test]
    fn test_lockfile_type_gemfile_filename() {
        assert_eq!(LockfileType::GemfileLock.filename(), "Gemfile.lock");
    }

    #[test]
    fn test_lockfile_type_gemfile_manifest() {
        assert_eq!(LockfileType::GemfileLock.manifest(), "Gemfile");
    }

    #[test]
    fn test_detect_lockfiles_gemfile() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("Gemfile");
        let lockfile = dir.path().join("Gemfile.lock");

        fs::write(&manifest, "source 'https://rubygems.org'").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0], LockfileType::GemfileLock);
    }

    #[test]
    fn test_detect_lockfiles_gemfile_no_lockfile() {
        // Gemfile without Gemfile.lock should not detect any lockfile
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("Gemfile");

        fs::write(&manifest, "source 'https://rubygems.org'").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert!(detected.is_empty());
    }

    #[test]
    fn test_detect_lockfiles_gemfile_wrong_manifest() {
        // Gemfile.lock should only be detected for Gemfile, not for other manifests
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("pyproject.toml");
        let lockfile = dir.path().join("Gemfile.lock");

        fs::write(&manifest, "[project]").unwrap();
        fs::write(&lockfile, "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert!(detected.is_empty());
    }

    #[test]
    fn test_lockfile_type_packages_lock_json_filename() {
        assert_eq!(
            LockfileType::PackagesLockJson.filename(),
            "packages.lock.json"
        );
    }

    #[test]
    fn test_detect_lockfiles_packages_lock_json_for_csproj() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("App.csproj");
        fs::write(&manifest, "<Project/>").unwrap();
        fs::write(dir.path().join("packages.lock.json"), "{}").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected, vec![LockfileType::PackagesLockJson]);
    }

    #[test]
    fn test_detect_lockfiles_packages_lock_json_for_directory_packages_props() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("Directory.Packages.props");
        fs::write(&manifest, "<Project/>").unwrap();
        fs::write(dir.path().join("packages.lock.json"), "{}").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected, vec![LockfileType::PackagesLockJson]);
    }

    #[test]
    fn test_detect_lockfiles_packages_lock_json_ignored_without_dotnet_manifest() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        fs::write(&manifest, "{}").unwrap();
        fs::write(dir.path().join("packages.lock.json"), "{}").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert!(detected.is_empty());
    }

    #[test]
    fn test_lockfile_type_terraform_lock_hcl_filename() {
        assert_eq!(
            LockfileType::TerraformLock.filename(),
            ".terraform.lock.hcl"
        );
    }

    #[test]
    fn test_detect_lockfiles_terraform_lock_hcl_for_tf_file() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("main.tf");
        fs::write(&manifest, "").unwrap();
        fs::write(dir.path().join(".terraform.lock.hcl"), "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert_eq!(detected, vec![LockfileType::TerraformLock]);
    }

    #[test]
    fn test_detect_lockfiles_terraform_lock_hcl_ignored_without_tf() {
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        fs::write(&manifest, "[package]").unwrap();
        fs::write(dir.path().join(".terraform.lock.hcl"), "").unwrap();

        let detected = detect_lockfiles(&manifest);
        assert!(detected.is_empty());
    }

    // --- tool_available tests ---

    #[test]
    fn tool_available_returns_true_for_known_tools() {
        // These tools are reliably present in a standard Rust dev environment.
        assert!(
            tool_available("cargo"),
            "cargo should be on PATH in a Rust dev environment"
        );
    }

    #[test]
    fn tool_available_returns_false_for_nonexistent_tool() {
        assert!(
            !tool_available("__upd_nonexistent_tool_abc123__"),
            "a nonsense binary name should not be found on PATH"
        );
    }

    // --- containing_dir ---

    #[test]
    fn containing_dir_maps_bare_file_name_to_current_dir() {
        // Path::parent yields Some("") here; the empty path is not a usable
        // working directory and must come back as ".".
        assert_eq!(containing_dir(Path::new("Cargo.toml")), Path::new("."));
    }

    #[test]
    fn containing_dir_keeps_real_parents() {
        assert_eq!(
            containing_dir(Path::new("a/b/Cargo.toml")),
            Path::new("a/b")
        );
        assert_eq!(containing_dir(Path::new("./Cargo.toml")), Path::new("."));
        assert_eq!(
            containing_dir(Path::new("/tmp/Cargo.toml")),
            Path::new("/tmp")
        );
    }

    #[test]
    fn containing_dir_maps_parentless_paths_to_current_dir() {
        assert_eq!(containing_dir(Path::new("/")), Path::new("."));
    }

    // --- regenerate_lockfiles no-lockfile detection ---

    #[test]
    fn regenerate_lockfiles_no_lockfile_sets_flag() {
        // package.json with NO package-lock.json → no_lockfiles = true
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("package.json");
        fs::write(&manifest, "{}").unwrap();
        // Deliberately do NOT create package-lock.json

        let result = regenerate_lockfiles(&manifest, &[], None, false);
        assert!(
            result.no_lockfiles,
            "no_lockfiles should be true when no lockfile exists beside the manifest"
        );
        assert!(
            result.outcomes.is_empty(),
            "outcomes should be empty when no lockfile exists"
        );
    }

    #[test]
    fn regenerate_lockfiles_cargo_no_lockfile_sets_flag() {
        // Cargo.toml with NO Cargo.lock → no_lockfiles = true
        let dir = tempdir().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        fs::write(&manifest, "[package]").unwrap();
        // Deliberately do NOT create Cargo.lock

        let result = regenerate_lockfiles(&manifest, &[], None, false);
        assert!(
            result.no_lockfiles,
            "no_lockfiles should be true when Cargo.lock is absent"
        );
    }

    #[test]
    fn regen_outcome_tool_missing_is_error_with_message() {
        let outcome = RegenOutcome::ToolMissing {
            lockfile: LockfileType::PackageLockJson,
            tool: "npm",
        };
        assert!(outcome.is_error());
        let msg = outcome
            .error_message()
            .expect("ToolMissing should have an error message");
        assert!(
            msg.contains("npm"),
            "error message should mention the tool name"
        );
        assert!(
            msg.contains("package-lock.json"),
            "error message should mention the lockfile"
        );
    }

    #[test]
    fn regen_outcome_ok_is_not_error() {
        let outcome = RegenOutcome::Ok(LockfileType::CargoLock);
        assert!(!outcome.is_error());
        assert!(outcome.error_message().is_none());
    }

    #[test]
    fn regen_outcome_failed_is_error() {
        let outcome = RegenOutcome::Failed {
            lockfile: LockfileType::CargoLock,
            message: "exit status 1".to_string(),
        };
        assert!(outcome.is_error());
        assert!(outcome.error_message().is_some());
    }

    #[test]
    fn lockfile_regen_result_error_messages_collects_hard_errors() {
        let result = LockfileRegenResult {
            outcomes: vec![
                RegenOutcome::Ok(LockfileType::PoetryLock),
                RegenOutcome::ToolMissing {
                    lockfile: LockfileType::CargoLock,
                    tool: "cargo",
                },
                RegenOutcome::Failed {
                    lockfile: LockfileType::GoSum,
                    message: "exit 1".to_string(),
                },
            ],
            no_lockfiles: false,
            gates: Vec::new(),
        };
        let msgs = result.error_messages();
        assert_eq!(msgs.len(), 2, "only ToolMissing and Failed are errors");
        assert!(msgs[0].contains("cargo"));
        assert!(msgs[1].contains("exit 1"));
    }
}

#[cfg(test)]
mod uv_workspace_tests {
    use super::*;

    #[test]
    fn uv_ownership_requires_declared_membership_and_honors_exclusions() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        std::fs::write(
            root.join("pyproject.toml"),
            "[tool.uv.workspace]\nmembers=['packages/*']\nexclude=['packages/excluded']\n",
        )
        .unwrap();
        for name in [
            "packages/member",
            "packages/excluded",
            "tools/unrelated",
            "packages/member/nested",
        ] {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("pyproject.toml"), "[project]\nname='test'\n").unwrap();
        }
        assert_eq!(
            uv_workspace_root(&root.join("pyproject.toml")).unwrap(),
            Some(root.clone())
        );
        assert_eq!(
            uv_workspace_root(&root.join("packages/member/pyproject.toml")).unwrap(),
            Some(root.clone())
        );
        for name in [
            "packages/excluded",
            "tools/unrelated",
            "packages/member/nested",
        ] {
            assert!(
                uv_workspace_root(&root.join(name).join("pyproject.toml"))
                    .unwrap()
                    .is_none(),
                "{name}"
            );
        }
    }

    #[test]
    fn uv_ownership_does_not_walk_above_a_repository_boundary() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("pyproject.toml"),
            "[tool.uv.workspace]\nmembers=['inner']\n",
        )
        .unwrap();
        let inner = temp.path().join("inner");
        std::fs::create_dir_all(inner.join(".git")).unwrap();
        let manifest = inner.join("pyproject.toml");
        std::fs::write(&manifest, "[project]\nname='independent'\n").unwrap();
        assert!(uv_workspace_root(&manifest).unwrap().is_none());
    }

    #[test]
    fn a_snapshot_that_cannot_restore_a_file_is_rejected_before_writes() {
        let temp = tempfile::tempdir().unwrap();
        // A directory cannot be captured as file bytes on any supported OS.
        let snapshot = Snapshot::capture(&[temp.path().to_path_buf()]);
        assert!(snapshot.ensure_restorable().is_err());
    }
}

#[cfg(test)]
mod deno_workspace_tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(containing_dir(path)).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_member_refreshes_its_workspace_roots_lockfile() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(
            &root.join("deno.jsonc"),
            "{\n  // a comment\n  \"workspace\": [\"./listed\", \"./globbed/*\"]\n}\n",
        );
        write(&root.join("deno.lock"), "{}");
        for member in ["listed/deno.json", "globbed/one/deno.jsonc"] {
            write(&root.join(member), "{ \"imports\": {} }");
            assert_eq!(
                refreshed_lockfiles(&root.join(member)).unwrap(),
                (Some(root.join("deno.jsonc")), vec![LockfileType::DenoLock]),
                "{member}"
            );
        }
    }

    #[test]
    fn a_members_object_declares_a_workspace_too() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(
            &root.join("deno.json"),
            r#"{ "workspace": { "members": ["./pkg/"] } }"#,
        );
        write(&root.join("deno.lock"), "{}");
        write(&root.join("pkg/deno.json"), "{}");
        assert_eq!(
            refreshed_lockfiles(&root.join("pkg/deno.json")).unwrap(),
            (Some(root.join("deno.json")), vec![LockfileType::DenoLock])
        );
    }

    #[test]
    fn only_declared_members_belong_to_the_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(&root.join("deno.json"), r#"{ "workspace": ["./listed"] }"#);
        write(&root.join("deno.lock"), "{}");
        write(&root.join("unlisted/deno.json"), "{}");
        write(&root.join("unlisted/deno.lock"), "{}");
        write(&root.join("listed/nested/deno.json"), "{}");
        // An undeclared directory keeps its own lockfile, or none.
        assert_eq!(
            refreshed_lockfiles(&root.join("unlisted/deno.json")).unwrap(),
            (None, vec![LockfileType::DenoLock])
        );
        assert_eq!(
            refreshed_lockfiles(&root.join("listed/nested/deno.json")).unwrap(),
            (None, Vec::new())
        );
        // The root itself is found the ordinary way.
        assert_eq!(
            refreshed_lockfiles(&root.join("deno.json")).unwrap(),
            (None, vec![LockfileType::DenoLock])
        );
    }

    #[test]
    fn a_member_of_a_workspace_without_a_lockfile_refreshes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(&root.join("deno.json"), r#"{ "workspace": ["./a"] }"#);
        write(&root.join("a/deno.json"), "{}");
        // Deno reads only the root lockfile, so a stray one in the member
        // is not what a refresh would rewrite.
        write(&root.join("a/deno.lock"), "{}");
        assert_eq!(
            refreshed_lockfiles(&root.join("a/deno.json")).unwrap(),
            (None, Vec::new())
        );
    }

    #[test]
    fn the_search_stops_at_a_repository_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(&root.join("deno.json"), r#"{ "workspace": ["./inner"] }"#);
        write(&root.join("deno.lock"), "{}");
        std::fs::create_dir_all(root.join("inner/.git")).unwrap();
        write(&root.join("inner/deno.json"), "{}");
        assert_eq!(
            refreshed_lockfiles(&root.join("inner/deno.json")).unwrap(),
            (None, Vec::new())
        );
    }
}

#[cfg(test)]
mod cargo_workspace_tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(containing_dir(path)).unwrap();
        std::fs::write(path, text).unwrap();
    }

    const MEMBER: &str = "[package]\nname = \"m\"\nversion = \"0.1.0\"\n";

    fn workspace(root_manifest: &str) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(&root.join("Cargo.toml"), root_manifest);
        write(&root.join("Cargo.lock"), "version = 4\n");
        (temp, root)
    }

    #[test]
    fn a_member_refreshes_its_workspace_roots_lockfile() {
        let (_temp, root) = workspace("[workspace]\nmembers = [\"crates/*\", \"tools/one\"]\n");
        for member in ["crates/a/Cargo.toml", "tools/one/Cargo.toml"] {
            write(&root.join(member), MEMBER);
            assert_eq!(
                refreshed_lockfiles(&root.join(member)).unwrap(),
                (Some(root.join("Cargo.toml")), vec![LockfileType::CargoLock]),
                "{member}"
            );
        }
    }

    #[test]
    fn the_root_owns_its_lockfile_without_an_owner() {
        let (_temp, root) = workspace("[workspace]\nmembers = [\"crates/*\"]\n");
        assert_eq!(
            refreshed_lockfiles(&root.join("Cargo.toml")).unwrap(),
            (None, vec![LockfileType::CargoLock])
        );
    }

    #[test]
    fn excluded_and_undeclared_crates_keep_their_own_lockfile() {
        let (_temp, root) =
            workspace("[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/skip\"]\n");
        for crate_dir in ["crates/skip", "other"] {
            write(&root.join(crate_dir).join("Cargo.toml"), MEMBER);
            write(&root.join(crate_dir).join("Cargo.lock"), "version = 4\n");
            assert_eq!(
                refreshed_lockfiles(&root.join(crate_dir).join("Cargo.toml")).unwrap(),
                (None, vec![LockfileType::CargoLock]),
                "{crate_dir}"
            );
        }
    }

    #[test]
    fn a_nested_workspace_owns_its_members() {
        let (_temp, root) = workspace("[workspace]\nmembers = [\"crates/*\"]\n");
        write(
            &root.join("fuzz/Cargo.toml"),
            "[package]\nname = \"f\"\nversion = \"0.0.0\"\n\n[workspace]\nmembers = [\"inner\"]\n",
        );
        write(&root.join("fuzz/Cargo.lock"), "version = 4\n");
        write(&root.join("fuzz/inner/Cargo.toml"), MEMBER);
        assert_eq!(
            refreshed_lockfiles(&root.join("fuzz/inner/Cargo.toml")).unwrap(),
            (
                Some(root.join("fuzz/Cargo.toml")),
                vec![LockfileType::CargoLock]
            )
        );
    }

    #[test]
    fn package_workspace_names_the_root_explicitly() {
        let (_temp, root) = workspace("[workspace]\nmembers = [\"far/away/m\"]\n");
        write(
            &root.join("far/away/m/Cargo.toml"),
            "[package]\nname = \"m\"\nversion = \"0.1.0\"\nworkspace = \"../../..\"\n",
        );
        assert_eq!(
            cargo_workspace_root(&root.join("far/away/m/Cargo.toml")).unwrap(),
            Some(root.join("Cargo.toml"))
        );
    }

    #[test]
    fn a_member_of_a_root_without_a_lockfile_refreshes_nothing() {
        let (_temp, root) = workspace("[workspace]\nmembers = [\"crates/*\"]\n");
        std::fs::remove_file(root.join("Cargo.lock")).unwrap();
        write(&root.join("crates/a/Cargo.toml"), MEMBER);
        assert_eq!(
            refreshed_lockfiles(&root.join("crates/a/Cargo.toml")).unwrap(),
            (None, Vec::new())
        );
    }
}

#[cfg(test)]
mod blood_workspace_tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(containing_dir(path)).unwrap();
        std::fs::write(path, text).unwrap();
    }

    const ROOT_PACKAGE: &str = "Package { name: \"root\" }\n";
    const MEMBER_PACKAGE: &str = "Package { name: \"member\" }\n";

    #[test]
    fn a_member_refreshes_its_workspace_roots_lockfile() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(
            &root.join("workspace.blood"),
            "Workspace {\n    members: [\"pkg/listed\", \"pkg/globbed/*\"]\n}\n",
        );
        write(&root.join("package.blood"), ROOT_PACKAGE);
        write(&root.join("package.lock"), "Lock { deps: [] }\n");
        for member in ["pkg/listed/package.blood", "pkg/globbed/one/package.blood"] {
            write(&root.join(member), MEMBER_PACKAGE);
            assert_eq!(
                refreshed_lockfiles(&root.join(member)).unwrap(),
                (
                    Some(root.join("package.blood")),
                    vec![LockfileType::BloodLock]
                ),
                "{member}"
            );
        }
    }

    #[test]
    fn incomplete_member_lists_cannot_select_a_lockfile() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(
            &root.join("workspace.blood"),
            r#"Workspace { members: ["app" "#,
        );
        write(&root.join("app/package.blood"), MEMBER_PACKAGE);
        let error = refreshed_lockfiles(&root.join("app/package.blood")).unwrap_err();
        assert!(error.to_string().contains("workspace.blood"), "{error}");
    }

    #[test]
    fn member_comments_neither_add_members_nor_end_the_list() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(
            &root.join("workspace.blood"),
            r#"Workspace {
                members: [
                    // "excluded"
                    // ] closes the list
                    "included"
                ]
            }"#,
        );
        write(&root.join("package.lock"), "Lock { deps: [] }\n");
        for name in ["included", "excluded"] {
            write(&root.join(name).join("package.blood"), MEMBER_PACKAGE);
        }
        assert_eq!(
            refreshed_lockfiles(&root.join("excluded/package.blood")).unwrap(),
            (None, vec![])
        );
        assert_eq!(
            refreshed_lockfiles(&root.join("included/package.blood")).unwrap(),
            (
                Some(root.join("package.blood")),
                vec![LockfileType::BloodLock]
            )
        );
    }

    #[test]
    fn only_declared_members_belong_to_the_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(
            &root.join("workspace.blood"),
            "Workspace { members: [\"listed\"] }\n",
        );
        write(&root.join("package.blood"), ROOT_PACKAGE);
        write(&root.join("package.lock"), "Lock { deps: [] }\n");
        write(&root.join("unlisted/package.blood"), MEMBER_PACKAGE);
        write(&root.join("unlisted/package.lock"), "Lock { deps: [] }\n");
        write(&root.join("listed/nested/package.blood"), MEMBER_PACKAGE);
        // An undeclared directory keeps its own lockfile, or none.
        assert_eq!(
            refreshed_lockfiles(&root.join("unlisted/package.blood")).unwrap(),
            (None, vec![LockfileType::BloodLock])
        );
        assert_eq!(
            refreshed_lockfiles(&root.join("listed/nested/package.blood")).unwrap(),
            (None, Vec::new())
        );
        // The root itself is found the ordinary way.
        assert_eq!(
            refreshed_lockfiles(&root.join("package.blood")).unwrap(),
            (None, vec![LockfileType::BloodLock])
        );
    }

    #[test]
    fn a_member_of_a_workspace_without_a_lockfile_refreshes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(
            &root.join("workspace.blood"),
            "Workspace { members: [\"a\"] }\n",
        );
        write(&root.join("a/package.blood"), MEMBER_PACKAGE);
        // Blood reads only the root lockfile, so a stray one in the member
        // is not what a refresh would rewrite.
        write(&root.join("a/package.lock"), "Lock { deps: [] }\n");
        assert_eq!(
            refreshed_lockfiles(&root.join("a/package.blood")).unwrap(),
            (None, Vec::new())
        );
    }

    #[test]
    fn the_search_stops_at_a_repository_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(
            &root.join("workspace.blood"),
            "Workspace { members: [\"inner\"] }\n",
        );
        write(&root.join("package.lock"), "Lock { deps: [] }\n");
        std::fs::create_dir_all(root.join("inner/.git")).unwrap();
        write(&root.join("inner/package.blood"), MEMBER_PACKAGE);
        assert_eq!(
            refreshed_lockfiles(&root.join("inner/package.blood")).unwrap(),
            (None, Vec::new())
        );
    }

    #[test]
    fn a_standalone_package_detects_its_lockfile_beside_it() {
        let temp = tempfile::tempdir().unwrap();
        let manifest = temp.path().join("package.blood");
        write(&manifest, MEMBER_PACKAGE);
        assert_eq!(detect_lockfiles(&manifest), Vec::<LockfileType>::new());
        write(&temp.path().join("package.lock"), "Lock { deps: [] }\n");
        assert_eq!(detect_lockfiles(&manifest), vec![LockfileType::BloodLock]);
        assert_eq!(
            LockfileType::BloodLock.command(&[]),
            ("blood", vec!["pkg".to_string(), "lock".to_string()])
        );
    }
}
