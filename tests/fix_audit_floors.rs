//! Integration coverage for the routing-based `--fix-audit` fix phase:
//! uv-constraint / npm-override / cargo-precise version floors, implied
//! `--lock` (and its `--no-lock` opt-out), transactional group rollback, and
//! the structured `fixes[]` JSON report.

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
    // `--fix-audit` asks the PyPI, npm and crates.io registries whether a
    // fix is published. They default to the test's own OSV server, which
    // answers 404 for anything it has not mounted, so no run reaches a live
    // registry; a test that mounts releases points them there explicitly.
    if let Some((_, osv)) = env.iter().find(|(k, _)| *k == "OSV_API_URL") {
        cmd.env_remove("UV_EXTRA_INDEX_URL")
            .env_remove("PIP_EXTRA_INDEX_URL");
        for key in [
            "UV_INDEX_URL",
            "NPM_REGISTRY",
            "CARGO_REGISTRIES_CRATES_IO_INDEX",
        ] {
            cmd.env(key, osv);
        }
    }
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

/// Mounts a single-package OSV batch response (one query, one vuln id) plus
/// the matching GET detail. Only valid for a fixture with exactly ONE audit
/// package, since the batch response is a fixed one-element array.
async fn mount_osv_single(
    server: &wiremock::MockServer,
    id: &str,
    name: &str,
    ecosystem: &str,
    fixed: &str,
) {
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [ { "vulns": [ { "id": id } ] } ]
            })),
        )
        .mount(server)
        .await;
    mount_vuln_get(server, id, name, ecosystem, fixed).await;
}

/// Mounts only the `GET /vulns/{id}` detail (single-package `affected`
/// shape), for scenarios that build their own POST responder.
async fn mount_vuln_get(
    server: &wiremock::MockServer,
    id: &str,
    name: &str,
    ecosystem: &str,
    fixed: &str,
) {
    mount_vuln_events(
        server,
        id,
        name,
        ecosystem,
        serde_json::json!([{ "introduced": "0" }, { "fixed": fixed }]),
    )
    .await;
}

/// The GET detail for `id`, with one ECOSYSTEM range carrying `events`.
async fn mount_vuln_events(
    server: &wiremock::MockServer,
    id: &str,
    name: &str,
    ecosystem: &str,
    events: serde_json::Value,
) {
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!("/vulns/{id}")))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": id,
                "summary": "test vulnerability",
                "affected": [{
                    "package": { "name": name, "ecosystem": ecosystem },
                    "ranges": [{ "type": "ECOSYSTEM", "events": events }]
                }]
            })),
        )
        .mount(server)
        .await;
}

/// A single-package OSV batch response whose GET detail carries no
/// `affected` field at all, so `fixed_version_for` yields `None` (the "no
/// fixed version" case).
async fn mount_osv_single_no_fix(server: &wiremock::MockServer, id: &str) {
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [ { "vulns": [ { "id": id } ] } ]
            })),
        )
        .mount(server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!("/vulns/{id}")))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": id,
                "summary": "test vulnerability with no fix",
                "database_specific": { "severity": "CRITICAL" }
            })),
        )
        .mount(server)
        .await;
}

/// Responds to `/querybatch` by inspecting the request body's `queries`
/// array and answering each `(name, version)` independently. `scan_packages`
/// groups packages in a `HashMap`, so a fixture with more than one audit
/// package cannot rely on a fixed-order results array: this mirrors
/// `audit_lockscan.rs`'s `DupcrateResponder`, generalized to an arbitrary
/// answer table so several multi-package tests can share it. Unmatched
/// queries answer with no vulnerabilities.
struct MultiOsvResponder {
    answers: Vec<(&'static str, &'static str, &'static str)>,
}

impl wiremock::Respond for MultiOsvResponder {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let queries = body["queries"].as_array().expect("queries array");
        let results: Vec<serde_json::Value> = queries
            .iter()
            .map(|q| {
                let name = q["package"]["name"].as_str().unwrap_or_default();
                let version = q["version"].as_str().unwrap_or_default();
                match self
                    .answers
                    .iter()
                    .find(|(n, v, _)| *n == name && *v == version)
                {
                    Some((_, _, id)) => serde_json::json!({ "vulns": [ { "id": id } ] }),
                    None => serde_json::json!({ "vulns": [] }),
                }
            })
            .collect();
        wiremock::ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({ "results": results }))
    }
}

#[cfg(unix)]
fn write_fake_tool(bin_dir: &std::path::Path, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = bin_dir.join(name);
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn path_with(bin_dir: &std::path::Path) -> String {
    format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

const PYPROJECT_BARE: &str = "[project]\nname = \"t\"\nversion = \"1.0.0\"\ndependencies = []\n";

fn uv_lock_at(package: &str, version: &str) -> String {
    format!(
        "version = 1\n\n[[package]]\nname = \"{package}\"\nversion = \"{version}\"\nsource = {{ registry = \"https://pypi.org/simple\" }}\n"
    )
}

/// (a) A lock-only uv package with no manifest entry gets its floor written
/// to `[tool.uv].constraint-dependencies` and the lock regenerated.
#[cfg(unix)]
#[tokio::test]
async fn uv_lock_only_floor_applies_and_relocks() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-a", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("uv-invocations.log");
    write_fake_tool(
        &bin_dir,
        "uv",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat > uv.lock <<'EOF'\n{}EOF\nexit 0\n",
            log.display(),
            uv_lock_at("lockonly", "0.49.1")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");

    let pyproject = fs::read_to_string(tmp.path().join("pyproject.toml")).unwrap();
    assert!(pyproject.contains("[tool.uv]"), "{pyproject}");
    assert!(pyproject.contains("lockonly>=0.49.1"), "{pyproject}");

    let log_content = fs::read_to_string(&log).unwrap();
    assert!(log_content.contains("lock"), "{log_content}");

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    assert!(
        fixes.iter().any(|f| f["package"] == "lockonly"
            && f["method"] == "uv-constraint"
            && f["status"] == "applied"
            && f["from_version"] == "0.40.0"
            && f["to_version"] == "0.49.1"),
        "{fixes:?}"
    );
}

/// (b) When the relock fails after the floor is written, the group rolls
/// back byte-for-byte: the constraint write is undone along with whatever
/// the (failing) relock attempt touched.
#[cfg(unix)]
#[tokio::test]
async fn relock_failure_rolls_back_group_byte_for_byte() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-b", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    let pyproject_path = tmp.path().join("pyproject.toml");
    let uv_lock_path = tmp.path().join("uv.lock");
    fs::write(&pyproject_path, PYPROJECT_BARE).unwrap();
    fs::write(&uv_lock_path, uv_lock_at("lockonly", "0.40.0")).unwrap();
    let pyproject_before = fs::read(&pyproject_path).unwrap();
    let uv_lock_before = fs::read(&uv_lock_path).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    write_fake_tool(
        &bin_dir,
        "uv",
        "#!/bin/sh\necho 'corrupted' >> uv.lock\necho \"error: lockonly>=0.49.1 is unsatisfiable\" >&2\nexit 1\n",
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 2, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(
        fs::read(&pyproject_path).unwrap(),
        pyproject_before,
        "pyproject.toml must be restored byte-for-byte"
    );
    assert_eq!(
        fs::read(&uv_lock_path).unwrap(),
        uv_lock_before,
        "uv.lock must be restored byte-for-byte"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let entry = fixes.iter().find(|f| f["package"] == "lockonly").unwrap();
    assert_eq!(entry["status"], "rolled_back");
    let error = entry["error"].as_str().unwrap();
    assert!(error.contains("unsatisfiable"), "{error}");
    assert!(
        error.contains("resolve the lockfile error above"),
        "{error}"
    );
    assert!(error.contains("--no-lock"), "{error}");
}

/// One failed relock rolls back every floor in its group. The failure the
/// run ends with names the lockfile tool's output once, with the packages it
/// covers, rather than once per floor.
#[cfg(unix)]
#[tokio::test]
async fn relock_failure_shared_by_several_floors_is_reported_once() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![
                ("first", "1.0.0", "GHSA-floors-once-1"),
                ("second", "1.0.0", "GHSA-floors-once-2"),
                ("third", "1.0.0", "GHSA-floors-once-3"),
            ],
        })
        .mount(&server)
        .await;
    mount_vuln_get(&server, "GHSA-floors-once-1", "first", "PyPI", "1.2.0").await;
    mount_vuln_get(&server, "GHSA-floors-once-2", "second", "PyPI", "1.2.0").await;
    mount_vuln_get(&server, "GHSA-floors-once-3", "third", "PyPI", "1.2.0").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    let mut lock = String::from("version = 1\n");
    for package in ["first", "second", "third"] {
        lock.push_str(&format!(
            "\n[[package]]\nname = \"{package}\"\nversion = \"1.0.0\"\nsource = {{ registry = \"https://pypi.org/simple\" }}\n"
        ));
    }
    fs::write(tmp.path().join("uv.lock"), lock).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    write_fake_tool(
        &bin_dir,
        "uv",
        "#!/bin/sh\necho \"error: the resolver gave up\" >&2\nexit 1\n",
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 2, "stdout: {stdout}\nstderr: {stderr}");
    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let rolled_back = json["fixes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["status"] == "rolled_back")
        .count();
    assert_eq!(rolled_back, 3, "{stdout}");

    let error_line = stderr
        .lines()
        .find(|line| line.starts_with("{\"error\""))
        .unwrap_or_else(|| panic!("no error object on stderr: {stderr}"));
    let error: serde_json::Value = serde_json::from_str(error_line).unwrap();
    let message = error["error"]["message"].as_str().unwrap();
    assert_eq!(
        message.matches("the resolver gave up").count(),
        1,
        "{message}"
    );
    assert!(message.contains("first, second, third"), "{message}");
}

/// (c) `--no-lock` writes floors but never invokes a relock. Uses "poison
/// pill" fake tools (touch a marker and exit 1 if ever invoked) rather than
/// checking stderr text: if the code has a bug and shells out to a real
/// installed uv/cargo despite `--no-lock`, this must fail loudly rather than
/// silently pass by relying on absence of a log line.
#[cfg(unix)]
#[tokio::test]
async fn no_lock_reports_pending_relock_and_skipped() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![
                ("lockonly", "0.40.0", "GHSA-floors-c-uv"),
                ("dupcrate", "1.2.3", "GHSA-floors-c-cargo"),
            ],
        })
        .mount(&server)
        .await;
    mount_vuln_get(&server, "GHSA-floors-c-uv", "lockonly", "PyPI", "0.49.1").await;
    mount_vuln_get(
        &server,
        "GHSA-floors-c-cargo",
        "dupcrate",
        "crates.io",
        "2.0.1",
    )
    .await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let cargo_lock_content = "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"dupcrate\"\nversion = \"1.2.3\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    fs::write(tmp.path().join("Cargo.lock"), cargo_lock_content).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let uv_marker = tmp.path().join("uv-invoked.marker");
    let cargo_marker = tmp.path().join("cargo-invoked.marker");
    write_fake_tool(
        &bin_dir,
        "uv",
        &format!("#!/bin/sh\ntouch {}\nexit 1\n", uv_marker.display()),
    );
    write_fake_tool(
        &bin_dir,
        "cargo",
        &format!("#!/bin/sh\ntouch {}\nexit 1\n", cargo_marker.display()),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-lock",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(
        code, 6,
        "the skipped Cargo fix leaves its vulnerability in Cargo.lock\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        !uv_marker.exists(),
        "uv must never be invoked under --no-lock"
    );
    assert!(
        !cargo_marker.exists(),
        "cargo must never be invoked under --no-lock"
    );

    let pyproject = fs::read_to_string(tmp.path().join("pyproject.toml")).unwrap();
    assert!(pyproject.contains("lockonly>=0.49.1"), "{pyproject}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Cargo.lock")).unwrap(),
        cargo_lock_content,
        "cargo-precise is skipped entirely under --no-lock; Cargo.lock is never touched"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let uv_entry = fixes.iter().find(|f| f["package"] == "lockonly").unwrap();
    assert_eq!(uv_entry["status"], "pending_relock");
    let cargo_entry = fixes.iter().find(|f| f["package"] == "dupcrate").unwrap();
    assert_eq!(cargo_entry["status"], "skipped");
    assert!(
        cargo_entry["error"]
            .as_str()
            .unwrap()
            .contains("rerun without --no-lock"),
        "{cargo_entry:?}"
    );
}

/// (c2) `--no-lock` must skip a lock-only `CargoPrecise` target under
/// dry-run too, not just under `--apply`: a dry run previews what `--apply`
/// would actually do. Without `--apply`, running `--fix-audit --no-lock`
/// must report the cargo-precise target as `skipped` (never `planned`) and
/// must never emit a "would regenerate" note for a lockfile that
/// `--apply --no-lock` then turns around and leaves untouched.
#[tokio::test]
async fn no_lock_dry_run_reports_cargo_precise_skipped() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-c2", "dupcrate", "crates.io", "2.0.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let cargo_lock_content = "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"dupcrate\"\nversion = \"1.2.3\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    fs::write(tmp.path().join("Cargo.lock"), cargo_lock_content).unwrap();

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--no-lock",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[("OSV_API_URL", &server.uri())],
    );

    assert_eq!(
        fs::read_to_string(tmp.path().join("Cargo.lock")).unwrap(),
        cargo_lock_content,
        "dry-run must never write, cargo-precise floors mutate only Cargo.lock"
    );
    assert!(
        !stdout.contains("would regenerate"),
        "stdout must not promise a relock that --apply --no-lock will not perform: {stdout}"
    );
    assert!(
        !stderr.contains("would regenerate"),
        "stderr must not promise a relock that --apply --no-lock will not perform: {stderr}"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let cargo_entry = fixes.iter().find(|f| f["package"] == "dupcrate").unwrap();
    assert_eq!(cargo_entry["status"], "skipped");
    assert!(
        cargo_entry["error"]
            .as_str()
            .unwrap()
            .contains("rerun without --no-lock"),
        "{cargo_entry:?}"
    );

    // A target skipped under --no-lock is not a pending fix (only `planned`
    // outcomes count as pending in the exit-code matrix), so this dry run
    // never exits 1 promising work that `--apply` would not perform. The
    // vulnerability stays in Cargo.lock, so it exits 6 like a plain audit.
    assert_eq!(code, 6, "stdout: {stdout}\nstderr: {stderr}");
}

/// (d) Dry-run lists pending floors, never writes, and exits 1 (or 0 with
/// `--no-fail`).
#[tokio::test]
async fn dry_run_lists_pending_floors_and_exits_1() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-d", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    let pyproject_path = tmp.path().join("pyproject.toml");
    fs::write(&pyproject_path, PYPROJECT_BARE).unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();
    let pyproject_before = fs::read(&pyproject_path).unwrap();

    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--no-cache", "--format", "json"],
        tmp.path(),
        &[("OSV_API_URL", &server.uri())],
    );

    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("would regenerate"), "{stderr}");
    assert!(stderr.contains("uv.lock"), "{stderr}");
    assert_eq!(
        fs::read(&pyproject_path).unwrap(),
        pyproject_before,
        "dry-run must never write"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let entry = fixes.iter().find(|f| f["package"] == "lockonly").unwrap();
    assert_eq!(entry["status"], "planned");

    let (_stdout2, _stderr2, code2) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--no-fail",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[("OSV_API_URL", &server.uri())],
    );
    assert_eq!(code2, 0, "--no-fail must exit 0 despite pending fixes");
}

/// (e) An npm transitive floors via a `$name` override; the EOVERRIDE guard
/// means the direct dependency's own spec must also be bumped (companion
/// `ManifestEdit`), since npm refuses a plain-range override for a package
/// that is also a direct dependency. The nested duplicate is LockOnly
/// regardless of whether the direct range would admit its version
/// (positional provenance), while the top-level copy is Manifest-covered and
/// not itself vulnerable.
#[cfg(unix)]
#[tokio::test]
async fn npm_both_direct_and_transitive_writes_dollar_name() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![("examplepkg", "2.2.0", "GHSA-floors-e")],
        })
        .mount(&server)
        .await;
    mount_vuln_get(&server, "GHSA-floors-e", "examplepkg", "npm", "2.5.0").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("package.json"),
        "{\n  \"name\": \"t\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"examplepkg\": \"^2.4.0\"\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        r#"{ "name": "t", "lockfileVersion": 3, "packages": {
            "": {},
            "node_modules/examplepkg": { "version": "2.4.0" },
            "node_modules/other/node_modules/examplepkg": { "version": "2.2.0" }
        } }"#,
    )
    .unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    // Rewrites package-lock.json the way a real `npm install` would once the
    // override forces both copies of examplepkg onto the fixed version, so
    // the post-relock re-verification sees a genuinely resolved lockfile.
    let fixed_lock = r#"{ "name": "t", "lockfileVersion": 3, "packages": {
            "": {},
            "node_modules/examplepkg": { "version": "2.5.0" },
            "node_modules/other/node_modules/examplepkg": { "version": "2.5.0" }
        } }"#;
    write_fake_tool(
        &bin_dir,
        "npm",
        &format!("#!/bin/sh\ncat > package-lock.json <<'EOF'\n{fixed_lock}\nEOF\nexit 0\n"),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");

    let package_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join("package.json")).unwrap())
            .unwrap();
    assert_eq!(package_json["overrides"]["examplepkg"], "$examplepkg");
    assert_eq!(package_json["dependencies"]["examplepkg"], "^2.5.0");

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    assert!(
        fixes.iter().any(|f| f["package"] == "examplepkg"
            && f["method"] == "npm-override"
            && f["status"] == "applied"),
        "{fixes:?}"
    );
    assert!(
        fixes.iter().any(|f| f["package"] == "examplepkg"
            && f["method"] == "manifest"
            && f["status"] == "applied"),
        "{fixes:?}"
    );
}

/// (f) poetry.lock has no floor mechanism upd can write to: a lock-only
/// vulnerable package there is reported unfixable and left unresolved, so
/// the run exits 6, and 0 under `--no-fail`.
#[tokio::test]
async fn poetry_lock_only_is_unfixable_and_exits_6() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-f", "poetrydep", "PyPI", "1.0.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    fs::write(
        tmp.path().join("poetry.lock"),
        "[[package]]\nname = \"poetrydep\"\nversion = \"1.0.0\"\ndescription = \"test\"\noptional = false\npython-versions = \">=3.8\"\n\n[metadata]\nlock-version = \"2.0\"\npython-versions = \">=3.8\"\ncontent-hash = \"0000\"\n",
    )
    .unwrap();

    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--no-cache", "--format", "json"],
        tmp.path(),
        &[("OSV_API_URL", &server.uri())],
    );

    assert_eq!(
        code, 6,
        "an unfixable vulnerability is left unresolved\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stderr.contains("Cannot auto-fix"), "{stderr}");

    let (_, no_fail_stderr, no_fail_code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--no-fail",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[("OSV_API_URL", &server.uri())],
    );
    assert_eq!(
        no_fail_code, 0,
        "--no-fail reports it without failing: {no_fail_stderr}"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let entry = fixes.iter().find(|f| f["package"] == "poetrydep").unwrap();
    assert_eq!(entry["status"], "unfixable");
    assert!(
        entry["error"].as_str().unwrap().contains("poetry"),
        "{entry:?}"
    );
}

/// (g) A lock-only Cargo package floors via `cargo update --precise`, called
/// with the exact `package@locked --precise fixed` spec.
#[cfg(unix)]
#[tokio::test]
async fn cargo_precise_invoked_with_versioned_spec() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-g", "dupcrate", "crates.io", "2.0.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"dupcrate\"\nversion = \"1.2.3\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    )
    .unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("cargo-invocations.log");
    write_fake_tool(
        &bin_dir,
        "cargo",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat > Cargo.lock <<'EOF'\nversion = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"dupcrate\"\nversion = \"2.0.1\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nEOF\nexit 0\n",
            log.display()
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let log_content = fs::read_to_string(&log).unwrap();
    assert!(
        log_content.contains("update -p dupcrate@1.2.3 --precise 2.0.1"),
        "{log_content}"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    assert!(
        fixes.iter().any(|f| f["package"] == "dupcrate"
            && f["method"] == "cargo-precise"
            && f["status"] == "applied"),
        "{fixes:?}"
    );
}

/// Mounts the crates.io API endpoint `CARGO_REGISTRIES_CRATES_IO_INDEX`
/// resolves to (`{index}/api/v1/crates/{name}`), listing `releases` as
/// `(version, yanked)`.
async fn mount_crate_releases(
    server: &wiremock::MockServer,
    name: &str,
    releases: &[(&str, bool)],
) {
    let versions: Vec<serde_json::Value> = releases
        .iter()
        .map(|(num, yanked)| {
            serde_json::json!({
                "num": num, "yanked": yanked, "created_at": "2024-01-01T00:00:00Z"
            })
        })
        .collect();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!("/api/v1/crates/{name}")))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "crate": { "max_stable_version": releases.last().map(|r| r.0) },
                "versions": versions
            })),
        )
        .mount(server)
        .await;
}

/// An advisory's fixed version is a range edge, and RustSec's unmaintained
/// notices put it one past the last release (`0.4.21-0`). No
/// `cargo update --precise` can reach it, so the crate is unfixable and
/// cargo is never asked, while a sibling whose edge is also unpublished but
/// has a stable release above it moves to that release, in the same relock.
#[cfg(unix)]
#[tokio::test]
async fn cargo_fix_to_an_unpublished_version_is_unfixable_and_spares_its_sibling() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![
                ("stalecrate", "0.4.20", "RUSTSEC-floors-stale"),
                ("livecrate", "1.0.0", "RUSTSEC-floors-live"),
            ],
        })
        .mount(&server)
        .await;
    mount_vuln_get(
        &server,
        "RUSTSEC-floors-stale",
        "stalecrate",
        "crates.io",
        "0.4.21-0",
    )
    .await;
    mount_vuln_get(
        &server,
        "RUSTSEC-floors-live",
        "livecrate",
        "crates.io",
        "1.1.0-0",
    )
    .await;
    mount_crate_releases(
        &server,
        "stalecrate",
        &[("0.4.19", false), ("0.4.20", false)],
    )
    .await;
    mount_crate_releases(
        &server,
        "livecrate",
        &[
            ("1.0.0", false),
            ("1.1.0", true),
            ("1.1.1", false),
            ("1.2.0", false),
        ],
    )
    .await;

    // Cargo.lock records the registry the crates were listed from.
    let source = format!("registry+{}", server.uri());
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let lock = |live: &str| {
        format!(
            "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"livecrate\"\nversion = \"{live}\"\nsource = \"{source}\"\n\n[[package]]\nname = \"stalecrate\"\nversion = \"0.4.20\"\nsource = \"{source}\"\n"
        )
    };
    fs::write(tmp.path().join("Cargo.lock"), lock("1.0.0")).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("cargo-invocations.log");
    write_fake_tool(
        &bin_dir,
        "cargo",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat > Cargo.lock <<'EOF'\n{}EOF\nexit 0\n",
            log.display(),
            lock("1.1.1")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(
        code, 6,
        "an unpublished fix is unfixable like a missing one: left unresolved, never a failed relock\nstdout: {stdout}\nstderr: {stderr}"
    );
    let log_content = fs::read_to_string(&log).unwrap();
    assert!(
        log_content.contains("update -p livecrate@1.0.0 --precise 1.1.1"),
        "{log_content}"
    );
    assert!(!log_content.contains("stalecrate"), "{log_content}");
    assert!(
        stderr.contains("Cannot auto-fix stalecrate: RUSTSEC-floors-stale names 0.4.21-0 as fixed, but no release of stalecrate at or above it is published"),
        "{stderr}"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let live = fixes.iter().find(|f| f["package"] == "livecrate").unwrap();
    assert_eq!(live["status"], "applied", "{fixes:?}");
    assert_eq!(live["to_version"], "1.1.1", "{fixes:?}");
    let stale = fixes.iter().find(|f| f["package"] == "stalecrate").unwrap();
    assert_eq!(stale["status"], "unfixable", "{fixes:?}");
    assert!(stale.get("to_version").is_none(), "{fixes:?}");
}

/// An advisory covering two branches names the first branch's fix, which
/// never shipped; the next releases up sit on the second branch and are
/// still affected. The fix moves past them to the first release the
/// advisory leaves clear, read from the OSV record's own windows.
#[cfg(unix)]
#[tokio::test]
async fn cargo_fix_passes_over_releases_the_advisory_still_covers() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![("branchcrate", "1.2.4", "RUSTSEC-floors-branch")],
        })
        .mount(&server)
        .await;
    mount_vuln_events(
        &server,
        "RUSTSEC-floors-branch",
        "branchcrate",
        "crates.io",
        serde_json::json!([
            { "introduced": "0" }, { "fixed": "1.2.5" },
            { "introduced": "1.3.0" }, { "fixed": "1.3.2" }
        ]),
    )
    .await;
    mount_crate_releases(
        &server,
        "branchcrate",
        &[
            ("1.2.4", false),
            ("1.3.0", false),
            ("1.3.1", false),
            ("1.3.2", false),
        ],
    )
    .await;

    // Cargo.lock records the registry the crates were listed from.
    let source = format!("registry+{}", server.uri());
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let lock = |version: &str| {
        format!(
            "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"branchcrate\"\nversion = \"{version}\"\nsource = \"{source}\"\n"
        )
    };
    fs::write(tmp.path().join("Cargo.lock"), lock("1.2.4")).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("cargo-invocations.log");
    write_fake_tool(
        &bin_dir,
        "cargo",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat > Cargo.lock <<'EOF'\n{}EOF\nexit 0\n",
            log.display(),
            lock("1.3.2")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let log_content = fs::read_to_string(&log).unwrap();
    assert!(
        log_content.contains("update -p branchcrate@1.2.4 --precise 1.3.2"),
        "1.3.0 and 1.3.1 are inside the advisory's second window: {log_content}"
    );
}

/// One crate whose advisory names an unpublished edge, locked from
/// `source`. Returns the project dir, the fake-cargo log and the bin dir
/// holding the fake cargo.
#[cfg(unix)]
fn stalecrate_project(source: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let lock = |version: &str| {
        format!(
            "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"stalecrate\"\nversion = \"{version}\"\nsource = \"{source}\"\n"
        )
    };
    fs::write(tmp.path().join("Cargo.lock"), lock("0.4.20")).unwrap();
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("cargo-invocations.log");
    write_fake_tool(
        &bin_dir,
        "cargo",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat > Cargo.lock <<'EOF'\n{}EOF\nexit 0\n",
            log.display(),
            lock("0.4.21")
        ),
    );
    (tmp, log, bin_dir)
}

async fn mount_stalecrate_advisory(server: &wiremock::MockServer) {
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![("stalecrate", "0.4.20", "RUSTSEC-floors-stale")],
        })
        .mount(server)
        .await;
    mount_vuln_get(
        server,
        "RUSTSEC-floors-stale",
        "stalecrate",
        "crates.io",
        "0.4.21-0",
    )
    .await;
}

/// A crate locked from an alternative registry is not on crates.io, so
/// crates.io's release list says nothing about it: upd never asks, and
/// writes the advisory's version as named, saying why it is unconfirmed.
#[cfg(unix)]
#[tokio::test]
async fn a_crate_locked_from_another_registry_is_fixed_to_its_advisory_version_unconfirmed() {
    let server = wiremock::MockServer::start().await;
    mount_stalecrate_advisory(&server).await;
    mount_crate_releases(&server, "stalecrate", &[("0.4.20", false)]).await;

    let (tmp, log, bin_dir) = stalecrate_project("registry+https://example.test/index");
    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--apply", "--no-cache"],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let log_content = fs::read_to_string(&log).unwrap();
    assert!(
        log_content.contains("update -p stalecrate@0.4.20 --precise 0.4.21-0"),
        "{log_content}"
    );
    assert!(
        stderr.contains("resolves stalecrate from registry+https://example.test/index, which is not a registry upd is configured to list releases from, so its fix is written to the version its advisory names, unconfirmed"),
        "{stderr}"
    );
    let asked = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path().starts_with("/api/v1/crates/"))
        .count();
    assert_eq!(
        asked, 0,
        "crates.io must not be asked about another registry's crate"
    );
}

/// A crate Cargo.lock records from crates.io, while upd is configured to
/// list crates from another registry: that registry's list is no evidence
/// about crates.io, so upd does not ask it and writes the advisory's
/// version, saying why it is unconfirmed.
#[cfg(unix)]
#[tokio::test]
async fn a_crate_locked_from_crates_io_is_not_confirmed_against_another_configured_registry() {
    let server = wiremock::MockServer::start().await;
    mount_stalecrate_advisory(&server).await;
    mount_crate_releases(&server, "stalecrate", &[("0.4.20", false)]).await;

    let (tmp, log, bin_dir) =
        stalecrate_project("registry+https://github.com/rust-lang/crates.io-index");
    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--apply", "--no-cache"],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let log_content = fs::read_to_string(&log).unwrap();
    assert!(
        log_content.contains("update -p stalecrate@0.4.20 --precise 0.4.21-0"),
        "{log_content}"
    );
    assert!(
        stderr.contains("resolves stalecrate from registry+https://github.com/rust-lang/crates.io-index, which is not a registry upd is configured to list releases from, so its fix is written to the version its advisory names, unconfirmed"),
        "{stderr}"
    );
    let asked = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path().starts_with("/api/v1/crates/"))
        .count();
    assert_eq!(
        asked, 0,
        "the configured registry is not where Cargo.lock resolves the crate from"
    );
}

/// PyPI releases served under `prefix` on `server`, each with one file.
async fn mount_pypi_releases(
    server: &wiremock::MockServer,
    prefix: &str,
    name: &str,
    versions: &[&str],
) {
    let releases: serde_json::Map<String, serde_json::Value> = versions
        .iter()
        .map(|v| {
            (
                v.to_string(),
                serde_json::json!([{ "yanked": false, "upload_time_iso_8601": "2026-01-01T00:00:00Z" }]),
            )
        })
        .collect();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!(
            "{prefix}/pypi/{name}/json"
        )))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "releases": releases })),
        )
        .mount(server)
        .await;
}

/// A pin uv locked from an extra index is confirmed against that index,
/// not the primary one: the extra index never published the advisory's
/// version, so the fix moves to the release above it that it did publish.
#[cfg(unix)]
#[tokio::test]
async fn a_pin_locked_from_an_extra_index_is_confirmed_against_that_index() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-extra", "lockonly", "PyPI", "0.49.1").await;
    mount_pypi_releases(&server, "/primary", "lockonly", &["0.40.0", "0.49.1"]).await;
    mount_pypi_releases(&server, "/extra", "lockonly", &["0.40.0", "0.50.0"]).await;
    let primary = format!("{}/primary/simple", server.uri());
    let extra = format!("{}/extra/simple", server.uri());
    let lock_at = |version: &str| {
        format!(
            "version = 1\n\n[[package]]\nname = \"lockonly\"\nversion = \"{version}\"\nsource = {{ registry = \"{extra}\" }}\n"
        )
    };

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    fs::write(tmp.path().join("uv.lock"), lock_at("0.40.0")).unwrap();
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    write_fake_tool(
        &bin_dir,
        "uv",
        &format!(
            "#!/bin/sh\ncat > uv.lock <<'EOF'\n{}EOF\nexit 0\n",
            lock_at("0.50.0")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--apply", "--no-cache"],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("UV_INDEX_URL", &primary),
            ("UV_EXTRA_INDEX_URL", &extra),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let pyproject = fs::read_to_string(tmp.path().join("pyproject.toml")).unwrap();
    assert!(
        pyproject.contains("lockonly>=0.50.0"),
        "{pyproject}\n{stderr}"
    );
    assert!(!stderr.contains("unconfirmed"), "{stderr}");
    let asked_primary = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path().starts_with("/primary/"))
        .count();
    assert_eq!(asked_primary, 0, "the primary index does not serve the pin");
}

/// A scoped npm package is read from the registry `.npmrc` gives its scope,
/// and its fix is confirmed there: the scope's registry never published the
/// advisory's version, so the fix moves to the release above it that it did.
#[cfg(unix)]
#[tokio::test]
async fn a_scoped_npm_package_is_confirmed_against_its_scope_registry() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![("@acme/widget", "1.0.0", "GHSA-floors-scope")],
        })
        .mount(&server)
        .await;
    mount_vuln_get(&server, "GHSA-floors-scope", "@acme/widget", "npm", "1.0.1").await;
    let listing = |versions: &[&str]| {
        let versions: serde_json::Map<String, serde_json::Value> = versions
            .iter()
            .map(|v| (v.to_string(), serde_json::json!({ "version": v })))
            .collect();
        wiremock::ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({ "name": "@acme/widget", "versions": versions }))
    };
    let scope_server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/scoped/@acme/widget"))
        .respond_with(listing(&["1.0.0", "1.1.0"]))
        .mount(&scope_server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/@acme/widget"))
        .respond_with(listing(&["1.0.0", "1.0.1"]))
        .mount(&server)
        .await;

    let scoped = format!("{}/scoped", scope_server.uri());
    let lock_at = |version: &str| {
        format!(
            r#"{{ "name": "t", "lockfileVersion": 3, "packages": {{
            "": {{}},
            "node_modules/@acme/widget": {{ "version": "{version}", "resolved": "{scoped}/@acme/widget/-/widget-{version}.tgz" }}
        }} }}"#
        )
    };
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("package.json"),
        "{\n  \"name\": \"t\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"@acme/widget\": \"^1.0.0\"\n  }\n}\n",
    )
    .unwrap();
    fs::write(tmp.path().join("package-lock.json"), lock_at("1.0.0")).unwrap();
    fs::write(
        tmp.path().join(".npmrc"),
        format!("@acme:registry={scoped}/\n"),
    )
    .unwrap();
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    write_fake_tool(
        &bin_dir,
        "npm",
        &format!(
            "#!/bin/sh\ncat > package-lock.json <<'EOF'\n{}\nEOF\nexit 0\n",
            lock_at("1.1.0")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--apply", "--no-cache"],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("HOME", tmp.path().to_str().unwrap()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let package_json = fs::read_to_string(tmp.path().join("package.json")).unwrap();
    assert!(package_json.contains("^1.1.0"), "{package_json}\n{stderr}");
    assert!(!stderr.contains("unconfirmed"), "{stderr}");
}

/// `--fix-audit` asks a registry only about the ecosystems the audit found
/// vulnerable, so `--verbose` announces authenticated access only to those.
#[cfg(unix)]
#[tokio::test]
async fn fix_audit_announces_authenticated_access_only_to_registries_it_asks() {
    let server = wiremock::MockServer::start().await;
    mount_stalecrate_advisory(&server).await;
    mount_crate_releases(&server, "stalecrate", &[("0.4.20", false)]).await;
    let (tmp, _log, bin_dir) = stalecrate_project(&format!("registry+{}", server.uri()));
    let env = [
        ("OSV_API_URL", server.uri()),
        ("PATH", path_with(&bin_dir)),
        (
            "CARGO_REGISTRIES_CRATES_IO_TOKEN",
            "example-token".to_string(),
        ),
        ("NPM_TOKEN", "example-token".to_string()),
    ];
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();

    let (_, stderr, _) = run_with_env(
        &["audit", "--fix-audit", "--no-cache", "--verbose"],
        tmp.path(),
        &env,
    );

    assert!(
        stderr.contains("Using authenticated crates.io access"),
        "the crates.io registry is asked about stalecrate: {stderr}"
    );
    assert!(
        !stderr.contains("Using authenticated npm access"),
        "nothing vulnerable comes from npm: {stderr}"
    );
}

/// `--offline` answers the audit from the cache and asks no registry
/// whether a fix is published: the fix keeps the advisory's version and the
/// run says once that it is unconfirmed.
#[cfg(unix)]
#[tokio::test]
async fn offline_fix_audit_asks_no_registry_and_says_its_fixes_are_unconfirmed() {
    let server = wiremock::MockServer::start().await;
    mount_stalecrate_advisory(&server).await;
    let cache = tempfile::tempdir().unwrap();
    let cache_dir = cache.path().to_str().unwrap();
    let (tmp, log, bin_dir) =
        stalecrate_project("registry+https://github.com/rust-lang/crates.io-index");

    let (stdout, stderr, code) = run_with_env(
        &["audit"],
        tmp.path(),
        &[("OSV_API_URL", &server.uri()), ("UPD_CACHE_DIR", cache_dir)],
    );
    assert!(
        code != 0 && stdout.contains("RUSTSEC-floors-stale"),
        "the online run fills the cache\nstdout: {stdout}\nstderr: {stderr}"
    );

    let (stdout, stderr, code) = run_with_env(
        &["audit", "--offline", "--fix-audit", "--apply"],
        tmp.path(),
        &[
            ("OSV_API_URL", "http://127.0.0.1:0"),
            ("UPD_CACHE_DIR", cache_dir),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let log_content = fs::read_to_string(&log).unwrap();
    assert!(
        log_content.contains("update -p stalecrate@0.4.20 --precise 0.4.21-0"),
        "{log_content}"
    );
    assert_eq!(
        stderr
            .matches("--offline asks no registry whether a fix is published, so each fix is written to the version its advisory names, unconfirmed")
            .count(),
        1,
        "{stderr}"
    );
}

/// (h) A vulnerability with no fixed version at all makes the package
/// entirely unfixable; routing reports it and the run falls through to the
/// ordinary (non-fix) audit exit code.
#[tokio::test]
async fn all_unfixable_missing_fix_version_falls_through_to_6() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single_no_fix(&server, "GHSA-floors-h").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("requirements.txt"), "requests==1.0.0\n").unwrap();

    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--no-cache", "--format", "json"],
        tmp.path(),
        &[("OSV_API_URL", &server.uri())],
    );

    assert_eq!(code, 6, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("has no fixed version"), "{stderr}");

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let entry = fixes.iter().find(|f| f["package"] == "requests").unwrap();
    assert_eq!(entry["status"], "unfixable");
}

/// (i) Two independent uv projects (unrelated groups: different `path`s)
/// under one run: one project's relock failure rolls back only its own
/// group, leaving the other project's already-applied fix intact.
#[cfg(unix)]
#[tokio::test]
async fn independent_group_survives_other_groups_rollback() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-i", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    fs::write(a.join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    fs::write(a.join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();
    fs::write(b.join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    fs::write(b.join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();
    let b_pyproject_before = fs::read(b.join("pyproject.toml")).unwrap();
    let b_uv_lock_before = fs::read(b.join("uv.lock")).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    write_fake_tool(
        &bin_dir,
        "uv",
        &format!(
            "#!/bin/sh\ncase \"$(pwd)\" in\n*/a) cat > uv.lock <<'EOF'\n{}EOF\nexit 0 ;;\n*/b) echo 'corrupted' >> uv.lock; echo \"error: b group relock failed\" >&2; exit 1 ;;\nesac\n",
            uv_lock_at("lockonly", "0.49.1")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
            "a",
            "b",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 2, "stdout: {stdout}\nstderr: {stderr}");

    let a_pyproject = fs::read_to_string(a.join("pyproject.toml")).unwrap();
    assert!(
        a_pyproject.contains("lockonly>=0.49.1"),
        "a's fix must be kept: {a_pyproject}"
    );
    let a_uv_lock = fs::read_to_string(a.join("uv.lock")).unwrap();
    assert!(
        a_uv_lock.contains("0.49.1"),
        "a's lock must be relocked: {a_uv_lock}"
    );

    assert_eq!(
        fs::read(b.join("pyproject.toml")).unwrap(),
        b_pyproject_before,
        "b must be restored byte-for-byte"
    );
    assert_eq!(
        fs::read(b.join("uv.lock")).unwrap(),
        b_uv_lock_before,
        "b's lock must be restored byte-for-byte"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    assert!(
        fixes.iter().any(|f| f["status"] == "applied"
            && f["path"].as_str().unwrap().contains("a/pyproject.toml")),
        "{fixes:?}"
    );
    assert!(
        fixes.iter().any(|f| f["status"] == "rolled_back"
            && f["path"].as_str().unwrap().contains("b/pyproject.toml")),
        "{fixes:?}"
    );
}

/// (j) An existing `[tool.uv]` constraint already at or above the floor
/// writes nothing (`AlreadySatisfied`), but the group still relocks when the
/// lock itself remains stale: `AlreadySatisfied` describes the WRITE, not
/// whether the lock needs regenerating.
#[cfg(unix)]
#[tokio::test]
async fn already_satisfied_constraint_still_relocks_stale_lock() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-j", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    let pyproject_path = tmp.path().join("pyproject.toml");
    fs::write(
        &pyproject_path,
        "[project]\nname = \"t\"\nversion = \"1.0.0\"\ndependencies = []\n\n[tool.uv]\nconstraint-dependencies = [\"lockonly>=0.49.1\"]\n",
    )
    .unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();
    let pyproject_before = fs::read(&pyproject_path).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("uv-invocations.log");
    write_fake_tool(
        &bin_dir,
        "uv",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat > uv.lock <<'EOF'\n{}EOF\nexit 0\n",
            log.display(),
            uv_lock_at("lockonly", "0.49.1")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(
        fs::read(&pyproject_path).unwrap(),
        pyproject_before,
        "already-satisfied constraint must not be rewritten"
    );
    assert!(
        log.exists(),
        "uv must still be invoked to relock the stale lock even though the constraint write was a no-op"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let entry = fixes.iter().find(|f| f["package"] == "lockonly").unwrap();
    assert_eq!(entry["status"], "already_satisfied");
}

/// (k) A lone `CargoPrecise` target that itself fails keeps status `failed`
/// with its own error - it is never demoted to `rolled_back`, since
/// `rolled_back` only applies to a sibling that had already written or was
/// already satisfied before a DIFFERENT target's failure ended the group
/// (see the adjudicated group test below). The lockfile is still restored
/// byte-for-byte, undoing whatever the failed `cargo` invocation touched.
#[cfg(unix)]
#[tokio::test]
async fn cargo_precise_lone_target_failure_status_is_failed_not_rolled_back() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-k", "dupcrate", "crates.io", "2.0.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let cargo_lock_path = tmp.path().join("Cargo.lock");
    fs::write(
        &cargo_lock_path,
        "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"dupcrate\"\nversion = \"1.2.3\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    )
    .unwrap();
    let cargo_lock_before = fs::read(&cargo_lock_path).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    write_fake_tool(
        &bin_dir,
        "cargo",
        "#!/bin/sh\necho 'garbage' >> Cargo.lock\necho \"error: failed to select a version\" >&2\nexit 1\n",
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 2, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(
        fs::read(&cargo_lock_path).unwrap(),
        cargo_lock_before,
        "Cargo.lock must be restored byte-for-byte"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let entry = fixes.iter().find(|f| f["package"] == "dupcrate").unwrap();
    assert_eq!(
        entry["status"], "failed",
        "the target that itself failed keeps status \"failed\", not \"rolled_back\": {entry:?}"
    );
    assert!(
        entry["error"]
            .as_str()
            .unwrap()
            .contains("failed to select a version"),
        "{entry:?}"
    );
}

/// (l) A package directly declared in the manifest whose requirement already
/// covers the fixed version needs no `ManifestEdit` write (`AlreadySatisfied`
/// via the edit cluster's own satisfied check, a different code path from
/// test (j)'s floor-writer `AlreadySatisfied`), but the group still relocks
/// because the LOCK itself remains stale.
#[cfg(unix)]
#[tokio::test]
async fn manifest_already_satisfied_still_relocks_stale_lock() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-l", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    let pyproject_path = tmp.path().join("pyproject.toml");
    fs::write(
        &pyproject_path,
        "[project]\nname = \"t\"\nversion = \"1.0.0\"\ndependencies = [\"lockonly>=0.49.1\"]\n",
    )
    .unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();
    let pyproject_before = fs::read(&pyproject_path).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("uv-invocations.log");
    write_fake_tool(
        &bin_dir,
        "uv",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat > uv.lock <<'EOF'\n{}EOF\nexit 0\n",
            log.display(),
            uv_lock_at("lockonly", "0.49.1")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(
        fs::read(&pyproject_path).unwrap(),
        pyproject_before,
        "manifest requirement already covers the fix; no write expected"
    );
    assert!(
        log.exists(),
        "uv must still be invoked to relock the stale lock even though the manifest cluster wrote nothing"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();
    let entry = fixes.iter().find(|f| f["package"] == "lockonly").unwrap();
    assert_eq!(entry["status"], "already_satisfied");
    assert_eq!(entry["method"], "manifest");
}

/// Runs `--fix-audit --apply --no-lock` (plus `extra`) over a pyproject that
/// already requires `lockonly>=0.49.1` and a uv.lock still at the vulnerable
/// 0.40.0, returning the `lockonly` fix entry and the exit code. Neither
/// file may change.
async fn no_lock_over_stale_lock(extra: &[&str]) -> (serde_json::Value, i32) {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-nolock", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    let pyproject_path = tmp.path().join("pyproject.toml");
    fs::write(
        &pyproject_path,
        "[project]\nname = \"t\"\nversion = \"1.0.0\"\ndependencies = [\"lockonly>=0.49.1\"]\n",
    )
    .unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();
    let pyproject_before = fs::read(&pyproject_path).unwrap();
    let uv_lock_before = fs::read(tmp.path().join("uv.lock")).unwrap();

    let mut args = vec![
        "audit",
        "--fix-audit",
        "--apply",
        "--no-lock",
        "--no-cache",
        "--format",
        "json",
    ];
    args.extend_from_slice(extra);
    let (stdout, stderr, code) = run_with_env(&args, tmp.path(), &[("OSV_API_URL", &server.uri())]);

    assert_eq!(
        fs::read(&pyproject_path).unwrap(),
        pyproject_before,
        "the manifest requirement already covers the fix; nothing is written\nstderr: {stderr}"
    );
    assert_eq!(
        fs::read(tmp.path().join("uv.lock")).unwrap(),
        uv_lock_before,
        "--no-lock never touches the lockfile"
    );
    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let entry = json["fixes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["package"] == "lockonly")
        .cloned()
        .unwrap_or_else(|| panic!("no lockonly fix entry\nstdout: {stdout}"));
    (entry, code)
}

/// A manifest that already requires the fix writes nothing, and `--no-lock`
/// leaves the lockfile at the vulnerable release, so the vulnerability is
/// left unresolved and the run exits 6.
#[cfg(unix)]
#[tokio::test]
async fn a_satisfied_manifest_over_a_stale_lock_under_no_lock_is_unresolved() {
    let (entry, code) = no_lock_over_stale_lock(&[]).await;
    assert_eq!(entry["status"], "already_satisfied", "{entry}");
    assert_eq!(code, 6, "lockonly is still locked at the vulnerable 0.40.0");
}

/// `--no-fail` still turns the unresolved vulnerability into exit 0.
#[cfg(unix)]
#[tokio::test]
async fn no_fail_accepts_a_satisfied_manifest_over_a_stale_lock() {
    let (entry, code) = no_lock_over_stale_lock(&["--no-fail"]).await;
    assert_eq!(entry["status"], "already_satisfied", "{entry}");
    assert_eq!(code, 0);
}

/// Adjudicated spec point: in a `CargoPrecise` group with more than one
/// target, a relock-equivalent group failure demotes targets that had
/// already succeeded (`Wrote`/`AlreadySatisfied`) to `rolled_back` carrying
/// the COMBINED failure message, while target(s) that themselves triggered
/// the failure keep status `failed` with their OWN error message. Three
/// packages: `cratea` always succeeds and rewrites only itself; `crateb` and
/// `crateb` always fail with DISTINCT stderr text, so the combined message
/// (visible only on `cratea`'s rolled-back outcome) is distinguishable from
/// either individual failure (visible on `crateb`'s and `cratec`'s own
/// outcomes) - a single-failure fixture could not prove this, since the
/// "combined" and "own" messages would be textually identical by
/// coincidence.
#[cfg(unix)]
#[tokio::test]
async fn cargo_precise_group_failure_distinguishes_failed_from_rolled_back() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![
                ("cratea", "1.0.0", "GHSA-floors-adj"),
                ("crateb", "1.0.0", "GHSA-floors-adj"),
                ("cratec", "1.0.0", "GHSA-floors-adj"),
            ],
        })
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/vulns/GHSA-floors-adj"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "GHSA-floors-adj",
                "summary": "multi-package advisory",
                "affected": [
                    { "package": { "name": "cratea", "ecosystem": "crates.io" },
                      "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "1.1.0" }] }] },
                    { "package": { "name": "crateb", "ecosystem": "crates.io" },
                      "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "1.1.0" }] }] },
                    { "package": { "name": "cratec", "ecosystem": "crates.io" },
                      "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "1.1.0" }] }] }
                ]
            })),
        )
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let cargo_lock_path = tmp.path().join("Cargo.lock");
    let cargo_lock_original = "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"cratea\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"crateb\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"cratec\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    fs::write(&cargo_lock_path, cargo_lock_original).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let cargo_lock_after_cratea = "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"cratea\"\nversion = \"1.1.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"crateb\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"cratec\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    write_fake_tool(
        &bin_dir,
        "cargo",
        &format!(
            "#!/bin/sh\ncase \"$3\" in\ncratea@*) cat > Cargo.lock <<'EOF'\n{cargo_lock_after_cratea}EOF\nexit 0 ;;\ncrateb@*) echo \"error: crateb version conflict\" >&2; exit 1 ;;\ncratec@*) echo \"error: cratec version conflict\" >&2; exit 1 ;;\nesac\n"
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 2, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(
        fs::read_to_string(&cargo_lock_path).unwrap(),
        cargo_lock_original,
        "the whole group (including cratea's successful write) must be restored"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();

    let cratea = fixes.iter().find(|f| f["package"] == "cratea").unwrap();
    assert_eq!(cratea["status"], "rolled_back");
    let cratea_error = cratea["error"].as_str().unwrap();
    assert!(
        cratea_error.contains("crateb version conflict"),
        "{cratea_error}"
    );
    assert!(
        cratea_error.contains("cratec version conflict"),
        "{cratea_error}"
    );

    let crateb = fixes.iter().find(|f| f["package"] == "crateb").unwrap();
    assert_eq!(crateb["status"], "failed");
    let crateb_error = crateb["error"].as_str().unwrap();
    assert!(
        crateb_error.contains("crateb version conflict"),
        "{crateb_error}"
    );
    assert!(
        !crateb_error.contains("cratec version conflict"),
        "crateb's error must be its OWN message, not the combined one: {crateb_error}"
    );

    let cratec = fixes.iter().find(|f| f["package"] == "cratec").unwrap();
    assert_eq!(cratec["status"], "failed");
    let cratec_error = cratec["error"].as_str().unwrap();
    assert!(
        cratec_error.contains("cratec version conflict"),
        "{cratec_error}"
    );
    assert!(
        !cratec_error.contains("crateb version conflict"),
        "cratec's error must be its OWN message, not the combined one: {cratec_error}"
    );
}

/// A cargo rejection cargo itself attributes to another crate's own
/// manifest requirement (the shape `unifi-cli` hit when `ratatui-core`
/// pinned `lru` to `^0.16`) must not take the whole group down: `cratea`'s
/// floor still applies and stays applied, `crateb`'s floor is reported
/// `blocked` with the constraining crate named, and the process exits 6
/// (vulnerabilities found, not fully resolved) rather than 2 (error). This
/// is both the regression for that defect and the positive control that a
/// fixable advisory alongside a blocked one still gets applied.
#[cfg(unix)]
#[tokio::test]
async fn cargo_precise_manifest_blocked_target_does_not_roll_back_a_fixable_sibling() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![
                ("cratea", "1.0.0", "GHSA-floors-blk"),
                ("crateb", "1.0.0", "GHSA-floors-blk"),
            ],
        })
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/vulns/GHSA-floors-blk"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "GHSA-floors-blk",
                "summary": "multi-package advisory",
                "affected": [
                    { "package": { "name": "cratea", "ecosystem": "crates.io" },
                      "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "1.1.0" }] }] },
                    { "package": { "name": "crateb", "ecosystem": "crates.io" },
                      "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "1.1.0" }] }] }
                ]
            })),
        )
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let cargo_lock_path = tmp.path().join("Cargo.lock");
    let cargo_lock_original = "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"cratea\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"crateb\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    fs::write(&cargo_lock_path, cargo_lock_original).unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let cargo_lock_after_cratea = "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"cratea\"\nversion = \"1.1.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"crateb\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    write_fake_tool(
        &bin_dir,
        "cargo",
        &format!(
            "#!/bin/sh\ncase \"$3\" in\ncratea@*) cat > Cargo.lock <<'EOF'\n{cargo_lock_after_cratea}EOF\nexit 0 ;;\ncrateb@*) cat >&2 <<'EOF'\nerror: failed to select a version for the requirement `crateb = \"^1.0\"`\ncandidate versions found which didn't match: 1.1.0\nlocation searched: crates.io index\nrequired by package `pinner-core v0.1.0`\n    ... which satisfies dependency `pinner-core = \"^0.1.0\"` (locked to 0.1.0) of package `pinner v2.0.0`\nEOF\nexit 1 ;;\nesac\n"
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(
        code, 6,
        "a manifest-blocked advisory is not an error; stdout: {stdout}\nstderr: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&cargo_lock_path).unwrap(),
        cargo_lock_after_cratea,
        "cratea's write must stand: a blocked sibling is not a group failure"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let fixes = json["fixes"].as_array().unwrap();

    let cratea = fixes.iter().find(|f| f["package"] == "cratea").unwrap();
    assert_eq!(cratea["status"], "applied");
    assert!(cratea["error"].is_null());

    let crateb = fixes.iter().find(|f| f["package"] == "crateb").unwrap();
    assert_eq!(crateb["status"], "blocked");
    assert_eq!(crateb["error"], "pinner-core requires crateb ^1.0");
}

/// (m) An apply-time `Unfixable` outcome (the floor WRITER refuses, as
/// opposed to a routing-time unfixable) must still surface in default
/// text-mode `--fix-audit --apply`: `print_fix_outcome` previously swallowed
/// `FixStatus::Unfixable` on the (wrong) assumption that every unfixable was
/// already reported by the routing-time diagnostics loop, which only walks
/// `routing.unfixable` (targets never routed) - not targets that WERE routed
/// as fixable and only failed once the writer inspected the existing entry.
/// Here `lockonly` routes to a `UvConstraint` floor (lock-only, like fixture
/// (a)), but the pyproject already carries a non-simple multi-clause
/// `[tool.uv] constraint-dependencies` entry the writer refuses to touch, so
/// the outcome resolves to `Unfixable` only after routing succeeded.
#[cfg(unix)]
#[tokio::test]
async fn text_mode_reports_apply_time_unfixable() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-m", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    let pyproject_path = tmp.path().join("pyproject.toml");
    fs::write(
        &pyproject_path,
        "[project]\nname = \"t\"\nversion = \"1.0.0\"\ndependencies = []\n\n[tool.uv]\nconstraint-dependencies = [\"lockonly>=0.30,<0.40\"]\n",
    )
    .unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.35.0")).unwrap();
    let pyproject_before = fs::read(&pyproject_path).unwrap();

    // Poison pill: the writer refuses before any relock would help, so `uv`
    // must never run for this fixture. If it somehow does, fail loudly
    // rather than silently depending on (or hanging on) a real `uv`.
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    write_fake_tool(&bin_dir, "uv", "#!/bin/sh\nexit 1\n");

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--output",
            "text",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(
        code, 6,
        "a fix the writer refuses leaves its vulnerability unresolved\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stderr.contains("Cannot auto-fix"), "{stderr}");
    assert!(stderr.contains("lockonly"), "{stderr}");
    assert!(stderr.contains("not a simple form"), "{stderr}");

    assert_eq!(
        fs::read(&pyproject_path).unwrap(),
        pyproject_before,
        "the writer must refuse without touching the file"
    );
}

/// (n) `FixStatus::PendingRelock` text wording must distinguish a manifest
/// `ManifestEdit` (the direct dependency spec was bumped in place) from a
/// version-floor write (uv-constraint / npm-override): only the latter is a
/// "floor". A plain manifest-covered package with a lockfile sibling, fixed
/// under `--no-lock`, previously printed "floor written to ..." for an edit
/// that never touched a floor mechanism at all.
#[cfg(unix)]
#[tokio::test]
async fn no_lock_manifest_edit_wording_is_not_floor() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-n", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("pyproject.toml"),
        "[project]\nname = \"t\"\nversion = \"1.0.0\"\ndependencies = [\"lockonly==0.40.0\"]\n",
    )
    .unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();

    // Poison pill: --no-lock must never invoke uv.
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let uv_marker = tmp.path().join("uv-invoked.marker");
    write_fake_tool(
        &bin_dir,
        "uv",
        &format!("#!/bin/sh\ntouch {}\nexit 1\n", uv_marker.display()),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-lock",
            "--no-cache",
            "--output",
            "text",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        !uv_marker.exists(),
        "uv must never be invoked under --no-lock"
    );

    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("edit written to"),
        "manifest edit wording expected: {combined}"
    );
    assert!(
        !combined.contains("floor written to"),
        "a manifest edit is not a floor: {combined}"
    );

    let pyproject = fs::read_to_string(tmp.path().join("pyproject.toml")).unwrap();
    assert!(
        pyproject.contains("0.49.1"),
        "manifest entry should have been bumped in place: {pyproject}"
    );
}

/// (o) An npm workspace's lock is never scanned at all - not even under
/// `--fix-audit`. Mirrors `npm_workspace_lock_is_skipped_with_warning` in
/// `tests/audit_lockscan.rs` but drives `--fix-audit` and asserts `fixes[]`
/// carries no `npm-override` entry for the lock-only vulnerable package that
/// would otherwise be found there.
#[tokio::test]
async fn npm_workspace_lock_is_never_floored() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("package.json"),
        r#"{ "name": "t", "version": "1.0.0", "workspaces": ["packages/*"] }"#,
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        r#"{ "name": "t", "lockfileVersion": 3, "packages": { "": {},
            "node_modules/vulnpkg": { "version": "1.0.0" } } }"#,
    )
    .unwrap();

    // No OSV server: the workspace lock is skipped before anything is
    // queried, and the manifest itself declares no dependencies.
    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--offline", "--format", "json"],
        tmp.path(),
        &[],
    );
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(json["status"], "incomplete");
    let warnings = json["warnings"].as_array().expect("warnings present");
    assert!(warnings[0].as_str().unwrap().contains("npm workspaces"));

    // `fixes` is omitted entirely (not an empty array) when nothing was
    // ever routed: the skipped workspace lock means audit found zero
    // vulnerabilities to fix in the first place.
    let fixes: Vec<serde_json::Value> = json
        .get("fixes")
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !fixes.iter().any(|f| f["method"] == "npm-override"),
        "the workspace lock must never be floored: {fixes:?}"
    );
}

/// (p) A Cargo workspace lock with an undiscovered member manifest (dropped
/// by `.gitignore`) is never scanned, so a lock-only vulnerable package it
/// resolves is never even audited, let alone floored. Mirrors
/// `partial_workspace_guard_skips_lock_with_undiscovered_member` in
/// `src/lockscan/discover.rs`, driven through the binary end to end (that
/// unit test constructs the "undiscovered" condition directly via the
/// `files` list; this test produces it the way it actually happens, via a
/// real `.gitignore`).
#[tokio::test]
async fn partial_workspace_lock_is_never_floored() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"dupcrate\"\nversion = \"1.2.3\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    )
    .unwrap();
    // The member manifest exists on disk but is never discovered: the
    // .gitignore drops it from the discovered set, the same way a real
    // gitignored workspace member would.
    fs::create_dir(tmp.path().join("member")).unwrap();
    fs::write(
        tmp.path().join("member/Cargo.toml"),
        "[package]\nname = \"m\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(tmp.path().join(".gitignore"), "member/\n").unwrap();

    // No OSV server: the guarded lock is never scanned, so nothing at all
    // is queried.
    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--offline", "--format", "json"],
        tmp.path(),
        &[],
    );
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let warnings = json["warnings"].as_array().expect("warnings present");
    assert!(
        warnings.iter().any(|w| w
            .as_str()
            .unwrap()
            .contains("workspace membership incomplete")),
        "{warnings:?}"
    );
    // `fixes` is omitted entirely (not an empty array) when nothing was
    // ever routed: the guarded lock means audit found zero vulnerabilities
    // to fix in the first place.
    let fixes: Vec<serde_json::Value> = json
        .get("fixes")
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !fixes.iter().any(|f| f["method"] == "cargo-precise"),
        "the partial workspace lock must never be floored: {fixes:?}"
    );
}

/// (q) A `file:` local dependency (and its matching `"link": true` lock
/// entry) is excluded from lockscan's registry package list but must not
/// disqualify the rest of the lockfile from being scanned or floored: only a
/// `workspaces` field trips the workspace guard. A lock-only vulnerable
/// registry package elsewhere in the same lock still floors via
/// `npm-override`.
#[cfg(unix)]
#[tokio::test]
async fn single_package_npm_with_file_dep_still_floors() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-filedep", "vulnpkg", "npm", "1.0.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("package.json"),
        "{\n  \"name\": \"t\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"locallib\": \"file:../local-lib\"\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("package-lock.json"),
        r#"{ "name": "t", "lockfileVersion": 3, "packages": {
            "": {},
            "node_modules/locallib": { "resolved": "../local-lib", "link": true },
            "../local-lib": { "name": "local-lib", "version": "1.0.0" },
            "node_modules/vulnpkg": { "version": "1.0.0" }
        } }"#,
    )
    .unwrap();

    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    // Rewrites package-lock.json the way a real `npm install` would once the
    // override bumps vulnpkg to the fixed version, leaving the unrelated
    // file: link entry untouched, so the post-relock re-verification sees a
    // genuinely resolved lockfile.
    let fixed_lock = r#"{ "name": "t", "lockfileVersion": 3, "packages": {
            "": {},
            "node_modules/locallib": { "resolved": "../local-lib", "link": true },
            "../local-lib": { "name": "local-lib", "version": "1.0.0" },
            "node_modules/vulnpkg": { "version": "1.0.1" }
        } }"#;
    write_fake_tool(
        &bin_dir,
        "npm",
        &format!("#!/bin/sh\ncat > package-lock.json <<'EOF'\n{fixed_lock}\nEOF\nexit 0\n"),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert!(
        json.get("warnings")
            .and_then(|w| w.as_array())
            .map(|w| w.is_empty())
            .unwrap_or(true),
        "a file: dependency must not trip the workspace guard: {json:?}"
    );

    let package_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join("package.json")).unwrap())
            .unwrap();
    assert_eq!(package_json["overrides"]["vulnpkg@^1.0.0"], "^1.0.1");

    let fixes = json["fixes"].as_array().unwrap();
    assert!(
        fixes.iter().any(|f| f["package"] == "vulnpkg"
            && f["method"] == "npm-override"
            && f["status"] == "applied"),
        "{fixes:?}"
    );
}

/// (r) `--format sarif` under `--fix-audit` is the same SARIF document shape
/// as a plain audit - no `fixes` key anywhere, since SARIF has no schema for
/// it. Mirrors the structural assertions in `tests/audit_sarif.rs`. A
/// dry-run pending floor still exits 1, per the fix exit-code matrix (a
/// pending fix with neither `--apply` nor `--no-fail`).
#[tokio::test]
async fn sarif_output_with_fix_audit_is_unchanged() {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-sarif", "lockonly", "PyPI", "0.49.1").await;

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    fs::write(tmp.path().join("uv.lock"), uv_lock_at("lockonly", "0.40.0")).unwrap();

    let (stdout, stderr, code) = run_with_env(
        &["audit", "--fix-audit", "--no-cache", "--format", "sarif"],
        tmp.path(),
        &[("OSV_API_URL", &server.uri())],
    );

    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        !stdout.contains("\"fixes\""),
        "SARIF output must never carry a fixes key: {stdout}"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        json["$schema"],
        "https://json.schemastore.org/sarif-2.1.0.json"
    );
    assert_eq!(json["version"], "2.1.0");

    let run = &json["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "upd");

    let rules = run["tool"]["driver"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.len(),
        1,
        "exactly one rule for one unique vulnerability"
    );
    assert_eq!(rules[0]["id"], "GHSA-floors-sarif");

    let results = run["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    let result = &results[0];
    assert_eq!(result["ruleId"], "GHSA-floors-sarif");

    let locations = result["locations"].as_array().unwrap();
    assert!(!locations.is_empty(), "at least one location expected");
    let uri = locations[0]["physicalLocation"]["artifactLocation"]["uri"]
        .as_str()
        .unwrap();
    assert!(
        uri.ends_with("uv.lock"),
        "lock-only finding must anchor to the lockfile, got: {uri}"
    );
}

/// Parallel npm majors must remain independent through CLI routing, writing,
/// JSON reporting and the shared relock operation.
#[cfg(unix)]
#[tokio::test]
async fn npm_parallel_major_fixes_write_separate_bounded_overrides() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![
                ("brace-expansion", "2.0.2", "GHSA-branch2"),
                ("brace-expansion", "5.0.7", "GHSA-branch5"),
                ("unrelated", "1.0.0", "GHSA-unrelated"),
            ],
        })
        .mount(&server)
        .await;
    mount_vuln_get(&server, "GHSA-branch2", "brace-expansion", "npm", "2.1.4").await;
    mount_vuln_get(&server, "GHSA-branch5", "brace-expansion", "npm", "5.0.9").await;
    mount_vuln_get(&server, "GHSA-unrelated", "unrelated", "npm", "1.0.1").await;
    for selector in ["brace-expansion", "brace-*"] {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join("package.json"),
            r#"{"name":"t","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(
            tmp.path().join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{
        "":{},
        "node_modules/unrelated":{"version":"1.0.0"},
        "node_modules/brace-expansion":{"version":"2.0.2"},
        "node_modules/host/node_modules/brace-expansion":{"version":"5.0.7"}
    }}"#,
        )
        .unwrap();
        let bin_dir = tmp.path().join("fakebin");
        fs::create_dir(&bin_dir).unwrap();
        // Rewrites package-lock.json the way a real `npm install` would once
        // both bounded overrides resolve, leaving the unrelated package
        // untouched, so the post-relock re-verification sees a genuinely
        // resolved lockfile rather than the pre-fix versions.
        let fixed_lock = r#"{"lockfileVersion":3,"packages":{
        "":{},
        "node_modules/unrelated":{"version":"1.0.0"},
        "node_modules/brace-expansion":{"version":"2.1.4"},
        "node_modules/host/node_modules/brace-expansion":{"version":"5.0.9"}
    }}"#;
        write_fake_tool(
            &bin_dir,
            "npm",
            &format!(
                "#!/bin/sh\nif [ \"$1\" != \"--version\" ]; then echo relock >> relocks.txt; cat > package-lock.json <<'EOF'\n{fixed_lock}\nEOF\nfi\nexit 0\n"
            ),
        );
        let (stdout, stderr, code) = run_with_env(
            &[
                "audit",
                "--package",
                selector,
                "--fix-audit",
                "--apply",
                "--no-cache",
                "--format",
                "json",
            ],
            tmp.path(),
            &[
                ("OSV_API_URL", &server.uri()),
                ("PATH", &path_with(&bin_dir)),
            ],
        );
        assert_eq!(code, 0, "{stdout}\n{stderr}");
        let doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(tmp.path().join("package.json")).unwrap())
                .unwrap();
        assert_eq!(doc["overrides"]["brace-expansion@^2.0.0"], "^2.1.4");
        assert_eq!(doc["overrides"]["brace-expansion@^5.0.0"], "^5.0.9");
        assert_eq!(doc["overrides"].as_object().unwrap().len(), 2);
        assert_eq!(
            fs::read_to_string(tmp.path().join("relocks.txt"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(report["summary"]["packages_checked"], 2);
        let fixes = report["fixes"].as_array().unwrap();
        assert_eq!(fixes.len(), 2);
        assert!(fixes.iter().all(|fix| fix["status"] == "applied"));
    }
}

/// A publish time `days` before now, as registries spell it.
fn days_ago(days: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// PyPI releases of `name` under `/pypi/{name}/json`, each `(version, days
/// since it was published)`.
async fn mount_pypi_dated(server: &wiremock::MockServer, name: &str, releases: &[(&str, i64)]) {
    let releases: serde_json::Map<String, serde_json::Value> = releases
        .iter()
        .map(|(version, age)| {
            (
                version.to_string(),
                serde_json::json!([{ "yanked": false, "upload_time_iso_8601": days_ago(*age) }]),
            )
        })
        .collect();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!("/pypi/{name}/json")))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "releases": releases })),
        )
        .mount(server)
        .await;
}

/// crates.io releases of `name`, each `(version, days since it was
/// published)`.
async fn mount_crate_dated(server: &wiremock::MockServer, name: &str, releases: &[(&str, i64)]) {
    let versions: Vec<serde_json::Value> = releases
        .iter()
        .map(|(num, age)| serde_json::json!({ "num": num, "yanked": false, "created_at": days_ago(*age) }))
        .collect();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!("/api/v1/crates/{name}")))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "crate": { "max_stable_version": releases.last().map(|r| r.0) },
                "versions": versions
            })),
        )
        .mount(server)
        .await;
}

/// Runs a uv security fix whose relock also locks `newdep` (published a day
/// ago) and `olddep` (a year ago) beside the fix, under `cooldown` when
/// given, and answers the JSON report.
#[cfg(unix)]
async fn fix_pulling_in_transitives(cooldown: Option<&str>) -> (serde_json::Value, String, i32) {
    let server = wiremock::MockServer::start().await;
    mount_osv_single(&server, "GHSA-floors-young", "lockonly", "PyPI", "0.49.1").await;
    mount_pypi_dated(&server, "lockonly", &[("0.40.0", 400), ("0.49.1", 1)]).await;
    mount_pypi_dated(&server, "newdep", &[("1.0.0", 1)]).await;
    mount_pypi_dated(&server, "olddep", &[("2.0.0", 365)]).await;
    let index = format!("{}/simple", server.uri());
    let entry = |name: &str, version: &str| {
        format!(
            "[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = {{ registry = \"{index}\" }}\n\n"
        )
    };

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("pyproject.toml"), PYPROJECT_BARE).unwrap();
    fs::write(
        tmp.path().join("uv.lock"),
        format!("version = 1\n\n{}", entry("lockonly", "0.40.0")),
    )
    .unwrap();
    let relocked = format!(
        "version = 1\n\n{}{}{}",
        entry("lockonly", "0.49.1"),
        entry("newdep", "1.0.0"),
        entry("olddep", "2.0.0")
    );
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    write_fake_tool(
        &bin_dir,
        "uv",
        &format!(
            "#!/bin/sh\n[ \"$1\" = lock ] || exit 0\ncat > uv.lock <<'EOF'\n{relocked}EOF\nexit 0\n"
        ),
    );

    let mut args = vec![
        "audit",
        "--fix-audit",
        "--apply",
        "--no-cache",
        "--format",
        "json",
    ];
    if let Some(cooldown) = cooldown {
        args.extend(["--min-age", cooldown]);
    }
    let (stdout, stderr, code) = run_with_env(
        &args,
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("UV_INDEX_URL", &index),
            ("PATH", &path_with(&bin_dir)),
        ],
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("uv.lock")).unwrap(),
        relocked,
        "the relock stands as the tool wrote it\nstderr: {stderr}"
    );
    let report = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{e}\nstdout: {stdout}\nstderr: {stderr}"));
    (report, stderr, code)
}

/// A security fix does not wait for the cooldown, but the relock that
/// writes it can also lock young releases the fix never asked for. Those are
/// reported, and the fix itself, however young, is not.
#[cfg(unix)]
#[tokio::test]
async fn a_fix_relock_reports_young_releases_it_pulled_in_besides_the_fix() {
    let (report, stderr, code) = fix_pulling_in_transitives(Some("7d")).await;
    assert_eq!(
        code, 0,
        "the fix applied and nothing is left vulnerable: {report}"
    );
    let young = report["lockfile_cooldown"]
        .as_array()
        .unwrap_or_else(|| panic!("young transitives are reported: {report}\nstderr: {stderr}"));
    let named: Vec<(&str, &str)> = young
        .iter()
        .map(|entry| {
            (
                entry["package"].as_str().unwrap(),
                entry["version"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(named, [("newdep", "1.0.0")], "{report}");
    assert_eq!(young[0]["cooldown"], "7d", "{report}");
    assert_eq!(young[0]["lockfile"], "uv.lock", "{report}");
}

/// Without a cooldown there is nothing to read the relock back against.
#[cfg(unix)]
#[tokio::test]
async fn a_fix_relock_without_a_cooldown_reports_no_young_releases() {
    let (report, stderr, code) = fix_pulling_in_transitives(None).await;
    assert_eq!(code, 0, "{report}\nstderr: {stderr}");
    assert!(report.get("lockfile_cooldown").is_none(), "{report}");
}

/// A cargo security fix's `--precise` can lock a young companion crate. It is
/// reported, never moved back: holding it could undo the fix.
#[cfg(unix)]
#[tokio::test]
async fn a_cargo_fix_reports_a_young_companion_crate_without_holding_it() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/querybatch"))
        .respond_with(MultiOsvResponder {
            answers: vec![("livecrate", "1.0.0", "RUSTSEC-floors-companion")],
        })
        .mount(&server)
        .await;
    mount_vuln_get(
        &server,
        "RUSTSEC-floors-companion",
        "livecrate",
        "crates.io",
        "1.1.0",
    )
    .await;
    mount_crate_dated(&server, "livecrate", &[("1.0.0", 400), ("1.1.0", 1)]).await;
    mount_crate_dated(&server, "compcrate", &[("1.0.0", 400), ("1.0.1", 1)]).await;

    // The canonical crates.io source, whose API `run_with_env` points at the
    // mock server.
    let source = "registry+https://github.com/rust-lang/crates.io-index";
    let lock = |live: &str, companion: &str| {
        format!(
            "version = 4\n\n[[package]]\nname = \"t\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"compcrate\"\nversion = \"{companion}\"\nsource = \"{source}\"\n\n[[package]]\nname = \"livecrate\"\nversion = \"{live}\"\nsource = \"{source}\"\n"
        )
    };
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(tmp.path().join("Cargo.lock"), lock("1.0.0", "1.0.0")).unwrap();
    let bin_dir = tmp.path().join("fakebin");
    fs::create_dir(&bin_dir).unwrap();
    let log = tmp.path().join("cargo-invocations.log");
    write_fake_tool(
        &bin_dir,
        "cargo",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncat > Cargo.lock <<'EOF'\n{}EOF\nexit 0\n",
            log.display(),
            lock("1.1.0", "1.0.1")
        ),
    );

    let (stdout, stderr, code) = run_with_env(
        &[
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--min-age",
            "7d",
            "--format",
            "json",
        ],
        tmp.path(),
        &[
            ("OSV_API_URL", &server.uri()),
            ("PATH", &path_with(&bin_dir)),
        ],
    );

    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|call| call.starts_with("update"))
            .count(),
        1,
        "only the fix's own --precise runs, no hold: {calls}"
    );
    assert!(calls.contains("livecrate@1.0.0 --precise 1.1.0"), "{calls}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Cargo.lock")).unwrap(),
        lock("1.1.0", "1.0.1")
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let young: Vec<(&str, &str)> = report["lockfile_cooldown"]
        .as_array()
        .unwrap_or_else(|| panic!("the companion is reported: {report}\nstderr: {stderr}"))
        .iter()
        .map(|entry| {
            (
                entry["package"].as_str().unwrap(),
                entry["version"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(young, [("compcrate", "1.0.1")], "{report}");
}
