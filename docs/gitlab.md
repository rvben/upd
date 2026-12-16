# GitLab merge requests

`upd` ships a reusable GitLab CI template that maintains one rolling dependency
merge request. The template installs a pinned `upd` release and runs
`upd gitlab run`, which edits the checkout and safely owns the branch, commit,
merge request, and optional GitLab-native auto-merge.

Every run rebuilds the automation branch from the latest default branch. That
keeps the proposal current and limits the branch to one generated commit.

## Set up authentication

Create a dedicated token with `api` and `write_repository` scopes. Its role must
be allowed to create branches and merge requests (normally **Developer**) and,
when auto-merge is enabled, merge into the protected target branch.

Project access tokens are available for self-managed GitLab and for GitLab.com
Premium or Ultimate. On GitLab.com Free, use a narrowly scoped group access token
or personal access token instead.

Add the token under **Settings > CI/CD > Variables** as
`UPD_GITLAB_TOKEN`. Mark it masked and protected, and schedule the protected
default branch so the variable is available.

`CI_JOB_TOKEN` is deliberately unsupported: its merge-request API permissions
are read-only, and Git pushes authenticated by job token do not start pipelines.

## Include the template

Reference an immutable commit and configure the template through typed inputs:

```yaml
include:
  - remote: "https://raw.githubusercontent.com/rvben/upd/<FULL_COMMIT_SHA>/ci/gitlab-dependency-update.yml"
    inputs:
      min_age: "7d"
      max_bump: "minor"
      validation_command: "make test"

upd-dependency-update:
  extends: .upd-dependency-update
```

Replace `<FULL_COMMIT_SHA>` with a revision containing the template, preferably
the `chore(release): refresh integration pins` commit that follows a release:
that revision's default `upd_version` is the release itself, while the tagged
revision still defaults to the release before it. Pinning the
include prevents a later repository change from silently changing executable CI
code. The template also pins its default container by digest and its `upd`
archive by version and SHA-256.

If your GitLab instance cannot fetch public remote includes, mirror or copy
[`ci/gitlab-dependency-update.yml`](../ci/gitlab-dependency-update.yml) into the
project and use `include: project` or `include: local`. The file has a GitLab
`spec:inputs` interface, but is not published as a Catalog component because its
canonical source is outside GitLab.

The job uses the existing `test` stage by default and runs only for scheduled or
manually started (`web`) pipelines. Create a pipeline schedule targeting the
default branch. If the project defines `workflow: rules`, those rules must allow
both pipeline sources.

## Choose the job image

The safe default updates manifest constraints only (`lock: false`). Its pinned
Debian image contains no language toolchains, so it is suitable for repositories
that do not regenerate lockfiles or run ecosystem-specific validation.

For lockfiles and validation, use the same digest-pinned CI image as the project:

```yaml
include:
  - remote: "https://raw.githubusercontent.com/rvben/upd/<FULL_COMMIT_SHA>/ci/gitlab-dependency-update.yml"
    inputs:
      image: "registry.example.com/my-group/my-project/ci@sha256:<IMAGE_DIGEST>"
      lock: true
      prepare_command: "corepack enable"
      validation_command: "npm test"

upd-dependency-update:
  extends: .upd-dependency-update
```

The image must provide the tools needed by the selected ecosystems. The template
bootstraps Bash, Git, curl, tar, and checksum utilities with `apt-get` or
`apk` only when they are absent. `prepare_command` can initialize existing tools,
but must leave the repository clean; dependency updates belong exclusively to
`upd`.

## Inputs

| Input | Default | Purpose |
|-------|---------|---------|
| `stage` | `test` | Existing pipeline stage for the job |
| `image` | pinned Debian digest | Linux job image; Debian and Alpine bootstrapping are supported |
| `upd_version` | `v0.18.12` | Exact released `upd` version |
| `upd_sha256` | built in for the default version | Exact archive checksum when changing the version or target |
| `upd_target` | detected | Release target; Linux x86-64 and ARM64 GNU are detected |
| `paths` | `.` | Whitespace-separated repository paths passed to `upd` |
| `langs` | empty | Comma-separated ecosystem filter |
| `packages` | empty | Comma-separated exact-name or case-sensitive glob filter |
| `min_age` | `7d` | Minimum eligible release age; empty uses project configuration |
| `max_bump` | `minor` | Highest applied bump; empty uses project configuration |
| `lock` | `false` | Regenerate lockfiles; requires ecosystem tools in the image |
| `security_remediation` | `true` | First move dependencies with a published advisory to the lowest release that resolves it (see [Security fixes](#security-fixes)) |
| `prepare_command` | empty | Prepare project tooling without modifying repository files |
| `validation_command` | empty | Check updates before publishing |
| `branch` | `automation/upd-dependencies` | Automation-owned rolling branch |
| `commit_message` | `chore(deps): update dependencies with upd` | Generated commit message |
| `mr_title` | derived from update evidence | Optional merge-request title override |
| `auto_merge` | `false` | Ask GitLab to merge after project checks pass |
| `ignore_approvals` | `false` | Allow zero approvals on the ordinary auto-merged MR when the project also consents |
| `major_mr` | `false` | Keep a second rolling merge request for the major-version upgrades `max_bump` holds back (see [Major upgrades](#major-upgrades)) |
| `major_branch` | `automation/upd-dependencies-major` | Automation-owned rolling branch of the major merge request |
| `major_commit_message` | `chore(deps): update major dependencies with upd` | Generated commit message of the major merge request |

Input types and formats are checked while GitLab creates the pipeline. The job
runs `upd gitlab run`, so `upd_version` must name a release that provides that
command; an older release fails with an unrecognized-subcommand error. When
changing `upd_version` or `upd_target`, also supply the published archive digest:

```yaml
include:
  - remote: "https://raw.githubusercontent.com/rvben/upd/<FULL_COMMIT_SHA>/ci/gitlab-dependency-update.yml"
    inputs:
      upd_version: "v0.18.12"
      upd_target: "x86_64-unknown-linux-gnu"
      upd_sha256: "7d1c8ef58ceefbee6b24a7d97c9195895edfdf355cdb16a946bf989478bfd587"
```

The runner needs outbound HTTPS access to the pinned GitHub release artifact.
For isolated runners, vendor the binary in a trusted internal image and adapt a
local copy of the template.

## Safety and lifecycle

The template:

- downloads an exact release artifact and verifies its SHA-256 before execution;
- serializes jobs with a resource group;
- passes `UPD_GITLAB_TOKEN` only to its own Git and GitLab API calls, never to
  `prepare_command`, `validation_command`, or the dependency update itself;
- starts from the latest default branch on every run;
- pauses if the automation branch contains commits outside its single generated
  commit, preserving the branch and adding a notice to the open merge request;
- updates the remote branch with a lease on the commit it last saw, never a
  blind force push, and fails with a conflict if the branch moved meanwhile;
- leaves the branch untouched when it already holds exactly the commit the run
  would write (same content, on the current default branch, with the configured
  identity and message), so a scheduled run with nothing new does not restart
  the merge request's pipeline or reset its approvals, and edits the merge
  request only when its title or description differ;
- refuses ambiguous duplicate open merge requests;
- fails if preparation or validation leaves unexpected repository changes;
- applies security fixes in a separate step before the update, from the same
  checkout and with the same token isolation, and stops before the update if
  one fails;
- retains the machine-readable update and security reports as a one-week CI
  artifact;
- creates or updates one automation-owned merge request; and
- lease-deletes the obsolete branch and then closes its merge request when no
  eligible updates remain, so a commit pushed during the run keeps the merge
  request open.

The pause check runs before both branch replacement and no-update cleanup. If
someone needs to adapt an update, they can commit to the automation branch;
scheduled runs will leave that work in place. Automation resumes after those
commits are removed or the merge request is resolved. The check expects the
existing branch to contain one commit, based on the default branch's history,
that automation wrote: either a commit with the configured automation author
and committer email and the exact commit message, or the commit that the
single open merge request's description records in a hidden
`<!-- upd-commit: ... -->` line. Every publishing run writes that record, so a
run can still replace its own commit after the `commit_message` input or
`UPD_GIT_EMAIL` changes while a merge request is open. A merge request whose
description lacks the record, such as one last updated by an earlier upd version,
still pauses after such a change; delete the automation branch to let the
next run start over. The name is not part of the check, so changing
`UPD_GIT_NAME` alone never pauses.

Treat the configured branch, generated commit, title, and description as
automation-owned unless intentionally pausing the branch as above.

## Merge-request review experience

The template derives a concise title from the machine-readable update report.
A single update becomes a title such as
`chore(deps): update serde to 1.0.228`; multi-package proposals report the exact
number of updated dependencies. Set `mr_title` only when a project needs a fixed
override.

GitLab and GitHub share the same bounded presentation schema. The merge request
leads with review status, exact version and file changes, active update policy,
validation evidence, policy-held releases, and dependencies that need manual
attention. GitLab uses project-native Markdown rather than GitHub alert syntax.

Registry and manifest text is stripped of control characters and escaped before
rendering. The complete update report, presentation JSON, and rendered merge
request description are retained under the `.upd-ci` pipeline artifact even when
the description reaches its display budget.

## Rate-limited lookups

A registry that rate limits a lookup has said nothing about that dependency.
When the only errors an update reports are rate-limited lookups, the run keeps
the rest of the update: each unchecked dependency stays as it was found, is
printed to the job log as an `upd warning:` line and is listed under "Needs
attention" with the registry's message. Any other error still fails the run,
and so does a rate limit in a security audit, since a fix that was not checked
cannot be reported as applied.

GitHub allows 60 anonymous API requests an hour for each address, which a
shared runner spends quickly on GitHub Actions, pre-commit hooks and release
lookups. Set `GITHUB_TOKEN` (or `GH_TOKEN`) in the job's variables to raise the
limit; a read-only token without scopes is enough for public repositories. A
repository that refuses the request while quota remains is reported as access
denied, which is an error.

## Security fixes

Before the update, each run applies `upd audit --fix-audit`: every dependency
with a published advisory moves to the lowest release that resolves it. The
fix follows the advisory, not the update policy, so `min_age`, `max_bump` and
`packages` do not hold it back; `paths`, `langs` and the repository
configuration still apply, so a package the configuration ignores, or pins
below the fix, is left as it is. The update then runs on top, under its usual
policy.

The merge request lists the fixes first, with their advisories and severity, and
its title says so (`fix(security): resolve advisory in lodash`). A merge request
that carries only security fixes is still published. Advisories are looked up
through [OSV](https://osv.dev), so the runner needs outbound HTTPS access to
`api.osv.dev`.

A fix's relock can lock other releases besides the fix, such as a new
transitive dependency the fixed version requires. The security step reads each
relocked lockfile back against `min_age`, and lists every release it finds
inside the freshness window, other than the fixes themselves, under "Needs
attention". upd leaves them locked, since holding one back could undo the fix.

The update runs after the fixes and can move a fixed dependency again. When
it changes the tree the fixes left, upd audits the result once more, over the
same paths and languages. A fixed dependency that audit finds vulnerable again
is listed under "Needs attention" with the release it moved to, the
advisories that affect it and the files the security step fixed it in (that
audit does not say which lockfile holds the release), and its advisories no
longer count as resolved;
the merge request is still published. For a fix that awaits lockfile
regeneration, the vulnerable version the security step found is not flagged
again, since a lockfile left as it was still records it. An
audit of the updated tree that reports errors stops the run, as a security
report with errors does.

A security audit can also report something it could not check, such as a
release a fix's relock locked whose age the registry could not tell. Each such
warning, from the security step or from the audit of the updated tree, is
printed to the job log and listed under "Needs attention", since what it names
was not verified.

With `lock: false`, a fix rewrites the manifest only and is marked as awaiting
lockfile regeneration: until a lockfile is regenerated it still records the
vulnerable version. A fix that can only be made in a lockfile (a Cargo
transitive dependency, for example) needs `lock: true` and is listed under
"Needs attention" meanwhile, and so is a dependency whose manifest already
requires the fix while its lockfile still records the vulnerable version.
With `lock: true`, a fix a manifest requirement excludes is listed there too,
with the requirement that blocks it, as is a fix upd did not write, with the
reason: the configuration ignores or pins the package, for example. Advisories
no release resolves have their own section. None of these stop the run; a
security fix that fails, or a security report with errors, stops it before the
update, since publishing a partial result would hide the gap.

The security report is kept beside the update report as
`.upd-ci/upd-security-report.json`, and the audit after the update as
`.upd-ci/upd-security-recheck.json`. Set `security_remediation: false` to leave
advisories to another process.

## Auto-merge

Auto-merge is deliberately opt-in:

```yaml
include:
  - remote: "https://raw.githubusercontent.com/rvben/upd/<FULL_COMMIT_SHA>/ci/gitlab-dependency-update.yml"
    inputs:
      validation_command: "make test"
      auto_merge: true

upd-dependency-update:
  extends: .upd-dependency-update
```

The template sends GitLab the exact source commit SHA. GitLab still enforces
required pipelines, approvals, resolved discussions, protected branches, and
merge trains. Approval requirements remain unchanged unless both sides explicitly
enable the [approval override](#approval-overrides). Turning `auto_merge` off
cancels auto-merge if this job previously enabled it.

GitLab records a push and rechecks the merge request in background jobs, so
right after pushing, the job waits for the merge request to head the pushed
commit and for its mergeability check to finish before it requests
auto-merge, and retries opening a merge request while GitLab does not list the
new branch yet. Each wait gives up after at most about a minute and a half; a
job that gives up fails with a network error (exit code 3), and the next run
picks up where it stopped.

The `auto_merge` API option requires GitLab 17.11 or newer. Creating and updating
merge requests works on older supported versions without that option.

## Approval overrides

To migrate Renovate's `gitLabIgnoreApprovals`, enable `ignore_approvals: true`
in the central template (or `UPD_IGNORE_APPROVALS=true`) and commit this to the
project's own default-branch configuration:

```toml
[automation]
auto_merge = true
ignore_approvals = true
```

Both flags default to false. The effective override requires central consent,
project consent, and effective auto-merge. `UPD_SHARED_CONFIG` cannot supply
project consent. The setting affects only upd's ordinary rolling merge request,
never its major-upgrade proposal or other merge requests. The MR must originate
in the same project and be authored by the token user. Dry runs do not edit rules.

After GitLab reports the pushed SHA and finishes checking it, upd sets editable
`any_approver` and `regular` merge-request approval rules to zero, preserving their
approvers and hidden groups, then arms auto-merge for that SHA. Project-wide rules
are never edited. Pair this with **Pipelines must succeed** so unattended merges
remain gated by CI. Resetting approvals on push still works with zero required
approvals.

The token needs permission to edit merge-request approval rules, in addition to
the existing auto-merge role and branch permissions. GitLab Premium/Ultimate
provides the [approval rules API](https://docs.gitlab.com/api/merge_request_approvals/).
The author must be allowed to override rules; a stronger token does not grant
consent to bypass policy. With **Prevent editing approval rules in merge requests**,
Code Owner requirements, or policy-generated requirements, upd leaves those rules
alone and still requests auto-merge. Logs and the published JSON `approvals` field
report why an override was unavailable. Network and unexpected API failures fail
the run rather than silently claiming success.

Before changing rules, upd saves a recovery journal in an internal note authored
by the token user, bound to the numeric project ID, MR, branch, and bot identity.
Keep these notes until recovery completes; replacing the MR description is safe.
The token must be able to create and edit its own MR notes as well as edit rules.
An API failure after a partial override triggers rollback and leaves the journal
active if recovery cannot complete. Unexpected failures fail the run and report
both the original failure and any recovery failure.

At the start of each run, upd reads consent from the fetched default branch before
executing repository commands. When consent and branch ownership still hold and
the journal and zero requirements verify, upd retains the existing override.
Unchanged runs do not create another journal or cancel and requeue auto-merge or
a merge train. An updater failure can leave that already-consented MR armed.

If consent is withdrawn, the branch is paused, or the override no longer verifies,
upd cancels auto-merge and restores the pending override before repository
commands execute. Organization runs also recover an existing rolling MR after the
project withdraws overall automation consent. Recovery is limited to the configured
rolling branch; keep that branch and the bot identity unchanged until recovery
completes. Consent withdrawal takes effect when upd next runs; it cannot revoke an
already completed merge. Dry runs do not perform recovery.

For a set of purely inherited rules, restoration removes the journaled MR copies
and verifies GitLab has returned to live project inheritance, including rules
added while the override was active. MR-only rules retain their original counts
and approvers. Independently strengthened or edited rules are preserved; conflicts
require manual reconciliation and leave auto-merge cancelled. Mixed inherited and
MR-only rules, hidden approvers, or ambiguous source rules are conservatively
reported as unsupported before any override is attempted. If an administrator
locks per-MR overrides while a journal is active, upd verifies that project
inheritance is effective and retains the journal until the lock is lifted.
Auto-merge stays cancelled while recovery is pending, so unlocking the project
cannot reactivate dormant zero requirements under an armed merge.

Before excluding a project from the central run, disabling the job, or renaming
the rolling branch, turn off the override and complete one recovery run. Excluded
projects and previous branch names are not visited. If a permanent project lock
prevents recovery, cancel auto-merge and close the affected MR. After preserving
any human work, delete its rolling branch; the next run creates a fresh MR with
current project rules. Keep the old journal and do not reopen that old MR until
its rules have been reconciled.

For manual reconciliation, first cancel auto-merge and restore the appropriate
requirements through GitLab, including current project policies and any human
edits. Then delete only the bot's active recovery note to acknowledge completion;
use the note author or an administrator with access to delete the note, subject
to [GitLab's note permissions][note-permissions]. Do not delete the note while
zero requirements still need recovery. After changing bot identity, use the old bot
identity to recover first, or follow this manual procedure. upd will not treat
another user's note as recovery authority.

The optional published JSON `approvals` object has a stable `status` and a
human-readable `detail`. Status values are `overridden`, `retained`, `already_zero`,
`policy_denied`, `unavailable`, `rolled_back`, `restored`, and `recovery_pending`.

GitLab has no atomic transaction for multiple approval rules. Run only one upd
writer for each target project. The supplied templates serialize runs through
`resource_group`; do not run separate central pipelines, templates, or CLI
processes concurrently against the same rolling branch. The journal is checked
again before arming auto-merge, but it does not replace this serialization.
Existing MRs are checked for recovery notes even when the flag is off; projects
without pending journals receive no approval-rule mutations.

[note-permissions]: https://gitlab.com/gitlab-org/gitlab/-/blob/master/app/policies/note_policy.rb

## Major upgrades

`max_bump` keeps the rolling merge request small enough to merge routinely, which
leaves major-version upgrades waiting. Setting `major_mr` proposes them in a
second rolling merge request of their own:

```yaml
include:
  - remote: "https://raw.githubusercontent.com/rvben/upd/<FULL_COMMIT_SHA>/ci/gitlab-dependency-update.yml"
    inputs:
      max_bump: "minor"
      auto_merge: true
      major_mr: true

upd-dependency-update:
  extends: .upd-dependency-update
```

After the usual merge request, the same job starts again from the default
branch on `major_branch` and asks `upd` for major-version upgrades alone
(`--only-bump major --strict-bump`). The two merge requests never carry the
same change:

- The major merge request holds only version upgrades that cross a major
  version. Configured pins, Nix flake revisions, and other rewrites that are
  not a major upgrade stay in the ordinary merge request, even when no major
  upgrade is available.
- The ordinary merge request still lists the minor and patch releases its
  ceiling held, and replaces the held majors with a link to the open major
  merge request.
- `major_mr` needs `max_bump` set to `minor` or `patch`; with no lower ceiling
  the ordinary merge request already carries major upgrades, and the job
  refuses to start. `major_branch` must differ from `branch` and from the
  default branch, and neither may be nested under the other's name (`deps`
  and `deps/major`), since git cannot hold both.

upd never merges the major merge request. Its description says so, `auto_merge`
does not apply to it, and a run that publishes to it and finds auto-merge armed
(enabled by hand, say) cancels it. It is meant for a person to review the
breaking changes and merge by hand.

Everything else works as in the ordinary lane, per branch:

- `prepare_command` and `validation_command` run again for the major lane, in a
  checkout reset to the default branch, so nothing from the ordinary lane leaks
  into it.
- A commit someone pushes to one lane's branch pauses only that lane.
- When no major upgrade remains, the branch is deleted and its merge request
  closed.
- `mr_title` applies to the ordinary merge request only; the major merge
  request's title is always derived from its updates.
- Its evidence is kept beside the ordinary lane's in the `.upd-ci` artifact,
  as `upd-major-report.json`, `upd-major-presentation.json`, and
  `upd-major-mr-description.md`.

Both merge requests start from the same default branch, so merging one can
leave the other conflicting, for example when both change the same lockfile.
The next scheduled run rebuilds each branch from the new default branch, which
clears the conflict; there is no need to resolve it by hand.

The lanes fail independently: a failed ordinary lane still lets the major lane
run, and the job fails if either lane failed.

## Running `upd gitlab run` directly

The template is a thin wrapper: it installs and verifies `upd`, then runs
`upd gitlab run`. A project that vendors `upd` in its own image can call the
command from its own job instead. It reads the GitLab CI job environment:

| Variable | Required | Meaning |
|----------|----------|---------|
| `UPD_GITLAB_TOKEN` | yes | Token described under authentication |
| `CI_API_V4_URL`, `CI_DEFAULT_BRANCH`, `CI_PROJECT_DIR`, `CI_PROJECT_ID`, `CI_PROJECT_PATH`, `CI_SERVER_URL` | yes | Predefined by GitLab CI |
| `UPD_BRANCH` | no | Rolling branch (`automation/upd-dependencies`) |
| `UPD_PATHS` | no | Whitespace-separated paths (`.`) |
| `UPD_LANGS`, `UPD_PACKAGES`, `UPD_MIN_AGE`, `UPD_MAX_BUMP` | no | Update filters and policy; empty defers to project configuration |
| `UPD_LOCK`, `UPD_AUTO_MERGE` | no | `true` or `false` (`false`) |
| `UPD_SECURITY_REMEDIATION` | no | `true` or `false` (`true`); applies [security fixes](#security-fixes) first |
| `UPD_PREPARE_COMMAND`, `UPD_VALIDATION_COMMAND` | no | Bash commands run with `set -euo pipefail` in the checkout |
| `UPD_COMMIT_MESSAGE`, `UPD_MR_TITLE` | no | Commit message and title override |
| `UPD_GIT_NAME`, `UPD_GIT_EMAIL` | no | Automation commit identity (`upd automation`, `upd-automation@noreply.invalid`) |
| `UPD_MAJOR_MR` | no | `true` or `false` (`false`); enables the [major lane](#major-upgrades) |
| `UPD_MAJOR_BRANCH`, `UPD_MAJOR_COMMIT_MESSAGE` | no | Major lane branch (`automation/upd-dependencies-major`) and commit message (`chore(deps): update major dependencies with upd`) |
| `UPD_EXECUTABLE` | no | `upd` binary that performs the update (the running `upd`) |

The run switches the checkout between branches and resets it, so it needs a
clean checkout: one with uncommitted changes or untracked files is refused
(exit code 2) before either lane starts.

Progress goes to stderr. The outcome goes to stdout, as one line of text or, with
`--output json`, an object whose `outcome` is `clean`, `closed`, `published`, or
`paused`. A `published` outcome carries `pushed: false` when the branch already
held the update and only the merge request was checked. With `--dry-run` the
update, validation and ownership checks still run, but nothing is pushed and
nothing is written to GitLab; the outcome is then `would_publish` (with `push`
saying whether the branch would change), `would_close`, or `would_pause` in
place of the last three. When the security step ran, the JSON object also
carries `security` with the number of `fixes`, `pending_relock`, `blocked`,
`skipped`, `not_applied` and `unfixable` entries and of `advisories` resolved,
plus `young`, the releases a fix's relock locked inside the freshness window,
`reintroduced`, the fixed dependencies the update moved back to a
vulnerable release, and `audit_warnings`, the warnings the security audits
reported about what they could not check, each when there are any.
With the major lane enabled, its result follows on a second line of text, or
under `major` in the JSON object with the same fields. A lane that failed
reports the outcome `failed` with its `error` (`kind`, `message`, `exit_code`)
while the other lane's result is still reported.
Failures print a JSON error to stderr and exit with the code listed in
`upd schema`: 4 for missing or invalid settings, 3 for network and GitLab
server errors (retryable), 5 when the branch moved during the run, and 2 for
everything else, including API rejections and states the run refuses to act on.

## Organization mode

One central project can keep the rolling merge request in every project of a
group, with each project deciding for itself whether it takes part. The
[`ci/gitlab-organization-update.yml`](../ci/gitlab-organization-update.yml)
template runs `upd gitlab org run`, which lists the group's projects (subgroups
included) and, for each one that opted in, does exactly what `upd gitlab run`
does in a single project: same branch ownership rules, same lease-protected
push, same merge request.

### Opt in per project

A project takes part only when the configuration file at the root of its
default branch says so:

```toml
# .updrc.toml
[automation]
dependency_updates = true
auto_merge = true            # optional; the central job must allow it too
ignore_approvals = true      # optional; both sides and auto-merge must allow it
major_mr = true              # optional; the central job must enable it too
security_remediation = true  # optional; the central job allows it unless turned off
```

The file is found the way `upd` finds configuration (`.updrc.toml`, then
`upd.toml`, then `.updrc`). A quick read through the API skips projects that
have not opted in without cloning them; for the rest, the copy in the
default-branch commit the update starts from makes the final decision. A project without the file,
or without `dependency_updates = true`, is reported as not opted in. A file that
cannot be parsed, or that is not a regular file, is reported as invalid and
fails the job, so a broken opt-in is visible instead of silently ignored. The
update then runs with that file as its configuration, so the project's own
policy (cooldowns, ignores, pins) applies.

Turning `dependency_updates` off stops future runs from touching the project; an
existing merge request is left open for the project to close.

### Set up the central project

Create a group access token (or, on GitLab.com Free, a personal access token of
a dedicated service user) with `api` and `write_repository` scopes and a role
that can push branches and create merge requests in every project of the group,
normally **Developer**. [Approval overrides](#approval-overrides) additionally
need permission to edit the token user's own MR approval rules. When auto-merge
is used, the role must also be allowed to merge into the protected target branches.
Store it as the masked, protected `UPD_GITLAB_TOKEN` variable of the central
project. GitLab grants a new or
rotated token its access to the group's projects in the background, so for up
to a few minutes it can list only some of them; the first run after creating
or rotating the token may report fewer projects than the group holds.

```yaml
include:
  - remote: "https://raw.githubusercontent.com/rvben/upd/<FULL_COMMIT_SHA>/ci/gitlab-organization-update.yml"
    inputs:
      group: "my-group"
      exclude: "my-group/legacy-* my-group/sandbox/*"

upd-organization-update:
  extends: .upd-organization-update
```

Schedule a pipeline on the central project's default branch. The central project
itself is always skipped; give it its own `upd gitlab run` job if it needs
updates. The template requires GitLab 16.11 or newer, because it restricts its
report artifact to project members with the Developer role or higher. As with
the single-project template, include the pin-refresh commit that follows a
release: `upd_version` must name a release that provides `upd gitlab org run`.

### Organization inputs

| Input | Default | Purpose |
|-------|---------|---------|
| `group` | required | Full path or numeric ID of the group, subgroups included |
| `stage`, `image`, `upd_version`, `upd_sha256`, `upd_target` | as above | Job placement and the pinned `upd` release |
| `exclude` | empty | Whitespace-separated globs of project paths to leave alone |
| `langs` | empty | Comma-separated ecosystem filter applied to every project |
| `min_age` | `7d` | Shortest release age any project accepts; longer project cooldowns still apply |
| `max_bump` | `minor` | Highest applied bump; empty uses each project's configuration |
| `branch`, `commit_message` | as above | Rolling branch and generated commit message in every project |
| `auto_merge` | `false` | Allow auto-merge in projects that also set `auto_merge = true` |
| `ignore_approvals` | `false` | Allow the [approval override](#approval-overrides) in projects that also consent; requires effective auto-merge |
| `major_mr` | `false` | Keep a [major-upgrade merge request](#major-upgrades) in projects that also set `major_mr = true`; needs `max_bump` set to `minor` or `patch` |
| `security_remediation` | `true` | Apply [security fixes](#security-fixes) in projects that also set `security_remediation = true`; `false` turns them off everywhere |
| `major_branch`, `major_commit_message` | as above | Rolling branch and generated commit message of the major merge request in every project |
| `concurrency` | `4` | Projects processed at the same time (1 to 16) |
| `max_failed_projects` | `0` | How many projects may fail before the pipeline does; see [Letting some projects fail](#letting-some-projects-fail) |
| `dry_run` | `false` | Report what each project would get without pushing or writing to GitLab |
| `environment` | `upd-organization` | Environment the token variable is scoped to; only jobs that need the token declare it |
| `lock` | `false` | Regenerate lockfiles in [lock jobs that hold no token](#lockfiles-in-organization-mode), in projects that also set `lock = true` |
| `lock_runner_tags` | empty | Comma-separated tags of the runners reserved for lock jobs; required with `lock` |
| `runner_tags` | empty | Comma-separated tags of the runners for the lock pipeline's jobs that hold the token; empty for any runner |
| `lock_image` | `image` | Job image carrying the lock tools (uv, npm, cargo) for lock jobs |
| `organization_job` | `upd-organization-update` | Name of the job that extends `.upd-organization-update` |
| `lock_plan_job` | `upd-organization-lock-plan` | Name of the job that extends `.upd-organization-lock-plan` |

`min_age` is a floor rather than an override: a project that configures a
longer cooldown keeps it. Organization mode never runs `nix flake update`, which
would evaluate repository content in a job holding a group-wide token, so Nix
is always left out and `langs` cannot select it. Preparation and validation
commands are not offered here for the same reason: each runs a program the
repository controls, and none of them belongs in a job holding a group-wide
token. Lockfile regeneration can run such programs too (a build backend, for
example), so it is offered only in [lock mode](#lockfiles-in-organization-mode),
where it runs in jobs that never hold the token.

The organization job declares the `environment` input's environment (without
deploying to it), so the token variable can be scoped to it. Scoping is
optional without lock mode and required with it.

### Security fixes in organization mode

A project gets [security fixes](#security-fixes) only when both sides allow
them: the central `security_remediation` input, on unless set to `false`, and
`security_remediation = true` in the project's `[automation]` table. The
central default therefore changes nothing for a project that has not opted
in. Without lockfile regeneration, each fix rewrites the manifest and is
listed as awaiting it, exactly as with `lock: false` in a single project. In
[lock mode](#lockfiles-in-organization-mode), a project that consents to
lockfile regeneration gets its fixes relocked by its lock job.
Each opted-in project's report entry, `security_remediation`, says whether its fixes were
enabled and, when not, which side turned them off; the job log prints that
reason under the project's line.

### Lockfiles in organization mode

Regenerating a lockfile can run code the repository controls, such as a Python
build backend or tool configuration committed to the repository. A job that runs such code must never hold the group-wide token,
because the code could read it and push to every project in the group. Lock
mode therefore splits each project's update across jobs so that the job
running repository code holds no token, and the jobs holding the token run
only upd.

A project takes part only when both sides allow it: the central `lock` input,
and `lock = true` in the project's `[automation]` table. Supported lockfiles
are `uv.lock`, `package-lock.json`, `npm-shrinkwrap.json`, `Cargo.lock` and
`go.sum`. npm runs with `--ignore-scripts`; uv refuses to build source
distributions unless the project also sets `lock_build = true`.

A Go module is relocked with `go mod tidy`, run with `GOTOOLCHAIN=local` so
that it never downloads another Go toolchain, and `GOWORK=off` so that a
`go.work` file cannot pull other modules in. `go mod tidy` also rewrites
`go.mod`, and `publish` accepts only what it does there: requirements may rise,
appear or go, but one the update set stays at its planned version or higher;
the `go` line may only rise; a `toolchain` line may only go, once the `go` line
reaches it; every other directive, such as `replace`, stays as planned. The
regenerated `go.sum` may add and drop rows but not change a checksum the
original pins. An updated module can require a newer Go than the project
declares, so the `go` line can rise: the `publish` log notes it, and the merge
request says which Go building the project now needs. A module newer than the
lock image's Go fails the lock job with a hint to use a newer image. upd does
not run `go mod vendor`, so a project that vendors its dependencies needs it
run on the update branch.

When an update or security fix needs any other lockfile regenerated, such as
`yarn.lock`, upd leaves that lockfile's whole ecosystem out of the run, its
security fixes included, and publishes the rest. The whole ecosystem waits even
where the project also has a supported lockfile for it: a `poetry.lock` that
needs regenerating holds back the project's `uv.lock` too. The `prepare` log
carries a warning, its report lists the ecosystem under `left_out`, and the
merge request names it and its lockfiles. A project where upd finds nothing
else to look at is refused instead, and nothing is published for it.

```yaml
include:
  - remote: "https://raw.githubusercontent.com/rvben/upd/<FULL_COMMIT_SHA>/ci/gitlab-organization-update.yml"
    inputs:
      group: "my-group"
      lock: true
      lock_runner_tags: "upd-lock"
      lock_image: "registry.example.com/tools/lock@sha256:<IMAGE_DIGEST>"

upd-organization-update:
  extends: .upd-organization-update

upd-organization-lock-plan:
  extends: .upd-organization-lock-plan

upd-organization-lock:
  extends: .upd-organization-lock
```

In lock mode the organization job only plans. It reads each project's opt-in
through the API, without cloning or writing anything, and writes a child
pipeline plus the upd binary its jobs run, as artifacts. The
`.upd-organization-lock-plan` job keeps just the child pipeline as an artifact
of its own, because GitLab includes a pipeline only from an artifact archive of
at most 5 MiB by default and the binary alone is larger. The
`.upd-organization-lock` job starts the child pipeline from that archive. A
group whose child pipeline would not fit is refused at planning time; split it
across schedules with `UPD_SHARD`. The child pipeline has:

- `organization-run`, which holds the token and updates every project not
  handed to lock jobs, exactly as `upd gitlab org run` does without lock mode.
- For each project that consents to lockfile regeneration (and again for its
  major lane, when both sides enable [major upgrades](#major-upgrades)):
  - `prepare-<id>`, which holds the token. It applies the update to manifests
    only and hands the lock job the starting commit as a Git bundle, with the
    planned edits sealed so no later job can alter them. When nothing needs
    relocking it finishes the project itself.
  - `lock-<id>`, which holds no token and refuses to run if it finds one. It
    regenerates the lockfiles, which may run repository code, and writes its
    change as a patch.
  - `publish-<id>`, which holds the token. It checks the seal, admits from the
    lock job's patch only the planned manifest edits and in-place lockfile
    edits that fetch from no place the original lockfile does not, gates on
    the lock job's reports as a run gates on its own, and pushes with the
    same lease protection as any run.

Repository code in a lock job can upload any archive as that job's artifacts,
whatever its `paths`, including a dotenv report. GitLab would unpack such an
archive into every job that takes the lock job's artifacts, and load its dotenv
variables into that job's environment. So `publish` waits for the lock job but
takes none of its artifacts. It finds the one job of that name in its pipeline
with the token, and only once that job has succeeded downloads the archive
itself with its own job token. It reads just the result and the patch from it
in memory, each at most 64 MiB. Nothing the lock job uploaded is unpacked into
a job that holds the token, or becomes one of its variables. Every such job
also checks the upd binary against the digest the plan recorded, and refuses to
run any other.

A regenerated lockfile may name no registry, download host, repository, archive
or local path that the original does not. A registry is compared by its full
URL, so another project's package registry on the same GitLab is a new place.
An npm `resolved` URL that does not follow a registry's tarball layout is
compared in full, so a regenerated lockfile that changes it is refused rather
than trusted for its host. An npm package spec in the lockfile, a package's
`version` or an entry of its dependency lists, counts as a place when it names a
repository, archive or local path, GitHub `user/repo` shorthand included; a
spec with an unrecognised scheme is refused. An npm package installed without a
`resolved` URL comes from whatever registry npm is configured with, so a
regenerated lockfile that leaves one out is refused unless the original already
did.

A malicious lock job can therefore fail its own project's update, or propose
lockfile contents that the project's merge request shows for review: other
versions, another package from a registry the project already uses, or another
file from a host it already downloads Python distributions from. It cannot
obtain the group token or publish anything else.

Since GitLab 19.0 a project can also accept Git pushes from the job tokens of
projects on its job token allowlist. Do not give the central project that
access to any other project: every lock job holds its job token.

#### Diagnosing a failed lane

A `prepare` or lock job whose updater fails prints every error the updater
reported to its job log, one `upd error:` line each: the file, the kind of
error and the message for an update, and the packages a failed security fix
covers. The job's final error names the first of them.

The lock job also keeps the updater's JSON reports, whether it passes or fails,
in its artifact archive: `reports/prepare/` holds the reports of the `prepare`
job and `reports/lock/` its own. The `prepare` reports reach the archive through
the lock job, which runs repository code, so read them as that project's
account of its run. When a `prepare` job fails, its log is the record: the lane's
other two jobs do not start, or, with `max_failed_projects` above 0, start and
fail for lack of its work.

When `publish` refuses a manifest because it differs from the planned edit, the
error quotes the differing lines, the planned ones marked `-` and the lock
job's marked `+`.

In lock mode the `prepare` job and the lock job each run the update. When a
registry rate limits a lookup in only one of them, the two manifests differ and
`publish` refuses the lane this way; the dependency in the quoted lines is the
one left unchecked. Set `GITHUB_TOKEN` for both jobs, or rerun the pipeline once
the limit has reset.

A lock job that cannot lock a release published only as a source distribution
says so and names the setting: `lock_build = true` in the project's
`[automation]` table lets uv build it, which runs that package's build code in
the lock job.

#### Requirements

- **An upd release with lock mode**, chosen by `upd_version` and
  `upd_sha256`. The organization job asks the binary for
  `upd gitlab org plan` first and stops with exit status 4 when the release
  has no such command.
- **GitLab 18.2 or later**, for `trigger:strategy: mirror`: the trigger job
  holds the organization's resource group until the child pipeline finishes,
  so runs never overlap, and the central pipeline reports the child's result.
- **A token scoped to the environment.** Give the `UPD_GITLAB_TOKEN` variable
  the environment scope named by the `environment` input (`upd-organization`
  by default). Only the organization job and the child's `organization-run`,
  `prepare-*`, `publish-*` and `organization-summary` jobs declare that
  environment, so the lock jobs never receive the token. A token left unscoped reaches the lock jobs, which
  then refuse to run: the misconfiguration fails every lock job instead of
  exposing the token.
- **A central project that refuses job token pushes, and a token with the
  Maintainer role there.** Every lock job holds the central project's
  `CI_JOB_TOKEN`. With **Settings > CI/CD > Job token permissions > Allow Git
  push requests to the repository** turned on, repository code in a lock job
  could push a change to the pipeline that holds the group token, so
  `gitlab org plan` refuses to hand any project off while it is on. GitLab
  shows that setting only to a Maintainer, and a plan that cannot read it
  refuses too. The same role lets `publish-*` list the child pipeline's jobs
  to find the lock job, which GitLab's job token permissions do not allow.
- **Runners reserved for lock jobs**, named by `lock_runner_tags`. A lock job
  runs repository code, so its runner must not also run jobs that hold the
  token, and should use an executor that starts every job from a fresh
  container or machine. `runner_tags` places the token-holding jobs; leave it
  empty to use any runner.
- **One architecture.** Every child job runs the upd binary the organization
  job downloaded, so the runners for `lock_runner_tags` and `runner_tags` must
  match the organization job's architecture and C library. The token-holding
  jobs run in `image`, which already provides `sha256sum` for the
  organization job.
- **A lock image with the tools.** `lock_image` must provide uv, npm, cargo or
  go for the lockfiles the group uses, plus Git (or `apt-get`/`apk` to install
  it). A lock job whose image lacks the tool for one of its project's
  lockfiles leaves that ecosystem out, as for an unsupported lockfile, and the
  merge request names the missing tool; one that lacks the tools for every
  lockfile fails. The child jobs use the `empty` Git strategy, so the runner must support
  it; they never clone the central project.

#### Confidentiality

Lock mode protects the token and what gets published. It does not keep one
project's code from another project's lock job. Every child job runs in the
central project, and GitLab lets a job's token download the other jobs'
artifacts through the runner API whatever their `artifacts:access` setting, so
a malicious lock job can read the Git bundles that `prepare` hands to the other
lock jobs. upd keeps these artifacts for one day. It hides the `prepare`
archive, which carries the repository, from the UI and API (`access: none`).
The lock job's archive holds no source beyond the manifest and lockfile changes
in its patch, and members of the central project with the Developer role or
higher can download it (see [Diagnosing a failed lane](#diagnosing-a-failed-lane)).
Where the group's projects must stay confidential from
one another, do not enable lock mode for projects whose authors you do not
trust with the rest of the group's code, and set the central project's CI/CD
visibility to **Only project members**, which keeps jobs in other projects out.

#### Large groups

GitLab refuses a pipeline with more jobs than the instance's limit, and a lock
pipeline has three jobs per consenting project lane plus `organization-run`,
and two more with `max_failed_projects` above 0.
The plan report (`.upd-ci/upd-org-plan.json`) counts them. To split a group,
schedule the central pipeline several times with the `UPD_SHARD` variable set
to `1/3`, `2/3` and `3/3`: each run plans and updates only the projects whose
ID falls in its part, so the schedules together cover the group once.

A dry run in lock mode starts a child pipeline with a single
`organization-run` job that runs with `--dry-run`: it previews every project,
lock-consenting ones included, without regenerating lockfiles.

### Results

Every listed project gets one line in the job log: skipped (archived, empty,
excluded, pending deletion, repository disabled, the central project, or
handed to lock jobs), not opted in, invalid configuration, deferred, processed
with the same outcome `upd gitlab run` reports, or failed. In lock mode, a
project that consented to lockfile regeneration after the run was planned is
deferred rather than updated with stale lockfiles; the next run hands it to
lock jobs. A failing project does not stop the others. The job
fails when any project failed or had an invalid opt-in, so a scheduled run
surfaces problems without hiding the projects that succeeded.

With `major_mr` enabled, a project that also set `major_mr = true` gets a second
line for its major lane. That lane runs even when the project's ordinary lane
failed, and a failed major lane fails the job too; the report counts those
projects separately as `major_failed`.

#### Letting some projects fail

By default one failed project fails the pipeline. In a large group that makes
every scheduled run red, and a run that is itself broken looks the same. Set
`max_failed_projects` (or the `UPD_MAX_FAILED_PROJECTS` variable) to the number
of projects that may fail before the pipeline does. A project with several
failed jobs or lanes counts once. An error that stops the whole run, such as an
invalid token or a failed group listing, fails the pipeline whatever the limit.

Without lock mode, the organization job passes while no more projects than that
fail, and says in its log how many did.

In lock mode, the child pipeline's project jobs and `organization-run` are then
allowed to fail, so GitLab shows a run with failures as passed with warnings,
and two more jobs run at the end:

- `projects-finished` waits for every other job. It holds no token.
- `organization-summary`, which holds the token, lists each failed project with
  the first job that failed and a link to it, and fails the pipeline when there
  are more of them than `max_failed_projects`. It also fails, whatever the
  limit, when `organization-run` did not finish or left no readable report.
  The same list is kept for one week as the `.upd-ci/upd-org-summary.json`
  artifact (`gitlab org summary` in `upd schema`).

After retrying a project's job, retry `organization-summary` too: it reports the
pipeline as it was when it ran.

The full JSON report, including each project's merge request URL or error, is
kept for one week as the `.upd-ci/upd-org-report.json` artifact. Its shape is
described by `upd schema` under `gitlab org run`. In lock mode that report
belongs to the child pipeline's `organization-run` job, and the organization
job keeps the plan as `.upd-ci/upd-org-plan.json` (`gitlab org plan` in
`upd schema`); each `prepare`, `lock` and `publish` job prints its project's
outcome in its own log.

## Scope

This integration intentionally produces one policy-constrained rolling merge
request, plus the optional major-upgrade merge request. It does not provide Renovate-style per-package branches, dependency
dashboards, reviewer assignment, conflict resolution, or automatic rebasing.

## Migrating and onboarding

Start with a local migration:

```sh
upd migrate renovate /path/to/project --dry-run --output text
upd migrate renovate /path/to/project
```

Migration prints proposed TOML followed by comment lines classifying each setting
as `translated`, `dropped` or `blocking`. JSON output has `config` and
`diagnostics`; each diagnostic contains `path`, `classification` and
`explanation`. A successful migration writes `.updrc.toml` beside
`renovate.json` (at the repository root for an explicit
`.github/renovate.json` or `.gitlab/renovate.json` path), refuses existing upd
configs, and leaves Renovate's file in place. Blocking settings exit 2 without writing a config, including during
`--dry-run`. Migration alone does not opt a repository in.

Unconditional `packageRules` with `enabled: false` and exact
`matchPackageNames` become `ignore`. Legacy `matchPackagePatterns` containing
only plain names (`A-Z`, `a-z`, digits, `.`, `_`, `-`, starting and ending
with a letter or digit) also become named ignores, with a **dropped**
diagnostic: regex substring and wildcard semantics are lost. For example, `numpy` no longer ignores `numpy-financial`, and a `.`
becomes a literal name character instead of a regex wildcard. upd normalizes
case and runs of `.`, `_` and `-` in ignore comparisons. Other regexes remain
blocking, and additional selectors or unsupported actions block the entire
rule without adding any of its ignores.

Top-level boolean `automerge` becomes `[automation] auto_merge`,
`gitLabIgnoreApprovals` becomes `[automation] ignore_approvals`, and boolean
`lockFileMaintenance.enabled: true` becomes `[automation] lock = true`.
`enabled: false` is dropped with a note: it disables Renovate's standalone
maintenance, not lock updates alongside dependency changes, so it does not
become `lock = false`. Organization settings must also permit these actions. Lock regeneration requires project
CI or isolated organization lock jobs; Renovate's maintenance schedule is not
preserved. Nested lock-maintenance `automerge` is dropped only when it agrees
with the global value (false when absent); conflicting merge permissions and
other nested keys remain blocking.

The standard `config:base`, `config:recommended` and `config:best-practices`
presets are dropped with explicit policy-loss notes, rather than expanded or
claimed to be equivalent to upd defaults. Custom presets remain blocking.
Schema metadata, `automergeType: "pr"`, boolean `platformAutomerge` and
`separateMinorPatch`, and recognized `rebaseWhen` values are dropped with an
explanation of upd's behaviour. Other automerge modes remain blocking. Rules
containing only `matchUpdateTypes` / `matchCurrentVersion` selectors and
`rebaseWhen` or redundant `automerge` actions can also be dropped; conflicting
automerge remains blocking. Schedules, grouping, registry overrides, version
constraints, JSON5 and unknown settings still require manual translation.

The exact default `pep621.fileMatch` pattern `(^|/)pyproject\.toml$` is
dropped with a note because upd already discovers `pyproject.toml`. Language
filters, ignores and exclusions still apply. Custom patterns remain blocking;
upd does not infer regex equivalence or silently broaden file discovery.

Use `--allow-dropped=false` on either migration or onboarding to require every
setting to translate. Strict mode also refuses metadata and redundant settings
classified as dropped, including the loss of standalone scheduled lock
maintenance when `lockFileMaintenance.enabled` is true. It exits 2 and does
not write policy or open invitations for refused projects:

```sh
upd migrate renovate /path/to/project --allow-dropped=false --dry-run
upd gitlab org onboard --project my-org/example --allow-dropped=false --dry-run
```

Before merging the first invitation, plan how Renovate stops processing the
migrated projects. Otherwise, removing `renovate.json` can cause Renovate to
open a new "Configure Renovate" MR. On a shared instance, adjust the explicit
repository list or scoped autodiscovery filters for the projects being
migrated. Keep projects that decline the invitation under Renovate if desired.
For an instance dedicated to this migration, setting `onboarding: false` and
`requireConfig: "required"` skips repositories without Renovate config;
**these settings affect the entire instance**. Alternatively, stop a dedicated
instance once its projects have migrated. See
[Renovate's requireConfig/onboarding combinations](https://docs.renovatebot.com/self-hosted-configuration/#requireconfig).
Review and close obsolete Renovate MRs, branches and Dependency Dashboard issues
as projects switch, so both tools do not keep proposing updates.

With the organization environment configured, preview onboarding first:

```sh
upd gitlab org onboard --project my-org/example --dry-run --output text
upd gitlab org onboard --project my-org/example
```

Omit `--project` to consider the whole group. Onboarding opens
`automation/upd-onboarding` with an opt-in config, removing `renovate.json`
only when the migration has no blocking settings (and no dropped settings in
strict mode). The same migration report appears in the dry-run preview and MR
description so reviewers can assess every reported policy loss. Existing upd
configs are left for manual review. Alternative Renovate config files and
embedded `package.json` Renovate settings require manual migration. Empty or
whitespace-only `package.json` files are allowed with a warning (including an
otherwise empty file with a UTF-8 BOM); malformed non-empty files still refuse
onboarding. Any blocking Renovate rule prevents that project's invitation and
appears in its report. Merge the invitation to opt in, or close it to decline: closed and merged invitations are never reopened. The
check includes all MR states and pages. Project code never runs during
onboarding.

When a supported lockfile has a corresponding manifest beside it in the
default-branch tree, onboarding proposes `automation.lock = true` if migration
has not supplied that key. This includes nested projects and workspace roots;
symlinks and unsupported or orphan lockfiles do not grant consent. An `added`
diagnostic names the lockfiles. The proposal is independent of central lock
mode, because a project can use `ci/gitlab-project-lock.yml` instead. Reviewers
can remove or set `lock = false` in the proposed upd config before merging.
Merging `lock = true` consents to running project code during lock regeneration;
configure either the project lock job or isolated organization lock jobs before
relying on it. Onboarding itself only inspects repository metadata and files.

Refusal outcome lines name blocking setting paths; strict mode also names
dropped settings. The job log lists full diagnostics with blockers first;
text previews and their proposed TOML remain in the job log (stderr), while
the closing stdout summary contains one outcome line per project. JSON retains
the full preview in `reason`, full `error.diagnostics`, and a list of setting
paths in `error.blocking`.

Onboarding reads one default-branch commit and creates a new branch from that
exact commit. Lock inference lists that commit's repository tree, following up
to 1,000 pages of 100 entries. An inspection error or page-limit refusal stops
the invitation rather than silently omitting a lock proposal. It refuses an existing onboarding branch. If an API failure
interrupts the operation after branch creation but before MR creation, inspect
that branch and open its MR manually; upd does not overwrite it on retry.

## Preview before opting in

```sh
upd gitlab org run --project my-org/application --project my-org/common \
  --assume-opted-in --dry-run --config ./preview.toml --output text
```

`--project` is repeatable and matches full paths exactly. An unknown project
fails the run instead of silently widening its scope. `--assume-opted-in`
requires both `--dry-run` and at least one project. It previews projects whose
root config is absent or has not opted in. A malformed config still fails.
`--config` supplies the preview policy for those projects; existing opt-ins
retain their own policy. No opt-in file is committed, branch pushed, or MR
written during the preview.

## Project-owned lockfile job

Groups without reserved lock runners can keep the central job in manifest-only
mode (`lock: false`) and include `ci/gitlab-project-lock.yml` in each project.
The lock job runs under that project's CI configuration, with its toolchain
and a project access token. It never receives the central group token.

```yaml
include:
  - project: infrastructure/upd-mirror
    ref: '<reviewed-upd-commit>'
    file: /ci/gitlab-project-lock.yml
    inputs:
      command: uv lock

upd-project-lock:
  extends: .upd-project-lock
  image: '<your-project-toolchain-image>@sha256:<digest>'
```

The image needs Bash, Git and the project's lock tools. Set masked
`UPD_PROJECT_TOKEN` to a **project** access token with `write_repository` scope
and permission to push the automation branch. Scope the central
`UPD_GITLAB_TOKEN` variable to its central environment, not to every project:
the lock job refuses it. See GitLab's
[project access token documentation](https://docs.gitlab.com/user/project/settings/project_access_tokens/).

The template runs on push pipelines for `automation/upd-dependencies` and
serializes lock jobs. Ensure the project's `workflow: rules` permits these
branch pipelines. Configure required tests to run again on the lock commit,
and require a successful pipeline before merging. Do not skip CI on the lock
push. A project token push starts that new pipeline; unlike
[job-token pushes](https://docs.gitlab.com/ci/jobs/ci_job_token/), it does not
suppress pipeline creation. The lock job itself skips its own follow-up commit
to avoid a loop. The push uses the original commit as a lease, so a concurrent
central update cannot be overwritten.

Only modifications to existing regular lockfiles can be committed. Unexpected
manifest edits, file additions, deletions and mode changes fail the job.
upd recognizes exactly one `chore(deps): refresh lockfiles for upd` commit on
its generated manifest commit as project CI work. Other commits still pause
the rolling branch. For a major lane, add a second job extending `.upd-project-lock` and override
its `UPD_LOCK_BRANCH` variable with the major branch (or keep majors manual). This alternative does not require Maintainer
access to the central project or dedicated runners.

## Private indexes and registry credentials

Organization updates use each checked-out project's `pyproject.toml`, including
`[[tool.uv.index]]`, explicit/default indexes and `[tool.uv.sources]` index
pins. They do not inherit a developer workstation's pip configuration. Supply
credentials in the **central job's** CI environment, for example:

```toml
[[tool.uv.index]]
name = "internal-proxy"
url = "https://packages.example.test/simple"
explicit = true

[tool.uv.sources]
internal-library = { index = "internal-proxy" }
```

Set masked `UV_INDEX_INTERNAL_PROXY_USERNAME` and
`UV_INDEX_INTERNAL_PROXY_PASSWORD`. The index name is uppercased and its
non-alphanumeric characters become underscores, following
[uv's credential variable convention](https://docs.astral.sh/uv/concepts/indexes/).
These named credentials apply only to that index. Existing URL, netrc and
global index credential configuration remains supported. For isolated lock
mode, provide the index credentials separately to its lock jobs as well;
project-owned lock jobs use their own project's variables.

A failed or unauthorized package lookup is an error, not evidence that a
package is current. The org report retains the updater's package diagnostics
and counts under `projects[].update_report`, even when the updater exits with
an error. The final job summary includes those failures next to the project.
The project fails and upd does not publish a partial update.

Docker credentials normally come from `DOCKER_CONFIG/config.json` or
`~/.docker/config.json`, including configured credential helpers. When that
file is absent, upd uses `CI_REGISTRY_USER` / `CI_REGISTRY_PASSWORD` only for
the exact `CI_REGISTRY` authority, including its port. It never sends those
credentials to other registries or assumes the group API token grants
registry access. GitLab's built-in registry credentials may only have access
to the running project's registry; for other private projects, supply a Docker
config with the needed registry scope. Registry lookup failures likewise
appear as unchecked errors, not an up-to-date result.

## Shared organization policy and temporary skips

Keep common settings in the central checkout. The organization template's
`shared_config` input takes a relative path, for example:

```yaml
inputs:
  group: my-org
  shared_config: policy/upd.toml
```

The template reads the file into `UPD_SHARED_CONFIG` before either an ordinary
run or lock planning. Missing, unreadable and non-file paths fail the job;
absolute paths and symlinks escaping the central checkout are refused. Do not
combine this input with non-empty `UPD_SHARED_CONFIG`; that is an error.
Direct CLI callers can still pass TOML content as `UPD_SHARED_CONFIG`:

```sh
export UPD_SHARED_CONFIG="$(cat policy/upd.toml)"
upd gitlab org run --output json > .upd-ci/upd-org-report.json
```

This deliberately uses a trusted central file rather than following arbitrary
URLs supplied by projects. Project scalar and table values override the base;
arrays such as `ignore` are combined without duplicates. Common ignores thus
remain in force while projects can add their own, and project cooldowns can
override the shared value (subject to `UPD_MIN_AGE`). Only each project's own
root file can grant automation consent. A shared `[automation]` table cannot
opt projects in or enable auto-merge, major MRs or lock execution for them.
Lock mode forwards the shared settings to preparation and seals the effective
policy into the work sent to the token-free worker.

To temporarily omit a package, add `upd:skip:<package>` to an open rolling MR,
for example `upd:skip:numpy`. The next run adds that exact package to its
effective ignores, including security remediation, and rebuilds from the
default branch. Labels on the ordinary and major MRs apply to both lanes.
Remove the label to consider the package again. No default-branch config
commit is needed. If the MR becomes empty it can be closed as obsolete;
upd also reads labels on closed MRs for those branches, so the package stays
skipped until the label is removed from that MR. Use `ignore` for durable
exclusions.

## CI images and readable reports

The release workflow builds Linux amd64 and arm64 job images containing upd,
Git, curl, CA certificates, Bash, coreutils and tar. It publishes the
multi-platform `ghcr.io/rvben/upd:<release-tag>` image and attaches
`upd-<release-tag>-image.json` with the exact digest to the release. The release
pin synchronizer records that digest in `release-pins.json` and switches both
CI templates to it. Templates use the matching embedded upd binary without a
runtime download. Custom images without that version retain checksum-verified
archive installation.

The current defaults remain on the existing base image until the first image
has actually been published and its digest verified; no digest is invented
for an unpublished image. Mirror a published image with
`docker pull <release-image>@sha256:<digest>`, tag it for your internal
registry, then `docker push <mirror-tag>`. For both architectures, use a
registry tool that copies the complete manifest list. Pin the mirror's digest
in the template's `image` input.

The final job log now repeats a per-project summary even with JSON output:
outcome, MR URL when present, update/held-back/ignored counts, warnings and
errors. The JSON artifact remains the complete machine-readable record. A
central dashboard issue is optional future work; this implementation writes
no issue.
