# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.19.2](https://github.com/rvben/upd/compare/v0.19.1...v0.19.2) - 2026-12-30

### Added

- **actions**: refresh existing actions.lock files with --lock ([5509065](https://github.com/rvben/upd/commit/5509065fa1ffb42d00e61490b40e46be11aaf75c))

### Fixed

- **cargo**: sync a nested workspace's lockfile within the cooldown ([068e610](https://github.com/rvben/upd/commit/068e61061d6ba872047f93bc64aef76675fc5df0))
- **cargo**: keep unrelated crates at their release in a targeted refresh ([b81dac7](https://github.com/rvben/upd/commit/b81dac76c2274ee6bd5c29fd025a997dcada3dd2))

### Performance

- **update**: initialize only the required updaters and skip unused tool probes ([b09b1e6](https://github.com/rvben/upd/commit/b09b1e6aa1fee96ba54096affa41b80cf75a0d8e))

## [0.19.1](https://github.com/rvben/upd/compare/v0.19.0...v0.19.1) - 2026-12-30

### Added

- **blood**: `package.blood` is a dependency ecosystem: `.Git` tag pins in `deps`/`test_deps` resolve through the GitHub releases registry under the repo each dep URL names, commit/branch pins and non-GitHub sources are reported as not examined, and `--lock` refreshes `package.lock` with `blood pkg lock`. `audit` reports tag-pinned deps as not audited

### Fixed

- **cache**: isolate GitHub release lookups by API endpoint ([89837b3](https://github.com/rvben/upd/commit/89837b3ca6164bbb1e5d490e6619540c911d201b))
- **blood**: ignore comments when selecting workspace lockfiles ([faadc35](https://github.com/rvben/upd/commit/faadc35f2ef7630b840d8bb0ab8908950394df79))
- **align**: group Blood dependencies by GitHub repository and name ([ec10051](https://github.com/rvben/upd/commit/ec100514cc76183d95a73871ff8a3203fdb66389))
- **blood**: write the exact Git tag selected for each dependency ([f5a14d6](https://github.com/rvben/upd/commit/f5a14d6b42d17d13e3c06da93678589fd29ab2eb))

## [0.19.0](https://github.com/rvben/upd/compare/v0.18.14...v0.19.0) - 2026-12-18

### Added

- **npm**: follow a configured dist-tag per package ([d1c0c5b](https://github.com/rvben/upd/commit/d1c0c5b7867f70e6cd5cf3ca58321a597e94538b))
- **gitlab**: regenerate go.sum in organization lock mode ([f0633d8](https://github.com/rvben/upd/commit/f0633d86775297be777359dcf0e7030b6e0337ea))

### Fixed

- **pypi**: read a named UV_DEFAULT_INDEX entry as uv does ([b8e0820](https://github.com/rvben/upd/commit/b8e0820f7ab5da66999cfccd641852a21a7b0fc4))
- **align**: stop counting an entry align cannot rewrite as misaligned ([30ebcc3](https://github.com/rvben/upd/commit/30ebcc35abe99482a16dd62911ee7aacb77f7fb9))
- **audit**: check an npm range written without a complete version ([c230710](https://github.com/rvben/upd/commit/c230710b78a2e1330b52a452c036b22e4bb671dc))
- **audit**: treat a uv constraint written with extras as the package's ([b1f50e1](https://github.com/rvben/upd/commit/b1f50e115b3d05392db6c4bb809bfcca81ca73ab))
- **audit**: indent an inserted npm override with the file's own unit ([dc5cfce](https://github.com/rvben/upd/commit/dc5cfcec1332912af28bea6d757239051ce4e903))
- **pypi**: read uv's UV_DEFAULT_INDEX and UV_INDEX variables ([bd05a8f](https://github.com/rvben/upd/commit/bd05a8ff0bb5e760c9e4ebdf3b73eba14ea3aa07))
- **cargo**: report a wildcard requirement instead of rewriting it ([cee0e60](https://github.com/rvben/upd/commit/cee0e6004460381f96f2ef6cf4f8f5c124cfbdbd))
- **update**: report a floor and an update in one manifest as one file ([862bc98](https://github.com/rvben/upd/commit/862bc983a66c5cfb6f86cf847446b9b471e0b4e1))
- **audit**: warn that a pnpm, Yarn or Bun lockfile is not scanned ([15bbf0f](https://github.com/rvben/upd/commit/15bbf0f0d36ded38e1d50d644176d6513af98442))
- **mise**: keep a declaration's v prefix when updating and aligning ([bfddf89](https://github.com/rvben/upd/commit/bfddf89fd5a9980eb47204f7060c78819473bf09))
- **github**: follow the lock input in security fixes and count resolved advisories ([f0a89f0](https://github.com/rvben/upd/commit/f0a89f0207c3022536226423002a10221ec19906))
- **update**: write a pre-release version with all its identifiers ([c1ae812](https://github.com/rvben/upd/commit/c1ae8124823f47e7d9d8bc763c6bc455aad76391))
- **audit**: report an advisory whose details cannot be read ([8ba163e](https://github.com/rvben/upd/commit/8ba163ef837d132416ddc82d00b22f7d5e3984e7))
- **audit**: fail a batch whose OSV answer does not match its queries ([581538d](https://github.com/rvben/upd/commit/581538d3a3b9cd0d9f414c257cbf5a562a662b39))
- **lock**: refresh a Cargo workspace member's root lockfile ([efb06ab](https://github.com/rvben/upd/commit/efb06abffd366dfbf4806278f26941b3e8683181))

## [0.18.14](https://github.com/rvben/upd/compare/v0.18.13...v0.18.14) - 2026-12-16

### Added

- **gitlab**: let a set number of projects fail an organization run ([5a0b129](https://github.com/rvben/upd/commit/5a0b129b0c95e82bd03a8e2a821c02cad0b359a4))

### Fixed

- **gitlab**: hold back only the ecosystem whose lockfile lock mode cannot check ([9ae08a4](https://github.com/rvben/upd/commit/9ae08a4774cf374792aca8f673b4e2115718a34c))
- **cooldown**: read Simple API upload times and name an index without any ([e5eca07](https://github.com/rvben/upd/commit/e5eca07f05d8b6fe4f4efff0e02c377cf648ba15))
- **audit**: retry OSV queries through a short outage ([12af366](https://github.com/rvben/upd/commit/12af366d0b418d25adc8d5c6f4ad47cf5c0fb405))

## [0.18.13](https://github.com/rvben/upd/compare/v0.18.12...v0.18.13) - 2026-12-16

### Added

- **ci**: let callers choose the dependency review runner ([c22235e](https://github.com/rvben/upd/commit/c22235e553f79f6ce1fa919f30422069793f0b77))

### Fixed

- **ci**: keep dependency runs without a proposal green and cheap ([e4ba064](https://github.com/rvben/upd/commit/e4ba064eefdd67b37f80ffda1070b93f143aa0f0))

## [0.18.12](https://github.com/rvben/upd/compare/v0.18.11...v0.18.12) - 2026-12-15

### Added

- **gitlab**: keep the rest of an update when a lookup is rate limited ([0ebf560](https://github.com/rvben/upd/commit/0ebf56065fcf1f3ceec25829006bc62fc611edef))

### Fixed

- **github**: report a spent rate limit as a rate limit ([9eac146](https://github.com/rvben/upd/commit/9eac14643033e4182f90c84d161974e050ca42d9))
- **gitlab**: explain a failed updater in organization lock jobs ([1a71b5a](https://github.com/rvben/upd/commit/1a71b5a3ebd49bcf1f89212670d3c9d4f2283ac6))
- **gitlab**: quote the lines that differ from the planned edit ([7100108](https://github.com/rvben/upd/commit/710010854f82db65ea57ce213997de2c579c2e56))
- **audit**: report a relock failure once in the exit error ([3f42e54](https://github.com/rvben/upd/commit/3f42e540b88ef3fa446fabfba374a446f262d1e9))
- **audit**: write security fix floors in a stable order ([1230a15](https://github.com/rvben/upd/commit/1230a15ebe95ff2d9463e771dd5519ef8a353dcf))

## [0.18.11](https://github.com/rvben/upd/compare/v0.18.10...v0.18.11) - 2026-12-14

### Added

- **docker**: read Dockerfiles named by their extension ([9029fae](https://github.com/rvben/upd/commit/9029faec782d6d243913f8ac18a99a3f34f11fd9))
- **docker**: update digest-pinned images, Jinja templates and annotated pins ([d269a8f](https://github.com/rvben/upd/commit/d269a8f5180d8878e6f121ae641c5d7bde61fc4a))
- **json**: report how many dependencies are up to date ([0916cf0](https://github.com/rvben/upd/commit/0916cf0bc9e01d71cfd7b3d010e6e4f10cd0024f))

### Fixed

- **align**: raise an image tag only within its own variant ([a98144f](https://github.com/rvben/upd/commit/a98144ff4b7b2ccb4747f0adc561d7eb9474af70))
- **docker**: let a cooldown consider every newer tag in the channel ([95d47e7](https://github.com/rvben/upd/commit/95d47e75c9734dbdee82ad833ad03e634fab6180))
- **docker**: read only a service's own image key in Compose files ([408a443](https://github.com/rvben/upd/commit/408a4430720a365bddf2097335f29770980d071a))
- **docker**: edit the right line in files with mixed line endings ([5f590f2](https://github.com/rvben/upd/commit/5f590f25c99933629313e1ebc230e3cea153f30c))

## [0.18.10](https://github.com/rvben/upd/compare/v0.18.9...v0.18.10) - 2026-12-06

### Fixed

- update Python build requirements and handle npm deprecation flags ([0afd25e](https://github.com/rvben/upd/commit/0afd25e3ac06cab9d23cf83d5327517c74252d88))
- **release**: propose verified integration pins through a pull request ([10b9a7c](https://github.com/rvben/upd/commit/10b9a7cc490ee7d68f54f2a042491fbeaeeefcb0))

## [0.18.9](https://github.com/rvben/upd/compare/v0.18.8...v0.18.9) - 2026-12-05

### Fixed

- relock Cargo workspace members and report accepted advisories ([98be6bd](https://github.com/rvben/upd/commit/98be6bd276e7adb8eecca18c3ab2637ad9120c7f))

## [0.18.8](https://github.com/rvben/upd/compare/v0.18.7...v0.18.8) - 2026-11-26

### Added

- **audit**: accept advisories with a reason and optional expiry ([9df6534](https://github.com/rvben/upd/commit/9df653433e4c75830f91c49e12bc0af121b08dd9))
- **actions**: support dependency validation without publication ([8aebdc5](https://github.com/rvben/upd/commit/8aebdc5ab6560caca0f68f95488ddaae432c3d60))

### Fixed

- **actions**: keep a non-root lockfile record's dependency ranges identical ([a6e7fb5](https://github.com/rvben/upd/commit/a6e7fb5248ef80ef39d2688d279f5e9ba1404560))
- **actions**: accept go.sum bumps only as canonical rows with their markers intact ([46e9a11](https://github.com/rvben/upd/commit/46e9a118179f7c28af05778d4570d7a2a48f8d60))
- **actions**: decline files whose shape the classifier does not expect ([e20040d](https://github.com/rvben/upd/commit/e20040d519e102f262f4c044f3f200658975b63f))
- **actions**: keep lockfile integrity present, well formed and of the same algorithm on a bump ([815fba2](https://github.com/rvben/upd/commit/815fba2ae8221a12e7a85d6c4909416fc8a60118))
- **actions**: require a strictly newer ASCII version for every pin change ([f9d4d7e](https://github.com/rvben/upd/commit/f9d4d7e14f83ea0e35a8ae2a715fde3497a5a355))
- **actions**: accept go.mod bumps with +incompatible and trailing comments ([32621c9](https://github.com/rvben/upd/commit/32621c97568de1379e459fb1d37b5e4c93086905))
- **actions**: apply lockfile bump rules to the npm v2 dependency tree ([a5ee178](https://github.com/rvben/upd/commit/a5ee1782dbd3abad55866bed006a834ca748e22e))
- **actions**: compare go.sum versions by semantic order ([bf58cb8](https://github.com/rvben/upd/commit/bf58cb855a96f4edaebc2f54c8221b89018ec8eb))
- **actions**: treat only go.mod require lines as dependency bumps ([04d138a](https://github.com/rvben/upd/commit/04d138af5f8860a28e7b616d26df601c86690a84))
- **actions**: compare lockfile tarball URLs by scheme, host and path ([5d6a048](https://github.com/rvben/upd/commit/5d6a048997b963250d675541e5cb30ae556889f7))
- **actions**: ignore uses text inside block scalars when classifying workflow edits ([39d289b](https://github.com/rvben/upd/commit/39d289b1f28940ef54b1bca055b98eb075b5f9d5))
- **actions**: parse every changed file strictly and compare dependency edits by type ([81bd44c](https://github.com/rvben/upd/commit/81bd44c24abbf82ce2650d821fc545c096af3b53))
- **actions**: exit cleanly when a proposal needs manual review ([514a3c1](https://github.com/rvben/upd/commit/514a3c16a6c839ed92e8ba39a6f35f1acd6fa341))

## [0.18.7](https://github.com/rvben/upd/compare/v0.18.6...v0.18.7) - 2026-11-16

### Fixed

- Resolve renamed Cargo dependencies by their `package` name for registry
  lookups, update policies and targeted lockfile refreshes. Preserve the local
  dependency key when applying updates, including approved interactive edits.
  Update reports now identify the real package; alias-based selectors, ignores
  and pins remain supported, with local-key pins taking precedence.

## [0.18.6](https://github.com/rvben/upd/compare/v0.18.5...v0.18.6) - 2026-11-13

### Added

- **gitlab**: propose lock regeneration consent for supported lockfiles during
  onboarding, with explicit diagnostics and execution consent in invitations.
- **gitlab**: load shared organization policy from a `shared_config` template
  input relative to the central checkout.

### Fixed

- **gitlab**: allow empty `package.json` files during onboarding with a warning;
  keep malformed non-empty files and embedded Renovate policy blocking.
- **gitlab**: summarize refusal reasons on one line, retain full structured
  migration diagnostics, and name both organization and project lock workflows.
- **migrate**: avoid translating disabled standalone Renovate maintenance into
  disabled dependency lock updates; strict mode now refuses this dropped setting.
  Recognize the exact default Python file pattern.
- **docs**: explain retiring Renovate safely before merging onboarding invitations.

## [0.18.5](https://github.com/rvben/upd/compare/v0.18.4...v0.18.5) - 2026-11-12

### Added

- **migrate**: translate common Renovate configs with explicit translated,
  dropped and blocking diagnostics; include migration reports in GitLab
  onboarding previews and invitations, with `--allow-dropped=false` strict mode.

### Changed

- Migration JSON now exposes structured `diagnostics` instead of `warnings`.

### Fixed

- **migrate**: refuse unsupported policy with exit code 2 before writing a
  partial config; keep conflicting merge permissions and unsupported nested
  settings blocking.

- **deps**: remediate vulnerable Rust dependencies with upd (#50) ([69ace50](https://github.com/rvben/upd/commit/69ace5038ae87cf135a26a09d6d210cf02842f5b))
- **deps**: update hyper to 1.12.0, dropping unmaintained pin-utils ([e974ecf](https://github.com/rvben/upd/commit/e974ecf384d6daeed69e36f8f4dba7647ba7abd2))

## [0.18.4](https://github.com/rvben/upd/compare/v0.18.3...v0.18.4) - 2026-11-06

### Added

- **deno**: gate deno.lock refreshes on the cooldown with --min-dep-age ([2627aef](https://github.com/rvben/upd/commit/2627aef00a001284e6dbb10a4e595119b0e79617))
- **deno**: add deno.json/deno.jsonc as a dependency ecosystem ([7fb3c6f](https://github.com/rvben/upd/commit/7fb3c6fbdd027623ca340f00a1e359f96b433e35))

## [0.18.3](https://github.com/rvben/upd/compare/v0.18.2...v0.18.3) - 2026-11-03

### Added

- **ci**: review verified compatible dependency proposals ([39cae8c](https://github.com/rvben/upd/commit/39cae8cb0c42f4066a36231b3094ce8d7c6f975b))

## [0.18.2](https://github.com/rvben/upd/compare/v0.18.1...v0.18.2) - 2026-11-02

### Added

- **gitlab**: add opt-in merge request approval overrides ([ff85f96](https://github.com/rvben/upd/commit/ff85f9620807157a10740608a34d34020b7650ee))

### Fixed

- **ci**: require manual review for breaking dependency updates ([153d3cb](https://github.com/rvben/upd/commit/153d3cb5f3911522fab45f7f115e11190df31046))
- **deps**: remediate vulnerable Rust dependencies with upd (#46) ([c5f6c7d](https://github.com/rvben/upd/commit/c5f6c7d44473fb3470347ee79664a66e856fc45d))

## [0.18.1](https://github.com/rvben/upd/compare/v0.18.0...v0.18.1) - 2026-10-28

### Fixed

- **ci**: retry transient broker failures with fresh identity tokens ([192f1b1](https://github.com/rvben/upd/commit/192f1b14b02429530cb668b7e9311ec90d810d61))

## [0.18.0](https://github.com/rvben/upd/compare/v0.17.6...v0.18.0) - 2026-10-24

### Changed

- **Breaking:** dependency-health publication now requires caller-approved
  `allowed-paths` (default: existing workflow YAML files). Cargo, npm and other
  manifest/lockfile callers must explicitly list their intended files.
- Publication uses an independent `publisher-runner` input, with hosted runners
  remaining the default; disposable homelab publishers require admission before
  job initialization.

### Fixed

- Reject build-selected publication bases, staged validation mutations and
  workflow edits beyond action refs matching an upstream release tag.
- Isolate downloaded evidence and revoke broker tokens after publication.

## [0.17.6](https://github.com/rvben/upd/compare/v0.17.5...v0.17.6) - 2026-10-24

### Fixed

- **deps**: resolve Tokio and ctutils security advisories ([41f8b1d](https://github.com/rvben/upd/commit/41f8b1dd168f2a58460f00774ba8058bcb4e0dd8))

## [0.17.5](https://github.com/rvben/upd/compare/v0.17.4...v0.17.5) - 2026-10-24

### Fixed

- **ci**: isolate publication from dependency runners ([e532946](https://github.com/rvben/upd/commit/e5329469026e2265e24880108946b5ea935fa566))

## [0.17.4](https://github.com/rvben/upd/compare/v0.17.3...v0.17.4) - 2026-10-22

### Fixed

- **ci**: reconcile transient GitHub pull request failures ([80813b8](https://github.com/rvben/upd/commit/80813b861ddaab56ec42ecd5a8e4c0a437c11fdd))

## [0.17.3](https://github.com/rvben/upd/compare/v0.17.2...v0.17.3) - 2026-10-17

### Fixed

- **http**: use generic crates.io request identification ([00978a6](https://github.com/rvben/upd/commit/00978a60f6eee3286f30f4c57d94a61c4a09c0cc))
- **deps**: upgrade zip to resolve extraction advisories ([827e03c](https://github.com/rvben/upd/commit/827e03c56686bc0b068f3a53b7be5dbd2105c8df))

## [0.17.2](https://github.com/rvben/upd/compare/v0.17.1...v0.17.2) - 2026-10-17

### Performance

- **audit**: overlap advisory fetches across packages ([8e11576](https://github.com/rvben/upd/commit/8e11576d075c76d7e58029b95c82f46326a06feb))

## [0.17.1](https://github.com/rvben/upd/compare/v0.17.0...v0.17.1) - 2026-10-16

### Added

- **pre-commit / prek**: Maintain existing `# frozen: <tag>` SHA pins in YAML and TOML. Verify the original pin before updating the SHA and tag comment together, preserving formatting and respecting cooldown and update limits. ([e5a6035](https://github.com/rvben/upd/commit/e5a603585b1805842616df70258dbd64bf6e846a))

### Fixed

- **GitHub**: Honor GitHub's prerelease flag when stable-release discovery falls back to tags, while keeping support for repositories that publish tags without releases. Refresh old cached selections and avoid downgrading existing pins. ([39ccc05](https://github.com/rvben/upd/commit/39ccc050a3dd17271a2eade28aca5e17c3dc4fee))

## [0.17.0](https://github.com/rvben/upd/compare/v0.16.0...v0.17.0) - 2026-10-15

### Added

- Conservative Renovate migration and GitLab organization onboarding, with persistent declined invitations and manual review for unsupported settings.
- Targeted organization dry-run previews before project opt-in, central shared policy, temporary package skips through MR labels, and readable per-project diagnostics.
- A project-owned lockfile CI template using a project-scoped token, alongside the existing isolated lock runners.
- Named uv index credentials and GitLab CI registry credential fallback scoped to the instance registry.
- Release automation for multi-platform CI images and verified image digest pins in GitLab templates after publication.
- **cooldown**: enforce stateless strict publication dates ([3ae6291](https://github.com/rvben/upd/commit/3ae629155655a4b242d5fe0b2cd5acf963b620fa))
- **cli**: fail check mode on blocked dependencies ([902f694](https://github.com/rvben/upd/commit/902f694086c5277e5ad9e05b527023d6b4ef4866))

### Fixed

- Stop private Python index authentication and request failures from silently falling through to a public index.
- **schema**: use a runnable annotation validation example ([9583b49](https://github.com/rvben/upd/commit/9583b49a78319e2b50523db78518d83fe7acfc4a))

## [0.16.0](https://github.com/rvben/upd/compare/v0.15.1...v0.16.0) - 2026-10-06

### Added

- Linked GitHub release SHA-256 updates in annotation-capable text files, including Dockerfiles, shell scripts, Makefiles, and GitHub Actions workflows. Resolve all linked assets before updating a version; support published asset digests and explicit checksum manifests, with release provenance in JSON reports.
- Offline `annotations validate` command with file-and-line diagnostics for annotation syntax, ambiguous links, invalid hashes/templates, and Docker stage visibility.
- `annotations init` command to generate linked version/checksum snippets in shell, Docker, TOML, YAML, or JavaScript syntax. Supply a SHA-256 offline or explicitly resolve the exact release asset's published digest/manifest online; override filename inference with an asset template that must match the URL exactly. JSON records the checksum source.

### Changed

- Checksum reports distinguish changed hashes from companions verified unchanged for the new release, while retaining both in atomic update plans.

## [0.15.1](https://github.com/rvben/upd/compare/v0.15.0...v0.15.1) - 2026-10-02

### Added

- **lock-refresh**: refresh uv.lock under a cooldown ([e31aaa4](https://github.com/rvben/upd/commit/e31aaa4db0b2e979025b4abd6e90b8b88e5cdc95))

### Fixed

- **lockfile**: keep a uv index's own exclude-newer under a cooldown ([48676f1](https://github.com/rvben/upd/commit/48676f1c6106283016dd78014b9a9fb6b4774e58))
- **lock-refresh**: refuse a uv.lock outside its workspace root ([9dd4215](https://github.com/rvben/upd/commit/9dd42151beb6b546573c92ca97ad0bc72afaf16e))
- **lockfile**: ignore inherited UV_PROJECT and UV_WORKING_DIR when running uv ([0f704f3](https://github.com/rvben/upd/commit/0f704f302d6bfe7f5b94ff13168af59f2e060139))

## [0.15.0](https://github.com/rvben/upd/compare/v0.14.4...v0.15.0) - 2026-10-01

### Added

- **gitlab**: regenerate organization lockfiles in a child pipeline ([159165c](https://github.com/rvben/upd/commit/159165c5c1741b162ab61790e9a8189ed61bed98))
- **gitlab**: leave lock projects to lock jobs and explain stale lockfiles ([4492c5c](https://github.com/rvben/upd/commit/4492c5c8f6b8d0df99508a059415d14fe387a491))
- **gitlab**: relock organization projects in a job without the token ([84aa98d](https://github.com/rvben/upd/commit/84aa98d10aa9fc3a4c7a5c0852c3ed50e3d751a6))
- **gitlab**: check that a regenerated lockfile adds no place to fetch from ([849377e](https://github.com/rvben/upd/commit/849377eba1814480207f6d8558498e42de4a1e64))
- **gitlab**: apply security fixes in organization mode on both sides' consent ([951925c](https://github.com/rvben/upd/commit/951925cdbf660bea387579b29345be411c28879c))
- **gitlab**: re-audit the updated tree after security fixes ([44d806d](https://github.com/rvben/upd/commit/44d806dd03bc727e1d197a0eec3cd3fce1d86d38))
- **gitlab**: list young releases a security fix relock locked ([bd8bcd3](https://github.com/rvben/upd/commit/bd8bcd3208df78c0eb3049480725dc6e5872e9ef))
- **audit**: report young releases a fix relock locks besides the fix ([15366b3](https://github.com/rvben/upd/commit/15366b3b9b12d042b03d02ecbb57ec3fe5ce6f3e))
- **gitlab**: apply security fixes before the dependency update ([50f49bb](https://github.com/rvben/upd/commit/50f49bbd5e28e35ab1883d9e3f2c4b6ce772c4aa))
- **audit**: name each fix entry's ecosystem in the JSON report ([cba9a0e](https://github.com/rvben/upd/commit/cba9a0e38afe078473543299cad571264550b21f))
- **gitlab**: propose major-version upgrades on a separate merge request ([4d58a33](https://github.com/rvben/upd/commit/4d58a33746ce3a8608987cab8b588f5f7bfeccbb))
- add --strict-bump to write only updates at the --only-bump levels ([35ea2cc](https://github.com/rvben/upd/commit/35ea2cc1faa2ded021dd10c4d5549b48b0639b77))

### Fixed

- **audit**: exit 6 when --fix-audit leaves a vulnerability unresolved ([49f3365](https://github.com/rvben/upd/commit/49f3365ca2758279acd7ed8d780d676f47001338))
- **audit**: honor configured ignore and pin when applying security fixes ([5541ac9](https://github.com/rvben/upd/commit/5541ac9767d40865f13dd0179c6ae348dabfdd9a))
- **audit**: confirm a fix is a published release before writing it ([7132b35](https://github.com/rvben/upd/commit/7132b3571ca0395736012b1ad32e095d23505ef6))
- **npm**: read packages at the registry root when its URL ends in a slash ([a0d2081](https://github.com/rvben/upd/commit/a0d20810bbf09df49b12cda485b00fc3ff0492cb))
- **gitlab**: refuse an automation branch nested under the default branch's name ([54877f7](https://github.com/rvben/upd/commit/54877f711f627d3f844860e2c179d314d12e39a4))
- **pyproject**: compare a resolved release with its anchor as a PEP 440 version ([78980fa](https://github.com/rvben/upd/commit/78980fa109864c518dba6c92abe5df97ddea2cc8))
- **gitlab**: wait for GitLab to process a push before opening or arming a merge request ([08e5343](https://github.com/rvben/upd/commit/08e5343a3bb88ec604a2c8701938bf38ba46d314))
- **gitlab**: keep an inherited GIT_DIR from redirecting git into the caller's repository ([42ae7c1](https://github.com/rvben/upd/commit/42ae7c1ddb8c4e87fdddd0a8ea73024759224aaa))

## [0.14.4](https://github.com/rvben/upd/compare/v0.14.3...v0.14.4) - 2026-09-29

### Fixed

- **gitlab**: resume a rolling branch after its commit identity or message changes ([a4a4fbd](https://github.com/rvben/upd/commit/a4a4fbdb1fc630276dd5836664aac3d733d30cad))
- **gitlab**: keep a rolling branch with a multi-line commit message owned ([475f91b](https://github.com/rvben/upd/commit/475f91b14ba80acb68851cf0d539b032cdbcd6a9))

## [0.14.3](https://github.com/rvben/upd/compare/v0.14.2...v0.14.3) - 2026-09-28

### Added

- **github-actions**: warn prominently on a blocked rvben/upd self-pin ([36b60bd](https://github.com/rvben/upd/commit/36b60bd91631de3b4a3271224f8369801ec37427))

### Fixed

- **gitlab**: leave an up-to-date rolling branch and merge request alone ([011075d](https://github.com/rvben/upd/commit/011075df649b9e5ca4de1cc4d55858a1204c004d))
- **gitlab**: report a linked org configuration file as a link ([9315c19](https://github.com/rvben/upd/commit/9315c199d77a5de661ddbdd2b6d170b8d68172c6))
- **github-actions**: stop sourcing the self-pin checksum from release-pins.json at the tag ([f80e361](https://github.com/rvben/upd/commit/f80e36160ae29a9d0c6d63acfa5c468f32bf57c4))
- **registry**: forward repo_file_at_ref and release_asset through CachedRegistry ([22a3931](https://github.com/rvben/upd/commit/22a39318c63aae2ff754d8a32b52983ec53771ad))

## [0.14.2](https://github.com/rvben/upd/compare/v0.14.1...v0.14.2) - 2026-09-28

### Added

- **actions**: exempt rvben/upd self-pins from the max-bump ceiling ([ece2e86](https://github.com/rvben/upd/commit/ece2e86d6a59d4f19178a3940448f4dd233516ce))
- **gitlab**: add `gitlab org run` to keep dependency merge requests across a group ([b6898f0](https://github.com/rvben/upd/commit/b6898f0902ae3d5d2ae28b9d31a33efef25a9bd9))
- **update**: add --exclude-lang to leave ecosystems out after every other selection ([5ff55ea](https://github.com/rvben/upd/commit/5ff55ea4549f5463a60e840ff8b531ef9155d888))
- **gitlab**: retry rate-limited and unavailable GitLab API requests ([0394b8e](https://github.com/rvben/upd/commit/0394b8ed458fda3d9d12f5cd6e3053096021538d))
- **update**: add --min-age-floor to tighten configured cooldowns ([1348318](https://github.com/rvben/upd/commit/134831805b4143ebdc3591d0721df2b47faea0c0))
- **config**: add organization opt-in keys to [automation] ([0b403fb](https://github.com/rvben/upd/commit/0b403fbcca5622365883fd66c99d8a6a492ecbb9))

### Fixed

- **gitlab**: make `gitlab run --dry-run` report instead of publishing ([ea870ee](https://github.com/rvben/upd/commit/ea870eeaf80859d04e802497160ec2cc7ca55590))
- **cache**: replace the version cache file atomically ([6cacfdf](https://github.com/rvben/upd/commit/6cacfdfc7e019f2306929a73fe06808cd97b9f22))
- **gitlab**: delete the obsolete branch before closing its merge request ([b90dff4](https://github.com/rvben/upd/commit/b90dff4b394c9965e34209ba4d3843346b75dc16))

## [0.14.1](https://github.com/rvben/upd/compare/v0.14.0...v0.14.1) - 2026-09-28

### Added

- **lockfile**: sync nested Cargo workspace lockfiles after a root refresh ([a108596](https://github.com/rvben/upd/commit/a10859691716757752bbc41820ebb0de2bec190d))

## [0.14.0](https://github.com/rvben/upd/compare/v0.13.6...v0.14.0) - 2026-09-28

### Added

- **gitlab**: run the dependency update in upd instead of jq ([417047e](https://github.com/rvben/upd/commit/417047effa5469e0f90a7d86c41dece53a56b4e4))

## [0.13.6](https://github.com/rvben/upd/compare/v0.13.5...v0.13.6) - 2026-09-28

### Fixed

- **gitlab**: publish merge requests for annotation-only changes ([4ba0a1d](https://github.com/rvben/upd/commit/4ba0a1db9c684e6a69d73fe4081763acbce8f667))

## [0.13.5](https://github.com/rvben/upd/compare/v0.13.4...v0.13.5) - 2026-09-28

### Fixed

- **fix-audit**: treat a manifest-blocked precise relock as blocked, not an error ([552b7be](https://github.com/rvben/upd/commit/552b7be787c6773af22f3fda2ac853bd391c28d6))

## [0.13.4](https://github.com/rvben/upd/compare/v0.13.3...v0.13.4) - 2026-09-28

### Added

- **workflow**: remediate advisories in the same PR as dependency updates ([1e702fc](https://github.com/rvben/upd/commit/1e702fc535d8b490fe1c012562fceb4cceb3f40b))

### Fixed

- **registry**: fall back to gh auth token for GHCR authentication ([64db6aa](https://github.com/rvben/upd/commit/64db6aae92897534e4c1a6c902808e8dc1d3257c))
- **registry**: retry HTTP 429 in the Go proxy and PyPI registries ([ca6e1fb](https://github.com/rvben/upd/commit/ca6e1fb3b9e0654966300f5a735cc807907da6b5))

## [0.13.3](https://github.com/rvben/upd/compare/v0.13.2...v0.13.3) - 2026-09-28

### Fixed

- **registry**: back off and retry on HTTP 429 instead of failing fast ([a3b19fd](https://github.com/rvben/upd/commit/a3b19fd273aedb9652bfc7eb976276800197ffee))
- **registry**: fall back to gh auth token for GitHub API requests ([a2d8487](https://github.com/rvben/upd/commit/a2d848744964bd527ae39b5c39b70dfdc77cdbfc))
- **fix**: verify a lockfile still needs a relock before trusting it ([57c4920](https://github.com/rvben/upd/commit/57c4920eb3d1af49af1947faafa203da88a80e8d))

## [0.13.2](https://github.com/rvben/upd/compare/v0.13.1...v0.13.2) - 2026-09-24

### Fixed

- **actions**: advise ignoring an action that publishes no releases ([15384c3](https://github.com/rvben/upd/commit/15384c379292896ce38e86648680abbc3b6d69fd))

## [0.13.1](https://github.com/rvben/upd/compare/v0.13.0...v0.13.1) - 2026-09-24

### Added

- **nix**: update flake.lock inputs ([c987929](https://github.com/rvben/upd/commit/c987929812bba0e5bbc05cc20de2f399bd3c9852))
- **lockfile**: add explicit transitive lock refresh ([2d61c84](https://github.com/rvben/upd/commit/2d61c84d39c6b56d0c02bc4701e9c825f630c0e6))

### Fixed

- **gitlab**: preserve human commits on automation branches ([469fb7e](https://github.com/rvben/upd/commit/469fb7ea88ca0d86e3cd30a103d412ce3df31386))
- **align**: report only the edits the writer would actually make ([0ff159a](https://github.com/rvben/upd/commit/0ff159ad7b7c9bbe9ff7c0a399fac6eca32b2ce2))

## [0.13.0](https://github.com/rvben/upd/compare/v0.12.4...v0.13.0) - 2026-09-16

### Added

- **cooldown**: keep --lock refreshes to the cooldown ([f011c71](https://github.com/rvben/upd/commit/f011c71484bdef5a30b36cb43b896335937b2706))

## [0.12.4](https://github.com/rvben/upd/compare/v0.12.3...v0.12.4) - 2026-09-15

### Fixed

- **registry**: read a hyphen in NuGet and Terraform build metadata as metadata ([0e06f4f](https://github.com/rvben/upd/commit/0e06f4f4830eb6f0e6c17eb6734a7bc26782872e))
- **align**: read a hyphen in semver build metadata as metadata, not a pre-release ([18bde65](https://github.com/rvben/upd/commit/18bde6570ccee0af6c18a5babfdcb11dc4d4ce3b))
- **cargo**: read a release published with build metadata as that release under cooldown ([f58b490](https://github.com/rvben/upd/commit/f58b490c8b2b68669e124df6cf614c94b6870819))
- **cargo**: write a semver pre-release whole whatever the current precision ([ce4fd5a](https://github.com/rvben/upd/commit/ce4fd5ac341e8d8675f21678131378137e4c6c80))
- **cargo**: write crates.io versions without semver build metadata ([f704fcd](https://github.com/rvben/upd/commit/f704fcd1ae48c2fccfe6349dcaf181d1771c0d6e))

## [0.12.3](https://github.com/rvben/upd/compare/v0.12.2...v0.12.3) - 2026-09-14

### Fixed

- **cooldown**: ignore GitHub releases whose tag is not a version ([cd5ec92](https://github.com/rvben/upd/commit/cd5ec92ec5356f235f8bd562fbe2e6d47233b016))

## [0.12.2](https://github.com/rvben/upd/compare/v0.12.1...v0.12.2) - 2026-09-12

### Added

- **cooldown**: key a cooldown window on a language ([6b98612](https://github.com/rvben/upd/commit/6b98612a6c3f2689a2ce295f414b76cb7684ef99))

### Fixed

- **cooldown**: date a GitHub repository from its tags when it publishes no releases ([5d0d7b0](https://github.com/rvben/upd/commit/5d0d7b094084bd7322c72dbf26bcdccbef4a96ea))
- **pre-commit**: stop rewriting a rev that is not a version tag ([40be8a2](https://github.com/rvben/upd/commit/40be8a23fd0d939f2eccdd88bb5ece8ab3b65334))

## [0.12.1](https://github.com/rvben/upd/compare/v0.12.0...v0.12.1) - 2026-09-11

### Fixed

- **python**: read PEP 440 arbitrary equality as one operator ([9643c30](https://github.com/rvben/upd/commit/9643c30f1f33e799563e39c8b706e347ba566a0b))

## [0.12.0](https://github.com/rvben/upd/compare/v0.11.5...v0.12.0) - 2026-09-08

### Added

- **pre-commit**: support prek and language-aware hook dependencies ([12ec54a](https://github.com/rvben/upd/commit/12ec54ab8fb5cb9e96ba929b993853646d0cfe74))

### Fixed

- **docker**: show variable FROM warnings only in verbose mode ([7ca6a54](https://github.com/rvben/upd/commit/7ca6a54f8cec0a08933da7c51da665325ac03dde))

## [0.11.5](https://github.com/rvben/upd/compare/v0.11.4...v0.11.5) - 2026-09-08

### Added

- **audit**: scan resolved Maven dependencies in Gradle lockfiles ([7e361e3](https://github.com/rvben/upd/commit/7e361e369ffd94475c961d4555f38dd95f0d0da5))
- **gradle**: update literal dependencies and wrapper distributions ([6662687](https://github.com/rvben/upd/commit/6662687f495b15360f1cc84b0aeea5828469151f))

### Fixed

- **docker**: reuse configured credentials for private image updates ([1b199ce](https://github.com/rvben/upd/commit/1b199ceeb4c17af3924a9c6d92efa6ebeadb5b3b))
- **python**: ignore dependency interpreter upper bounds ([d02e60f](https://github.com/rvben/upd/commit/d02e60f442099e121d21e472ccc853dd32ad7aae))
- **update**: group lockfile failures by project and report rollback ([0f5f611](https://github.com/rvben/upd/commit/0f5f61146b1b6358944d54417a40917f7df78913))
- **annotations**: ignore directive markers in comment prose ([5911d6b](https://github.com/rvben/upd/commit/5911d6b8421d06dcb907eb0d5ed60de5b6ee2b09))

## [0.11.4](https://github.com/rvben/upd/compare/v0.11.3...v0.11.4) - 2026-09-08

### Fixed

- **docker**: update ARG and ENV versions from preceding annotations ([c333777](https://github.com/rvben/upd/commit/c3337772935c71b886ceec31284a44805ace9a52))
- **release**: pin the Mise bootstrap to a published version so CI and release jobs do not depend on an unavailable default download.

## [0.11.3](https://github.com/rvben/upd/compare/v0.11.2...v0.11.3) - 2026-09-08

### Added

- **gradle**: support version catalogs and literal plugin updates ([28d9013](https://github.com/rvben/upd/commit/28d9013af3493a93f99505f5135063f95e0b318c))

## [0.11.2](https://github.com/rvben/upd/compare/v0.11.1...v0.11.2) - 2026-09-08

### Fixed

- **python**: classify pre-1.0 updates by Python release components consistently in bump limits, summaries, and interactive output.
- **python**: report complete dependency constraints and section names, including repeated declarations.
- **python**: update uv constraint, build-constraint, override, and legacy development dependency arrays while preserving non-registry sources and specifier shapes.
- **python**: honor declared uv artifact upload cutoffs, package and index overrides, and workspace policies during update candidate selection.
- **update**: resolve lock-only candidates separately for each project's pins, cooldowns, and upload cutoffs.

### Added

- **config**: support ecosystem enable/disable lists and an opt-out for automatically updating concrete pyproject `==` pins.

### Documentation

- Clarify uv lock behavior, supported policies, and remaining resolver limitations. Upload cutoff filtering applies to update candidate selection; audit fixes continue to use advisory-provided versions.

## [0.11.1](https://github.com/rvben/upd/compare/v0.11.0...v0.11.1) - 2026-09-07

### Fixed

- **audit**: preserve npm compatibility when fixing transitive vulnerabilities, and refuse unsafe or conflicting overrides.
- **audit**: honor exact and glob package selections without changing unrelated dependencies.

## [0.11.0](https://github.com/rvben/upd/compare/v0.10.4...v0.11.0) - 2026-09-07

### Breaking Changes

- **python**: select compatible dependency updates using Python ranges and markers ([0fa5be0](https://github.com/rvben/upd/commit/0fa5be0c45615644d5fbb06b0f248c73cc68092a))

### Added

- **mise**: check a tool against the backend its entry names ([608d90f](https://github.com/rvben/upd/commit/608d90ffe7554de7ee94924068ba0e582b320da6))

### Fixed

- **lock**: roll back shared uv workspaces when resolution fails ([9826d43](https://github.com/rvben/upd/commit/9826d43184b78e2a4ad59d1982da4a16ef09ba07))
- **discovery**: follow manifest symlinks when updating and refreshing lockfiles ([630a34a](https://github.com/rvben/upd/commit/630a34aa2a82e78ec151a517d8e81131d97d4fa0))
- **discover**: scan a file named by overlapping path arguments once ([ddafc6a](https://github.com/rvben/upd/commit/ddafc6a37ed8b0e83cba41e66a26aa7d49571e75))
- **lock**: roll back a directory whose lockfile refresh fails ([dd502c4](https://github.com/rvben/upd/commit/dd502c405667c060ba6a4343447a92097fce9c75))
- **lock**: refresh bun.lock and stop the bun refresh from installing ([2ce9fab](https://github.com/rvben/upd/commit/2ce9fab50b0c3c2f1fa9de881f5f5cd638fa401f))
- **lock**: run poetry lock without --no-update on Poetry 2 ([c575d1a](https://github.com/rvben/upd/commit/c575d1af5587205044d6c0b2cf68f5f8d6e97a4f))

## [0.10.4](https://github.com/rvben/upd/compare/v0.10.3...v0.10.4) - 2026-09-04

### Added

- **mise**: check a tool against the backend its entry names ([b3e5875](https://github.com/rvben/upd/commit/b3e58755e490ae8de4373583451e1bcaf4536bc9))

### Fixed

- **python**: stop rewriting PEP 440 prefix matches into exact pins ([2baff2e](https://github.com/rvben/upd/commit/2baff2e92c83ce9907a7f0de18c39cc4e1e858d6))

## [0.10.3](https://github.com/rvben/upd/compare/v0.10.2...v0.10.3) - 2026-09-03

### Fixed

- **discovery**: find annotated dependency pins in YAML files during directory traversal

## [0.10.2](https://github.com/rvben/upd/compare/v0.10.1...v0.10.2) - 2026-09-03

### Fixed

- **release**: validate only existing workflows while synchronizing release pins

## [0.10.1](https://github.com/rvben/upd/compare/v0.10.0...v0.10.1) - 2026-09-03

### Added

- **cli**: support case-sensitive glob patterns in `--package` filters

### Fixed

- **lockscan**: avoid treating unrelated nested `pyproject.toml` files as uv workspace members

## [0.10.0](https://github.com/rvben/upd/compare/v0.9.2...v0.10.0) - 2026-09-02

### Added

- **pyproject**: add specifier normalization policies ([cd27015](https://github.com/rvben/upd/commit/cd270154125f618f4b78fb4a9a566eb8c13f62b2))

## [0.9.2](https://github.com/rvben/upd/compare/v0.9.1...v0.9.2) - 2026-09-01

### Fixed

- **lockfiles**: run lockfile tools in the current directory for bare manifest paths ([bee32a3](https://github.com/rvben/upd/commit/bee32a3130aca1092361d0a1c3beaa67fa485d40))

## [0.9.1](https://github.com/rvben/upd/compare/v0.9.0...v0.9.1) - 2026-08-31

### Added

- **docker**: authenticate private GHCR tag lookups with repository-scoped GitHub Actions credentials

### Fixed

- **lockfiles**: isolate targeted regeneration when several ecosystems share a directory

## [0.9.0](https://github.com/rvben/upd/compare/v0.8.8...v0.9.0) - 2026-08-31

### Added

- **docker**: update numeric image tags in Dockerfiles and Compose files through Docker Hub and public OCI registries

## [0.8.8](https://github.com/rvben/upd/compare/v0.8.7...v0.8.8) - 2026-08-31

### Fixed

- **cache**: isolate Python index chains and revalidate cached releases older than the manifest

## [0.8.7](https://github.com/rvben/upd/compare/v0.8.6...v0.8.7) - 2026-08-31

### Added

- **actions**: make dependency PRs email-safe ([33275fd](https://github.com/rvben/upd/commit/33275fdaad1cac619ed1b6176a58834835c66662))

## [0.8.6](https://github.com/rvben/upd/compare/v0.8.5...v0.8.6) - 2026-08-30

### Fixed

- **automation**: clarify blocked dependency guidance ([771db8b](https://github.com/rvben/upd/commit/771db8b52068ef2e4c302c8e916f121fa30d98cb))
- **actions**: pin self-hosted reusable workflows ([2f18db0](https://github.com/rvben/upd/commit/2f18db0ad2001c77b8b553c6abb55cf553162450))

## [0.8.5](https://github.com/rvben/upd/compare/v0.8.4...v0.8.5) - 2026-08-30

### Added

- **config**: add a versioned opt-in policy for scheduled security remediation ([5513ede](https://github.com/rvben/upd/commit/5513edefc15ec6a9425edc90868902f312deeb18))

### Changed

- **actions**: embed the hosted broker endpoint in reusable workflows ([1d9075c](https://github.com/rvben/upd/commit/1d9075c8c5c2b15242cecc85367edbdebc7d7178))
- **actions**: replace caller-held GitHub App keys with the OIDC-authenticated hosted token broker ([355b6dc](https://github.com/rvben/upd/commit/355b6dc049f271e8ca9157f1d6595470d4c49066))

## [0.8.4](https://github.com/rvben/upd/compare/v0.8.3...v0.8.4) - 2026-08-29

### Added

- **automation**: deliver review-ready dependency proposals ([849e945](https://github.com/rvben/upd/commit/849e9459c9a4ce475d4fb5ecb62fba281fcaa117))
- **automation**: improve dependency update reviews ([84109ea](https://github.com/rvben/upd/commit/84109eaf36c739dc11af0452c6218abb7e47a8e3))
- **actions**: improve security remediation reviews ([d4830e9](https://github.com/rvben/upd/commit/d4830e9a8b6dca102fd2d30147b387b39e30bf11))
- **brand**: add GitHub App badge ([1d0d2ca](https://github.com/rvben/upd/commit/1d0d2ca880ba15c9db903a3da28ecf1aa2c01b2a))
- **actions**: add secure dependency remediation ([ddda7ee](https://github.com/rvben/upd/commit/ddda7eeff343877ff18214f953af35f20b0d56c6))

### Fixed

- **update**: read a spaced bound as the bound it is ([918def0](https://github.com/rvben/upd/commit/918def0fee12c78f87a11d84ad74e936f3c71784))
- **actions**: use App credentials for git pushes ([04b96d4](https://github.com/rvben/upd/commit/04b96d425833bb3ab3bd134b78256e7e8ac3a67c))
- **actions**: authenticate remediation publishing ([94b5046](https://github.com/rvben/upd/commit/94b504618ad6cd5eb9cf3558bfa0f6593666ea41))
- **actions**: generate valid remediation PR body ([c4d663a](https://github.com/rvben/upd/commit/c4d663a21961188f4ef7962416cecd519b4df69b))
- **deps**: update vulnerable Rust dependencies ([2270522](https://github.com/rvben/upd/commit/2270522ec7fb0f6abc6f2bf831a260a402990eb2))

## [0.8.3](https://github.com/rvben/upd/compare/v0.8.2...v0.8.3) - 2026-08-27

## [0.8.2](https://github.com/rvben/upd/compare/v0.8.1...v0.8.2) - 2026-08-27

### Fixed

- **actions**: reach a workflow's annotations without also selecting `actions` ([a14fa14](https://github.com/rvben/upd/commit/a14fa14191815894ef5e7cc09531ffe152928a7d))

## [0.8.1](https://github.com/rvben/upd/compare/v0.8.0...v0.8.1) - 2026-08-27

### Added

- **actions**: update annotated tool versions inside workflows ([9fb5951](https://github.com/rvben/upd/commit/9fb5951a252e7632ed6c152b45647461cb22c697))

## [0.8.0](https://github.com/rvben/upd/compare/v0.7.1...v0.8.0) - 2026-08-26

### Added

- **npm**: update hyphen, wildcard and comparator ranges ([6548401](https://github.com/rvben/upd/commit/65484016d0d3d32a05bee5ad9709d71e3e82a880))

### Fixed

- **terraform**: reject unreadable version constraints ([d0c2be3](https://github.com/rvben/upd/commit/d0c2be3cde56d1ee375e7fe2bb8f678439de0bbf))
- **update**: read the highest of several lower bounds as the floor ([2a4a319](https://github.com/rvben/upd/commit/2a4a3199574495f606265e73b8fef639e3e22bd3))
- **npm**: report a pin the range cannot hold instead of writing it ([c9cfce8](https://github.com/rvben/upd/commit/c9cfce820964170d164c6c56813c19d8469ab8e8))
- **rubygems**: read a hyphen as the prerelease marker Gem::Version writes ([b575928](https://github.com/rvben/upd/commit/b575928d29d559189dab9a620633b1358994095f))
- **interactive**: write a floor that follows a ceiling ([fa6666c](https://github.com/rvben/upd/commit/fa6666cd9a0344abd8df1cccfc440195f5321c90))
- **npm**: treat a bound written over a wildcard as floorless ([4eb0196](https://github.com/rvben/upd/commit/4eb0196781b3450e4b6b0b2bc9b6ab11abcd4d2e))
- **nuget**: order pre-release identifiers the way NuGet does ([1b2641e](https://github.com/rvben/upd/commit/1b2641eeb09e96087d36a9ce36b52184391b734a))
- **interactive**: report a scan error in the exit code ([c8b47be](https://github.com/rvben/upd/commit/c8b47bef31398bdd2a7901ef80e40a494eb87d51))
- **npm**: report a pin that has no floor to raise instead of writing it ([3e3f833](https://github.com/rvben/upd/commit/3e3f833acfcde1f3a2161f120e3aa2ab13ea1bfc))
- **terraform**: compare versions the way the registry does ([987993f](https://github.com/rvben/upd/commit/987993fe090d31ff4cb416bb3b8d19ccb1cf911b))
- **rubygems**: compare versions the way Gem::Version does ([10cc2a7](https://github.com/rvben/upd/commit/10cc2a7e4a5fb83007fb6e812622c06c09e23420))
- **npm**: read the tilde npm spells with a trailing arrow ([cfe682c](https://github.com/rvben/upd/commit/cfe682c89f799af9ea0b3170bb0fd4095d85b733))
- **update**: look each declaration up at its own requirement ([0f99439](https://github.com/rvben/upd/commit/0f994395e4546b6ec82b6c7c116bf97e9d8a01a1))
- **schema**: declare every error kind and what exit 2 covers ([9236d5c](https://github.com/rvben/upd/commit/9236d5c7e3f7aa3bbef83503cc8c5b8e0f1ef9ed))
- **nuget**: report a version range instead of skipping it silently ([e65cac5](https://github.com/rvben/upd/commit/e65cac597e32cd6583a16a9712eb6b76eeada86e))
- **update**: leave a bound that is not a floor alone and report it ([4b607ab](https://github.com/rvben/upd/commit/4b607ab8c726ba1a046c37940ac05ddaabcac26e))
- **output**: withhold the up to date tick while a warning stands ([44c1162](https://github.com/rvben/upd/commit/44c1162d218c2a544c8352e0c4cfdba97698d334))
- **update**: refuse to raise a bound that is not a floor ([6e2a1c2](https://github.com/rvben/upd/commit/6e2a1c2007caa3d609c6aa03a570f25500b29d42))

## [0.7.1](https://github.com/rvben/upd/compare/v0.7.0...v0.7.1) - 2026-08-25

### Fixed

- **github-releases**: fall back to tags when the latest release is not a version ([6e87286](https://github.com/rvben/upd/commit/6e8728684c64891debd4595f1633b62079f8abb9))

## [0.7.0](https://github.com/rvben/upd/compare/v0.6.5...v0.7.0) - 2026-08-25

### Added

- **discovery**: include annotated files by glob ([1163ef1](https://github.com/rvben/upd/commit/1163ef17f1a8b1b308a749f14099171200dce2c0))

### Fixed

- **interactive**: withhold the up-to-date tick from unchecked pins ([38e0584](https://github.com/rvben/upd/commit/38e0584c1c780e277374d1ae682d37100b9eb5f5))

## [0.6.5](https://github.com/rvben/upd/compare/v0.6.4...v0.6.5) - 2026-08-25

### Added

- **cli**: add package filter shorthand ([9dd6c8d](https://github.com/rvben/upd/commit/9dd6c8d5087021795382830d313e4b56a58fef68))

### Fixed

- **ci**: support GitHub App update credentials ([cc30410](https://github.com/rvben/upd/commit/cc304104b309cb04e5e0682040ff487e62a13047))
- **actions**: recover releases for bare SHA pins ([e9eb595](https://github.com/rvben/upd/commit/e9eb59599d1dd5f6670a716b9e90760429673c0b))
- **release**: bootstrap cargo tools from binaries ([9f8bf3b](https://github.com/rvben/upd/commit/9f8bf3b10804beef0396eff67b691bc62d5e7332))
- **toolchain**: align Rust version declarations ([9789051](https://github.com/rvben/upd/commit/9789051f401f2146476991640a4884d59c1483cd))
- **ci**: isolate mise tool installation ([b5299ef](https://github.com/rvben/upd/commit/b5299efba219bbf62fa9814074029c35d7942075))
- **release**: remove workflow permission from pin sync ([bc8f707](https://github.com/rvben/upd/commit/bc8f70776d338db91d19cbaea2429dcf69d2e052))
- **release**: isolate pin validation tooling ([0181c26](https://github.com/rvben/upd/commit/0181c261aa5ad5d61d2e170a1d88da0156a8a81a))
- **release**: install Rust components for pin validation ([c14b1dc](https://github.com/rvben/upd/commit/c14b1dc4f8953fcfa3b88a997ec36a5daead8137))

### Performance

- **release**: install maturin from attested binaries ([21e7f31](https://github.com/rvben/upd/commit/21e7f31c85bec5e43f0abfa4742d231423067fe1))
- **release**: scope cross tools to Linux ([4f20409](https://github.com/rvben/upd/commit/4f2040985eb4ab39ca69885412473ed1e513f4f5))

## [0.6.4](https://github.com/rvben/upd/compare/v0.6.3...v0.6.4) - 2026-08-24

### Added

- **release**: automate verified integration pin updates ([8bfc014](https://github.com/rvben/upd/commit/8bfc014bbcf9b3ac13d2f33225be83d32d6bf023))
- **packaging**: publish Python distribution as upd ([1fb9547](https://github.com/rvben/upd/commit/1fb9547ee40f22e69ec10f6f5502ab70aaa3807b))
- **ci**: add GitHub and GitLab dependency automation ([096a05e](https://github.com/rvben/upd/commit/096a05eec5def0d22e6f3455151c25f2ef64df61))

### Fixed

- **lock**: scope direct edges to the current package ([7daaf08](https://github.com/rvben/upd/commit/7daaf08293f8a80e72f3248585b7e20ef48d0999))
- **lock**: anchor an ambiguous cargo spec on the lockfile's direct edge ([46fa2de](https://github.com/rvben/upd/commit/46fa2de19cae9bfa91213efc46c46f7b61ea3502))
- **lock**: qualify an ambiguous cargo package spec with its locked version ([e84868c](https://github.com/rvben/upd/commit/e84868c91fc2c2ad998e929f16996bdea1402b1b))

## [0.6.3](https://github.com/rvben/upd/compare/v0.6.2...v0.6.3) - 2026-08-24

### Fixed

- **update**: anchor a multi-clause version range on its lower bound ([9b1719c](https://github.com/rvben/upd/commit/9b1719ccadf6939b9db35849d723135125b7d0c0))
- **update**: report a floor diagnostic once per manifest that wants it ([7d89e71](https://github.com/rvben/upd/commit/7d89e7143eb31f371b2448dc37e7e9f05a4e565d))
- **update**: count a floor upd was told not to write ([7167892](https://github.com/rvben/upd/commit/71678922a43e4f951b66a1de53b4e2c3d66a84b0))
- **update**: read a lock-only floor's ignore rule from each project's own config ([a25b974](https://github.com/rvben/upd/commit/a25b974b4992928175ac431eb5c2eb08a0eb3bdf))
- **update**: count an unwritable floor and never report it as held back ([bfd6dcd](https://github.com/rvben/upd/commit/bfd6dcd43af420aa97bcb44eb101dcdb0aad22d4))
- **update**: report a lock-only floor above the ceiling as held back ([d72b272](https://github.com/rvben/upd/commit/d72b272056cea221409574b1b61fa1fba60c12c1))
- **bump**: read the bump level from a range spec's lower bound ([e79cb64](https://github.com/rvben/upd/commit/e79cb6404d4f7965ff5081a0dc86dca16e040684))
- **bump**: classify a step between zero-major versions as breaking ([2ec6bf5](https://github.com/rvben/upd/commit/2ec6bf558dded08706227bd23932e7f9c4fc8c1a))
- **bump**: report updates held back by the bump ceiling ([7f83977](https://github.com/rvben/upd/commit/7f83977f0a75b681be54ea680282666668406ebc))

## [0.6.2](https://github.com/rvben/upd/compare/v0.6.1...v0.6.2) - 2026-08-21

### Fixed

- **cooldown**: distinguish a failed publish-date lookup from a registry without dates ([447bee0](https://github.com/rvben/upd/commit/447bee039cbc9304006e13085e5efbba89e4bb7a))
- **github-actions**: report a failed ref lookup instead of reading it as no refs ([9916f74](https://github.com/rvben/upd/commit/9916f74be996b03bad5f1cf960fa118817ee3f81))

## [0.6.1](https://github.com/rvben/upd/compare/v0.6.0...v0.6.1) - 2026-08-21

### Fixed

- **actions**: resolve version comments that omit the v prefix ([0db7fcc](https://github.com/rvben/upd/commit/0db7fcc2b7c8867f45c64e991a3182ca05210ad1))
- **cooldown**: report an unknown publish date instead of the current time ([e0c552e](https://github.com/rvben/upd/commit/e0c552ef4c66b0323eb4cd2424cbf10558d0b972))
- **go**: resolve the newest Go module version instead of an arbitrary one ([5e3df0e](https://github.com/rvben/upd/commit/5e3df0ea434472b043b38b41fa71d09b010e6643))
- **config**: report the resolved configuration from --show-config ([a80fea0](https://github.com/rvben/upd/commit/a80fea03b9c49a16a687a4f7da46613ffb7497b2))

## [0.6.0](https://github.com/rvben/upd/compare/v0.5.4...v0.6.0) - 2026-08-18

### Added

- check GitHub Actions SHA pins by default ([f9da91e](https://github.com/rvben/upd/commit/f9da91eefd7d33457ccbaba8605a8be7822e14b8))
- apply GitHub Actions SHA pin updates in interactive mode ([a8836dd](https://github.com/rvben/upd/commit/a8836dda20805fe36654af52d76d32e46c62742f))

## [0.5.4](https://github.com/rvben/upd/compare/v0.5.3...v0.5.4) - 2026-08-18

### Fixed

- **actions**: report SHA-pinned actions left unchecked instead of dropping them ([31fbf34](https://github.com/rvben/upd/commit/31fbf342651eb5dab40aff73a6d6301e7a47f9d3))
- **requirements**: keep the default index when only --extra-index-url is set ([26388b2](https://github.com/rvben/upd/commit/26388b28f11674ae00a6b8d9ac8acbde8edca3da))
- **output**: do not report "up to date" when lookups failed ([ca555f8](https://github.com/rvben/upd/commit/ca555f8ab4f018da363f0ae53f98999d33a69812))
- **pyproject**: consult declared indexes alongside the default index ([edd7922](https://github.com/rvben/upd/commit/edd7922cae34e5f70bce4b5848e7b58aaa01579c))

## [0.5.3](https://github.com/rvben/upd/compare/v0.5.2...v0.5.3) - 2026-08-15

### Fixed

- **cooldown**: ignore already-current versions ([140baff](https://github.com/rvben/upd/commit/140baff6dc3c7a6f768743671c8d261c8d1097be))

## [0.5.2](https://github.com/rvben/upd/compare/v0.5.1...v0.5.2) - 2026-08-15

### Fixed

- **actions**: support current hosted runner labels ([79f3325](https://github.com/rvben/upd/commit/79f3325f619c777a0b2c83d34863803be607f41d))

## [0.5.1](https://github.com/rvben/upd/compare/v0.5.0...v0.5.1) - 2026-08-15

### Fixed

- **actions**: scope actionlint to workflow syntax ([3e1b53e](https://github.com/rvben/upd/commit/3e1b53eb2c7d7f5de1680c0a6f3a09f2d4944df9))

## [0.5.0](https://github.com/rvben/upd/compare/v0.4.1...v0.5.0) - 2026-08-14

### Added

- **actions**: update verified SHA pins ([e3c5118](https://github.com/rvben/upd/commit/e3c51188a8cd29831e0c51913b8d6cf765a4c5d7))

## [0.4.0](https://github.com/rvben/upd/compare/v0.3.1...v0.4.0) - 2026-08-12

### Added

- **discovery**: find annotated version pins in Makefiles and shell scripts ([549ee2a](https://github.com/rvben/upd/commit/549ee2a54706264ac58bb36d87ad35b9d7577a2e))
- **updater**: update dependencies declared by comment annotation ([d4736d0](https://github.com/rvben/upd/commit/d4736d044e0157bc137e3afa936a26705334a03b))
- **updater**: add the annotated registry set and lang carrier ([12cd2f2](https://github.com/rvben/upd/commit/12cd2f29406462c13547a2f6d0f0a6f8fde4cda4))
- **annotation**: locate, rewrite and classify version tokens ([a4ff1f3](https://github.com/rvben/upd/commit/a4ff1f383eb75127a76489c7723bd6fb6a932a17))
- **annotation**: parse upd: and renovate: version annotations ([bd973f1](https://github.com/rvben/upd/commit/bd973f1311dbbd5d71f5cb3208f3790f31a00ef3))
- **lang**: add github-releases and annotated ecosystems ([a0ff07d](https://github.com/rvben/upd/commit/a0ff07dc84f0b95ca374ab38ed74a1d851d4f688))

### Fixed

- **annotated**: preserve files and harden parsing ([993de3a](https://github.com/rvben/upd/commit/993de3a442d5611516a7901da1efff74e4a4c5ed))
- **interactive**: surface per-file warnings and errors under --interactive ([97373d2](https://github.com/rvben/upd/commit/97373d291626a2c4f103b65697b147485e17fd25))

## [0.3.1](https://github.com/rvben/upd/compare/v0.3.0...v0.3.1) - 2026-07-22

### Fixed

- **actions**: only shorten a version to a ref the repo actually publishes ([3321fbe](https://github.com/rvben/upd/commit/3321fbe3f5997bcbd51b2c58cce80edf7d620a79))

## [0.3.0](https://github.com/rvben/upd/compare/v0.2.4...v0.3.0) - 2026-07-18

### Added

- **update**: floor lock-only packages named by --package to the registry latest ([4747adf](https://github.com/rvben/upd/commit/4747adf863e8122b116719053b534976669bb067))
- **audit**: fix lock-only findings with transactional floors, implied --lock, and structured fixes reporting ([0c42c33](https://github.com/rvben/upd/commit/0c42c33fe109fff09e315b380a643959714a72c4))
- **fix**: apply fix targets in transactional groups with lockfile snapshots and rollback ([e2d2814](https://github.com/rvben/upd/commit/e2d28140691b5292e54d302c99c439c91b8ce8da))
- **fix**: write npm override floors with EOVERRIDE-aware forms and never-weaken protection ([7549351](https://github.com/rvben/upd/commit/754935132e1628f8ce87e743002fe7948bc02493))
- **fix**: write uv constraint-dependencies floors with never-weaken protection ([8c25195](https://github.com/rvben/upd/commit/8c25195a846317c6464e94fbeef2c985dd7940f0))
- **fix**: route vulnerable pairs into explicit manifest-edit and floor targets ([b6877b9](https://github.com/rvben/upd/commit/b6877b946e5c7b13fd58b80da439eb9a437b6a24))
- **lockscan**: classify positional provenance of locked packages per (name, version) pair ([2024883](https://github.com/rvben/upd/commit/2024883760d1f7d834b72beadb93859363c03b24))
- **lockscan**: associate workspace member manifests with their nearest scannable lock ([416d95e](https://github.com/rvben/upd/commit/416d95e9b47d628f77e7c0810f815c0ec21c5198))
- **lockscan**: record npm entry locators and parse direct-dep declarations for provenance ([4a4b754](https://github.com/rvben/upd/commit/4a4b7546ef65e95ce79a8be751a41aaf68841e2f))
- **audit**: scan lockfiles so lock-only transitive dependencies are audited ([d3237da](https://github.com/rvben/upd/commit/d3237da8aa0cbd967ceddef060c01b5c4d99999a))
- **lockscan**: discover scannable lockfiles with workspace and coverage guards ([06b8757](https://github.com/rvben/upd/commit/06b875792188fe47a520f5b734ebf06ee71740ce))
- **lockfile**: treat npm-shrinkwrap.json as authoritative and add --ignore-scripts to npm relock ([0e11f31](https://github.com/rvben/upd/commit/0e11f31ec1ed14c78577ed2d0a9d3f68ddf76395))
- **lockscan**: add package-lock.json reader with alias, scope, and legacy-version handling ([4fd2c0a](https://github.com/rvben/upd/commit/4fd2c0a642679332523d8c0f1703e76ecfcdbfa1))
- **lockscan**: add poetry.lock and Cargo.lock readers ([5f66fca](https://github.com/rvben/upd/commit/5f66fca7d05afc19be95360f4d6b6fee92357d2a))
- **lockscan**: add parse-only lockfile scanning module with uv.lock reader ([d7e9254](https://github.com/rvben/upd/commit/d7e925485087724739142e43579835b42fcc4011))
- **audit**: add coverage warnings channel and go.mod pre-1.17 warning ([597cba7](https://github.com/rvben/upd/commit/597cba7fc02662a1858f16e69cecaadf4e639f0f))
- **audit**: show CVE aliases and advisory source in text, JSON, and schema docs ([725f0ee](https://github.com/rvben/upd/commit/725f0ee8fcd6d81f52dc375c57eca4c46906cb22))
- **audit**: version the audit cache and normalize PyPI cache keys per PEP 503 ([119bc04](https://github.com/rvben/upd/commit/119bc04ac3f347b6548c971a389ee752e5879eb1))
- **audit**: carry advisory aliases and source database on findings ([5eaddf2](https://github.com/rvben/upd/commit/5eaddf2cec6802817ee4a98953db09af8fc9b5c6))
- **audit**: add PEP 503 package-name normalization helper ([9ff5488](https://github.com/rvben/upd/commit/9ff5488553b2638bd8d5c60a29655fcd8cd2a119))

### Fixed

- **fix**: skip cargo-precise floors under --no-lock in dry-run previews too ([e89d3df](https://github.com/rvben/upd/commit/e89d3df39d4c0609721c7744a9135f149412cb2b))
- **update**: count only planned and applied floors in the update summary ([2a2080b](https://github.com/rvben/upd/commit/2a2080b88a23ea51fde4f0b552ab16af7877a7eb))
- **audit**: report apply-time unfixable floors in text mode and correct no-lock edit wording ([bee76a1](https://github.com/rvben/upd/commit/bee76a1ca2a0fb90a4b8d3885c9ee82d2d86d899))
- **fix**: attribute manifest edits per owner and merge all edits in one line-aware pool ([653ff4e](https://github.com/rvben/upd/commit/653ff4e661aca18c2a8a84e330372bc7cd8891e9))
- **lockscan**: keep per-lockfile provenance entries so independent projects never shadow each other ([2e66da0](https://github.com/rvben/upd/commit/2e66da0be6492495fc0fa3af9f07113026815689))
- **audit**: distinguish unbumpable manifest pins from lock-only packages in fix-audit diagnostics ([edf183f](https://github.com/rvben/upd/commit/edf183fd2ba3074d5b1ba4c0794c33b32557e510))
- **audit**: report lock-only packages that --fix-audit cannot edit ([5df74ac](https://github.com/rvben/upd/commit/5df74ac9c44916394d63b1dcc13d9292c428da61))
- **lockscan**: do not follow symlinks in workspace membership walk ([0d10b6c](https://github.com/rvben/upd/commit/0d10b6ceb5d71bbbaf5fb3f646aea549ea879121))
- **audit**: parse renamed Cargo dependencies under their real package name ([5ce219d](https://github.com/rvben/upd/commit/5ce219d8662fdf74556c1e604a3dc7fc2b50c5db))
- **lockscan**: anchor entry lines to keys at line start, not references ([2d49a1e](https://github.com/rvben/upd/commit/2d49a1ee85f6193151c69d087aca9847041205ee))
- **audit**: scope fixed-version extraction to the queried package and version branch ([c0fcf10](https://github.com/rvben/upd/commit/c0fcf107a834168b1f7683d4f8892fbe0ab7ab21))

### Performance

- **lockscan**: index lockfile entry lines in a single pass ([845bda5](https://github.com/rvben/upd/commit/845bda548ac32fbd9f752fd6f9a629b8e068c3cd))

## [0.2.4](https://github.com/rvben/upd/compare/v0.2.3...v0.2.4) - 2026-07-09

### Added

- **audit**: honor --lock in audit --fix-audit --apply ([cd48a6e](https://github.com/rvben/upd/commit/cd48a6eba70aac563eef2e2d93180e0c77ab65ec))

### Fixed

- **audit**: keep the v prefix when writing Go fix versions to go.mod ([607ddc1](https://github.com/rvben/upd/commit/607ddc14dd48ed7418294f6b4e7a5a2041379fa6))

## [0.2.3](https://github.com/rvben/upd/compare/v0.2.2...v0.2.3) - 2026-06-24

### Fixed

- **config**: hard-fail on a malformed config instead of using defaults ([6e892bc](https://github.com/rvben/upd/commit/6e892bc45c70609f7a07f3502b3f329ef13434c0))
- **go**: warn on a go.mod with no module directive ([c71e3ea](https://github.com/rvben/upd/commit/c71e3ea667144fe7ae5d4cedbf581a97672bffc0))
- **update**: preserve original BOM and line endings on write ([64a6a99](https://github.com/rvben/upd/commit/64a6a99c603b4049f37fce11beda270dfec7f767))
- **mise**: resolve golang/go releases by parsing go-prefixed tags ([09f0dc1](https://github.com/rvben/upd/commit/09f0dc1d84a7a696235353749b9aa21dd59584fd))
- **cli**: suggest the closest subcommand for a mistyped positional ([3a77e96](https://github.com/rvben/upd/commit/3a77e962fe098c0a68c98f4806f39b1a8a107ce7))
- **cli**: thread bump filter into writes, fix verbose JSON, signal align dry-run ([a53166f](https://github.com/rvben/upd/commit/a53166fa3a0818f56645e3cde71b49cb148182f0))
- **update**: add write-time bump gate, version bounds, and file safety ([092ccf3](https://github.com/rvben/upd/commit/092ccf366ba18402d498b00c7939f707869899c3))
- **schema**: correct audit/align output_fields and add arg enums ([543b02b](https://github.com/rvben/upd/commit/543b02bdcb9b78b3f262795403fece1998242d19))
- **config**: match [pin] package names case-insensitively ([1dd55c7](https://github.com/rvben/upd/commit/1dd55c7cce72b5c6596b0572f3a11f52ea4cb0e6))
- **audit**: never surface a Git commit SHA as the fixed version ([1e0d580](https://github.com/rvben/upd/commit/1e0d5800b44f102d25e425e23066aeb9234178fa))

## [0.2.2](https://github.com/rvben/upd/compare/v0.2.1...v0.2.2) - 2026-06-23

### Added

- **align**: honor ignore and exclude config in align ([d856f3b](https://github.com/rvben/upd/commit/d856f3b351d569ba8cba5e368e73fc3bbe08a7f4))
- **config**: add exclude key and case-insensitive ignore matching ([95d40f5](https://github.com/rvben/upd/commit/95d40f5f5547438625336d90f35c7ecdea55cd62))

## [0.2.1](https://github.com/rvben/upd/compare/v0.2.0...v0.2.1) - 2026-06-11

### Fixed

- correct five scripted-consumer defects in CLI contract ([936687d](https://github.com/rvben/upd/commit/936687da01d2af39b884415a9e0262a8197490d7))

## [0.2.0](https://github.com/rvben/upd/compare/v0.1.10...v0.2.0) - 2026-06-11

### Breaking Changes

- **audit**: give vulnerabilities_found its own exit code 6 as a declared outcome ([0037dc4](https://github.com/rvben/upd/commit/0037dc4e075f7d3cca7e51096fc11d07e1aa1cdb))

### Added

- **audit**: give vulnerabilities_found its own exit code 6 as a declared outcome ([0037dc4](https://github.com/rvben/upd/commit/0037dc4e075f7d3cca7e51096fc11d07e1aa1cdb))

## [0.1.10](https://github.com/rvben/upd/compare/v0.1.9...v0.1.10) - 2026-06-11

### Added

- **schema**: declare updates_available as an outcome, not an error kind ([4f55a02](https://github.com/rvben/upd/commit/4f55a02e3b80384f19199691302f96ba4deb9246))

## [0.1.9](https://github.com/rvben/upd/compare/v0.1.8...v0.1.9) - 2026-06-11

### Added

- **clispec**: implement clispec v0.2 compliance (24/24) ([1c477cc](https://github.com/rvben/upd/commit/1c477cc11252dbad4f6d46fa7f393dcb48fb170d))

## [0.1.8](https://github.com/rvben/upd/compare/v0.1.7...v0.1.8) - 2026-04-30

### Added

- **packaging**: add upd-cli shim binary so `uvx upd-cli` works directly ([17fc581](https://github.com/rvben/upd/commit/17fc581015d2a44dcaa16a547597f4bfd0013751))

## [0.1.7](https://github.com/rvben/upd/compare/v0.1.6...v0.1.7) - 2026-04-29

### Fixed

- **tls**: switch reqwest backend from rustls to native-tls ([dd8375d](https://github.com/rvben/upd/commit/dd8375de58dc8c024476dbec4d171a2af56f7ebc))

## [0.1.6](https://github.com/rvben/upd/compare/v0.1.5...v0.1.6) - 2026-04-29

### Added

- **http**: wire TLS init into networked subcommand entry points ([04f7b0d](https://github.com/rvben/upd/commit/04f7b0d6362f32ff2a6212386f310b481bfd7d56))
- **cli**: add --insecure global flag ([df1943f](https://github.com/rvben/upd/commit/df1943ff53369b0cc0b32401cbbedb1095f07230))
- **http**: attach TLS hint to send errors via wrap_send_err ([9b1fd2c](https://github.com/rvben/upd/commit/9b1fd2cef7e307a6d3328074a82353a772a5b44c))
- **http**: apply TLS options to ClientBuilder ([7d8f616](https://github.com/rvben/upd/commit/7d8f6161f5f7be31e829f89ba9aaeb332532229f))
- **http**: implement init() over pure helpers ([79556c6](https://github.com/rvben/upd/commit/79556c6d5a34cf5eda97e645b4d62c62ad706809))
- **http**: detect TLS trust failures in error chains ([e63be5d](https://github.com/rvben/upd/commit/e63be5d62cfa82f2a73f3e78e294c65868c53ba7))
- **http**: parse PEM CA bundle with multi-cert support ([07e3983](https://github.com/rvben/upd/commit/07e3983a9477dad042ea0f5b10ee8efa9382b384))
- **http**: resolve CA bundle path from env vars ([2bd42ec](https://github.com/rvben/upd/commit/2bd42ec7018094e1daf399af8fb2e7e288e9e206))
- **http**: scaffold TLS options module ([3f797cc](https://github.com/rvben/upd/commit/3f797cc658298b9b952e566b49d4998a4decfc64))

### Fixed

- **http**: propagate --insecure global flag to self-update ([88b397e](https://github.com/rvben/upd/commit/88b397ee4a169eab94b56247050e8b1814c8ccf3))
- **http**: defer TLS init past offline and no-op early returns ([41cfb40](https://github.com/rvben/upd/commit/41cfb40f2f72e6090fc0f083c13371c3a4269347))
- **http**: skip CA bundle resolution when --insecure is set ([8d73e27](https://github.com/rvben/upd/commit/8d73e27aadaa5ac488bbbf7f556476cf9bfaa0e6))

## [0.1.5](https://github.com/rvben/upd/compare/v0.1.4...v0.1.5) - 2026-04-28

### Added

- **audit**: include package names and HTTP body in OSV error diagnostics ([87b9aa8](https://github.com/rvben/upd/commit/87b9aa8d27545abf449461c3c3d096a661fa377f))

## [0.1.4](https://github.com/rvben/upd/compare/v0.1.3...v0.1.4) - 2026-04-28

### Added

- **discovery**: respect .gitignore for hidden ecosystem files and add --no-ignore ([bd44269](https://github.com/rvben/upd/commit/bd442692e4e7c5ab96e1163128ac8f274a771f30))

## [0.1.3](https://github.com/rvben/upd/compare/v0.1.2...v0.1.3) - 2026-04-25

### Added

- **lock**: scope lockfile regeneration to the packages upd actually changed ([6b6cfa6](https://github.com/rvben/upd/commit/6b6cfa6fe3e8e8d787e78c7afea24883ebe67833))
- **npm**: classify and rewrite comparator-range specs ([a60979a](https://github.com/rvben/upd/commit/a60979acd7edb7eb6adfac554a590412a6cf8271))

### Fixed

- **lock**: include config pins in targeted regenerate and update CLI help ([207fdf9](https://github.com/rvben/upd/commit/207fdf94af95c74865f828f258ec9cfa61d22085))
- **npm**: preserve upper bound when pinning comparator-range specs ([fb7c863](https://github.com/rvben/upd/commit/fb7c863de9f07201af310ab13a59696d17fcb766))
- **npm**: apply config policy and cooldown to comparator-range updates ([be095dd](https://github.com/rvben/upd/commit/be095dd30443dd547fb6913dae551cbd530cb019))
- **npm**: update comparator-range specs via constraint-aware resolution ([4481b8b](https://github.com/rvben/upd/commit/4481b8bad6a02c6f761cf489a547b5546099e871))
- **audit**: order fix versions numerically, not lexicographically ([069eb1d](https://github.com/rvben/upd/commit/069eb1dc8771640376957339e40ada7b60a82b0a))

## [0.1.2](https://github.com/rvben/upd/compare/v0.1.1...v0.1.2) - 2026-04-24

### Added

- **cache**: add optional versions field to CacheEntry for future list_versions caching ([1beb34d](https://github.com/rvben/upd/commit/1beb34dc030f160e3748dff9a63e71bfa1772043))
- **output**: report held-back and skipped-by-cooldown packages ([3d1a2ce](https://github.com/rvben/upd/commit/3d1a2cef2ae31c59a87b417b074e0d672b7256d2))
- **updater**: propagate cooldown policy to remaining updaters ([8e80f25](https://github.com/rvben/upd/commit/8e80f252339f022d90f8120694e529c68c3bcf90))
- **updater**: apply cooldown policy in requirements updater ([5d6cfd3](https://github.com/rvben/upd/commit/5d6cfd32bfe87df7af86453476a93e2945f009ff))
- **registry**: implement list_versions for GitHub releases ([5f6472b](https://github.com/rvben/upd/commit/5f6472b5d7c4394d59fbabfd4bd9a1d9b736a67a))
- **registry**: implement list_versions for RubyGems ([1a1dda3](https://github.com/rvben/upd/commit/1a1dda31d73e0f25d8a73e6438aed7c4daadc007))
- **registry**: implement list_versions for Go module proxy ([196fef6](https://github.com/rvben/upd/commit/196fef634b0ae3c53096222e8bbe3161d8b67a33))
- **registry**: implement list_versions for crates.io ([8869dec](https://github.com/rvben/upd/commit/8869dec1a69148b5b3db44cc3393a05aaa2b01fb))
- **registry**: implement list_versions for npm ([b23cd78](https://github.com/rvben/upd/commit/b23cd787e748dfc5404a8fd51981c67f858e1d5a))
- **registry**: implement list_versions for PyPI ([9aa342c](https://github.com/rvben/upd/commit/9aa342c5c11ae504024aed5aa2d8930c66b4a6df))
- **cli**: add --min-age flag for cooldown override ([b5bfb30](https://github.com/rvben/upd/commit/b5bfb304c39f6b8099aef3a066e2ef4ed17f606f))
- **config**: show cooldown policy in --show-config ([9486257](https://github.com/rvben/upd/commit/9486257b22456e55e9af23709089a574cce262be))
- **config**: add [cooldown] table with default and per-ecosystem overrides ([a9ff8e3](https://github.com/rvben/upd/commit/a9ff8e31050485056a9bb6e03f4d313df1262998))
- **cooldown**: implement select() selection algorithm ([8b588bb](https://github.com/rvben/upd/commit/8b588bb1b42d84d696a7a17d8e97141a223351a1))
- **cooldown**: add CooldownPolicy with precedence resolution ([ddba284](https://github.com/rvben/upd/commit/ddba284329dad87bf84cf566ecb487ef665408a1))
- **cooldown**: add parse_duration for release-age config ([a7e67e0](https://github.com/rvben/upd/commit/a7e67e035764e4d905ace1dc4092f41c27510a5c))
- **registry**: re-export VersionMeta from crate root ([b2cdd60](https://github.com/rvben/upd/commit/b2cdd6037c09110881f53db4992542e77596f6c3))
- **registry**: add VersionMeta and list_versions trait method ([09ddbf9](https://github.com/rvben/upd/commit/09ddbf9c2b8f0546feafeb642f27547bed1882da))

### Fixed

- **cooldown**: harden selection against real-world constraints and per-file policy ([a284ea4](https://github.com/rvben/upd/commit/a284ea497dcf3abf65fda2c7e7f6c0c03c3dd8e2))
- **updater**: pass Poetry constraint to cooldown selection ([a0383e9](https://github.com/rvben/upd/commit/a0383e9167b2ef05cc4583aa23c1035d32268750))

## [0.1.1](https://github.com/rvben/upd/compare/v0.1.0...v0.1.1) - 2026-04-22

### Added

- **version**: add TagVersion for N-segment git tag parsing ([5994c6b](https://github.com/rvben/upd/commit/5994c6b39e347ed6470ca2097c1d7ed0a10b767d))

### Fixed

- **align**: use TagVersion fallback in compare_semver ([1738ace](https://github.com/rvben/upd/commit/1738aceaa98e39bd5245864e6bb1a2658c147878))
- **registry**: resolve N-segment git tags in GitHub fallback ([552425d](https://github.com/rvben/upd/commit/552425de91519cfb0d280eebc22c7802304d6580))

## [0.1.0](https://github.com/rvben/upd/compare/v0.0.28...v0.1.0) - 2026-04-21

### Breaking Changes

- **cli**: rename --bump to --only-bump and add --max-bump ([eb63589](https://github.com/rvben/upd/commit/eb63589867bac483b5de313d413d7c8e22a00a5f))
- **cli**: lock CLI surface for 0.1.0 ([d7a3ea4](https://github.com/rvben/upd/commit/d7a3ea441836e266c9ca3c3b772026246ba07d2f))

### Added

- **audit**: add SARIF 2.1.0 output for audit results ([d6b0118](https://github.com/rvben/upd/commit/d6b01188862bef90550814269df21c32f1588a50))
- **audit**: cache OSV responses and add --offline mode ([5a3058b](https://github.com/rvben/upd/commit/5a3058b39d97c4a116eefde65265bdfe354d263d))
- **audit**: add --fix-audit to bump packages to minimum safe version ([5292ae2](https://github.com/rvben/upd/commit/5292ae264b8f076c6b170f5eba5788e9d7eb56da))
- **cli**: rename --bump to --only-bump and add --max-bump ([eb63589](https://github.com/rvben/upd/commit/eb63589867bac483b5de313d413d7c8e22a00a5f))
- **cli**: scope no-args to VCS root and require --apply to mutate ([fe99418](https://github.com/rvben/upd/commit/fe99418b4844fa6c6944644e47982518a3f8616b))
- **audit**: normalize severity labels and sort by severity ([940f25c](https://github.com/rvben/upd/commit/940f25c0286deb5bb72d59cd08bec5ec6a34577e))
- **cli**: route errors to stderr and add --quiet flag ([0cbc19c](https://github.com/rvben/upd/commit/0cbc19c30f0c98a2683434c2f6b6f9f1cb9be615))
- **cli**: add --package filter to restrict updates by name ([f7962c8](https://github.com/rvben/upd/commit/f7962c8b1333a2da2133aacdc89f6f8318d0eb4e))
- **config**: warn on unknown keys and add --show-config ([cab49c1](https://github.com/rvben/upd/commit/cab49c18eb0ff1fd19f1e579959dc9ca3a555617))
- **lock**: regenerate packages.lock.json and .terraform.lock.hcl ([87d8e4e](https://github.com/rvben/upd/commit/87d8e4e9f7ea4e13ad0a5d4e4244384eae48b779))
- **audit**: include .NET packages via OSV NuGet ecosystem ([caec69d](https://github.com/rvben/upd/commit/caec69de65ae61f0923e19f1ba264031cc512365))
- **cli**: add --format json for machine-readable output ([f9c867f](https://github.com/rvben/upd/commit/f9c867fc497ed53e6d6997bb84660b40d851469a))

### Fixed

- **cli**: reject unknown subcommands instead of silent no-op ([e28aea4](https://github.com/rvben/upd/commit/e28aea44b783190f002a3453a1fc21ceff23c882))
- **terraform**: handle registry.terraform.io prefixed sources ([6d90d11](https://github.com/rvben/upd/commit/6d90d1175ab25b35d81dfff791329d5da8b34d8d))
- **cli**: print revert tip in --help and post-run summary ([05cdd14](https://github.com/rvben/upd/commit/05cdd14a5de31fc0a9533f6d6454bb5cb5b8c6d4))
- **lockfile**: error on missing tool, skip when no lockfile exists ([f8cca78](https://github.com/rvben/upd/commit/f8cca785f8a365ee7240cc60236b92387253afdb))
- **cli**: accept comma-separated values for --lang ([c7f8b11](https://github.com/rvben/upd/commit/c7f8b11564b872270747f1cb88b2dbb988060bf3))
- **main**: exit 1 on --dry-run with pending updates ([eb3cadc](https://github.com/rvben/upd/commit/eb3cadc79f03f33f5a9ce5cc26ecec74c804b103))
- **audit**: exit 3 on vulnerabilities, add --no-fail ([28e8b75](https://github.com/rvben/upd/commit/28e8b75ad7b9ff15f33dfd56c5a8270e3dc1696b))
- **main**: exit 2 on errors, structure JSON error objects ([353e013](https://github.com/rvben/upd/commit/353e013988cb43bd66544246e1dca0a5132d4263))
- **version**: keep pre-releases on pre-release-pinned packages ([a95d2f8](https://github.com/rvben/upd/commit/a95d2f85c4143cc913266df774bda3fe35a0a4d3))
- **terraform**: keep ~> constraint when latest still satisfies ([e869e40](https://github.com/rvben/upd/commit/e869e40f99ca88cda873556cfdaff06c44b8de53))
- **audit**: include Go pseudoversion dependencies ([e051f06](https://github.com/rvben/upd/commit/e051f0621a88751059f83707bc415df359b15905))
- **interactive**: require TTY for --interactive mode ([ba0d0b2](https://github.com/rvben/upd/commit/ba0d0b2e2bb7d021ea557bf547bade3be5953379))
- **updater**: refuse to write version downgrades ([41bd7e6](https://github.com/rvben/upd/commit/41bd7e67d03d48cb2f948770abc7ee4979205f9e))
- **requirements**: skip update when current is not valid PEP 440 ([4e6f3ea](https://github.com/rvben/upd/commit/4e6f3ea755d974392915e3fe211b6e0f9e6c3121))
- **audit**: preserve package-name case for OSV queries ([8bde8b1](https://github.com/rvben/upd/commit/8bde8b1bc81aba56a43049d5fac46016195d7eac))
- **rubygems**: skip yanked versions when selecting latest ([2d48a0e](https://github.com/rvben/upd/commit/2d48a0ebcce2c576ca0169f661f27bd4a268a18c))

## [0.0.28](https://github.com/rvben/upd/compare/v0.0.27...v0.0.28) - 2026-04-17

### Added

- **updater**: recursive hidden-file discovery, precise line numbers, scoped npm ([5fcc5d8](https://github.com/rvben/upd/commit/5fcc5d818d349abd109ae7cac001972a6a9cadea))

### Fixed

- **package_json**: index dependencies when opening brace starts on its own line ([e40c3f1](https://github.com/rvben/upd/commit/e40c3f1bf736ef3ea0c565047d886ff7543d37c9))
- **update**: check mode exits 1 when only configured pins differ ([33a69f5](https://github.com/rvben/upd/commit/33a69f5a16ee03247a13c41bfabe1935d09bfa64))
- **updater**: classify configured pins as pins, not updates ([571a96b](https://github.com/rvben/upd/commit/571a96b9de72fe283c5114e594da72687a67efab))

## [0.0.27](https://github.com/rvben/upd/compare/v0.0.26...v0.0.27) - 2026-04-15

### Fixed

- **align**: use pep440_rs for Python stable-version check ([7f132b3](https://github.com/rvben/upd/commit/7f132b351cdd9225a31df96d2a421c8c42926987))
- **version**: use PEP 440 release segments for precision matching ([fff041d](https://github.com/rvben/upd/commit/fff041d2d2e9508f117012a6bfc857ee57e5cd20))

## [0.0.26](https://github.com/rvben/upd/compare/v0.0.25...v0.0.26) - 2026-04-15

### Fixed

- **pypi**: rewrite HTML Simple API parser to handle multi-line anchor tags ([f9c937b](https://github.com/rvben/upd/commit/f9c937be297112e0556cae205f8c0f3ce54997f4))

## [0.0.25](https://github.com/rvben/upd/compare/v0.0.24...v0.0.25) - 2026-04-15

### Fixed

- **pypi**: handle string-valued yanked field in PEP 691 JSON Simple API ([b17034b](https://github.com/rvben/upd/commit/b17034b540f6a5b62e446131c6e87f43695bbd9b))

## [0.0.24] - 2026-03-23

### Added

- **NuGet/.NET support**: Update `PackageReference` and `PackageVersion` elements in `.csproj` and `Directory.Packages.props` files via the NuGet v3 API
- **Gemfile.lock regeneration**: `--lock` flag now supports Ruby projects (runs `bundle install`)

## [0.0.23] - 2026-03-23

### Added

- **Pre-commit support**: Update hook versions in `.pre-commit-config.yaml` via GitHub releases
- **Ruby Gemfile support**: Update gem versions with RubyGems registry and pessimistic constraint (`~>`) support
- **Mise/asdf support**: Update tool versions in `.mise.toml` and `.tool-versions` for 24+ mapped dev tools
- **Terraform/OpenTofu support**: Update provider and module versions in `.tf` files via the Terraform Registry API

### Fixed

- All updaters now use safe HashMap lookups (no panics on edge cases)
- Version replacement no longer clobbers inline comments
- Duplicate registry lookups deduplicated across all updaters

## [0.0.22] - 2026-03-23

### Added

- **Pre-commit support**: Update hook versions in `.pre-commit-config.yaml`
  - Reuses GitHub releases API for version lookups
  - Skips local, meta, and non-GitHub repos
  - Filter with `--lang pre-commit`
- **Ruby Gemfile support**: Update gem versions in `Gemfile`
  - New RubyGems registry with pessimistic constraint (`~>`) support
  - Preserves version operators (`~>`, `>=`, exact)
  - Filter with `--lang ruby`
- **Mise/asdf support**: Update tool versions in `.mise.toml` and `.tool-versions`
  - Maps 24+ common dev tools to GitHub releases (node, python, go, rust, zig, deno, bun, uv, ruff, etc.)
  - Skips `latest` and `cargo:*` entries
  - Filter with `--lang mise`

### Fixed

- All updaters now use safe HashMap lookups (no panics on edge cases)
- Version replacement no longer clobbers inline comments
- Duplicate registry lookups deduplicated across all updaters

## [0.0.21] - 2026-03-23

### Added

- **GitHub Actions support**: Update action version references in `.github/workflows/*.yml` files
  - Preserves version precision (`@v4` stays major-only, `@v4.1.0` stays exact)
  - Skips SHA-pinned actions, branch refs, local actions, and Docker references
  - Authentication via `GITHUB_TOKEN` or `GH_TOKEN` for higher rate limits
  - Filter with `--lang actions`, works with all existing flags

### Fixed

- Rate limit and access denied errors now include hints about setting authentication tokens
- Fixed potential panic in align command for path-based file types

## [0.0.20] - 2025-12-19

### Fixed

- **PyPI registry URL format**: Corrected default PyPI base URL from `https://pypi.org/pypi` to `https://pypi.org`
  - Fixed Simple API URL construction: now correctly uses `https://pypi.org/simple/{package}/` instead of malformed `https://pypi.org/pypi/simple/{package}/`
  - Fixed "Package exists but has no suitable versions" errors for valid packages
  - Resolves CloudFlare challenge page responses that prevented package lookups
  - Particularly affects packages in PEP 735 dependency-groups sections

## [0.0.19] - 2025-12-19

### Fixed

- **Improved error messages for common failures**:
  - HTTP client creation failures now explain TLS/SSL configuration issues
  - HTTP errors categorized by status code (401, 403, 404, 429, 5xx)
  - Registry-specific credential hints for authentication errors (PyPI, npm, crates.io, Go)
  - TOML parsing errors now include file path and line numbers
  - "Package not found" (404) distinguished from "no versions available" (yanked/pre-release only)
  - Config file errors (`--config` flag) now show detailed messages instead of silent failure

## [0.0.18] - 2025-12-18

### Added

- **Configuration file support** (`.updrc.toml`, `upd.toml`, `.updrc`)
  - `ignore`: List of packages to skip during updates
  - `pin`: Map of packages to pinned versions (bypasses registry lookup)
  - Config file discovery walks up directory tree to find project root config
  - Use `--config` flag to specify a custom config file path
- **Enhanced private registry authentication**:
  - PyPI: Read `pip.conf` / `pip.ini` for `index-url` and `extra-index-url`
  - npm: Support for scoped registries in `.npmrc` (`@scope:registry=...`)
  - Cargo: Read `~/.cargo/config.toml` for custom registry URLs
  - Go: Support `GOPRIVATE`, `GONOPROXY`, `GONOSUMDB` environment variables

### Changed

- Verbose output now shows ignored and pinned packages
- Summary output shows counts of pinned and ignored packages

## [0.0.17] - 2025-12-17

### Added

- Pre-commit hook support via `.pre-commit-hooks.yaml`
  - `upd-check`: Fail if any dependencies are outdated
  - `upd-check-major`: Fail only on major (breaking) updates
- Lockfile regeneration with `--lock` flag:
  - `Cargo.lock` via `cargo generate-lockfile`
  - `go.sum` via `go mod tidy`
  - `bun.lockb` via `bun install`
  - `package-lock.json` via `npm install`
  - `poetry.lock` via `poetry lock`

## [0.0.16] - 2025-12-17

### Added

- Parallel file processing for faster updates across multiple files
- `--lock` flag to regenerate lockfiles after updating dependencies

### Fixed

- CLI description now mentions Rust and Go ecosystems

## [0.0.15] - 2025-12-17

### Added

- Private registry compatibility improvements for enterprise PyPI servers
- Better handling of non-standard Simple API responses

## [0.0.14] - 2025-12-17

### Fixed

- Skip yanked packages when fetching versions from Simple API responses
- Prevents updates to withdrawn/yanked package versions

## [0.0.13] - 2025-12-17

### Added

- Simple API fallback for private PyPI servers that don't support JSON API
- Automatic detection and parsing of HTML Simple API responses

## [0.0.12] - 2025-12-17

### Fixed

- Normalize Simple API URLs to JSON API format for consistent handling
- Better URL handling for various private PyPI server configurations

## [0.0.11] - 2025-12-17

### Added

- `UV_EXTRA_INDEX_URL` and `PIP_EXTRA_INDEX_URL` environment variable support
- Query multiple package indexes when primary index doesn't have the package

## [0.0.10] - 2025-12-17

### Added

- `audit` subcommand for security vulnerability scanning via OSV (Open Source Vulnerabilities) API
  - Scans all dependency files for known vulnerabilities
  - Supports all ecosystems: PyPI, npm, crates.io, Go
  - Shows CVSS severity scores, descriptions, and fixed versions
  - Batch queries for efficiency (up to 1000 packages per request)
  - Parallel fetching of vulnerability details for performance
  - Use `--check` flag for CI integration (exit 1 if vulnerabilities found)
  - Use `--lang` to filter by ecosystem

## [0.0.9] - 2025-12-11

### Added

- Private repository authentication support for all registries:
  - PyPI: Basic Auth via environment variables, `~/.netrc`, or inline URL credentials
  - npm: Bearer token via `NPM_TOKEN`, `NODE_AUTH_TOKEN`, or `.npmrc`
  - Cargo: Token via `CARGO_REGISTRY_TOKEN` or `~/.cargo/credentials.toml`
  - Go: Basic Auth via `GOPROXY_USERNAME`/`GOPROXY_PASSWORD` or `~/.netrc`
- Inline index URL support in `requirements.txt` (`--index-url`, `-i`)

### Fixed

- Upper-bound-only constraints like `django<6` are now skipped (not incorrectly narrowed)
- Constraints with upper bounds now preserve the upper bound during updates
  - `django>=4.0,<6` → `django>=5.2,<6` (previously dropped the `<6`)

## [0.0.8] - 2025-12-10

### Added

- `--check` / `-c` flag for CI integration (exit code 1 if updates available)
- Interactive mode (`-i`) for approving updates one by one

## [0.0.7] - 2025-12-10

### Added

- `align` subcommand to align package versions across multiple files in a monorepo

## [0.0.6] - 2025-12-09

### Added

- `--lang` / `-l` flag to filter updates by language/ecosystem
- Update type filters: `--major`, `--minor`, `--patch`

## [0.0.5] - 2025-12-09

### Added

- `--full-precision` flag to output full version numbers instead of matching original precision
- Clickable `file:line:` output format for update messages (recognized by VS Code, iTerm2, and modern terminals)
- Support for Rust `Cargo.toml` dependencies
- Support for Go `go.mod` dependencies
- HTTP retry logic with exponential backoff for transient network errors

### Changed

- Version precision now preserved by default (e.g., `flask>=2.0` stays `2.x` format, not `2.x.y`)
- Removed unused `--verify` flag from CLI

### Fixed

- Output now includes line numbers for each updated dependency

### Testing

- Comprehensive test coverage for all updaters (requirements.txt, pyproject.toml, package.json, Cargo.toml, go.mod)
- Integration tests with MockRegistry for offline testing
- Tests for HTTP retry logic, CLI argument parsing, version classification

## [0.0.4] - 2025-12-08

### Fixed

- Use rustls-tls instead of native-tls for better cross-compilation support
- Update to Rust 1.91.1

## [0.0.3] - 2025-12-08

### Fixed

- CI workflow improvements for cross-platform builds

## [0.0.2] - 2025-12-08

### Added

- Support for Poetry-style `[tool.poetry.dependencies]` in pyproject.toml
- Pre-release version handling (packages with alpha/beta versions update to newer pre-releases)

## [0.0.1] - 2025-12-08

### Added

- Initial release of `upd` - a fast dependency updater written in Rust
- Support for Python dependency files:
  - `requirements.txt` and `requirements-*.txt` patterns
  - `requirements.in` and `requirements-*.in` patterns
  - `pyproject.toml` with `[project.dependencies]` and `[project.optional-dependencies]`
- Support for Node.js dependency files:
  - `package.json` with `dependencies` and `devDependencies`
- Version constraint handling:
  - Respects upper bounds (e.g., `>=2.0,<3` won't update to v3.x)
  - PEP 440 version specifier support for Python
  - Semver range support for npm packages
- Major version bump warnings with `(MAJOR)` indicator
- Pre-release version filtering (excludes alpha, beta, rc versions)
- Dry-run mode (`-n`) to preview changes without modifying files
- Format-preserving updates using `toml_edit` for pyproject.toml
- Gitignore-aware file discovery (respects `.gitignore` patterns)
- Version caching for faster subsequent runs
- Colored terminal output with `--no-color` option
- Self-update command (`upd self-update`)
- Cache management (`upd clean-cache`)

### Performance

- Async HTTP requests with `reqwest`
- Concurrent dependency lookups
- Release binary with LTO optimization
