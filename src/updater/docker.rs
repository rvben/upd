use super::{
    CooldownOutcome, FileType, HeldWrite, Lang, OwnsLines, ParsedDependency, RefreshCooldown,
    SkipStatus, SkippedUpdate, UpdateOptions, UpdateResult, Updater, WriteKind, apply_cooldown,
    apply_refresh_cooldown, downgrade_warning, read_file_safe, write_file_atomic,
};
use crate::annotation::{AnnotationSource, ParseOutcome, is_version_token, parse_line};
use crate::image_reference::{self, ParsedReference, annotated_spans, is_version, split_version};
use crate::registry::docker::is_prerelease_tag;
use crate::registry::{DockerRegistry, Registry};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use regex::Regex;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Eq)]
struct DockerDependency {
    image: String,
    /// The tag, with its digest when one is written.
    version: String,
    line_idx: usize,
    /// Where `version` is written on its line.
    span: Range<usize>,
}

pub struct DockerUpdater {
    from_re: Regex,
    compose_image_re: Regex,
    verbose: bool,
}

impl DockerUpdater {
    pub fn new() -> Self {
        Self {
            from_re: Regex::new(r"(?i)^\s*FROM\s+(?:--platform=\S+\s+)?((?:\{\{.*?\}\}|\S)+)")
                .expect("valid Dockerfile FROM regex"),
            compose_image_re: Regex::new(r"^(\s*)image\s*:\s*(.*?)\s*(?:#.*)?$")
                .expect("valid Compose image regex"),
            verbose: false,
        }
    }

    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    fn parse_dockerfile(&self, content: &str) -> (Vec<DockerDependency>, Vec<String>) {
        let mut dependencies = Vec::new();
        let mut warnings = Vec::new();
        for (line_idx, line) in content.lines().enumerate() {
            let Some(captures) = self.from_re.captures(line) else {
                continue;
            };
            let Some(reference_match) = captures.get(1) else {
                continue;
            };
            let value = reference_match.as_str();
            let reference = match image_reference::parse(value) {
                ParsedReference::Image(reference) => reference,
                ParsedReference::None => continue,
                ParsedReference::Computed => {
                    if value.contains("{{") {
                        warnings.push(Self::computed_image_warning(line_idx));
                    } else if self.verbose {
                        warnings.push(format!(
                            "line {}: variable-based FROM references are not rewritten; pin the complete image reference directly",
                            line_idx + 1
                        ));
                    }
                    continue;
                }
            };
            dependencies.push(DockerDependency {
                image: reference.image,
                version: reference.version,
                line_idx,
                span: (reference_match.start() + reference.span.start)
                    ..(reference_match.start() + reference.span.end),
            });
        }
        (dependencies, warnings)
    }

    fn computed_image_warning(line_idx: usize) -> String {
        format!(
            "line {}: the image version comes from a variable without a default here; annotate the line that sets it with '# upd: docker <image>' to keep it updated",
            line_idx + 1
        )
    }

    fn indentation(line: &str) -> usize {
        line.chars().take_while(|ch| ch.is_whitespace()).count()
    }

    fn parse_compose(&self, content: &str) -> (Vec<DockerDependency>, Vec<String>) {
        let mut dependencies = Vec::new();
        let mut warnings = Vec::new();
        let mut services_indent = None;
        // How deep the service names and the keys of the current service are.
        // An `image` key any deeper, under `environment` or a label, is data.
        let mut name_indent = None;
        let mut key_indent = None;
        for (line_idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            // A template statement renders to nothing, so its own indentation
            // does not end the mapping around it.
            if trimmed.is_empty()
                || trimmed.starts_with('#')
                || trimmed.starts_with("{%")
                || trimmed.starts_with("{#")
            {
                continue;
            }
            let indent = Self::indentation(line);
            if trimmed == "services:" {
                services_indent = Some(indent);
                name_indent = None;
                key_indent = None;
                continue;
            }
            let Some(root_indent) = services_indent else {
                continue;
            };
            if indent <= root_indent {
                services_indent = None;
                continue;
            }
            if indent <= *name_indent.get_or_insert(indent) {
                key_indent = None;
                continue;
            }
            if indent > *key_indent.get_or_insert(indent) {
                continue;
            }
            let Some(captures) = self.compose_image_re.captures(line) else {
                continue;
            };
            let Some(value_match) = captures.get(2) else {
                continue;
            };
            let reference = match image_reference::parse(value_match.as_str()) {
                ParsedReference::Image(reference) => reference,
                ParsedReference::None => continue,
                ParsedReference::Computed => {
                    warnings.push(Self::computed_image_warning(line_idx));
                    continue;
                }
            };
            dependencies.push(DockerDependency {
                image: reference.image,
                version: reference.version,
                line_idx,
                span: (value_match.start() + reference.span.start)
                    ..(value_match.start() + reference.span.end),
            });
        }
        (dependencies, warnings)
    }

    fn parse(&self, content: &str, file_type: FileType) -> (Vec<DockerDependency>, Vec<String>) {
        match file_type {
            FileType::Dockerfile => self.parse_dockerfile(content),
            FileType::DockerCompose => self.parse_compose(content),
            _ => (Vec::new(), Vec::new()),
        }
    }

    fn file_type(path: &Path) -> Result<FileType> {
        match FileType::detect(path) {
            Some(file_type @ (FileType::Dockerfile | FileType::DockerCompose)) => Ok(file_type),
            _ => Err(anyhow!(
                "'{}' is not a Dockerfile or Compose file",
                path.display()
            )),
        }
    }

    fn numeric_segments(tag: &str) -> Option<Vec<u64>> {
        let tag = tag.strip_prefix('v').unwrap_or(tag);
        let core: String = tag
            .chars()
            .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
            .collect();
        if core.is_empty() || core.ends_with('.') {
            return None;
        }
        core.split('.')
            .map(str::parse)
            .collect::<std::result::Result<_, _>>()
            .ok()
    }

    fn is_newer(current: &str, candidate: &str) -> bool {
        match (
            Self::numeric_segments(current),
            Self::numeric_segments(candidate),
        ) {
            (Some(current), Some(candidate)) => candidate > current,
            _ => false,
        }
    }

    fn replace_dependencies(
        content: &str,
        dependencies: &[DockerDependency],
        replacements: &[(usize, String)],
    ) -> String {
        let line_starts: Vec<usize> = content
            .split_inclusive('\n')
            .scan(0, |next, line| {
                let start = *next;
                *next += line.len();
                Some(start)
            })
            .collect();
        let mut edits: Vec<(Range<usize>, &str)> = replacements
            .iter()
            .map(|(idx, value)| {
                let dependency = &dependencies[*idx];
                let start = line_starts[dependency.line_idx];
                (
                    start + dependency.span.start..start + dependency.span.end,
                    value.as_str(),
                )
            })
            .collect();
        // From the end, so that an edit never moves one still to be made.
        edits.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
        let mut output = content.to_string();
        for (span, value) in edits {
            output.replace_range(span, value);
        }
        output
    }

    /// Apply one already-approved update. Used by interactive mode so its
    /// writes obey exactly the same parser and location guards as batch mode.
    pub fn apply_approved_update(
        &self,
        content: &str,
        file_type: FileType,
        package: &str,
        current: &str,
        target: &str,
        line_number: Option<usize>,
    ) -> Option<String> {
        let (dependencies, _) = self.parse(content, file_type);
        let index = dependencies.iter().position(|dependency| {
            dependency.image == package
                && dependency.version == current
                && line_number.is_none_or(|line| dependency.line_idx + 1 == line)
        })?;
        Some(Self::replace_dependencies(
            content,
            &dependencies,
            &[(index, target.to_string())],
        ))
    }
}

/// Shared physical-line analysis for annotation placement and variable scope.
/// Variables are recorded from complete ARG/ENV instructions, excluding comments
/// and heredoc contents, with continuations and quoted values handled together.
pub(crate) struct DockerfileAnalysis {
    pub annotations: Vec<ParseOutcome>,
    pub variables: Vec<DockerVariable>,
    pub stages: Vec<usize>,
    pub parents: Vec<Option<usize>>,
}

pub(crate) struct DockerVariable {
    pub line: usize,
    pub stage: usize,
    pub name: String,
    pub import: bool,
}

/// Split instruction words while keeping quoted values together. No expansion
/// or evaluation takes place; only literal variable names are recorded.
fn instruction_words(raw: &str, escape: char) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            word.push(ch);
            escaped = false;
        } else if ch == escape && quote != Some('\'') {
            escaped = true;
        } else if Some(ch) == quote {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if quote.is_none() && ch.is_whitespace() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        } else {
            word.push(ch);
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

fn dockerfile_annotations(content: &str) -> Vec<ParseOutcome> {
    analyze_dockerfile(content).annotations
}

/// Read Dockerfile annotations without treating instruction arguments as comments.
/// Keep physical line numbers so normal and interactive writes share one parser.
pub(crate) fn analyze_dockerfile(content: &str) -> DockerfileAnalysis {
    static HEREDOC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"<<(-?)[\t ]*(?:'([^']+)'|"([^"]+)"|([^\s<>|;&'"\\]+))"#).unwrap()
    });
    let lines: Vec<_> = content.lines().collect();
    let mut outcomes = vec![ParseOutcome::None; lines.len()];
    let mut instructions = vec![false; lines.len()];
    let mut variables = Vec::new();
    let mut logical: Option<(usize, usize, String)> = None;
    let mut stages = vec![0; lines.len()];
    let mut parents = vec![None];
    let mut aliases = std::collections::HashMap::<String, usize>::new();
    let mut stage = 0;
    let mut pending: Option<(usize, ParseOutcome)> = None;
    let mut continued = false;
    let mut escape = '\\';
    let mut heredocs: VecDeque<(String, bool)> = VecDeque::new();
    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        stages[idx] = stage;
        if !continued && let Some((delimiter, strip_tabs)) = heredocs.front() {
            let candidate = if *strip_tabs {
                raw.trim_start_matches('\t')
            } else {
                raw
            };
            if candidate == delimiter {
                heredocs.pop_front();
            }
            continue;
        }
        if trimmed.starts_with('#') {
            if let Some((_, value)) = trimmed.split_once('=')
                && trimmed[..trimmed.find('=').unwrap()]
                    .trim()
                    .eq_ignore_ascii_case("# escape")
                && matches!(value.trim(), "\\" | "`")
            {
                escape = value.trim().chars().next().unwrap();
            }
            if let Some((line, _)) = pending.take() {
                outcomes[line] = ParseOutcome::Malformed(
                    "Dockerfile annotation must immediately precede a single-line ARG or ENV version assignment".into(),
                );
            }
            let outcome = parse_line(raw);
            if !matches!(outcome, ParseOutcome::None) {
                if continued {
                    outcomes[idx] = ParseOutcome::Malformed(
                        "Dockerfile annotation inside a continued instruction is ignored".into(),
                    );
                } else {
                    pending = Some((idx, outcome));
                }
            }
            continue;
        }
        let was_continued = continued;
        instructions[idx] = !was_continued && !trimmed.is_empty();
        let words: Vec<_> = trimmed.split_whitespace().collect();
        if instructions[idx]
            && words
                .first()
                .is_some_and(|word| word.eq_ignore_ascii_case("FROM"))
        {
            stage += 1;
            stages[idx] = stage;
            parents.push(None);
        }
        // Empty lines do not end an instruction continued from a prior line.
        if !trimmed.is_empty() {
            continued = trimmed.ends_with(escape);
        }
        let relevant = words.first().is_some_and(|word| {
            word.eq_ignore_ascii_case("ARG")
                || word.eq_ignore_ascii_case("ENV")
                || word.eq_ignore_ascii_case("FROM")
        });
        let fragment = if continued {
            raw.trim_end().strip_suffix(escape).unwrap_or(raw)
        } else {
            raw
        };
        if instructions[idx] && relevant {
            logical = Some((idx, stage, fragment.to_string()));
        } else if was_continued && let Some((_, _, text)) = &mut logical {
            text.push_str(fragment);
        }
        if !continued && let Some((line, scope, text)) = logical.take() {
            let tokens = instruction_words(&text, escape);
            let instruction = tokens.first().map(String::as_str).unwrap_or("");
            if instruction.eq_ignore_ascii_case("FROM") {
                let base = tokens.iter().skip(1).find(|word| !word.starts_with("--"));
                parents[scope] = base.and_then(|base| {
                    aliases
                        .get(&base.to_ascii_lowercase())
                        .copied()
                        .or_else(|| {
                            base.parse::<usize>()
                                .ok()
                                .and_then(|n| n.checked_add(1))
                                .filter(|parent| *parent < scope)
                        })
                });
                if let Some(alias) = tokens
                    .windows(2)
                    .find(|pair| pair[0].eq_ignore_ascii_case("AS"))
                {
                    aliases.insert(alias[1].to_ascii_lowercase(), scope);
                }
            } else {
                let is_arg = instruction.eq_ignore_ascii_case("ARG");
                let assignments = &tokens[1..];
                let old_env = !is_arg
                    && assignments
                        .first()
                        .is_some_and(|token| !token.contains('='));
                for (position, token) in assignments.iter().enumerate() {
                    if (is_arg || old_env) && position != 0 {
                        break;
                    }
                    let name = token.split('=').next().unwrap_or("");
                    if crate::annotation::valid_variable(name) {
                        variables.push(DockerVariable {
                            line,
                            stage: scope,
                            name: name.to_string(),
                            import: is_arg && assignments.len() == 1 && !token.contains('='),
                        });
                    }
                }
            }
        }
        for captures in HEREDOC.captures_iter(raw).filter(|_| {
            was_continued
                || words.first().is_some_and(|word| {
                    word.eq_ignore_ascii_case("RUN") || word.eq_ignore_ascii_case("COPY")
                })
        }) {
            let delimiter = captures
                .get(2)
                .or_else(|| captures.get(3))
                .or_else(|| captures.get(4))
                .unwrap();
            heredocs.push_back((delimiter.as_str().to_string(), &captures[1] == "-"));
        }
        if let Some((comment_idx, outcome)) = pending.take() {
            if !was_continued
                && !continued
                && (match &outcome {
                    ParseOutcome::Checksum(_) => {
                        crate::updater::annotated::checksum::assignment(raw).is_some()
                    }
                    ParseOutcome::Found(annotation)
                        if annotation.source == AnnotationSource::Docker =>
                    {
                        literal_assignment(trimmed)
                            .is_some_and(|value| !value.contains(char::is_whitespace))
                            && !annotated_spans(raw, &annotation.package).is_empty()
                    }
                    _ => literal_assignment(trimmed).is_some_and(is_version_token),
                })
            {
                outcomes[idx] = match outcome {
                    ParseOutcome::Found(mut annotation) => {
                        annotation.comment_start = raw.len();
                        ParseOutcome::Found(annotation)
                    }
                    ParseOutcome::Checksum(mut annotation) => {
                        annotation.comment_start = raw.len();
                        ParseOutcome::Checksum(annotation)
                    }
                    other => other,
                };
            } else {
                outcomes[comment_idx] = ParseOutcome::Malformed(
                    "Dockerfile annotation must immediately precede a single-line ARG or ENV version assignment".into(),
                );
            }
        }
        if !matches!(parse_line(raw), ParseOutcome::None) {
            outcomes[idx] = ParseOutcome::Malformed(
                "Dockerfile annotations must be on a separate comment line immediately above ARG or ENV; inline # text is part of the instruction".into(),
            );
        }
    }
    if let Some((idx, _)) = pending {
        outcomes[idx] = ParseOutcome::Malformed(
            "Dockerfile annotation must immediately precede a single-line ARG or ENV version assignment".into(),
        );
    }
    for (raw, outcome) in lines.iter().zip(&mut outcomes) {
        if crate::annotation::has_checksum_marker(raw)
            && let ParseOutcome::Malformed(reason) = outcome
        {
            *reason = format!("checksum annotation: {reason}");
        }
    }
    DockerfileAnalysis {
        annotations: outcomes,
        variables,
        stages,
        parents,
    }
}

/// The value a single `ARG NAME=value` or `ENV NAME=value` assigns.
fn literal_assignment(line: &str) -> Option<&str> {
    let (instruction, assignment) = line.split_once(char::is_whitespace)?;
    if !instruction.eq_ignore_ascii_case("ARG") && !instruction.eq_ignore_ascii_case("ENV") {
        return None;
    }
    let (name, value) = assignment.trim().split_once('=')?;
    if !crate::annotation::valid_variable(name) {
        return None;
    }
    // Whitespace ends an assignment: `ENV A= B=1` sets `A` to nothing, then `B`.
    if value.starts_with(char::is_whitespace) {
        return None;
    }
    Some(
        value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value),
    )
}

impl OwnsLines for DockerUpdater {
    fn annotations(&self, content: &str) -> Vec<ParseOutcome> {
        dockerfile_annotations(content)
    }

    fn owns_line(&self, line: &str) -> bool {
        self.from_re.is_match(line)
    }

    fn lang(&self) -> Lang {
        Lang::Docker
    }
}

impl Default for DockerUpdater {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a written image version may be raised to another file's.
///
/// A tag without a number has no order, and a digest belongs to the tag it was
/// resolved for, so neither can be copied from or onto another declaration.
pub(crate) fn is_alignable(version: &str) -> bool {
    matches!(split_version(version), (Some(tag), None) if DockerUpdater::numeric_segments(tag).is_some())
}

/// Resolve one written image version and record the outcome in `result`.
/// Returns what to write in its place, or `None` when it stays as it is.
///
/// The caller has already applied the package filter and the ignore list. One
/// function serves image references and `upd: docker` annotations, so the same
/// image gets the same answer wherever its version is written.
pub(crate) async fn resolve_image(
    image: &str,
    version: &str,
    line_number: Option<usize>,
    registry: &dyn Registry,
    options: &UpdateOptions,
    result: &mut UpdateResult,
) -> Option<String> {
    let (tag, digest) = split_version(version);
    let unexamined = |reason, message: &str| SkippedUpdate {
        package: image.to_string(),
        current: version.to_string(),
        status: SkipStatus::NotExamined,
        reason,
        message: message.to_string(),
        line_number,
    };
    let Some(tag) = tag else {
        result.skipped.push(unexamined(
            "digest-pin",
            "a digest without a tag names no channel to follow; write tag@digest to keep it updated",
        ));
        return None;
    };
    if digest.is_some_and(|digest| !digest.starts_with("sha256:")) {
        result.skipped.push(unexamined(
            "digest-pin",
            "only sha256 image digests can be updated",
        ));
        return None;
    }
    let is_numeric = DockerUpdater::numeric_segments(tag).is_some();
    if !is_numeric && digest.is_none() {
        result.skipped.push(unexamined(
            "floating-tag",
            "floating or non-numeric tags do not define a safe update channel",
        ));
        return None;
    }

    if let Some(pinned) = options.get_pinned_version(image) {
        let (pinned_tag, pinned_digest) = split_version(pinned);
        let unusable = match pinned_tag {
            None => Some(
                "[pin] names a digest without a tag; write tag@digest to say which tag it belongs to",
            ),
            Some(_) if !is_version(pinned) => Some("[pin] is not a valid image tag or tag@digest"),
            Some(_) => None,
        };
        if let Some(message) = unusable {
            result.skipped.push(SkippedUpdate {
                status: SkipStatus::Blocked,
                ..unexamined("digest-pin", message)
            });
            return None;
        }
        let holds = match pinned_digest {
            None => pinned_tag == Some(tag),
            Some(_) => pinned == version,
        };
        if holds {
            result.unchanged += 1;
            return None;
        }
        if result.hold_strict_pin(options, image, version, pinned, line_number) {
            return None;
        }
        let target = if digest.is_some() && pinned_digest.is_none() {
            with_digest(image, pinned, registry, result).await?
        } else {
            pinned.to_string()
        };
        result.pinned.push((
            image.to_string(),
            version.to_string(),
            target.clone(),
            line_number,
        ));
        return Some(target);
    }

    let lookup = DockerRegistry::lookup_key(image, tag);
    if is_numeric {
        let latest = match registry.get_latest_version_matching(&lookup, tag).await {
            Ok(latest) => latest,
            Err(error) => {
                result.errors.push(format!("{image}: {error}"));
                return None;
            }
        };
        if DockerUpdater::is_newer(tag, &latest) {
            let moved = move_to_tag(
                image,
                version,
                &latest,
                line_number,
                registry,
                options,
                result,
            )
            .await;
            return match moved {
                Moved::To(target) => Some(target),
                Moved::Failed => None,
                // The tag stays, so it is still owed a rebuild of itself.
                Moved::Held if digest.is_some() => {
                    let counted = result.unchanged;
                    let target =
                        refresh_digest(image, version, tag, line_number, registry, options, result)
                            .await;
                    result.unchanged = counted;
                    target
                }
                Moved::Held => None,
            };
        }
        if latest != tag {
            result.warnings.push(downgrade_warning(image, &latest, tag));
        }
    }
    if digest.is_none() {
        result.unchanged += 1;
        return None;
    }
    refresh_digest(image, version, tag, line_number, registry, options, result).await
}

/// What became of a newer tag.
enum Moved {
    To(String),
    /// Reported as held by the cooldown or the bump ceiling.
    Held,
    /// Reported as an error.
    Failed,
}

/// Move `version` to a newer tag, within the cooldown and the bump ceiling. A
/// version written with a digest gets the new tag's digest.
async fn move_to_tag(
    image: &str,
    version: &str,
    latest: &str,
    line_number: Option<usize>,
    registry: &dyn Registry,
    options: &UpdateOptions,
    result: &mut UpdateResult,
) -> Moved {
    let (tag, digest) = split_version(version);
    let Some(tag) = tag else {
        return Moved::Failed;
    };
    let lookup = DockerRegistry::lookup_key(image, tag);
    // The lookup key already limits the candidates to the tag's own channel.
    let (outcome, note) = apply_cooldown(
        registry,
        &lookup,
        tag,
        latest,
        None,
        is_prerelease_tag(tag),
        options,
    )
    .await;
    if let Some(note) = note {
        options.note_cooldown_unavailable(&note);
    }
    let (selected, held_back) = match outcome {
        CooldownOutcome::Unchanged(version) => (version, None),
        CooldownOutcome::HeldBack {
            chosen,
            skipped_version,
            skipped_published_at,
        } => (chosen, Some((skipped_version, skipped_published_at))),
        CooldownOutcome::LookupFailed { error } => {
            result.errors.push(DockerRegistry::readable(&error));
            return Moved::Failed;
        }
        CooldownOutcome::Skipped {
            skipped_version,
            skipped_published_at,
        } => {
            result.skipped_by_cooldown.push((
                image.to_string(),
                version.to_string(),
                skipped_version,
                skipped_published_at,
            ));
            return Moved::Held;
        }
    };
    if !options.allows_bump_for(Lang::Docker, tag, &selected) {
        result.record_capped(image, version, &selected, line_number);
        return Moved::Held;
    }
    let target = if digest.is_some() {
        match with_digest(image, &selected, registry, result).await {
            Some(target) => target,
            None => return Moved::Failed,
        }
    } else {
        selected
    };
    result.updated.push((
        image.to_string(),
        version.to_string(),
        target.clone(),
        line_number,
    ));
    if let Some((skipped, published_at)) = held_back {
        result.held_back.push((
            image.to_string(),
            version.to_string(),
            target.clone(),
            skipped,
            published_at,
        ));
    }
    Moved::To(target)
}

/// Bring the digest of `version` up to what its own tag names now. Publishers
/// rebuild a tag in place, so a digest falls behind without a new version.
async fn refresh_digest(
    image: &str,
    version: &str,
    tag: &str,
    line_number: Option<usize>,
    registry: &dyn Registry,
    options: &UpdateOptions,
    result: &mut UpdateResult,
) -> Option<String> {
    let target = with_digest(image, tag, registry, result).await?;
    if target == version {
        result.unchanged += 1;
        return None;
    }
    let lookup = DockerRegistry::lookup_key(image, tag);
    let (outcome, note) = apply_refresh_cooldown(registry, &lookup, tag, options).await;
    if let Some(note) = note {
        options.note_cooldown_unavailable(&note);
    }
    match outcome {
        RefreshCooldown::Elapsed => {}
        RefreshCooldown::TooNew(published_at) => {
            result.skipped_by_cooldown.push((
                image.to_string(),
                version.to_string(),
                target,
                published_at,
            ));
            return None;
        }
        RefreshCooldown::LookupFailed(error) => {
            result
                .errors
                .push(DockerRegistry::readable(&format!("{image}: {error}")));
            return None;
        }
    }
    if !options.allows_write(WriteKind::Revision) {
        result.record_strict_hold(HeldWrite::Revision, image, version, &target, line_number);
        return None;
    }
    result.updated.push((
        image.to_string(),
        version.to_string(),
        target.clone(),
        line_number,
    ));
    Some(target)
}

/// `tag` with the digest it names now. A failed lookup is recorded as an error:
/// writing the tag alone would drop the pin.
async fn with_digest(
    image: &str,
    tag: &str,
    registry: &dyn Registry,
    result: &mut UpdateResult,
) -> Option<String> {
    match registry.resolve_ref_to_commit(image, tag).await {
        Ok(digest) => Some(format!("{tag}@{digest}")),
        Err(error) => {
            result.errors.push(format!("{image}: {error}"));
            None
        }
    }
}

#[async_trait]
impl Updater for DockerUpdater {
    async fn update(
        &self,
        path: &Path,
        registry: &dyn Registry,
        options: UpdateOptions,
    ) -> Result<UpdateResult> {
        let file_type = Self::file_type(path)?;
        let content = read_file_safe(path)?;
        let (dependencies, warnings) = self.parse(&content, file_type);
        let mut result = UpdateResult {
            warnings,
            ..UpdateResult::default()
        };
        let mut replacements: Vec<(usize, String)> = Vec::new();
        let mut seen = HashSet::new();

        for (dependency_idx, dependency) in dependencies.iter().enumerate() {
            let occurrence = (dependency.image.clone(), dependency.version.clone());
            if !seen.insert(occurrence) {
                // Every occurrence is still written independently if an update
                // is found, but one duplicate must not issue a second registry
                // request or inflate the update report.
                let replacement = replacements
                    .iter()
                    .find(|(idx, _)| {
                        dependencies[*idx].image == dependency.image
                            && dependencies[*idx].version == dependency.version
                    })
                    .map(|(_, replacement)| replacement.clone());
                if let Some(replacement) = replacement {
                    replacements.push((dependency_idx, replacement));
                }
                continue;
            }
            let line_number = Some(dependency.line_idx + 1);
            if options.is_package_filtered_out(&dependency.image) {
                continue;
            }
            if options.should_ignore(&dependency.image) {
                result.ignored.push((
                    dependency.image.clone(),
                    dependency.version.clone(),
                    line_number,
                ));
                continue;
            }
            if let Some(replacement) = resolve_image(
                &dependency.image,
                &dependency.version,
                line_number,
                registry,
                &options,
                &mut result,
            )
            .await
            {
                replacements.push((dependency_idx, replacement));
            }
        }

        if !options.dry_run && !replacements.is_empty() {
            let updated = Self::replace_dependencies(&content, &dependencies, &replacements);
            write_file_atomic(path, &updated)?;
        }
        Ok(result)
    }

    fn handles(&self, file_type: FileType) -> bool {
        matches!(file_type, FileType::Dockerfile | FileType::DockerCompose)
    }

    fn parse_dependencies(&self, path: &Path) -> Result<Vec<ParsedDependency>> {
        let file_type = Self::file_type(path)?;
        let content = read_file_safe(path)?;
        let (dependencies, _) = self.parse(&content, file_type);
        Ok(dependencies
            .into_iter()
            .map(|dependency| {
                let is_alignable = is_alignable(&dependency.version);
                ParsedDependency::new(
                    dependency.image,
                    dependency.version,
                    Some(dependency.line_idx + 1),
                )
                .with_bumpable(is_alignable)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::mock::MockRegistry;

    #[tokio::test]
    async fn preceding_annotations_resolve_from_their_registry_and_preserve_bytes() {
        use crate::annotation::AnnotationSource;
        use crate::updater::{AnnotatedUpdater, RegistrySet, update_with_annotations};
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Dockerfile");
        let content = "FROM alpine:3.22\r\n# upd: pypi uv\r\nARG UV_VERSION=\"0.9.30\"\r\n# renovate: datasource=pypi depName=uv\r\nENV UV_VERSION='0.9.30'";
        std::fs::write(&path, content).unwrap();
        let docker = MockRegistry::new("docker")
            .with_version(&DockerRegistry::lookup_key("alpine", "3.22"), "3.23");
        let annotated = AnnotatedUpdater::new(RegistrySet::with_single(
            AnnotationSource::PyPi,
            Arc::new(MockRegistry::new("pypi").with_version("uv", "0.10.0")),
        ));
        for dry_run in [true, false] {
            let result = update_with_annotations(
                &DockerUpdater::new(),
                &annotated,
                &path,
                &docker,
                UpdateOptions::new(dry_run, false),
            )
            .await
            .unwrap();
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            assert!(result.warnings.is_empty(), "{:?}", result.warnings);
            assert_eq!(result.updated.len(), 3);
            assert_eq!(result.updated[1].3, Some(3));
            assert_eq!(result.updated[2].3, Some(5));
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                if dry_run {
                    content.to_string()
                } else {
                    content
                        .replace("alpine:3.22", "alpine:3.23")
                        .replace("0.9.30", "0.10.0")
                }
            );
        }
    }

    #[test]
    fn parses_multistage_dockerfiles_and_preserves_registry_ports() {
        let updater = DockerUpdater::new();
        let content = "FROM --platform=$BUILDPLATFORM rust:1.90-alpine AS builder\nFROM registry.example.com:5000/team/app:2.4.1\nFROM scratch\n";
        let (dependencies, warnings) = updater.parse_dockerfile(content);
        assert!(warnings.is_empty());
        assert_eq!(dependencies.len(), 2);
        assert_eq!(dependencies[0].image, "rust");
        assert_eq!(dependencies[0].version, "1.90-alpine");
        assert_eq!(dependencies[1].image, "registry.example.com:5000/team/app");
        assert_eq!(dependencies[1].version, "2.4.1");
    }

    #[test]
    fn parses_compose_images_only_below_services_and_supports_variable_defaults() {
        let updater = DockerUpdater::new();
        let content = "name: demo\nservices:\n  api:\n    image: ${API_IMAGE:-ghcr.io/acme/api:1.2.3}\n  db:\n    image: 'postgres:17.4' # pinned\nvolumes:\n  image: ignored:1.0\n";
        let (dependencies, warnings) = updater.parse_compose(content);
        assert!(warnings.is_empty());
        assert_eq!(dependencies.len(), 2);
        assert_eq!(dependencies[0].image, "ghcr.io/acme/api");
        assert_eq!(dependencies[0].version, "1.2.3");
        assert_eq!(dependencies[1].image, "postgres");
        assert_eq!(dependencies[1].version, "17.4");
    }

    #[test]
    fn approved_rewrite_changes_only_the_version_token() {
        let updater = DockerUpdater::new();
        let content = "services:\n  api:\n    image: ${API_IMAGE:-ghcr.io/acme/api:1.2.3} # keep\n";
        let updated = updater
            .apply_approved_update(
                content,
                FileType::DockerCompose,
                "ghcr.io/acme/api",
                "1.2.3",
                "1.3.0",
                Some(3),
            )
            .unwrap();
        assert_eq!(
            updated,
            "services:\n  api:\n    image: ${API_IMAGE:-ghcr.io/acme/api:1.3.0} # keep\n"
        );
    }

    #[tokio::test]
    async fn update_obeys_bump_ceiling_and_writes_compatible_channel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Dockerfile");
        std::fs::write(&path, "FROM rust:1.90-alpine\nFROM alpine:3.22\n").unwrap();
        let registry = MockRegistry::new("docker")
            .with_version(
                &DockerRegistry::lookup_key("rust", "1.90-alpine"),
                "1.98-alpine",
            )
            .with_version(&DockerRegistry::lookup_key("alpine", "3.22"), "4.0");
        let options = UpdateOptions::new(false, false).with_bump_filter(super::super::BumpFilter {
            major: false,
            minor: true,
            patch: true,
        });
        let result = DockerUpdater::new()
            .update(&path, &registry, options)
            .await
            .unwrap();
        assert_eq!(result.updated[0].0, "rust");
        assert_eq!(result.capped[0].package, "alpine");
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "FROM rust:1.98-alpine\nFROM alpine:3.22\n"
        );
    }

    #[test]
    fn a_digest_belongs_to_the_version_and_variable_froms_are_reported() {
        let updater = DockerUpdater::new().with_verbose(true);
        let (dependencies, warnings) = updater.parse_dockerfile(&format!(
            "ARG BASE=alpine:3.22\nFROM $BASE\nFROM alpine:3.22@{OLD}\n"
        ));
        assert_eq!(warnings.len(), 1);
        assert_eq!(dependencies.len(), 1);
        assert_eq!(dependencies[0].version, format!("3.22@{OLD}"));
    }

    #[test]
    fn approved_rewrite_preserves_crlf() {
        let updater = DockerUpdater::new();
        let content = "FROM alpine:3.22\r\nRUN true\r\n";
        let updated = updater
            .apply_approved_update(
                content,
                FileType::Dockerfile,
                "alpine",
                "3.22",
                "3.23",
                Some(1),
            )
            .unwrap();
        assert_eq!(updated, "FROM alpine:3.23\r\nRUN true\r\n");
    }

    #[test]
    fn mixed_line_endings_do_not_move_an_edit() {
        let content = "FROM alpine:3.22\r\nFROM alpine:3.22\nFROM alpine:3.22\r\nFROM alpine:3.22";
        let updated = DockerUpdater::new()
            .apply_approved_update(
                content,
                FileType::Dockerfile,
                "alpine",
                "3.22",
                "3.23",
                Some(3),
            )
            .unwrap();
        assert_eq!(
            updated,
            "FROM alpine:3.22\r\nFROM alpine:3.22\nFROM alpine:3.23\r\nFROM alpine:3.22"
        );
    }

    #[tokio::test]
    async fn a_package_the_filter_leaves_out_is_not_counted_as_current() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Dockerfile");
        std::fs::write(&path, "FROM rust:1.90\nFROM alpine:3.22\n").unwrap();
        let registry = MockRegistry::new("docker")
            .with_version(&DockerRegistry::lookup_key("alpine", "3.22"), "3.22");
        let mut options = UpdateOptions::new(true, false);
        options.packages = vec!["alpine".to_string()];
        let result = DockerUpdater::new()
            .update(&path, &registry, options)
            .await
            .unwrap();
        assert_eq!(result.unchanged, 1);
    }

    #[tokio::test]
    async fn a_number_glued_to_its_variant_is_held_by_the_cooldown() {
        let now = chrono::Utc::now();
        let key = DockerRegistry::lookup_key("acme/app", "9jdk");
        let registry = latest("9jdk", "11jdk")
            .with_version_meta(
                &key,
                "10jdk",
                Some(now - chrono::Duration::days(30)),
                false,
                false,
            )
            .with_version_meta(
                &key,
                "11jdk",
                Some(now - chrono::Duration::days(1)),
                false,
                false,
            );
        let mut options = UpdateOptions::new(false, false);
        options.cooldown_policy = Some(
            crate::cooldown::CooldownPolicy {
                default: chrono::Duration::days(7),
                ..Default::default()
            }
            .into(),
        );
        options.cooldown_now = Some(now);
        let (target, result) = resolve("9jdk", &registry, &options).await;
        assert_eq!(target.as_deref(), Some("10jdk"));
        assert_eq!(result.held_back.len(), 1);
    }

    #[tokio::test]
    async fn a_cooldown_does_not_confine_a_tag_to_its_major() {
        let now = chrono::Utc::now();
        let key = DockerRegistry::lookup_key("acme/app", "1.2.3");
        let mut registry = latest("1.2.3", "2.0.0");
        for version in ["1.3.0", "2.0.0"] {
            registry = registry.with_version_meta(
                &key,
                version,
                Some(now - chrono::Duration::days(30)),
                false,
                false,
            );
        }
        let mut options = UpdateOptions::new(false, false);
        options.cooldown_policy = Some(
            crate::cooldown::CooldownPolicy {
                default: chrono::Duration::days(7),
                ..Default::default()
            }
            .into(),
        );
        options.cooldown_now = Some(now);
        let (target, _) = resolve("1.2.3", &registry, &options).await;
        assert_eq!(target.as_deref(), Some("2.0.0"));
    }

    const OLD: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NEW: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    async fn resolve(
        version: &str,
        registry: &MockRegistry,
        options: &UpdateOptions,
    ) -> (Option<String>, UpdateResult) {
        let mut result = UpdateResult::default();
        let target =
            resolve_image("acme/app", version, Some(1), registry, options, &mut result).await;
        (target, result)
    }

    fn latest(tag: &str, latest: &str) -> MockRegistry {
        MockRegistry::new("docker")
            .with_version(&DockerRegistry::lookup_key("acme/app", tag), latest)
    }

    #[tokio::test]
    async fn a_newer_tag_brings_its_own_digest() {
        let registry = latest("1.2", "1.3").with_resolved_ref("acme/app", "1.3", NEW);
        let options = UpdateOptions::new(false, false);
        let (target, result) = resolve(&format!("1.2@{OLD}"), &registry, &options).await;
        assert_eq!(target.unwrap(), format!("1.3@{NEW}"));
        assert_eq!(result.updated.len(), 1);

        // Without the digest there is nothing safe to write.
        let registry = latest("1.2", "1.3").with_unavailable_ref("acme/app", "1.3");
        let (target, result) = resolve(&format!("1.2@{OLD}"), &registry, &options).await;
        assert_eq!(target, None);
        assert!(result.updated.is_empty());
        assert_eq!(result.errors.len(), 1);
    }

    #[tokio::test]
    async fn a_rebuilt_tag_refreshes_its_digest_and_an_unchanged_one_does_not() {
        let options = UpdateOptions::new(false, false);
        for tag in ["1.2", "latest"] {
            let registry = latest(tag, tag).with_resolved_ref("acme/app", tag, NEW);
            let (target, _) = resolve(&format!("{tag}@{OLD}"), &registry, &options).await;
            assert_eq!(target.unwrap(), format!("{tag}@{NEW}"));
            let (target, result) = resolve(&format!("{tag}@{NEW}"), &registry, &options).await;
            assert_eq!(target, None);
            assert_eq!(result.unchanged, 1);
        }
    }

    #[tokio::test]
    async fn versions_that_name_no_channel_are_reported_without_a_lookup() {
        let registry = MockRegistry::new("docker");
        let options = UpdateOptions::new(false, false);
        for (version, reason) in [
            (OLD.to_string(), "digest-pin"),
            ("1.2@sha512:abc".to_string(), "digest-pin"),
            ("latest".to_string(), "floating-tag"),
        ] {
            let (target, result) = resolve(&version, &registry, &options).await;
            assert_eq!(target, None);
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            assert_eq!(result.skipped[0].reason, reason, "{version}");
        }
    }

    #[tokio::test]
    async fn a_digest_refresh_waits_for_the_cooldown_on_the_tag() {
        let now = chrono::Utc::now();
        let key = DockerRegistry::lookup_key("acme/app", "latest");
        let policy = |strict| crate::cooldown::CooldownPolicy {
            default: chrono::Duration::days(7),
            strict,
            ..Default::default()
        };
        let options = |strict| {
            let mut options = UpdateOptions::new(false, false);
            options.cooldown_policy = Some(policy(strict).into());
            options.cooldown_now = Some(now);
            options
        };
        let dated = |days| {
            MockRegistry::new("docker")
                .with_resolved_ref("acme/app", "latest", NEW)
                .with_version_meta(
                    &key,
                    "latest",
                    Some(now - chrono::Duration::days(days)),
                    false,
                    false,
                )
        };
        let current = format!("latest@{OLD}");
        let (target, result) = resolve(&current, &dated(1), &options(false)).await;
        assert_eq!(target, None);
        assert_eq!(result.skipped_by_cooldown[0].2, format!("latest@{NEW}"));
        let (target, _) = resolve(&current, &dated(8), &options(true)).await;
        assert_eq!(target.unwrap(), format!("latest@{NEW}"));

        let undated = MockRegistry::new("docker").with_resolved_ref("acme/app", "latest", NEW);
        assert!(
            resolve(&current, &undated, &options(false))
                .await
                .0
                .is_some()
        );
        assert!(
            resolve(&current, &undated, &options(true))
                .await
                .0
                .is_none()
        );
        let down = MockRegistry::new("docker")
            .with_resolved_ref("acme/app", "latest", NEW)
            .with_unavailable_versions(&key);
        assert!(resolve(&current, &down, &options(false)).await.0.is_some());
        let (target, result) = resolve(&current, &down, &options(true)).await;
        assert_eq!(target, None);
        assert_eq!(result.errors.len(), 1);
        assert!(!result.errors[0].contains('\u{1f}'), "{:?}", result.errors);
    }

    #[tokio::test]
    async fn a_pinned_tag_keeps_the_digest_form() {
        let registry = MockRegistry::new("docker").with_resolved_ref("acme/app", "1.1", NEW);
        let options = |pin: &str| {
            let mut options = UpdateOptions::new(false, false);
            options.config = Some(std::sync::Arc::new(
                toml::from_str(&format!("[pin]\n\"acme/app\" = \"{pin}\"\n")).unwrap(),
            ));
            options
        };
        let current = format!("1.2@{OLD}");
        let (target, result) = resolve(&current, &registry, &options("1.1")).await;
        assert_eq!(target.unwrap(), format!("1.1@{NEW}"));
        assert_eq!(result.pinned.len(), 1);
        let (target, result) = resolve(&current, &registry, &options("1.2")).await;
        assert_eq!(target, None);
        assert_eq!(result.unchanged, 1);

        // `acme/app:@sha256:…` and `acme/app:sha256:…` are no references, so a
        // digest alone cannot say what to write, not even for the image that
        // already has it.
        for version in ["1.2", &current] {
            for pin in [
                NEW.to_string(),
                format!("@{NEW}"),
                OLD.to_string(),
                "1.3@sha256:deadbeef".to_string(),
                "1.3 beta".to_string(),
            ] {
                let (target, result) = resolve(version, &registry, &options(&pin)).await;
                assert_eq!(target, None, "{version} {pin}");
                assert!(result.pinned.is_empty(), "{version} {pin}");
                assert_eq!(result.skipped[0].status, SkipStatus::Blocked);
                assert_eq!(result.skipped[0].reason, "digest-pin");
            }
        }
    }

    #[tokio::test]
    async fn a_held_tag_still_gets_its_own_rebuild() {
        let now = chrono::Utc::now();
        let registry = latest("1.2", "2.0")
            .with_resolved_ref("acme/app", "1.2", NEW)
            .with_version_meta(
                &DockerRegistry::lookup_key("acme/app", "1.2"),
                "2.0",
                Some(now - chrono::Duration::days(1)),
                false,
                false,
            )
            .with_version_meta(
                &DockerRegistry::lookup_key("acme/app", "1.2"),
                "1.2",
                Some(now - chrono::Duration::days(30)),
                false,
                false,
            );
        let capped = UpdateOptions::new(false, false).with_bump_filter(super::super::BumpFilter {
            major: false,
            minor: true,
            patch: true,
        });
        let mut cooling = UpdateOptions::new(false, false);
        cooling.cooldown_policy = Some(
            crate::cooldown::CooldownPolicy {
                default: chrono::Duration::days(7),
                ..Default::default()
            }
            .into(),
        );
        cooling.cooldown_now = Some(now);
        for options in [&capped, &cooling] {
            let (target, result) = resolve(&format!("1.2@{OLD}"), &registry, options).await;
            assert_eq!(target, Some(format!("1.2@{NEW}")));
            assert_eq!(result.capped.len() + result.skipped_by_cooldown.len(), 1);
            let (target, result) = resolve(&format!("1.2@{NEW}"), &registry, options).await;
            assert_eq!(target, None);
            assert_eq!(result.unchanged, 0, "a newer tag is waiting");
        }
    }

    #[tokio::test]
    async fn a_prerelease_channel_moves_once_its_cooldown_has_passed() {
        let now = chrono::Utc::now();
        let registry = latest("1.2-rc", "1.3-rc").with_version_meta(
            &DockerRegistry::lookup_key("acme/app", "1.2-rc"),
            "1.3-rc",
            Some(now - chrono::Duration::days(30)),
            false,
            true,
        );
        let mut options = UpdateOptions::new(false, false);
        options.cooldown_policy = Some(
            crate::cooldown::CooldownPolicy {
                default: chrono::Duration::days(7),
                ..Default::default()
            }
            .into(),
        );
        options.cooldown_now = Some(now);
        let (target, result) = resolve("1.2-rc", &registry, &options).await;
        assert_eq!(target.as_deref(), Some("1.3-rc"));
        assert!(result.skipped_by_cooldown.is_empty());
    }

    #[test]
    fn an_annotation_above_several_assignments_is_malformed() {
        let outcomes =
            dockerfile_annotations("# upd: docker alpine\nENV BASE=3.20 OTHER=alpine:3.20\n");
        assert!(matches!(outcomes[0], ParseOutcome::Malformed(_)));
        assert!(matches!(outcomes[1], ParseOutcome::None));
        // `BASE` is empty here, not `OTHER=alpine:3.20`.
        let outcomes =
            dockerfile_annotations("# upd: docker alpine\nENV BASE= OTHER=alpine:3.20\n");
        assert!(matches!(outcomes[0], ParseOutcome::Malformed(_)));
    }

    #[test]
    fn only_a_services_own_image_key_names_its_image() {
        let content = "services:\n  app:\n    environment:\n      image: redis:6379\n    image: nginx:1.24\n    labels:\n        image: postgres:16\n\n  db:\n      image: mariadb:11.4\n";
        let (dependencies, warnings) = DockerUpdater::new().parse_compose(content);
        let found: Vec<_> = dependencies.iter().map(|d| d.image.as_str()).collect();
        assert_eq!(found, ["nginx", "mariadb"]);
        assert!(warnings.is_empty());
    }

    #[test]
    fn jinja_templates_are_parsed_like_the_compose_files_they_render() {
        let content = "services:\n{% if tunnel %}\n  tunnel:\n    image: cloudflare/cloudflared:{{ tunnel_tag | default('2026.10.5') }}\n{% endif %}\n  cadvisor:\n    image: {{ prefix | default('') }}ghcr.io/google/cadvisor:v0.60.6\n  web:\n    image: {{ web_image }}\n  cache:\n    image: acme/cache:{{ cache_tag }}\n";
        let (dependencies, warnings) = DockerUpdater::new().parse_compose(content);
        let found: Vec<_> = dependencies
            .iter()
            .map(|d| (d.image.as_str(), d.version.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("cloudflare/cloudflared", "2026.10.5"),
                ("ghcr.io/google/cadvisor", "v0.60.6")
            ]
        );
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].starts_with("line 9:"), "{warnings:?}");
        assert!(
            warnings[0].contains("# upd: docker <image>"),
            "{warnings:?}"
        );
        for name in [
            "docker-compose.yml.j2",
            "compose.prod.yaml.jinja2",
            "compose.yml.jinja",
        ] {
            assert_eq!(
                FileType::detect(std::path::Path::new(name)),
                Some(FileType::DockerCompose),
                "{name}"
            );
        }
        assert_eq!(
            FileType::detect(std::path::Path::new("values.yml.j2")),
            None
        );
    }

    #[test]
    fn only_plain_numeric_tags_can_be_aligned() {
        assert!(is_alignable("1.2-alpine"));
        for version in ["latest", &format!("1.2@{OLD}"), OLD] {
            assert!(!is_alignable(version), "{version}");
        }
    }

    #[tokio::test]
    async fn docker_annotations_update_variables_in_any_file() {
        use crate::updater::{AnnotatedUpdater, RegistrySet, update_with_annotations};
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let registry = || {
            MockRegistry::new("docker")
                .with_version(&DockerRegistry::lookup_key("acme/app", "1.2"), "2.0")
                .with_resolved_ref("acme/app", "latest", NEW)
        };
        let annotated = || {
            AnnotatedUpdater::new(RegistrySet::with_single(
                AnnotationSource::Docker,
                Arc::new(registry()),
            ))
        };
        let path = dir.path().join("vars.yml");
        let content = format!(
            "app: \"1.2\" # upd: docker acme/app\nimage: acme/app:1.2 # upd: docker acme/app\nrolling: latest@{OLD} # upd: docker acme/app\n"
        );
        std::fs::write(&path, &content).unwrap();
        let options = UpdateOptions::new(false, false);
        let result = annotated()
            .update(&path, &registry(), options)
            .await
            .unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            content.replace("1.2", "2.0").replace(OLD, NEW)
        );
        assert_eq!(result.updated.len(), 3);
        for index in 0..3 {
            assert_eq!(result.update_context[&index].lang, Lang::Docker);
        }

        let path = dir.path().join("Dockerfile");
        std::fs::write(
            &path,
            "# upd: docker acme/app\nARG BASE=acme/app:1.2\nFROM $BASE\n",
        )
        .unwrap();
        let result = update_with_annotations(
            &DockerUpdater::new(),
            &annotated(),
            &path,
            &registry(),
            UpdateOptions::new(false, false),
        )
        .await
        .unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# upd: docker acme/app\nARG BASE=acme/app:2.0\nFROM $BASE\n"
        );
    }
}
