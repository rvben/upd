use super::{
    CooldownOutcome, FileType, Lang, OwnsLines, ParsedDependency, SkipStatus, SkippedUpdate,
    UpdateOptions, UpdateResult, Updater, apply_cooldown, downgrade_warning, read_file_safe,
    write_file_atomic,
};
use crate::annotation::{ParseOutcome, is_version_token, parse_line};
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
    tag: String,
    line_idx: usize,
    tag_range: Range<usize>,
    digest_pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ImageReference {
    image: String,
    tag: String,
    tag_range: Range<usize>,
    digest_pinned: bool,
}

pub struct DockerUpdater {
    from_re: Regex,
    compose_image_re: Regex,
    verbose: bool,
}

impl DockerUpdater {
    pub fn new() -> Self {
        Self {
            from_re: Regex::new(r"(?i)^\s*FROM\s+(?:--platform=\S+\s+)?(\S+)")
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

    fn parse_reference(value: &str) -> Option<ImageReference> {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("scratch") {
            return None;
        }
        let quote_len = usize::from(
            (trimmed.starts_with('"') && trimmed.ends_with('"'))
                || (trimmed.starts_with('\'') && trimmed.ends_with('\'')),
        );
        let unquoted = if quote_len == 1 {
            &trimmed[1..trimmed.len() - 1]
        } else {
            trimmed
        };

        // Compose commonly wraps the default reference in ${NAME:-...}. The
        // default is the dependency declaration; a runtime override remains a
        // runtime concern and is deliberately untouched.
        let (reference, wrapper_offset) = if unquoted.starts_with("${")
            && unquoted.ends_with('}')
            && let Some(default_at) = unquoted.find(":-")
        {
            (
                &unquoted[default_at + 2..unquoted.len() - 1],
                default_at + 2,
            )
        } else {
            (unquoted, 0)
        };

        // A variable inside a Dockerfile FROM expression needs its ARG
        // declaration updated, not the FROM line. That composed form is
        // reported separately rather than partly rewritten here.
        if reference.contains('$') || reference.chars().any(char::is_whitespace) {
            return None;
        }

        let (without_digest, digest_pinned) = match reference.rsplit_once('@') {
            Some((base, digest)) if digest.starts_with("sha256:") => (base, true),
            _ => (reference, false),
        };
        let last_slash = without_digest.rfind('/');
        let colon = without_digest.rfind(':')?;
        if last_slash.is_some_and(|slash| colon < slash) {
            return None;
        }
        let image = &without_digest[..colon];
        let tag = &without_digest[colon + 1..];
        if image.is_empty() || tag.is_empty() {
            return None;
        }
        let leading_ws = value.len() - value.trim_start().len();
        let tag_start = leading_ws + quote_len + wrapper_offset + colon + 1;
        Some(ImageReference {
            image: image.to_string(),
            tag: tag.to_string(),
            tag_range: tag_start..tag_start + tag.len(),
            digest_pinned,
        })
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
            if value.contains('$') {
                if self.verbose {
                    warnings.push(format!(
                        "line {}: variable-based FROM references are not rewritten; pin the complete image reference directly",
                        line_idx + 1
                    ));
                }
                continue;
            }
            let Some(reference) = Self::parse_reference(value) else {
                continue;
            };
            dependencies.push(DockerDependency {
                image: reference.image,
                tag: reference.tag,
                line_idx,
                tag_range: (reference_match.start() + reference.tag_range.start)
                    ..(reference_match.start() + reference.tag_range.end),
                digest_pinned: reference.digest_pinned,
            });
        }
        (dependencies, warnings)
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
            if trimmed.is_empty() || trimmed.starts_with('#') {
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
            let Some(reference) = Self::parse_reference(value_match.as_str()) else {
                if value_match.as_str().contains('$') && !value_match.as_str().contains(":-") {
                    warnings.push(format!(
                        "line {}: runtime-only Compose image variables have no default version to update",
                        line_idx + 1
                    ));
                }
                continue;
            };
            dependencies.push(DockerDependency {
                image: reference.image,
                tag: reference.tag,
                line_idx,
                tag_range: (value_match.start() + reference.tag_range.start)
                    ..(value_match.start() + reference.tag_range.end),
                digest_pinned: reference.digest_pinned,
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
                    start + dependency.tag_range.start..start + dependency.tag_range.end,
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
                && dependency.tag == current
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
                    _ => literal_version_assignment(trimmed),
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

fn literal_version_assignment(line: &str) -> bool {
    let Some((instruction, assignment)) = line.split_once(char::is_whitespace) else {
        return false;
    };
    if !instruction.eq_ignore_ascii_case("ARG") && !instruction.eq_ignore_ascii_case("ENV") {
        return false;
    }
    let Some((name, value)) = assignment.trim().split_once('=') else {
        return false;
    };
    if name.is_empty()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || name.as_bytes()[0].is_ascii_digit()
    {
        return false;
    }
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
        .unwrap_or(value);
    is_version_token(value)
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
            let occurrence = (dependency.image.clone(), dependency.tag.clone());
            if !seen.insert(occurrence) {
                // Every occurrence is still written independently if an update
                // is found, but one duplicate must not issue a second registry
                // request or inflate the update report.
                let replacement = replacements
                    .iter()
                    .find(|(idx, _)| {
                        dependencies[*idx].image == dependency.image
                            && dependencies[*idx].tag == dependency.tag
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
                    dependency.tag.clone(),
                    line_number,
                ));
                continue;
            }
            if dependency.digest_pinned {
                result.skipped.push(SkippedUpdate {
                    package: dependency.image.clone(),
                    current: dependency.tag.clone(),
                    status: SkipStatus::NotExamined,
                    reason: "digest-pin",
                    message: "digest-pinned image updates are not supported; no registry verification was performed"
                        .to_string(),
                    line_number,
                });
                continue;
            }
            if Self::numeric_segments(&dependency.tag).is_none() {
                result.skipped.push(SkippedUpdate {
                    package: dependency.image.clone(),
                    current: dependency.tag.clone(),
                    status: SkipStatus::NotExamined,
                    reason: "floating-tag",
                    message: "floating or non-numeric tags do not define a safe update channel"
                        .to_string(),
                    line_number,
                });
                continue;
            }
            if let Some(pinned) = options.get_pinned_version(&dependency.image) {
                if pinned == dependency.tag {
                    result.unchanged += 1;
                } else if !result.hold_strict_pin(
                    &options,
                    &dependency.image,
                    &dependency.tag,
                    pinned,
                    line_number,
                ) {
                    replacements.push((dependency_idx, pinned.to_string()));
                    result.pinned.push((
                        dependency.image.clone(),
                        dependency.tag.clone(),
                        pinned.to_string(),
                        line_number,
                    ));
                }
                continue;
            }

            let lookup = DockerRegistry::lookup_key(&dependency.image, &dependency.tag);
            let latest = match registry
                .get_latest_version_matching(&lookup, &dependency.tag)
                .await
            {
                Ok(latest) => latest,
                Err(error) => {
                    result
                        .errors
                        .push(format!("{}: {}", dependency.image, error));
                    continue;
                }
            };
            if !Self::is_newer(&dependency.tag, &latest) {
                if latest != dependency.tag {
                    result.warnings.push(downgrade_warning(
                        &dependency.image,
                        &latest,
                        &dependency.tag,
                    ));
                }
                result.unchanged += 1;
                continue;
            }

            // The lookup key already limits the candidates to the tag's own channel.
            let (outcome, note) = apply_cooldown(
                registry,
                &lookup,
                &dependency.tag,
                &latest,
                None,
                is_prerelease_tag(&dependency.tag),
                &options,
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
                    result.errors.push(error);
                    continue;
                }
                CooldownOutcome::Skipped {
                    skipped_version,
                    skipped_published_at,
                } => {
                    result.skipped_by_cooldown.push((
                        dependency.image.clone(),
                        dependency.tag.clone(),
                        skipped_version,
                        skipped_published_at,
                    ));
                    continue;
                }
            };
            if !options.allows_bump(&dependency.tag, &selected) {
                result.record_capped(&dependency.image, &dependency.tag, &selected, line_number);
                continue;
            }
            replacements.push((dependency_idx, selected.clone()));
            result.updated.push((
                dependency.image.clone(),
                dependency.tag.clone(),
                selected.clone(),
                line_number,
            ));
            if let Some((skipped, published_at)) = held_back {
                result.held_back.push((
                    dependency.image.clone(),
                    dependency.tag.clone(),
                    selected,
                    skipped,
                    published_at,
                ));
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
                let is_bumpable =
                    !dependency.digest_pinned && Self::numeric_segments(&dependency.tag).is_some();
                ParsedDependency::new(
                    dependency.image,
                    dependency.tag,
                    Some(dependency.line_idx + 1),
                )
                .with_bumpable(is_bumpable)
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
        assert_eq!(dependencies[0].tag, "1.90-alpine");
        assert_eq!(dependencies[1].image, "registry.example.com:5000/team/app");
        assert_eq!(dependencies[1].tag, "2.4.1");
    }

    #[test]
    fn parses_compose_images_only_below_services_and_supports_variable_defaults() {
        let updater = DockerUpdater::new();
        let content = "name: demo\nservices:\n  api:\n    image: ${API_IMAGE:-ghcr.io/acme/api:1.2.3}\n  db:\n    image: 'postgres:17.4' # pinned\nvolumes:\n  image: ignored:1.0\n";
        let (dependencies, warnings) = updater.parse_compose(content);
        assert!(warnings.is_empty());
        assert_eq!(dependencies.len(), 2);
        assert_eq!(dependencies[0].image, "ghcr.io/acme/api");
        assert_eq!(dependencies[0].tag, "1.2.3");
        assert_eq!(dependencies[1].image, "postgres");
        assert_eq!(dependencies[1].tag, "17.4");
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
    fn digest_pins_and_variable_froms_are_reported_not_rewritten() {
        let updater = DockerUpdater::new().with_verbose(true);
        let (dependencies, warnings) = updater.parse_dockerfile(
            "ARG BASE=alpine:3.22\nFROM $BASE\nFROM alpine:3.22@sha256:deadbeef\n",
        );
        assert_eq!(warnings.len(), 1);
        assert_eq!(dependencies.len(), 1);
        assert!(dependencies[0].digest_pinned);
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

    #[test]
    fn only_a_services_own_image_key_names_its_image() {
        let content = "services:\n  app:\n    environment:\n      image: redis:6379\n    image: nginx:1.24\n    labels:\n        image: postgres:16\n\n  db:\n      image: mariadb:11.4\n";
        let (dependencies, warnings) = DockerUpdater::new().parse_compose(content);
        let found: Vec<_> = dependencies.iter().map(|d| d.image.as_str()).collect();
        assert_eq!(found, ["nginx", "mariadb"]);
        assert!(warnings.is_empty());
    }

    /// The tag written for `acme/app:current` when `candidates`, oldest first
    /// and each with its age in days, wait out a cooldown of a week.
    async fn moved_under_a_weeks_cooldown(current: &str, candidates: &[(&str, i64)]) -> String {
        let now = chrono::Utc::now();
        let key = DockerRegistry::lookup_key("acme/app", current);
        let mut registry =
            MockRegistry::new("docker").with_version(&key, candidates.last().unwrap().0);
        for (tag, days) in candidates {
            registry = registry.with_version_meta(
                &key,
                tag,
                Some(now - chrono::Duration::days(*days)),
                false,
                tag.contains("-rc"),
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
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Dockerfile");
        std::fs::write(&path, format!("FROM acme/app:{current}\n")).unwrap();
        DockerUpdater::new()
            .update(&path, &registry, options)
            .await
            .unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        written.trim().rsplit(':').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn a_cooldown_keeps_the_whole_channel_in_reach() {
        let mut written = Vec::new();
        for (current, candidates) in [
            ("1.2.3", vec![("1.3.0", 30), ("2.0.0", 30)]),
            ("1.2-rc", vec![("1.3-rc", 30)]),
            ("9jdk", vec![("10jdk", 30), ("11jdk", 1)]),
        ] {
            written.push(moved_under_a_weeks_cooldown(current, &candidates).await);
        }
        assert_eq!(written, ["2.0.0", "1.3-rc", "10jdk"]);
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
}
