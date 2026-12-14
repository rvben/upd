//! Container image references as they are written in Dockerfiles, Compose files
//! and the templates that produce them.
//!
//! Pure text work, shared by the Docker updater and by `upd: docker`
//! annotations: no file type, no registry, no options.

use regex::Regex;
use std::ops::Range;
use std::sync::LazyLock;

/// An image and the version it is written at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageReference {
    pub image: String,
    /// What follows the image: `3.22`, `3.22@sha256:…`, or a bare `sha256:…`
    /// for a reference that names a digest and no tag. [`split_version`] takes
    /// it apart.
    pub version: String,
    /// The bytes of the source text that hold `version`.
    pub span: Range<usize>,
}

/// What a value in an image position turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedReference {
    /// No version to follow: empty, `scratch`, an untagged image or a build
    /// stage name.
    None,
    Image(ImageReference),
    /// Part of the reference only exists at run or render time, so the version
    /// in use is not written here.
    Computed,
}

/// Split a written image version into its tag and its digest.
///
/// A tag cannot contain `:` or `@`, so neither half can be mistaken for the
/// other.
pub fn split_version(version: &str) -> (Option<&str>, Option<&str>) {
    match version.split_once('@') {
        Some((tag, digest)) => ((!tag.is_empty()).then_some(tag), Some(digest)),
        None if version.contains(':') => (None, Some(version)),
        None => (Some(version), None),
    }
}

/// Source text with its literal defaults filled in, and where each byte of the
/// result was written.
struct Rendered {
    text: String,
    source: Vec<usize>,
}

impl Rendered {
    /// Fill in `${NAME:-default}` and `{{ name | default('value') }}`. The
    /// default is the declaration a repository carries; an override is a
    /// property of wherever the file is used and is left alone. Every other
    /// expression stays in the text, where the caller recognizes it.
    fn new(value: &str) -> Self {
        static DEFAULTED: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r#"(?x)
                \{\{-?\s* [A-Za-z_][\w.\[\]'"]* \s*\|\s* (?:default|d)\(\s*
                    (?: '([^'\\]*)' | "([^"\\]*)" )
                    \s* (?: ,\s* (?:boolean\s*=\s*)? [Tt]rue \s* )?
                \)\s*-?\}\}
                | \$\{ [A-Za-z_]\w* :?- ([^{}$]*) \}
                "#,
            )
            .expect("the default expression pattern is a compile-time constant")
        });

        let mut rendered = Self {
            text: String::with_capacity(value.len()),
            source: Vec::with_capacity(value.len()),
        };
        let mut copied = 0;
        for captures in DEFAULTED.captures_iter(value) {
            let whole = captures.get(0).expect("a match has a whole");
            rendered.copy(value, copied..whole.start());
            if let Some(default) = (1..=3).find_map(|group| captures.get(group)) {
                rendered.copy(value, default.range());
            }
            copied = whole.end();
        }
        rendered.copy(value, copied..value.len());
        rendered
    }

    fn copy(&mut self, value: &str, range: Range<usize>) {
        self.text.push_str(&value[range.clone()]);
        self.source.extend(range);
    }

    /// The source bytes behind `range`, when they were written in one piece.
    /// Anything else cannot be replaced by one new value.
    fn source_span(&self, range: Range<usize>) -> Option<Range<usize>> {
        let written = &self.source[range];
        let (first, last) = (*written.first()?, *written.last()?);
        (last - first + 1 == written.len()).then_some(first..last + 1)
    }

    /// Whether an expression without a literal default remains.
    fn is_computed(&self) -> bool {
        self.text.contains('$') || self.text.contains("{{") || self.text.contains("{%")
    }

    /// The text without surrounding whitespace and one pair of quotes, with its
    /// offset.
    fn unquoted(&self) -> (usize, &str) {
        let trimmed = self.text.trim();
        let offset = self.text.len() - self.text.trim_start().len();
        for quote in ['"', '\''] {
            if let Some(inner) = trimmed
                .strip_prefix(quote)
                .and_then(|rest| rest.strip_suffix(quote))
            {
                return (offset + 1, inner);
            }
        }
        (offset, trimmed)
    }
}

/// Read `value` as an image reference. Spans are relative to `value`.
pub fn parse(value: &str) -> ParsedReference {
    let rendered = Rendered::new(value);
    let (offset, reference) = rendered.unquoted();
    if rendered.is_computed() {
        return ParsedReference::Computed;
    }
    if reference.is_empty()
        || reference.eq_ignore_ascii_case("scratch")
        || reference.chars().any(char::is_whitespace)
    {
        return ParsedReference::None;
    }

    let (name, digest) = match reference.split_once('@') {
        Some((name, digest)) => (name, Some(digest)),
        None => (reference, None),
    };
    // A colon before the last slash belongs to a registry port.
    let path_start = name.rfind('/').map_or(0, |slash| slash + 1);
    let tag_colon = name[path_start..].find(':').map(|at| path_start + at);
    let (image, version_start) = match (tag_colon, digest) {
        (Some(colon), _) => (&name[..colon], colon + 1),
        (None, Some(_)) => (name, name.len() + 1),
        (None, None) => return ParsedReference::None,
    };
    let version = &reference[version_start..];
    if image.is_empty() || !is_version(version) {
        return ParsedReference::None;
    }
    let start = offset + version_start;
    match rendered.source_span(start..start + version.len()) {
        Some(span) => ParsedReference::Image(ImageReference {
            image: image.to_string(),
            version: version.to_string(),
            span,
        }),
        None => ParsedReference::Computed,
    }
}

/// Whether `version` is a tag, a tag with a digest, or a digest. A digest is
/// told from `image:tag` by its algorithm and length: `redis:7` is an image.
pub fn is_version(version: &str) -> bool {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)^(?:
                [A-Za-z0-9_][A-Za-z0-9_.-]{0,127} (?: @ DIGEST )? | DIGEST
            )$"
            .replace("DIGEST", "(?: sha256:[0-9a-f]{64} | sha512:[0-9a-f]{128} )")
            .as_str(),
        )
        .expect("the image version pattern is a compile-time constant")
    });
    VERSION.is_match(version)
}

/// Where `code`, a line annotated with `package`, holds that image's version.
///
/// The image's own full name wins wherever it appears, which finds it inside a
/// longer command. It is looked for in the line as it renders, so what an
/// expression is glued to counts as part of the reference. Otherwise the line
/// has to assign one value that is a version or an image reference; the
/// reference may name another registry, as a mirror of `package` does. Empty
/// when neither holds.
pub fn annotated_spans(code: &str, package: &str) -> Vec<Range<usize>> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:\{\{.*?\}\}|\$\{[^{}]*\}|[^\s"'`,;()\[\]{}|<>])+"#)
            .expect("the reference token pattern is a compile-time constant")
    });
    static ASSIGNED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"^\s*(?:-\s+)?(?:(?i:export|readonly|arg|env)\s+)?["']?[\w.-]+["']?\s*(?:[:?+]?=|:)\s*(.*?)\s*[,;]?\s*$"#,
        )
        .expect("the assignment pattern is a compile-time constant")
    });

    let mut spans = Vec::new();
    let rendered = Rendered::new(code);
    let text = rendered.text.as_str();
    for (start, _) in text.match_indices(package) {
        let continues_name = text[..start]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '/'));
        if (continues_name && !text[..start].ends_with("://")) || is_glued_expression(text, start) {
            continue;
        }
        let Some(token) = TOKEN.find(&text[start..]) else {
            continue;
        };
        // A shell joins `"alpine:3.20"@sha256:…` into one reference, which no
        // single replacement can keep consistent.
        let after = text[start + token.end()..].trim_start_matches(['"', '\'']);
        if after.starts_with('@') {
            continue;
        }
        if let ParsedReference::Image(reference) = parse(token.as_str())
            && reference.image == package
            && let Some(span) =
                rendered.source_span(start + reference.span.start..start + reference.span.end)
        {
            spans.push(span);
        }
    }
    if !spans.is_empty() {
        return spans;
    }

    let Some(value) = ASSIGNED.captures(code).and_then(|found| found.get(1)) else {
        return spans;
    };
    let rendered = Rendered::new(value.as_str());
    let (offset, text) = rendered.unquoted();
    let span = if rendered.is_computed() {
        None
    } else if is_version(text) {
        rendered.source_span(offset..offset + text.len())
    } else if let ParsedReference::Image(reference) = parse(value.as_str()) {
        Some(reference.span)
    } else {
        None
    };
    spans.extend(span.map(|span| value.start() + span.start..value.start() + span.end));
    spans
}

/// Whether `at` lies inside an expression that the text continues after, so
/// that what is written inside it is only part of a reference.
fn is_glued_expression(text: &str, at: usize) -> bool {
    [("{{", "}}"), ("${", "}")].iter().any(|(open, close)| {
        let Some(start) = text[..at].rfind(open) else {
            return false;
        };
        let Some(end) = text[start..].find(close).map(|end| start + end) else {
            return false;
        };
        end >= at
            && text[end + close.len()..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || "@:._-/{$".contains(ch))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn image(value: &str) -> (String, String, String) {
        match parse(value) {
            ParsedReference::Image(reference) => (
                reference.image,
                reference.version,
                value[reference.span].to_string(),
            ),
            other => panic!("{value}: {other:?}"),
        }
    }

    fn annotated(code: &str, package: &str) -> Vec<String> {
        annotated_spans(code, package)
            .into_iter()
            .map(|span| code[span].to_string())
            .collect()
    }

    #[test]
    fn the_span_covers_the_tag_and_its_digest_wherever_they_are_written() {
        let pinned = format!("3.7.9@{DIGEST}");
        for (value, name, version) in [
            ("alpine:3.22", "alpine", "3.22"),
            (
                "registry.example.com:5000/team/app:2.4.1",
                "registry.example.com:5000/team/app",
                "2.4.1",
            ),
            ("'postgres:17.4'", "postgres", "17.4"),
            (
                "${API_IMAGE:-ghcr.io/acme/api:1.2.3}",
                "ghcr.io/acme/api",
                "1.2.3",
            ),
            ("acme/api:${TAG:-1.2.3}", "acme/api", "1.2.3"),
            (&format!("grafana/loki:{pinned}"), "grafana/loki", &pinned),
            (
                "cloudflare/cloudflared:{{ image_tag | default('2026.10.5') }}",
                "cloudflare/cloudflared",
                "2026.10.5",
            ),
            (
                r#""acme/api:{{- image_tag|d("1.2", true) -}}""#,
                "acme/api",
                "1.2",
            ),
            (
                "{{ prefix | default('') }}ghcr.io/google/cadvisor:v0.60.6",
                "ghcr.io/google/cadvisor",
                "v0.60.6",
            ),
            (&format!("python@{DIGEST}"), "python", DIGEST),
        ] {
            assert_eq!(
                image(value),
                (name.to_string(), version.to_string(), version.to_string()),
                "{value}"
            );
        }
    }

    #[test]
    fn a_version_that_is_not_written_here_is_computed() {
        for value in [
            "registry:{{ registry_version }}",
            "registry:{{ registry_version | default(other) }}",
            "{{ image }}:1.2.3",
            "acme/api:${TAG}",
            "acme/api:$TAG",
            "acme/api:1.{{ minor | default('2') }}",
        ] {
            assert_eq!(parse(value), ParsedReference::Computed, "{value}");
        }
    }

    #[test]
    fn a_reference_without_a_version_is_none() {
        for value in [
            "",
            "scratch",
            "builder",
            "acme/api",
            "localhost:5000/api",
            "\"",
            "acme/api:",
            "not an image:1",
        ] {
            assert_eq!(parse(value), ParsedReference::None, "{value}");
        }
    }

    #[test]
    fn a_version_splits_into_its_tag_and_digest() {
        assert_eq!(split_version("3.22"), (Some("3.22"), None));
        assert_eq!(
            split_version(&format!("latest@{DIGEST}")),
            (Some("latest"), Some(DIGEST))
        );
        assert_eq!(split_version(DIGEST), (None, Some(DIGEST)));
        assert_eq!(split_version(&format!("@{DIGEST}")), (None, Some(DIGEST)));
    }

    #[test]
    fn an_annotated_line_yields_the_named_image_or_its_single_value() {
        let floating = format!("latest@{DIGEST}");
        for (code, package, expected) in [
            ("registry_version: \"3.0.0\" ", "registry", vec!["3.0.0"]),
            ("postgres_tag: 16", "postgres", vec!["16"]),
            ("ARG ALPINE=3.22", "alpine", vec!["3.22"]),
            ("redis: 7.2", "redis", vec!["7.2"]),
            ("BAO ?= 2.6.1 ", "openbao/openbao", vec!["2.6.1"]),
            (
                "tag: \"{{ tag | default('1.2.3') }}\"",
                "acme/api",
                vec!["1.2.3"],
            ),
            (
                "kuma_image: \"louislam/uptime-kuma:2.5.5\"",
                "louislam/uptime-kuma",
                vec!["2.5.5"],
            ),
            (
                "image: registry.example.com/mirror/cadvisor:v0.60.6",
                "ghcr.io/google/cadvisor",
                vec!["v0.60.6"],
            ),
            (
                "docker run --rm -p 80:80 caddy:2.11 caddy version",
                "caddy",
                vec!["2.11"],
            ),
            (
                "docker run acme/caddy:1.0 caddy:2.11 caddy version",
                "caddy",
                vec!["2.11"],
            ),
            ("uses: docker://alpine:3.20 now", "alpine", vec!["3.20"]),
            // Hexadecimal tags are tags, not digests of an algorithm `redis`.
            ("image: redis:7", "docker.io/library/redis", vec!["7"]),
            (
                "image: postgres:16",
                "docker.io/library/postgres",
                vec!["16"],
            ),
            (&format!("tag: {floating}"), "acme/api", vec![&floating]),
            (
                "a: acme/api:1.2 acme/api:1.3",
                "acme/api",
                vec!["1.2", "1.3"],
            ),
            (
                &format!("docker run \"alpine:3.20\"@{DIGEST}"),
                "alpine",
                vec![],
            ),
        ] {
            assert_eq!(annotated(code, package), expected, "{code}");
        }
    }

    #[test]
    fn a_version_split_between_an_expression_and_its_line_is_not_taken_in_part() {
        for code in [
            format!("image: \"{{{{ base | default('alpine:3.20') }}}}@{DIGEST}\""),
            format!("image: \"{{{{ base | default('alpine:3.20') | trim }}}}@{DIGEST}\""),
            format!("IMAGE=${{BASE:-alpine:3.20}}@{DIGEST}"),
            "image: \"{{ base | default('alpine:3.20') }}-slim\"".to_string(),
        ] {
            assert_eq!(annotated(&code, "alpine"), Vec::<String>::new(), "{code}");
        }
        for code in [
            "image: \"{{ base | default('alpine:3.20') }}\"",
            "image: \"{{ base | default('alpine:3.20') | trim }}\"",
            "docker run ${BASE:-alpine:3.20} sh",
        ] {
            assert_eq!(annotated(code, "alpine"), ["3.20"], "{code}");
        }
    }

    #[test]
    fn an_annotated_line_without_one_version_yields_nothing() {
        for code in [
            "image: \"{{ image }}\"",
            "image:",
            "image: \"\"",
            "just words here",
            "image: not-caddy:2.11 other",
            "docker run acme/caddy:2.11 caddy version",
        ] {
            assert_eq!(annotated(code, "caddy"), Vec::<String>::new(), "{code}");
        }
    }
}
