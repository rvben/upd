//! Integration coverage for the `update --apply --lock` wiring that syncs a
//! nested Cargo workspace (the cargo-fuzz layout) after a root Cargo
//! lockfile refresh. `src/nested_lock.rs` has its own unit tests proving the
//! sync logic repairs a real `cargo check --locked` failure; this file
//! proves the CLI actually calls that logic and reports the result in its
//! JSON output, which is the part a unit test on the module alone cannot
//! see. `cargo` itself is faked here (matching `tests/lock_cooldown.rs` and
//! `tests/fix_audit_floors.rs`) since this file is checking the wiring, not
//! cargo's own dependency resolution, and a real registry bump would need
//! network access. The fake is a shell script, so this file runs on Unix
//! only.
#![cfg(unix)]

use std::fs;
use std::process::Command;

fn upd_bin() -> &'static str {
    env!("CARGO_BIN_EXE_upd")
}

fn run_with_env(
    args: &[&str],
    cwd: &std::path::Path,
    env: &[(&str, &str)],
) -> (String, String, i32) {
    let mut cmd = Command::new(upd_bin());
    cmd.args(args).current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("failed to run upd");
    (
        String::from_utf8(output.stdout).expect("stdout not UTF-8"),
        String::from_utf8(output.stderr).expect("stderr not UTF-8"),
        output.status.code().unwrap_or(-1),
    )
}

fn write_fake_tool(bin_dir: &std::path::Path, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = bin_dir.join(name);
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn path_with(bin_dir: &std::path::Path) -> String {
    format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

/// Mounts the crates.io API endpoint `CARGO_REGISTRIES_CRATES_IO_INDEX`
/// resolves to, matching `tests/update_package_floor.rs::mount_crates_latest`.
async fn mount_crates_latest(server: &wiremock::MockServer, name: &str, version: &str) {
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!("/api/v1/crates/{name}")))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "crate": { "max_stable_version": version },
                "versions": [{
                    "num": version, "yanked": false,
                    "created_at": "2024-01-01T00:00:00Z"
                }]
            })),
        )
        .mount(server)
        .await;
}

/// The root refresh runs `cargo update -p dupcrate` and the nested-workspace
/// sync `cargo update --workspace`, each in its own directory; this fake
/// answers both the same way and records every invocation so the test can
/// assert the nested one happened.
const FAKE_CARGO: &str = r#"#!/bin/sh
case "$1" in
  --version) echo 'cargo 1.96.0 (00 2026-01-01)'; exit 0 ;;
esac
echo "$PWD $*" >> "$FAKE_LOG"
case "$*" in
  'update -p dupcrate' | 'update --workspace')
    cat > Cargo.lock <<'LOCK'
version = 4

[[package]]
name = "t"
version = "0.1.0"
dependencies = [
 "dupcrate",
]

[[package]]
name = "dupcrate"
version = "2.0.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
LOCK
    ;;
esac
exit 0
"#;

const ROOT_CARGO_TOML: &str = "[package]\nname = \"t\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndupcrate = \"1.2.3\"\n";
const ROOT_CARGO_LOCK: &str = "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\ndependencies = [\n \"dupcrate\",\n]\n\n[[package]]\nname = \"dupcrate\"\nversion = \"1.2.3\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
const FUZZ_CARGO_TOML: &str = "[package]\nname = \"t-fuzz\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n\n[dependencies.t]\npath = \"..\"\n";
const FUZZ_CARGO_LOCK: &str = "version = 4\n\n[[package]]\nname = \"t-fuzz\"\nversion = \"0.0.0\"\ndependencies = [\n \"t\",\n]\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\ndependencies = [\n \"dupcrate\",\n]\n\n[[package]]\nname = \"dupcrate\"\nversion = \"1.2.3\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

/// A root manifest bump that upd applies and relocks reaches a nested
/// cargo-fuzz-style workspace too: `nested_lockfiles` in the JSON report
/// names `fuzz/Cargo.toml` as synced, and the fake `cargo` log proves
/// `cargo update --workspace` actually ran inside `fuzz/`.
#[tokio::test]
async fn a_root_bump_syncs_the_nested_fuzz_workspace_and_reports_it() {
    let server = wiremock::MockServer::start().await;
    mount_crates_latest(&server, "dupcrate", "2.0.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("Cargo.toml"), ROOT_CARGO_TOML).unwrap();
    fs::write(tmp.path().join("Cargo.lock"), ROOT_CARGO_LOCK).unwrap();
    fs::create_dir_all(tmp.path().join("fuzz")).unwrap();
    fs::write(tmp.path().join("fuzz/Cargo.toml"), FUZZ_CARGO_TOML).unwrap();
    fs::write(tmp.path().join("fuzz/Cargo.lock"), FUZZ_CARGO_LOCK).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("cargo-invocations.log");
    write_fake_tool(&bin_dir, "cargo", FAKE_CARGO);

    let (stdout, stderr, code) = run_with_env(
        &[
            "update",
            "--package",
            "dupcrate",
            "--apply",
            "--lock",
            "--format",
            "json",
            "--no-cache",
            ".",
        ],
        tmp.path(),
        &[
            ("CARGO_REGISTRIES_CRATES_IO_INDEX", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
            ("FAKE_LOG", &log.display().to_string()),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");

    let json: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}\nstdout: {stdout}"));
    let nested = json["nested_lockfiles"]
        .as_array()
        .unwrap_or_else(|| panic!("no nested_lockfiles array: {json}"));
    assert_eq!(nested.len(), 1, "{nested:?}");
    assert!(
        nested[0]["manifest"]
            .as_str()
            .unwrap_or_default()
            .ends_with("fuzz/Cargo.toml"),
        "{nested:?}"
    );
    assert!(
        nested[0]["lockfile"]
            .as_str()
            .unwrap_or_default()
            .ends_with("fuzz/Cargo.lock"),
        "{nested:?}"
    );
    assert_eq!(nested[0]["status"], "synced", "{nested:?}");
    assert!(nested[0]["reason"].is_null(), "{nested:?}");

    let invocations = fs::read_to_string(&log).unwrap();
    let updates: Vec<&str> = invocations
        .lines()
        .filter(|line| line.contains(" update "))
        .collect();
    assert_eq!(updates.len(), 2, "{invocations}");
    assert!(updates[0].ends_with(" update -p dupcrate"), "{invocations}");
    assert!(
        updates[1].ends_with("/fuzz update --workspace"),
        "{invocations}"
    );
}

#[tokio::test]
async fn a_renamed_dependency_refreshes_the_real_package_in_the_lockfile() {
    let server = wiremock::MockServer::start().await;
    mount_crates_latest(&server, "dupcrate", "2.0.1").await;
    let tmp = tempfile::tempdir().unwrap();
    let original = ROOT_CARGO_TOML.replace(
        "dupcrate = \"1.2.3\"",
        "local_name = { package = \"dupcrate\", version = \"1.2.3\" }",
    );
    fs::write(tmp.path().join("Cargo.toml"), &original).unwrap();
    fs::write(tmp.path().join("Cargo.lock"), ROOT_CARGO_LOCK).unwrap();
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("cargo-invocations.log");
    write_fake_tool(&bin_dir, "cargo", FAKE_CARGO);
    let (stdout, stderr, code) = run_with_env(
        &[
            "update",
            "--package",
            "dupcrate",
            "--apply",
            "--lock",
            "--format",
            "json",
            "--no-cache",
            "Cargo.toml",
        ],
        tmp.path(),
        &[
            ("CARGO_REGISTRIES_CRATES_IO_INDEX", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
            ("FAKE_LOG", &log.display().to_string()),
        ],
    );
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap(),
        original.replace("1.2.3", "2.0.1")
    );
    let invocations = fs::read_to_string(log).unwrap();
    assert!(
        invocations
            .lines()
            .any(|line| line.ends_with(" update -p dupcrate")),
        "{invocations}"
    );
    assert!(!invocations.contains("local_name"), "{invocations}");
    assert!(
        fs::read_to_string(tmp.path().join("Cargo.lock"))
            .unwrap()
            .contains("2.0.1")
    );
}

const MEMBER_CARGO_TOML: &str = "[package]\nname = \"t\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndupcrate = \"1.2.3\"\n";

/// Runs `upd update --apply --lock` over a workspace whose root manifest is
/// `root_manifest` and whose one member, `crates/t`, depends on `dupcrate`,
/// and returns the fake `cargo` log and upd's stderr.
async fn bump_a_workspace_member(root_manifest: &str) -> (tempfile::TempDir, String, String) {
    let server = wiremock::MockServer::start().await;
    mount_crates_latest(&server, "dupcrate", "2.0.1").await;
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("Cargo.toml"), root_manifest).unwrap();
    fs::write(tmp.path().join("Cargo.lock"), ROOT_CARGO_LOCK).unwrap();
    fs::create_dir_all(tmp.path().join("crates/t")).unwrap();
    fs::write(tmp.path().join("crates/t/Cargo.toml"), MEMBER_CARGO_TOML).unwrap();
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("cargo-invocations.log");
    write_fake_tool(&bin_dir, "cargo", FAKE_CARGO);
    let (stdout, stderr, code) = run_with_env(
        &[
            "update",
            "--package",
            "dupcrate",
            "--apply",
            "--lock",
            "--no-cache",
            ".",
        ],
        tmp.path(),
        &[
            ("CARGO_REGISTRIES_CRATES_IO_INDEX", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
            ("FAKE_LOG", &log.display().to_string()),
        ],
    );
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        fs::read_to_string(tmp.path().join("crates/t/Cargo.toml"))
            .unwrap()
            .contains("dupcrate = \"2.0.1\""),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    let invocations = fs::read_to_string(&log).unwrap_or_default();
    (tmp, invocations, stderr)
}

fn assert_root_lock_refreshed(tmp: &tempfile::TempDir, invocations: &str, stderr: &str) {
    let root = fs::canonicalize(tmp.path()).unwrap();
    let lines: Vec<&str> = invocations
        .lines()
        .filter(|line| line.contains("update"))
        .collect();
    assert_eq!(lines.len(), 1, "{invocations}\nstderr: {stderr}");
    let (dir, args) = lines[0].split_once(' ').unwrap();
    assert_eq!(
        fs::canonicalize(dir).unwrap(),
        root,
        "the refresh must run at the workspace root: {invocations}"
    );
    assert_eq!(args, "update -p dupcrate", "{invocations}");
    assert!(!stderr.contains("no lockfile found"), "stderr: {stderr}");
    assert!(
        fs::read_to_string(root.join("Cargo.lock"))
            .unwrap()
            .contains("version = \"2.0.1\""),
        "the root Cargo.lock was not refreshed\nstderr: {stderr}"
    );
}

/// A member of a virtual workspace has no lockfile of its own: its edit
/// refreshes the root `Cargo.lock`, which `cargo check --locked` reads.
#[tokio::test]
async fn a_virtual_workspace_member_refreshes_the_root_lockfile() {
    let (tmp, invocations, stderr) =
        bump_a_workspace_member("[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n").await;
    assert_root_lock_refreshed(&tmp, &invocations, &stderr);
}

/// A root package that is itself up to date still lets its member's edit
/// refresh the shared lockfile at the root, not beside the member.
#[tokio::test]
async fn a_member_beside_an_unchanged_root_package_refreshes_the_root_lockfile() {
    let (tmp, invocations, stderr) = bump_a_workspace_member(
        "[package]\nname = \"root\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\nmembers = [\"crates/t\"]\n",
    )
    .await;
    assert_root_lock_refreshed(&tmp, &invocations, &stderr);
}
