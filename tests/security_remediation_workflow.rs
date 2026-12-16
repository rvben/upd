//! Security and lifecycle contracts for the reusable remediation workflow.

#![cfg(unix)]

mod isolated;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const WORKFLOW: &str = include_str!("../.github/workflows/dependency-remediation.yml");
const CALLER: &str = include_str!("../.github/workflows/remediate-dependencies.yml");
const UPDATE_WORKFLOW: &str = include_str!("../.github/workflows/dependency-health.yml");
const CONFIG: &str = include_str!("../.updrc.toml");
const BRANCH: &str = "security/upd";

fn workflow_script(name: &str) -> String {
    let heading = format!("      - name: {name}\n");
    let step = WORKFLOW
        .split_once(&heading)
        .unwrap_or_else(|| panic!("workflow has the {name} step"))
        .1;
    let block = step
        .split_once("        run: |\n")
        .expect("step has a literal script")
        .1;
    block
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with("          "))
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                line.strip_prefix("          ")
                    .expect("script line keeps YAML indentation")
                    .to_string()
            }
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

struct Fixture {
    _temp: TempDir,
    checkout: PathBuf,
    remote: PathBuf,
    body: PathBuf,
    state: PathBuf,
    fake_bin: PathBuf,
    output: PathBuf,
    summary: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let checkout = temp.path().join("checkout");
        let remote = temp.path().join("remote.git");
        let state = temp.path().join("gh-state");
        let fake_bin = temp.path().join("bin");
        let body = temp.path().join("body.md");
        let output = temp.path().join("github-output");
        let summary = temp.path().join("github-summary");
        fs::create_dir(&checkout).unwrap();
        fs::create_dir(&state).unwrap();
        fs::create_dir(&fake_bin).unwrap();
        fs::write(&body, "Validated security remediation.\n").unwrap();
        fs::write(
            body.parent().unwrap().join("presentation.json"),
            r#"{"auto_merge_eligible":true}"#,
        )
        .unwrap();
        fs::write(&output, "").unwrap();
        fs::write(&summary, "").unwrap();

        git(temp.path(), &["init", "--bare", remote.to_str().unwrap()]);
        git(&checkout, &["init"]);
        git(&checkout, &["config", "user.name", "Test User"]);
        git(&checkout, &["config", "user.email", "test@example.invalid"]);
        fs::write(checkout.join("Cargo.toml"), "version = \"1.0.0\"\n").unwrap();
        fs::write(checkout.join("README.md"), "trusted\n").unwrap();
        git(&checkout, &["add", "Cargo.toml", "README.md"]);
        git(&checkout, &["commit", "-m", "test: initial"]);
        git(&checkout, &["branch", "-M", "main"]);
        git(
            &checkout,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&checkout, &["push", "origin", "main"]);

        write_executable(
            &fake_bin.join("gh"),
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$GH_STATE_DIR/log"
state="$GH_STATE_DIR/pr-state"
case "${1:-}:${2:-}" in
  auth:setup-git) ;;
  pr:list)
    case "$(cat "$state" 2>/dev/null || true)" in
      open) printf '%s\n' '[{"number":7,"url":"https://github.example.test/project/pull/7"}]' ;;
      duplicate) printf '%s\n' '[{"number":7,"url":"https://github.example.test/project/pull/7"},{"number":8,"url":"https://github.example.test/project/pull/8"}]' ;;
      *) printf '%s\n' '[]' ;;
    esac
    ;;
  pr:create) printf '%s\n' open > "$state" ;;
  pr:edit) ;;
  pr:close) printf '%s\n' closed > "$state" ;;
  pr:view) cat "$GH_STATE_DIR/auto-merge" 2>/dev/null || printf '%s\n' false ;;
  pr:merge)
    if [[ " $* " == *' --disable-auto '* ]]; then
      printf '%s\n' false > "$GH_STATE_DIR/auto-merge"
    else
      printf '%s\n' true > "$GH_STATE_DIR/auto-merge"
    fi
    ;;
  *) echo "Unexpected gh invocation: $*" >&2; exit 2 ;;
esac
"#,
        );

        Self {
            _temp: temp,
            checkout,
            remote,
            body,
            state,
            fake_bin,
            output,
            summary,
        }
    }

    fn base_sha(&self) -> String {
        String::from_utf8(git(&self.checkout, &["rev-parse", "main"]).stdout)
            .unwrap()
            .trim()
            .to_string()
    }

    fn reset_to_main(&self) {
        git(&self.checkout, &["switch", "--detach", "main"]);
    }

    fn stage_change(&self, version: &str) {
        fs::write(
            self.checkout.join("Cargo.toml"),
            format!("version = \"{version}\"\n"),
        )
        .unwrap();
        git(&self.checkout, &["add", "Cargo.toml"]);
    }

    fn run_publish(&self, disposition: &str, base_sha: &str) -> Output {
        self.run_publish_with_auto_merge(disposition, base_sha, false, "squash")
    }

    fn run_publish_with_auto_merge(
        &self,
        disposition: &str,
        base_sha: &str,
        auto_merge: bool,
        merge_method: &str,
    ) -> Output {
        let path = format!(
            "{}:{}",
            self.fake_bin.display(),
            std::env::var("PATH").unwrap()
        );
        isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Publish the rolling security pull request"))
            .current_dir(&self.checkout)
            .env("BASE_BRANCH", "main")
            .env("BASE_SHA", base_sha)
            .env("BODY_FILE", &self.body)
            .env("BRANCH", BRANCH)
            .env("AUTO_MERGE", auto_merge.to_string())
            .env(
                "COMMIT_MESSAGE",
                "fix(deps): remediate vulnerable dependencies with upd",
            )
            .env("DISPOSITION", disposition)
            .env("GH_STATE_DIR", &self.state)
            .env("GH_TOKEN", "test-token")
            .env("GITHUB_OUTPUT", &self.output)
            .env("GITHUB_REPOSITORY", "owner/project")
            .env("GITHUB_STEP_SUMMARY", &self.summary)
            .env("MERGE_METHOD", merge_method)
            .env("PATH", path)
            .env(
                "PR_TITLE",
                "fix(deps): remediate vulnerable dependencies with upd",
            )
            .output()
            .expect("publish script starts")
    }

    fn branch_file(&self) -> Option<String> {
        let output = isolated::command("git")
            .arg(format!("--git-dir={}", self.remote.display()))
            .args(["show", &format!("refs/heads/{BRANCH}:Cargo.toml")])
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
}

#[test]
fn reusable_workflow_has_a_provider_neutral_least_privilege_boundary() {
    assert!(WORKFLOW.contains("workflow_call:"));
    assert!(!WORKFLOW.contains("pull_request_target:"));
    assert!(!WORKFLOW.contains("issue_comment:"));
    assert!(!WORKFLOW.contains("github.token"));
    assert!(!WORKFLOW.contains("pull-request-token"));
    assert!(WORKFLOW.contains("persist-credentials: false"));
    assert!(WORKFLOW.contains("id-token: write"));
    assert!(WORKFLOW.contains(
        "UPD_HOSTED_BROKER_URL: https://upd-token-broker-6e5p6y25aa-ez.a.run.app/v1/token"
    ));
    assert!(WORKFLOW.contains("UPD_HOSTED_BROKER_AUDIENCE: upd-token-broker"));
    assert!(!WORKFLOW.contains("inputs.broker-url"));
    assert!(!WORKFLOW.contains("inputs.broker-audience"));
    assert!(WORKFLOW.contains("ACTIONS_ID_TOKEN_REQUEST_TOKEN"));
    assert!(WORKFLOW.contains(r#"contents: "write""#));
    assert!(WORKFLOW.contains(r#"pull_requests: "write""#));
    assert!(!WORKFLOW.contains("app-private-key"));
    assert!(!WORKFLOW.contains("create-github-app-token"));
    assert!(WORKFLOW.contains("gh auth setup-git"));
    assert!(!WORKFLOW.contains("AUTHORIZATION: bearer"));

    let verify = WORKFLOW
        .find("name: Verify and stage the proposal")
        .unwrap();
    let require = WORKFLOW
        .find("name: Validate hosted broker configuration")
        .unwrap();
    let mint = WORKFLOW
        .find("name: Request a least-privilege installation token")
        .unwrap();
    let publish = WORKFLOW
        .find("name: Publish the rolling security pull request")
        .unwrap();
    assert!(verify < require && require < mint && mint < publish);
}

#[test]
fn remediation_requires_structured_results_and_a_fresh_post_fix_audit() {
    assert!(WORKFLOW.contains("audit --fix-audit --apply --lock"));
    assert!(WORKFLOW.contains(".status == \"complete\""));
    assert!(WORKFLOW.contains(".summary.errors // 0"));
    assert!(WORKFLOW.contains(".status == \"rolled_back\""));
    assert!(WORKFLOW.contains(".status == \"pending_relock\""));
    assert!(WORKFLOW.contains("name: Audit the final proposed dependency graph"));
    assert!(WORKFLOW.contains("args=(audit --no-fail --no-cache --format json)"));
    assert!(WORKFLOW.contains("git add --intent-to-add"));
    assert!(WORKFLOW.contains("git diff --binary HEAD"));
    assert!(WORKFLOW.contains("git diff --quiet HEAD"));
    assert!(WORKFLOW.contains("literal_allowed+=(\":(literal)$path\")"));
    assert!(WORKFLOW.contains("before_untracked="));
    assert!(WORKFLOW.contains("partial_changed"));
    assert!(WORKFLOW.contains("residual_no_change"));
    assert!(WORKFLOW.contains("AUTO_MERGE"));
    assert!(WORKFLOW.contains("$DISPOSITION\" == clean_changed"));
    assert!(WORKFLOW.contains("--match-head-commit \"$commit_sha\""));
    assert!(!WORKFLOW.contains("gh pr merge \"$pr_number\" --admin"));
    assert!(!WORKFLOW.contains("upload-sarif"));
}

#[test]
fn repository_caller_is_thin_scoped_and_safe_by_default() {
    // The broker enforces release trust at token exchange. release_pins.rs
    // checks full commit pins; this contract permits dependency updates.
    assert!(CALLER.contains("uses: rvben/upd/.github/workflows/dependency-remediation.yml@"));
    assert!(CALLER.contains("langs: rust"));
    assert!(CALLER.contains("allowed-paths: Cargo.toml Cargo.lock"));
    assert!(CALLER.contains("validation-command: make check"));
    assert!(CALLER.contains("default: false"));
    assert!(CONFIG.contains("[automation]"));
    assert!(CONFIG.contains("security_remediation = true"));
    assert!(!CALLER.contains("UPD_SECURITY_REMEDIATION_ENABLED"));
    assert!(CALLER.contains("id-token: write"));
    assert!(!CALLER.contains("broker-url:"));
    assert!(!CALLER.contains("UPD_BROKER_URL"));
    assert!(!CALLER.contains("UPD_APP_PRIVATE_KEY"));
    assert!(WORKFLOW.contains("group: upd-dependency-writes-${{ github.repository }}"));
    assert!(UPDATE_WORKFLOW.contains("group: upd-dependency-writes-${{ github.repository }}"));
    assert!(WORKFLOW.contains("name: Resolve repository automation policy"));
    assert!(WORKFLOW.contains(".automation.security_remediation"));
    assert!(WORKFLOW.contains("needs.generate.outputs.should-run == 'true'"));
    assert!(WORKFLOW.contains("if [[ \"$SHOULD_RUN\" == false ]]"));
}

fn run_policy(event_name: &str, config: Option<&str>) -> (Output, String) {
    let fixture = TempDir::new().unwrap();
    let bin_dir = fixture.path().join("upd-bin");
    fs::create_dir(&bin_dir).unwrap();
    let binary = bin_dir.join("upd");
    fs::copy(env!("CARGO_BIN_EXE_upd"), &binary).unwrap();
    let mut permissions = fs::metadata(&binary).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&binary, permissions).unwrap();
    if let Some(config) = config {
        fs::write(fixture.path().join(".updrc.toml"), config).unwrap();
    }
    let output_file = fixture.path().join("outputs");
    let summary_file = fixture.path().join("summary");
    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Resolve repository automation policy"))
        .current_dir(fixture.path())
        .env("EVENT_NAME", event_name)
        .env("GITHUB_OUTPUT", &output_file)
        .env("GITHUB_STEP_SUMMARY", summary_file)
        .env("RUNNER_TEMP", fixture.path())
        .output()
        .unwrap();
    let outputs = fs::read_to_string(output_file).unwrap_or_default();
    (output, outputs)
}

#[test]
fn scheduled_remediation_requires_configured_opt_in() {
    let (disabled, outputs) = run_policy("schedule", None);
    assert!(disabled.status.success(), "{disabled:?}");
    assert_eq!(outputs, "should-run=false\n");

    let (enabled, outputs) = run_policy(
        "schedule",
        Some("[automation]\nsecurity_remediation = true\n"),
    );
    assert!(enabled.status.success(), "{enabled:?}");
    assert_eq!(outputs, "should-run=true\n");
}

#[test]
fn manual_remediation_remains_available_without_scheduled_opt_in() {
    let (output, outputs) = run_policy("workflow_dispatch", None);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(outputs, "should-run=true\n");
}

#[test]
fn invalid_remediation_policy_fails_closed() {
    let (output, outputs) = run_policy(
        "schedule",
        Some("[automation]\nsecurity_remediation = \"yes\"\n"),
    );
    assert!(!output.status.success());
    assert!(outputs.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid TOML"));
}

#[test]
fn validation_cannot_hide_a_mutation_in_the_git_index() {
    let fixture = Fixture::new();
    fixture.stage_change("1.0.1");
    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Constrain and validate the proposal"))
        .current_dir(&fixture.checkout)
        .env("ALLOWED_PATHS", "Cargo.toml")
        .env(
            "VALIDATION_COMMAND",
            "printf 'changed\\n' > README.md && git add README.md",
        )
        .output()
        .expect("constraint script starts");

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Validation changed the remediation proposal")
    );
}

#[test]
fn classifier_builds_valid_metadata_patch_and_pull_request_body() {
    let fixture = Fixture::new();
    fixture.stage_change("1.0.1");
    let report_dir = fixture.state.join("reports");
    fs::create_dir(&report_dir).unwrap();
    fs::write(
        report_dir.join("pre-fix.json"),
        r#"{
  "summary": {"packages_checked": 211, "vulnerabilities": 2, "vulnerable_packages": 1},
  "vulnerabilities": [
    {
      "package": "quinn-proto",
      "version": "0.11.14",
      "ecosystem": "crates.io",
      "id": "GHSA-4w2j-m93h-cj5j",
      "aliases": ["CVE-2026-25800"],
      "severity": "High",
      "summary": "Remote memory exhaustion from unbounded stream reassembly"
    },
    {
      "package": "quinn-proto",
      "version": "0.11.14",
      "ecosystem": "crates.io",
      "id": "RUSTSEC-2026-0185",
      "aliases": ["CVE-2026-25800", "GHSA-4w2j-m93h-cj5j"],
      "severity": "High",
      "summary": "Remote memory exhaustion from unbounded stream reassembly"
    }
  ],
  "fixes": [{
    "package": "quinn-proto",
    "from_version": "0.11.14",
    "to_version": "0.11.15",
    "path": "Cargo.lock",
    "status": "applied"
  }]
}"#,
    )
    .unwrap();
    fs::write(
        report_dir.join("post-fix.json"),
        r#"{"summary":{"vulnerabilities":0},"vulnerabilities":[]}"#,
    )
    .unwrap();

    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Classify the validated result"))
        .current_dir(&fixture.checkout)
        .env("ALLOWED_PATHS", "Cargo.toml")
        .env("AUTO_MERGE", "false")
        .env("PUBLISH", "true")
        .env("ROLLING_BRANCH_EXISTS", "false")
        .env("GITHUB_OUTPUT", &fixture.output)
        .env("GITHUB_STEP_SUMMARY", &fixture.summary)
        .env("REPORT_DIR", &report_dir)
        .output()
        .expect("classifier script starts");

    assert!(
        output.status.success(),
        "classifier failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(report_dir.join("metadata.json")).unwrap())
            .unwrap();
    assert_eq!(metadata["disposition"], "clean_changed");
    assert_eq!(metadata["residual_advisory_records"], 0);
    assert_eq!(
        metadata["pull_request_title"],
        "fix(security): resolve CVE-2026-25800 in quinn-proto"
    );
    assert!(
        !fs::read(report_dir.join("proposal.patch"))
            .unwrap()
            .is_empty()
    );
    let presentation: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(report_dir.join("presentation.json")).unwrap())
            .unwrap();
    assert_eq!(presentation["raw_advisory_records_before"], 2);
    assert_eq!(presentation["underlying_vulnerabilities_before"], 1);
    assert_eq!(presentation["issues"][0]["id"], "CVE-2026-25800");
    assert_eq!(
        presentation["issues"][0]["occurrences"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let body = fs::read_to_string(report_dir.join("pull-request.md")).unwrap();
    assert!(body.contains("**Ready for review.**"));
    assert!(body.contains("resolved 1 High-severity vulnerability in 1 package"));
    assert!(body.contains("[CVE-2026-25800](https://nvd.nist.gov/vuln/detail/CVE-2026-25800)"));
    assert!(body.contains("<code>quinn-proto</code>"));
    assert!(body.contains("<code>0.11.14</code>"));
    assert!(body.contains("<code>0.11.15</code>"));
    assert!(
        body.contains("Before: 2 OSV advisory records, correlated to 1 underlying vulnerability")
    );
    assert!(body.contains("After: 0 OSV advisory records"));
    assert!(body.contains("Auto-merge off"));
    assert!(body.len() <= 32 * 1024);
}

#[test]
fn publisher_enables_auto_merge_only_for_a_clean_exact_head() {
    let fixture = Fixture::new();
    let base = fixture.base_sha();
    fixture.stage_change("1.0.1");
    let output = fixture.run_publish_with_auto_merge("clean_changed", &base, true, "squash");
    assert!(
        output.status.success(),
        "publisher failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let commit_sha = String::from_utf8(
        git(
            &fixture.checkout,
            &["rev-parse", &format!("refs/remotes/origin/{BRANCH}")],
        )
        .stdout,
    )
    .unwrap();
    let expected = format!(
        "pr merge 7 --repo owner/project --auto --squash --match-head-commit {}",
        commit_sha.trim()
    );
    assert!(fixture.log().contains(&expected), "log:\n{}", fixture.log());
    assert!(!fixture.log().contains("--admin"));
}

#[test]
fn publisher_refuses_auto_merge_for_partial_remediation() {
    let fixture = Fixture::new();
    let base = fixture.base_sha();
    fixture.stage_change("1.0.1");
    let output = fixture.run_publish_with_auto_merge("partial_changed", &base, true, "squash");
    assert!(
        output.status.success(),
        "publisher failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!fixture.log().contains("--auto"), "log:\n{}", fixture.log());
}

#[test]
fn presentation_neutralizes_untrusted_markdown_and_control_characters() {
    let fixture = Fixture::new();
    fixture.stage_change("1.0.1");
    let report_dir = fixture.state.join("hostile-reports");
    fs::create_dir(&report_dir).unwrap();
    fs::write(
        report_dir.join("pre-fix.json"),
        "{\n\
          \"summary\": {\"packages_checked\": 1, \"vulnerabilities\": 1, \"vulnerable_packages\": 1},\n\
          \"vulnerabilities\": [{\n\
            \"package\": \"bad|pkg</code>\",\n\
            \"version\": \"1.0.0`\",\n\
            \"ecosystem\": \"npm\",\n\
            \"id\": \"GHSA-aaaa-bbbb-cccc\",\n\
            \"aliases\": [\"CVE-2026-99999\"],\n\
            \"severity\": \"High\",\n\
            \"summary\": \"<script>alert(1)</script> *urgent* [click](https://evil.invalid) \u{202e}spoof\"\n\
          }],\n\
          \"fixes\": [{\n\
            \"package\": \"bad|pkg</code>\", \"from_version\": \"1.0.0`\",\n\
            \"to_version\": \"1.0.1\", \"path\": \"Cargo.toml|oops\", \"status\": \"applied\"\n\
          }]\n\
        }",
    )
    .unwrap();
    fs::write(
        report_dir.join("post-fix.json"),
        r#"{"summary":{"vulnerabilities":0},"vulnerabilities":[]}"#,
    )
    .unwrap();

    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Classify the validated result"))
        .current_dir(&fixture.checkout)
        .env("ALLOWED_PATHS", "Cargo.toml")
        .env("AUTO_MERGE", "false")
        .env("PUBLISH", "true")
        .env("ROLLING_BRANCH_EXISTS", "false")
        .env("GITHUB_OUTPUT", &fixture.output)
        .env("GITHUB_STEP_SUMMARY", &fixture.summary)
        .env("REPORT_DIR", &report_dir)
        .output()
        .expect("classifier script starts");
    assert!(
        output.status.success(),
        "classifier failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let body = fs::read_to_string(report_dir.join("pull-request.md")).unwrap();
    assert!(!body.contains("<script>"));
    assert!(!body.contains("*urgent*"));
    assert!(!body.contains("[click](https://evil.invalid)"));
    assert!(!body.contains('\u{202e}'));
    assert!(body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(body.contains("&#42;urgent&#42;"));
    assert!(body.contains("bad&#124;pkg&lt;/code&gt;"));

    let metadata: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(report_dir.join("metadata.json")).unwrap())
            .unwrap();
    assert_eq!(
        metadata["pull_request_title"],
        "fix(security): resolve CVE-2026-99999"
    );
}

#[test]
fn presentation_describes_partial_results_without_overclaiming() {
    let fixture = Fixture::new();
    fixture.stage_change("1.0.1");
    let report_dir = fixture.state.join("partial-reports");
    fs::create_dir(&report_dir).unwrap();
    let vulnerability = r#"{
      "package":"example", "version":"1.0.0", "ecosystem":"npm",
      "id":"GHSA-aaaa-bbbb-cccc", "aliases":["CVE-2026-12345"],
      "severity":"Critical", "summary":"A critical test vulnerability"
    }"#;
    fs::write(
        report_dir.join("pre-fix.json"),
        format!(
            r#"{{"summary":{{"packages_checked":1,"vulnerabilities":1,"vulnerable_packages":1}},"vulnerabilities":[{vulnerability}],"fixes":[{{"package":"example","from_version":"1.0.0","to_version":"1.0.1","path":"Cargo.toml","status":"applied"}}]}}"#
        ),
    )
    .unwrap();
    fs::write(
        report_dir.join("post-fix.json"),
        format!(r#"{{"summary":{{"vulnerabilities":1}},"vulnerabilities":[{vulnerability}]}}"#),
    )
    .unwrap();

    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Classify the validated result"))
        .current_dir(&fixture.checkout)
        .env("ALLOWED_PATHS", "Cargo.toml")
        .env("AUTO_MERGE", "true")
        .env("PUBLISH", "true")
        .env("ROLLING_BRANCH_EXISTS", "false")
        .env("GITHUB_OUTPUT", &fixture.output)
        .env("GITHUB_STEP_SUMMARY", &fixture.summary)
        .env("REPORT_DIR", &report_dir)
        .output()
        .expect("classifier script starts");
    assert!(output.status.success());

    let body = fs::read_to_string(report_dir.join("pull-request.md")).unwrap();
    assert!(body.contains("**Partial fix ready for review.**"));
    assert!(body.contains("This is not a complete remediation."));
    assert!(body.contains("### Still needs attention"));
    assert!(body.contains("Auto-merge off"));
    assert!(!body.contains("fresh audit clean"));
    assert!(!body.contains("found no remaining advisory records"));
}

#[test]
fn configuration_rejects_an_unknown_merge_method() {
    let fixture = Fixture::new();
    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Validate configuration"))
        .current_dir(&fixture.checkout)
        .env("ALLOWED_PATHS", "Cargo.toml")
        .env("BASE_BRANCH", "main")
        .env("BRANCH", BRANCH)
        .env("MERGE_METHOD", "octopus")
        .env("VALIDATION_COMMAND", "cargo test")
        .output()
        .expect("configuration script starts");
    assert_eq!(output.status.code(), Some(4));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("merge-method must be squash, merge, or rebase")
    );
}

#[test]
fn presentation_keeps_no_change_states_truthful() {
    for (name, pre, post, expected_disposition, expected_copy) in [
        (
            "clean",
            r#"{"summary":{"packages_checked":9,"vulnerabilities":0,"vulnerable_packages":0},"vulnerabilities":[],"fixes":[]}"#,
            r#"{"summary":{"vulnerabilities":0},"vulnerabilities":[]}"#,
            "clean_no_change",
            "**No remediation needed.**",
        ),
        (
            "accepted",
            r#"{"summary":{"packages_checked":9,"vulnerabilities":0,"suppressed":1},"vulnerabilities":[],"fixes":[]}"#,
            r#"{"summary":{"vulnerabilities":0,"suppressed":1},"vulnerabilities":[],"suppressed":[{"package":"example","id":"RUSTSEC-2026-9999","reason":"Maintenance review pending","expires":"2027-03-01"}]}"#,
            "clean_no_change",
            "### Accepted advisories",
        ),
        (
            "residual",
            r#"{"summary":{"packages_checked":9,"vulnerabilities":1,"vulnerable_packages":1},"vulnerabilities":[{"package":"example","version":"1.0.0","ecosystem":"npm","id":"GHSA-aaaa-bbbb-cccc","severity":"High","summary":"Test vulnerability"}],"fixes":[]}"#,
            r#"{"summary":{"vulnerabilities":1},"vulnerabilities":[{"package":"example","version":"1.0.0","ecosystem":"npm","id":"GHSA-aaaa-bbbb-cccc","severity":"High","summary":"Test vulnerability"}]}"#,
            "residual_no_change",
            "**No safe automated fix available.**",
        ),
    ] {
        let fixture = Fixture::new();
        let report_dir = fixture.state.join(format!("{name}-no-change-reports"));
        fs::create_dir(&report_dir).unwrap();
        fs::write(report_dir.join("pre-fix.json"), pre).unwrap();
        fs::write(report_dir.join("post-fix.json"), post).unwrap();

        let output = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Classify the validated result"))
            .current_dir(&fixture.checkout)
            .env("ALLOWED_PATHS", "Cargo.toml")
            .env("AUTO_MERGE", "false")
            .env("PUBLISH", "true")
            .env("ROLLING_BRANCH_EXISTS", "false")
            .env("GITHUB_OUTPUT", &fixture.output)
            .env("GITHUB_STEP_SUMMARY", &fixture.summary)
            .env("REPORT_DIR", &report_dir)
            .output()
            .expect("classifier script starts");
        assert!(
            output.status.success(),
            "classifier failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let presentation: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(report_dir.join("presentation.json")).unwrap(),
        )
        .unwrap();
        let base = fixture.base_sha();
        assert!(
            fs::read_to_string(&fixture.output)
                .unwrap()
                .contains(&format!("base-sha={base}"))
        );
        assert!(WORKFLOW.contains("base-sha: ${{ steps.classify.outputs.base-sha }}"));
        let base_check = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Verify publication base identity"))
            .env("BASE_SHA", &base)
            .env("EXPECTED_BASE_SHA", &base)
            .output()
            .unwrap();
        assert!(
            base_check.status.success(),
            "no-change classification must retain its publication base"
        );
        assert_eq!(presentation["disposition"], expected_disposition);
        let body = fs::read_to_string(report_dir.join("pull-request.md")).unwrap();
        assert!(body.contains(expected_copy), "body:\n{body}");
        assert!(!body.contains("**Ready for review.**"), "body:\n{body}");
        assert!(!body.contains("Complete remediation; fresh audit clean") || name == "clean");
        assert_eq!(body.contains("### Accepted advisories"), name == "accepted");
        if name == "accepted" {
            assert!(body.contains("RUSTSEC-2026-9999"));
            assert!(body.contains("Maintenance review pending"));
            assert!(body.contains("2027-03-01"));
            assert!(body.contains("they are not resolved"));
            assert!(
                fs::read_to_string(&fixture.summary)
                    .unwrap()
                    .contains("Explicitly accepted OSV advisory records: 1")
            );
        }
    }
}

#[test]
fn publisher_creates_one_commit_and_is_idempotent() {
    let fixture = Fixture::new();
    let base = fixture.base_sha();
    fixture.stage_change("1.0.1");
    let first = fixture.run_publish("clean_changed", &base);
    assert!(
        first.status.success(),
        "first publish failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(
        fixture.branch_file().as_deref(),
        Some("version = \"1.0.1\"\n")
    );
    assert_eq!(fixture.branch_commit_count(), 1);

    fixture.reset_to_main();
    fixture.stage_change("1.0.1");
    let second = fixture.run_publish("clean_changed", &base);
    assert!(
        second.status.success(),
        "second publish failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(fixture.branch_commit_count(), 1);
    assert!(fixture.log().contains("pr create"));
    assert!(fixture.log().contains("pr edit 7"));
}

#[test]
fn clean_no_change_closes_only_its_rolling_pull_request() {
    let fixture = Fixture::new();
    let base = fixture.base_sha();
    fixture.stage_change("1.0.1");
    assert!(fixture.run_publish("clean_changed", &base).status.success());

    fixture.reset_to_main();
    assert!(
        fixture
            .run_publish("clean_no_change", &base)
            .status
            .success()
    );
    assert_eq!(fixture.branch_file(), None);
    assert!(fixture.log().contains("pr close 7"));
}

#[test]
fn publisher_refuses_stale_bases_and_duplicate_pull_requests() {
    let fixture = Fixture::new();
    fixture.stage_change("1.0.1");
    let stale = fixture.run_publish("clean_changed", &"0".repeat(40));
    assert_eq!(stale.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&stale.stderr).contains("refusing a stale publication"));

    fs::write(fixture.state.join("pr-state"), "duplicate\n").unwrap();
    let duplicate = fixture.run_publish("clean_changed", &fixture.base_sha());
    assert_eq!(duplicate.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&duplicate.stderr)
            .contains("More than one open remediation pull request")
    );
}

#[test]
fn security_publisher_withholds_auto_merge_when_the_classifier_requires_review() {
    for presentation in [r#"{"auto_merge_eligible":false}"#, "{}"] {
        let fixture = Fixture::new();
        fs::write(
            fixture.body.parent().unwrap().join("presentation.json"),
            presentation,
        )
        .unwrap();
        let base = fixture.base_sha();
        fixture.stage_change("2.0.0");
        let output = fixture.run_publish_with_auto_merge("clean_changed", &base, true, "squash");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!fixture.log().contains("--auto "));
        assert!(
            fs::read_to_string(&fixture.summary)
                .unwrap()
                .contains("require manual review")
        );
    }
}

#[test]
fn security_classifier_applies_the_compatibility_guard_to_clean_fixes() {
    for (from, to, eligible) in [
        ("0.11.14", "0.11.15", true),
        ("0.11.14", "0.12.0", false),
        ("1.0.0", "unknown", false),
    ] {
        let fixture = Fixture::new();
        fixture.stage_change(to);
        let report_dir = fixture.state.join("reports");
        fs::create_dir(&report_dir).unwrap();
        let pre = serde_json::json!({"summary":{"packages_checked":1,"vulnerabilities":1},
            "vulnerabilities":[{"package":"example","ecosystem":"crates.io","version":from,"id":"GHSA-example"}],
            "fixes":[{"package":"example","ecosystem":"crates.io","from_version":from,"to_version":to,"status":"applied"}]});
        fs::write(report_dir.join("pre-fix.json"), pre.to_string()).unwrap();
        fs::write(
            report_dir.join("post-fix.json"),
            r#"{"summary":{"vulnerabilities":0},"vulnerabilities":[]}"#,
        )
        .unwrap();
        let output = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Classify the validated result"))
            .current_dir(&fixture.checkout)
            .env("ALLOWED_PATHS", "Cargo.toml")
            .env("AUTO_MERGE", "true")
            .env("PUBLISH", "true")
            .env("ROLLING_BRANCH_EXISTS", "false")
            .env("GITHUB_OUTPUT", &fixture.output)
            .env("GITHUB_STEP_SUMMARY", &fixture.summary)
            .env("REPORT_DIR", &report_dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let presentation: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(report_dir.join("presentation.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            presentation["auto_merge_eligible"], eligible,
            "{from} -> {to}"
        );
        let body = fs::read_to_string(report_dir.join("pull-request.md")).unwrap();
        assert_eq!(body.contains("Auto-merge requested"), eligible);
        assert_eq!(body.contains("require manual review"), !eligible);
    }
}

#[test]
fn security_publisher_revokes_stale_auto_merge_before_pushing_a_breaking_fix() {
    let fixture = Fixture::new();
    let base = fixture.base_sha();
    fixture.stage_change("1.0.1");
    let first = fixture.run_publish_with_auto_merge("clean_changed", &base, true, "squash");
    assert!(first.status.success());
    fixture.reset_to_main();
    fixture.stage_change("2.0.0");
    fs::write(
        fixture.body.parent().unwrap().join("presentation.json"),
        r#"{"auto_merge_eligible":false}"#,
    )
    .unwrap();
    let gh = fixture.fake_bin.join("gh");
    let script = fs::read_to_string(&gh).unwrap().replace(
        "pr:merge)\n",
        &format!("pr:merge)\n    if [[ \" $* \" == *' --disable-auto '* ]]; then test \"$(git --git-dir={} show refs/heads/{BRANCH}:Cargo.toml)\" = 'version = \"1.0.1\"'; fi\n", fixture.remote.display()),
    );
    write_executable(&gh, &script);
    let second = fixture.run_publish_with_auto_merge("clean_changed", &base, true, "squash");
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        fs::read_to_string(fixture.state.join("auto-merge"))
            .unwrap()
            .trim(),
        "false"
    );
    let updated = git(
        &fixture.checkout,
        &["show", &format!("refs/remotes/origin/{BRANCH}:Cargo.toml")],
    );
    assert!(String::from_utf8(updated.stdout).unwrap().contains("2.0.0"));
}

fn classify_publication(
    changed: bool,
    residual: u32,
    publish: bool,
    rolling_branch_exists: bool,
) -> (String, String) {
    let fixture = Fixture::new();
    if changed {
        fixture.stage_change("1.0.1");
    }
    let report_dir = fixture.state.join("reports");
    fs::create_dir(&report_dir).unwrap();
    fs::write(
        report_dir.join("pre-fix.json"),
        r#"{"summary":{"packages_checked":9,"vulnerabilities":0},"vulnerabilities":[],"fixes":[]}"#,
    )
    .unwrap();
    fs::write(
        report_dir.join("post-fix.json"),
        format!(r#"{{"summary":{{"vulnerabilities":{residual}}},"vulnerabilities":[]}}"#),
    )
    .unwrap();
    let output = isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Classify the validated result"))
        .current_dir(&fixture.checkout)
        .env("ALLOWED_PATHS", "Cargo.toml")
        .env("AUTO_MERGE", "false")
        .env("PUBLISH", publish.to_string())
        .env("ROLLING_BRANCH_EXISTS", rolling_branch_exists.to_string())
        .env("GITHUB_OUTPUT", &fixture.output)
        .env("GITHUB_STEP_SUMMARY", &fixture.summary)
        .env("REPORT_DIR", &report_dir)
        .output()
        .expect("classifier script starts");
    assert!(
        output.status.success(),
        "classifier failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outputs = fs::read_to_string(&fixture.output).unwrap();
    let value = |key: &str| {
        outputs
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .unwrap_or_else(|| panic!("classifier reports {key}:\n{outputs}"))
            .to_string()
    };
    (value("disposition"), value("publication-required"))
}

#[test]
fn publication_is_required_only_when_the_publisher_has_work() {
    for (changed, residual, publish, branch, disposition, required) in [
        (false, 0, true, false, "clean_no_change", "false"),
        (false, 0, true, true, "clean_no_change", "true"),
        (false, 0, false, true, "clean_no_change", "false"),
        (true, 0, true, false, "clean_changed", "true"),
        (true, 0, false, false, "clean_changed", "false"),
        (true, 1, true, false, "partial_changed", "true"),
        (false, 1, true, true, "residual_no_change", "false"),
    ] {
        assert_eq!(
            classify_publication(changed, residual, publish, branch),
            (disposition.to_string(), required.to_string()),
            "changed={changed} residual={residual} publish={publish} branch={branch}"
        );
    }
}

#[test]
fn rolling_branch_detection_reads_the_remote_branch() {
    let detect = |fixture: &Fixture| {
        fs::write(&fixture.output, "").unwrap();
        // Same refspec as the workflow's full-history checkout.
        git(
            &fixture.checkout,
            &[
                "fetch",
                "--prune",
                "origin",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );
        let output = isolated::command("bash")
            .arg("-c")
            .arg(workflow_script("Detect an existing rolling branch"))
            .current_dir(&fixture.checkout)
            .env("BRANCH", BRANCH)
            .env("GITHUB_OUTPUT", &fixture.output)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        fs::read_to_string(&fixture.output).unwrap()
    };
    let fixture = Fixture::new();
    assert_eq!(detect(&fixture), "branch-exists=false\n");
    git(
        &fixture.checkout,
        &["push", "origin", &format!("main:refs/heads/{BRANCH}")],
    );
    assert_eq!(detect(&fixture), "branch-exists=true\n");

    let detection = WORKFLOW.find("Detect an existing rolling branch").unwrap();
    let repository_code = WORKFLOW.find("- name: Prepare repository tooling").unwrap();
    assert!(detection < repository_code);
}

fn run_enforce(disposition: &str, required: &str, generate: &str, publish: &str) -> Output {
    isolated::command("bash")
        .arg("-c")
        .arg(workflow_script("Enforce safe completion"))
        .env("DISPOSITION", disposition)
        .env("GENERATE_RESULT", generate)
        .env("PUBLICATION_REQUIRED", required)
        .env("PUBLISH_RESULT", publish)
        .env("SHOULD_RUN", "true")
        .output()
        .unwrap()
}

#[test]
fn enforcement_accepts_a_skipped_publisher_only_when_it_had_no_work() {
    for (disposition, required, generate, publish, succeeds) in [
        ("clean_no_change", "false", "success", "skipped", true),
        ("clean_no_change", "true", "success", "skipped", false),
        ("clean_no_change", "true", "success", "failure", false),
        ("clean_changed", "true", "success", "success", true),
        ("clean_changed", "true", "success", "skipped", false),
        ("partial_changed", "true", "success", "success", false),
        ("residual_no_change", "false", "success", "skipped", false),
        ("", "", "failure", "skipped", false),
    ] {
        let output = run_enforce(disposition, required, generate, publish);
        assert_eq!(
            output.status.success(),
            succeeds,
            "{disposition} required={required} generate={generate} publish={publish}: {output:?}"
        );
    }
}

fn workflow_step(name: &str) -> &'static str {
    let step = WORKFLOW
        .split_once(&format!("      - name: {name}\n"))
        .unwrap_or_else(|| panic!("workflow has the {name} step"))
        .1;
    let end = step
        .find("\n\n")
        .expect("a blank line separates workflow steps");
    &step[..end]
}

#[test]
fn only_the_publisher_handoff_depends_on_the_artifact_store() {
    let handoff = workflow_step("Hand the validated proposal to the publisher");
    assert!(handoff.contains("if: steps.classify.outputs.publication-required == 'true'"));
    assert!(handoff.contains("if-no-files-found: error"));
    assert!(!handoff.contains("continue-on-error"));

    let evidence = workflow_step("Retain remediation evidence");
    assert!(evidence.contains("continue-on-error: true"));
    assert!(evidence.contains("steps.classify.outputs.publication-required != 'true'"));
    assert!(evidence.contains("steps.classify.outputs.disposition != 'clean_no_change'"));
    assert!(WORKFLOW.contains("needs.generate.outputs.publication-required == 'true'"));
}
