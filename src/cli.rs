use crate::package_filter::parse_package_pattern;
use crate::updater::Lang;
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

pub const REVERT_TIP: &str = "Tip: changes are applied in-place - use git to revert.";

/// Three-valued output mode for clispec P1 compliance.
///
/// `auto` selects JSON when stdout is not a TTY and text otherwise.
/// An explicit value always wins over TTY detection.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[value(rename_all = "lower")]
pub enum OutputMode {
    /// JSON when piped, human-readable text in a terminal (default).
    #[default]
    Auto,
    /// Human-readable coloured text.
    Text,
    /// Machine-readable JSON.
    Json,
}

/// Kind of version bump to include when filtering updates.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[value(rename_all = "lower")]
pub enum BumpLevel {
    Major,
    Minor,
    Patch,
}

/// Output format for command results.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[value(rename_all = "lower")]
pub enum OutputFormat {
    /// Human-readable coloured text (default).
    #[default]
    Text,
    /// Machine-readable JSON on stdout.
    Json,
    /// SARIF 2.1.0 output for GitHub Code Scanning integration.
    ///
    /// Emits a SARIF 2.1.0 JSON document on stdout with each vulnerability as
    /// a result and per-file pin locations. Only meaningful for `upd audit`;
    /// other subcommands fall back to JSON-equivalent output when this is set.
    Sarif,
}

#[derive(Parser, Clone)]
#[command(name = "upd")]
#[command(
    author,
    version,
    about = "A fast dependency updater for Python, Node.js, Rust, Go, Ruby, .NET, Docker, Terraform, Nix flakes, GitHub Actions, pre-commit, and Mise/asdf projects",
    after_help = "Run 'upd schema' for machine-readable interface description (clispec v0.3).\n\nTip: changes are applied in-place - use git to revert."
)]
pub struct Cli {
    /// Resolved source selection for annotations. Distinct from file selection:
    /// `annotated` is a wildcard, but a configured denylist still wins.
    #[arg(skip)]
    pub annotation_langs: Option<Vec<crate::updater::Lang>>,
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Paths to update (files or directories)
    #[arg(global = true)]
    pub paths: Vec<PathBuf>,

    /// Do not write any files. Update commands report available changes;
    /// lock-refresh lists candidate lockfiles without resolving them.
    /// Use --check with update to fail CI when updates are available.
    #[arg(short = 'n', long, global = true)]
    pub dry_run: bool,

    /// Disable version caching
    #[arg(long, global = true)]
    pub no_cache: bool,

    /// Disable colored output
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Verbose output
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Suppress all output except errors and warnings.
    ///
    /// Useful in scripts where you only care about the exit code.
    #[arg(long, short = 'q', global = true, conflicts_with = "verbose")]
    pub quiet: bool,

    /// Prompt before applying each update.
    ///
    /// Presents each available update one at a time so you can accept or skip it.
    #[arg(short, long, global = true)]
    pub interactive: bool,

    /// Include only updates whose bump level exactly matches one of the given levels.
    ///
    /// Repeatable or comma-separated. Use when you want to restrict to an exact set
    /// of bump levels (e.g. `--only-bump minor,patch` skips major updates).
    /// Mutually exclusive with `--max-bump`.
    #[arg(
        long = "only-bump",
        global = true,
        value_enum,
        value_name = "LEVEL",
        value_delimiter = ',',
        conflicts_with = "max_bump"
    )]
    pub only_bump: Vec<BumpLevel>,

    /// Include updates up to and including the given bump level.
    ///
    /// `--max-bump patch` allows only patch updates; `--max-bump minor` allows
    /// patch and minor but not major; `--max-bump major` allows everything.
    /// Mutually exclusive with `--only-bump`.
    #[arg(
        long = "max-bump",
        global = true,
        value_enum,
        value_name = "LEVEL",
        conflicts_with = "only_bump"
    )]
    pub max_bump: Option<BumpLevel>,

    /// Write only registry-selected updates at the `--only-bump` levels.
    ///
    /// Without it, `--only-bump` limits version updates but still writes the
    /// changes no bump level describes: configured pins, moved Nix flake
    /// revisions, refreshed image digests, rewrites with no version to classify, `[normalize]`
    /// reshapes, the `rvben/upd` self-pin and SHA-pin release comments. With
    /// it, each of those is reported held (`capped[]` with reason
    /// `strict-bump`) and nothing else is written. Requires `--only-bump`.
    #[arg(
        long = "strict-bump",
        global = true,
        requires = "only_bump",
        conflicts_with = "max_bump"
    )]
    pub strict_bump: bool,

    /// Use full version precision (e.g., 3.1.5 instead of 3.1)
    #[arg(long, global = true)]
    pub full_precision: bool,

    /// Update immutable GitHub Actions SHA pins with verified version comments.
    ///
    /// Accepts `uses: owner/repo@<40-char-sha> # v1.2.3`. The current tag is
    /// verified against the pin before policy is evaluated, and the result stays
    /// pinned to the new tag's full commit SHA. Unsafe pins are reported and
    /// left unchanged.
    ///
    /// On by default. Pass --no-update-action-shas to leave pins alone, or set
    /// `update_action_shas` in the config file; this flag overrides both.
    #[arg(long, global = true)]
    pub update_action_shas: bool,

    /// Leave GitHub Actions SHA pins alone.
    ///
    /// Overrides `update_action_shas` in the config file and the built-in
    /// default. The pins are still reported as unchecked rather than counted as
    /// up to date.
    #[arg(
        long = "no-update-action-shas",
        global = true,
        conflicts_with = "update_action_shas"
    )]
    pub no_update_action_shas: bool,

    /// Limit to one or more ecosystems (repeatable, or comma-separated).
    ///
    /// Examples: --lang python  |  --lang python,rust  |  -l go -l node
    #[arg(
        short = 'l',
        long = "lang",
        value_name = "LANG",
        global = true,
        value_delimiter = ','
    )]
    pub langs: Vec<Lang>,

    /// Leave ecosystems out after every other selection (repeatable, or
    /// comma-separated).
    ///
    /// Applied after `--lang` and the `[ecosystems]` configuration, and to
    /// annotated lines as well as files, so an excluded ecosystem is never
    /// updated whatever else selects it. Organization automation uses it to
    /// keep `nix flake update` out of a job that holds a group-wide token.
    #[arg(
        long = "exclude-lang",
        value_name = "LANG",
        global = true,
        value_delimiter = ','
    )]
    pub exclude_langs: Vec<Lang>,

    /// Exit with code 1 if updates are available, without writing any changes.
    ///
    /// Intended for CI pipelines that should fail when dependencies are outdated.
    #[arg(long, global = true)]
    pub check: bool,

    /// With --check, also exit 1 when an unsafe or unverifiable dependency is blocked.
    /// Normal cooldown holds, bump limits, and unexamined pins do not count.
    #[arg(long, global = true)]
    pub fail_on_blocked: bool,

    /// Regenerate lockfiles after updating or fixing.
    ///
    /// Refreshes the lockfile beside each rewritten manifest with the project's
    /// own package manager (e.g. `uv lock`, `cargo update -p <pkg>`,
    /// `npm install --package-lock-only --ignore-scripts`); nothing is
    /// installed, except by a bun older than 1.1.43, which ignores
    /// `--lockfile-only` and installs. Honored by `update`.
    /// `audit --fix-audit --apply` implies this and does not require it
    /// explicitly; see `--no-lock`.
    #[arg(long, global = true)]
    pub lock: bool,

    /// Do not regenerate lockfiles after fixing.
    ///
    /// `audit --fix-audit --apply` implies --lock; this opts out. Constraint
    /// and manifest edits are still written and reported as pending_relock;
    /// cargo-precise floors (pure lockfile mutations) are skipped.
    #[arg(long = "no-lock", global = true, conflicts_with = "lock")]
    pub no_lock: bool,

    /// Apply updates to files. Without --apply, runs in dry-run mode.
    ///
    /// When a positional path or no path (VCS root) is used, --apply is required
    /// to mutate files. --check, --dry-run, and --interactive do not require
    /// --apply.
    #[arg(long, global = true)]
    pub apply: bool,

    /// Path to config file (default: auto-discover .updrc.toml, upd.toml, or .updrc)
    #[arg(short = 'c', long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Set output format: text (default), json, or sarif.
    ///
    /// Use --format json for machine-readable output in scripts or CI.
    /// Use --format sarif with `upd audit` to emit a SARIF 2.1.0 document
    /// suitable for upload to GitHub Code Scanning.
    #[arg(long, global = true, value_enum, value_name = "FORMAT")]
    pub format: Option<OutputFormat>,

    /// Print the effective configuration and exit.
    ///
    /// Shows which config file was loaded and the resolved ignore/pin settings.
    #[arg(long, global = true)]
    pub show_config: bool,

    /// Minimum release age before a version is eligible for update.
    ///
    /// Overrides the `[cooldown]` config for this run. Setting `--min-age 0`
    /// disables cooldown entirely. Accepts durations like `72h`, `7d`, `2w`.
    ///
    /// Example: `upd --min-age 7d` only updates to versions published at least
    /// 7 days ago. Protects against supply-chain attacks that rely on freshly
    /// published malicious packages being installed before detection.
    #[arg(long, global = true, value_name = "DURATION")]
    pub min_age: Option<String>,

    /// Raise every cooldown window to at least this release age.
    ///
    /// Unlike `--min-age`, which replaces the `[cooldown]` config, the floor
    /// keeps every configured window that is already longer and lifts the
    /// shorter ones (and an unconfigured repository's zero default) to it.
    /// Organization automation uses it so a central policy can tighten, but
    /// never loosen, a repository's own cooldown.
    #[arg(
        long,
        global = true,
        value_name = "DURATION",
        conflicts_with = "min_age"
    )]
    pub min_age_floor: Option<String>,

    /// Update only matching package(s), skipping all others.
    ///
    /// Accepts case-sensitive globs (`*`, `?`, `[abc]`). Quote globs to keep
    /// the shell from expanding them. Comma-separated or repeatable.
    #[arg(
        short = 'p',
        long = "package",
        value_name = "NAME",
        global = true,
        value_delimiter = ',',
        value_parser = parse_package_pattern
    )]
    pub packages: Vec<String>,

    /// Disable .gitignore filtering and walk every dependency file in the tree.
    ///
    /// By default, `upd` honors `.gitignore`, `.git/info/exclude`, and the
    /// global gitignore when discovering dependency files. Pass `--no-ignore`
    /// to scan files git would ignore. Equivalent to `rg --no-ignore`.
    /// Explicit file paths are always processed regardless of this flag.
    #[arg(long = "no-ignore", global = true)]
    pub no_ignore: bool,

    /// Disable TLS certificate verification.
    ///
    /// Skips verification of server certificates for all HTTPS requests this run.
    /// Hostname verification is also disabled on a best-effort basis (may not be
    /// honored under every TLS backend). Use only as a last resort in environments
    /// where the system trust store cannot be configured. Prefer setting
    /// REQUESTS_CA_BUNDLE or SSL_CERT_FILE to your corporate CA bundle.
    #[arg(long, global = true)]
    pub insecure: bool,

    /// Output format for structured consumers (auto/text/json).
    ///
    /// `auto` emits JSON when stdout is not a TTY and human-readable text
    /// otherwise. An explicit value always wins over TTY detection.
    /// Equivalent to --format but with three-valued auto-detection semantics.
    #[arg(
        short = 'o',
        long = "output",
        value_name = "FORMAT",
        global = true,
        default_value = "auto"
    )]
    pub output: OutputMode,

    /// Alias for --apply: apply updates without prompting (for scripted use).
    #[arg(long, global = true, hide = true)]
    pub yes: bool,

    /// Limit output to N items (for list-shaped JSON output).
    #[arg(long, value_name = "N", global = true)]
    pub limit: Option<usize>,

    /// Skip first N items (for list-shaped JSON output).
    #[arg(long, value_name = "N", global = true, default_value = "0")]
    pub offset: usize,

    /// Comma-separated list of fields to include in JSON output.
    #[arg(long, value_name = "FIELDS", global = true)]
    pub fields: Option<String>,
}

#[derive(Subcommand, Clone)]
pub enum Command {
    /// Validate annotations or generate linked version/checksum snippets
    Annotations {
        #[command(subcommand)]
        command: AnnotationsCommand,
    },
    /// Update dependencies (default when no command specified)
    Update {
        /// Paths to update
        #[arg()]
        paths: Vec<PathBuf>,
    },

    /// Refresh resolved dependencies within existing manifest constraints.
    ///
    /// Supports uv.lock, npm package-lock.json/npm-shrinkwrap.json, and
    /// Cargo.lock. Without --apply, reports the lockfiles it would refresh.
    LockRefresh {
        /// Project directories or lockfiles to refresh
        #[arg()]
        paths: Vec<PathBuf>,
    },

    /// Align duplicate packages to their highest pinned version across files.
    ///
    /// Useful for monorepos where the same package appears at different versions
    /// in multiple files (e.g. requirements.txt and pyproject.toml). Writes the
    /// highest version found back to every file that has a lower pin.
    Align {
        /// Paths to scan and align
        #[arg()]
        paths: Vec<PathBuf>,
    },

    /// Check dependencies for known security vulnerabilities
    Audit {
        /// Paths to scan
        #[arg()]
        paths: Vec<PathBuf>,

        /// Exit 0 even when vulnerabilities are found (useful for scheduled scans that should not break CI)
        #[arg(long)]
        no_fail: bool,

        /// Bump each vulnerable package to the minimum version that clears all known CVEs.
        ///
        /// For each vulnerable package, the safe target is the maximum `fixed_version` across
        /// all its vulnerabilities. Packages that have at least one vulnerability with no
        /// `fixed_version` are reported and left untouched.
        ///
        /// Requires `--apply` to write changes; without it this is a dry-run preview that
        /// exits 1 when fixable packages are found (or 0 with `--no-fail`).
        #[arg(long = "fix-audit")]
        fix_audit: bool,

        /// Use the local audit cache only; do not contact OSV.
        ///
        /// Any package whose cached result is missing or older than 24 hours is
        /// reported as an error and causes the command to exit with status 2.
        /// Combine with a prior online run to ensure the cache is populated.
        #[arg(long)]
        offline: bool,
    },

    /// Maintain dependency merge requests on GitLab
    Gitlab {
        #[command(subcommand)]
        command: GitlabCommand,
    },

    /// Translate another dependency updater's configuration
    Migrate {
        #[command(subcommand)]
        command: MigrateCommand,
    },

    /// Clear the version cache
    CleanCache,

    /// Update upd itself
    SelfUpdate,

    /// Print machine-readable schema (clispec v0.3 JSON).
    ///
    /// Works offline with no authentication or configuration required.
    /// Consumers can use this to discover commands, arguments, output fields,
    /// and error kinds without parsing --help text.
    Schema,

    /// Describe offline-safe CLI capabilities
    Capabilities,
}

#[derive(Subcommand, Clone)]
pub enum MigrateCommand {
    /// Translate renovate.json to .updrc.toml, reporting unsupported settings
    Renovate {
        /// Repository directory or Renovate JSON file
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Permit reported policy losses; false requires every setting to translate
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        allow_dropped: bool,
    },
}

#[derive(Subcommand, Clone)]
pub enum AnnotationsCommand {
    /// Check annotation syntax and checksum links offline (exit 2 on errors)
    Validate {
        /// Files or directories to check; defaults to the nearest git root
        paths: Vec<PathBuf>,
    },
    /// Print linked annotations from a GitHub release asset URL; never writes files
    Init {
        /// HTTPS github.com/<owner>/<repo>/releases/download/<tag>/<asset> URL
        asset_url: String,
        /// The asset's published SHA-256 (64 hexadecimal digits)
        #[arg(
            long,
            required_unless_present = "resolve_checksum",
            conflicts_with = "resolve_checksum"
        )]
        checksum: Option<String>,
        /// Resolve the published SHA-256 online for this exact release asset
        #[arg(long, conflicts_with = "checksum")]
        resolve_checksum: bool,
        /// Override the inferred asset filename template; must expand to the URL's asset
        #[arg(long)]
        asset_template: Option<String>,
        /// Variable prefix; defaults to the repository name in uppercase
        #[arg(long)]
        name: Option<String>,
        /// Syntax for the generated snippet
        #[arg(long, value_enum, default_value = "shell")]
        syntax: crate::annotation_tools::SnippetSyntax,
        /// Published checksum manifest filename or template, when needed
        #[arg(long)]
        checksums: Option<String>,
    },
}

#[derive(Subcommand, Clone)]
pub enum GitlabCommand {
    /// Rebuild the rolling dependency branch and create, refresh or close its merge request.
    ///
    /// Runs inside a GitLab CI job and is configured by the job environment:
    /// the CI_* variables GitLab provides and the UPD_* variables the
    /// ci/gitlab-dependency-update.yml template sets (see docs/gitlab.md).
    /// Leaves a branch holding commits it did not write untouched.
    Run,

    /// Maintain rolling dependency merge requests across a GitLab group
    Org {
        #[command(subcommand)]
        command: GitlabOrgCommand,
    },
}

#[derive(Subcommand, Clone)]
pub enum GitlabOrgCommand {
    /// Run `gitlab run` for every group project that opts in.
    ///
    /// Lists the projects of UPD_GROUP and its subgroups, and updates each
    /// whose root configuration file sets `[automation] dependency_updates =
    /// true`. Configured by the job environment the
    /// ci/gitlab-organization-update.yml template sets (see docs/gitlab.md).
    /// With --dry-run, reports what each project would get without pushing
    /// or writing to GitLab.
    Run {
        /// Only process these full project paths (repeatable)
        #[arg(long = "project", value_name = "PATH")]
        projects: Vec<String>,
        /// Preview projects without requiring their opt-in (requires --dry-run)
        #[arg(long)]
        assume_opted_in: bool,
    },

    /// Open a single opt-in merge request per project; closed requests stay closed
    Onboard {
        /// Only onboard these full project paths (repeatable)
        #[arg(long = "project", value_name = "PATH")]
        projects: Vec<String>,
        /// Permit reported migration losses; false requires every setting to translate
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        allow_dropped: bool,
    },

    /// Lock mode, planning job: write the child pipeline of lock jobs.
    ///
    /// Reads each group project's opt-in through the API, without cloning,
    /// and writes .upd-ci/upd-lock-pipeline.yml: prepare, lock and publish
    /// jobs for every lane of each project that consents to lockfile
    /// regeneration, and one organization-run job for all other projects.
    /// Copies this binary to .upd-ci/bin/upd for those jobs. Configured as
    /// `gitlab org run` is, with UPD_LOCK=true, plus the placement variables
    /// the template sets. With --dry-run, the child pipeline previews every
    /// project in one organization-run job.
    Plan,

    /// Lock mode, first job: open one project lane and hand its lockfiles on.
    ///
    /// Holds the token. Applies the security fixes and the update to
    /// manifests only, then either finishes the lane or writes the lock
    /// job's work into --dir, sealed with the token. Configured as
    /// `gitlab org run` is, plus CI_PIPELINE_ID.
    Prepare(GitlabOrgLaneArgs),

    /// Lock mode, second job: regenerate the lockfiles without the token.
    ///
    /// Runs the security fixes and the update with lockfile regeneration on
    /// the commit prepare bundled into --dir, and writes the change and the
    /// reports into --dir/result. Refuses to run with UPD_GITLAB_TOKEN set.
    LockWorker {
        /// The directory prepare wrote its work into.
        #[arg(long, value_name = "DIR")]
        dir: PathBuf,
    },

    /// Lock mode, third job: verify the lock job's result and publish it.
    ///
    /// Holds the token. Verifies the seal on prepare's work, downloads the
    /// lock job's result with the job's own CI_JOB_TOKEN, admits only the
    /// planned manifest edits and in-place edits of existing lockfiles that
    /// add no new place to fetch code from, and publishes with the lease
    /// prepare observed. Configured as `gitlab org run` is, plus
    /// CI_PIPELINE_ID, CI_PROJECT_ID and CI_JOB_TOKEN.
    Publish {
        #[command(flatten)]
        lane: GitlabOrgLaneArgs,
        /// The name of the lock job in this pipeline whose result to
        /// publish. Read from its artifacts archive in memory, never
        /// unpacked.
        #[arg(long, value_name = "JOB")]
        lock_job: String,
    },
    /// Sum up a lock pipeline whose project jobs may fail
    ///
    /// The last job of a lock mode run with UPD_MAX_FAILED_PROJECTS above 0.
    /// Lists every project that failed in the pipeline, and fails when more
    /// did than the limit allows, or when the run itself did not finish.
    /// Configured as `gitlab org run` is, plus CI_PIPELINE_ID and
    /// CI_PROJECT_ID.
    Summary {
        /// The JSON report `gitlab org plan` wrote for this pipeline.
        #[arg(long, value_name = "FILE")]
        plan: PathBuf,
        /// The JSON report `gitlab org run` wrote in this pipeline.
        #[arg(long, value_name = "FILE")]
        report: PathBuf,
    },
}

/// The project lane a lock mode job handles.
#[derive(clap::Args, Clone, Debug)]
pub struct GitlabOrgLaneArgs {
    /// The project's numeric id.
    #[arg(long, value_name = "ID")]
    pub project: u64,
    /// Which of the project's merge requests the job builds.
    #[arg(long, value_enum, default_value_t = GitlabLane::Ordinary)]
    pub lane: GitlabLane,
    /// The directory the jobs exchange their work through.
    #[arg(long, value_name = "DIR")]
    pub dir: PathBuf,
}

/// The two merge requests a project can have.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitlabLane {
    /// Every update the bump ceiling allows.
    Ordinary,
    /// Major-version upgrades only.
    Major,
}

impl Cli {
    /// Validate relationships after global flags have propagated across command levels.
    pub fn validate(self) -> Result<Self, clap::Error> {
        if self.fail_on_blocked {
            if !matches!(self.command.as_ref(), None | Some(Command::Update { .. })) {
                return Err(Self::command().error(
                    clap::error::ErrorKind::ArgumentConflict,
                    "--fail-on-blocked is supported only by update",
                ));
            }
            if self.show_config {
                return Err(Self::command().error(
                    clap::error::ErrorKind::ArgumentConflict,
                    "--fail-on-blocked cannot be combined with --show-config",
                ));
            }
            if !self.check {
                return Err(Self::command().error(
                    clap::error::ErrorKind::MissingRequiredArgument,
                    "--fail-on-blocked requires --check",
                ));
            }
            if self.interactive {
                return Err(Self::command().error(
                    clap::error::ErrorKind::ArgumentConflict,
                    "--fail-on-blocked cannot be combined with --interactive",
                ));
            }
        }
        Ok(self)
    }

    /// Returns true when a run should be dry-run.
    ///
    /// Dry-run is implied by --check, --dry-run, or the absence of --apply/--yes
    /// when --interactive is not set.
    pub fn is_effective_dry_run(&self) -> bool {
        self.check || self.dry_run || (!self.apply && !self.yes && !self.interactive)
    }

    /// The command line's answer on updating GitHub Actions SHA pins, or `None`
    /// when neither flag was passed and the decision belongs to the config file
    /// and then the built-in default.
    pub fn action_sha_override(&self) -> Option<bool> {
        match (self.update_action_shas, self.no_update_action_shas) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        }
    }

    /// Returns true when JSON output should be emitted to stdout.
    ///
    /// Respects the three-valued --output flag: auto selects JSON when stdout
    /// is not a TTY, explicit text/json always wins.
    pub fn is_json_output(&self) -> bool {
        match self.output {
            OutputMode::Json => true,
            OutputMode::Text => false,
            OutputMode::Auto => {
                use std::io::IsTerminal;
                !std::io::stdout().is_terminal()
            }
        }
    }

    /// Returns explicitly provided paths, or an empty vec when none were given.
    ///
    /// Callers that need a default path (e.g. the VCS root) must resolve it
    /// themselves; this method only surfaces what the user typed.
    pub fn get_paths(&self) -> Vec<PathBuf> {
        match &self.command {
            Some(Command::Annotations {
                command: AnnotationsCommand::Validate { paths },
            }) if !paths.is_empty() => paths.clone(),
            Some(Command::Update { paths }) if !paths.is_empty() => paths.clone(),
            Some(Command::LockRefresh { paths }) if !paths.is_empty() => paths.clone(),
            Some(Command::Align { paths }) if !paths.is_empty() => paths.clone(),
            Some(Command::Audit { paths, .. }) if !paths.is_empty() => paths.clone(),
            _ if !self.paths.is_empty() => self.paths.clone(),
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn test_cli_parses_default() {
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        assert!(!cli.dry_run);
        assert!(!cli.no_cache);
        assert!(!cli.verbose);
        assert!(!cli.quiet);
        assert!(!cli.interactive);
        assert!(cli.only_bump.is_empty());
        assert!(cli.max_bump.is_none());
        assert!(!cli.full_precision);
        assert!(!cli.update_action_shas);
        assert!(!cli.check);
        assert!(!cli.lock);
        assert!(!cli.apply);
        assert!(cli.paths.is_empty());
        assert!(cli.command.is_none());
        assert!(cli.min_age.is_none());
        assert!(!cli.insecure);
    }

    #[test]
    fn test_cli_parses_action_sha_opt_in() {
        let cli =
            Cli::try_parse_from(["upd", "--update-action-shas", "--lang", "actions"]).unwrap();
        assert!(cli.update_action_shas);
        assert_eq!(cli.langs, vec![Lang::Actions]);
    }

    /// SHA pins were once barred from interactive mode because the approved
    /// edit was rewritten tag-shaped and could not be applied to a commit pin.
    /// The interactive path now carries the resolved commit transition, so the
    /// combination is accepted rather than rejected at parse time.
    #[test]
    fn test_action_sha_updates_are_allowed_with_interactive_mode() {
        let cli = Cli::try_parse_from(["upd", "--update-action-shas", "--interactive"])
            .expect("interactive mode applies SHA pins through the commit-aware rewrite");
        assert_eq!(cli.action_sha_override(), Some(true));
        assert!(cli.interactive);
    }

    #[test]
    fn test_action_sha_opt_out_is_allowed_with_interactive_mode() {
        let cli = Cli::try_parse_from(["upd", "--no-update-action-shas", "--interactive"]).unwrap();
        assert_eq!(cli.action_sha_override(), Some(false));
    }

    #[test]
    fn test_action_sha_override_reports_the_flag_that_was_passed() {
        let neither = Cli::try_parse_from(["upd"]).unwrap();
        assert_eq!(
            neither.action_sha_override(),
            None,
            "with no flag the decision belongs to the config file and the built-in default"
        );

        let opt_in = Cli::try_parse_from(["upd", "--update-action-shas"]).unwrap();
        assert_eq!(opt_in.action_sha_override(), Some(true));

        let opt_out = Cli::try_parse_from(["upd", "--no-update-action-shas"]).unwrap();
        assert_eq!(opt_out.action_sha_override(), Some(false));
    }

    #[test]
    fn test_action_sha_flags_conflict_with_each_other() {
        let result =
            Cli::try_parse_from(["upd", "--update-action-shas", "--no-update-action-shas"]);
        let error = result
            .err()
            .expect("asking to both update and not update SHA pins has no sensible answer");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn test_action_sha_opt_out_is_global_across_subcommands() {
        let cli = Cli::try_parse_from(["upd", "update", "--no-update-action-shas"]).unwrap();
        assert_eq!(cli.action_sha_override(), Some(false));
        assert!(matches!(cli.command, Some(Command::Update { .. })));
    }

    #[test]
    fn test_cli_parses_quiet_long() {
        let cli = Cli::try_parse_from(["upd", "--quiet"]).unwrap();
        assert!(cli.quiet);
    }

    #[test]
    fn test_cli_parses_quiet_short() {
        let cli = Cli::try_parse_from(["upd", "-q"]).unwrap();
        assert!(cli.quiet);
    }

    #[test]
    fn test_cli_quiet_conflicts_with_verbose() {
        let result = Cli::try_parse_from(["upd", "--quiet", "--verbose"]);
        assert!(
            result.is_err(),
            "--quiet and --verbose must conflict; got Ok"
        );
    }

    #[test]
    fn test_cli_parses_lock() {
        let cli = Cli::try_parse_from(["upd", "--lock"]).unwrap();
        assert!(cli.lock);
    }

    #[test]
    fn test_cli_parses_no_lock() {
        let cli = Cli::try_parse_from(["upd", "--no-lock"]).unwrap();
        assert!(cli.no_lock);
    }

    #[test]
    fn test_cli_lock_conflicts_with_no_lock() {
        let result = Cli::try_parse_from(["upd", "--lock", "--no-lock"]);
        assert!(
            result.is_err(),
            "--lock and --no-lock must conflict; got Ok"
        );
    }

    #[test]
    fn test_cli_parses_dry_run() {
        let cli = Cli::try_parse_from(["upd", "-n"]).unwrap();
        assert!(cli.dry_run);

        let cli = Cli::try_parse_from(["upd", "--dry-run"]).unwrap();
        assert!(cli.dry_run);
    }

    #[test]
    fn test_cli_parses_no_cache() {
        let cli = Cli::try_parse_from(["upd", "--no-cache"]).unwrap();
        assert!(cli.no_cache);
    }

    #[test]
    fn test_cli_parses_verbose() {
        let cli = Cli::try_parse_from(["upd", "-v"]).unwrap();
        assert!(cli.verbose);

        let cli = Cli::try_parse_from(["upd", "--verbose"]).unwrap();
        assert!(cli.verbose);
    }

    #[test]
    fn test_cli_parses_interactive() {
        let cli = Cli::try_parse_from(["upd", "-i"]).unwrap();
        assert!(cli.interactive);

        let cli = Cli::try_parse_from(["upd", "--interactive"]).unwrap();
        assert!(cli.interactive);
    }

    #[test]
    fn test_cli_parses_only_bump_single_level() {
        let cli = Cli::try_parse_from(["upd", "--only-bump", "major"]).unwrap();
        assert_eq!(cli.only_bump, vec![BumpLevel::Major]);

        let cli = Cli::try_parse_from(["upd", "--only-bump", "minor"]).unwrap();
        assert_eq!(cli.only_bump, vec![BumpLevel::Minor]);

        let cli = Cli::try_parse_from(["upd", "--only-bump", "patch"]).unwrap();
        assert_eq!(cli.only_bump, vec![BumpLevel::Patch]);
    }

    #[test]
    fn test_cli_parses_only_bump_repeatable() {
        let cli =
            Cli::try_parse_from(["upd", "--only-bump", "major", "--only-bump", "minor"]).unwrap();
        assert_eq!(cli.only_bump, vec![BumpLevel::Major, BumpLevel::Minor]);
    }

    #[test]
    fn test_cli_parses_only_bump_comma_separated() {
        let cli = Cli::try_parse_from(["upd", "--only-bump", "minor,patch"]).unwrap();
        assert_eq!(cli.only_bump, vec![BumpLevel::Minor, BumpLevel::Patch]);
    }

    #[test]
    fn test_cli_rejects_invalid_only_bump_level() {
        let rendered = match Cli::try_parse_from(["upd", "--only-bump", "breaking"]) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("expected invalid bump level to be rejected"),
        };
        assert!(
            rendered.contains("invalid value"),
            "unexpected error: {rendered}"
        );
    }

    #[test]
    fn test_cli_rejects_removed_boolean_flags() {
        for flag in ["--major", "--minor", "--patch", "--bump"] {
            assert!(
                Cli::try_parse_from(["upd", flag]).is_err(),
                "expected {flag} to be rejected; it is not a valid flag"
            );
        }
    }

    #[test]
    fn test_cli_parses_max_bump_major() {
        let cli = Cli::try_parse_from(["upd", "--max-bump", "major"]).unwrap();
        assert_eq!(cli.max_bump, Some(BumpLevel::Major));
    }

    #[test]
    fn test_cli_parses_max_bump_minor() {
        let cli = Cli::try_parse_from(["upd", "--max-bump", "minor"]).unwrap();
        assert_eq!(cli.max_bump, Some(BumpLevel::Minor));
    }

    #[test]
    fn test_cli_parses_max_bump_patch() {
        let cli = Cli::try_parse_from(["upd", "--max-bump", "patch"]).unwrap();
        assert_eq!(cli.max_bump, Some(BumpLevel::Patch));
    }

    #[test]
    fn test_cli_only_bump_and_max_bump_are_mutually_exclusive() {
        let result = Cli::try_parse_from(["upd", "--only-bump", "minor", "--max-bump", "minor"]);
        assert!(
            result.is_err(),
            "--only-bump and --max-bump must conflict; got Ok"
        );
    }

    #[test]
    fn test_cli_parses_full_precision() {
        let cli = Cli::try_parse_from(["upd", "--full-precision"]).unwrap();
        assert!(cli.full_precision);
    }

    #[test]
    fn test_cli_parses_paths() {
        let cli = Cli::try_parse_from(["upd", "path1", "path2"]).unwrap();
        assert_eq!(cli.paths.len(), 2);
        assert_eq!(cli.paths[0], PathBuf::from("path1"));
        assert_eq!(cli.paths[1], PathBuf::from("path2"));
    }

    #[test]
    fn test_cli_parses_update_command() {
        let cli = Cli::try_parse_from(["upd", "update", "path1"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Update { .. })));
    }

    #[test]
    fn test_cli_version_subcommand_removed() {
        let cli = Cli::try_parse_from(["upd", "version"]).unwrap();
        assert!(
            cli.command.is_none(),
            "`version` should no longer be recognised as a subcommand"
        );
        assert_eq!(
            cli.paths,
            vec![PathBuf::from("version")],
            "bare `version` argument should fall through to paths"
        );
    }

    #[test]
    fn test_cli_builtin_version_flag_still_works() {
        match Cli::try_parse_from(["upd", "--version"]) {
            Err(err) => assert_eq!(err.kind(), clap::error::ErrorKind::DisplayVersion),
            Ok(_) => panic!("--version should trigger DisplayVersion, not Ok"),
        }
    }

    #[test]
    fn test_cli_parses_clean_cache_command() {
        let cli = Cli::try_parse_from(["upd", "clean-cache"]).unwrap();
        assert!(matches!(cli.command, Some(Command::CleanCache)));
    }

    #[test]
    fn test_cli_parses_self_update_command() {
        let cli = Cli::try_parse_from(["upd", "self-update"]).unwrap();
        assert!(matches!(cli.command, Some(Command::SelfUpdate)));
    }

    #[test]
    fn test_get_paths_returns_empty_when_no_paths_given() {
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        let paths = cli.get_paths();
        assert!(
            paths.is_empty(),
            "get_paths() must return an empty vec when no paths are given; got: {paths:?}"
        );
    }

    #[test]
    fn test_get_paths_uses_global_paths() {
        let cli = Cli::try_parse_from(["upd", "path1", "path2"]).unwrap();
        let paths = cli.get_paths();
        assert_eq!(paths, vec![PathBuf::from("path1"), PathBuf::from("path2")]);
    }

    #[test]
    fn test_get_paths_uses_update_command_paths() {
        let cli = Cli::try_parse_from(["upd", "update", "cmd_path"]).unwrap();
        let paths = cli.get_paths();
        assert_eq!(paths, vec![PathBuf::from("cmd_path")]);
    }

    #[test]
    fn test_cli_combined_options() {
        let cli = Cli::try_parse_from([
            "upd",
            "-n",
            "-v",
            "--no-cache",
            "--only-bump",
            "major",
            "path1",
        ])
        .unwrap();
        assert!(cli.dry_run);
        assert!(cli.verbose);
        assert!(cli.no_cache);
        assert_eq!(cli.only_bump, vec![BumpLevel::Major]);
        assert_eq!(cli.paths, vec![PathBuf::from("path1")]);
    }

    #[test]
    fn test_cli_parses_lang_single() {
        let cli = Cli::try_parse_from(["upd", "--lang", "python"]).unwrap();
        assert_eq!(cli.langs.len(), 1);
        assert_eq!(cli.langs[0], Lang::Python);

        let cli = Cli::try_parse_from(["upd", "-l", "node"]).unwrap();
        assert_eq!(cli.langs.len(), 1);
        assert_eq!(cli.langs[0], Lang::Node);
    }

    #[test]
    fn test_cli_parses_lang_multiple() {
        let cli = Cli::try_parse_from(["upd", "--lang", "python", "--lang", "rust"]).unwrap();
        assert_eq!(cli.langs.len(), 2);
        assert_eq!(cli.langs[0], Lang::Python);
        assert_eq!(cli.langs[1], Lang::Rust);

        let cli = Cli::try_parse_from(["upd", "-l", "go", "-l", "node"]).unwrap();
        assert_eq!(cli.langs.len(), 2);
        assert_eq!(cli.langs[0], Lang::Go);
        assert_eq!(cli.langs[1], Lang::Node);
    }

    #[test]
    fn test_cli_parses_lang_empty() {
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        assert!(cli.langs.is_empty());
    }

    #[test]
    fn test_cli_parses_lang_comma_separated() {
        let cli = Cli::try_parse_from(["upd", "--lang", "python,rust"]).unwrap();
        assert_eq!(cli.langs, vec![Lang::Python, Lang::Rust]);
    }

    #[test]
    fn test_cli_parses_lang_repeated_flag() {
        let cli = Cli::try_parse_from(["upd", "--lang", "python", "--lang", "rust"]).unwrap();
        assert_eq!(cli.langs, vec![Lang::Python, Lang::Rust]);
    }

    #[test]
    fn test_cli_parses_lang_mixed_comma_and_repeated() {
        let cli = Cli::try_parse_from(["upd", "--lang", "python,rust", "--lang", "go"]).unwrap();
        assert_eq!(cli.langs, vec![Lang::Python, Lang::Rust, Lang::Go]);
    }

    #[test]
    fn test_cli_rejects_unknown_lang_in_comma_list() {
        match Cli::try_parse_from(["upd", "--lang", "python,nonsense"]) {
            Ok(_) => panic!("unknown lang value should be rejected"),
            Err(err) => {
                let msg = err.to_string();
                assert!(
                    msg.contains("nonsense"),
                    "error should mention the unknown value, got: {msg}"
                );
            }
        }
    }

    #[test]
    fn test_cli_lang_trailing_comma_behaviour() {
        // clap with value_delimiter treats a trailing comma as an empty segment and
        // rejects it with an "invalid value" error because "" is not a valid Lang variant.
        let result = Cli::try_parse_from(["upd", "--lang", "python,"]);
        assert!(
            result.is_err(),
            "trailing comma should produce a parse error"
        );
    }

    #[test]
    fn test_cli_parses_check() {
        let cli = Cli::try_parse_from(["upd", "--check"]).unwrap();
        assert!(cli.check);
    }

    #[test]
    fn fail_on_blocked_requires_check() {
        for args in [
            vec!["upd", "--fail-on-blocked"],
            vec!["upd", "update", "--fail-on-blocked"],
        ] {
            let error = Cli::try_parse_from(args)
                .and_then(Cli::validate)
                .err()
                .unwrap();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument
            );
        }
        let cli = Cli::try_parse_from(["upd", "--check", "--fail-on-blocked"])
            .and_then(Cli::validate)
            .unwrap();
        assert!(cli.fail_on_blocked);
    }

    #[test]
    fn fail_on_blocked_accepts_check_across_command_levels() {
        for args in [
            ["upd", "--check", "update", "--fail-on-blocked"],
            ["upd", "--fail-on-blocked", "update", "--check"],
            ["upd", "update", "--check", "--fail-on-blocked"],
        ] {
            let cli = Cli::try_parse_from(args).and_then(Cli::validate).unwrap();
            assert!(cli.check && cli.fail_on_blocked);
        }
    }

    #[test]
    fn fail_on_blocked_rejects_commands_that_do_not_honor_it() {
        for command in [
            "audit",
            "align",
            "lock-refresh",
            "schema",
            "capabilities",
            "clean-cache",
            "self-update",
        ] {
            for args in [
                vec!["upd", "--check", "--fail-on-blocked", command],
                vec!["upd", command, "--check", "--fail-on-blocked"],
            ] {
                let error = Cli::try_parse_from(args)
                    .and_then(Cli::validate)
                    .err()
                    .unwrap();
                assert_eq!(
                    error.kind(),
                    clap::error::ErrorKind::ArgumentConflict,
                    "{command}"
                );
            }
        }
        let error = Cli::try_parse_from(["upd", "--check", "--fail-on-blocked", "--show-config"])
            .and_then(Cli::validate)
            .err()
            .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn fail_on_blocked_rejects_interactive_mode() {
        for args in [
            vec!["upd", "--check", "--fail-on-blocked", "--interactive"],
            vec![
                "upd",
                "--check",
                "--fail-on-blocked",
                "update",
                "--interactive",
            ],
            vec![
                "upd",
                "--check",
                "--interactive",
                "update",
                "--fail-on-blocked",
            ],
        ] {
            let error = Cli::try_parse_from(args)
                .and_then(Cli::validate)
                .err()
                .expect("interactive mode cannot honor the blocked check exit code");
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn test_cli_short_c_is_config_not_check() {
        let cli = Cli::try_parse_from(["upd", "-c", "custom.toml"]).unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("custom.toml")));
        assert!(!cli.check);
    }

    #[test]
    fn test_cli_parses_check_with_lang() {
        let cli = Cli::try_parse_from(["upd", "--check", "--lang", "python"]).unwrap();
        assert!(cli.check);
        assert_eq!(cli.langs.len(), 1);
        assert_eq!(cli.langs[0], Lang::Python);
    }

    #[test]
    fn test_cli_parses_align_command() {
        let cli = Cli::try_parse_from(["upd", "align"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Align { .. })));
    }

    #[test]
    fn test_cli_parses_align_command_with_paths() {
        let cli = Cli::try_parse_from(["upd", "align", "path1", "path2"]).unwrap();
        match cli.command {
            Some(Command::Align { paths }) => {
                assert_eq!(paths.len(), 2);
                assert_eq!(paths[0], PathBuf::from("path1"));
                assert_eq!(paths[1], PathBuf::from("path2"));
            }
            _ => panic!("Expected Align command"),
        }
    }

    #[test]
    fn test_get_paths_uses_align_command_paths() {
        let cli = Cli::try_parse_from(["upd", "align", "cmd_path"]).unwrap();
        let paths = cli.get_paths();
        assert_eq!(paths, vec![PathBuf::from("cmd_path")]);
    }

    #[test]
    fn test_cli_parses_audit_command() {
        let cli = Cli::try_parse_from(["upd", "audit"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Audit { .. })));
    }

    #[test]
    fn test_cli_parses_audit_command_with_paths() {
        let cli = Cli::try_parse_from(["upd", "audit", "path1", "path2"]).unwrap();
        match cli.command {
            Some(Command::Audit { paths, .. }) => {
                assert_eq!(paths.len(), 2);
                assert_eq!(paths[0], PathBuf::from("path1"));
                assert_eq!(paths[1], PathBuf::from("path2"));
            }
            _ => panic!("Expected Audit command"),
        }
    }

    #[test]
    fn test_get_paths_uses_audit_command_paths() {
        let cli = Cli::try_parse_from(["upd", "audit", "cmd_path"]).unwrap();
        let paths = cli.get_paths();
        assert_eq!(paths, vec![PathBuf::from("cmd_path")]);
    }

    #[test]
    fn test_cli_parses_audit_with_check() {
        let cli = Cli::try_parse_from(["upd", "audit", "--check"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Audit { .. })));
        assert!(cli.check);
    }

    #[test]
    fn test_cli_parses_audit_with_lang_filter() {
        let cli = Cli::try_parse_from(["upd", "audit", "--lang", "python"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Audit { .. })));
        assert_eq!(cli.langs.len(), 1);
        assert_eq!(cli.langs[0], Lang::Python);
    }

    #[test]
    fn test_cli_parses_config_flag() {
        let cli = Cli::try_parse_from(["upd", "--config", "/path/to/config.toml"]).unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("/path/to/config.toml")));
    }

    #[test]
    fn test_cli_parses_config_flag_with_command() {
        let cli =
            Cli::try_parse_from(["upd", "update", "--config", "custom.toml", "path1"]).unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("custom.toml")));
        assert!(matches!(cli.command, Some(Command::Update { .. })));
    }

    #[test]
    fn test_cli_config_flag_is_optional() {
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        assert!(cli.config.is_none());
    }

    #[test]
    fn test_cli_format_defaults_to_none() {
        // --format not passed: None (distinguishable from explicitly passing --format text)
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        assert_eq!(cli.format, None);
    }

    #[test]
    fn test_cli_format_accepts_json() {
        let cli = Cli::try_parse_from(["upd", "--format", "json"]).unwrap();
        assert_eq!(cli.format, Some(OutputFormat::Json));
    }

    #[test]
    fn test_cli_format_accepts_text() {
        let cli = Cli::try_parse_from(["upd", "--format", "text"]).unwrap();
        assert_eq!(cli.format, Some(OutputFormat::Text));
    }

    #[test]
    fn test_cli_format_accepts_sarif() {
        let cli = Cli::try_parse_from(["upd", "--format", "sarif"]).unwrap();
        assert_eq!(cli.format, Some(OutputFormat::Sarif));
    }

    #[test]
    fn test_cli_format_sarif_is_global_across_subcommands() {
        let cli = Cli::try_parse_from(["upd", "audit", "--format", "sarif"]).unwrap();
        assert_eq!(cli.format, Some(OutputFormat::Sarif));
        assert!(matches!(cli.command, Some(Command::Audit { .. })));
    }

    #[test]
    fn test_cli_format_is_global_across_subcommands() {
        let cli = Cli::try_parse_from(["upd", "audit", "--format", "json"]).unwrap();
        assert_eq!(cli.format, Some(OutputFormat::Json));
        assert!(matches!(cli.command, Some(Command::Audit { .. })));
    }

    #[test]
    fn test_cli_format_rejects_unknown_value() {
        match Cli::try_parse_from(["upd", "--format", "yaml"]) {
            Err(err) => assert!(err.to_string().contains("invalid value")),
            Ok(_) => panic!("expected invalid format to be rejected"),
        }
    }

    #[test]
    fn test_cli_parses_show_config() {
        let cli = Cli::try_parse_from(["upd", "--show-config"]).unwrap();
        assert!(cli.show_config);
    }

    #[test]
    fn test_cli_show_config_default_false() {
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        assert!(!cli.show_config);
    }

    #[test]
    fn test_cli_show_config_is_global() {
        let cli = Cli::try_parse_from(["upd", "update", "--show-config"]).unwrap();
        assert!(cli.show_config);
    }

    // P6: --help should produce longer output than -h because field doc comments
    // have both a short first line (used by -h) and extended paragraphs (--help only).
    #[test]
    fn test_long_help_is_longer_than_short_help() {
        use clap::CommandFactory;
        let mut short_buf = Vec::new();
        Cli::command()
            .write_help(&mut short_buf)
            .expect("short help failed");

        let mut long_buf = Vec::new();
        Cli::command()
            .write_long_help(&mut long_buf)
            .expect("long help failed");

        assert!(
            long_buf.len() > short_buf.len(),
            "--help ({} bytes) should be longer than -h ({} bytes)",
            long_buf.len(),
            short_buf.len()
        );
    }

    #[test]
    fn test_long_help_contains_extended_descriptions() {
        use clap::CommandFactory;
        let mut buf = Vec::new();
        Cli::command()
            .write_long_help(&mut buf)
            .expect("long help failed");
        let help = String::from_utf8(buf).unwrap();

        // Extended paragraphs that only appear in --help (not in -h)
        assert!(
            help.contains("Exit with code 1"),
            "--help should contain extended --check description; got:\n{help}"
        );
        // The `align` subcommand description (long form) includes "monorepos";
        // verify it appears in the align subcommand's own long help.
        let mut align_buf = Vec::new();
        Cli::command()
            .find_subcommand_mut("align")
            .expect("align subcommand must exist")
            .write_long_help(&mut align_buf)
            .expect("align long help failed");
        let align_help = String::from_utf8(align_buf).unwrap();
        assert!(
            align_help.contains("monorepos"),
            "align --help should describe monorepo use-case; got:\n{align_help}"
        );
    }

    #[test]
    fn test_cli_parses_min_age() {
        let cli = Cli::try_parse_from(["upd", "--min-age", "7d"]).unwrap();
        assert_eq!(cli.min_age.as_deref(), Some("7d"));
    }

    #[test]
    fn test_cli_min_age_zero_for_disable() {
        let cli = Cli::try_parse_from(["upd", "--min-age", "0"]).unwrap();
        assert_eq!(cli.min_age.as_deref(), Some("0"));
    }

    #[test]
    fn test_cli_min_age_floor_excludes_min_age() {
        let cli = Cli::try_parse_from(["upd", "update", "--min-age-floor", "7d"]).unwrap();
        assert_eq!(cli.min_age_floor.as_deref(), Some("7d"));
        assert!(
            Cli::try_parse_from(["upd", "--min-age", "1d", "--min-age-floor", "7d"]).is_err(),
            "a floor and an override would disagree about the window"
        );
    }

    #[test]
    fn test_cli_min_age_default_none() {
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        assert!(cli.min_age.is_none());
    }

    #[test]
    fn test_cli_min_age_is_global_across_subcommands() {
        let cli = Cli::try_parse_from(["upd", "update", "--min-age", "14d", "path1"]).unwrap();
        assert_eq!(cli.min_age.as_deref(), Some("14d"));
        assert!(matches!(cli.command, Some(Command::Update { .. })));
    }

    #[test]
    fn test_cli_no_ignore_default_false() {
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        assert!(!cli.no_ignore);
    }

    #[test]
    fn test_cli_no_ignore_parses() {
        let cli = Cli::try_parse_from(["upd", "--no-ignore"]).unwrap();
        assert!(cli.no_ignore);
    }

    #[test]
    fn test_cli_no_ignore_is_global_across_subcommands() {
        let cli = Cli::try_parse_from(["upd", "audit", "--no-ignore"]).unwrap();
        assert!(cli.no_ignore);
        assert!(matches!(cli.command, Some(Command::Audit { .. })));

        let cli = Cli::try_parse_from(["upd", "align", "--no-ignore"]).unwrap();
        assert!(cli.no_ignore);
        assert!(matches!(cli.command, Some(Command::Align { .. })));
    }

    #[test]
    fn test_cli_parses_insecure() {
        let cli = Cli::try_parse_from(["upd", "--insecure"]).unwrap();
        assert!(cli.insecure);
    }

    #[test]
    fn test_cli_insecure_default_false() {
        let cli = Cli::try_parse_from(["upd"]).unwrap();
        assert!(!cli.insecure);
    }

    #[test]
    fn test_cli_insecure_is_global_across_subcommands() {
        for sub in ["audit", "update", "align"] {
            let cli = Cli::try_parse_from(["upd", sub, "--insecure"]).unwrap();
            assert!(cli.insecure, "--insecure must be accepted under `{sub}`");
        }
    }
}
