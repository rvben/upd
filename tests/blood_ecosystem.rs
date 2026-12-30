//! End-to-end Blood ecosystem tests through the public CLI: discovery of
//! `package.blood`, `.Git` tag resolution against a local GitHub API, and
//! the `--lock` delegation to `blood pkg lock`.

#![cfg(unix)]

// The built binary's path, provided by Cargo for integration tests.
fn upd_bin() -> &'static str {
    env!("CARGO_BIN_EXE_upd")
}
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const FIXTURE_MANIFEST: &str = include_str!("fixtures/blood/package.blood");
const FIXTURE_LOCK: &str = include_str!("fixtures/blood/package.lock");

/// The newest tag the fake GitHub API reports for example/lib.
const LIB_LATEST_TAG: &str = "v0.2.0";

/// A wiremock GitHub API answering the releases/latest lookup the GitHub
/// releases registry makes for `example/lib`.
async fn start_github(tag: &str) -> (MockServer, String) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/example/lib/releases/latest"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(format!(r#"{{"tag_name":"{tag}"}}"#)),
        )
        .mount(&server)
        .await;
    let uri = server.uri();
    (server, uri)
}

/// Run `upd` with the GitHub API override and a private cache directory.
fn run_upd(args: &[&str], cwd: &Path, github_api: &str) -> (String, String, i32) {
    let mut cmd = Command::new(upd_bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .env("GITHUB_TOKEN", "local-test-only")
        .env("GITHUB_API_URL", github_api)
        .env("UPD_CACHE_DIR", cwd.join("upd-cache"));
    let output = cmd.output().expect("upd ran");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().unwrap_or(-1),
    )
}

/// A copied fixture project: the manifest and the lockfile it resolved.
fn scaffold() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let manifest = dir.path().join("package.blood");
    fs::write(&manifest, FIXTURE_MANIFEST).unwrap();
    fs::write(dir.path().join("package.lock"), FIXTURE_LOCK).unwrap();
    (dir, manifest)
}

#[tokio::test(flavor = "multi_thread")]
async fn github_cache_is_scoped_to_the_api_server_across_file_types() {
    let (first, first_api) = start_github("v0.2.0").await;
    let (second, second_api) = start_github("v0.3.0").await;
    let (dir, _) = scaffold();
    fs::write(
        dir.path().join("version.sh"),
        "VERSION=v0.1.0 # upd: github-releases example/lib\n",
    )
    .unwrap();
    let latest = |api: &str, file: &str| {
        let (stdout, stderr, code) =
            run_upd(&["--dry-run", "--output", "json", file], dir.path(), api);
        assert_eq!(code, 1, "{stdout}\n{stderr}");
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        report["files"][0]["updates"][0]["latest"].clone()
    };
    assert_eq!(latest(&first_api, "package.blood"), "v0.2.0");
    assert_eq!(latest(&second_api, "version.sh"), "v0.3.0");
    assert_eq!(latest(&first_api, "version.sh"), "v0.2.0");
    assert_eq!(latest(&second_api, "package.blood"), "v0.3.0");
    assert_eq!(first.received_requests().await.unwrap().len(), 1);
    assert_eq!(second.received_requests().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn dry_run_reports_package_blood_updates_without_writing() {
    let (_server, github_api) = start_github(LIB_LATEST_TAG).await;
    let (dir, manifest) = scaffold();

    let (stdout, stderr, code) = run_upd(
        &[
            "--dry-run",
            "--no-cache",
            "--output",
            "json",
            manifest.to_str().unwrap(),
        ],
        dir.path(),
        &github_api,
    );

    // A dry run with pending updates exits 1, as it does for every ecosystem.
    assert_eq!(code, 1, "upd failed: {stdout}\n{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{stdout}");
    assert_eq!(files[0]["file_type"], "package_blood");
    assert_eq!(files[0]["lang"], "blood");
    let updates = files[0]["updates"].as_array().unwrap();
    assert_eq!(updates.len(), 1, "{stdout}");
    assert_eq!(updates[0]["package"], "lib");
    assert_eq!(updates[0]["current"], "v0.1.0");
    assert_eq!(updates[0]["latest"], LIB_LATEST_TAG);
    assert_eq!(report["summary"]["updates_total"], 1);

    // The manifest is untouched until --apply.
    assert_eq!(fs::read_to_string(&manifest).unwrap(), FIXTURE_MANIFEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_moves_the_tag_and_preserves_the_rest_of_the_file() {
    let (_server, github_api) = start_github(LIB_LATEST_TAG).await;
    let (dir, manifest) = scaffold();

    let (stdout, stderr, code) = run_upd(
        &["--apply", "--no-cache", manifest.to_str().unwrap()],
        dir.path(),
        &github_api,
    );
    assert_eq!(code, 0, "upd failed: {stdout}\n{stderr}");

    // Only the tag string changed; the lockfile is never hand-edited.
    assert_eq!(
        fs::read_to_string(&manifest).unwrap(),
        FIXTURE_MANIFEST.replace("\"v0.1.0\"", &format!("\"{LIB_LATEST_TAG}\""))
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("package.lock")).unwrap(),
        FIXTURE_LOCK
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lock_refresh_delegates_to_blood_pkg_lock() {
    let (_server, github_api) = start_github(LIB_LATEST_TAG).await;
    let (dir, manifest) = scaffold();

    let bin_dir = TempDir::new().unwrap();
    let marker = dir.path().join("blood-invocations");
    fs::write(
        bin_dir.path().join("blood"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"blood 0.0.26 (fake)\"; exit 0; fi\necho \"$@\" >> {}\nexit 0\n",
            marker.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        bin_dir.path().join("blood"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        bin_dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let mut cmd = Command::new(upd_bin());
    cmd.args([
        "--apply",
        "--lock",
        "--no-cache",
        "--output",
        "json",
        manifest.to_str().unwrap(),
    ])
    .current_dir(dir.path())
    .env("NO_COLOR", "1")
    .env("GITHUB_TOKEN", "local-test-only")
    .env("GITHUB_API_URL", &github_api)
    .env("UPD_CACHE_DIR", dir.path().join("upd-cache"))
    .env("PATH", &path);
    let output = cmd.output().expect("upd ran");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "upd failed: {stdout}\n{stderr}");

    // The fake blood saw the documented lock invocation, and the
    // manifest moved to the newest tag.
    let invocations = fs::read_to_string(&marker).unwrap();
    assert_eq!(invocations.trim(), "pkg lock");
    let after = fs::read_to_string(&manifest).unwrap();
    assert!(after.contains(&format!("tag: \"{LIB_LATEST_TAG}\"")));
}

#[test]
fn align_only_copies_exact_tags_between_matching_repositories() {
    let dir = TempDir::new().unwrap();
    let write = |folder: &str, url: &str, tag: &str| {
        let path = dir.path().join(folder);
        fs::create_dir(&path).unwrap();
        let file = path.join("package.blood");
        let text = FIXTURE_MANIFEST
            .replace("https://github.com/example/lib.git", url)
            .replace("v0.1.0", tag);
        fs::write(&file, &text).unwrap();
        (file, text)
    };
    let (old, before) = write("old", "git@github.com:Example/lib.git", "0.1");
    let (new, latest) = write("new", "https://github.com/example/lib", "v0.2.3");
    let (alias, text) = write("alias", "https://github.com/example/lib", "v0.1.0");
    let mixed = text.replace("name: \"lib\"", "name: \"Lib\"");
    fs::write(&alias, &mixed).unwrap();
    let (other, unrelated) = write("other", "https://github.com/other/lib", "v1.0.0");
    let (external, unknown) = write("external", "https://example.org/example/lib", "v2.0.0");

    let (stdout, stderr, code) =
        run_upd(&["align", "--apply", "."], dir.path(), "http://127.0.0.1:1");
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert_eq!(fs::read_to_string(other).unwrap(), unrelated);
    assert_eq!(
        fs::read_to_string(alias).unwrap(),
        mixed.replace("v0.1.0", "v0.2.3")
    );
    assert_eq!(fs::read_to_string(external).unwrap(), unknown);
    assert_eq!(fs::read_to_string(new).unwrap(), latest);
    assert_eq!(
        fs::read_to_string(old).unwrap(),
        before.replace("\"0.1\"", "\"v0.2.3\"")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lang_filters_select_blood_files_like_any_ecosystem() {
    let (_server, github_api) = start_github(LIB_LATEST_TAG).await;
    let (dir, _manifest) = scaffold();

    let (stdout, stderr, code) = run_upd(
        &[
            "--dry-run",
            "--no-cache",
            "--lang",
            "blood",
            "--output",
            "json",
            dir.path().to_str().unwrap(),
        ],
        dir.path(),
        &github_api,
    );
    assert_eq!(code, 1, "upd failed: {stdout}\n{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["files"].as_array().unwrap().len(), 1);

    // Another ecosystem's selection leaves the file unread.
    let (stdout, stderr, code) = run_upd(
        &[
            "--dry-run",
            "--no-cache",
            "--lang",
            "python",
            "--output",
            "json",
            dir.path().to_str().unwrap(),
        ],
        dir.path(),
        &github_api,
    );
    assert_eq!(code, 0, "upd failed: {stdout}\n{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        report["files"].as_array().unwrap().len(),
        0,
        "--lang python must not open a package.blood: {stdout}"
    );
}
