//! Executable contract tests for the reusable GitHub dependency workflow.

#![cfg(unix)]

mod isolated;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const WORKFLOW: &str = include_str!("../.github/workflows/dependency-health.yml");
const DEPENDENCIES_WORKFLOW: &str = include_str!("../.github/workflows/dependencies.yml");
const BRANCH: &str = "automation/upd-github-actions";

fn workflow_script(name: &str) -> String {
    let heading = format!("      - name: {name}\n");
    let step = WORKFLOW
        .split_once(&heading)
        .unwrap_or_else(|| panic!("workflow has the {name} step"))
        .1;
    let block = step
        .split_once("        run: |\n")
        .expect("publish step has a literal script")
        .1;
    block
        .lines()
        // A literal block ends at the first line indented less than its content.
        .take_while(|line| line.is_empty() || line.starts_with("          "))
        .map(|line| {
            line.strip_prefix("          ")
                .unwrap_or_default()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn write_executable(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).unwrap();
}

fn run(command: &mut Command) -> Output {
    let output = command.output().expect("command starts");
    assert!(
        output.status.success(),
        "command failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn git(cwd: &Path, args: &[&str]) -> Output {
    run(isolated::command("git").current_dir(cwd).args(args))
}

/// One invocation of the publish pipeline: the change it carries and the
/// repository settings it runs under.
struct PublishRun<'a> {
    changed: bool,
    content: &'a str,
    auto_merge: bool,
    report_json: &'a str,
    validation_configured: bool,
    has_publishing_token: bool,
    security_report_json: Option<&'a str>,
    lock: bool,
}

struct Fixture {
    _temp: TempDir,
    checkout: PathBuf,
    remote: PathBuf,
    runner_temp: PathBuf,
    state: PathBuf,
    fake_bin: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let checkout = temp.path().join("checkout");
        let remote = temp.path().join("remote.git");
        let runner_temp = temp.path().join("runner-temp");
        let state = temp.path().join("gh-state");
        let fake_bin = temp.path().join("bin");
        fs::create_dir(&checkout).unwrap();
        fs::create_dir(&runner_temp).unwrap();
        fs::create_dir(&state).unwrap();
        fs::create_dir(&fake_bin).unwrap();

        git(temp.path(), &["init", "--bare", remote.to_str().unwrap()]);
        git(&checkout, &["init"]);
        git(&checkout, &["config", "user.name", "Test User"]);
        git(&checkout, &["config", "user.email", "test@example.com"]);
        fs::write(checkout.join("dependency.txt"), "old\n").unwrap();
        git(&checkout, &["add", "dependency.txt"]);
        git(&checkout, &["commit", "-m", "test: initial"]);
        git(&checkout, &["branch", "-M", "main"]);
        git(
            &checkout,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&checkout, &["push", "origin", "main"]);

        let gh = fake_bin.join("gh");
        write_executable(
            &gh,
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$GH_STATE_DIR/log"
state="$GH_STATE_DIR/pr-state"
auto="$GH_STATE_DIR/auto-merge"
case "${1:-}:${2:-}" in
  pr:list)
    if [[ -f "$GH_STATE_DIR/fail-list-once" ]]; then
      rm "$GH_STATE_DIR/fail-list-once"
      echo 'partial failed response'
      echo 'HTTP 503 Service Unavailable' >&2
      exit 1
    fi
    if [[ -f "$state" && "$(cat "$state")" == open && -f "$GH_STATE_DIR/visibility-lag-once" ]]; then
      rm "$GH_STATE_DIR/visibility-lag-once"
      printf '%s\n' '[]'
    elif [[ -f "$state" && "$(cat "$state")" == open ]]; then
      printf '%s\n' '[{"number":7,"url":"https://github.example.test/project/pull/7"}]'
    else
      printf '%s\n' '[]'
    fi
    ;;
  pr:create)
    if [[ -f "$GH_STATE_DIR/create-failure-once" ]]; then
      rm "$GH_STATE_DIR/create-failure-once"
      echo 'HTTP 504 Gateway Timeout' >&2
      exit 1
    fi
    printf '%s\n' open > "$state"
    if [[ -f "$GH_STATE_DIR/create-timeout-once" ]]; then
      rm "$GH_STATE_DIR/create-timeout-once"
      echo 'non-200 OK status code: 504 Gateway Timeout' >&2
      exit 1
    fi
    printf '%s\n' 'https://github.example.test/project/pull/7'
    ;;
  pr:edit)
    if [[ -f "$GH_STATE_DIR/fail-edit-once" ]]; then
      rm "$GH_STATE_DIR/fail-edit-once"
      echo 'non-200 OK status code: 504 Gateway Timeout' >&2
      exit 1
    fi
    ;;
  pr:close)
    printf '%s\n' closed > "$state"
    ;;
  pr:view)
    if [[ -f "$auto" ]]; then cat "$auto"; else printf '%s\n' false; fi
    ;;
  pr:merge)
    if [[ " $* " == *' --disable-auto '* ]]; then
      printf '%s\n' false > "$auto"
    else
      printf '%s\n' true > "$auto"
    fi
    ;;
  *)
    echo "Unexpected gh invocation: $*" >&2
    exit 2
    ;;
esac
"#,
        );

        Self {
            _temp: temp,
            checkout,
            remote,
            runner_temp,
            state,
            fake_bin,
        }
    }

    fn run_publish(&self, changed: bool, content: &str, auto_merge: bool) {
        let report = if changed {
            r#"{"files":[{"path":"dependency.txt","updates":[{"package":"example","current":"1.0.0","latest":"1.1.0","bump":"minor"}]}],"summary":{"updates_total":1,"files_with_changes":1,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#
        } else {
            r#"{"files":[],"summary":{"updates_total":0,"files_with_changes":0,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#
        };
        self.run_publish_with_report(changed, content, auto_merge, report);
    }

    fn run_publish_with_report(
        &self,
        changed: bool,
        content: &str,
        auto_merge: bool,
        report_json: &str,
    ) {
        self.run_publish_with_report_and_validation(
            changed,
            content,
            auto_merge,
            report_json,
            true,
        );
    }

    fn run_publish_with_report_and_validation(
        &self,
        changed: bool,
        content: &str,
        auto_merge: bool,
        report_json: &str,
        validation_configured: bool,
    ) {
        self.run_publish_with_report_validation_and_credential(
            changed,
            content,
            auto_merge,
            report_json,
            validation_configured,
            true,
        );
    }

    fn run_publish_with_report_validation_and_credential(
        &self,
        changed: bool,
        content: &str,
        auto_merge: bool,
        report_json: &str,
        validation_configured: bool,
        has_publishing_token: bool,
    ) {
        self.run_publish_full(PublishRun {
            changed,
            content,
            auto_merge,
            report_json,
            validation_configured,
            has_publishing_token,
            security_report_json: None,
            lock: false,
        });
    }

    /// Exercises the same publish pipeline with a non-empty security-fix
    /// report, as `upd audit --fix-audit` would produce when the "Apply
    /// available security fixes" step resolves an advisory. Proves the
    /// remediation surfaces in the presentation, the step summary, and the
    /// PR body, the same as any other change.
    fn run_publish_with_security_report(
        &self,
        changed: bool,
        content: &str,
        auto_merge: bool,
        report_json: &str,
        security_report_json: &str,
    ) {
        self.run_publish_full(PublishRun {
            changed,
            content,
            auto_merge,
            report_json,
            validation_configured: true,
            has_publishing_token: true,
            security_report_json: Some(security_report_json),
            lock: false,
        });
    }

    /// The same run with the workflow's `lock` input set to `lock`.
    fn run_publish_with_security_report_and_lock(
        &self,
        lock: bool,
        report_json: &str,
        security_report_json: &str,
    ) {
        self.run_publish_full(PublishRun {
            changed: true,
            content: "new",
            auto_merge: false,
            report_json,
            validation_configured: true,
            has_publishing_token: true,
            security_report_json: Some(security_report_json),
            lock,
        });
    }

    fn run_publish_full(&self, run: PublishRun<'_>) {
        let PublishRun {
            changed,
            content,
            auto_merge,
            report_json,
            validation_configured,
            has_publishing_token,
            security_report_json,
            lock,
        } = run;
        git(
            &self.checkout,
            &[
                "fetch",
                "--no-tags",
                "origin",
                "+refs/heads/main:refs/remotes/origin/main",
            ],
        );
        let branch_ref = format!("refs/heads/{BRANCH}:refs/remotes/origin/{BRANCH}");
        let fetch = isolated::command("git")
            .current_dir(&self.checkout)
            .args(["fetch", "--no-tags", "origin", &format!("+{branch_ref}")])
            .output()
            .unwrap();
        let expected_remote_sha = if fetch.status.success() {
            String::from_utf8(
                git(
                    &self.checkout,
                    &["rev-parse", &format!("refs/remotes/origin/{BRANCH}")],
                )
                .stdout,
            )
            .unwrap()
            .trim()
            .to_string()
        } else {
            String::new()
        };
        git(
            &self.checkout,
            &[
                "switch",
                "--force-create",
                BRANCH,
                "refs/remotes/origin/main",
            ],
        );
        if changed {
            fs::write(self.checkout.join("dependency.txt"), format!("{content}\n")).unwrap();
            git(&self.checkout, &["add", "--all"]);
        }

        let report = self.runner_temp.join("upd-report.json");
        fs::write(&report, report_json).unwrap();
        let presentation = self.runner_temp.join("upd-presentation.json");
        let output_file = self.runner_temp.join("github-output");
        let summary_file = self.runner_temp.join("github-summary");
        fs::write(&output_file, "").unwrap();
        fs::write(&summary_file, "").unwrap();

        // Mirrors the "Apply available security fixes" step's output file.
        // Left unwritten when the caller has no security report, so the
        // presentation step's own `-s "$security_report"` check falls back
        // to the empty-report branch exactly as it does on a real run where
        // `security-remediation` is disabled or found nothing to fix.
        let security_report = self.runner_temp.join("upd-security-report.json");
        let security_remediation = security_report_json.is_some();
        if let Some(security_json) = security_report_json {
            fs::write(&security_report, security_json).unwrap();
        }

        let path = format!(
            "{}:{}",
            self.fake_bin.display(),
            std::env::var("PATH").unwrap()
        );
        let presentation_output = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script(
                "Build provider-neutral review presentation",
            ))
            .current_dir(&self.checkout)
            .env("AUTO_MERGE", auto_merge.to_string())
            .env("CHANGED", changed.to_string())
            .env("LOCK", lock.to_string())
            .env("MAX_BUMP", "minor")
            .env("MIN_AGE", "7d")
            .env("PRESENTATION", &presentation)
            .env("REPORT", &report)
            .env("RUNNER_TEMP", &self.runner_temp)
            .env("SECURITY_REMEDIATION", security_remediation.to_string())
            .env("SECURITY_REPORT", &security_report)
            .env("VALIDATION_CONFIGURED", validation_configured.to_string())
            .output()
            .expect("presentation script starts");
        assert!(
            presentation_output.status.success(),
            "presentation failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&presentation_output.stdout),
            String::from_utf8_lossy(&presentation_output.stderr)
        );

        let summary_output = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Publish dependency summary"))
            .current_dir(&self.checkout)
            .env(
                "ARTIFACT_URL",
                "https://github.example.test/rvben/yamldap/actions/runs/4242/artifacts/73",
            )
            .env("FAIL_ON_BLOCKED", "false")
            .env("GITHUB_STEP_SUMMARY", &summary_file)
            .env("PRESENTATION", &presentation)
            .env("REPORT", &report)
            .output()
            .expect("summary script starts");
        assert!(
            summary_output.status.success(),
            "summary failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&summary_output.stdout),
            String::from_utf8_lossy(&summary_output.stderr)
        );

        if changed {
            git(
                &self.checkout,
                &["commit", "-m", "chore(deps): test update"],
            );
        }

        let output = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Publish rolling pull request"))
            .current_dir(&self.checkout)
            .env("AUTO_MERGE", auto_merge.to_string())
            .env("BASE_BRANCH", "main")
            .env("BRANCH", BRANCH)
            .env("CHANGED", changed.to_string())
            .env("EXPECTED_REMOTE_SHA", expected_remote_sha)
            .env("GH_STATE_DIR", &self.state)
            .env("GITHUB_REPOSITORY", "rvben/yamldap")
            .env("GITHUB_OUTPUT", output_file)
            .env("GITHUB_STEP_SUMMARY", summary_file)
            .env("GH_TOKEN", "test-publication-token")
            .env("HAS_PUBLISHING_TOKEN", has_publishing_token.to_string())
            .env("MERGE_METHOD", "squash")
            .env("PATH", path)
            .env("PRESENTATION", presentation)
            .env("PR_TITLE", "")
            .env(
                "REPORT_URL",
                "https://github.example.test/rvben/yamldap/actions/runs/4242",
            )
            .env("RUNNER_TEMP", &self.runner_temp)
            .output()
            .expect("publish script starts");
        if has_publishing_token {
            assert!(
                output.status.success(),
                "publish failed\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        } else {
            assert_eq!(
                output.status.code(),
                Some(4),
                "credential-less stale cleanup did not fail safely\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn branch_file(&self) -> Option<String> {
        let output = isolated::command("git")
            .arg(format!("--git-dir={}", self.remote.display()))
            .args(["show", &format!("refs/heads/{BRANCH}:dependency.txt")])
            .output()
            .unwrap();
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).unwrap())
    }

    fn branch_commit_count(&self) -> usize {
        let output = run(isolated::command("git")
            .arg(format!("--git-dir={}", self.remote.display()))
            .args([
                "rev-list",
                "--count",
                &format!("refs/heads/main..refs/heads/{BRANCH}"),
            ]));
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn log(&self) -> String {
        fs::read_to_string(self.state.join("log")).unwrap_or_default()
    }

    fn presentation(&self) -> serde_json::Value {
        serde_json::from_str(
            &fs::read_to_string(self.runner_temp.join("upd-presentation.json")).unwrap(),
        )
        .unwrap()
    }

    fn body(&self) -> String {
        fs::read_to_string(self.runner_temp.join("upd-pr-description.md")).unwrap()
    }

    fn summary(&self) -> String {
        fs::read_to_string(self.runner_temp.join("github-summary")).unwrap()
    }
}

#[test]
fn default_install_resolves_and_verifies_the_canonical_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let fake_bin = temp.path().join("bin");
    let runner_temp = temp.path().join("runner");
    let github_path = temp.path().join("github-path");
    let log = temp.path().join("curl-log");
    fs::create_dir(&fake_bin).unwrap();
    fs::create_dir(&runner_temp).unwrap();
    fs::write(&github_path, "").unwrap();

    write_executable(
        &fake_bin.join("curl"),
        r#"#!/usr/bin/env bash
set -euo pipefail
output=
url=
while (($#)); do
  case "$1" in
    --output) output="$2"; shift 2 ;;
    http*) url="$1"; shift ;;
    *) shift ;;
  esac
done
printf '%s\n' "$url" >> "$FAKE_CURL_LOG"
printf '{}\n' > "$output"
"#,
    );
    write_executable(
        &fake_bin.join("jq"),
        r#"#!/usr/bin/env bash
set -euo pipefail
query="${@: -2:1}"
case "$query" in
  .schema) printf '%s\n' 1 ;;
  .version) printf '%s\n' v9.8.7 ;;
  *'.name') printf '%s\n' upd-v9.8.7-x86_64-unknown-linux-gnu.tar.gz ;;
  *'.sha256') printf '%064d\n' 0 ;;
  *) echo "unexpected jq query: $query" >&2; exit 2 ;;
esac
"#,
    );
    write_executable(
        &fake_bin.join("sha256sum"),
        "#!/usr/bin/env bash\nprintf '%064d  %s\\n' 0 \"$1\"\n",
    );
    write_executable(
        &fake_bin.join("tar"),
        r#"#!/usr/bin/env bash
set -euo pipefail
directory=
while (($#)); do
  if [[ "$1" == --directory ]]; then directory="$2"; shift 2; else shift; fi
done
printf '%s\n' '#!/usr/bin/env bash' 'echo "upd 9.8.7"' > "$directory/upd"
chmod 0755 "$directory/upd"
"#,
    );

    let path = format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap());
    let run_install = |version: &str| {
        isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Install verified upd release"))
            .env("FAKE_CURL_LOG", &log)
            .env("GITHUB_PATH", &github_path)
            .env("PATH", &path)
            .env("REQUESTED_SHA256", "")
            .env("REQUESTED_TARGET", "x86_64-unknown-linux-gnu")
            .env("REQUESTED_VERSION", version)
            .env("RUNNER_TEMP", &runner_temp)
            .output()
            .unwrap()
    };

    let output = run_install("");
    assert!(
        output.status.success(),
        "install failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = fs::read_to_string(&log).unwrap();
    assert!(requests.contains("/rvben/upd/main/release-pins.json"));
    assert!(
        requests.contains("/releases/download/v9.8.7/upd-v9.8.7-x86_64-unknown-linux-gnu.tar.gz")
    );
    assert!(
        fs::read_to_string(&github_path)
            .unwrap()
            .contains("runner/upd-bin")
    );

    let rejected = run_install("v9.8.6");
    assert_eq!(rejected.status.code(), Some(4));
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("Set upd-sha256 when selecting v9.8.6")
    );
}

#[test]
fn workflow_creates_a_single_commit_rolling_pull_request() {
    let fixture = Fixture::new();
    fixture.run_publish(true, "new", false);

    assert_eq!(fixture.branch_file().as_deref(), Some("new\n"));
    assert_eq!(fixture.branch_commit_count(), 1);
    assert!(fixture.log().contains("pr create --base main"));
    assert!(
        fixture
            .log()
            .contains("--title chore(deps): refresh example to 1.1.0")
    );
    assert_eq!(fixture.presentation()["schema"], 1);
    assert_eq!(fixture.presentation()["state"], "ready");
    let body = fixture.body();
    assert!(body.contains("## 1 dependency update is ready for review"));
    assert!(body.contains("84109eaf36c739dc11af0452c6218abb7e47a8e3/assets/logo-wide.svg"));
    assert!(body.contains("**1 minor · no patches · no majors**"));
    assert!(body.contains("### Worth your attention"));
    assert!(body.contains("<code>example 1.0.0 → 1.1.0</code>"));
    assert!(body.contains("**Validation passed.**"));
    assert!(body.contains("[View the full update report →]"));
    assert!(!body.contains("<details>"));
    assert!(body.len() <= 32 * 1024);
}

#[test]
fn github_presentation_keeps_unvalidated_patch_updates_truthful() {
    let fixture = Fixture::new();
    let report = r#"{
      "files": [{"path":"dependency.txt","updates":[{
        "package":"example","current":"1.0.0","latest":"1.0.1","bump":"patch"
      }]}],
      "summary":{"updates_total":1,"files_with_changes":1,"warnings":0}
    }"#;
    fixture.run_publish_with_report_and_validation(true, "new", false, report, false);

    let body = fixture.body();
    assert!(body.contains("### What changed"));
    assert!(!body.contains("### Worth a look"));
    assert!(body.contains(
        "**Proposal integrity passed.** No repository-specific validation command was configured."
    ));
    assert!(!body.contains("<details>"));
}

#[test]
fn github_presentation_explains_policy_holds_and_escapes_untrusted_text() {
    let fixture = Fixture::new();
    let report = r#"{
      "files": [{
        "path": "dependency.txt",
        "updates": [{
          "package": "bad|pkg</code>", "current": "1.0.0`", "latest": "1.1.0",
          "bump": "minor", "status": "applied"
        }],
        "annotations": [{"package":"annotated","version":"2.0.0"}],
        "held_back": [{"package":"fresh_pkg","current":"1.0.0","chosen":"1.0.1","skipped_latest":"1.1.0"}],
        "skipped_by_cooldown": [],
        "capped": [{"package":"major_pkg","current":"1.0.0","available":"2.0.0"}],
        "skipped": [{
          "package":"blocked<script>", "current":"3.0.0", "status":"blocked",
          "reason":"missing-version-comment",
          "message":"Add *trusted* metadata | before updating \u202ethis pin"
        }]
      }],
      "summary": {"updates_total":1,"files_with_changes":1,"warnings":2,"not_examined":1}
    }"#;
    fixture.run_publish_with_report(true, "new", false, report);

    let presentation = fixture.presentation();
    assert_eq!(presentation["title"], "chore(deps): refresh dependency");
    assert_eq!(presentation["counts"]["policy_holds"], 2);
    assert_eq!(presentation["counts"]["blocked"], 1);
    assert_eq!(presentation["counts"]["annotations"], 1);
    let body = fixture.body();
    assert!(body.contains("2 additional updates remain held by repository policy."));
    assert!(body.contains("**Needs attention:** 1 dependency could not be changed safely."));
    assert!(body.contains("bad&#124;pkg&lt;/code&gt;"));
    assert!(!body.contains("<script>"));
    assert!(!body.contains("*trusted*"));
    assert!(!body.contains('\u{202e}'));
    assert!(!body.contains("<details>"));
    assert!(body.len() <= 32 * 1024);

    let summary = fixture.summary();
    assert!(summary.contains("bad&#124;pkg&lt;/code&gt;"));
    assert!(!summary.contains("<script>"));
    assert!(!summary.contains("*trusted*"));
    assert!(!summary.contains('\u{202e}'));
}

#[test]
fn github_presentation_stays_within_the_review_budget_for_large_updates() {
    let fixture = Fixture::new();
    let updates = (0..80)
        .map(|index| {
            serde_json::json!({
                "package": format!("package-{index}-{}", "x".repeat(1200)),
                "current": format!("1.0.0-{}", "c".repeat(1200)),
                "latest": format!("1.1.0-{}", "l".repeat(1200)),
                "bump": if index < 40 { "minor" } else { "patch" }
            })
        })
        .collect::<Vec<_>>();
    let held = (0..40)
        .map(|index| {
            serde_json::json!({
                "package": format!("fresh-{index}-{}", "y".repeat(1200)),
                "current": format!("1.0.0-{}", "c".repeat(1200)),
                "chosen": format!("1.0.1-{}", "s".repeat(1200)),
                "skipped_latest": format!("1.1.0-{}", "a".repeat(1200))
            })
        })
        .collect::<Vec<_>>();
    let blocked = (0..30)
        .map(|index| {
            serde_json::json!({
                "package": format!("blocked-{index}"),
                "current": format!("1.0.0-{}", "c".repeat(1200)),
                "status": "blocked",
                "reason": "fixture",
                "message": "z".repeat(1200)
            })
        })
        .collect::<Vec<_>>();
    let report = serde_json::json!({
        "files": [{
            "path": format!("dependency-{}.txt", "p".repeat(1200)),
            "updates": updates,
            "held_back": held,
            "skipped": blocked
        }],
        "summary": {"updates_total":80,"files_with_changes":1,"warnings":0}
    });
    fixture.run_publish_with_report(true, "new", false, &report.to_string());

    let body = fixture.body();
    assert!(body.len() <= 32 * 1024, "body was {} bytes", body.len());
    assert!(body.contains("## 80 dependency updates are ready for review"));
    assert!(body.contains("**40 minor · 40 patches · no majors**"));
    assert!(body.contains("40 additional updates remain held by repository policy."));
    assert!(body.contains("**Needs attention:** 30 dependencies could not be changed safely."));
    assert!(body.contains("and 37 more review-worthy updates"));
    assert!(body.contains("**Validation passed.**"));
    assert!(!body.contains("<details>"));
    assert!(
        fixture
            .log()
            .contains("--title chore(deps): refresh 80 dependencies")
    );
}

#[test]
fn github_presentation_reports_normalized_specifiers_as_changes() {
    let fixture = Fixture::new();
    let report = r#"{
      "files": [{
        "path": "pyproject.toml",
        "normalized": [
          {"line":3,"package":"click","previous_spec":null,"new_spec":">=8.5.0","version":"8.5.0","pinned":false},
          {"line":4,"package":"urllib3","previous_spec":"<= 2.0.0","new_spec":">=2.7.0","version":"2.7.0","pinned":false,"skipped_latest":"2.8.0"}
        ]
      }],
      "summary": {"updates_total":0,"normalized":2,"files_with_changes":1,"warnings":0}
    }"#;
    fixture.run_publish_with_report(true, "new", false, report);

    let presentation = fixture.presentation();
    assert_eq!(
        presentation["title"],
        "chore(deps): normalize 2 dependency specifiers"
    );
    assert_eq!(presentation["counts"]["normalized"], 2);
    assert_eq!(presentation["counts"]["updates"], 0);
    assert_eq!(presentation["counts"]["policy_holds"], 1);
    assert_eq!(presentation["normalized"][0]["previous"], "(no specifier)");
    assert_eq!(presentation["policy_holds"][0]["package"], "urllib3");

    let body = fixture.body();
    assert!(body.contains("## 2 dependency changes are ready for review"));
    assert!(body.contains("**2 normalized specifiers**"));
    assert!(body.contains("### Specifiers normalized"));
    assert!(body.contains("<code>click (no specifier) → &gt;=8.5.0</code>"));
    assert!(body.contains("1 additional update remains held by repository policy."));
    assert!(!body.contains("dependency metadata"));
    assert!(
        fixture
            .log()
            .contains("--title chore(deps): normalize 2 dependency specifiers")
    );
}

/// The "Apply available security fixes" step runs `upd audit --fix-audit`
/// before the ordinary update step and writes its own report. This proves
/// that report's fixes flow all the way through: into the presentation
/// title and counts, the step summary, and the PR body, exactly like an
/// ordinary update, and are never silently dropped because min-age held
/// back the corresponding `upd update` run.
#[test]
fn github_presentation_surfaces_an_applied_security_fix() {
    let fixture = Fixture::new();
    let report = r#"{"files":[],"summary":{"updates_total":0,"files_with_changes":0,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#;
    let security_report = r#"{
      "vulnerabilities": [
        {"package":"rustls","ecosystem":"crates.io","version":"0.23.43","id":"RUSTSEC-2026-0001"}
      ],
      "fixes": [
        {"package":"rustls","ecosystem":"crates.io","from_version":"0.23.43","to_version":"0.23.45","path":"Cargo.lock","status":"applied"}
      ],
      "summary": {"vulnerabilities": 1}
    }"#;
    fixture.run_publish_with_security_report(true, "new", false, report, security_report);

    let presentation = fixture.presentation();
    assert_eq!(
        presentation["title"],
        "fix(security): resolve advisory in rustls"
    );
    assert_eq!(presentation["counts"]["security_fixes"], 1);
    assert_eq!(presentation["counts"]["updates"], 0);
    assert_eq!(presentation["security_advisories_fixed"], 1);
    assert_eq!(presentation["security_fixes"][0]["package"], "rustls");
    assert_eq!(presentation["security_fixes"][0]["from"], "0.23.43");
    assert_eq!(presentation["security_fixes"][0]["to"], "0.23.45");

    let summary = fixture.summary();
    assert!(summary.contains("Includes 1 security fix."));
    assert!(summary.contains("### Security fixes applied (1)"));
    assert!(summary.contains("<code>rustls</code>"));
    assert!(summary.contains("<code>0.23.43 → 0.23.45</code>"));
    assert!(summary.contains("<code>Cargo.lock</code>"));

    let body = fixture.body();
    assert!(body.contains("## 1 security fix is ready for review"));
    assert!(body.contains("### Security fixes (1)"));
    assert!(
        body.contains(
            "Resolved 1 OSV advisory record; a security fix is never held back by min-age."
        )
    );
    assert!(body.contains("<code>rustls</code>"));
    assert!(body.contains("<code>0.23.43 → 0.23.45</code>"));
    assert!(
        fixture
            .log()
            .contains("--title fix(security): resolve advisory in rustls")
    );
}

/// A security report is written even when `security-remediation` finds
/// nothing to fix (an empty `fixes` array). It must not fabricate a
/// phantom security section, and the presentation must fall back to
/// describing the ordinary update exactly as if remediation were disabled.
#[test]
fn github_presentation_omits_security_section_when_nothing_was_fixed() {
    let fixture = Fixture::new();
    let report = r#"{
      "files": [{
        "path": "pyproject.toml",
        "updates": [{"package":"requests","current":"2.0","latest":"2.1","bump":"patch"}]
      }],
      "summary": {"updates_total":1,"files_with_changes":1,"warnings":0}
    }"#;
    let security_report = r#"{"fixes": [], "summary": {"vulnerabilities": 0}}"#;
    fixture.run_publish_with_security_report(true, "new", false, report, security_report);

    let presentation = fixture.presentation();
    assert_eq!(presentation["counts"]["security_fixes"], 0);
    assert_eq!(
        presentation["title"],
        "chore(deps): refresh requests to 2.1"
    );

    let body = fixture.body();
    assert!(!body.contains("Security fixes"));
    let summary = fixture.summary();
    assert!(!summary.contains("Security fixes"));
}

/// A `lru`-under-`ratatui-core`-style manifest block (see
/// `classify_manifest_blocked_precise` in `src/fix/apply.rs`) makes `upd
/// audit --fix-audit --apply` exit 6, the same "vulnerabilities found, not
/// fully resolved" code plain `audit` already uses - never 2. The "Apply
/// available security fixes" step's own `case "$audit_exit" in 0|6) ;; ...`
/// already tolerated 6 before this fix; what was missing was upd itself
/// ever returning it instead of 2 for a manifest-blocked floor. Runs the
/// step's real script (not upd) against a stub `upd` that reproduces the
/// fixed exit code and a mixed applied/blocked report, and proves the step
/// itself exits 0 (the job continues) with `advisories-fixed` counting only
/// the fix that actually applied.
#[test]
fn apply_security_fixes_step_continues_on_a_blocked_fix() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir(&bin_dir).unwrap();
    let report_path = tmp.path().join("upd-security-report.json");
    let output_path = tmp.path().join("github-output");
    fs::write(&output_path, "").unwrap();

    write_executable(
        &bin_dir.join("upd"),
        r#"#!/usr/bin/env bash
set -euo pipefail
cat <<'EOF'
{"vulnerabilities":[
  {"package":"cratea","ecosystem":"crates.io","version":"1.0.0","id":"GHSA-aaaa"},
  {"package":"cratea","ecosystem":"crates.io","version":"1.0.0","id":"GHSA-bbbb"},
  {"package":"crateb","ecosystem":"crates.io","version":"1.0.0","id":"GHSA-cccc"}
],"fixes":[
  {"package":"cratea","ecosystem":"crates.io","from_version":"1.0.0","to_version":"1.1.0","path":"Cargo.lock","status":"applied"},
  {"package":"crateb","ecosystem":"crates.io","from_version":"1.0.0","to_version":"1.1.0","path":"Cargo.lock","status":"blocked","error":"pinner-core requires crateb ^1.0"}
],"summary":{"vulnerabilities":3,"errors":0}}
EOF
exit 6
"#,
    );

    let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap());
    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Apply available security fixes"))
        .current_dir(tmp.path())
        .env("GITHUB_TOKEN", "test-token")
        .env("LOCK", "false")
        .env("LANGS", "")
        .env("PATHS", ".")
        .env("REPORT", &report_path)
        .env("GITHUB_OUTPUT", &output_path)
        .env("PATH", path)
        .output()
        .expect("security-fix step starts");

    assert!(
        output.status.success(),
        "a manifest-blocked advisory must not fail the job\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&output_path).unwrap(),
        "advisories-fixed=2\n",
        "only the advisories of the applied fix count; the blocked one is not counted as fixed"
    );
}

/// The control for the test above: a genuine tool failure (not a manifest
/// block) must still fail the job, so tolerating exit 6 never widens into
/// tolerating every failure.
#[test]
fn apply_security_fixes_step_still_fails_on_a_genuine_error() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir(&bin_dir).unwrap();
    let report_path = tmp.path().join("upd-security-report.json");
    let output_path = tmp.path().join("github-output");
    fs::write(&output_path, "").unwrap();

    write_executable(
        &bin_dir.join("upd"),
        r#"#!/usr/bin/env bash
set -euo pipefail
cat <<'EOF'
{"fixes":[],"summary":{"vulnerabilities":1,"errors":1}}
EOF
exit 2
"#,
    );

    let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap());
    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Apply available security fixes"))
        .current_dir(tmp.path())
        .env("GITHUB_TOKEN", "test-token")
        .env("LOCK", "false")
        .env("LANGS", "")
        .env("PATHS", ".")
        .env("REPORT", &report_path)
        .env("GITHUB_OUTPUT", &output_path)
        .env("PATH", path)
        .output()
        .expect("security-fix step starts");

    assert_eq!(
        output.status.code(),
        Some(2),
        "a genuine tool error must still fail the job\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Runs the "Apply available security fixes" step's real script with the
/// workflow's `lock` input set to `lock`, against a stub `upd` that records
/// its arguments, prints `report` and exits 6. Returns the arguments upd was
/// given, one per line, and the step's `GITHUB_OUTPUT`.
fn run_security_step(lock: bool, report: &str) -> (String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir(&bin_dir).unwrap();
    let args_path = tmp.path().join("upd-args");
    let stub_report = tmp.path().join("stub-report.json");
    fs::write(&stub_report, report).unwrap();
    let output_path = tmp.path().join("github-output");
    fs::write(&output_path, "").unwrap();
    write_executable(
        &bin_dir.join("upd"),
        &format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > '{}'\ncat '{}'\nexit 6\n",
            args_path.display(),
            stub_report.display()
        ),
    );

    let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap());
    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Apply available security fixes"))
        .current_dir(tmp.path())
        .env("GITHUB_TOKEN", "test-token")
        .env("LOCK", lock.to_string())
        .env("LANGS", "")
        .env("PATHS", ".")
        .env("REPORT", tmp.path().join("upd-security-report.json"))
        .env("GITHUB_OUTPUT", &output_path)
        .env("PATH", path)
        .output()
        .expect("security-fix step starts");
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (
        fs::read_to_string(&args_path).unwrap(),
        fs::read_to_string(&output_path).unwrap(),
    )
}

/// `upd audit --fix-audit --apply` regenerates lockfiles unless told not to,
/// so with `lock: false` the step must pass `--no-lock`: a runner without the
/// ecosystem tools would otherwise fail, and one with them would commit
/// lockfiles the caller asked upd to leave alone.
#[test]
fn apply_security_fixes_step_follows_the_lock_input() {
    let report = r#"{"vulnerabilities":[],"fixes":[],"summary":{"vulnerabilities":0,"errors":0}}"#;
    let (args, _) = run_security_step(false, report);
    let args: Vec<&str> = args.lines().collect();
    assert!(args.contains(&"--no-lock"), "{args:?}");
    assert!(!args.contains(&"--lock"), "{args:?}");

    let (args, _) = run_security_step(true, report);
    let args: Vec<&str> = args.lines().collect();
    assert!(args.contains(&"--lock"), "{args:?}");
    assert!(!args.contains(&"--no-lock"), "{args:?}");
}

/// A manifest that already requires the fix resolves its advisory only when
/// the lockfile is regenerated; without that the lockfile still records the
/// vulnerable release. A fix that wrote the manifest and awaits the relock
/// counts either way.
#[test]
fn apply_security_fixes_step_counts_advisories_by_the_lock_input() {
    let report = r#"{"vulnerabilities":[
      {"package":"lodash","ecosystem":"npm","version":"4.17.20","id":"GHSA-lodash"},
      {"package":"minimist","ecosystem":"npm","version":"1.2.5","id":"GHSA-minimist"}
    ],"fixes":[
      {"package":"lodash","ecosystem":"npm","from_version":"4.17.20","to_version":"4.17.21","path":"package.json","status":"pending_relock"},
      {"package":"minimist","ecosystem":"npm","from_version":"1.2.5","to_version":"1.2.6","path":"package.json","status":"already_satisfied"}
    ],"summary":{"vulnerabilities":2,"errors":0}}"#;
    assert_eq!(run_security_step(false, report).1, "advisories-fixed=1\n");
    assert_eq!(run_security_step(true, report).1, "advisories-fixed=2\n");
}

/// One advisory can name several packages. It is resolved only when every
/// package it names is, so an advisory a blocked fix leaves open on one
/// package is not counted for the package that was fixed, in the step output
/// and in the PR alike.
#[test]
fn an_advisory_still_open_on_another_package_is_not_counted_as_resolved() {
    let security_report = r#"{"vulnerabilities":[
      {"package":"a","ecosystem":"npm","version":"1.0.0","id":"GHSA-SHARED"},
      {"package":"a","ecosystem":"npm","version":"1.0.0","id":"GHSA-A"},
      {"package":"b","ecosystem":"npm","version":"1.0.0","id":"GHSA-SHARED"}
    ],"fixes":[
      {"package":"a","ecosystem":"npm","from_version":"1.0.0","to_version":"1.0.1","path":"package.json","status":"applied"},
      {"package":"b","ecosystem":"npm","from_version":"1.0.0","to_version":"2.0.0","path":"package.json","status":"blocked","error":"c requires b ^1"}
    ],"summary":{"vulnerabilities":3,"errors":0}}"#;
    assert_eq!(
        run_security_step(true, security_report).1,
        "advisories-fixed=1\n"
    );

    let fixture = Fixture::new();
    let report = r#"{"files":[],"summary":{"updates_total":0,"files_with_changes":0,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#;
    fixture.run_publish_with_security_report_and_lock(true, report, security_report);
    let presentation = fixture.presentation();
    assert_eq!(
        presentation["security_advisories_fixed"], 1,
        "{presentation}"
    );
}

/// The PR names the advisories its fixes resolve, never every advisory the
/// audit found: one no release resolves, one a blocked fix leaves open, and
/// one of a package fixed in one file but blocked in another are not
/// resolved. With lockfile regeneration on, a manifest that already requires
/// the fix resolves its advisory through the relock.
#[test]
fn github_presentation_counts_only_the_advisories_its_fixes_resolve() {
    let fixture = Fixture::new();
    let report = r#"{"files":[],"summary":{"updates_total":0,"files_with_changes":0,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#;
    let security_report = r#"{
      "vulnerabilities": [
        {"package":"rustls","ecosystem":"crates.io","version":"0.23.43","id":"RUSTSEC-A"},
        {"package":"rustls","ecosystem":"crates.io","version":"0.23.43","id":"GHSA-A"},
        {"package":"minimist","ecosystem":"npm","version":"1.2.5","id":"GHSA-minimist"},
        {"package":"lru","ecosystem":"crates.io","version":"0.12.0","id":"RUSTSEC-LRU"},
        {"package":"idna","ecosystem":"crates.io","version":"0.5.0","id":"RUSTSEC-IDNA"},
        {"package":"time","ecosystem":"crates.io","version":"0.3.0","id":"RUSTSEC-TIME"}
      ],
      "fixes": [
        {"package":"rustls","ecosystem":"crates.io","from_version":"0.23.43","to_version":"0.23.45","path":"Cargo.lock","status":"applied"},
        {"package":"minimist","ecosystem":"npm","from_version":"1.2.5","to_version":"1.2.6","path":"package.json","status":"already_satisfied"},
        {"package":"lru","ecosystem":"crates.io","from_version":"0.12.0","to_version":"0.16.0","path":"Cargo.lock","status":"blocked","error":"ratatui-core requires lru ^0.12"},
        {"package":"idna","ecosystem":"crates.io","from_version":"0.5.0","path":"Cargo.lock","status":"unfixable","error":"no published release resolves RUSTSEC-IDNA"},
        {"package":"time","ecosystem":"crates.io","from_version":"0.3.0","to_version":"0.3.5","path":"a/Cargo.lock","status":"applied"},
        {"package":"time","ecosystem":"crates.io","from_version":"0.3.0","to_version":"0.3.5","path":"b/Cargo.lock","status":"blocked","error":"pinner requires time =0.3.0"}
      ],
      "summary": {"vulnerabilities": 6}
    }"#;
    fixture.run_publish_with_security_report_and_lock(true, report, security_report);

    let presentation = fixture.presentation();
    assert_eq!(
        presentation["security_advisories_fixed"], 3,
        "{presentation}"
    );
    let body = fixture.body();
    assert!(body.contains("Resolved 3 OSV advisory records;"), "{body}");
    assert!(
        fixture
            .summary()
            .contains("_Resolved 3 OSV advisory records;"),
        "{}",
        fixture.summary()
    );
}

/// With lockfile regeneration off, a fix that wrote the manifest is listed
/// and awaits the caller's relock. A fix that needs the lockfile regenerated
/// (skipped), a manifest that already requires the fix over a lockfile still
/// at the vulnerable release (already_satisfied), and an advisory no release
/// resolves (unfixable) leave the dependency vulnerable, so each is listed as
/// left open rather than dropped, without counting as a blocked update.
#[test]
fn github_presentation_without_lock_lists_the_advisories_it_leaves_open() {
    let fixture = Fixture::new();
    let report = r#"{"files":[],"summary":{"updates_total":0,"files_with_changes":0,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#;
    let security_report = r#"{
      "vulnerabilities": [
        {"package":"lodash","ecosystem":"npm","version":"4.17.20","id":"GHSA-lodash"},
        {"package":"minimist","ecosystem":"npm","version":"1.2.5","id":"GHSA-minimist"},
        {"package":"rustls","ecosystem":"crates.io","version":"0.23.43","id":"RUSTSEC-A"},
        {"package":"idna","ecosystem":"crates.io","version":"0.5.0","id":"RUSTSEC-IDNA"}
      ],
      "fixes": [
        {"package":"lodash","ecosystem":"npm","from_version":"4.17.20","to_version":"4.17.21","path":"package.json","status":"pending_relock"},
        {"package":"minimist","ecosystem":"npm","from_version":"1.2.5","to_version":"1.2.6","path":"package.json","status":"already_satisfied"},
        {"package":"rustls","ecosystem":"crates.io","from_version":"0.23.43","to_version":"0.23.45","path":"Cargo.lock","status":"skipped","error":"regenerate Cargo.lock to apply this fix"},
        {"package":"idna","ecosystem":"crates.io","from_version":"0.5.0","path":"Cargo.lock","status":"unfixable","error":"no published release resolves RUSTSEC-IDNA"}
      ],
      "summary": {"vulnerabilities": 4}
    }"#;
    fixture.run_publish_with_security_report_and_lock(false, report, security_report);

    let presentation = fixture.presentation();
    assert_eq!(
        presentation["counts"]["security_fixes"], 1,
        "{presentation}"
    );
    assert_eq!(presentation["security_fixes"][0]["package"], "lodash");
    assert_eq!(presentation["security_advisories_fixed"], 1);
    assert_eq!(presentation["counts"]["blocked"], 0);
    assert_eq!(presentation["counts"]["security_open"], 3);
    let open = presentation["security_open"].as_array().unwrap();
    let packages: Vec<&str> = open
        .iter()
        .map(|row| row["package"].as_str().unwrap())
        .collect();
    assert_eq!(packages, ["idna", "minimist", "rustls"]);
    assert_eq!(
        open[0]["reason"],
        "no published release resolves RUSTSEC-IDNA"
    );
    assert_eq!(
        open[1]["reason"],
        "the manifest already requires the fix, but the lockfile still records the vulnerable release until it is regenerated"
    );
    assert_eq!(open[2]["reason"], "regenerate Cargo.lock to apply this fix");

    let summary = fixture.summary();
    assert!(
        summary.contains("### Security advisories left open (3)"),
        "{summary}"
    );
    assert!(summary.contains("<code>minimist</code>"), "{summary}");
    assert!(
        summary.contains("3 vulnerable dependencies left unfixed."),
        "{summary}"
    );
    let body = fixture.body();
    assert!(
        body.contains("**Needs attention:** 3 vulnerable dependencies were left unfixed."),
        "{body}"
    );
}

/// When the security step changes nothing and only leaves advisories open,
/// the run is not reported as clean.
#[test]
fn github_presentation_reports_open_advisories_when_nothing_changed() {
    let fixture = Fixture::new();
    let report = r#"{"files":[],"summary":{"updates_total":0,"files_with_changes":0,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#;
    let security_report = r#"{
      "vulnerabilities": [{"package":"idna","ecosystem":"crates.io","version":"0.5.0","id":"RUSTSEC-IDNA"}],
      "fixes": [{"package":"idna","ecosystem":"crates.io","from_version":"0.5.0","path":"Cargo.lock","status":"unfixable","error":"no published release resolves RUSTSEC-IDNA"}],
      "summary": {"vulnerabilities": 1}
    }"#;
    fixture.run_publish_with_security_report(false, "", false, report, security_report);

    let presentation = fixture.presentation();
    assert_eq!(presentation["state"], "blocked_no_change", "{presentation}");
    let summary = fixture.summary();
    assert!(
        summary.contains("**Needs attention.** No proposal was created; 1 vulnerable dependency was left unfixed."),
        "{summary}"
    );
}

/// End-to-end: a blocked security fix flows from the security report all the
/// way through the shared presentation into both publish surfaces. The step
/// summary carries the per-package detail (same table ordinary blocked
/// updates use); the PR body carries the aggregate "needs attention" count,
/// consistent with how an ordinary blocked update already surfaces there.
#[test]
fn github_presentation_surfaces_a_blocked_security_fix() {
    let fixture = Fixture::new();
    let report = r#"{"files":[],"summary":{"updates_total":0,"files_with_changes":0,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#;
    let security_report = r#"{
      "fixes": [
        {"package":"cratea","from_version":"1.0.0","to_version":"1.1.0","path":"Cargo.lock","status":"applied"},
        {"package":"crateb","from_version":"1.0.0","to_version":"1.0.0","path":"Cargo.lock","status":"blocked","error":"pinner-core requires crateb ^1.0"}
      ],
      "summary": {"vulnerabilities": 2}
    }"#;
    fixture.run_publish_with_security_report(true, "new", false, report, security_report);

    let presentation = fixture.presentation();
    assert_eq!(presentation["counts"]["security_fixes"], 1);
    assert_eq!(presentation["counts"]["blocked"], 1);
    let blocked = presentation["blocked"].as_array().unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0]["package"], "crateb");
    assert_eq!(blocked[0]["reason"], "pinner-core requires crateb ^1.0");
    assert_eq!(blocked[0]["path"], "Cargo.lock");

    let summary = fixture.summary();
    assert!(summary.contains("### Could not update safely (1)"));
    assert!(summary.contains("<code>crateb</code>"));
    assert!(summary.contains("pinner-core requires crateb ^1.0"));

    let body = fixture.body();
    assert!(
        body.contains("**Needs attention:** 1 dependency could not be changed safely."),
        "{body}"
    );
}

/// `fail-on-blocked` must fail the job on a blocked SECURITY fix too, not
/// only on an ordinary blocked update: the gate reads `.counts.blocked` from
/// the merged presentation (which `blocked_rows` now unions from both
/// sources), not `.summary.skipped` from the plain update report alone.
#[test]
fn publish_summary_step_honors_fail_on_blocked_for_a_blocked_security_fix() {
    let tmp = tempfile::tempdir().unwrap();
    let presentation_path = tmp.path().join("upd-presentation.json");
    let report_path = tmp.path().join("upd-report.json");
    let summary_path = tmp.path().join("github-summary");
    fs::write(&report_path, "{}").unwrap();
    fs::write(&summary_path, "").unwrap();
    let presentation = r#"{
      "state": "ready", "changed": true, "updates": [], "annotations": [],
      "normalized": [], "policy_holds": [],
      "blocked": [{"package":"crateb","current":"1.0.0","reason":"pinner-core requires crateb ^1.0","path":"Cargo.lock"}],
      "security_fixes": [], "security_advisories_fixed": 0, "changed_paths": [],
      "counts": {"updates":0,"updates_major":0,"updates_minor":0,"updates_patch":0,"updates_revision":0,
        "updates_review_worthy":0,"updates_quiet":0,"annotations":0,"normalized":0,"files_changed":1,
        "policy_holds":0,"blocked":1,"security_fixes":0,"warnings":0,"not_examined":0},
      "policy": {"min_age":"7d","max_bump":"minor","lockfile_regeneration":false},
      "validation": {"repository_command_configured": true, "proposal_integrity_passed": true},
      "auto_merge_requested": false
    }"#;
    fs::write(&presentation_path, presentation).unwrap();

    let run = |fail_on_blocked: &str| {
        isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Publish dependency summary"))
            .current_dir(tmp.path())
            .env(
                "ARTIFACT_URL",
                "https://github.example.test/rvben/yamldap/actions/runs/4242/artifacts/73",
            )
            .env("FAIL_ON_BLOCKED", fail_on_blocked)
            .env("GITHUB_STEP_SUMMARY", &summary_path)
            .env("PRESENTATION", &presentation_path)
            .env("REPORT", &report_path)
            .output()
            .expect("summary step starts")
    };

    let blocking = run("true");
    assert_eq!(
        blocking.status.code(),
        Some(1),
        "fail-on-blocked must fail the job when a security fix is blocked\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&blocking.stdout),
        String::from_utf8_lossy(&blocking.stderr)
    );

    let allowing = run("false");
    assert!(
        allowing.status.success(),
        "fail-on-blocked defaults to surfacing, not failing\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&allowing.stdout),
        String::from_utf8_lossy(&allowing.stderr)
    );
}

/// A blocked `rvben/upd` self-pin means upd could not verify or update its
/// own pinned reference in this repository's workflows, which silently
/// leaves CI running an unintended upd version. It must not read as just
/// another row in the general "Could not update safely" table: the summary
/// carries a standalone `[!WARNING]` alert naming the pin and the reason.
/// The negative control proves the alert is specific to `rvben/upd`, not to
/// "any blocked entry" - an unrelated blocked package gets the ordinary
/// table only.
#[test]
fn publish_summary_step_alerts_prominently_on_a_blocked_self_pin() {
    fn run_summary(blocked_json: &str) -> String {
        run_summary_with_archive(
            blocked_json,
            "https://github.example.test/rvben/upd/actions/runs/4242/artifacts/73",
        )
    }

    fn run_summary_with_archive(blocked_json: &str, artifact_url: &str) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let presentation_path = tmp.path().join("upd-presentation.json");
        let report_path = tmp.path().join("upd-report.json");
        let summary_path = tmp.path().join("github-summary");
        fs::write(&report_path, "{}").unwrap();
        fs::write(&summary_path, "").unwrap();
        let presentation = format!(
            r#"{{
              "state": "blocked_no_change", "changed": false, "updates": [], "annotations": [],
              "normalized": [], "policy_holds": [],
              "blocked": [{blocked_json}],
              "security_fixes": [], "security_advisories_fixed": 0, "changed_paths": [],
              "counts": {{"updates":0,"updates_major":0,"updates_minor":0,"updates_patch":0,"updates_revision":0,
                "updates_review_worthy":0,"updates_quiet":0,"annotations":0,"normalized":0,"files_changed":0,
                "policy_holds":0,"blocked":1,"security_fixes":0,"warnings":0,"not_examined":0}},
              "policy": {{"min_age":"7d","max_bump":"minor","lockfile_regeneration":false}},
              "validation": {{"repository_command_configured": true, "proposal_integrity_passed": true}},
              "auto_merge_requested": false
            }}"#
        );
        fs::write(&presentation_path, presentation).unwrap();

        let output = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Publish dependency summary"))
            .current_dir(tmp.path())
            .env("ARTIFACT_URL", artifact_url)
            .env("FAIL_ON_BLOCKED", "false")
            .env("GITHUB_STEP_SUMMARY", &summary_path)
            .env("PRESENTATION", &presentation_path)
            .env("REPORT", &report_path)
            .output()
            .expect("summary step starts");
        assert!(
            output.status.success(),
            "summary step failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        fs::read_to_string(&summary_path).unwrap()
    }

    let self_pin_summary = run_summary(
        r#"{"package":"rvben/upd","current":"v0.14.2",
            "reason":"self-pin-checksum-unavailable",
            "path":".github/workflows/dependency-health.yml"}"#,
    );
    assert!(
        self_pin_summary.contains("[!WARNING]"),
        "a blocked rvben/upd self-pin must raise a standalone warning alert\n{self_pin_summary}"
    );
    assert!(self_pin_summary.contains("<code>rvben/upd</code>"));
    assert!(self_pin_summary.contains("self-pin-checksum-unavailable"));
    assert!(self_pin_summary.contains("### Could not update safely (1)"));
    let alert_at = self_pin_summary.find("[!WARNING]").unwrap();
    let table_at = self_pin_summary
        .find("### Could not update safely")
        .unwrap();
    assert!(
        alert_at < table_at,
        "the self-pin alert must appear before the general blocked table, not only inside it"
    );

    let unrelated_summary = run_summary(
        r#"{"package":"some-other/action","current":"1.0.0",
            "reason":"floating-major-tag",
            "path":".github/workflows/ci.yml"}"#,
    );
    assert!(
        !unrelated_summary.contains("[!WARNING]"),
        "an unrelated blocked package must not raise the self-pin alert\n{unrelated_summary}"
    );
    assert!(unrelated_summary.contains("### Could not update safely (1)"));
    assert!(unrelated_summary.contains("[Download machine-readable JSON archive](https://"));

    let without_archive = run_summary_with_archive(
        r#"{"package":"some-other/action","current":"1.0.0",
            "reason":"floating-major-tag",
            "path":".github/workflows/ci.yml"}"#,
        "",
    );
    assert!(without_archive.contains("no JSON archive was retained"));
    assert!(!without_archive.contains("Download machine-readable"));
}

#[test]
fn github_presentation_titles_mixed_and_single_normalizations() {
    let fixture = Fixture::new();
    let report = r#"{
      "files": [{
        "path": "pyproject.toml",
        "updates": [{"package":"requests","current":"2.0","latest":"2.34","bump":"minor"}],
        "normalized": [{"line":3,"package":"click","previous_spec":null,"new_spec":">=8.5.0","version":"8.5.0","pinned":false}]
      }],
      "summary": {"updates_total":1,"normalized":1,"files_with_changes":1,"warnings":0}
    }"#;
    fixture.run_publish_with_report(true, "new", false, report);
    assert_eq!(
        fixture.presentation()["title"],
        "chore(deps): prepare 2 dependency changes"
    );
    let body = fixture.body();
    assert!(body.contains("**1 minor · no patches · no majors · 1 normalized**"));
    assert!(body.contains("### Normalized specifiers"));

    let fixture = Fixture::new();
    let report = r#"{
      "files": [{
        "path": "pyproject.toml",
        "normalized": [{"line":3,"package":"click","previous_spec":">= 8","new_spec":"==8.5.0","version":"8.5.0","pinned":true}]
      }],
      "summary": {"updates_total":0,"normalized":1,"files_with_changes":1,"warnings":0}
    }"#;
    fixture.run_publish_with_report(true, "new", false, report);
    assert_eq!(
        fixture.presentation()["title"],
        "chore(deps): normalize click specifier"
    );
}

const SHARED_PRESENTATION_FIELDS: &[&str] = &[
    "schema",
    "state",
    "updates",
    "annotations",
    "normalized",
    "policy_holds",
    "blocked",
    "changed_paths",
    "counts",
    "policy",
    "validation",
    "auto_merge_requested",
];

const SHARED_COUNT_FIELDS: &[&str] = &[
    "updates",
    "updates_major",
    "updates_minor",
    "updates_patch",
    "updates_review_worthy",
    "updates_quiet",
    "annotations",
    "normalized",
    "policy_holds",
    "blocked",
];

fn gitlab_golden(case: &str, file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/gitlab-template")
        .join(case)
        .join(file);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn normal_update_presentation_contract_is_shared_across_providers() {
    for field in SHARED_PRESENTATION_FIELDS.iter().chain(SHARED_COUNT_FIELDS) {
        assert!(
            WORKFLOW.contains(&format!("{field}:")),
            "GitHub workflow is missing presentation field {field}"
        );
    }
    assert!(WORKFLOW.contains("schema: 1"));
    assert!(WORKFLOW.contains("\\($title_prefix): refresh \\(.counts.updates) dependencies"));
    assert!(
        WORKFLOW
            .contains("\\($title_prefix): normalize \\(.counts.normalized) dependency specifiers")
    );

    // The GitLab presentation is built by `upd gitlab run`; its goldens are
    // asserted byte for byte against that output, so they carry its shape.
    for (case, title) in [
        ("review-and-quiet", "chore(deps): refresh 4 dependencies"),
        (
            "normalized-only",
            "chore(deps): normalize 2 dependency specifiers",
        ),
    ] {
        let presentation: serde_json::Value =
            serde_json::from_str(&gitlab_golden(case, "presentation.json")).unwrap();
        assert_eq!(presentation["schema"], 1, "{case}");
        assert_eq!(presentation["title"], title, "{case}");
        for field in SHARED_PRESENTATION_FIELDS {
            assert!(
                presentation.get(field).is_some(),
                "GitLab presentation {case} is missing field {field}"
            );
        }
        for field in SHARED_COUNT_FIELDS {
            assert!(
                presentation["counts"].get(field).is_some(),
                "GitLab presentation {case} is missing count {field}"
            );
        }
        assert!(!gitlab_golden(case, "description.md").contains("> [!IMPORTANT]"));
    }
    assert!(WORKFLOW.contains("[View the full update report →]"));
    assert!(WORKFLOW.contains("steps.report.outputs.artifact-url"));
    assert!(WORKFLOW.contains("REPORT_URL"));
    assert!(WORKFLOW.contains("### Normalized specifiers"));
}

#[test]
fn github_presentation_prioritizes_review_worthy_updates() {
    let fixture = Fixture::new();
    let report = r#"{
      "files": [{
        "path": "dependency.txt",
        "updates": [
          {"package":"quiet-one","current":"1.0.0","latest":"1.0.1","bump":"patch"},
          {"package":"review-one","current":"1.0.0","latest":"1.1.0","bump":"minor"},
          {"package":"quiet-two","current":"2.0.0","latest":"2.0.1","bump":"patch"},
          {"package":"review-two","current":"3.0.0","latest":"4.0.0","bump":"major"}
        ],
        "capped": [{"package":"later","current":"1.0.0","available":"2.0.0"}]
      }],
      "summary": {"updates_total":4,"files_with_changes":1,"warnings":0}
    }"#;
    fixture.run_publish_with_report(true, "new", false, report);

    let presentation = fixture.presentation();
    assert_eq!(presentation["counts"]["updates_review_worthy"], 2);
    assert_eq!(presentation["counts"]["updates_quiet"], 2);
    let body = fixture.body();
    assert!(body.contains("**1 minor · 2 patches · 1 major**"));
    assert!(body.contains("1 additional update remains held by repository policy."));
    let worth = body.find("### Worth your attention").unwrap();
    let review_one = body.find("<code>review-one 1.0.0 → 1.1.0</code>").unwrap();
    let review_two = body.find("<code>review-two 3.0.0 → 4.0.0</code>").unwrap();
    assert!(worth < review_one && review_one < review_two);
    assert!(!body.contains("<code>quiet-one "));
    assert!(!body.contains("<details>"));
}

#[test]
fn github_presentation_counts_flake_input_revisions_as_review_worthy() {
    let fixture = Fixture::new();
    let report = r#"{
      "files": [{
        "path": "flake.lock",
        "updates": [
          {"package":"nixpkgs","current":"00455b0a3690","latest":"4975466d3247","bump":"revision"}
        ]
      }],
      "summary": {"updates_total":1,"updates_revision":1,"files_with_changes":1,"warnings":0}
    }"#;
    fixture.run_publish_with_report(true, "new", false, report);

    let presentation = fixture.presentation();
    assert_eq!(presentation["counts"]["updates_revision"], 1);
    assert_eq!(presentation["counts"]["updates_review_worthy"], 1);
    let body = fixture.body();
    assert!(
        body.contains("**no minor · no patches · no majors · 1 revision**"),
        "{body}"
    );
    assert!(body.contains("<code>nixpkgs 00455b0a3690 → 4975466d3247</code>"));
}

#[test]
fn workflow_installs_nix_only_for_a_repository_with_flake_inputs_to_update() {
    let install = WORKFLOW
        .find("- name: Install Nix for flake.lock inputs")
        .unwrap();
    let apply = WORKFLOW
        .find("- name: Apply policy-approved dependency updates")
        .unwrap();
    assert!(install < apply);
    assert!(WORKFLOW.contains(
        "if: (inputs.langs == '' || contains(inputs.langs, 'nix')) && hashFiles('**/flake.lock') != ''"
    ));
    assert!(WORKFLOW.contains("uses: cachix/install-nix-action@"));
}

#[test]
fn github_presentation_is_a_compact_email_safe_summary_with_an_evidence_link() {
    let fixture = Fixture::new();
    let updates = [
        ("tokio", "1.40.0", "1.53.0", "minor"),
        ("tempfile", "3.10.0", "3.27.0", "minor"),
        ("clap", "4.5.0", "4.6.0", "minor"),
        ("zeta", "1.0.200", "1.1.0", "minor"),
        ("zstd", "0.1.40", "0.2.0", "minor"),
        ("zulu", "2.5.0", "2.6.0", "minor"),
        ("anyhow", "1.0.80", "1.0.81", "patch"),
    ]
    .into_iter()
    .map(|(package, current, latest, bump)| {
        serde_json::json!({
            "package": package,
            "current": current,
            "latest": latest,
            "bump": bump,
        })
    })
    .collect::<Vec<_>>();
    let held = (0..12)
        .map(|index| {
            serde_json::json!({
                "package": format!("held-{index}"),
                "current": "1.0.0",
                "chosen": "1.0.1",
                "skipped_latest": "2.0.0",
            })
        })
        .collect::<Vec<_>>();
    let report = serde_json::json!({
        "files": [{
            "path": "dependency.txt",
            "updates": updates,
            "held_back": held,
        }],
        "summary": {
            "updates_total": 7,
            "files_with_changes": 1,
            "warnings": 0,
        },
    });

    fixture.run_publish_with_report(true, "new", false, &report.to_string());

    let body = fixture.body();
    assert!(body.contains("## 7 dependency updates are ready for review"));
    assert!(
        body.contains("`rvben/yamldap` · Prepared from the latest `main` · Auto-merge is off.")
    );
    assert!(body.contains("**6 minor · 1 patch · no majors**"));
    assert!(body.contains("12 additional updates remain held by repository policy."));
    assert!(body.contains("### Worth your attention"));
    assert!(body.contains("<code>tokio 1.40.0 → 1.53.0</code>"));
    assert!(body.contains("<code>tempfile 3.10.0 → 3.27.0</code>"));
    assert!(body.contains("<code>clap 4.5.0 → 4.6.0</code>"));
    assert!(body.contains("and 3 more review-worthy updates"));
    assert!(body.contains(
        "**Validation passed.** Repository checks and proposal-integrity verification completed successfully."
    ));
    assert!(body.contains(
        "[View the full update report →](https://github.example.test/rvben/yamldap/actions/runs/4242)"
    ));
    assert!(!body.contains("| Dependency |"));
    assert!(!body.contains("<details>"));

    let summary = fixture.summary();
    assert!(summary.contains("## upd dependency report"));
    assert!(summary.contains("### Applied updates (7)"));
    assert!(summary.contains("<code>tokio</code>"));
    assert!(summary.contains("<code>anyhow</code>"));
    assert!(summary.contains("### Held by repository policy (12)"));
    assert!(summary.contains("<code>held-11</code>"));
    assert!(summary.contains("### Validation"));
    assert!(summary.contains("Repository validation passed"));
    assert!(summary.contains(
        "[Download machine-readable JSON archive](https://github.example.test/rvben/yamldap/actions/runs/4242/artifacts/73)"
    ));
}

#[test]
fn workflow_defaults_to_the_hosted_broker_and_allows_a_pat_override() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("output");
    let script = workflow_script("Select a check-triggering publishing credential");

    let configured = isolated::command("bash")
        .arg("-c")
        .arg(&script)
        .env("BASE_SHA", "unused")
        .env("CHANGED", "false")
        .env("HAS_PAT", "false")
        .env("GITHUB_OUTPUT", &output)
        .output()
        .unwrap();
    assert!(configured.status.success());
    assert!(
        fs::read_to_string(&output)
            .unwrap()
            .contains("use-broker=true")
    );

    let pat_output = temp.path().join("pat-output");
    let pat_configured = isolated::command("bash")
        .arg("-c")
        .arg(&script)
        .env("BASE_SHA", "unused")
        .env("CHANGED", "false")
        .env("HAS_PAT", "true")
        .env("GITHUB_OUTPUT", &pat_output)
        .output()
        .unwrap();
    assert!(pat_configured.status.success());
    assert!(
        fs::read_to_string(pat_output)
            .unwrap()
            .contains("use-broker=false")
    );
}

#[test]
fn workflow_requests_and_masks_a_scoped_broker_token() {
    let temp = tempfile::tempdir().unwrap();
    let fake_bin = temp.path().join("bin");
    let runner_temp = temp.path().join("runner");
    fs::create_dir(&fake_bin).unwrap();
    fs::create_dir(&runner_temp).unwrap();
    write_executable(
        &fake_bin.join("curl"),
        r#"#!/usr/bin/env bash
set -euo pipefail
output=""
request=""
url=""
while [[ "$#" -gt 0 ]]; do
  case "$1" in
    --output) output="$2"; shift 2 ;;
    --data-binary) request="${2#@}"; shift 2 ;;
    --header|--data-urlencode|--request|--write-out) shift 2 ;;
    --silent|--show-error|--fail|--get) shift ;;
    *) url="$1"; shift ;;
  esac
done
if [[ "$url" == https://oidc.example.test/* ]]; then
  printf '%s\n' '{"value":"signed-oidc-secret"}' > "$output"
else
  cp "$request" "$BROKER_CAPTURE"
  printf '%s\n' '{"token":"installation-secret","expires_at":"2026-08-29T12:00:00Z"}' > "$output"
  printf '200'
fi
"#,
    );
    let output = temp.path().join("github-output");
    let capture = temp.path().join("broker-request");
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let result = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Request publication token"))
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "oidc-request-secret")
        .env(
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            "https://oidc.example.test/token?request=1",
        )
        .env("BROKER_AUDIENCE", "upd-token-broker")
        .env("BROKER_CAPTURE", &capture)
        .env("BROKER_URL", "https://broker.example.test/v1/token")
        .env("GITHUB_OUTPUT", &output)
        .env("PATH", path)
        .env("RUNNER_TEMP", &runner_temp)
        .env("WORKFLOW_FILES_CHANGED", "true")
        .output()
        .unwrap();

    assert!(
        result.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("::add-mask::signed-oidc-secret"));
    assert!(stdout.contains("::add-mask::installation-secret"));
    assert_eq!(
        fs::read_to_string(output).unwrap(),
        "token=installation-secret\n"
    );
    let request: serde_json::Value = serde_json::from_slice(&fs::read(capture).unwrap()).unwrap();
    assert_eq!(request["oidc_token"], "signed-oidc-secret");
    assert_eq!(request["permissions"]["contents"], "write");
    assert_eq!(request["permissions"]["pull_requests"], "write");
    assert_eq!(request["permissions"]["workflows"], "write");
}

#[test]
fn workflow_change_detection_limits_workflow_permission_to_workflow_proposals() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init"]);
    git(&repo, &["config", "user.name", "Test User"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    fs::write(repo.join("dependency.txt"), "old\n").unwrap();
    git(&repo, &["add", "dependency.txt"]);
    git(&repo, &["commit", "-m", "test: base"]);
    let base = String::from_utf8(git(&repo, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_string();
    fs::write(repo.join("dependency.txt"), "new\n").unwrap();
    git(&repo, &["add", "dependency.txt"]);
    git(&repo, &["commit", "-m", "test: ordinary proposal"]);
    let ordinary_output = temp.path().join("ordinary-output");
    let ordinary = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script(
            "Select a check-triggering publishing credential",
        ))
        .current_dir(&repo)
        .env("BASE_SHA", &base)
        .env("CHANGED", "true")
        .env("HAS_BROKER", "true")
        .env("HAS_PAT", "false")
        .env("GITHUB_OUTPUT", &ordinary_output)
        .env("GITHUB_STEP_SUMMARY", temp.path().join("ordinary-summary"))
        .output()
        .unwrap();
    assert!(ordinary.status.success());
    assert!(
        fs::read_to_string(ordinary_output)
            .unwrap()
            .contains("workflow-files-changed=false")
    );
    let workflow_base = String::from_utf8(git(&repo, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_string();
    fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    fs::write(repo.join(".github/workflows/check.yml"), "name: Check\n").unwrap();
    git(&repo, &["add", ".github/workflows/check.yml"]);
    git(&repo, &["commit", "-m", "test: workflow proposal"]);

    let output = temp.path().join("output");
    let summary = temp.path().join("summary");
    let result = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script(
            "Select a check-triggering publishing credential",
        ))
        .current_dir(&repo)
        .env("BASE_SHA", workflow_base)
        .env("CHANGED", "true")
        .env("HAS_BROKER", "true")
        .env("HAS_PAT", "false")
        .env("GITHUB_OUTPUT", &output)
        .env("GITHUB_STEP_SUMMARY", &summary)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(
        fs::read_to_string(output)
            .unwrap()
            .contains("workflow-files-changed=true")
    );
}

#[test]
fn validated_proposal_crosses_the_job_boundary_as_one_commit() {
    let fixture = Fixture::new();
    let base = String::from_utf8(git(&fixture.checkout, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_string();
    fs::write(fixture.checkout.join("dependency.txt"), "new\n").unwrap();
    git(&fixture.checkout, &["add", "dependency.txt"]);

    let package = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Package validated proposal"))
        .current_dir(&fixture.checkout)
        .env("BASE_SHA", &base)
        .env("COMMIT_MESSAGE", "chore(deps): test boundary")
        .env("RUNNER_TEMP", &fixture.runner_temp)
        .output()
        .unwrap();
    assert!(
        package.status.success(),
        "package failed: {}",
        String::from_utf8_lossy(&package.stderr)
    );

    git(&fixture.checkout, &["reset", "--hard", &base]);
    let restore = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Restore validated proposal"))
        .env("PROPOSAL_DIR", &fixture.runner_temp)
        .current_dir(&fixture.checkout)
        .env("BASE_SHA", &base)
        .env("BRANCH", BRANCH)
        .env("RUNNER_TEMP", &fixture.runner_temp)
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );
    assert_eq!(
        fs::read_to_string(fixture.checkout.join("dependency.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(
        String::from_utf8(git(&fixture.checkout, &["rev-parse", "HEAD^"]).stdout)
            .unwrap()
            .trim(),
        base
    );
}

#[test]
fn isolated_publisher_rejects_a_merge_commit_bundle() {
    let fixture = Fixture::new();
    let base = String::from_utf8(git(&fixture.checkout, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_string();
    git(
        &fixture.checkout,
        &["switch", "--create", "malicious-side", &base],
    );
    fs::write(
        fixture.checkout.join("injected.txt"),
        "unexpected history\n",
    )
    .unwrap();
    git(&fixture.checkout, &["add", "injected.txt"]);
    git(&fixture.checkout, &["commit", "-m", "test: second parent"]);
    git(&fixture.checkout, &["switch", "--detach", &base]);
    git(
        &fixture.checkout,
        &[
            "merge",
            "--no-ff",
            "malicious-side",
            "-m",
            "test: merge proposal",
        ],
    );

    let bundle = fixture.runner_temp.join("upd-proposal.bundle");
    let exclusion = format!("^{base}");
    git(
        &fixture.checkout,
        &[
            "bundle",
            "create",
            bundle.to_str().unwrap(),
            "HEAD",
            &exclusion,
        ],
    );
    let checksum = run(Command::new("sha256sum")
        .current_dir(&fixture.runner_temp)
        .arg("upd-proposal.bundle"));
    fs::write(
        fixture.runner_temp.join("upd-proposal.bundle.sha256"),
        checksum.stdout,
    )
    .unwrap();
    git(&fixture.checkout, &["reset", "--hard", &base]);

    let restore = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Restore validated proposal"))
        .env("PROPOSAL_DIR", &fixture.runner_temp)
        .current_dir(&fixture.checkout)
        .env("BASE_SHA", &base)
        .env("BRANCH", BRANCH)
        .env("RUNNER_TEMP", &fixture.runner_temp)
        .output()
        .unwrap();
    assert_eq!(restore.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&restore.stderr)
            .contains("not a single commit on the prepared base")
    );
    assert!(!fixture.checkout.join("injected.txt").exists());
}

#[test]
fn workflow_updates_the_branch_and_enables_sha_bound_automerge() {
    let fixture = Fixture::new();
    fixture.run_publish(true, "first", false);
    fixture.run_publish(true, "second", true);

    assert_eq!(fixture.branch_file().as_deref(), Some("second\n"));
    assert_eq!(fixture.branch_commit_count(), 1);
    let head = String::from_utf8(
        git(
            &fixture.checkout,
            &["rev-parse", &format!("refs/remotes/origin/{BRANCH}")],
        )
        .stdout,
    )
    .unwrap();
    assert!(fixture.log().contains("pr edit 7"));
    assert!(fixture.log().contains(&format!(
        "pr merge 7 --auto --squash --match-head-commit {}",
        head.trim()
    )));
}

#[test]
fn workflow_closes_an_obsolete_pr_and_lease_deletes_its_branch() {
    let fixture = Fixture::new();
    fixture.run_publish(true, "new", false);
    fixture.run_publish(false, "unused", false);

    assert_eq!(fixture.branch_file(), None);
    assert!(fixture.log().contains("pr close 7 --comment"));
    assert_eq!(fixture.presentation()["state"], "clean");
}

#[test]
fn credential_less_cleanup_preserves_the_existing_pr_and_branch() {
    let fixture = Fixture::new();
    fixture.run_publish(true, "new", false);
    let clean_report = r#"{"files":[],"summary":{"updates_total":0,"files_with_changes":0,"held_back":0,"capped":0,"skipped":0,"warnings":0}}"#;
    fixture.run_publish_with_report_validation_and_credential(
        false,
        "unused",
        false,
        clean_report,
        true,
        false,
    );

    assert_eq!(fixture.branch_file().as_deref(), Some("new\n"));
    assert!(!fixture.log().contains("pr close 7"));
}

#[test]
fn workflow_defaults_are_reproducible_and_safe() {
    assert!(!WORKFLOW.contains("  workflow_dispatch:"));
    assert!(
        WORKFLOW.contains("https://raw.githubusercontent.com/rvben/upd/main/release-pins.json")
    );
    assert!(WORKFLOW.contains(".assets[$target].name"));
    assert!(WORKFLOW.contains(".assets[$target].sha256"));
    assert!(WORKFLOW.contains("manifest_asset\" != \"$expected_asset"));
    assert!(WORKFLOW.contains("--retry 3 --retry-all-errors"));
    // release_pins.rs checks that every external action uses a full commit SHA.
    // Check the required actions here without freezing their dependency versions.
    assert!(WORKFLOW.contains("uses: actions/checkout@"));
    assert!(WORKFLOW.contains("uses: actions/upload-artifact@"));
    assert!(WORKFLOW.contains("uses: actions/download-artifact@"));
    assert!(WORKFLOW.contains("--force-with-lease="));
    assert!(WORKFLOW.contains("persist-credentials: false"));
    assert!(WORKFLOW.contains("GIT_ASKPASS=\"$askpass\""));
    assert!(!WORKFLOW.contains("http.extraheader"));
    assert!(!WORKFLOW.contains("AUTHORIZATION: basic"));
    assert!(WORKFLOW.contains("  publish:\n    needs: update"));
    assert!(WORKFLOW.contains("never executes checked-out repository code"));
    assert!(WORKFLOW.contains("GITHUB_TOKEN: ${{ github.token }}"));
    assert!(WORKFLOW.contains("packages: read"));
    assert!(WORKFLOW.contains(r#"{workflows: "write"}"#));
    assert!(WORKFLOW.contains("ACTIONS_ID_TOKEN_REQUEST_TOKEN"));
    assert!(WORKFLOW.contains(
        "UPD_HOSTED_BROKER_URL: https://upd-token-broker-6e5p6y25aa-ez.a.run.app/v1/token"
    ));
    assert!(WORKFLOW.contains("UPD_HOSTED_BROKER_AUDIENCE: upd-token-broker"));
    assert!(!WORKFLOW.contains("inputs.broker-url"));
    assert!(!WORKFLOW.contains("inputs.broker-audience"));
    assert!(!WORKFLOW.contains("app-private-key"));
    assert!(!WORKFLOW.contains("create-github-app-token"));
    let validation = WORKFLOW
        .find("Verify validation did not mutate the proposal")
        .unwrap();
    let publication_token = WORKFLOW.find("Request publication token").unwrap();
    assert!(validation < publication_token);
    assert!(!WORKFLOW.contains("default: latest"));
    assert!(!WORKFLOW.contains("default: v0."));
    assert!(!WORKFLOW.contains("git push --force "));
    assert!(DEPENDENCIES_WORKFLOW.contains("contents: read"));
    assert!(DEPENDENCIES_WORKFLOW.contains("packages: read"));
    assert!(DEPENDENCIES_WORKFLOW.contains("pull-requests: read"));
    assert!(DEPENDENCIES_WORKFLOW.contains("id-token: write"));
    assert!(!DEPENDENCIES_WORKFLOW.contains("contents: write"));
    assert!(!DEPENDENCIES_WORKFLOW.contains("UPD_APP_PRIVATE_KEY"));
}

#[test]
fn repository_dependency_jobs_share_the_hardened_workflow() {
    // The broker enforces release trust at token exchange. release_pins.rs
    // checks full commit pins; this contract permits dependency updates.
    assert!(
        DEPENDENCIES_WORKFLOW.contains("uses: rvben/upd/.github/workflows/dependency-health.yml@")
    );
    assert!(DEPENDENCIES_WORKFLOW.contains("langs: rust,actions"));
    assert!(DEPENDENCIES_WORKFLOW.contains("lock: true"));
    assert!(DEPENDENCIES_WORKFLOW.contains("branch: deps/upd"));
    assert!(!DEPENDENCIES_WORKFLOW.contains("broker-url:"));
    assert!(!DEPENDENCIES_WORKFLOW.contains("UPD_BROKER_URL"));
    assert!(!DEPENDENCIES_WORKFLOW.contains("git push"));
    assert!(!DEPENDENCIES_WORKFLOW.contains("upd-version:"));
}

#[test]
fn publisher_retries_transient_pr_reads_and_edits() {
    let fixture = Fixture::new();
    fs::write(fixture.state.join("fail-list-once"), "").unwrap();
    fixture.run_publish(true, "first", false);
    fs::write(fixture.state.join("fail-edit-once"), "").unwrap();
    fixture.run_publish(true, "second", false);
    assert_eq!(fixture.branch_file().as_deref(), Some("second\n"));
    assert_eq!(fixture.branch_commit_count(), 1);
    assert_eq!(
        fixture
            .log()
            .lines()
            .filter(|line| line.starts_with("pr edit "))
            .count(),
        2
    );
}

#[test]
fn publisher_reconciles_a_timed_out_create_without_creating_twice() {
    let fixture = Fixture::new();
    fs::write(fixture.state.join("create-timeout-once"), "").unwrap();
    fixture.run_publish(true, "first", false);
    assert_eq!(fixture.branch_file().as_deref(), Some("first\n"));
    assert_eq!(
        fixture
            .log()
            .lines()
            .filter(|line| line.starts_with("pr create "))
            .count(),
        1
    );
}

#[test]
fn publisher_bounds_transient_retries_and_fails_fast_on_permission_errors() {
    let script = workflow_script("Publish rolling pull request");
    let start = script.find("transient_github_error() {").unwrap();
    let end = script.find("find_open_prs() {").unwrap();
    for (message, expected_attempts) in [("HTTP 504 Gateway Timeout", 3), ("HTTP 403 Forbidden", 1)]
    {
        let temp = TempDir::new().unwrap();
        let check = format!(
            "set -euo pipefail\n{}\nfail() {{ echo attempt >> \"$RUNNER_TEMP/attempts\"; echo \"$MESSAGE\" >&2; return 7; }}\ngithub_retry fail",
            &script[start..end]
        );
        let output = isolated::command("bash")
            .args(["-c", &check])
            .env("RUNNER_TEMP", temp.path())
            .env("MESSAGE", message)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(
            fs::read_to_string(temp.path().join("attempts"))
                .unwrap()
                .lines()
                .count(),
            expected_attempts
        );
        assert_eq!(
            fs::read_dir(temp.path()).unwrap().count(),
            1,
            "temporary error files were removed"
        );
    }
}

#[test]
fn publisher_retries_a_create_that_failed_without_creating_a_pr() {
    let fixture = Fixture::new();
    fs::write(fixture.state.join("create-failure-once"), "").unwrap();
    fixture.run_publish(true, "first", false);
    assert_eq!(fixture.branch_file().as_deref(), Some("first\n"));
    assert_eq!(
        fixture
            .log()
            .lines()
            .filter(|line| line.starts_with("pr create "))
            .count(),
        2
    );
}

#[test]
fn publisher_waits_for_visibility_after_a_successful_create_without_recreating() {
    let fixture = Fixture::new();
    fs::write(fixture.state.join("visibility-lag-once"), "").unwrap();
    fixture.run_publish(true, "first", false);
    assert_eq!(
        fixture
            .log()
            .lines()
            .filter(|line| line.starts_with("pr create "))
            .count(),
        1
    );
}

#[test]
fn publisher_credentials_are_isolated_from_dependency_runners() {
    let remediation = include_str!("../.github/workflows/dependency-remediation.yml");
    for workflow in [WORKFLOW, remediation] {
        let (preamble, body) = workflow.split_once("\njobs:\n").unwrap();
        assert!(!preamble.contains("id-token: write"));
        assert!(preamble.contains("      publisher-runner:\n"));
        let publisher_input = preamble.split_once("      publisher-runner:\n").unwrap().1;
        assert!(
            publisher_input
                .split_once("      upd-version:")
                .unwrap()
                .0
                .contains("default: ubuntu-24.04")
        );
        assert!(workflow.contains("if: ${{ always() && steps.broker-token.outputs.token != '' }}"));
        assert!(workflow.contains("https://api.github.com/installation/token"));
        let mut jobs: Vec<(&str, String)> = Vec::new();
        for line in body.lines() {
            if line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':') {
                jobs.push((line.trim().trim_end_matches(':'), String::new()));
            } else if let Some((_, job)) = jobs.last_mut() {
                job.push_str(line);
                job.push('\n');
            }
        }
        assert!(jobs.iter().any(|(name, _)| *name == "publish"));
        for (name, job) in jobs {
            if name != "publish" {
                assert!(
                    !job.contains("id-token: write"),
                    "job {name} must not mint publication credentials"
                );
                continue;
            }
            let header = job.split_once("    steps:\n").unwrap().0;
            assert!(
                header
                    .lines()
                    .any(|line| line.trim() == "runs-on: ${{ inputs.publisher-runner }}"),
                "publisher routing must use only the dedicated caller input"
            );
            assert!(header.contains("id-token: write"));
            assert!(!header.contains("contents: write"));
            assert!(!header.contains("pull-requests: write"));
        }
    }
}

#[test]
fn publisher_askpass_is_removed_when_push_fails_and_control_detects_missing_trap() {
    let script = workflow_script("Publish rolling pull request");
    let start = script.find("git_push() (").unwrap();
    let end = script[start..].find("\n)\n").unwrap() + start + 2;
    let function = &script[start..end];
    for (mutated, push_status) in [(false, 0), (false, 1), (true, 1)] {
        let temp = TempDir::new().unwrap();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        write_executable(
            &bin.join("git"),
            &format!("#!/bin/sh\nexit {push_status}\n"),
        );
        let function = if mutated {
            function.replace("  trap 'rm -f \"$askpass\"' EXIT\n", "")
        } else {
            function.to_string()
        };
        let output = isolated::command("bash")
            .arg("-c")
            .arg(format!(
                "set -euo pipefail\n{function}\ngit_push origin test\n"
            ))
            .env("RUNNER_TEMP", temp.path())
            .env("GH_TOKEN", "fixture-token")
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .output()
            .unwrap();
        assert_eq!(output.status.success(), push_status == 0);
        assert_eq!(
            temp.path().join("upd-write-askpass").exists(),
            mutated,
            "cleanup control must detect a removed EXIT trap"
        );
    }
}

#[test]
fn publisher_revocation_propagates_failures_without_printing_the_token() {
    let script = workflow_script("Revoke publication token");
    let remediation = include_str!("../.github/workflows/dependency-remediation.yml");
    let cleanup = remediation
        .split_once("      - name: Revoke publication token\n")
        .unwrap()
        .1
        .split_once("        run: |\n")
        .unwrap()
        .1
        .split_once("\n  enforce:")
        .unwrap()
        .0;
    let cleanup = cleanup
        .lines()
        .map(|line| line.strip_prefix("          ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        cleanup.trim_end(),
        script.trim_end(),
        "both publisher jobs must revoke identically"
    );
    for status in [0, 22] {
        let temp = TempDir::new().unwrap();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        write_executable(
            &bin.join("curl"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$RUNNER_TEMP/request\"\ncat > \"$RUNNER_TEMP/headers\"\nexit {status}\n"
            ),
        );
        let output = isolated::command("bash")
            .arg("-c")
            .arg(&script)
            .env("GH_TOKEN", "fixture-token")
            .env("RUNNER_TEMP", temp.path())
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .output()
            .unwrap();
        assert_eq!(output.status.success(), status == 0);
        let request = fs::read_to_string(temp.path().join("request")).unwrap();
        assert!(request.contains("DELETE"));
        assert!(request.contains("https://api.github.com/installation/token"));
        assert!(!request.contains("fixture-token"));
        assert!(request.contains("@-"));
        assert!(
            fs::read_to_string(temp.path().join("headers"))
                .unwrap()
                .contains("Authorization: Bearer fixture-token")
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("fixture-token"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture-token"));
    }
}

#[test]
fn publisher_enforces_caller_paths_and_action_reference_only_workflow_changes() {
    let output = isolated::command("python3")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/test_publication_policy.py"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn publisher_rejects_a_build_selected_base_outside_the_caller_commit() {
    let script = workflow_script("Verify publication base identity");
    for (base, accepted) in [("a", true), ("b", false)] {
        let output = isolated::command("bash")
            .arg("-c")
            .arg(&script)
            .env("BASE_SHA", base)
            .env("EXPECTED_BASE_SHA", "a")
            .output()
            .unwrap();
        assert_eq!(output.status.success(), accepted);
    }
    let remediation = include_str!("../.github/workflows/dependency-remediation.yml");
    assert!(remediation.contains("EXPECTED_BASE_SHA: ${{ github.sha }}"));
    assert!(remediation.contains("if [[ \"$BASE_SHA\" != \"$EXPECTED_BASE_SHA\" ]]"));
}

#[test]
fn dependency_validation_cannot_hide_an_edit_in_the_index() {
    let fixture = Fixture::new();
    let record = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script(
            "Record proposal before repository validation",
        ))
        .current_dir(&fixture.checkout)
        .env("RUNNER_TEMP", &fixture.runner_temp)
        .output()
        .unwrap();
    assert!(record.status.success());
    fs::write(
        fixture.checkout.join("injected.txt"),
        "validation staged this\n",
    )
    .unwrap();
    git(&fixture.checkout, &["add", "injected.txt"]);
    let check = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script(
            "Verify validation did not mutate the proposal",
        ))
        .current_dir(&fixture.checkout)
        .env("RUNNER_TEMP", &fixture.runner_temp)
        .output()
        .unwrap();
    assert!(!check.status.success());
    assert!(
        String::from_utf8_lossy(&check.stderr).contains("Validation changed the proposal or index")
    );
}

#[test]
fn no_change_dependency_run_still_records_its_publication_base() {
    let fixture = Fixture::new();
    let output = fixture.runner_temp.join("base-output");
    let record = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script(
            "Rebuild rolling branch from the default branch",
        ))
        .current_dir(&fixture.checkout)
        .env("RUNNER_TEMP", &fixture.runner_temp)
        .env("GITHUB_OUTPUT", &output)
        .env("BASE_BRANCH", "main")
        .env("BRANCH", BRANCH)
        .env("READ_TOKEN", "fixture-token")
        .output()
        .unwrap();
    assert!(
        record.status.success(),
        "{}",
        String::from_utf8_lossy(&record.stderr)
    );
    assert!(fs::read_to_string(output).unwrap().contains("base-sha="));
    assert!(WORKFLOW.contains("base-sha: ${{ steps.branch.outputs.base-sha }}"));
}

#[test]
fn publisher_runs_only_for_a_proposal_or_a_rolling_branch_to_clean_up() {
    let rebuild = |fixture: &Fixture| {
        let output = fixture.runner_temp.join("rolling-output");
        let _ = fs::remove_file(&output);
        let result = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script(
                "Rebuild rolling branch from the default branch",
            ))
            .current_dir(&fixture.checkout)
            .env("RUNNER_TEMP", &fixture.runner_temp)
            .env("GITHUB_OUTPUT", &output)
            .env("BASE_BRANCH", "main")
            .env("BRANCH", BRANCH)
            .env("READ_TOKEN", "fixture-token")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        fs::read_to_string(&output).unwrap()
    };
    let fixture = Fixture::new();
    assert!(rebuild(&fixture).contains("rolling-branch-exists=false\n"));
    git(
        &fixture.checkout,
        &["push", "origin", &format!("main:refs/heads/{BRANCH}")],
    );
    assert!(rebuild(&fixture).contains("rolling-branch-exists=true\n"));

    let required = "inputs.publish && (steps.update.outputs.changed == 'true' || steps.branch.outputs.rolling-branch-exists == 'true')";
    assert!(WORKFLOW.contains(&format!("publication-required: ${{{{ {required} }}}}")));
    assert!(
        WORKFLOW.contains(&format!("continue-on-error: ${{{{ !({required}) }}}}")),
        "the report upload may fail only when no publisher downloads it"
    );
    assert!(WORKFLOW.contains(
        "  publish:\n    needs: update\n    if: inputs.publish && needs.update.outputs.publication-required == 'true'\n"
    ));
}

#[test]
fn auto_merge_requires_compatible_updates_including_the_upd_self_pin() {
    for bump in ["major", "unknown", "revision"] {
        let fixture = Fixture::new();
        let report = serde_json::json!({"files":[{"path":"dependency.txt","updates":[
            {"package":"rvben/upd","current":"v0.14.3","latest":"v0.18.0","bump":bump}
        ]}],"summary":{}});
        fixture.run_publish_with_report(true, "new", true, &report.to_string());
        assert!(
            !fixture.log().contains("--auto "),
            "{bump}: {}",
            fixture.log()
        );
        assert_eq!(fixture.presentation()["auto_merge_eligible"], false);
        assert!(fixture.body().contains("require manual review"));
        assert!(fixture.summary().contains("Auto-merge withheld"));
        assert!(fixture.log().contains("pr create"));
    }
    for bump in ["minor", "patch"] {
        let fixture = Fixture::new();
        let report = serde_json::json!({"files":[{"path":"dependency.txt","updates":[
            {"package":"example","current":"1.0.0","latest":"1.1.0","bump":bump}
        ]}],"summary":{}});
        fixture.run_publish_with_report(true, "new", true, &report.to_string());
        assert!(
            fixture
                .log()
                .contains("--auto --squash --match-head-commit")
        );
    }
}

#[test]
fn breaking_update_revokes_an_existing_auto_merge_request_before_push() {
    let fixture = Fixture::new();
    fixture.run_publish(true, "compatible", true);
    assert_eq!(
        fs::read_to_string(fixture.state.join("auto-merge"))
            .unwrap()
            .trim(),
        "true"
    );
    // Make revocation fail if it happens after the breaking proposal is pushed.
    let gh = fixture.fake_bin.join("gh");
    let script = fs::read_to_string(&gh).unwrap().replace(
        "pr:merge)\n",
        &format!("pr:merge)\n    if [[ \" $* \" == *' --disable-auto '* ]]; then test \"$(git --git-dir={} show refs/heads/{BRANCH}:dependency.txt)\" = compatible; fi\n", fixture.remote.display()),
    );
    write_executable(&gh, &script);
    fixture.run_publish_with_report(true, "breaking", true,
        r#"{"files":[{"path":"dependency.txt","updates":[{"package":"example","current":"1","latest":"2","bump":"major"}]}],"summary":{}}"#);
    assert_eq!(
        fs::read_to_string(fixture.state.join("auto-merge"))
            .unwrap()
            .trim(),
        "false"
    );
    assert_eq!(fixture.branch_file().as_deref(), Some("breaking\n"));
}

#[test]
fn security_fixes_use_a_conservative_compatibility_guard_in_both_workflows() {
    let other = include_str!("../.github/workflows/dependency-remediation.yml");
    let helper = |workflow: &str| {
        workflow
            .split_once("            def release_parts:")
            .unwrap()
            .1
            .split_once("                end;\n")
            .unwrap()
            .0
            .to_string()
    };
    assert_eq!(helper(WORKFLOW), helper(other));
    // Exercise the full presentation and publishing path, including security-only
    // changes. Unknown or missing versions/ecosystems must never disappear from
    // the all() predicate and accidentally permit auto-merge.
    for (ecosystem, from, to, eligible) in [
        ("crates.io", "0.23.43", "0.23.45", true),
        ("crates.io", "0.23.43", "0.24.0", false),
        ("npm", "1.0.0", "2.0.0", false),
        ("npm", "0.0.3", "0.0.4", false),
        ("npm", "1.0.0", "1.2.0", true),
        ("Go", "v1.2.0", "v1.3.0", true),
        ("PyPI", "0.2.0", "0.3.0", true),
        ("PyPI", "1.2.0", "2.0.0", false),
        ("PyPI", "1!1.0", "2!1.0", false),
        ("npm", "unknown", "1.2.0", false),
        ("npm", "1.2.0", "resolved lockfile floor", false),
        ("npm", "1.2.0", "1.1.0", false),
        ("unknown", "1.2.0", "1.3.0", false),
    ] {
        let fixture = Fixture::new();
        let security = serde_json::json!({"fixes":[{"package":"example","ecosystem":ecosystem,
            "from_version":from,"to_version":to,"path":"Cargo.lock","status":"applied"}],"summary":{"vulnerabilities":1}});
        fixture.run_publish_with_security_report(
            true,
            "security fix",
            true,
            r#"{"files":[],"summary":{}}"#,
            &security.to_string(),
        );
        assert_eq!(
            fixture.presentation()["auto_merge_eligible"],
            eligible,
            "{ecosystem} {from} -> {to}"
        );
        assert_eq!(
            fixture.log().contains("--auto --squash"),
            eligible,
            "{ecosystem} {from} -> {to}"
        );
    }
}
