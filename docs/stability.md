# Stability

Starting with `0.1.0`, `upd` commits to the following public surfaces.
Anything listed here will not change in a backwards-incompatible way
without a major-version bump.

## Stable CLI

Global flags (accepted on every subcommand):

| Flag | Short | Purpose |
|------|-------|---------|
| `--apply` | | Write changes to files (omit for dry-run preview) |
| `--dry-run` | `-n` | Preview changes without writing (explicit form) |
| `--verbose` | `-v` | Verbose output |
| `--quiet` | `-q` | Suppress decorative output (errors still shown) |
| `--interactive` | `-i` | Approve each update individually |
| `--check` | | Make `align` exit 1 if misalignments are found (`update` and `audit` already exit non-zero; see exit codes) |
| `--only-bump <major\|minor\|patch>` | | Restrict to exactly these bump levels (repeatable, comma-separated) |
| `--max-bump <major\|minor\|patch>` | | Include updates up to and including this level |
| `--strict-bump` | | With `--only-bump`, write only registry versions at the selected levels and hold every other change (see [Bump levels](#bump-levels)) |
| `--package <NAME>` | `-p` | Restrict to package names or case-sensitive globs (quote globs; repeatable, comma-separated) |
| `--lang <LANG>` | `-l` | Filter by ecosystem (repeatable) |
| `--full-precision` | | Output full versions |
| `--no-cache` | | Disable version cache |
| `--no-color` | | Disable colored output |
| `--no-ignore` | | Disable `.gitignore` filtering during discovery |
| `--lock` | | Regenerate lockfiles after updates or security fixes |
| `--config <FILE>` | `-c` | Use a specific config file |
| `--show-config` | | Print effective configuration and exit |
| `--format <text\|json\|sarif>` | | Output format (`sarif` applies to `audit`) |
| `--version` | `-V` | Print version (built-in clap flag) |
| `--help` | `-h` | Print help (built-in clap flag) |

Subcommands: `update` (default), `align`, `audit`, `clean-cache`, `self-update`.

Stable `audit`-specific flags:

| Flag | Purpose |
|------|---------|
| `--fix-audit` | Bump each vulnerable package to minimum safe version |
| `--offline` | Use only cached OSV responses; cache misses are errors |
| `--format sarif` | Emit SARIF 2.1.0 for GitHub Code Scanning |

## Commands run by `--lock`

`upd --lock` refreshes a lockfile by running the project's own package
manager after the manifest beside it has been rewritten. A lockfile is
refreshed when it sits in the same directory as a manifest `upd`
changed; `update` never reads a lockfile to decide what is outdated.
The flag is honored by `update` (including `--interactive`) and implied
by `audit --fix-audit --apply`, where `--no-lock` opts out.

The command in the table is the complete invocation. `upd` adds no
other flags in any ecosystem, so resolution follows the project's own
package-manager configuration, environment variables and existing
lockfile rather than anything `upd` decides. Where the package manager
can refresh named packages, only the packages `upd` rewrote are named;
everywhere else the whole manifest is re-locked, and the scope column
says what that means for the packages `upd` did not touch. The one
variation is the form Cargo and Bundler take when there is no package
to name, described below the table.

| Ecosystem | Lockfile                | Command                                                          | Scope                                                    |
|-----------|-------------------------|------------------------------------------------------------------|----------------------------------------------------------|
| Python    | `poetry.lock`           | `poetry lock` (Poetry 2), `poetry lock --no-update` (Poetry 1)   | whole manifest; unchanged packages keep their locked version |
| Python    | `uv.lock`               | `uv lock`                                                        | whole manifest; unchanged packages keep their locked version |
| Node      | `package-lock.json`     | `npm install --package-lock-only --ignore-scripts`               | whole manifest; writes the lockfile, no `node_modules`   |
| Node      | `yarn.lock`             | `yarn install --mode update-lockfile` (Yarn 2+)                  | whole manifest; writes the lockfile, no `node_modules`   |
| Node      | `pnpm-lock.yaml`        | `pnpm install --lockfile-only`                                   | whole manifest; writes the lockfile, no `node_modules`   |
| Node      | `bun.lock`, `bun.lockb` | `bun install --lockfile-only`                                    | whole manifest; writes the lockfile, no `node_modules` from bun 1.1.43 (older bun installs, see below) |
| Deno      | `deno.lock`             | `deno install --lockfile-only`                                   | whole manifest; updates the lockfile without installing into `node_modules` |
| Blood     | `package.lock`          | `blood pkg lock`                                                 | whole workspace; one lockfile at the root, refreshed from there |
| Rust      | `Cargo.lock`            | `cargo update -p <changed> -p <changed> …`                       | the changed packages only                                |
| Go        | `go.sum`                | `go mod tidy`                                                    | whole manifest; no targeted form                         |
| Ruby      | `Gemfile.lock`          | `bundle lock --update <changed> …`                               | the changed packages only                                |
| .NET      | `packages.lock.json`    | `dotnet restore`                                                 | whole manifest; no targeted form                         |
| Terraform | `.terraform.lock.hcl`   | `terraform providers lock`                                       | whole manifest; no targeted form                         |
| GitHub Actions | `actions.lock` | `gh actions-lock --no-narrow --no-interactive` | all workflows in `.github/workflows`, once per repository |

For GitHub Actions, install [github/gh-actions-lock](https://github.com/github/gh-actions-lock)
with `gh extension install github/gh-actions-lock` and authenticate `gh`.
When `upd --apply --lock` changes a workflow reference and
`.github/workflows/actions.lock` already exists, `upd` runs the extension from
the repository root. SHA pins stay pinned and partial tags keep their precision.
The extension can update transitive entries across workflows. A failed
refresh restores the workflows and lockfile together. Plain `--apply` leaves
the lockfile alone. For automated pull requests, include
`.github/workflows/actions.lock` in the workflow's `allowed-paths`.

For uv, no check-only (`--check`, `--check-exists`, `--dry-run`), script
(`--script`), upgrade (`--upgrade`, `--upgrade-package`, `--upgrade-group`), or
resolver override flags (`--resolution`, `--prerelease`, `--fork-strategy`,
`--no-sources`) are added. The job is to refresh the project's lockfile using
its configured policies. The one exception is a cooldown: its first pass adds
`--exclude-newer` and `--exclude-newer-package`, then a plain `uv lock`
confirms the result (see [Lockfiles](configuration.md#lockfiles)). `upd` passes no `uv sync` options,
because it never invokes that command. Run `uv sync` yourself to synchronize
the environment after reviewing updates.

`uv lock` and `poetry lock` need no targeting flag. Without `--upgrade`
they re-resolve only what the rewritten manifest forces and keep every
other locked version, so naming the changed packages would narrow
nothing. Poetry 2 removed `lock --no-update` and made its behaviour the
default, so `upd` reads `poetry --version` and passes the flag to Poetry
1 and to a Poetry whose version it cannot read: on Poetry 2 the flag
fails loudly, where the bare command on Poetry 1 would silently refresh
every locked version.

`cargo update -p` and `bundle lock --update` name the packages `upd`
rewrote, and `update` always has at least one to name because a
manifest is only refreshed when something in it changed. `audit
--fix-audit --apply` can reach the lockfile with nothing rewritten: when
the manifest already admits the fixed version but the lockfile still
resolves the vulnerable one, there is no package to name and `upd` runs
`cargo update --workspace` or plain `bundle lock` instead. Both re-lock
the whole manifest and keep every locked version the manifest still
admits, the same scope as `uv lock`. The `Cargo.lock` of a nested workspace,
such as `fuzz/Cargo.lock`, is synced after the root's with `cargo update
--workspace` too, so it changes only where a raised requirement rules out
the release it holds.

`cargo update -p` prefers the releases that stay locked for other crates, so
it can also move a crate `upd` did not touch to an older release of a
dependency that crate accepts a range of, as in
`windows-sys = ">=0.52, <0.62"`. `upd` compares `Cargo.lock` with what it was
before the command, points such a crate back at the release line it had, and
runs `cargo update --workspace` to have Cargo confirm the result. A move Cargo
insists on stays. A release that a security fix replaces is never brought
back. The same holds for the `cargo update --precise` runs behind cooldown
holds and transitive fixes, and for a nested workspace's own `Cargo.lock`.

Apart from one old bun release named below, `--lock` never installs or
syncs anything. No `uv sync`, `poetry
install`, `pip install`, `npm install` into `node_modules`, `bundle
install` or `cargo build` is run, no `node_modules` tree is created or
modified, and npm runs with `--ignore-scripts` so no lifecycle script of
the project or of a dependency executes. bun accepts `--lockfile-only`
from 1.1.43; an older bun ignores the flag and installs into
`node_modules` as a plain `bun install` would. One package manager sets
up an environment of its own: `poetry lock` creates the project's
virtualenv when none exists, though it installs nothing into it, and
Poetry's `virtualenvs.create false` setting skips that step. `go mod tidy`,
`dotnet restore` and `terraform providers lock` have no lockfile-only
form: they download the modules, packages or providers they need to
write the lockfile, and `dotnet restore` also writes its restore outputs
under `obj/`.

Manifests whose `upd` pass produced zero changes have their lockfile
refresh skipped entirely. A directory where only config pins were
applied is still refreshed, and the changed-package list includes
those pinned packages so `cargo update -p <pkg>` / `bundle lock --update <pkg>` stay scoped.

A refresh is a transaction for each group of manifests sharing lockfiles.
For uv workspaces, `upd` follows `[tool.uv.workspace].members` and `exclude`,
even when only a member subdirectory or manifest was selected. Before writing,
it captures the root manifest, all declared member manifests (including members
not selected for updates), and the existing root lockfiles. It runs `uv lock`
once from the workspace root after applying the selected manifest updates.
Unrelated nested projects and excluded members keep separate transactions.
An invalid or ambiguous workspace, or a file that cannot be captured, stops
`--lock` before manifest writes. Workspace patterns that reach outside the root
are currently rejected. Workspaces without an existing root `uv.lock` retain
the usual no-lockfile behavior; a stray member lockfile is not used as a
substitute. Other ecosystems retain their directory-based lockfile groups.

When a refresh command fails, or its tool is not installed, captured manifests
and lockfiles are put back exactly as the run found them, preserving existing
uncommitted edits. The output names what was rolled back, and the run exits 2.
Other groups keep their successful updates. In JSON output each rolled-back
entry carries `"status": "rolled_back"` and the file's `errors` gains an entry
of kind `lockfile`. If a captured file cannot be restored, the error names it
and every update in the affected group is reported `failed`, not `rolled_back`
or applied. The named file then needs restoring manually.

Resolution uses `uv lock`; it does not synchronize or install the project
environment. To keep manifest edits without validating the lockfile, run
`update --apply` without `--lock`, or `audit --fix-audit --apply --no-lock`.
`audit` implies `--lock`; only `--no-lock` turns it off.

## Bump levels

`--only-bump` and `--max-bump` classify a change by comparing the two version
numbers:

| Change | Level |
|--------|-------|
| `1.2.3` -> `2.0.0` | major |
| `1.2.3` -> `1.3.0` | minor |
| `1.2.3` -> `1.2.4` | patch |
| `0.12.1` -> `0.13.0` | **major** |
| `0.0.3` -> `0.0.4` | **major** |
| `0.12.1` -> `0.12.4` | patch |

Below `1.0.0` the compatible range is narrower than the version numbers suggest.
SemVer leaves a zero major version unstable, and Cargo and npm both read `^0.12`
as `>=0.12, <0.13`, so moving from `0.12` to `0.13` breaks callers exactly the
way `1.0` to `2.0` does. `upd` therefore classifies such a step as major, which
holds it behind a `--max-bump minor` ceiling instead of applying it unattended.
The same reasoning goes one digit further down, where `^0.0.3` means
`>=0.0.3, <0.0.4` and every release is breaking.

Where a manifest pins a range rather than an exact version (`^1.2.3`, `>=1.0`,
`~=1.4`), the level is read from the range's lower bound, which is the same
anchor the ceiling compares. A spec and a bare version therefore always report
the level that decided whether the change was let through. A range with several
clauses is a set, not a sequence, so the lower bound is found wherever it was
written: `botocore<1.35.0,>=1.34.0` and `botocore>=1.34.0,<1.35.0` are one
requirement and answer alike.

An update moves that lower bound and leaves every other clause exactly as the
author wrote it, so `>=1.0, <2.0` becomes `>=1.5.0, <2.0`. An upper bound is
also honored when picking the new version: the release chosen is the newest one
the requirement already admits, never one above the cap.

Only an *inclusive* lower bound is that anchor. `>1.2.3` names the one version
its author refuses rather than the one they are on, a ceiling (`<3`, `<=3`) and
an exclusion (`!= 1.5`) name no floor at all, an npm OR range (`^1 || ^2`) has
no single branch to edit, and a NuGet interval (`[12.0.0,14.0.0)`) is not a form
`upd` writes. None of them is raised, and none is reported as an update. Each is
still measured against the registry and lands in one of three places: counted as
up to date when the constraint admits the newest release, a warning in
`files[].warnings` naming the release and the constraint when it does not, or an
error in `files[].errors` when the spec cannot be read. Only the last changes
the exit code, and it does so deliberately: nothing looked at that dependency,
so counting it as up to date would put a green tick over an unchecked answer.

A `[pin]` onto one of these specs is reported the same way. A pin names the
version the spec must resolve to, and a spec with no floor has nowhere to put
it: writing the pinned version over the number such a spec does contain would
raise a ceiling or invert an exclusion rather than pin anything. The pin is
reported in `files[].errors` and the spec is left as its author wrote it.

An update above the ceiling is reported as held back, in `files[].capped` and
`summary.capped`. It is never counted as up to date, and it does not change the
exit code: the ceiling exists to keep such a change out of the gate, so a run
can exit `0` with work waiting in `capped`. This covers lock-only version
floors as well: a transitive package whose newer release sits above the ceiling
is reported against every manifest the floor would have been written to. A
manifest already carrying the floor is one of them, since the floor is not the
only thing the update moves: the constraint needs no rewrite, the lock below it
does, and regenerating that lock is the work the ceiling is holding back.

Some writes carry no version step a level can select: a configured `[pin]`, a
Nix flake revision, a refreshed container image digest, a `[normalize.pyproject]` rewrite of a requirement with no
inclusive lower bound, a reshape that keeps the version, the `rvben/upd`
self-pin in a workflow, and a release comment written beside a SHA pin. The
ceiling does not hold these back, so `--only-bump major` still writes them.
`--strict-bump` (which requires `--only-bump`) holds them too, so the run writes
exactly the registry-selected versions at the selected levels and nothing else.
Two runs that split the work by level, such as a major-only run beside a
`--max-bump minor` run, then never both write the same change. Each held write
is a `capped` entry with `reason: "strict-bump"` and `write` naming its kind
(`pin`, `revision`, `unanchored`, `reshape`, `self-pin` or `annotation`).
`bump` is `"revision"` for a flake or digest revision and is omitted for a reshape, an
annotation and an unanchored rewrite, none of which steps from one version to
another. A lock-only version floor taken from `[pin]` is held the same way.
Without `--strict-bump` none of this changes.

`audit --package NAME` limits both advisory queries and automatic fixes to
matching package names, including transitive dependencies. Repeatable selectors
and globs such as `--package 'brace-*'` use the same matching rules as updates.

npm audit fixes for transitive dependencies preserve each installed
compatibility branch. For example, vulnerable `brace-expansion` 2.x and 5.x
copies receive separate `brace-expansion@^2.0.0` and
`brace-expansion@^5.0.0` overrides, with bounded replacement ranges such as
`^2.1.4` and `^5.0.9`. Zero-major versions retain their caret-compatible
minor or patch boundary. A fix outside that branch is `unfixable`: update
the parent dependency rather than force its dependency onto an incompatible
API. Existing overlapping or nested override policies also require manual
reconciliation. A global `$name` override is refused when direct and
transitive copies occupy incompatible branches, including healthy copies.

A floor `upd` cannot write is a separate answer, not a capped one, because no
ceiling is holding it: it is reported in `files[].updates[]` with its own
`status` and an `error` naming what to do instead. Held back and blocked are
decided independently, so a candidate gets the same verdict wherever the ceiling
sits, and only the manifests that would really have taken the floor are
described as waiting on `--max-bump`. Three things can refuse it. The lock may
have no floor mechanism at all (`poetry.lock`), which makes the verdict belong
to the lock rather than to the package: one transitive package resolved by both
a `uv.lock` and a `poetry.lock` is held back for the uv project and
`unfixable` for the poetry one. The manifest may already hold an entry `upd`
will not rewrite, such as a multi-clause `constraint-dependencies` entry or an
npm override in the nested object form, which is `unfixable` too. Or `--no-lock`
may be in force against a `cargo-precise` floor, which mutates nothing but
`Cargo.lock` and so reports `skipped`. An `unfixable` entry is counted in
`summary.unfixable` and a `skipped` one in `summary.skipped_floors`; like
`capped`, none of these is folded into the up-to-date tally and none changes the
exit code.

One floor is written per manifest and package, whatever the lock holds: an
`overrides` or `constraint-dependencies` entry lifts every locked copy of the
package at once. Held back is reported against that same single floor, so a
package locked at several versions produces one `capped` entry per manifest,
carrying the highest locked version, and produces none at all when a copy within
the ceiling is already floored to a version that covers the rest. A refusal
folds the same way, since it is the same floor being refused: a package locked
at several versions produces one `unfixable` or `skipped` entry per manifest,
whichever side of the ceiling it falls. The exception is `cargo-precise`, where
each locked copy is lifted by its own `cargo update --precise` and so is its own
entry.

Sibling projects that lock the same package each answer for themselves. A floor
is written to a project only if that project's own `.updrc` admits the package,
so an `ignore` entry keeps the floor out of that manifest (reported in its
`ignored[]`) without withholding it from a sibling whose config says nothing
about the package. Ignoring is a complete answer: an ignored project is not
reported as held back or as unfixable either, since neither describes a floor
that project asked for.

## Stable exit codes

| Code | Meaning |
|------|---------|
| `0` | Success. No action required, or updates applied cleanly |
| `1` | Pending updates or misalignments found (dry-run / `--check`), or `upd --check --fail-on-blocked` found a dependency refused by a safety check. Not an error. Unsupported or unexamined pins, ordinary cooldown holds and bump limits do not count as safety refusals. |
| `2` | An error was reported. A file could not be read/written, a required path does not exist, a lockfile refresh failed (its directory is put back as the run found it), a dependency could not be checked (its constraint could not be read, or its registry lookup did not answer), or `--interactive` was given with no terminal on stdin. Takes precedence over every other code. An interactive session reports these the same way a plain run does, after applying whatever it approved |
| `3` | Network error. A registry was unreachable or timed out |
| `4` | Invalid CLI arguments or an unparseable dependency file / configuration |
| `6` | Vulnerabilities found (`upd audit`). Under `--fix-audit`, a vulnerability left unresolved: its fix was blocked, skipped, or reported unfixable, or `--no-lock` left the lockfile at the vulnerable release when the manifest already required the fix, even when other fixes in the run applied. Pass `--no-fail` to force exit 0. |

> The authoritative exit-code contract is emitted by `upd schema` (`outcomes` and
> `errors`). A bare `upd` / `upd audit` already signals these codes. `--check` makes
> `update` read-only and gates `align`, which otherwise exits 0. With `update`,
> `--check --fail-on-blocked` additionally exits 1 for safety refusals; failed
> registry requests still exit 2 and take precedence. `--fail-on-blocked` is
> rejected on other subcommands and with `--interactive` or `--show-config`.

A release or checksum-asset lookup answered with HTTP 404 is treated as missing
metadata and a safety refusal. GitHub can also use 404 to conceal a private
repository, so check credentials when an expected release is missing. Other
unsuccessful HTTP statuses, transport or body-read failures, and release-metadata
JSON that cannot be decoded are request errors. Successfully received checksum
contents that fail validation remain safety refusals. A failed
tag-list request is always an error, including 404, because no list was obtained.

## Stable output

- **Text output** is designed for humans. Exact wording, colour, and spacing may change between minor versions, so do not parse it.
- **JSON output** (`--format json`) follows an additive schema. New
  fields may appear in minor releases; existing fields will not change
  type, be renamed, or be removed before `1.0`.

## Stable configuration

- `.updrc.toml` / `upd.toml` / `.updrc` discovery order and the `ignore` array + `[pin]` table are stable.
- New top-level keys may be added in minor releases, but will always default to the pre-existing behaviour.

## Not covered by stability guarantees

- Error message wording and verbose/debug log lines.
- Cache file layout on disk (`$UPD_CACHE_DIR/versions.json`).
- The `upd` Rust library crate. Internal types may change between any releases. Depend on the CLI, not the crate.
