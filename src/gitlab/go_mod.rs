//! What a lock job may change in a `go.mod`. `go mod tidy` rewrites the
//! manifest it relocks: it raises the requirements the updated modules need,
//! adds and drops indirect requirements, raises the `go` line when a module
//! needs a newer Go, and drops a `toolchain` line that line has overtaken.
//! The planned edit therefore cannot be compared byte for byte, so the
//! directives are compared one kind at a time.
//!
//! A `require` may rise above the planned version, appear or go, except that
//! a requirement the plan set stays, at its planned version or higher. The
//! `go` line may only rise, and a `toolchain` line may only go once the `go`
//! line reaches it. Every other directive (`module`, `replace`, `exclude`,
//! `retract`, `godebug`, `tool`, `ignore` and any this module does not know)
//! must be exactly as planned, since a `replace` or `toolchain` decides where
//! code comes from.

use std::cmp::Ordering;
use std::collections::BTreeMap;

/// The `go` line a relock raised, for the merge request to name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoRaised {
    /// The planned `go` version; `None` when the plan had no `go` line.
    pub from: Option<String>,
    pub to: String,
}

/// Checks the lock job's `result` against the `planned` edit of a manifest
/// whose default-branch content is `base`. Returns the raised `go` line, if
/// any, or why the result cannot be published.
pub fn check(base: &str, planned: &str, result: &str) -> Result<Option<GoRaised>, String> {
    let base = ModFile::parse(base).map_err(|error| format!("the original go.mod: {error}"))?;
    let planned =
        ModFile::parse(planned).map_err(|error| format!("the planned go.mod: {error}"))?;
    let result =
        ModFile::parse(result).map_err(|error| format!("the regenerated go.mod: {error}"))?;

    for (verb, planned_lines) in &planned.other {
        if result.other.get(verb) != Some(planned_lines) {
            return Err(format!(
                "the regenerated go.mod changes its {verb} directives, which a relock must leave as planned"
            ));
        }
    }
    if let Some(verb) = result
        .other
        .keys()
        .find(|verb| !planned.other.contains_key(*verb))
    {
        return Err(format!(
            "the regenerated go.mod adds a {verb} directive, which a relock must leave as planned"
        ));
    }

    let raised = match (&planned.go, &result.go) {
        (_, None) if planned.go.is_some() => {
            return Err("the regenerated go.mod drops its go line".to_string());
        }
        (_, None) => None,
        (Some(from), Some(to)) => match compare_go(to, from) {
            Ordering::Less => {
                return Err(format!(
                    "the regenerated go.mod lowers its go line from {from} to {to}"
                ));
            }
            Ordering::Equal => None,
            Ordering::Greater => Some(GoRaised {
                from: Some(from.clone()),
                to: to.clone(),
            }),
        },
        (None, Some(to)) => Some(GoRaised {
            from: None,
            to: to.clone(),
        }),
    };

    match (&planned.toolchain, &result.toolchain) {
        (planned_toolchain, result_toolchain) if planned_toolchain == result_toolchain => {}
        (Some(toolchain), None) => {
            // `go mod tidy` drops a toolchain line the go line has reached.
            let reached = result.go.as_deref().is_some_and(|go| {
                toolchain_version(toolchain)
                    .is_some_and(|version| compare_go(go, version) != Ordering::Less)
            });
            if !reached {
                return Err(format!(
                    "the regenerated go.mod drops its toolchain line ({toolchain}) before its go line reaches it"
                ));
            }
        }
        _ => {
            return Err(
                "the regenerated go.mod adds or changes a toolchain line, which a relock must leave as planned"
                    .to_string(),
            );
        }
    }

    for (module, version) in &planned.require {
        if base.require.get(module) == Some(version) {
            continue;
        }
        match result.require.get(module) {
            None => {
                return Err(format!(
                    "the regenerated go.mod drops the planned requirement {module} {version}"
                ));
            }
            Some(found) if compare_module_versions(found, version) == Ordering::Less => {
                return Err(format!(
                    "the regenerated go.mod requires {module} {found}, below the planned {version}"
                ));
            }
            Some(_) => {}
        }
    }
    Ok(raised)
}

/// The directives of a `go.mod`, comments dropped.
#[derive(Debug, Default)]
struct ModFile {
    go: Option<String>,
    toolchain: Option<String>,
    /// Each required module at the highest version the file names for it.
    require: BTreeMap<String, String>,
    /// Every other directive's lines, each its tokens, sorted per verb.
    other: BTreeMap<String, Vec<Vec<String>>>,
}

impl ModFile {
    fn parse(text: &str) -> Result<Self, String> {
        let mut file = Self::default();
        let mut block: Option<String> = None;
        for (index, line) in text.lines().enumerate() {
            let number = index + 1;
            let tokens = tokens(line).map_err(|error| format!("line {number}: {error}"))?;
            let Some((first, rest)) = tokens.split_first() else {
                continue;
            };
            if let Some(verb) = &block {
                if first == ")" && rest.is_empty() {
                    block = None;
                } else {
                    file.add(verb, tokens.clone())
                        .map_err(|error| format!("line {number}: {error}"))?;
                }
                continue;
            }
            if !is_verb(first) {
                return Err(format!("line {number}: unexpected {first}"));
            }
            match rest {
                [open] if open == "(" => block = Some(first.clone()),
                [] => return Err(format!("line {number}: {first} without arguments")),
                _ => file
                    .add(first, rest.to_vec())
                    .map_err(|error| format!("line {number}: {error}"))?,
            }
        }
        if let Some(verb) = block {
            return Err(format!("the {verb} block is not closed"));
        }
        for lines in file.other.values_mut() {
            lines.sort();
        }
        Ok(file)
    }

    fn add(&mut self, verb: &str, args: Vec<String>) -> Result<(), String> {
        let single =
            |field: &mut Option<String>, args: Vec<String>| match (field.as_ref(), &args[..]) {
                (None, [value]) => {
                    *field = Some(value.clone());
                    Ok(())
                }
                (Some(_), _) => Err(format!("a second {verb} line")),
                _ => Err(format!("{verb} takes one argument")),
            };
        match verb {
            "go" => {
                single(&mut self.go, args)?;
                let go = self.go.as_deref().unwrap_or_default();
                parse_go(go).ok_or_else(|| format!("{go} is not a Go version"))?;
                Ok(())
            }
            "toolchain" => single(&mut self.toolchain, args),
            "require" => {
                let [module, version] = &args[..] else {
                    return Err("require takes a module and a version".to_string());
                };
                module_version(version)
                    .ok_or_else(|| format!("{version} is not a module version"))?;
                let entry = self
                    .require
                    .entry(module.clone())
                    .or_insert_with(|| version.clone());
                if compare_module_versions(version, entry) == Ordering::Greater {
                    *entry = version.clone();
                }
                Ok(())
            }
            _ => {
                self.other.entry(verb.to_string()).or_default().push(args);
                Ok(())
            }
        }
    }
}

/// Whether `word` starts a directive, as Go's own parser reads it.
fn is_verb(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The tokens of one `go.mod` line, comments dropped and quoted strings
/// unquoted.
fn tokens(line: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '/' => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    break;
                }
                let mut word = String::from('/');
                take_word(&mut chars, &mut word);
                tokens.push(word);
            }
            '(' | ')' => {
                chars.next();
                tokens.push(c.to_string());
            }
            '"' => {
                chars.next();
                let mut text = String::new();
                loop {
                    match chars.next() {
                        None => return Err("an unterminated string".to_string()),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(escaped @ ('"' | '\\')) => text.push(escaped),
                            _ => return Err("an escape upd does not read".to_string()),
                        },
                        Some(other) => text.push(other),
                    }
                }
                tokens.push(text);
            }
            '`' => {
                chars.next();
                let mut text = String::new();
                loop {
                    match chars.next() {
                        None => return Err("an unterminated string".to_string()),
                        Some('`') => break,
                        Some(other) => text.push(other),
                    }
                }
                tokens.push(text);
            }
            _ => {
                let mut word = String::new();
                take_word(&mut chars, &mut word);
                tokens.push(word);
            }
        }
    }
    Ok(tokens)
}

fn take_word(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, word: &mut String) {
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || matches!(c, '(' | ')' | '"' | '`') {
            break;
        }
        if c == '/' && word.ends_with('/') {
            // `//` starts a comment even straight after a word.
            word.pop();
            break;
        }
        word.push(c);
        chars.next();
    }
}

/// A module version (`v1.2.3`, a pre-release or pseudo-version, optionally
/// `+incompatible`) as a semantic version.
fn module_version(version: &str) -> Option<semver::Version> {
    let parsed = semver::Version::parse(version.strip_prefix('v')?).ok()?;
    match parsed.build.as_str() {
        "" | "incompatible" => Some(parsed),
        _ => None,
    }
}

/// Orders module versions by semantic version precedence. Callers have
/// checked both parse.
fn compare_module_versions(left: &str, right: &str) -> Ordering {
    match (module_version(left), module_version(right)) {
        (Some(left), Some(right)) => left.cmp_precedence(&right),
        _ => Ordering::Equal,
    }
}

/// A Go version as `go/version` reads it: `1.21` (a language version),
/// `1.21rc1` (a pre-release) or `1.21.0` (a release).
#[derive(Debug, PartialEq, Eq)]
struct GoVersion<'a> {
    major: &'a str,
    minor: &'a str,
    patch: &'a str,
    kind: &'a str,
    pre: &'a str,
}

/// The Go version a toolchain name such as `go1.22.5` or `go1.22.5-custom`
/// stands for, as `gover.FromToolchain` reads it; `None` for a name it
/// cannot read.
fn toolchain_version(toolchain: &str) -> Option<&str> {
    if toolchain.contains(['/', '\\']) {
        return None;
    }
    let version = toolchain.strip_prefix("go")?;
    let version = version.split([' ', '\t', '-']).next().unwrap_or(version);
    parse_go(version).map(|_| version)
}

fn parse_go(version: &str) -> Option<GoVersion<'_>> {
    // A number has no unnecessary leading zero, as in `gover`.
    let digits = |text: &str| {
        !text.is_empty()
            && text.bytes().all(|b| b.is_ascii_digit())
            && (text == "0" || !text.starts_with('0'))
    };
    let (major, rest) = version.split_once('.')?;
    if !digits(major) {
        return None;
    }
    let minor_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let (minor, rest) = rest.split_at(minor_end);
    if !digits(minor) {
        return None;
    }
    let mut parsed = GoVersion {
        major,
        minor,
        patch: "",
        kind: "",
        pre: "",
    };
    if let Some(patch) = rest.strip_prefix('.') {
        if !digits(patch) {
            return None;
        }
        parsed.patch = patch;
    } else if !rest.is_empty() {
        let kind_end = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let (kind, pre) = rest.split_at(kind_end);
        if !matches!(kind, "alpha" | "beta" | "rc") || !digits(pre) {
            return None;
        }
        parsed.kind = kind;
        parsed.pre = pre;
    } else if minor.len() < 2 || (minor.len() == 2 && minor < "21") {
        // Before Go 1.21 a missing patch number means `.0`.
        parsed.patch = "0";
    }
    Some(parsed)
}

/// Orders Go versions as `go/version.Compare` does: `1.21` before `1.21rc1`
/// before `1.21.0`. Callers have checked both parse.
fn compare_go(left: &str, right: &str) -> Ordering {
    let (Some(left), Some(right)) = (parse_go(left), parse_go(right)) else {
        return Ordering::Equal;
    };
    // Numbers without leading zeros order by length, then digit by digit; an
    // absent number orders first.
    let number = |a: &str, b: &str| a.len().cmp(&b.len()).then_with(|| a.cmp(b));
    number(left.major, right.major)
        .then_with(|| number(left.minor, right.minor))
        .then_with(|| number(left.patch, right.patch))
        .then_with(|| left.kind.cmp(right.kind))
        .then_with(|| number(left.pre, right.pre))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "module example.test/app

go 1.22

toolchain go1.22.5

require (
\tgithub.com/acme/cli v1.7.0
\tgolang.org/x/text v0.14.0
)

require github.com/acme/flags v1.0.5 // indirect

replace github.com/acme/old => github.com/acme/new v1.0.0
";

    /// The plan raises two direct requirements.
    fn planned() -> String {
        BASE.replace("cli v1.7.0", "cli v1.10.1")
            .replace("text v0.14.0", "text v0.45.0")
    }

    /// What `go mod tidy` wrote for the plan in a real run: the go line
    /// raised past the toolchain line, which it dropped, and an indirect
    /// requirement raised.
    fn tidied() -> String {
        planned()
            .replace("go 1.22\n\ntoolchain go1.22.5\n", "go 1.26.0\n")
            .replace("flags v1.0.5", "flags v1.0.9")
    }

    #[test]
    fn a_tidied_relock_is_accepted_and_names_the_raised_go_line() {
        assert_eq!(
            check(BASE, &planned(), &tidied()),
            Ok(Some(GoRaised {
                from: Some("1.22".to_string()),
                to: "1.26.0".to_string()
            }))
        );
    }

    #[test]
    fn a_relock_that_changes_only_requirements_raises_nothing() {
        let result = planned().replace("flags v1.0.5", "flags v1.0.9");
        assert_eq!(check(BASE, &planned(), &result), Ok(None));
    }

    #[test]
    fn formatting_comments_and_indirect_moves_are_not_changes() {
        let result = "// rewritten by go mod tidy
module example.test/app // the app

go 1.22
toolchain go1.22.5

require github.com/acme/cli v1.10.1
require (
\tgolang.org/x/text v0.45.0
\tgithub.com/acme/flags v1.0.5
\tgithub.com/acme/extra v0.3.0 // indirect
)
replace (
\tgithub.com/acme/old => github.com/acme/new v1.0.0
)
";
        assert_eq!(check(BASE, &planned(), result), Ok(None));
    }

    #[test]
    fn a_requirement_the_plan_left_alone_may_go() {
        let result = planned().replace("require github.com/acme/flags v1.0.5 // indirect\n", "");
        assert_eq!(check(BASE, &planned(), &result), Ok(None));
    }

    #[test]
    fn a_planned_requirement_must_stay_at_its_planned_version_or_higher() {
        let lowered = tidied().replace("text v0.45.0", "text v0.44.0");
        let error = check(BASE, &planned(), &lowered).unwrap_err();
        assert!(
            error.contains("golang.org/x/text v0.44.0, below the planned v0.45.0"),
            "{error}"
        );

        let raised = tidied().replace("text v0.45.0", "text v0.46.0");
        assert!(check(BASE, &planned(), &raised).is_ok());

        let dropped = tidied().replace("\tgolang.org/x/text v0.45.0\n", "");
        let error = check(BASE, &planned(), &dropped).unwrap_err();
        assert!(
            error.contains("drops the planned requirement golang.org/x/text v0.45.0"),
            "{error}"
        );
    }

    /// A pre-release orders before its release, and a pseudo-version before
    /// the release it precedes.
    #[test]
    fn module_versions_order_by_semantic_precedence() {
        for (lower, higher) in [
            ("v1.2.3-rc.1", "v1.2.3"),
            ("v0.0.0-20240101000000-abcdefabcdef", "v0.1.0"),
            ("v1.9.0", "v1.10.0"),
            ("v2.0.0+incompatible", "v2.0.1+incompatible"),
        ] {
            assert_eq!(
                compare_module_versions(lower, higher),
                Ordering::Less,
                "{lower} < {higher}"
            );
        }
        assert_eq!(
            compare_module_versions("v1.0.0", "v1.0.0+incompatible"),
            Ordering::Equal
        );
    }

    #[test]
    fn the_go_line_may_rise_but_not_fall_or_go() {
        let lowered = planned().replace("go 1.22\n", "go 1.21\n");
        let error = check(BASE, &planned(), &lowered).unwrap_err();
        assert!(
            error.contains("lowers its go line from 1.22 to 1.21"),
            "{error}"
        );

        let dropped = planned().replace("go 1.22\n", "");
        assert!(
            check(BASE, &planned(), &dropped)
                .unwrap_err()
                .contains("drops its go line")
        );

        let without = planned().replace("go 1.22\n\ntoolchain go1.22.5\n", "");
        let added = without.replace(
            "module example.test/app\n",
            "module example.test/app\n\ngo 1.21\n",
        );
        assert_eq!(
            check(BASE, &without, &added),
            Ok(Some(GoRaised {
                from: None,
                to: "1.21".to_string()
            }))
        );
    }

    #[test]
    fn go_versions_order_as_go_does() {
        for (lower, higher) in [
            ("1.21", "1.21rc1"),
            ("1.21rc1", "1.21.0"),
            ("1.21beta2", "1.21rc1"),
            ("1.21.9", "1.21.10"),
            ("1.9", "1.10"),
            ("1.22", "1.22.0"),
            ("1.20.0", "1.20.1"),
        ] {
            assert_eq!(
                compare_go(lower, higher),
                Ordering::Less,
                "{lower} < {higher}"
            );
            assert_eq!(
                compare_go(higher, lower),
                Ordering::Greater,
                "{higher} > {lower}"
            );
        }
        // Before 1.21 a missing patch number is `.0`.
        assert_eq!(compare_go("1.20", "1.20.0"), Ordering::Equal);
        for invalid in [
            "",
            "1",
            "go1.21",
            "1.21.x",
            "1.21gamma1",
            "1.21rc",
            "1.022",
            "01.22",
            "1.22.01",
            "1.21rc01",
        ] {
            assert!(parse_go(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn a_toolchain_line_goes_only_once_the_go_line_reaches_it() {
        let early = planned()
            .replace("go 1.22\n", "go 1.22.3\n")
            .replace("toolchain go1.22.5\n", "");
        let error = check(BASE, &planned(), &early).unwrap_err();
        assert!(
            error.contains("drops its toolchain line (go1.22.5)"),
            "{error}"
        );

        let reached = planned()
            .replace("go 1.22\n", "go 1.22.5\n")
            .replace("toolchain go1.22.5\n", "");
        assert!(check(BASE, &planned(), &reached).is_ok());

        // A custom suffix names the same Go, as `gover.FromToolchain` reads it.
        let custom = planned().replace("toolchain go1.22.5", "toolchain go1.22.5-custom");
        let tidied = custom
            .replace("go 1.22\n", "go 1.22.5\n")
            .replace("toolchain go1.22.5-custom\n", "");
        assert!(check(BASE, &custom, &tidied).is_ok());

        // A toolchain name Go cannot read is never reached.
        let unreadable = planned().replace("toolchain go1.22.5", "toolchain gox");
        let dropped = unreadable
            .replace("go 1.22\n", "go 1.99.0\n")
            .replace("toolchain gox\n", "");
        let error = check(BASE, &unreadable, &dropped).unwrap_err();
        assert!(error.contains("drops its toolchain line (gox)"), "{error}");

        let changed = planned().replace("toolchain go1.22.5", "toolchain go1.27.0");
        let error = check(BASE, &planned(), &changed).unwrap_err();
        assert!(
            error.contains("adds or changes a toolchain line"),
            "{error}"
        );

        let without = planned().replace("toolchain go1.22.5\n", "");
        let added = without.replace("go 1.22\n", "go 1.22\ntoolchain go1.27.0\n");
        let error = check(BASE, &without, &added).unwrap_err();
        assert!(
            error.contains("adds or changes a toolchain line"),
            "{error}"
        );
    }

    /// A `replace` decides where code comes from, so a relock may neither
    /// add, change nor remove one; the same holds for every directive other
    /// than `require`, `go` and `toolchain`, known or not.
    #[test]
    fn every_other_directive_stays_as_planned() {
        let tidied = tidied();
        for (what, result) in [
            (
                "a changed replace",
                tidied.replace("acme/new v1.0.0", "attacker/new v1.0.0"),
            ),
            (
                "a local replace",
                tidied.replace("github.com/acme/new v1.0.0", "../vendor/new"),
            ),
            (
                "an added replace",
                format!("{tidied}replace golang.org/x/text => ../text\n"),
            ),
            (
                "a removed replace",
                tidied.replace(
                    "replace github.com/acme/old => github.com/acme/new v1.0.0\n",
                    "",
                ),
            ),
            (
                "an added exclude",
                format!("{tidied}exclude golang.org/x/text v0.44.0\n"),
            ),
            (
                "an added godebug",
                format!("{tidied}godebug default=go1.21\n"),
            ),
            (
                "an added tool",
                format!("{tidied}tool github.com/acme/cli\n"),
            ),
            (
                "an unknown directive",
                format!("{tidied}futuredirective x\n"),
            ),
            (
                "another module path",
                tidied.replace("module example.test/app", "module example.test/other"),
            ),
        ] {
            assert!(
                check(BASE, &planned(), &result).is_err(),
                "{what} was accepted"
            );
        }
    }

    #[test]
    fn a_go_mod_upd_cannot_read_is_refused() {
        for (what, text) in [
            ("an unclosed block", "module a\nrequire (\n\tx v1.0.0\n"),
            ("a bad version", "module a\nrequire x 1.0.0\n"),
            ("a build suffix", "module a\nrequire x v1.0.0+build\n"),
            ("a stray token", "module a\n)\n"),
            ("a second go line", "module a\ngo 1.21\ngo 1.22\n"),
            ("a bad go version", "module a\ngo latest\n"),
            ("an unterminated string", "module \"a\n"),
        ] {
            let error = check(BASE, &planned(), text).unwrap_err();
            assert!(
                error.starts_with("the regenerated go.mod:"),
                "{what}: {error}"
            );
        }
    }

    #[test]
    fn quoted_paths_read_as_their_unquoted_form() {
        let quoted = tidied().replace(
            "replace github.com/acme/old => github.com/acme/new v1.0.0",
            "replace \"github.com/acme/old\" => `github.com/acme/new` v1.0.0",
        );
        assert!(check(BASE, &planned(), &quoted).is_ok());
    }
}
