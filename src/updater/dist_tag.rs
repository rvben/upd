//! Moving an npm spec to the release a configured dist-tag names.
//!
//! The ordinary lookups choose a release from the shape of the spec. With a
//! tag configured the publisher has already chosen one, so the only question
//! left is whether the spec can be moved to it.

use super::{CooldownOutcome, UpdateOptions, UpdateResult, apply_dist_tag_cooldown};
use crate::align::compare_versions;
use crate::npm_range::{SpecShape, admits, classify, lower_bound_anchor, rewrite_lower_bound};
use crate::registry::Registry;
use crate::updater::{Lang, unreadable_error};
use crate::version::is_prerelease_semver;
use chrono::{DateTime, Utc};

/// What following the tag means for one spec.
#[derive(Debug)]
pub(super) enum DistTagOutcome {
    /// The spec already stands at the tag's release.
    Unchanged,
    /// Write `spec`; the report reads `from` -> `to`.
    Update {
        spec: String,
        from: String,
        to: String,
    },
    /// The bump ceiling refused the move.
    Capped {
        from: String,
        to: String,
    },
    /// The tag's release is younger than the cooldown.
    SkippedByCooldown {
        from: String,
        version: String,
        published_at: Option<DateTime<Utc>>,
    },
    /// The tag names a release older than the spec's.
    Behind(String),
    /// The spec cannot express the tag's release.
    Unreachable(String),
    Error(String),
}

impl DistTagOutcome {
    /// Record the outcome, returning the spec to write when there is one.
    pub(super) fn record(
        self,
        result: &mut UpdateResult,
        package: &str,
        line: Option<usize>,
    ) -> Option<String> {
        match self {
            Self::Unchanged => result.unchanged += 1,
            Self::Update { spec, from, to } => {
                result.updated.push((package.to_string(), from, to, line));
                return Some(spec);
            }
            Self::Capped { from, to } => result.record_capped(package, &from, &to, line),
            Self::SkippedByCooldown {
                from,
                version,
                published_at,
            } => {
                result
                    .skipped_by_cooldown
                    .push((package.to_string(), from, version, published_at))
            }
            Self::Behind(message) => {
                result.warnings.push(message);
                result.unchanged += 1;
            }
            Self::Unreachable(message) => result.warnings.push(message),
            Self::Error(message) => result.errors.push(message),
        }
        None
    }
}

/// A spec's rewrite to one release.
struct Move {
    /// The complete version the move starts from.
    floor: String,
    spec: String,
    from: String,
    to: String,
}

/// Spell `target` in the shape of `spec`, or `None` when the result would not
/// admit it.
///
/// An exact pin goes wherever the tag goes. A caret, a tilde and a range with
/// its own ceiling keep that ceiling, so the release has to be inside it. A
/// prerelease belongs inside when its release does: npm's ranges turn away
/// every prerelease their own text does not name, and the rewrite names it.
fn plan(spec: &str, shape: SpecShape, floor: String, target: &str) -> Option<Move> {
    let release = target.split(['-', '+']).next().unwrap_or(target);
    let inside = || admits(spec, target) == Some(true) || admits(spec, release) == Some(true);
    let planned = match shape {
        SpecShape::ExactPin | SpecShape::CaretOrTilde => {
            if shape == SpecShape::CaretOrTilde && !inside() {
                return None;
            }
            Move {
                spec: format!("{}{target}", operator(spec)),
                from: floor.clone(),
                to: target.to_string(),
                floor,
            }
        }
        _ => {
            if shape == SpecShape::BoundedRange && !inside() {
                return None;
            }
            let rewritten = rewrite_lower_bound(spec, target)?;
            Move {
                floor,
                from: spec.to_string(),
                to: rewritten.clone(),
                spec: rewritten,
            }
        }
    };
    (admits(&planned.spec, target) == Some(true)).then_some(planned)
}

/// Everything an exact pin, caret or tilde writes in front of its version.
fn operator(spec: &str) -> &str {
    &spec[..spec
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(spec.len())]
}

/// The complete version `spec` stands at, or `None` when it has no single one.
fn floor_of(spec: &str, shape: SpecShape) -> Option<String> {
    match shape {
        SpecShape::ExactPin | SpecShape::CaretOrTilde => {
            let version = spec[operator(spec).len()..].trim();
            semver::Version::parse(version).ok()?;
            Some(version.to_string())
        }
        _ => lower_bound_anchor(spec),
    }
}

fn unreachable_message(package: &str, tag: &str, target: &str, spec: &str) -> String {
    format!(
        "{package}: dist-tag '{tag}' is at {target}, which '{spec}' does not allow; change the spec to follow the tag"
    )
}

/// Refuse to write a plain version that loses the prerelease the tag names.
///
/// A mise tool and an annotated line keep the precision of the version they
/// hold, so `5` moving to `7.2.0-rc.1` would be written `7`, which never
/// installs that release. A write that would go backwards is left to the
/// caller's downgrade check, whose warning describes it better.
pub(super) fn lost_prerelease(
    package: &str,
    tag: &str,
    target: &str,
    current: &str,
    written: &str,
) -> Option<String> {
    (is_prerelease_semver(target)
        && !written.ends_with(target)
        && compare_versions(written, current, Lang::Node) != std::cmp::Ordering::Less)
        .then(|| unreachable_message(package, tag, target, current))
}

/// Decide what `package`'s dist-tag means for `spec`.
pub(super) async fn follow(
    registry: &dyn Registry,
    package: &str,
    spec: &str,
    tag: &str,
    options: &UpdateOptions,
) -> DistTagOutcome {
    let shape = classify(spec);
    if matches!(shape, SpecShape::Unsupported | SpecShape::NoVersion) {
        return DistTagOutcome::Error(unreadable_error(package, spec));
    }
    let target = match registry.get_dist_tag_version(package, tag).await {
        Ok(target) => target,
        Err(e) => return DistTagOutcome::Error(format!("{package}: {e}")),
    };
    let unreachable =
        || DistTagOutcome::Unreachable(unreachable_message(package, tag, &target, spec));

    let Some(floor) = floor_of(spec, shape) else {
        // No single version to raise; the spec can still be said to admit the
        // tag's release or not.
        return match admits(spec, &target) {
            Some(true) => DistTagOutcome::Unchanged,
            Some(false) => unreachable(),
            None => DistTagOutcome::Error(unreadable_error(package, spec)),
        };
    };
    match compare_versions(&target, &floor, Lang::Node) {
        std::cmp::Ordering::Less => {
            return DistTagOutcome::Behind(format!(
                "skipping {package}: dist-tag '{tag}' is at \"{target}\", older than current \"{floor}\""
            ));
        }
        std::cmp::Ordering::Equal => return DistTagOutcome::Unchanged,
        std::cmp::Ordering::Greater => {}
    }
    let Some(planned) = plan(spec, shape, floor, &target) else {
        return unreachable();
    };
    if planned.spec == spec {
        return DistTagOutcome::Unchanged;
    }

    let (outcome, note) =
        apply_dist_tag_cooldown(registry, package, &planned.floor, &target, tag, options).await;
    if let Some(note) = note {
        options.note_cooldown_unavailable(&note);
    }
    match outcome {
        // The tag's release is the only candidate, so a release chosen is
        // always that one.
        CooldownOutcome::Unchanged(_) | CooldownOutcome::HeldBack { .. } => {}
        CooldownOutcome::LookupFailed { error } => return DistTagOutcome::Error(error),
        CooldownOutcome::Skipped {
            skipped_version,
            skipped_published_at,
        } => {
            return DistTagOutcome::SkippedByCooldown {
                from: planned.from,
                version: skipped_version,
                published_at: skipped_published_at,
            };
        }
    }
    if !options.allows_bump(&planned.floor, &target) {
        return DistTagOutcome::Capped {
            from: planned.from,
            to: planned.to,
        };
    }
    DistTagOutcome::Update {
        spec: planned.spec,
        from: planned.from,
        to: planned.to,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cooldown::CooldownPolicy;
    use crate::registry::MockRegistry;
    use chrono::{Duration, TimeZone};

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 31, 0, 0, 0).unwrap()
    }

    fn options() -> UpdateOptions {
        UpdateOptions::new(true, false)
    }

    fn week_of_cooldown(strict: bool) -> UpdateOptions {
        options().with_cooldown_policy(
            CooldownPolicy {
                strict,
                default: Duration::days(7),
                ..CooldownPolicy::default()
            },
            now(),
        )
    }

    async fn follow_to(spec: &str, target: &str) -> DistTagOutcome {
        let registry = MockRegistry::new("npm")
            .with_version("pkg", "2.0.11")
            .with_dist_tag("pkg", "next", target);
        follow(&registry, "pkg", spec, "next", &options()).await
    }

    #[tokio::test]
    async fn every_shape_moves_to_the_tag_in_its_own_spelling() {
        for (spec, target, expected) in [
            ("4.0.0", "4.0.2", "4.0.2"),
            ("=4.0.0", "4.0.2", "=4.0.2"),
            ("2.0.11", "4.0.2", "4.0.2"),
            ("4.0.0-beta1", "4.0.2", "4.0.2"),
            ("4.0.2", "4.1.0-beta.1", "4.1.0-beta.1"),
            ("^4.0.0", "4.1.0", "^4.1.0"),
            ("^4.0.0", "4.1.0-beta.1", "^4.1.0-beta.1"),
            ("~4.0.0", "4.0.2", "~4.0.2"),
            (">=4.0.0", "5.0.0-rc.1", ">=5.0.0-rc.1"),
            (">=4.0.0 <5.0.0", "4.0.2", ">=4.0.2 <5.0.0"),
            ("4.0.0 - 4.9.0", "4.0.2", "4.0.2 - 4.9.0"),
            ("2.0.x", "4.0.2", "4.0.x"),
            ("^2", "4.0.2", "^4"),
        ] {
            match follow_to(spec, target).await {
                DistTagOutcome::Update { spec: written, .. } => {
                    assert_eq!(written, expected, "{spec} -> {target}")
                }
                other => panic!("{spec} -> {target}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_spec_already_at_the_tag_is_unchanged() {
        for spec in ["4.0.2", "^4.0.2", "4.0.x", "4.x", "^3 || ^4"] {
            let outcome = follow_to(spec, "4.0.2").await;
            assert!(
                matches!(outcome, DistTagOutcome::Unchanged),
                "{spec}: {outcome:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_release_the_spec_cannot_express_is_reported_and_not_written() {
        for (spec, target) in [
            ("^2.0.0", "4.0.2"),
            ("~4.0.0", "4.1.0"),
            ("^4.0.0", "5.0.0-beta.1"),
            (">=2.0.0 <3.0.0", "4.0.2"),
            ("<3", "4.0.2"),
            ("^1 || ^2", "4.0.2"),
            // A wildcard has no place to name a prerelease, and npm installs
            // none from one.
            ("4.x", "5.0.0-beta.1"),
        ] {
            match follow_to(spec, target).await {
                DistTagOutcome::Unreachable(message) => {
                    assert!(
                        message.contains(spec) && message.contains(target),
                        "{message}"
                    )
                }
                other => panic!("{spec} -> {target}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_tag_behind_the_spec_never_downgrades_it() {
        for spec in ["4.0.3", "^4.0.3", ">=4.0.3", "4.1.x"] {
            let outcome = follow_to(spec, "4.0.2").await;
            assert!(
                matches!(outcome, DistTagOutcome::Behind(_)),
                "{spec}: {outcome:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_missing_tag_is_an_error_and_never_falls_back_to_latest() {
        let registry = MockRegistry::new("npm").with_version("pkg", "2.0.11");
        let outcome = follow(&registry, "pkg", "1.0.0", "next", &options()).await;
        assert!(matches!(outcome, DistTagOutcome::Error(_)), "{outcome:?}");
    }

    /// An older eligible release exists in every case, so an answer naming it
    /// would show the cooldown choosing for itself.
    #[tokio::test]
    async fn cooldown_weighs_only_the_release_the_tag_names() {
        let days_ago = |days| Some(now() - Duration::days(days));
        for strict in [false, true] {
            for (age, prerelease, deprecated, moves) in [
                (1, false, false, false),
                (30, false, false, true),
                (1, true, false, false),
                (30, true, false, true),
                (30, false, true, true),
            ] {
                let target = if prerelease { "4.0.2-rc.1" } else { "4.0.2" };
                let registry = MockRegistry::new("npm")
                    .with_dist_tag("pkg", "next", target)
                    .with_version_meta("pkg", "4.0.1", days_ago(60), false, false)
                    .with_version_meta("pkg", "4.0.1-rc.1", days_ago(60), false, true)
                    .with_version_meta("pkg", target, days_ago(age), deprecated, prerelease);
                let outcome =
                    follow(&registry, "pkg", "4.0.0", "next", &week_of_cooldown(strict)).await;
                let case = format!("strict={strict} age={age} {target}: {outcome:?}");
                match outcome {
                    DistTagOutcome::Update { spec, .. } => {
                        assert!(moves, "{case}");
                        assert_eq!(spec, target, "{case}");
                    }
                    DistTagOutcome::SkippedByCooldown { version, .. } => {
                        assert!(!moves, "{case}");
                        assert_eq!(version, target, "{case}");
                    }
                    _ => panic!("{case}"),
                }
            }
        }
    }

    #[tokio::test]
    async fn a_tag_whose_release_has_no_date_is_held_only_under_strict() {
        let registry = MockRegistry::new("npm")
            .with_dist_tag("pkg", "next", "4.0.2")
            .with_version_meta(
                "pkg",
                "4.0.1",
                Some(now() - Duration::days(60)),
                false,
                false,
            );
        let outcome = follow(&registry, "pkg", "4.0.0", "next", &week_of_cooldown(false)).await;
        assert!(
            matches!(outcome, DistTagOutcome::Update { .. }),
            "{outcome:?}"
        );
        let outcome = follow(&registry, "pkg", "4.0.0", "next", &week_of_cooldown(true)).await;
        assert!(
            matches!(outcome, DistTagOutcome::SkippedByCooldown { .. }),
            "{outcome:?}"
        );
    }
}
