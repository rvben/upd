use super::*;
use crate::annotation::AnnotationSource;
use crate::config::UpdConfig;
use crate::cooldown::CooldownPolicy;
use crate::registry::{GitHubReleasesRegistry, MockRegistry};
use std::sync::Arc;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{path, query_param},
};

fn updater() -> PreCommitUpdater {
    PreCommitUpdater::with_registries(RegistrySet::with_sources(vec![
        (
            AnnotationSource::PyPi,
            Arc::new(
                MockRegistry::new("pypi")
                    .with_version("demo", "2.0.0")
                    .with_version("flake8-docstrings", "1.7.0")
                    .with_constrained("demo", ">=1.0.0, <2.0", "1.9.0"),
            ),
        ),
        (
            AnnotationSource::Npm,
            Arc::new(
                MockRegistry::new("npm")
                    .with_version("@scope/demo", "2.0.0")
                    .with_constrained("@scope/demo", "^1.0.0", "1.5.0"),
            ),
        ),
        (
            AnnotationSource::Crates,
            Arc::new(MockRegistry::new("crates.io").with_version("demo", "3.0.0")),
        ),
    ]))
}

async fn run(name: &str, content: &str, options: UpdateOptions) -> (UpdateResult, String) {
    run_with_registry(
        name,
        content,
        options,
        &MockRegistry::new("github-releases").with_version("owner/repo", "v2.0.0"),
    )
    .await
}

async fn run_with_registry(
    name: &str,
    content: &str,
    options: UpdateOptions,
    registry: &dyn Registry,
) -> (UpdateResult, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(name);
    std::fs::write(&file, content).unwrap();
    let result = updater().update(&file, registry, options).await.unwrap();
    (result, std::fs::read_to_string(file).unwrap())
}

const OLD_SHA: &str = "1234567890abcdef1234567890abcdef12345678";
const NEW_SHA: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";
const OLD_COMMIT: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const NEW_OBJECT: &str = "dddddddddddddddddddddddddddddddddddddddd";

fn frozen_fixture(name: &str, tag: &str) -> String {
    if name.ends_with(".toml") {
        format!(
            "# café\r\n[[repos]]\r\nrepo = 'https://github.com/owner/repo'\r\nrev = \"{OLD_SHA}\"  # frozen: {tag} # keep\r\nhooks = []\r\n"
        )
    } else {
        format!(
            "# café\r\nrepos:\r\n- repo: https://github.com/owner/repo\r\n  rev: '{OLD_SHA}'  # frozen: {tag} # keep\r\n  hooks: []\r\n"
        )
    }
}

#[tokio::test]
async fn github_marked_prereleases_are_not_selected_or_rolled_back() {
    let server = MockServer::start().await;
    Mock::given(path("/repos/owner/repo/releases/latest"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(path("/repos/owner/repo/releases"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"[{"tag_name":"v2.0.0","prerelease":true}]"#),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/repos/owner/repo/tags"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"[{"name":"v2.0.0"},{"name":"v1.0.0"}]"#),
        )
        .expect(1)
        .mount(&server)
        .await;
    for (tag, sha) in [
        ("v0.5.0", OLD_SHA),
        ("v1.0.0", NEW_SHA),
        ("v2.0.0", OLD_SHA),
    ] {
        Mock::given(path(format!("/repos/owner/repo/git/ref/tags/{tag}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"object": {"type": "commit", "sha": sha}})),
            )
            .mount(&server)
            .await;
    }
    let registry = GitHubReleasesRegistry::with_api_url(server.uri());
    for name in [".pre-commit-config.yaml", "prek.toml"] {
        for current in ["v0.5.0", "v2.0.0"] {
            let tagged = if name.ends_with(".toml") {
                format!(
                    "[[repos]]\nrepo = 'https://github.com/owner/repo'\nrev = '{current}'\nhooks = []\n"
                )
            } else {
                format!(
                    "repos:\n- repo: https://github.com/owner/repo\n  rev: '{current}'\n  hooks: []\n"
                )
            };
            for original in [tagged, frozen_fixture(name, current)] {
                let (result, written) =
                    run_with_registry(name, &original, UpdateOptions::new(false, false), &registry)
                        .await;
                assert!(result.errors.is_empty(), "{result:?}");
                if current == "v0.5.0" {
                    assert_eq!(result.updated.len(), 1, "{result:?}");
                    assert_eq!(result.updated[0].2, "v1.0.0");
                    assert_eq!(
                        written,
                        original
                            .replace(current, "v1.0.0")
                            .replace(OLD_SHA, NEW_SHA)
                    );
                } else {
                    assert!(result.updated.is_empty(), "{result:?}");
                    assert_eq!(
                        written, original,
                        "an existing prerelease must never be downgraded"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn frozen_pins_verify_and_update_sha_and_exact_tag_together_in_both_formats() {
    // No precision truncation: two- and four-component release tags are refs,
    // not a formatting template for the selected release.
    for (current, latest) in [("v1.2", "2.3.4"), ("v0.11.0.1", "v0.12.0.2")] {
        let registry = MockRegistry::new("github-releases")
            .with_version("owner/repo", latest)
            .with_resolved_ref("owner/repo", current, OLD_SHA)
            .with_resolved_ref("owner/repo", latest, NEW_SHA);
        for name in [".pre-commit-config.yaml", "prek.toml"] {
            let original = frozen_fixture(name, current);
            for dry_run in [true, false] {
                let (result, written) = run_with_registry(
                    name,
                    &original,
                    UpdateOptions::new(dry_run, false),
                    &registry,
                )
                .await;
                assert!(result.errors.is_empty(), "{result:?}");
                assert!(result.skipped.is_empty(), "{result:?}");
                assert_eq!(result.updated.len(), 1, "{result:?}");
                assert_eq!(result.updated[0].1, current);
                assert_eq!(result.updated[0].2, latest);
                let report = crate::output::build_update_file_report(
                    Path::new(name),
                    FileType::PreCommitConfig,
                    &result,
                    None,
                    |_, _| "major",
                );
                let json = serde_json::to_value(report).unwrap();
                assert_eq!(json["updates"][0]["reference_kind"], "sha");
                assert_eq!(json["updates"][0]["current_commit"], OLD_SHA);
                assert_eq!(json["updates"][0]["latest_commit"], NEW_SHA);
                let expected = original.replace(OLD_SHA, NEW_SHA).replace(current, latest);
                assert_eq!(&written, if dry_run { &original } else { &expected });
                assert_eq!(
                    PreCommitEdit::apply_all(&original, &result.pre_commit_edits).unwrap(),
                    expected
                );
                for drift in [
                    original.replace("frozen:", "reason:"),
                    original.replace(current, "v9.9.9"),
                    original.replace(OLD_SHA, NEW_SHA),
                    original.replace("owner/repo", "owner/evil"),
                ] {
                    assert!(PreCommitEdit::apply_all(&drift, &result.pre_commit_edits).is_err());
                }
            }
        }
    }
}

#[tokio::test]
async fn frozen_pin_verification_failures_never_become_updates_or_up_to_date() {
    for name in [".pre-commit-config.yaml", "prek.toml"] {
        let original = frozen_fixture(name, "v1.2.3");
        for (registry, reason) in [
            (
                MockRegistry::new("github-releases").with_resolved_ref(
                    "owner/repo",
                    "v1.2.3",
                    NEW_SHA,
                ),
                Some("frozen-tag-mismatch"),
            ),
            (
                MockRegistry::new("github-releases"),
                Some("frozen-tag-not-found"),
            ),
            (
                MockRegistry::new("github-releases").with_unavailable_ref("owner/repo", "v1.2.3"),
                None,
            ),
            (
                MockRegistry::new("github-releases")
                    .with_version("owner/repo", "v2.0.0")
                    .with_resolved_ref("owner/repo", "v1.2.3", OLD_SHA)
                    .with_unavailable_ref("owner/repo", "v2.0.0"),
                None,
            ),
        ] {
            let (result, written) =
                run_with_registry(name, &original, UpdateOptions::new(false, false), &registry)
                    .await;
            assert_eq!(written, original);
            assert!(
                result.updated.is_empty() && result.pinned.is_empty(),
                "{result:?}"
            );
            assert!(result.pre_commit_edits.is_empty(), "{result:?}");
            assert_eq!(result.unchanged, 0, "{result:?}");
            if let Some(reason) = reason {
                assert!(result.errors.is_empty(), "{result:?}");
                assert_eq!(result.skipped[0].status, SkipStatus::Blocked);
                assert_eq!(result.skipped[0].reason, reason);
            } else {
                assert_eq!(result.errors.len(), 1, "{result:?}");
                assert!(result.skipped.is_empty(), "{result:?}");
            }
        }
        for tag in ["", "main"] {
            let original = frozen_fixture(name, tag);
            let (result, written) = run_with_registry(
                name,
                &original,
                UpdateOptions::new(false, false),
                &MockRegistry::new("github-releases"),
            )
            .await;
            assert_eq!(written, original);
            assert_eq!(result.skipped[0].reason, "invalid-frozen-tag");
        }
    }
}

#[tokio::test]
async fn frozen_pins_reuse_selection_policy_but_verify_even_when_already_current() {
    use chrono::{Duration, TimeZone, Utc};
    let now = Utc.with_ymd_and_hms(2026, 7, 1, 0, 0, 0).unwrap();
    let original = frozen_fixture("prek.toml", "v1.2.3");
    let registry = MockRegistry::new("github-releases")
        .with_version("owner/repo", "v3.0.0")
        .with_resolved_ref("owner/repo", "v1.2.3", OLD_SHA)
        .with_resolved_ref("owner/repo", "v2.0.0", NEW_SHA)
        .with_version_meta("owner/repo", "v3.0.0", Some(now), false, false)
        .with_version_meta(
            "owner/repo",
            "v2.0.0",
            Some(now - Duration::days(30)),
            false,
            false,
        );
    let cooldown = UpdateOptions::new(false, false).with_cooldown_policy(
        CooldownPolicy {
            default: Duration::days(7),
            per_ecosystem: HashMap::new(),
            strict: false,
            force_override: None,
        },
        now,
    );
    let (result, written) =
        run_with_registry("prek.toml", &original, cooldown.clone(), &registry).await;
    assert_eq!(result.updated[0].2, "v2.0.0");
    assert_eq!(result.held_back.len(), 1);
    assert_eq!(
        written,
        original
            .replace(OLD_SHA, NEW_SHA)
            .replace("v1.2.3", "v2.0.0")
    );

    let mut capped = cooldown;
    capped.bump_filter.major = false;
    let (result, written) = run_with_registry("prek.toml", &original, capped, &registry).await;
    assert_eq!(written, original);
    assert_eq!(result.capped.len(), 1);
    let pinned = UpdateOptions::new(false, false).with_config(Arc::new(UpdConfig {
        pin: HashMap::from([("owner/repo".into(), "v2.0.0".into())]),
        ..Default::default()
    }));
    let (result, written) =
        run_with_registry("prek.toml", &original, pinned.clone(), &registry).await;
    assert_eq!(result.pinned.len(), 1);
    assert!(written.contains(NEW_SHA));
    let (result, written) = run_with_registry(
        "prek.toml",
        &original,
        pinned.with_strict_bump(true),
        &registry,
    )
    .await;
    assert_eq!(written, original);
    assert_eq!(result.capped.len(), 1);

    let same = MockRegistry::new("github-releases")
        .with_version("owner/repo", "v1.2.3")
        .with_resolved_ref("owner/repo", "v1.2.3", OLD_SHA);
    let (result, written) = run_with_registry(
        "prek.toml",
        &original,
        UpdateOptions::new(false, false),
        &same,
    )
    .await;
    assert_eq!(result.unchanged, 1);
    assert_eq!(written, original);
}

#[tokio::test]
async fn frozen_pin_filters_skip_verification_and_inherited_hooks_use_the_new_sha() {
    let original = frozen_fixture("prek.toml", "v1.2.3");
    for options in [
        UpdateOptions::new(false, false).with_packages(vec!["other".into()]),
        UpdateOptions::new(false, false).with_config(Arc::new(UpdConfig {
            ignore: vec!["owner/repo".into()],
            ..Default::default()
        })),
    ] {
        let (result, written) = run_with_registry(
            "prek.toml",
            &original,
            options,
            &MockRegistry::new("github-releases").with_unavailable_ref("owner/repo", "v1.2.3"),
        )
        .await;
        assert!(result.errors.is_empty() && result.skipped.is_empty());
        assert_eq!(written, original);
    }
    let original = original.replace(
        "hooks = []",
        "hooks = [{ id = 'demo', additional_dependencies = ['demo==1.0.0'] }]",
    );
    let registry = MockRegistry::new("github-releases")
        .with_version("owner/repo", "v2.0.0")
        .with_resolved_ref("owner/repo", "v1.2.3", OLD_SHA)
        .with_resolved_ref("owner/repo", "v2.0.0", NEW_SHA)
        .with_repo_file(
            "owner/repo",
            NEW_SHA,
            ".pre-commit-hooks.yaml",
            b"- id: demo\n  language: python\n",
        );
    let (result, _) = run_with_registry(
        "prek.toml",
        &original,
        UpdateOptions::new(true, false),
        &registry,
    )
    .await;
    assert_eq!(result.updated.len(), 2, "{result:?}");
    let revision = &result.pre_commit_edits[0];
    assert_eq!(
        result.pre_commit_edits[1].required_revision,
        Some((revision.span.clone(), NEW_SHA.into()))
    );
}

#[tokio::test]
async fn native_annotated_tag_pins_are_verified_and_hook_manifests_use_the_peeled_commit() {
    for name in [".pre-commit-config.yaml", "prek.toml"] {
        let original = frozen_fixture(name, "v1.2.3");
        let registry = MockRegistry::new("github-releases")
            .with_version("owner/repo", "v2.0.0")
            .with_resolved_ref("owner/repo", "v1.2.3", OLD_COMMIT)
            .with_tag_object("owner/repo", "v1.2.3", OLD_SHA)
            .with_resolved_ref("owner/repo", "v2.0.0", NEW_SHA)
            .with_tag_object("owner/repo", "v2.0.0", NEW_OBJECT);
        let (result, written) =
            run_with_registry(name, &original, UpdateOptions::new(false, false), &registry).await;
        assert!(
            result.errors.is_empty() && result.skipped.is_empty(),
            "{result:?}"
        );
        assert_eq!(
            written,
            original
                .replace(OLD_SHA, NEW_OBJECT)
                .replace("v1.2.3", "v2.0.0")
        );
        let report = crate::output::build_update_file_report(
            Path::new(name),
            FileType::PreCommitConfig,
            &result,
            None,
            |_, _| "major",
        );
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["updates"][0]["current_commit"], OLD_COMMIT);
        assert_eq!(json["updates"][0]["latest_commit"], NEW_SHA);
        let commit_pin = original.replace(OLD_SHA, OLD_COMMIT);
        let (_, written) = run_with_registry(
            name,
            &commit_pin,
            UpdateOptions::new(false, false),
            &registry,
        )
        .await;
        assert_eq!(
            written,
            commit_pin
                .replace(OLD_COMMIT, NEW_SHA)
                .replace("v1.2.3", "v2.0.0")
        );
    }
    // An already-current annotated pin stays byte-for-byte; dependency updates
    // read its commit, without requiring a nonexistent revision update.
    let original = frozen_fixture("prek.toml", "v1.2.3").replace(
        "hooks = []",
        "hooks = [{ id = 'demo', additional_dependencies = ['demo==1.0.0'] }]",
    );
    let registry = MockRegistry::new("github-releases")
        .with_version("owner/repo", "v1.2.3")
        .with_resolved_ref("owner/repo", "v1.2.3", OLD_COMMIT)
        .with_tag_object("owner/repo", "v1.2.3", OLD_SHA)
        .with_repo_file(
            "owner/repo",
            OLD_COMMIT,
            ".pre-commit-hooks.yaml",
            b"- id: demo\n  language: python\n",
        );
    let (result, written) = run_with_registry(
        "prek.toml",
        &original,
        UpdateOptions::new(false, false),
        &registry,
    )
    .await;
    assert_eq!(result.updated.len(), 1, "{result:?}");
    assert_eq!(result.unchanged, 1);
    assert!(result.pre_commit_edits[0].required_revision.is_none());
    assert_eq!(written, original.replace("demo==1.0.0", "demo==2.0.0"));

    let registry = registry
        .with_version("owner/repo", "v2.0.0")
        .with_resolved_ref("owner/repo", "v2.0.0", NEW_SHA)
        .with_tag_object("owner/repo", "v2.0.0", NEW_OBJECT)
        .with_repo_file(
            "owner/repo",
            NEW_SHA,
            ".pre-commit-hooks.yaml",
            b"- id: demo\n  language: python\n",
        );
    let (result, _) = run_with_registry(
        "prek.toml",
        &original,
        UpdateOptions::new(true, false),
        &registry,
    )
    .await;
    assert_eq!(result.updated.len(), 2, "{result:?}");
    assert_eq!(result.pre_commit_edits[0].replacement, NEW_OBJECT);
    assert_eq!(
        result.pre_commit_edits[1].required_revision,
        Some((result.pre_commit_edits[0].span.clone(), NEW_OBJECT.into()))
    );
}

#[tokio::test]
async fn inherited_hooks_keep_the_verified_current_commit_when_the_target_fails() {
    let original = frozen_fixture("prek.toml", "v1.2.3").replace(
        "hooks = []",
        "hooks = [{id = 'demo', additional_dependencies = ['demo==1.0.0']}]",
    );
    for unavailable in [false, true] {
        let mut registry = MockRegistry::new("github-releases")
            .with_version("owner/repo", "v2.0.0")
            .with_resolved_ref("owner/repo", "v1.2.3", OLD_COMMIT)
            .with_tag_object("owner/repo", "v1.2.3", OLD_SHA)
            .with_repo_file(
                "owner/repo",
                OLD_COMMIT,
                ".pre-commit-hooks.yaml",
                b"- id: demo\n  language: python\n",
            );
        if unavailable {
            registry = registry.with_unavailable_ref("owner/repo", "v2.0.0");
        }
        let (result, written) = run_with_registry(
            "prek.toml",
            &original,
            UpdateOptions::new(false, false),
            &registry,
        )
        .await;
        assert_eq!(result.updated.len(), 1, "{result:?}");
        assert_eq!(result.updated[0].0, "demo");
        assert!(result.pre_commit_edits[0].required_revision.is_none());
        assert_eq!(written, original.replace("demo==1.0.0", "demo==2.0.0"));
        assert_eq!(result.errors.len(), usize::from(unavailable));
        assert_eq!(result.skipped.len(), usize::from(!unavailable));
    }
}

#[tokio::test]
async fn dependency_only_updates_can_read_an_annotated_pin_without_updating_the_revision() {
    use base64::Engine;
    let server = MockServer::start().await;
    Mock::given(path("/repos/owner/repo/contents/.pre-commit-hooks.yaml"))
        .and(query_param("ref", OLD_SHA))
        .respond_with(ResponseTemplate::new(404))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path(format!("/repos/owner/repo/git/tags/{OLD_SHA}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"sha": OLD_SHA, "object": {"sha": OLD_COMMIT, "type": "commit"}}),
        ))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/repos/owner/repo/contents/.pre-commit-hooks.yaml"))
        .and(query_param("ref", OLD_COMMIT))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"content": base64::engine::general_purpose::STANDARD.encode("- id: demo\n  language: python\n"), "encoding": "base64"})))
        .expect(2).mount(&server).await;
    let registry = GitHubReleasesRegistry::with_api_url_and_token(server.uri(), None);
    let original = frozen_fixture("prek.toml", "v1.2.3").replace(
        "hooks = []",
        "hooks = [{id = 'demo', additional_dependencies = ['demo==1.0.0']}]",
    );
    for options in [
        UpdateOptions::new(false, false).with_packages(vec!["demo".into()]),
        UpdateOptions::new(false, false).with_config(Arc::new(UpdConfig {
            ignore: vec!["owner/repo".into()],
            ..Default::default()
        })),
    ] {
        let (result, written) = run_with_registry("prek.toml", &original, options, &registry).await;
        assert!(
            result.errors.is_empty() && result.warnings.is_empty(),
            "{result:?}"
        );
        assert_eq!(result.updated.len(), 1);
        assert_eq!(written, original.replace("demo==1.0.0", "demo==2.0.0"));
    }
}

#[tokio::test]
async fn toml_revisions_preserve_exact_bytes_and_ignore_special_repositories() {
    let original = "# café\r\n[[repos]] # remote\r\nrepo = 'https://github.com/owner/repo.git'\r\nrev = \"v1.0.0\" # keep\r\nhooks = [{ id = 'test' }]\r\n[[repos]]\r\nrepo = 'local'\r\nrev = 'v1.0.0'\r\n[[repos]]\r\nrepo = 'meta'\r\n[[repos]]\r\nrepo = 'builtin'\r\n[[repos]]\r\nrepo = 'https://gitlab.com/owner/repo'\r\nrev = 'v1.0.0'";
    let (result, written) = run("prek.toml", original, UpdateOptions::new(false, false)).await;
    assert_eq!(result.updated.len(), 1);
    assert_eq!(result.updated[0].3, Some(4));
    assert_eq!(
        written,
        original.replacen("rev = \"v1.0.0\"", "rev = \"v2.0.0\"", 1)
    );
    let (result, written) = run("prek.toml", original, UpdateOptions::new(true, false)).await;
    assert_eq!(result.updated.len(), 1);
    assert_eq!(written, original);
}

#[tokio::test]
async fn yaml_flow_and_quoted_repository_preserve_structure() {
    let original = "# café\nrepos: [{rev: 'v1.0.0', repo: 'https://github.com/owner/repo', hooks: []}, {repo: https://github.com/owner/repo, rev: v1.0.0}]\n";
    let (result, written) = run(
        ".pre-commit-config.yaml",
        original,
        UpdateOptions::new(false, false),
    )
    .await;
    assert_eq!(result.updated.len(), 2);
    assert_eq!(written, original.replace("v1.0.0", "v2.0.0"));
}

#[tokio::test]
async fn all_three_languages_work_in_both_formats_without_changing_other_content() {
    for (name, original) in [
        (
            ".pre-commit-config.yaml",
            "# café\nrepos:\n- repo: local\n  hooks:\n  - id: python\n    language: python\n    additional_dependencies: ['flake8-docstrings==1.6.0', 'demo>=1.0.0, <2.0'] # keep\n  - id: node\n    language: node\n    additional_dependencies: ['@scope/demo@^1.0.0']\n  - id: rust\n    language: rust\n    additional_dependencies: ['cli:demo:1.0.0', 'demo:1.0.0']\n",
        ),
        (
            "prek.toml",
            "# café\n[[repos]]\nrepo = 'local'\nhooks = [\n  { id = 'python', language = 'python', additional_dependencies = ['flake8-docstrings==1.6.0', 'demo>=1.0.0, <2.0'] }, # keep\n  { id = 'node', language = 'node', additional_dependencies = ['@scope/demo@^1.0.0'] },\n  { id = 'rust', language = 'rust', additional_dependencies = ['cli:demo:1.0.0', 'demo:1.0.0'] },\n]\n",
        ),
    ] {
        let (result, written) = run(name, original, UpdateOptions::new(false, false)).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.updated.len(), 5, "{result:?}");
        assert_eq!(
            written,
            original
                .replace("flake8-docstrings==1.6.0", "flake8-docstrings==1.7.0")
                .replace("demo>=1.0.0", "demo>=1.9.0")
                .replace("@scope/demo@^1.0.0", "@scope/demo@^1.5.0")
                .replace("demo:1.0.0", "demo:3.0.0")
        );
        assert!(result.updated.iter().all(|e| e.3.is_some()));
        let (preview, written) = run(name, original, UpdateOptions::new(true, false)).await;
        assert_eq!(preview.updated.len(), 5);
        assert_eq!(written, original);
    }
}

#[tokio::test]
async fn package_filters_pins_ignores_and_bump_limits_apply_to_hooks_and_revisions() {
    let original = "[[repos]]\nrepo = 'https://github.com/owner/repo'\nrev = 'v1.0.0'\nhooks = [{ id = 'python', language = 'python', additional_dependencies = ['demo==1.0.0', 'flake8-docstrings==1.6.0'] }]\n";
    let options = UpdateOptions::new(false, false).with_packages(vec!["flake8-*".into()]);
    let (result, written) = run("prek.toml", original, options).await;
    assert_eq!(result.updated.len(), 1);
    assert_eq!(written, original.replace("1.6.0", "1.7.0"));
    let mut options = UpdateOptions::new(false, false);
    options.bump_filter.major = false;
    let (result, written) = run("prek.toml", original, options.clone()).await;
    assert_eq!(result.capped.len(), 2);
    assert_eq!(written, original.replace("1.6.0", "1.7.0"));
    options.config = Some(Arc::new(UpdConfig {
        ignore: vec!["flake8-docstrings".into()],
        pin: HashMap::from([
            ("demo".into(), "3.0.0".into()),
            ("owner/repo".into(), "v3.0.0".into()),
        ]),
        ..Default::default()
    }));
    let (result, written) = run("prek.toml", original, options).await;
    assert_eq!(result.pinned.len(), 2);
    assert_eq!(result.ignored.len(), 1);
    assert_eq!(written, original.replace("1.0.0", "3.0.0"));
}

#[tokio::test]
async fn unsafe_and_unversioned_install_arguments_are_unchanged() {
    let original = "repos:\n- repo: local\n  hooks:\n  - id: python\n    language: python\n    additional_dependencies: ['demo', 'demo @ https://example.com/demo.whl', '--index-url=https://example.com', 'demo==1.0.0 garbage', \"demo==1.0.\\u0030\"]\n  - id: node\n    language: node\n    additional_dependencies: ['demo', '@scope/demo@latest', '@scope/demo@file:../demo', 'https://example.com/pkg']\n  - id: rust\n    language: rust\n    additional_dependencies: ['cli:https://github.com/owner/repo', 'demo', 'demo:bad']\n  - id: shell\n    language: system\n    additional_dependencies: ['demo==1.0.0']\n";
    let (result, written) = run(
        ".pre-commit-config.yaml",
        original,
        UpdateOptions::new(false, false),
    )
    .await;
    assert!(result.updated.is_empty(), "{result:?}");
    assert!(result.errors.is_empty(), "{result:?}");
    assert_eq!(written, original);
    assert_eq!(result.warnings.len(), 2);
}

#[tokio::test]
async fn remote_language_uses_selected_revision_and_manifest_is_fetched_once() {
    use base64::Engine;
    let server = MockServer::start().await;
    Mock::given(path("/repos/owner/repo/releases/latest"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"tag_name":"v2.0.0"})),
        )
        .mount(&server)
        .await;
    let manifest = "- id: one\n  language: rust\n- id: two\n  language: python\n";
    Mock::given(path("/repos/owner/repo/contents/.pre-commit-hooks.yaml"))
        .and(query_param("ref", "v2.0.0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"encoding":"base64", "content":base64::engine::general_purpose::STANDARD.encode(manifest)})))
        .expect(1).mount(&server).await;
    let original = "repos:\n- repo: https://github.com/owner/repo\n  rev: v1.0.0\n  hooks:\n  - id: one\n    additional_dependencies: ['demo:1.0.0']\n  - id: two\n    additional_dependencies: ['demo==1.0.0']\n";
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".pre-commit-config.yaml");
    std::fs::write(&file, original).unwrap();
    let registry = GitHubReleasesRegistry::with_api_url(server.uri());
    let result = updater()
        .update(&file, &registry, UpdateOptions::new(false, false))
        .await
        .unwrap();
    assert_eq!(result.updated.len(), 3, "{result:?}");
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        original
            .replace("rev: v1.0.0", "rev: v2.0.0")
            .replace("demo:1.0.0", "demo:3.0.0")
            .replace("demo==1.0.0", "demo==2.0.0")
    );
}

#[tokio::test]
async fn missing_remote_language_is_a_warning_and_explicit_override_needs_no_manifest() {
    let original = "repos:\n- repo: https://github.com/owner/repo\n  rev: v1.0.0\n  hooks:\n  - id: missing\n    additional_dependencies: ['demo==1.0.0']\n  - id: explicit\n    language: python\n    additional_dependencies: ['demo==1.0.0']\n";
    let (result, written) = run(
        ".pre-commit-config.yaml",
        original,
        UpdateOptions::new(false, false).with_packages(vec!["demo".into()]),
    )
    .await;
    assert_eq!(result.updated.len(), 1);
    assert_eq!(result.warnings.len(), 1);
    assert!(written.contains("id: missing\n    additional_dependencies: ['demo==1.0.0']"));
    assert!(written.contains(
        "id: explicit\n    language: python\n    additional_dependencies: ['demo==2.0.0']"
    ));
}

#[tokio::test]
async fn shared_yaml_values_are_never_modified_and_duplicates_are_rejected() {
    let original = "defaults: &hooks [{id: test, language: python, additional_dependencies: ['demo==1.0.0']}]\nrepos:\n- repo: local\n  hooks: *hooks\n";
    let (result, written) = run(
        ".pre-commit-config.yaml",
        original,
        UpdateOptions::new(false, false),
    )
    .await;
    assert!(result.updated.is_empty());
    assert_eq!(written, original);
    assert!(config::yaml("repos: []\nrepos: []\n").is_err());
}

#[test]
fn toml_discovery_and_both_aliases_select_precommit() {
    use clap::ValueEnum;
    assert_eq!(Lang::from_str("prek", false).unwrap(), Lang::PreCommit);
    assert_eq!(
        Lang::from_str("pre-commit", false).unwrap(),
        Lang::PreCommit
    );
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("prek.toml"), "repos = []").unwrap();
    std::fs::write(dir.path().join(".pre-commit-config.yaml"), "repos: []").unwrap();
    let found = crate::updater::discover_files(&[dir.path().to_path_buf()], &[Lang::PreCommit]);
    assert_eq!(found.len(), 2);
}

#[tokio::test]
async fn cooldown_uses_the_dependency_ecosystem_and_python_patch_classification() {
    use crate::cooldown::CooldownPolicy;
    use chrono::{Duration, Utc};
    let now = Utc::now();
    let pypi = MockRegistry::new("pypi")
        .with_version("demo", "0.0.3")
        .with_version_meta("demo", "0.0.3", Some(now - Duration::days(1)), false, false)
        .with_version_meta(
            "demo",
            "0.0.2",
            Some(now - Duration::days(20)),
            false,
            false,
        );
    let updater = PreCommitUpdater::with_registries(RegistrySet::with_single(
        AnnotationSource::PyPi,
        Arc::new(pypi),
    ));
    let options = UpdateOptions::new(false, false).with_cooldown_policy(
        CooldownPolicy {
            default: Duration::zero(),
            per_ecosystem: HashMap::from([("pypi".into(), Duration::days(7))]),
            strict: false,
            force_override: None,
        },
        now,
    );
    let mut options = options;
    options.bump_filter.major = false;
    options.bump_filter.minor = false;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("prek.toml");
    let original = "[[repos]]\nrepo = 'local'\n[[repos.hooks]]\nid = 'demo'\nlanguage = 'python'\nadditional_dependencies = ['demo==0.0.1']\n";
    std::fs::write(&file, original).unwrap();
    let result = updater
        .update(&file, &MockRegistry::new("github-releases"), options)
        .await
        .unwrap();
    assert_eq!(result.updated.len(), 1, "{result:?}");
    assert_eq!(result.updated[0].2, "0.0.2");
    assert_eq!(result.held_back.len(), 1);
    assert_eq!(result.update_bump(0), crate::updater::BumpKind::Patch);
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        original.replace("0.0.1", "0.0.2")
    );
}

#[tokio::test]
async fn revision_cooldown_and_precision_also_apply_to_toml() {
    use crate::cooldown::CooldownPolicy;
    use chrono::{Duration, Utc};
    let now = Utc::now();
    let registry = MockRegistry::new("github-releases")
        .with_version("owner/repo", "v3.0.0")
        .with_version_meta(
            "owner/repo",
            "v3.0.0",
            Some(now - Duration::days(1)),
            false,
            false,
        )
        .with_version_meta(
            "owner/repo",
            "v2.5.0",
            Some(now - Duration::days(20)),
            false,
            false,
        );
    let options = UpdateOptions::new(false, false).with_cooldown_policy(
        CooldownPolicy {
            default: Duration::days(7),
            per_ecosystem: HashMap::new(),
            strict: false,
            force_override: None,
        },
        now,
    );
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("prek.toml");
    let original = "repos = [{repo = 'https://github.com/owner/repo', rev = 'v1'}]\n";
    std::fs::write(&file, original).unwrap();
    let result = updater().update(&file, &registry, options).await.unwrap();
    assert_eq!(result.updated[0].2, "v2");
    assert_eq!(result.held_back.len(), 1);
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        original.replace("'v1'", "'v2'")
    );
}

#[tokio::test]
async fn same_package_in_different_ecosystems_keeps_correct_update_sources() {
    let original = "repos = [{repo = 'local', hooks = [{id = 'python', language = 'python', additional_dependencies = ['demo==1.0.0']}, {id = 'rust', language = 'rust', additional_dependencies = ['demo:1.0.0']}]}]";
    let (result, _) = run("prek.toml", original, UpdateOptions::new(true, false)).await;
    let report = crate::output::build_update_file_report(
        Path::new("prek.toml"),
        FileType::PreCommitConfig,
        &result,
        None,
        |_, _| "major",
    );
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["updates"][0]["source"], "pypi");
    assert_eq!(json["updates"][1]["source"], "crates");
}

#[tokio::test]
async fn pins_keep_each_ecosystem_source_even_for_identical_names_and_lines() {
    let original = "repos = [{repo = 'local', hooks = [{id = 'python', language = 'python', additional_dependencies = ['demo==1.0.0']}, {id = 'rust', language = 'rust', additional_dependencies = ['demo:1.0.0']}, {id = 'node', language = 'node', additional_dependencies = ['@scope/demo@^1.0.0']}]}]";
    let options = UpdateOptions::new(false, false).with_config(Arc::new(UpdConfig {
        pin: HashMap::from([
            ("demo".into(), "1.5.0".into()),
            ("@scope/demo".into(), "1.8.0".into()),
        ]),
        ..Default::default()
    }));
    let (result, written) = run("prek.toml", original, options).await;
    assert_eq!(result.pinned.len(), 3);
    let report = crate::output::build_update_file_report(
        Path::new("prek.toml"),
        FileType::PreCommitConfig,
        &result,
        None,
        |_, _| "minor",
    );
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["pinned"][0]["source"], "pypi");
    assert_eq!(json["pinned"][1]["source"], "crates");
    assert_eq!(json["pinned"][2]["source"], "npm");
    assert_eq!(
        written,
        original
            .replace("demo==1.0.0", "demo==1.5.0")
            .replace("demo:1.0.0", "demo:1.5.0")
            .replace("@scope/demo@^1.0.0", "@scope/demo@^1.8.0")
    );
}

#[tokio::test]
async fn same_named_cooldown_entries_report_their_own_registry_and_policy() {
    use crate::cooldown::CooldownPolicy;
    use chrono::{Duration, Utc};
    let now = Utc::now();
    for fallback in [true, false] {
        let registry = |name| {
            let registry = MockRegistry::new(name)
                .with_version("demo", "3.0.0")
                .with_version_meta("demo", "3.0.0", Some(now - Duration::days(1)), false, false);
            if fallback {
                registry.with_version_meta(
                    "demo",
                    "2.0.0",
                    Some(now - Duration::days(30)),
                    false,
                    false,
                )
            } else {
                registry
            }
        };
        let updater = PreCommitUpdater::with_registries(RegistrySet::with_sources(vec![
            (AnnotationSource::PyPi, Arc::new(registry("pypi"))),
            (AnnotationSource::Crates, Arc::new(registry("crates.io"))),
        ]));
        let policy = CooldownPolicy {
            default: Duration::zero(),
            per_ecosystem: HashMap::from([
                ("pypi".into(), Duration::days(7)),
                ("crates.io".into(), Duration::days(10)),
            ]),
            strict: false,
            force_override: None,
        };
        let options = UpdateOptions::new(true, false).with_cooldown_policy(policy.clone(), now);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prek.toml");
        std::fs::write(&file, "repos = [{repo = 'local', hooks = [{id = 'python', language = 'python', additional_dependencies = ['demo==1.0.0']}, {id = 'rust', language = 'rust', additional_dependencies = ['demo:1.0.0']}]}]").unwrap();
        let result = updater
            .update(&file, &MockRegistry::new("github-releases"), options)
            .await
            .unwrap();
        let report = crate::output::build_update_file_report(
            &file,
            FileType::PreCommitConfig,
            &result,
            Some(&policy),
            |_, _| "major",
        );
        let json = serde_json::to_value(report).unwrap();
        let entries = &json[if fallback {
            "held_back"
        } else {
            "skipped_by_cooldown"
        }];
        assert_eq!(entries[0]["source"], "pypi", "{json}");
        assert_eq!(entries[1]["source"], "crates", "{json}");
        assert_eq!(entries[0]["cooldown_seconds"], 7 * 86400);
        assert_eq!(entries[1]["cooldown_seconds"], 10 * 86400);
    }
}

/// The boundary the whole guard turns on. Every shape upd is able to move has
/// to stay movable, or the guard trades data destruction for silence.
#[test]
fn revs_are_split_into_the_ones_upd_can_move_and_the_ones_it_cannot() {
    for rev in [
        "v4.5.0",
        "24.3.0",
        "v0.11.0.1",
        "v1.0.0-rc1",
        "1.0.0-rc.1",
        "v6",
        "20250101",
        "v1.2.3+build.4",
        "go1.21.0",
    ] {
        assert_eq!(unreadable_rev(rev), None, "{rev} is a version tag");
    }

    for rev in [
        "2c9f875913ee60ca25ce70243dc24d5b6415598c",
        "C4A0B883114B00D8D76B479C820CE7950211C99B",
        "1234567890123456789012345678901234567890",
    ] {
        assert_eq!(
            unreadable_rev(rev),
            Some(UnreadableRev::CommitPin),
            "{rev} is a commit pin"
        );
    }

    for rev in [
        "2c9f875",
        "1.x",
        "main",
        "master",
        "HEAD",
        "stable",
        "release-4",
        "black-24.3.0",
        "2c9f875913ee60ca25ce70243dc24d5b6415598",
    ] {
        assert_eq!(
            unreadable_rev(rev),
            Some(UnreadableRev::NotAVersion),
            "{rev} is not a version tag"
        );
    }
}

/// A rev upd will not move must not cost a registry lookup either: the guard
/// runs before the batch that pre-fetches every repository's latest release, so
/// a config full of commit pins makes no requests at all. The `expect` counts
/// are the assertion; wiremock verifies them when the server drops.
#[tokio::test]
async fn a_guarded_rev_is_reported_without_a_lookup_while_its_neighbour_updates() {
    let server = MockServer::start().await;
    Mock::given(path("/repos/owner/readable/releases/latest"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"tag_name":"v2.0.0"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/repos/owner/pinned/releases/latest"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"tag_name":"v2.0.0"})),
        )
        .expect(0)
        .mount(&server)
        .await;

    let sha = "2c9f875913ee60ca25ce70243dc24d5b6415598c";
    let original = format!(
        "repos:\n- repo: https://github.com/owner/readable\n  rev: v1.0.0\n  hooks: []\n- repo: https://github.com/owner/pinned\n  rev: {sha}\n  hooks: []\n"
    );
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".pre-commit-config.yaml");
    std::fs::write(&file, &original).unwrap();
    let result = updater()
        .update(
            &file,
            &GitHubReleasesRegistry::with_api_url(server.uri()),
            UpdateOptions::new(false, false),
        )
        .await
        .unwrap();

    assert_eq!(result.updated.len(), 1, "{result:?}");
    assert_eq!(result.updated[0].0, "owner/readable", "{result:?}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        original.replace("rev: v1.0.0", "rev: v2.0.0"),
        "only the readable rev moves"
    );
    assert_eq!(result.skipped.len(), 1, "{result:?}");
    assert_eq!(result.skipped[0].package, "owner/pinned");
    assert_eq!(result.skipped[0].current, sha);
    assert_eq!(
        result.skipped[0].status,
        crate::updater::SkipStatus::NotExamined
    );
    assert_eq!(result.skipped[0].reason, "sha-pinned-rev");
    assert_eq!(result.skipped[0].line_number, Some(6));
}

/// Most hook repositories are mirrors that publish tags and never cut a GitHub
/// release, so a cooldown that reads publish dates from releases alone is off
/// for exactly the repositories pre-commit points at: the run reported
/// cooldown as unavailable for github-releases once and offered every hook
/// update anyway, however new.
#[tokio::test]
async fn a_hook_repository_without_releases_is_still_held_to_the_cooldown() {
    use crate::cooldown::CooldownPolicy;
    use chrono::{Duration, Utc};

    let now = Utc::now();
    let newer = "1111111111111111111111111111111111111111";
    let older = "2222222222222222222222222222222222222222";
    let server = MockServer::start().await;
    Mock::given(path("/repos/owner/mirror/releases/latest"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(path("/repos/owner/mirror/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;
    Mock::given(path("/repos/owner/mirror/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"name": "v1.1.0", "commit": {"sha": newer}},
            {"name": "v1.0.0", "commit": {"sha": older}},
        ])))
        .mount(&server)
        .await;
    for (tag, sha, age) in [("v1.1.0", newer, 1), ("v1.0.0", older, 200)] {
        Mock::given(path(format!("/repos/owner/mirror/git/ref/tags/{tag}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"object": {"sha": sha, "type": "commit"}})),
            )
            .mount(&server)
            .await;
        Mock::given(path(format!("/repos/owner/mirror/commits/{sha}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "sha": sha,
                "commit": {"committer": {"date": (now - Duration::days(age)).to_rfc3339()}},
            })))
            .mount(&server)
            .await;
    }

    let options = UpdateOptions::new(false, false).with_cooldown_policy(
        CooldownPolicy {
            default: Duration::days(7),
            ..Default::default()
        },
        now,
    );
    let notes = Arc::clone(&options.cooldown_unavailable_notes);
    let original = "repos:\n- repo: https://github.com/owner/mirror\n  rev: v1.0.0\n  hooks: []\n";
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".pre-commit-config.yaml");
    std::fs::write(&file, original).unwrap();

    let result = updater()
        .update(
            &file,
            &GitHubReleasesRegistry::with_api_url(server.uri()),
            options,
        )
        .await
        .unwrap();

    assert_eq!(
        result.skipped_by_cooldown.len(),
        1,
        "a release one day old is inside a seven day cooldown: {result:?}"
    );
    assert_eq!(result.skipped_by_cooldown[0].2, "v1.1.0");
    assert!(result.updated.is_empty(), "{result:?}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        original,
        "the rev stays where it is"
    );
    assert!(
        notes.lock().unwrap().is_empty(),
        "the dates were there to read: {:?}",
        notes.lock().unwrap()
    );
}

/// A hook repository and an Actions pin are both resolved by github-releases,
/// so a cooldown meant for one of them has to be named for the language rather
/// than the registry. The registry key here says no cooldown at all, which
/// leaves the hold-back attributable to the `pre-commit` key alone.
#[tokio::test]
async fn a_pre_commit_key_holds_a_hook_the_registry_key_would_release() {
    let (server, dir, file, original, now) = cooldown_key_fixture().await;
    let result = update_with_cooldown_keys(
        &server,
        &file,
        now,
        &[("github-releases", 0), ("pre-commit", 30)],
    )
    .await;

    assert_eq!(
        result.skipped_by_cooldown.len(),
        1,
        "the pre-commit key should have held v1.1.0 back: {result:?}"
    );
    assert_eq!(result.skipped_by_cooldown[0].2, "v1.1.0");
    assert!(result.updated.is_empty(), "{result:?}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    drop(dir);
}

/// The other half: a key named for a different language that shares the same
/// registry must not reach this file. Were the key read as the registry's, an
/// Actions cooldown would silently freeze every pre-commit hook in the run.
#[tokio::test]
async fn an_actions_key_does_not_reach_a_pre_commit_hook() {
    let (server, dir, file, _original, now) = cooldown_key_fixture().await;
    let result = update_with_cooldown_keys(&server, &file, now, &[("actions", 30)]).await;

    assert!(
        result.skipped_by_cooldown.is_empty(),
        "an actions cooldown does not apply to a hook: {result:?}"
    );
    assert_eq!(
        result
            .updated
            .iter()
            .map(|(_, _, new, _)| new.as_str())
            .collect::<Vec<_>>(),
        ["v1.1.0"],
        "{result:?}"
    );
    drop(dir);
}

/// A hook repository whose newest release is one day old and whose previous
/// release is two hundred days old, pinned at the older one.
async fn cooldown_key_fixture() -> (
    MockServer,
    tempfile::TempDir,
    std::path::PathBuf,
    String,
    chrono::DateTime<chrono::Utc>,
) {
    use chrono::{Duration, Utc};

    let now = Utc::now();
    let server = MockServer::start().await;
    Mock::given(path("/repos/owner/hook/releases/latest"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"tag_name": "v1.1.0"})),
        )
        .mount(&server)
        .await;
    Mock::given(path("/repos/owner/hook/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"tag_name": "v1.1.0", "published_at": (now - Duration::days(1)).to_rfc3339()},
            {"tag_name": "v1.0.0", "published_at": (now - Duration::days(200)).to_rfc3339()},
        ])))
        .mount(&server)
        .await;

    let original = "repos:\n- repo: https://github.com/owner/hook\n  rev: v1.0.0\n  hooks: []\n";
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".pre-commit-config.yaml");
    std::fs::write(&file, original).unwrap();
    (server, dir, file, original.to_string(), now)
}

/// Run the updater over that fixture under a policy whose only content is the
/// named `[cooldown.ecosystem]` keys, asked as a pre-commit file.
async fn update_with_cooldown_keys(
    server: &MockServer,
    file: &std::path::Path,
    now: chrono::DateTime<chrono::Utc>,
    keys: &[(&str, i64)],
) -> crate::updater::UpdateResult {
    use crate::cooldown::CooldownPolicy;
    use chrono::Duration;

    let policy = CooldownPolicy {
        default: Duration::zero(),
        per_ecosystem: keys
            .iter()
            .map(|(key, days)| ((*key).to_string(), Duration::days(*days)))
            .collect(),
        strict: false,
        force_override: None,
    };
    let options = UpdateOptions::new(false, false)
        .with_cooldown_policy(policy, now)
        .with_cooldown_lang(crate::updater::Lang::PreCommit);
    updater()
        .update(
            file,
            &GitHubReleasesRegistry::with_api_url(server.uri()),
            options,
        )
        .await
        .unwrap()
}

/// A repository the run was told to leave alone is not also reported as
/// blocked: an ignore and a `--package` filter are answers, not refusals.
#[tokio::test]
async fn an_ignored_or_filtered_repository_with_an_unreadable_rev_is_not_reported_as_blocked() {
    let original = "repos:\n- repo: https://github.com/owner/repo\n  rev: main\n  hooks: []\n";

    let (result, written) = run(
        ".pre-commit-config.yaml",
        original,
        UpdateOptions::new(false, false).with_config(Arc::new(UpdConfig {
            ignore: vec!["owner/repo".into()],
            ..Default::default()
        })),
    )
    .await;
    assert!(result.skipped.is_empty(), "{result:?}");
    assert_eq!(result.ignored.len(), 1, "{result:?}");
    assert_eq!(written, original);

    let (result, written) = run(
        ".pre-commit-config.yaml",
        original,
        UpdateOptions::new(false, false).with_packages(vec!["something-else".into()]),
    )
    .await;
    assert!(result.skipped.is_empty(), "{result:?}");
    assert_eq!(written, original);
}

#[tokio::test]
async fn strict_cooldown_holds_tag_only_revisions_but_an_explicit_pin_still_applies() {
    use chrono::{Duration, Utc};
    let registry = MockRegistry::new("github-releases").with_version("owner/repo", "v1.2.0");
    for pinned in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".pre-commit-config.yaml");
        let original = "repos:\n  - repo: https://github.com/owner/repo\n    rev: v1.0.0\n    hooks: [{id: sample}]\n";
        std::fs::write(&file, original).unwrap();
        let mut options = UpdateOptions::new(false, false).with_cooldown_policy(
            CooldownPolicy {
                strict: true,
                default: Duration::days(7),
                ..Default::default()
            },
            Utc::now(),
        );
        if pinned {
            options = options.with_config(Arc::new(UpdConfig {
                pin: HashMap::from([("owner/repo".into(), "v1.2.0".into())]),
                ..Default::default()
            }));
        }
        let result = updater().update(&file, &registry, options).await.unwrap();
        assert!(result.errors.is_empty(), "{result:?}");
        if pinned {
            assert_eq!(result.pinned.len(), 1, "{result:?}");
            assert!(
                std::fs::read_to_string(file)
                    .unwrap()
                    .contains("rev: v1.2.0")
            );
        } else {
            assert_eq!(std::fs::read_to_string(file).unwrap(), original);
            assert_eq!(result.skipped_by_cooldown.len(), 1, "{result:?}");
            assert!(result.skipped_by_cooldown[0].3.is_none());
        }
    }
}
