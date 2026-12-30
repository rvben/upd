//! Blood dependency updating: the `deps`/`test_deps` of `package.blood`.
//!
//! A Blood package declares its dependencies as `Dep { name, source }`
//! entries in its `package.blood` manifest (see Blood's `packages` guide).
//! Only one source kind names a release `upd` can move:
//!
//! * `.Git { url, tag: "v1.2.3", path? }` pins a Git tag. The tag moves to
//!   the newest stable tag of the same repository, resolved through the
//!   GitHub releases registry the caller passes to [`Updater::update`] -
//!   the same client every other GitHub-backed ecosystem uses, so tokens,
//!   caching and cooldown publish dates apply unchanged.
//! * `.Git { url, rev: "<commit>" }` and `.Git { url, branch: "<name>" }`
//!   pin a commit or a movable ref rather than a release. They are parsed
//!   (so alignment sees them as not bumpable) and reported as not examined,
//!   never rewritten: a `rev` is often chosen deliberately to match a
//!   compiler commit, and guessing the release it belongs to would move it
//!   somewhere its author did not put it.
//! * `.Blood` fetches at the running compiler's own `vX.Y.Z` tag, so it has
//!   no independent version to move; `.Path` and a bare `Dep { name }` name
//!   workspace folders. Both are local, and parsing skips them entirely.
//!
//! The manifest is Blood-syntax text, not TOML or JSON, so the read path is
//! a small single-pass scanner: it finds each `Dep { ... }` block with
//! string- and comment-aware brace matching, then reads the string fields
//! at the block's top level. The write path replaces only the bytes inside
//! the tag string's quotes, so comments, `caps`, ordering and every other
//! byte of the file survive unchanged. `package.lock` is never hand-edited:
//! `upd --lock` refreshes it with `blood pkg lock` (see [`crate::lockfile`]).

use super::{
    FileType, Lang, ParsedDependency, SkipStatus, SkippedUpdate, UpdateOptions, UpdateResult,
    Updater, downgrade_warning, read_file_safe, write_file_atomic,
};
use crate::align::compare_versions;
use crate::registry::Registry;
use crate::version::{is_prerelease_semver, written_version};
use anyhow::Result;
use futures::future::join_all;
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;

/// Updater for the `Dep` entries of a `package.blood` manifest.
///
/// Resolves through the registry the caller passes to [`Updater::update`]
/// (the GitHub releases registry in the binary), keyed by the `owner/repo`
/// read out of each dep's git URL, the way
/// [`crate::updater::MiseUpdater`] routes an entry to the registry that
/// owns it.
#[derive(Debug, Default)]
pub struct BloodUpdater;

/// What a `.Git` source pins its dependency to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GitPin {
    /// `tag: "v1.2.3"` - a release, and the only pin `upd` moves.
    Tag(String),
    /// `rev: "<commit>"` - an exact commit, moved by hand.
    Rev(String),
    /// `branch: "<name>"` - a movable ref naming no release at all.
    Branch(String),
}

/// One `.Git`-sourced `Dep` entry, with the byte range of its tag value
/// inside the manifest (the quotes excluded) for the rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BloodDep {
    name: String,
    url: String,
    pin: GitPin,
    /// Byte range of the tag inside its quotes; `None` unless the pin is a
    /// tag, which is the only pin that is ever rewritten.
    tag_range: Option<Range<usize>>,
    /// 1-indexed line of the pinned value.
    line_number: usize,
}

impl BloodDep {
    /// The version a report or a `ParsedDependency` shows for this dep.
    fn pinned(&self) -> &str {
        match &self.pin {
            GitPin::Tag(tag) | GitPin::Rev(tag) | GitPin::Branch(tag) => tag,
        }
    }

    /// Whether this dep names a release an update may move.
    fn is_bumpable(&self) -> bool {
        matches!(self.pin, GitPin::Tag(_))
    }
}

/// The byte index just past the string starting at `start` (the opening
/// quote), or the end of input for an unterminated string. Backslash
/// escapes the next byte, which is all Blood's string syntax needs here.
fn string_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// The byte index of the next newline at or after `start`, or the end of
/// input: where a `//` comment runs to.
fn comment_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

/// Skip whitespace and `//` comments, returning the next significant byte.
fn skip_trivia(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i = comment_end(bytes, i);
        } else {
            break;
        }
    }
    i
}

/// Read workspace membership with the same comment and string rules as
/// package manifests. A partial member list cannot determine lock ownership.
pub(crate) fn blood_workspace_members(text: &str) -> Result<Option<Vec<String>>> {
    let bytes = text.as_bytes();
    let mut i = skip_trivia(bytes, 0);
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i = string_end(bytes, i);
        } else if word_at(bytes, i, "members")
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            i = skip_trivia(bytes, i + "members".len());
            anyhow::ensure!(bytes.get(i) == Some(&b':'), "expected ':' after members");
            i = skip_trivia(bytes, i + 1);
            anyhow::ensure!(bytes.get(i) == Some(&b'['), "expected a members list");
            let mut members = Vec::new();
            i += 1;
            loop {
                i = skip_trivia(bytes, i);
                match bytes.get(i) {
                    Some(b']') => return Ok(Some(members)),
                    Some(b',') => i += 1,
                    Some(b'"') => {
                        let (member, range) = read_string(text, i);
                        members.push(member);
                        i = range.end + 1;
                    }
                    _ => anyhow::bail!("expected a member path or ']'"),
                }
            }
        } else {
            i += 1;
        }
        i = skip_trivia(bytes, i);
    }
    Ok(None)
}

/// The closing-brace index matching the `{` at `open`, counted outside
/// strings and comments, or `None` when the braces never balance.
fn matching_brace(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = string_end(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'/') => i = comment_end(bytes, i),
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Whether `bytes[i]` opens the identifier `word` as a whole word, so
/// `Dep` does not match inside `Deploy` or `someDep`.
fn word_at(bytes: &[u8], i: usize, word: &str) -> bool {
    let word = word.as_bytes();
    bytes[i..].starts_with(word)
        && bytes
            .get(i + word.len())
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
}

/// Read the string starting at `quote` (its opening quote), returning the
/// unescaped value and the byte range of the raw contents inside the
/// quotes.
fn read_string(content: &str, quote: usize) -> (String, Range<usize>) {
    let bytes = content.as_bytes();
    let end = string_end(bytes, quote);
    let inner_end = if end > quote + 1 && bytes[end - 1] == b'"' {
        end - 1
    } else {
        end
    };
    let raw = &content[quote + 1..inner_end];
    let mut value = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => value.push('\n'),
                Some('t') => value.push('\t'),
                Some(other) => value.push(other),
                None => value.push('\\'),
            }
        } else {
            value.push(c);
        }
    }
    (value, quote + 1..inner_end)
}

/// The top-level `field: "value"` string fields of the block between
/// `open` and `close` (its braces), as field name to (value, raw range).
///
/// Nested blocks' fields are not top level: a `caps:` list or a nested
/// literal never leaks its strings into the `Dep`'s own fields. Scanning
/// is string- and comment-aware so a field name inside a comment or a
/// string value is not read as a field.
fn string_fields(
    content: &str,
    open: usize,
    close: usize,
) -> HashMap<String, (String, Range<usize>)> {
    let bytes = content.as_bytes();
    let mut fields = HashMap::new();
    let mut depth = 0usize;
    let mut i = open + 1;
    while i < close {
        match bytes[i] {
            b'"' => i = string_end(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'/') => i = comment_end(bytes, i),
            b'{' | b'[' | b'(' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' | b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b if depth == 0 && (b.is_ascii_alphabetic() || b == b'_') => {
                let start = i;
                while i < close && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let field = &content[start..i];
                let colon = skip_trivia(bytes, i);
                if bytes.get(colon) == Some(&b':') {
                    let value_at = skip_trivia(bytes, colon + 1);
                    if bytes.get(value_at) == Some(&b'"') {
                        fields.insert(field.to_string(), read_string(content, value_at));
                    }
                }
            }
            _ => i += 1,
        }
    }
    fields
}

/// The `{ ... }` block a `.Git` (or any `.Name`) source opens at or after
/// `from`, as `(open, close)` brace indexes.
fn source_block(content: &str, from: usize, to: usize, name: &str) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let mut i = from;
    while i < to {
        match bytes[i] {
            b'"' => i = string_end(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'/') => i = comment_end(bytes, i),
            b'.' if word_at(bytes, i + 1, name) => {
                let open = skip_trivia(bytes, i + 1 + name.len());
                if bytes.get(open) == Some(&b'{') {
                    return matching_brace(bytes, open)
                        .filter(|close| *close <= to)
                        .map(|close| (open, close));
                }
                return None;
            }
            _ => i += 1,
        }
    }
    None
}

/// The 1-indexed line of byte offset `at`, against a precomputed index of
/// line-start offsets (built once per file, so resolving every dep's line
/// stays logarithmic instead of rescanning for each one).
fn line_of(line_starts: &[usize], at: usize) -> usize {
    line_starts.partition_point(|start| *start <= at)
}

/// Every `.Git`-sourced `Dep` in `content`, in file order.
///
/// One pass over the bytes: string- and comment-aware brace matching finds
/// each `Dep { ... }` block, `string_fields` reads its top-level strings,
/// and a nested `.Git { ... }` block supplies the URL and pin. Deps with
/// any other source (`.Blood`, `.Path`, or none - a workspace member) name
/// nothing a registry could answer for and are passed over.
fn scan(content: &str) -> Vec<BloodDep> {
    let bytes = content.as_bytes();
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(
            bytes
                .iter()
                .enumerate()
                .filter_map(|(i, b)| (*b == b'\n').then_some(i + 1)),
        )
        .collect();

    let mut deps = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = string_end(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'/') => i = comment_end(bytes, i),
            b'D' if word_at(bytes, i, "Dep")
                && bytes
                    .get(i.wrapping_sub(1))
                    .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_' && *b != b'.') =>
            {
                let open = skip_trivia(bytes, i + 3);
                let Some(close) = bytes
                    .get(open)
                    .filter(|b| **b == b'{')
                    .and_then(|_| matching_brace(bytes, open))
                else {
                    i += 3;
                    continue;
                };
                if let Some(dep) = dep_in_block(content, open, close, &line_starts) {
                    deps.push(dep);
                }
                i = close + 1;
            }
            _ => i += 1,
        }
    }
    deps
}

/// The `.Git` dep a `Dep { ... }` block declares, if it declares one with
/// a name and a URL.
fn dep_in_block(
    content: &str,
    open: usize,
    close: usize,
    line_starts: &[usize],
) -> Option<BloodDep> {
    let fields = string_fields(content, open, close);
    let name = fields.get("name")?.0.clone();
    let (git_open, git_close) = source_block(content, open + 1, close, "Git")?;
    let git = string_fields(content, git_open, git_close);
    let url = git.get("url")?.0.clone();

    // A `.Git` source pins by exactly one of tag, rev or branch. More than
    // one is a manifest Blood itself refuses, and on input `upd` cannot
    // fully read the safe answer is the pin it never rewrites.
    let pins: Vec<(&str, &(String, Range<usize>))> = ["tag", "rev", "branch"]
        .into_iter()
        .filter_map(|kind| git.get(kind).map(|value| (kind, value)))
        .collect();
    let (pin, tag_range, range) = if pins.len() == 1 {
        let (kind, (value, range)) = pins.first()?;
        match *kind {
            "tag" => (
                GitPin::Tag(value.clone()),
                Some(range.clone()),
                range.clone(),
            ),
            "rev" => (GitPin::Rev(value.clone()), None, range.clone()),
            _ => (GitPin::Branch(value.clone()), None, range.clone()),
        }
    } else {
        // Several pins at once: the manifest is refused by Blood itself,
        // and the answer here is whichever non-tag pin it carries - the
        // pin `upd` never rewrites - reported with its own value.
        let preferred = ["rev", "branch", "tag"]
            .into_iter()
            .find_map(|kind| git.get(kind).map(|value| (kind, value)));
        let (kind, (value, range)) = preferred?;
        match kind {
            "rev" => (GitPin::Rev(value.clone()), None, range.clone()),
            _ => (GitPin::Branch(value.clone()), None, range.clone()),
        }
    };

    Some(BloodDep {
        name,
        url,
        pin,
        tag_range,
        line_number: line_of(line_starts, range.start),
    })
}

/// The `owner/repo` a git URL resolves through on GitHub, or `None` when
/// the URL is not a github.com one `upd` can ask about.
///
/// Accepts the spellings Blood manifests carry - `https://github.com/`
/// with or without a `.git` suffix, `ssh://git@github.com/`, and the
/// scp-like `git@github.com:owner/repo` - and nothing else: a dep on any
/// other host is reported as not examined rather than resolved through a
/// registry that does not own it.
fn github_repo(url: &str) -> Option<String> {
    let path = if let Some(rest) = url.strip_prefix("git@github.com:") {
        rest
    } else if let Some(rest) = url.split("://").nth(1) {
        let (authority, path) = rest.split_once('/')?;
        let host = authority
            .rsplit('@')
            .next()
            .unwrap_or(authority)
            .split(':')
            .next()
            .unwrap_or(authority);
        if host != "github.com" {
            return None;
        }
        path
    } else {
        url.strip_prefix("github.com/")?
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    let owner = segments.next()?;
    let repo = segments.next()?;
    let valid = |s: &str| {
        !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (valid(owner) && valid(repo)).then(|| format!("{owner}/{repo}"))
}

impl BloodUpdater {
    pub fn new() -> Self {
        Self
    }

    /// An updater that can read a file but not resolve anything in it, for
    /// callers that only ever call `parse_dependencies` - the pattern
    /// [`crate::updater::DenoUpdater::new_parse_only`] follows for the same
    /// reason.
    pub fn new_parse_only() -> Self {
        Self
    }

    /// Rewrite one dep's tag in `content` - the dep named `name`, pinned
    /// at `old_version` (and on `line_number` when given) - returning the
    /// new text, or `None` when no such dep is found.
    ///
    /// The interactive apply path writes through this so an approved
    /// update lands by the same byte-range rule the batch update uses,
    /// never by a text search that could reach a look-alike tag elsewhere
    /// in the file.
    pub fn apply_tag_update(
        content: &str,
        name: &str,
        old_version: &str,
        new_version: &str,
        line_number: Option<usize>,
    ) -> Option<String> {
        let dep = scan(content).into_iter().find(|dep| {
            dep.name == name
                && dep.pinned() == old_version
                && line_number.is_none_or(|line| dep.line_number == line)
        })?;
        let range = dep.tag_range?;
        let mut updated = String::with_capacity(content.len() + new_version.len());
        updated.push_str(&content[..range.start]);
        updated.push_str(new_version);
        updated.push_str(&content[range.end..]);
        Some(updated)
    }

    fn parse_content(&self, content: &str) -> Vec<ParsedDependency> {
        scan(content)
            .into_iter()
            .map(|dep| {
                let mut parsed =
                    ParsedDependency::new(dep.name.clone(), dep.pinned(), Some(dep.line_number))
                        .with_bumpable(dep.is_bumpable());
                parsed.github_repo = github_repo(&dep.url).map(|repo| repo.to_ascii_lowercase());
                parsed
            })
            .collect()
    }
}

/// One tag dep whose latest release still has to be resolved, with the
/// registry name (`owner/repo`) the lookup is made under.
struct TagCheck {
    dep: BloodDep,
    repo: String,
    include_prereleases: bool,
}

#[async_trait::async_trait]
impl Updater for BloodUpdater {
    /// The registry the caller passes answers every lookup, under the
    /// `owner/repo` each dep's URL names - the GitHub releases registry in
    /// the binary, a mock in tests. One request per distinct repository
    /// however many deps (and `path:` subfolders) name it, fetched in
    /// parallel; the pass over the file itself is the single scan above.
    async fn update(
        &self,
        path: &Path,
        registry: &dyn Registry,
        options: UpdateOptions,
    ) -> Result<UpdateResult> {
        let content = read_file_safe(path)?;
        let mut result = UpdateResult::default();

        let mut checks: Vec<TagCheck> = Vec::new();
        // Check index to `[pin]` version, for entries resolved without a
        // registry lookup like every other updater's pins.
        let mut pinned: HashMap<usize, String> = HashMap::new();

        for dep in scan(&content) {
            // An entry the caller excluded is not reported at all: they said
            // not to look at it, so upd not having looked is not news.
            if options.is_package_filtered_out(&dep.name) {
                continue;
            }
            if options.should_ignore(&dep.name) {
                result.ignored.push((
                    dep.name.clone(),
                    dep.pinned().to_string(),
                    Some(dep.line_number),
                ));
                continue;
            }

            let GitPin::Tag(current) = &dep.pin else {
                // A commit or branch pin names no release to compare
                // against. Naming it keeps an unchecked pin out of the
                // up-to-date count, the way MiseUpdater reports entries it
                // cannot resolve.
                let (reason, message) = match &dep.pin {
                    GitPin::Rev(rev) => (
                        "rev-pinned",
                        format!(
                            "{} is pinned to commit {}; upd only moves tag pins",
                            dep.name, rev
                        ),
                    ),
                    GitPin::Branch(branch) => (
                        "branch-pinned",
                        format!(
                            "{} tracks branch {}; a branch names no release to move to",
                            dep.name, branch
                        ),
                    ),
                    GitPin::Tag(_) => unreachable!("handled by the else branch"),
                };
                result.skipped.push(SkippedUpdate {
                    package: dep.name.clone(),
                    current: dep.pinned().to_string(),
                    status: SkipStatus::NotExamined,
                    reason,
                    message,
                    line_number: Some(dep.line_number),
                });
                continue;
            };

            let Some(repo) = github_repo(&dep.url) else {
                result.skipped.push(SkippedUpdate {
                    package: dep.name.clone(),
                    current: current.clone(),
                    status: SkipStatus::NotExamined,
                    reason: "non-github-source",
                    message: format!(
                        "{} comes from {}; upd resolves git tag pins through github.com",
                        dep.name, dep.url
                    ),
                    line_number: Some(dep.line_number),
                });
                continue;
            };

            if let Some(pin) = options.get_pinned_version(&dep.name) {
                pinned.insert(checks.len(), pin.to_string());
            }
            checks.push(TagCheck {
                include_prereleases: is_prerelease_semver(
                    current.strip_prefix('v').unwrap_or(current),
                ),
                dep,
                repo,
            });
        }

        // One lookup per distinct (repository, prerelease track), however
        // many deps name it - a workspace pinning seven subfolders of one
        // repo asks once. Pinned checks ask nothing.
        let mut lookups: Vec<(String, bool)> = Vec::new();
        for (idx, check) in checks.iter().enumerate() {
            if pinned.contains_key(&idx) {
                continue;
            }
            let key = (check.repo.clone(), check.include_prereleases);
            if !lookups.contains(&key) {
                lookups.push(key);
            }
        }
        let version_results = join_all(lookups.iter().map(|(repo, prereleases)| async move {
            if *prereleases {
                registry
                    .get_latest_version_including_prereleases(repo)
                    .await
            } else {
                registry.get_latest_version(repo).await
            }
        }))
        .await;
        let latest_by_lookup: HashMap<(String, bool), Result<String, String>> = lookups
            .into_iter()
            .zip(version_results)
            .map(|((repo, pre), resolved)| ((repo, pre), resolved.map_err(|e| e.to_string())))
            .collect();

        // Byte-range edits, applied back to front below so each range
        // still addresses the original text.
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();

        for (idx, check) in checks.iter().enumerate() {
            let dep = &check.dep;
            let GitPin::Tag(current) = &dep.pin else {
                unreachable!("only tag deps reach a check")
            };
            let range = dep.tag_range.clone().expect("a tag dep carries its range");
            let line = Some(dep.line_number);

            let pinned_version = pinned.get(&idx).cloned();
            let (latest, is_pinned) = match &pinned_version {
                Some(pin) => (pin.clone(), true),
                None => {
                    let key = (check.repo.clone(), check.include_prereleases);
                    match latest_by_lookup.get(&key) {
                        Some(Ok(latest)) => (latest.clone(), false),
                        Some(Err(e)) => {
                            result.errors.push(format!("{}: {}", dep.name, e));
                            continue;
                        }
                        None => continue,
                    }
                }
            };

            // Cooldown applies to registry resolutions only; a configured
            // pin is the caller's explicit instruction.
            let (latest, held_back) = if is_pinned {
                (latest, None)
            } else {
                let (outcome, note) = super::apply_cooldown(
                    registry,
                    &check.repo,
                    current,
                    &latest,
                    None,
                    check.include_prereleases,
                    &options,
                )
                .await;
                if let Some(note) = note {
                    options.note_cooldown_unavailable(&note);
                }
                match outcome {
                    super::CooldownOutcome::Unchanged(v) => (v, None),
                    super::CooldownOutcome::HeldBack {
                        chosen,
                        skipped_version,
                        skipped_published_at,
                    } => (chosen, Some((skipped_version, skipped_published_at))),
                    super::CooldownOutcome::LookupFailed { error } => {
                        result.errors.push(error);
                        continue;
                    }
                    super::CooldownOutcome::Skipped {
                        skipped_version,
                        skipped_published_at,
                    } => {
                        result.skipped_by_cooldown.push((
                            dep.name.clone(),
                            current.clone(),
                            skipped_version,
                            skipped_published_at,
                        ));
                        continue;
                    }
                }
            };

            let new_version = written_version(
                FileType::PackageBlood,
                current,
                &latest,
                options.full_precision,
            );
            if new_version == *current {
                result.unchanged += 1;
                continue;
            }

            if is_pinned {
                if result.hold_strict_pin(&options, &dep.name, current, &new_version, line) {
                    continue;
                }
                edits.push((range, new_version.clone()));
                result
                    .pinned
                    .push((dep.name.clone(), current.clone(), new_version, line));
                continue;
            }

            // Refuse to write a downgrade: a stale or misread registry
            // answer must not move a manifest backwards.
            if compare_versions(&new_version, current, Lang::Blood) != std::cmp::Ordering::Greater {
                result
                    .warnings
                    .push(downgrade_warning(&dep.name, &new_version, current));
                result.unchanged += 1;
                continue;
            }
            if !options.allows_bump_for(Lang::Blood, current, &new_version) {
                // Bump level exceeds the --only-bump/--max-bump ceiling.
                result.record_capped(&dep.name, current, &new_version, line);
                continue;
            }

            edits.push((range, new_version.clone()));
            result
                .updated
                .push((dep.name.clone(), current.clone(), new_version.clone(), line));
            if let Some((skipped_version, skipped_published_at)) = held_back {
                result.held_back.push((
                    dep.name.clone(),
                    current.clone(),
                    new_version,
                    skipped_version,
                    skipped_published_at,
                ));
            }
        }

        if !edits.is_empty() && !options.dry_run {
            edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
            let mut new_content = content.clone();
            for (range, replacement) in edits {
                new_content.replace_range(range, &replacement);
            }
            write_file_atomic(path, &new_content)?;
        }

        Ok(result)
    }

    fn handles(&self, file_type: FileType) -> bool {
        file_type == FileType::PackageBlood
    }

    fn parse_dependencies(&self, path: &Path) -> Result<Vec<ParsedDependency>> {
        let content = read_file_safe(path)?;
        Ok(self.parse_content(&content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::UpdConfig;
    use crate::registry::MockRegistry;
    use std::fs;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn parse(content: &str) -> Vec<ParsedDependency> {
        BloodUpdater::new_parse_only().parse_content(content)
    }

    /// Write `content` as a `package.blood` in a scratch dir, run one
    /// update against `registry`, and hand back the result, the file's
    /// bytes afterwards and the dir keeping it alive.
    async fn update_with(
        content: &str,
        registry: MockRegistry,
        options: UpdateOptions,
    ) -> (UpdateResult, String, TempDir) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("package.blood");
        fs::write(&path, content).unwrap();
        let result = BloodUpdater::new()
            .update(&path, &registry, options)
            .await
            .unwrap();
        let after = fs::read_to_string(&path).unwrap();
        (result, after, dir)
    }

    fn one_git_dep(tag: &str) -> String {
        format!(
            "Package {{\n    name: \"app\"\n    deps: [\n        Dep {{ name: \"lib\", source: .Git {{ url: \"https://github.com/example/lib.git\", tag: \"{tag}\" }} }}\n    ]\n}}\n"
        )
    }

    #[test]
    fn only_git_tag_deps_are_bumpable_and_local_sources_are_absent() {
        let deps = parse(
            "Package {\n    name: \"app\"\n    deps: [\n        \
             Dep { name: \"tagged\", source: .Git { url: \"https://github.com/example/a.git\", tag: \"v1.0.0\" } },\n        \
             Dep { name: \"committed\", source: .Git { url: \"https://github.com/example/b.git\", rev: \"9eb301877375bc51ee38c058022b820da106318a\" } },\n        \
             Dep { name: \"branched\", source: .Git { url: \"https://github.com/example/c.git\", branch: \"main\" } },\n        \
             Dep { name: \"verify\", source: .Blood },\n        \
             Dep { name: \"local\", source: .Path { path: \"../local\" } },\n        \
             Dep { name: \"sibling\" }\n    ]\n    test_deps: [\n        Dep { name: \"testhelper\", source: .Git { url: \"https://github.com/example/t.git\", tag: \"v0.2.0\", path: \"testhelper\" } }\n    ]\n}\n",
        );
        let got: Vec<(&str, &str, bool)> = deps
            .iter()
            .map(|d| (d.name.as_str(), d.version.as_str(), d.is_bumpable))
            .collect();
        assert_eq!(
            got,
            vec![
                ("tagged", "v1.0.0", true),
                (
                    "committed",
                    "9eb301877375bc51ee38c058022b820da106318a",
                    false
                ),
                ("branched", "main", false),
                ("testhelper", "v0.2.0", true),
            ],
            "`.Blood`, `.Path` and sourceless deps name nothing to look up; \
             rev and branch pins are visible but never bumpable"
        );
    }

    #[test]
    fn a_dep_written_in_a_comment_is_not_a_dep() {
        let deps = parse(
            "// Dep { name: \"ghost\", source: .Git { url: \"https://github.com/example/g.git\", tag: \"v9.9.9\" } }\n\
             Package {\n    name: \"app\" // trailing prose mentioning Dep { tag: \"v8.8.8\" }\n    deps: [\n        \
             Dep { name: \"real\", source: .Git { url: \"https://github.com/example/r.git\", tag: \"v1.0.0\" } }\n    ]\n}\n",
        );
        let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["real"]);
    }

    #[test]
    fn a_multiline_dep_reports_the_line_its_tag_is_on() {
        let deps = parse(
            "Package {\n    name: \"app\"\n    deps: [\n        Dep {\n            name: \"lib\",\n            source: .Git {\n                url: \"https://github.com/example/lib.git\",\n                tag: \"v1.2.3\",\n                path: \"lib\"\n            }\n        }\n    ]\n}\n",
        );
        assert_eq!(deps.len(), 1);
        assert_eq!(
            deps[0].line_number,
            Some(8),
            "the tag line, not the Dep line"
        );
    }

    #[test]
    fn a_dep_with_two_pins_is_reported_as_its_commit_pin_and_never_bumped() {
        let deps = parse(
            "Package { name: \"app\", deps: [\n        \
             Dep { name: \"lib\", source: .Git { url: \"https://github.com/example/lib.git\", tag: \"v1.0.0\", rev: \"9eb301877375bc51ee38c058022b820da106318a\" } }\n    ] }\n",
        );
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].version, "9eb301877375bc51ee38c058022b820da106318a");
        assert!(!deps[0].is_bumpable);
    }

    #[test]
    fn a_caps_list_before_the_source_does_not_hide_the_git_block() {
        // Real manifests interleave fields Blood's formatter emits; the
        // `.Git` search must walk past the caps list, not stop at it.
        let deps = parse(
            "Package { name: \"app\", deps: [\n        \
             Dep { name: \"lib\", caps: [.Fs, .Clock], source: .Git { url: \"https://github.com/example/lib.git\", tag: \"v1.0.0\" } }\n    ] }\n",
        );
        assert_eq!(deps.len(), 1);
        assert!(deps[0].is_bumpable);
    }

    #[test]
    fn github_repo_reads_the_url_spellings_blood_manifests_carry() {
        for (url, expected) in [
            ("https://github.com/example/lib.git", Some("example/lib")),
            ("https://github.com/example/lib", Some("example/lib")),
            ("https://github.com/example/lib/", Some("example/lib")),
            ("git@github.com:example/lib.git", Some("example/lib")),
            ("ssh://git@github.com/example/lib.git", Some("example/lib")),
            (
                "https://github.com:443/example/lib.git",
                Some("example/lib"),
            ),
        ] {
            assert_eq!(github_repo(url), expected.map(str::to_string), "{url}");
        }
    }

    #[test]
    fn github_repo_refuses_everything_that_is_not_github_dot_com() {
        for url in [
            "https://gitlab.com/example/lib.git",
            "https://github.com.evil.com/example/lib.git",
            "https://github.com/example",
            "https://github.com/",
            "../local-lib",
            "git@gitlab.com:example/lib.git",
        ] {
            assert_eq!(github_repo(url), None, "{url}");
        }
    }

    #[tokio::test]
    async fn a_tag_pin_moves_and_nothing_else_in_the_file_changes() {
        let content = "/// collect-then-choose\n\
             Package {\n    \
             name: \"app\"\n    \
             version: \"0.1.0\"\n    \
             deps: [\n        \
             Dep { name: \"lib\", source: .Git { url: \"https://github.com/example/lib.git\", tag: \"v0.1.1\", path: \"lib\" }, caps: [.Fs] },\n        \
             Dep { name: \"verify\", source: .Blood }\n    ]\n}\n";
        let (result, after, _dir) = update_with(
            content,
            MockRegistry::new("github-releases").with_version("example/lib", "v0.2.0"),
            UpdateOptions::new(false, false),
        )
        .await;
        assert_eq!(
            result.updated,
            vec![(
                "lib".to_string(),
                "v0.1.1".to_string(),
                "v0.2.0".to_string(),
                Some(6)
            )]
        );
        assert_eq!(after, content.replace("\"v0.1.1\"", "\"v0.2.0\""));
    }

    #[tokio::test]
    async fn writes_the_exact_resolved_tag() {
        for (current, latest) in [
            ("v0.1", "v0.2.3"),
            ("0.1.0", "v0.2.0"),
            ("v0.1.0", "0.2.0"),
            ("v0.1", "v0.1.1"),
        ] {
            for full_precision in [false, true] {
                let (result, after, _dir) = update_with(
                    &one_git_dep(current),
                    MockRegistry::new("github-releases").with_version("example/lib", latest),
                    UpdateOptions::new(false, full_precision),
                )
                .await;
                assert_eq!(after, one_git_dep(latest), "{current} to {latest}");
                assert_eq!(result.updated[0].2, latest);
            }
        }
    }

    #[tokio::test]
    async fn several_deps_on_one_repo_all_move_to_that_repos_newest_tag() {
        let content = "Package {\n    name: \"app\"\n    deps: [\n        \
            Dep { name: \"coag.campaign\", source: .Git { url: \"https://github.com/example/coag.git\", tag: \"v0.1.1\", path: \"campaign\" } },\n        \
            Dep { name: \"coag.corpus\", source: .Git { url: \"https://github.com/example/coag.git\", tag: \"v0.1.0\", path: \"corpus\" } }\n    ]\n}\n";
        let (result, after, _dir) = update_with(
            content,
            MockRegistry::new("github-releases").with_version("example/coag", "v0.2.0"),
            UpdateOptions::new(false, false),
        )
        .await;
        assert_eq!(result.updated.len(), 2);
        assert!(after.contains("campaign\" }"), "{after}");
        assert_eq!(after.matches("v0.2.0").count(), 2, "{after}");
        assert!(
            !after.contains("v0.1.0") && !after.contains("v0.1.1"),
            "{after}"
        );
    }

    #[tokio::test]
    async fn a_registry_answer_that_would_downgrade_is_refused() {
        let content = one_git_dep("v0.2.0");
        let (result, after, _dir) = update_with(
            &content,
            MockRegistry::new("github-releases").with_version("example/lib", "v0.1.0"),
            UpdateOptions::new(false, false),
        )
        .await;
        assert!(result.updated.is_empty(), "{:?}", result.updated);
        assert_eq!(result.unchanged, 1);
        assert!(
            result.warnings.iter().any(|w| w.contains("not greater")),
            "{:?}",
            result.warnings
        );
        assert_eq!(after, content, "a refused downgrade writes nothing");
    }

    #[tokio::test]
    async fn rev_branch_and_non_github_pins_are_reported_not_examined() {
        let content = "Package {\n    name: \"app\"\n    deps: [\n        \
            Dep { name: \"committed\", source: .Git { url: \"https://github.com/example/a.git\", rev: \"9eb301877375bc51ee38c058022b820da106318a\" } },\n        \
            Dep { name: \"branched\", source: .Git { url: \"https://github.com/example/b.git\", branch: \"main\" } },\n        \
            Dep { name: \"elsewhere\", source: .Git { url: \"https://gitlab.com/example/c.git\", tag: \"v1.0.0\" } }\n    ]\n}\n";
        let (result, after, _dir) = update_with(
            content,
            MockRegistry::new("github-releases"),
            UpdateOptions::new(false, false),
        )
        .await;
        let reported: Vec<(&str, &str)> = result
            .skipped
            .iter()
            .map(|s| (s.package.as_str(), s.reason))
            .collect();
        assert_eq!(
            reported,
            vec![
                ("committed", "rev-pinned"),
                ("branched", "branch-pinned"),
                ("elsewhere", "non-github-source"),
            ]
        );
        assert_eq!(
            result.unchanged, 0,
            "an unchecked pin is not counted current"
        );
        assert_eq!(after, content);
    }

    #[tokio::test]
    async fn a_major_the_ceiling_refuses_is_capped_not_written() {
        let content = one_git_dep("v1.2.0");
        let options =
            UpdateOptions::new(false, false).with_bump_filter(crate::updater::BumpFilter {
                major: false,
                minor: true,
                patch: true,
            });
        let (result, after, _dir) = update_with(
            &content,
            MockRegistry::new("github-releases").with_version("example/lib", "v2.0.0"),
            options,
        )
        .await;
        assert!(result.updated.is_empty());
        assert_eq!(result.capped.len(), 1, "{:?}", result.capped);
        assert_eq!(result.capped[0].package, "lib");
        assert_eq!(after, content);
    }

    #[tokio::test]
    async fn a_configured_pin_writes_without_any_registry_answer() {
        // The registry knows nothing about example/lib: if the updater
        // asked, this would be an error instead of a pin.
        let config = Arc::new(
            UpdConfig::parse_with_warnings("[pin]\nlib = \"0.3.0\"\n", "fixture")
                .unwrap()
                .0,
        );
        let options = UpdateOptions::new(false, false).with_config(config);
        let (result, after, _dir) = update_with(
            &one_git_dep("v0.1.0"),
            MockRegistry::new("github-releases"),
            options,
        )
        .await;
        assert_eq!(
            result.pinned,
            vec![(
                "lib".to_string(),
                "v0.1.0".to_string(),
                "0.3.0".to_string(),
                Some(4)
            )]
        );
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(after, one_git_dep("0.3.0"));
    }

    #[tokio::test]
    async fn an_ignored_dep_is_recorded_and_a_filtered_one_is_not_reported() {
        let content = "Package {\n    name: \"app\"\n    deps: [\n        \
            Dep { name: \"lib\", source: .Git { url: \"https://github.com/example/lib.git\", tag: \"v0.1.0\" } },\n        \
            Dep { name: \"other\", source: .Git { url: \"https://github.com/example/other.git\", tag: \"v0.1.0\" } }\n    ]\n}\n";
        let config = Arc::new(
            UpdConfig::parse_with_warnings("ignore = [\"lib\"]\n", "fixture")
                .unwrap()
                .0,
        );
        // Only `lib` is selected; the ignore entry then records it, and
        // `other` was never looked at, so neither reaches the registry.
        let options = UpdateOptions::new(false, false)
            .with_config(config)
            .with_packages(vec!["lib".to_string()]);
        let (result, after, _dir) =
            update_with(content, MockRegistry::new("github-releases"), options).await;
        assert_eq!(result.ignored.len(), 1, "{:?}", result.ignored);
        assert_eq!(result.ignored[0].0, "lib");
        assert!(result.updated.is_empty() && result.errors.is_empty());
        assert_eq!(after, content);
    }

    #[tokio::test]
    async fn a_prerelease_pin_follows_prereleases() {
        let (result, _, _dir) = update_with(
            &one_git_dep("v0.4.0-rc.0"),
            MockRegistry::new("github-releases").with_prerelease(
                "example/lib",
                "v0.3.0",
                "v0.4.0-rc.1",
            ),
            UpdateOptions::new(false, false),
        )
        .await;
        assert_eq!(result.updated.len(), 1, "{:?}", result.errors);
        assert_eq!(result.updated[0].2, "v0.4.0-rc.1");
    }

    #[tokio::test]
    async fn a_cooldown_holds_the_newest_tag_back_to_an_older_release() {
        use crate::cooldown::CooldownPolicy;
        use chrono::{Duration, Utc};
        let now = Utc::now();
        let registry = MockRegistry::new("github-releases")
            .with_version("example/lib", "v0.2.0")
            .with_version_meta(
                "example/lib",
                "v0.1.0",
                Some(now - Duration::days(400)),
                false,
                false,
            )
            .with_version_meta(
                "example/lib",
                "v0.1.5",
                Some(now - Duration::days(30)),
                false,
                false,
            )
            .with_version_meta(
                "example/lib",
                "v0.2.0",
                Some(now - Duration::days(1)),
                false,
                false,
            );
        let policy = CooldownPolicy {
            default: Duration::days(7),
            per_ecosystem: std::collections::HashMap::new(),
            strict: false,
            force_override: None,
        };
        let options = UpdateOptions::new(false, false).with_cooldown_policy(policy, now);
        let (result, after, _dir) = update_with(&one_git_dep("v0.1.0"), registry, options).await;
        assert_eq!(result.updated.len(), 1, "{:?}", result.errors);
        assert_eq!(result.updated[0].2, "v0.1.5");
        assert_eq!(result.held_back.len(), 1);
        assert_eq!(result.held_back[0].3, "v0.2.0");
        assert!(after.contains("tag: \"v0.1.5\""), "{after}");
    }

    #[tokio::test]
    async fn a_dry_run_records_the_update_and_writes_nothing() {
        let content = one_git_dep("v0.1.0");
        let (result, after, _dir) = update_with(
            &content,
            MockRegistry::new("github-releases").with_version("example/lib", "v0.2.0"),
            UpdateOptions::new(true, false),
        )
        .await;
        assert_eq!(result.updated.len(), 1);
        assert_eq!(after, content);
    }

    #[tokio::test]
    async fn crlf_line_endings_survive_the_rewrite() {
        let content = one_git_dep("v0.1.0").replace('\n', "\r\n");
        let (result, after, _dir) = update_with(
            &content,
            MockRegistry::new("github-releases").with_version("example/lib", "v0.2.0"),
            UpdateOptions::new(false, false),
        )
        .await;
        assert_eq!(result.updated.len(), 1);
        assert_eq!(after, content.replace("v0.1.0", "v0.2.0"));
        assert!(after.contains("\r\n"), "CRLF preserved: {after:?}");
    }

    #[tokio::test]
    async fn a_registry_failure_is_an_error_for_that_dep_only() {
        // `lib` is unknown to the registry; `other` resolves. One dep's
        // failure must not lose the other's update.
        let content = "Package {\n    name: \"app\"\n    deps: [\n        \
            Dep { name: \"lib\", source: .Git { url: \"https://github.com/example/lib.git\", tag: \"v0.1.0\" } },\n        \
            Dep { name: \"other\", source: .Git { url: \"https://github.com/example/other.git\", tag: \"v0.1.0\" } }\n    ]\n}\n";
        let (result, after, _dir) = update_with(
            content,
            MockRegistry::new("github-releases").with_version("example/other", "v0.2.0"),
            UpdateOptions::new(false, false),
        )
        .await;
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(result.errors[0].starts_with("lib:"), "{:?}", result.errors);
        assert_eq!(result.updated.len(), 1);
        assert_eq!(result.updated[0].0, "other");
        assert!(after.contains("other.git\", tag: \"v0.2.0\""), "{after}");
        assert!(after.contains("lib.git\", tag: \"v0.1.0\""), "{after}");
    }

    #[test]
    fn apply_tag_update_rewrites_only_the_named_deps_tag() {
        let content = one_git_dep("v0.1.0");
        let updated =
            BloodUpdater::apply_tag_update(&content, "lib", "v0.1.0", "v0.2.0", Some(4)).unwrap();
        assert_eq!(updated, content.replace("v0.1.0", "v0.2.0"));
        assert!(
            BloodUpdater::apply_tag_update(&content, "lib", "v0.1.0", "v0.2.0", Some(99)).is_none(),
            "a line the scan never recorded must not be guessed at"
        );
        assert!(
            BloodUpdater::apply_tag_update(&content, "lib", "v9.9.9", "v0.2.0", None).is_none()
        );
    }
}
