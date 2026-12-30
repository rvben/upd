//! Exercise workflow discovery, grouped refresh and rollback through the CLI.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use tempfile::TempDir;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

const WORKFLOW: &str = "name: CI\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: example/lib@v1.2.3\n";

async fn run(args: &[&str], lock: bool, gh: &str, workflow: &str) -> (TempDir, bool, String) {
    let server = MockServer::start().await;
    Mock::given(path("/repos/example/lib/releases/latest"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"tag_name":"v2.0.0"})),
        )
        .mount(&server)
        .await;
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let dir = root.join(".github/workflows");
    fs::create_dir_all(&dir).unwrap();
    for name in ["ci.yml", "publish.yaml"] {
        fs::write(dir.join(name), workflow).unwrap();
    }
    if lock {
        fs::write(dir.join("actions.lock"), "before").unwrap();
    }
    fs::write(
        root.join("gh"),
        format!(
            "#!/bin/sh\nset -eu\n[ \"$1\" != --version ] || exit 0\necho \"$@\" >> \"$LOG\"\n{gh}\n"
        ),
    )
    .unwrap();
    fs::set_permissions(root.join("gh"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_upd"))
        .args(args)
        .arg(".")
        .current_dir(root)
        .env("GITHUB_API_URL", server.uri())
        .env("GITHUB_TOKEN", "test")
        .env("UPD_CACHE_DIR", root.join("cache"))
        .env("LOG", root.join("calls"))
        .env("PATH", format!("{}:/bin:/usr/bin", root.display()))
        .output()
        .unwrap();
    (
        project,
        out.status.success(),
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn refresh_once_after_all_workflows_are_written() {
    let (project, ok, output) = run(
        &["--apply", "--lock"],
        true,
        r#"
[ "$(cd "$GH_ACTIONS_LOCK_REPO_ROOT" && pwd)" = "$PWD" ]
grep -q '@v2.0.0' .github/workflows/ci.yml
grep -q '@v2.0.0' .github/workflows/publish.yaml
echo fresh > .github/workflows/actions.lock"#,
        &WORKFLOW.replace(
            "example/lib@v1.2.3",
            "example/lib@v1.2.3 # upd: github-releases example/lib",
        ),
    )
    .await;
    assert!(ok, "{output}");
    let root = project.path();
    assert_eq!(
        fs::read_to_string(root.join(".github/workflows/actions.lock")).unwrap(),
        "fresh\n",
        "{output}"
    );
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "actions-lock --no-narrow --no-interactive\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_extension_restores_both_workflows_and_lock() {
    let (project, ok, output) = run(
        &["--apply", "--lock"],
        true,
        "echo partial > .github/workflows/actions.lock\necho 'extension failed' >&2\nexit 1",
        WORKFLOW,
    )
    .await;
    assert!(
        !ok && output.contains("extension failed") && output.contains("gh actions-lock"),
        "{output}"
    );
    let dir = project.path().join(".github/workflows");
    for name in ["ci.yml", "publish.yaml"] {
        assert_eq!(fs::read_to_string(dir.join(name)).unwrap(), WORKFLOW);
    }
    assert_eq!(
        fs::read_to_string(dir.join("actions.lock")).unwrap(),
        "before"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn requires_lock_flag_existing_lock_and_an_action_edit() {
    let current = WORKFLOW.replace("v1.2.3", "v2.0.0");
    for (args, lock, input) in [
        (&["--apply"][..], true, WORKFLOW),
        (&["--apply", "--lock"], false, WORKFLOW),
        (&["--apply", "--lock"], true, current.as_str()),
        (
            &["--apply", "--lock"],
            true,
            "env:\n  VERSION: v1.2.3 # upd: github-releases example/lib\n",
        ),
    ] {
        let (project, ok, output) = run(args, lock, "exit 1", input).await;
        assert!(ok, "{output}");
        assert!(!project.path().join("calls").exists(), "{output}");
        let dir = project.path().join(".github/workflows");
        assert_eq!(dir.join("actions.lock").exists(), lock);
        assert!(
            fs::read_to_string(dir.join("ci.yml"))
                .unwrap()
                .contains("v2.0.0"),
            "{output}"
        );
    }
}
