//! `[npm.dist-tags]` exercised through the public CLI.

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const MANIFEST: &str = r#"{
  "dependencies": {
    "htmx.org": "4.0.0"
  }
}
"#;

async fn registry() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/htmx.org"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "dist-tags": {"latest": "2.0.11", "next": "4.0.2"},
            "versions": {"2.0.11": {}, "4.0.0": {}, "4.0.1": {}, "4.0.2": {}},
            "time": {
                "2.0.11": "2025-01-01T00:00:00.000Z",
                "4.0.0": "2025-01-01T00:00:00.000Z",
                "4.0.1": "2025-01-01T00:00:00.000Z",
                "4.0.2": "2999-01-01T00:00:00.000Z"
            }
        })))
        .mount(&server)
        .await;
    server
}

fn run(dir: &Path, server: &MockServer, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_upd"))
        .args(["--apply", "--lang", "node", "package.json"])
        .args(args)
        .env("NPM_REGISTRY", server.uri())
        .env("UPD_CACHE_DIR", dir.join("cache"))
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join("xdg"))
        .current_dir(dir)
        .output()
        .expect("upd ran")
}

fn project(config: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("package.json"), MANIFEST).unwrap();
    std::fs::write(dir.path().join(".updrc.toml"), config).unwrap();
    dir
}

fn manifest(dir: &TempDir) -> String {
    std::fs::read_to_string(dir.path().join("package.json")).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_configured_tag_is_followed_and_cached() {
    let server = registry().await;
    let dir = project("[npm.dist-tags]\n\"htmx.org\" = \"next\"\n");
    let mut requests = Vec::new();
    for _ in 0..2 {
        std::fs::write(dir.path().join("package.json"), MANIFEST).unwrap();
        let output = run(dir.path(), &server, &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(manifest(&dir), MANIFEST.replace("4.0.0", "4.0.2"));
        requests.push(server.received_requests().await.unwrap().len());
    }
    assert!(requests[0] > 0);
    assert_eq!(requests[0], requests[1], "the second run asks nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tag_the_package_lacks_fails_the_run_and_writes_nothing() {
    let server = registry().await;
    let dir = project("[npm.dist-tags]\n\"htmx.org\" = \"beta\"\n");
    let output = run(dir.path(), &server, &["--no-cache"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(printed.contains("no dist-tag 'beta'"), "{printed}");
    assert_eq!(manifest(&dir), MANIFEST);
}

/// 4.0.1 is old enough to install, and is not what the tag names.
#[tokio::test(flavor = "multi_thread")]
async fn a_tag_inside_the_cooldown_waits_instead_of_taking_an_older_release() {
    let server = registry().await;
    let dir = project("[npm.dist-tags]\n\"htmx.org\" = \"next\"\n");
    let output = run(
        dir.path(),
        &server,
        &["--no-cache", "--min-age", "7d", "--output", "json"],
    );
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["files"][0]["skipped_by_cooldown"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "{report}"
    );
    assert_eq!(manifest(&dir), MANIFEST);
}
