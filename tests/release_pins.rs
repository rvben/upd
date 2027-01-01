//! Cross-file contract for release-derived integration defaults.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

const MANIFEST: &str = include_str!("../release-pins.json");
const CI_WORKFLOW: &str = include_str!("../.github/workflows/ci.yml");
const MISE_CONFIG: &str = include_str!("../.mise.toml");
const RELEASE_WORKFLOW: &str = include_str!("../.github/workflows/release.yml");
const RUST_TOOLCHAIN: &str = include_str!("../rust-toolchain.toml");
const SYNC_WORKFLOW: &str = include_str!("../.github/workflows/sync-release-pins.yml");
const VERSHIP_CONFIG: &str = include_str!("../vership.toml");

fn manifest() -> serde_json::Value {
    serde_json::from_str(MANIFEST).expect("release-pins.json is valid JSON")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn every_release_pin_consumer_matches_the_manifest() {
    let manifest = manifest();
    assert_eq!(manifest["schema"], 1);
    let version = manifest["version"].as_str().unwrap();
    let assets = manifest["assets"].as_object().unwrap();
    assert_eq!(assets.len(), 3);

    type Consumers<'a> = BTreeMap<&'a str, (usize, &'a [(&'a str, usize)])>;
    let consumers: Consumers<'_> = BTreeMap::from([
        (
            "ci/gitlab-dependency-update.yml",
            (
                2,
                &[
                    ("aarch64-unknown-linux-gnu", 1),
                    ("x86_64-unknown-linux-gnu", 1),
                    ("x86_64-unknown-linux-musl", 1),
                ][..],
            ),
        ),
        (
            "ci/gitlab-organization-update.yml",
            (
                2,
                &[
                    ("aarch64-unknown-linux-gnu", 1),
                    ("x86_64-unknown-linux-gnu", 1),
                    ("x86_64-unknown-linux-musl", 1),
                ][..],
            ),
        ),
        (
            "docs/github-actions.md",
            (1, &[("x86_64-unknown-linux-gnu", 1)][..]),
        ),
        (
            "docs/gitlab.md",
            (2, &[("x86_64-unknown-linux-gnu", 1)][..]),
        ),
    ]);

    for (relative, (expected_versions, expected_hashes)) in consumers {
        let content = std::fs::read_to_string(repo_root().join(relative)).unwrap();
        let expected_versions = expected_versions
            + usize::from(manifest.get("image").is_some() && relative.starts_with("ci/"));
        assert_eq!(
            content.matches(version).count(),
            expected_versions,
            "unexpected release-version count in {relative}"
        );
        for (target, expected_count) in expected_hashes {
            let checksum = assets[*target]["sha256"].as_str().unwrap();
            assert_eq!(
                content.matches(checksum).count(),
                *expected_count,
                "unexpected {target} checksum count in {relative}"
            );
        }
    }
}

#[test]
fn release_pin_synchronizer_accepts_the_checked_in_state() {
    let output = Command::new("python3")
        .arg(repo_root().join("scripts/sync-release-pins.py"))
        .arg("--check")
        .current_dir(repo_root())
        .output()
        .expect("python3 starts");
    assert!(
        output.status.success(),
        "synchronizer failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("release pins are consistent"));
}

#[test]
fn every_repository_workflow_pins_external_actions_to_full_commits() {
    let directory = repo_root().join(".github/workflows");
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if !matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("yml" | "yaml")
        ) {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy();
        let workflow = std::fs::read_to_string(&path).unwrap();
        for line in workflow.lines() {
            let trimmed = line.trim();
            let Some(reference) = trimmed
                .strip_prefix("uses: ")
                .or_else(|| trimmed.strip_prefix("- uses: "))
            else {
                continue;
            };
            if reference.starts_with("./") {
                continue;
            }
            let revision = reference
                .split_once('@')
                .unwrap_or_else(|| panic!("{name} workflow action lacks a revision: {reference}"))
                .1
                .split_whitespace()
                .next()
                .unwrap();
            assert!(
                revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "{name} workflow action is not commit-pinned: {reference}"
            );
        }
    }
}

#[test]
fn release_pin_publication_keeps_its_recovery_and_integrity_guards() {
    assert!(RELEASE_WORKFLOW.contains("fail_on_unmatched_files: true"));
    assert!(RELEASE_WORKFLOW.contains("actions/attest@"));
    assert!(RELEASE_WORKFLOW.contains("uses: ./.github/workflows/sync-release-pins.yml"));
    assert!(SYNC_WORKFLOW.contains("git merge-base --is-ancestor"));
    assert!(SYNC_WORKFLOW.contains("gh attestation verify"));
    assert!(!SYNC_WORKFLOW.contains("HEAD:refs/heads/main"));
    assert!(SYNC_WORKFLOW.contains("gh pr create --base main"));
    assert!(SYNC_WORKFLOW.contains("HEAD:refs/heads/$branch"));
    let staged = SYNC_WORKFLOW
        .split_once("          git add \\\n")
        .unwrap()
        .1
        .split_once("          git commit")
        .unwrap()
        .0;
    assert!(!staged.contains(".github/workflows/"));
    assert!(!SYNC_WORKFLOW.contains("git push --force "));
    assert!(SYNC_WORKFLOW.contains("pull-requests: write"));
    assert!(!VERSHIP_CONFIG.contains("post-push"));

    let validation = SYNC_WORKFLOW
        .split_once("      - name: Validate generated change\n")
        .expect("release-pin workflow has a validation step")
        .1
        .split_once("      - name: Propose verified pins\n")
        .expect("validation precedes publication")
        .0;
    for token in validation.split_whitespace() {
        let path = token.trim_end_matches('\\');
        if path.starts_with(".github/workflows/") {
            assert!(
                repo_root().join(path).is_file(),
                "release-pin validation references missing workflow {path}"
            );
        }
    }
}

#[test]
fn every_workflow_that_runs_the_test_suite_installs_its_tools() {
    let workflows = repo_root().join(".github/workflows");
    let mut suite_runners = Vec::new();
    for entry in std::fs::read_dir(&workflows).expect("the workflows directory is readable") {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // A command is either a whole line of a run block or the value of a
        // `run:` or `*-command:` key.
        let invokes = |command: &str| {
            text.lines()
                .filter(|line| {
                    let line = line.trim();
                    line == command || line.ends_with(&format!(": {command}"))
                })
                .count()
        };
        if invokes("make check") + invokes("make ci") > 0 {
            assert_eq!(
                invokes("make test-tools"),
                1,
                "{name} runs the test suite, so it must install the suite's tools once with make test-tools"
            );
            suite_runners.push(name);
        }
    }
    suite_runners.sort();
    assert_eq!(
        suite_runners,
        [
            "ci.yml",
            "dependencies.yml",
            "release.yml",
            "remediate-dependencies.yml",
            "sync-release-pins.yml",
        ],
        "the scan should find every workflow known to run the suite"
    );

    let makefile = include_str!("../Makefile");
    let recipe = makefile
        .split_once("\ntest-tools:\n")
        .map(|(_, rest)| rest.split("\n\n").next().unwrap_or_default())
        .expect("the Makefile should have a test-tools target");
    assert!(
        recipe.contains("mise install rust uv"),
        "test-tools must install uv through mise where mise exists: {recipe}"
    );
    assert!(
        recipe.contains("pipx install --force \"uv==$(UV_VERSION)\""),
        "test-tools must install the pinned uv where mise is absent: {recipe}"
    );
    let pinned = MISE_CONFIG
        .lines()
        .find_map(|line| line.strip_prefix("uv = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect(".mise.toml pins uv");
    let output = Command::new("make")
        .args(["--no-print-directory", "-n", "test-tools"])
        .current_dir(repo_root())
        .output()
        .expect("make runs");
    let dry_run = String::from_utf8(output.stdout).unwrap();
    assert!(
        dry_run.contains(&format!("pipx install --force \"uv=={pinned}\"")),
        "UV_VERSION must resolve to the uv version .mise.toml pins: {dry_run}"
    );
}

/// Neither the pre-push hook nor Vership runs the test suite, so the release
/// workflow is what keeps a commit that fails it from being published.
#[test]
fn every_publishing_job_waits_for_the_test_suite() {
    let mut jobs: Vec<(&str, Vec<&str>)> = Vec::new();
    let (_, body) = RELEASE_WORKFLOW
        .split_once("\njobs:\n")
        .expect("the release workflow has jobs");
    for line in body.lines() {
        let indent = line.len() - line.trim_start().len();
        if indent == 2 && line.ends_with(':') {
            jobs.push((line.trim().trim_end_matches(':'), Vec::new()));
        } else if let Some((_, lines)) = jobs.last_mut() {
            lines.push(line);
        }
    }
    let job = |name: &str| {
        &jobs
            .iter()
            .find(|(job, _)| *job == name)
            .unwrap_or_else(|| panic!("the release workflow has a {name} job"))
            .1
    };
    let waits_for = |name: &str, needed: &str| {
        job(name)
            .iter()
            .find_map(|line| line.strip_prefix("    needs: "))
            .unwrap_or_default()
            .trim_matches(['[', ']'])
            .split(", ")
            .any(|need| need == needed)
    };

    assert!(
        job("test").contains(&"        run: make check"),
        "the test job must run the whole suite"
    );
    // A job that can publish asks for a write permission.
    let publishing: Vec<&str> = jobs
        .iter()
        .filter(|(_, lines)| lines.iter().any(|line| line.ends_with(": write")))
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(
        publishing,
        [
            "container-platform",
            "container",
            "release",
            "synchronize-release-pins",
        ]
    );
    for name in publishing {
        assert!(
            waits_for(name, "test") || waits_for(name, "release"),
            "{name} must wait for the test job"
        );
        assert!(
            !job(name).iter().any(|line| line.contains("always()")
                || line.contains("failure()")
                || line.contains("!cancelled()")),
            "{name} must not run after a failed test job"
        );
    }
}

#[test]
fn ci_and_release_jobs_install_only_the_tools_they_use() {
    for (name, workflow) in [("CI", CI_WORKFLOW), ("release", RELEASE_WORKFLOW)] {
        assert!(
            !workflow.contains("install: true"),
            "{name} must not ask mise-action to install every configured tool"
        );
        assert!(
            !workflow.contains("mise install --yes"),
            "{name} must not install unrelated tools as a single concurrent batch"
        );
    }
    assert!(
        !RELEASE_WORKFLOW.contains("mise exec --"),
        "release commands must name their tools so mise does not install unrelated tools",
    );
    assert!(RELEASE_WORKFLOW.contains("mise exec github:PyO3/maturin -- maturin sdist"));
    assert!(RELEASE_WORKFLOW.contains("mise exec cargo:cargo-zigbuild -- cargo zigbuild"));
    assert_eq!(CI_WORKFLOW.matches("run: make target-toolchain").count(), 1);
    assert!(!CI_WORKFLOW.contains("run: mise install"));
    let recipe: Vec<&str> = include_str!("../Makefile")
        .split_once("\ntarget-toolchain:\n")
        .expect("the Makefile should have a target-toolchain target")
        .1
        .lines()
        .take_while(|line| line.starts_with('\t'))
        .map(str::trim)
        .filter(|line| line.contains("mise"))
        .collect();
    assert_eq!(
        recipe,
        ["mise install rust"],
        "target-toolchain must install Rust and no other configured tool"
    );
    assert!(RELEASE_WORKFLOW.contains("mise install cargo-binstall"));
    assert!(!RELEASE_WORKFLOW.contains("mise install cargo:cargo-binstall"));
    assert!(RELEASE_WORKFLOW.contains("run: mise install github:PyO3/maturin"));
    assert!(!RELEASE_WORKFLOW.contains("mise install cargo:maturin"));
    assert!(!RELEASE_WORKFLOW.contains("mise install rust python zig"));
    assert!(RELEASE_WORKFLOW.contains(
        "if: matrix.os == 'ubuntu-latest'\n        run: |\n          mise install cargo-binstall\n          mise install zig cargo:cargo-zigbuild"
    ));

    let mise: toml::Value =
        toml::from_str(include_str!("../.mise.toml")).expect(".mise.toml should be valid TOML");
    assert!(
        mise["tools"]["cargo-binstall"]
            .as_str()
            .is_some_and(|version| !version.is_empty()),
        "cargo-binstall must use mise's prebuilt registry backend",
    );
    assert!(
        mise["tools"].get("cargo:cargo-binstall").is_none(),
        "cargo-binstall must not bootstrap itself from source",
    );
    assert_eq!(mise["min_version"].as_str(), Some("2026.4.19"));
    assert!(
        mise["tools"]["github:PyO3/maturin"]
            .as_str()
            .is_some_and(|version| !version.is_empty()),
        "maturin must use mise's attestation-verifying GitHub backend",
    );
    assert!(mise["tools"].get("cargo:maturin").is_none());
    assert_eq!(
        mise["settings"]["cargo"]["binstall"].as_bool(),
        Some(true),
        "Cargo tools must prefer cargo-binstall's prebuilt artifacts",
    );
    assert_eq!(
        mise["env"]["BINSTALL_DISABLE_TELEMETRY"].as_str(),
        Some("true"),
    );
    let setup = mise["tasks"]["setup"]["run"]
        .as_str()
        .expect("setup task should be a script");
    assert!(!setup.lines().any(|line| line.trim() == "mise install"));
    assert!(setup.contains("mise install github:PyO3/maturin"));
    assert!(setup.contains("mise install cargo-binstall"));
}

#[test]
fn mise_and_rustup_select_the_same_rust_toolchain() {
    let mise: toml::Value = toml::from_str(MISE_CONFIG).unwrap();
    let rustup: toml::Value = toml::from_str(RUST_TOOLCHAIN).unwrap();
    assert_eq!(mise["tools"]["rust"], rustup["toolchain"]["channel"]);
}
