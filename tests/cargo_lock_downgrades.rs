//! `cargo update -p <crate>` prefers the releases still locked for other
//! crates, so it can move a crate nobody asked about to an older release of a
//! dependency it accepts a range of. upd puts such a crate back.
//!
//! These tests run the built binary with the real cargo against an offline
//! registry, since what they are about is how cargo resolves. `winsys` stands
//! for a crate with several releases in use at once, such as `windows-sys`.
//!
//! Cargo does this when the lockfile already meets the requirements it is
//! given, so the crate being updated is locked at a release its raised
//! requirement still admits, or is held back in a second step.

mod isolated;

use chrono::{Duration, Utc};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

type Release = (
    &'static str,
    &'static [(&'static str, &'static str)],
    Option<&'static str>,
);

/// `(crate, [(version, [(dependency, requirement)], links)])`
const REGISTRY: &[(&str, &[Release])] = &[
    (
        "winsys",
        &[
            ("0.52.0", &[], None),
            ("0.59.0", &[], None),
            ("0.60.2", &[], None),
            ("0.61.2", &[("winlink", "^0.2")], Some("win")),
            ("0.101.0", &[], None),
        ],
    ),
    ("winlink", &[("0.2.1", &[], None)]),
    ("wincore", &[("1.0.0", &[], Some("win"))]),
    ("randsys", &[("0.2.0", &[], None), ("0.3.0", &[], None)]),
    (
        "twolines",
        &[
            ("1.0.0", &[], None),
            ("1.0.1", &[], None),
            ("2.0.0", &[], None),
            ("2.0.1", &[], None),
        ],
    ),
    (
        "threelines",
        &[
            ("1.0.0", &[], None),
            ("2.0.0", &[], None),
            ("2.0.1", &[], None),
            ("3.0.0", &[], None),
        ],
    ),
    ("strict-old", &[("1.0.0", &[("winsys", "^0.52")], None)]),
    (
        "strict-old-rand",
        &[("1.0.0", &[("randsys", "^0.2")], None)],
    ),
    ("ranged", &[("1.0.0", &[("winsys", ">=0.52, <0.62")], None)]),
    (
        "ranged-rand",
        &[("1.0.0", &[("randsys", ">=0.2, <0.4")], None)],
    ),
    (
        "runtime",
        &[
            ("1.54.2", &[("winsys", "^0.61")], None),
            ("1.55.0", &[("winsys", "^0.61")], None),
            ("1.55.1", &[("winsys", "^0.61")], None),
        ],
    ),
    ("needs-runtime", &[("1.0.0", &[("runtime", "^1.54")], None)]),
    (
        "slimmed",
        &[
            ("1.55.0", &[("winsys", "^0.61")], None),
            ("1.55.1", &[("winlink", "^0.2")], None),
        ],
    ),
    // Its update links the library winsys 0.61.2 links, and one build cannot
    // hold both.
    (
        "claims-win",
        &[
            ("1.1.0", &[("winsys", "^0.61"), ("randsys", "^0.3")], None),
            ("1.1.1", &[("wincore", "^1")], None),
        ],
    ),
];

struct Project {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    cargo_home: PathBuf,
}

impl Project {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let cargo_home = tmp.path().join("cargo-home");
        for dir in [&root.join("src"), &root.join(".cargo"), &cargo_home] {
            fs::create_dir_all(dir).unwrap();
        }
        for (name, releases) in REGISTRY {
            let index = tmp.path().join("registry/index");
            let path = match name.len() {
                0..=3 => unreachable!("no short names in the fixture"),
                _ => index.join(&name[..2]).join(&name[2..4]).join(name),
            };
            let lines: String = releases
                .iter()
                .map(|(version, dependencies, links)| {
                    let dependencies: Vec<Value> = dependencies
                        .iter()
                        .map(|(name, requirement)| {
                            json!({
                                "name": name, "req": requirement, "features": [],
                                "optional": false, "default_features": true,
                                "target": null, "kind": "normal",
                            })
                        })
                        .collect();
                    let line = json!({
                        "name": name, "vers": version, "deps": dependencies,
                        "cksum": "0".repeat(64), "features": {}, "yanked": false,
                        "links": links,
                    });
                    format!("{line}\n")
                })
                .collect();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, lines).unwrap();
        }
        fs::write(
            root.join(".cargo/config.toml"),
            "[source.crates-io]\nreplace-with = \"offline\"\n\n[source.offline]\nlocal-registry = \"../registry\"\n",
        )
        .unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
        Self {
            _tmp: tmp,
            root,
            cargo_home,
        }
    }

    /// A package with `dependencies`, its lockfile holding `package` at
    /// `version`.
    fn locked(dependencies: &[(&str, &str)], package: &str, version: &str) -> Self {
        let project = Self::new();
        project.write_manifest("", "t", dependencies);
        project.lock_at("", package, version);
        project
    }

    /// A workspace without a package of its own, with `tables` in its manifest
    /// and the package in `t`.
    fn with_member(tables: &str, dependency: &str) -> Self {
        let project = Self::new();
        let sources = project.root.join("t/src");
        fs::create_dir_all(&sources).unwrap();
        fs::write(sources.join("lib.rs"), "").unwrap();
        fs::write(
            project.root.join("Cargo.toml"),
            format!("[workspace]\nmembers = [\"t\"]\nresolver = \"2\"\n{tables}"),
        )
        .unwrap();
        fs::write(
            project.root.join("t/Cargo.toml"),
            format!(
                "[package]\nname = \"t\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{dependency}\n"
            ),
        )
        .unwrap();
        project.cargo("", &["generate-lockfile"]);
        project
    }

    /// A workspace of its own in `dir` that uses this project's package and
    /// `dependencies`, its lockfile holding `package` at `version`.
    fn nest(&self, dir: &str, dependencies: &[(&str, &str)], package: &str, version: &str) {
        let sources = self.root.join(dir).join("src");
        fs::create_dir_all(&sources).unwrap();
        fs::write(sources.join("lib.rs"), "").unwrap();
        self.write_manifest(dir, "t-nested", dependencies);
        let path = match self.root.join("t").exists() {
            true => "../t",
            false => "..",
        };
        self.require(dir, &format!("t = {{ path = \"{path}\" }}"));
        self.lock_at(dir, package, version);
    }

    /// Add `dependency`, a line of TOML, to the manifest in `dir`.
    fn require(&self, dir: &str, dependency: &str) {
        let manifest = self.root.join(dir).join("Cargo.toml");
        let content = fs::read_to_string(&manifest).unwrap();
        fs::write(&manifest, format!("{content}{dependency}\n")).unwrap();
    }

    /// A copy of `name` at `version` outside the registry, without
    /// dependencies. Returns its directory.
    fn copy_of(&self, name: &str, version: &str, dir: &str) -> PathBuf {
        let path = self.root.parent().unwrap().join(dir);
        fs::create_dir_all(path.join("src")).unwrap();
        fs::write(path.join("src/lib.rs"), "").unwrap();
        fs::write(
            path.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n\n[workspace]\n"),
        )
        .unwrap();
        path
    }

    fn write_manifest(&self, dir: &str, name: &str, dependencies: &[(&str, &str)]) {
        let dependencies: String = dependencies
            .iter()
            .map(|(name, requirement)| format!("{name} = \"{requirement}\"\n"))
            .collect();
        fs::write(
            self.root.join(dir).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[dependencies]\n{dependencies}"
            ),
        )
        .unwrap();
    }

    /// Lock `dir` with `package` at `version` and every other crate at its
    /// newest admitted release. An exact requirement on `package` while locking
    /// is what keeps `cargo update --precise`, and with it the downgrade under
    /// test, out of the starting point.
    fn lock_at(&self, dir: &str, package: &str, version: &str) {
        let path = self.root.join(dir).join("Cargo.toml");
        let manifest = fs::read_to_string(&path).unwrap();
        let others: String = manifest
            .lines()
            .filter(|line| !line.starts_with(&format!("{package} = ")))
            .map(|line| format!("{line}\n"))
            .collect();
        fs::write(&path, format!("{others}{package} = \"={version}\"\n")).unwrap();
        self.cargo(dir, &["generate-lockfile"]);
        fs::write(&path, manifest).unwrap();
        self.cargo(dir, &["update", "--workspace"]);
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>, dir: &str) -> Command {
        // The toolchain running the tests, not a version manager's shim, which
        // picks its release by directory.
        let toolchain = Path::new(env!("CARGO")).parent().unwrap().to_path_buf();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path =
            std::env::join_paths(std::iter::once(toolchain).chain(std::env::split_paths(&path)))
                .unwrap();
        let mut command = Command::new(program);
        command
            .current_dir(self.root.join(dir))
            .env("PATH", path)
            .env("CARGO_HOME", &self.cargo_home)
            .env("XDG_CONFIG_HOME", &self.cargo_home)
            .env("NO_COLOR", "1");
        command
    }

    fn cargo(&self, dir: &str, args: &[&str]) {
        let output = self.command(env!("CARGO"), dir).args(args).output();
        assert_success(&output.unwrap(), &format!("cargo {args:?}"));
    }

    /// Cargo has nothing left to change in the lockfile.
    fn assert_in_sync(&self, dir: &str) {
        self.cargo(dir, &["update", "--workspace", "--locked"]);
    }

    fn lock(&self, dir: &str) -> Lock {
        let content = fs::read_to_string(self.root.join(dir).join("Cargo.lock")).unwrap();
        Lock(toml::from_str(&content).unwrap())
    }

    /// Run upd with crates.io answering that each crate of the registry was
    /// published long ago, but `young` a day ago.
    async fn upd(
        &self,
        args: &[&str],
        young: Option<(&str, &str)>,
        advisory: Option<Advisory>,
    ) -> Value {
        let server = wiremock::MockServer::start().await;
        for (name, releases) in REGISTRY {
            mount_crate(&server, name, releases, young).await;
        }
        if let Some(advisory) = advisory {
            mount_advisory(&server, advisory).await;
        }
        let output = self
            .command(env!("CARGO_BIN_EXE_upd"), "")
            .args(args)
            .env(
                "CARGO_REGISTRIES_CRATES_IO_INDEX",
                format!("sparse+{}/index/", server.uri()),
            )
            .env("OSV_API_URL", server.uri())
            .output()
            .unwrap();
        assert_success(&output, &format!("upd {args:?}"));
        serde_json::from_slice(&output.stdout).unwrap()
    }

    async fn refresh(&self, extra: &[&str], young: Option<(&str, &str)>) -> Value {
        let mut args = extra.to_vec();
        args.push("Cargo.toml");
        self.refresh_for(&args, young).await
    }

    async fn refresh_for(&self, args: &[&str], young: Option<(&str, &str)>) -> Value {
        let mut all = vec!["--apply", "--lock", "--no-cache", "--format", "json"];
        all.extend(args);
        self.upd(&all, young, None).await
    }

    async fn fix_audit(&self, advisory: Advisory) -> Value {
        let args = [
            "audit",
            "--fix-audit",
            "--apply",
            "--no-cache",
            "--format",
            "json",
            ".",
        ];
        self.upd(&args, None, Some(advisory)).await
    }
}

fn assert_success(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Make `dir`, as [`Project::copy_of`] left it, a git repository with one commit.
fn commit_all(dir: &Path) {
    for args in [
        &["init", "--quiet"][..],
        &["add", "Cargo.toml", "src/lib.rs"],
        &["commit", "--quiet", "--message", "copy"],
    ] {
        let output = isolated::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output();
        assert_success(&output.unwrap(), &format!("git {args:?}"));
    }
}

async fn mount_crate(
    server: &wiremock::MockServer,
    name: &str,
    releases: &[Release],
    young: Option<(&str, &str)>,
) {
    let versions: Vec<Value> = releases
        .iter()
        .map(|(version, ..)| {
            let age = if young == Some((name, version)) {
                1
            } else {
                400
            };
            let published = (Utc::now() - Duration::days(age)).to_rfc3339();
            json!({"num": version, "yanked": false, "created_at": published})
        })
        .collect();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(format!("/api/v1/crates/{name}")))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "crate": {"max_stable_version": releases.last().unwrap().0},
            "versions": versions,
        })))
        .mount(server)
        .await;
}

/// `vulnerable` is the one affected release of `package`.
#[derive(Clone, Copy)]
struct Advisory {
    package: &'static str,
    vulnerable: &'static str,
    fixed: &'static str,
}

impl wiremock::Respond for Advisory {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let results: Vec<Value> = body["queries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|query| {
                let hit =
                    query["package"]["name"] == self.package && query["version"] == self.vulnerable;
                json!({"vulns": if hit { vec![json!({"id": "TEST-1"})] } else { vec![] }})
            })
            .collect();
        wiremock::ResponseTemplate::new(200).set_body_json(json!({ "results": results }))
    }
}

async fn mount_advisory(server: &wiremock::MockServer, advisory: Advisory) {
    wiremock::Mock::given(wiremock::matchers::path("/querybatch"))
        .respond_with(advisory)
        .mount(server)
        .await;
    wiremock::Mock::given(wiremock::matchers::path("/vulns/TEST-1"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "id": "TEST-1",
            "summary": "test vulnerability",
            "affected": [{
                "package": {"name": advisory.package, "ecosystem": "crates.io"},
                "ranges": [{"type": "ECOSYSTEM", "events": [
                    {"introduced": advisory.vulnerable}, {"fixed": advisory.fixed},
                ]}],
            }],
        })))
        .mount(server)
        .await;
}

struct Lock(toml::Value);

impl Lock {
    fn packages(&self) -> &[toml::Value] {
        self.0["package"].as_array().unwrap()
    }

    fn versions(&self, name: &str) -> Vec<&str> {
        self.packages()
            .iter()
            .filter(|package| package["name"].as_str() == Some(name))
            .map(|package| package["version"].as_str().unwrap())
            .collect()
    }

    /// The releases of `dependency` that `owner` resolves to.
    fn resolved(&self, owner: &str, dependency: &str) -> Vec<&str> {
        let owner = self
            .packages()
            .iter()
            .find(|package| package["name"].as_str() == Some(owner))
            .unwrap();
        owner["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|edge| {
                let mut words = edge.as_str().unwrap().split(' ');
                (words.next() == Some(dependency)).then(|| match words.next() {
                    Some(version) => version,
                    None => self.versions(dependency)[0],
                })
            })
            .collect()
    }

    /// Every entry but those of `name`, as `name version [dependencies]`.
    fn without(&self, name: &str) -> BTreeSet<String> {
        self.packages()
            .iter()
            .filter(|package| package["name"].as_str() != Some(name))
            .map(|package| {
                let edges = package.get("dependencies").map(ToString::to_string);
                format!(
                    "{} {} {}",
                    package["name"],
                    package["version"],
                    edges.unwrap_or_default()
                )
            })
            .collect()
    }
}

#[tokio::test]
async fn a_refresh_changes_only_the_crate_it_is_for() {
    let dependencies = [("runtime", "1.54"), ("strict-old", "1"), ("ranged", "1")];
    let project = Project::locked(&dependencies, "runtime", "1.55.0");
    let before = project.lock("");
    assert_eq!(before.resolved("ranged", "winsys"), ["0.61.2"]);

    project.refresh(&[], None).await;

    let after = project.lock("");
    assert_eq!(after.versions("runtime"), ["1.55.1"]);
    assert_eq!(after.without("runtime"), before.without("runtime"));
    project.assert_in_sync("");
}

/// Cargo tells packages of one name and version apart by their source, which
/// it writes without the commit for a git package and not at all for a path.
#[tokio::test]
async fn a_refresh_tells_packages_of_one_version_apart_by_source() {
    let project = Project::new();
    let vendored = project.copy_of("strict-old", "1.0.0", "vendored");
    let fork = project.copy_of("strict-old", "1.0.0", "fork");
    commit_all(&fork);
    let dependencies = [("runtime", "1.54"), ("strict-old", "1"), ("ranged", "1")];
    project.write_manifest("", "t", &dependencies);
    for (name, source) in [("path", &vendored), ("git", &fork)] {
        let location = match name {
            "git" => format!("file://{}", source.display()),
            _ => source.display().to_string(),
        };
        project.require(
            "",
            &format!("{name}-copy = {{ package = \"strict-old\", {name} = \"{location}\" }}"),
        );
    }
    project.lock_at("", "runtime", "1.55.0");
    let before = project.lock("");
    assert_eq!(before.versions("strict-old"), ["1.0.0"; 3]);
    assert_eq!(before.resolved("ranged", "winsys"), ["0.61.2"]);

    project.refresh(&[], None).await;

    let after = project.lock("");
    assert_eq!(after.versions("runtime"), ["1.55.1"]);
    assert_eq!(after.without("runtime"), before.without("runtime"));
    project.assert_in_sync("");
}

/// Nothing but `ranged` needs winsys 0.61 once `slimmed` is updated, so cargo
/// drops that release from the lockfile.
#[tokio::test]
async fn a_refresh_keeps_a_release_only_an_unrelated_crate_still_uses() {
    let dependencies = [("slimmed", "1.54"), ("strict-old", "1"), ("ranged", "1")];
    let project = Project::locked(&dependencies, "slimmed", "1.55.0");
    let before = project.lock("");
    assert_eq!(before.resolved("ranged", "winsys"), ["0.61.2"]);

    project.refresh(&[], None).await;

    let after = project.lock("");
    assert_eq!(after.versions("slimmed"), ["1.55.1"]);
    assert_eq!(after.without("slimmed"), before.without("slimmed"));
    project.assert_in_sync("");
}

#[tokio::test]
async fn a_cooldown_hold_changes_only_the_crate_it_holds() {
    let dependencies = [("runtime", "1.54.2"), ("strict-old", "1"), ("ranged", "1")];
    let project = Project::locked(&dependencies, "runtime", "1.54.2");
    let before = project.lock("");
    assert_eq!(before.resolved("ranged", "winsys"), ["0.61.2"]);

    let report = project
        .refresh(&["--min-age", "7d"], Some(("runtime", "1.55.1")))
        .await;

    assert_eq!(report["lockfile_holds"][0]["to"], "1.55.0", "{report}");
    let after = project.lock("");
    assert_eq!(after.versions("runtime"), ["1.55.0"]);
    assert_eq!(after.without("runtime"), before.without("runtime"));
    project.assert_in_sync("");
}

#[tokio::test]
async fn raising_a_crate_leaves_other_crates_on_the_release_they_had() {
    let dependencies = [("winsys", "0.61"), ("strict-old", "1"), ("ranged", "1")];
    let project = Project::locked(&dependencies, "winsys", "0.61.2");
    assert_eq!(project.lock("").resolved("ranged", "winsys"), ["0.61.2"]);

    project.refresh(&[], None).await;

    let after = project.lock("");
    assert_eq!(after.resolved("t", "winsys"), ["0.101.0"]);
    assert_eq!(after.resolved("strict-old", "winsys"), ["0.52.0"]);
    assert_eq!(after.resolved("ranged", "winsys"), ["0.61.2"]);
    project.assert_in_sync("");
}

#[tokio::test]
async fn a_security_fix_does_not_bring_the_vulnerable_release_back() {
    let dependencies = [("winsys", "0.61"), ("strict-old", "1"), ("ranged", "1")];
    let project = Project::locked(&dependencies, "winsys", "0.61.2");
    assert_eq!(project.lock("").resolved("ranged", "winsys"), ["0.61.2"]);

    project
        .fix_audit(Advisory {
            package: "winsys",
            vulnerable: "0.61.2",
            fixed: "0.101.0",
        })
        .await;

    let after = project.lock("");
    assert_eq!(after.resolved("t", "winsys"), ["0.101.0"]);
    assert_eq!(after.versions("winsys"), ["0.52.0", "0.101.0"]);
    project.assert_in_sync("");
}

#[tokio::test]
async fn a_transitive_security_fix_changes_only_the_vulnerable_crate() {
    let dependencies = [("needs-runtime", "1"), ("strict-old", "1"), ("ranged", "1")];
    let project = Project::locked(&dependencies, "runtime", "1.55.0");
    let before = project.lock("");
    assert_eq!(before.versions("runtime"), ["1.55.0"]);
    assert_eq!(before.resolved("ranged", "winsys"), ["0.61.2"]);

    project
        .fix_audit(Advisory {
            package: "runtime",
            vulnerable: "1.55.0",
            fixed: "1.55.1",
        })
        .await;

    let after = project.lock("");
    assert_eq!(after.versions("runtime"), ["1.55.1"]);
    assert_eq!(after.without("runtime"), before.without("runtime"));
    project.assert_in_sync("");
}

#[tokio::test]
async fn a_move_cargo_insists_on_stays_and_costs_no_other_crate_its_release() {
    let dependencies = [
        ("claims-win", "1.0"),
        ("strict-old", "1"),
        ("strict-old-rand", "1"),
        ("ranged", "1"),
        ("ranged-rand", "1"),
    ];
    let project = Project::locked(&dependencies, "claims-win", "1.1.0");
    let before = project.lock("");
    assert_eq!(before.resolved("ranged", "winsys"), ["0.61.2"]);
    assert_eq!(before.resolved("ranged-rand", "randsys"), ["0.3.0"]);

    project.refresh(&[], None).await;

    let after = project.lock("");
    assert_eq!(after.versions("claims-win"), ["1.1.1"]);
    assert_eq!(after.resolved("ranged", "winsys"), ["0.52.0"]);
    assert_eq!(after.resolved("ranged-rand", "randsys"), ["0.3.0"]);
    project.assert_in_sync("");
}

#[tokio::test]
async fn a_nested_workspace_changes_only_the_crate_the_refresh_is_for() {
    let project = Project::locked(&[("runtime", "1.54")], "runtime", "1.55.0");
    let requirements = [("runtime", "1.54"), ("strict-old", "1"), ("ranged", "1")];
    project.nest("fuzz", &requirements, "runtime", "1.54.2");
    let before = project.lock("fuzz");
    assert_eq!(before.resolved("ranged", "winsys"), ["0.61.2"]);

    let report = project.refresh(&[], None).await;

    assert_eq!(
        report["nested_lockfiles"][0]["status"], "synced",
        "{report}"
    );
    let after = project.lock("fuzz");
    assert_eq!(after.versions("runtime"), ["1.55.1"]);
    assert_eq!(after.without("runtime"), before.without("runtime"));
    project.assert_in_sync("fuzz");
}

/// `fuzz` uses the crate on another release line than the root does, and the
/// refresh is for the root's.
#[tokio::test]
async fn a_nested_workspace_keeps_its_own_release_of_the_crate_the_refresh_is_for() {
    let project = Project::locked(&[("twolines", "2.0.0")], "twolines", "2.0.0");
    project.nest("fuzz", &[("twolines", "1.0.0")], "twolines", "1.0.0");
    let hold = ["update", "-p", "twolines@2.0.1", "--precise", "2.0.0"];
    project.cargo("fuzz", &hold);
    assert_eq!(
        project.lock("fuzz").versions("twolines"),
        ["1.0.0", "2.0.0"]
    );

    let report = project.refresh(&[], None).await;

    assert_eq!(project.lock("").versions("twolines"), ["2.0.1"]);
    assert_eq!(
        project.lock("fuzz").versions("twolines"),
        ["1.0.0", "2.0.1"],
        "{report}"
    );
    project.assert_in_sync("fuzz");
}

/// The root moves off a release line below the one `fuzz` uses to one above it.
#[tokio::test]
async fn a_nested_workspace_keeps_its_own_release_when_the_root_leaps_over_it() {
    let project = Project::with_member(
        "\n[workspace.dependencies]\nthreelines = \"1.0.0\"\n",
        "threelines = { workspace = true }",
    );
    project.nest("fuzz", &[("threelines", "2.0.0")], "threelines", "2.0.0");
    assert_eq!(
        project.lock("fuzz").versions("threelines"),
        ["1.0.0", "2.0.0"]
    );

    let report = project.refresh(&[], None).await;

    assert_eq!(project.lock("").versions("threelines"), ["3.0.0"]);
    assert_eq!(
        project.lock("fuzz").versions("threelines"),
        ["2.0.0", "3.0.0"],
        "{report}"
    );
    project.assert_in_sync("fuzz");
}

#[tokio::test]
async fn a_nested_workspace_follows_a_requirement_only_a_member_has() {
    let project = Project::with_member("", "twolines = \"2.0.0\"");
    let hold = ["update", "-p", "twolines@2.0.1", "--precise", "2.0.0"];
    project.cargo("", &hold);
    project.nest("fuzz", &[("twolines", "1.0.0")], "twolines", "1.0.0");
    project.cargo("fuzz", &hold);
    assert_eq!(
        project.lock("fuzz").versions("twolines"),
        ["1.0.0", "2.0.0"]
    );

    let report = project.refresh_for(&["t/Cargo.toml"], None).await;

    assert_eq!(project.lock("").versions("twolines"), ["2.0.1"]);
    assert_eq!(
        project.lock("fuzz").versions("twolines"),
        ["1.0.0", "2.0.1"],
        "{report}"
    );
    project.assert_in_sync("fuzz");
}

#[tokio::test]
async fn a_nested_workspace_without_the_crate_the_refresh_is_for_is_in_sync() {
    let project = Project::new();
    project.write_manifest("", "t", &[]);
    project.require("", "\n[dev-dependencies]\nruntime = \"1.54\"");
    project.lock_at("", "runtime", "1.54.2");
    project.nest("fuzz", &[("ranged", "1")], "ranged", "1.0.0");
    let before = project.lock("fuzz");
    assert!(before.versions("runtime").is_empty());

    let report = project.refresh(&[], None).await;

    assert_eq!(project.lock("").versions("runtime"), ["1.55.1"]);
    assert_eq!(
        report["nested_lockfiles"][0]["status"], "synced",
        "{report}"
    );
    assert_eq!(project.lock("fuzz").0, before.0);
}

#[tokio::test]
async fn a_nested_workspace_keeps_a_release_the_raised_requirement_admits() {
    let project = Project::locked(&[("runtime", "1.54")], "runtime", "1.54.2");
    project.nest("fuzz", &[("runtime", "1.54")], "runtime", "1.55.0");
    let before = project.lock("fuzz");

    let report = project.refresh(&[], None).await;

    assert_eq!(project.lock("").versions("runtime"), ["1.55.1"]);
    assert_eq!(
        report["nested_lockfiles"][0]["status"], "synced",
        "{report}"
    );
    assert_eq!(project.lock("fuzz").0, before.0);
    project.assert_in_sync("fuzz");
}

#[tokio::test]
async fn a_nested_workspace_keeps_to_the_cooldown() {
    let project = Project::locked(&[("runtime", "1.54")], "runtime", "1.54.2");
    let requirements = [("strict-old", "1"), ("ranged", "1"), ("needs-runtime", "1")];
    project.nest("fuzz", &requirements, "runtime", "1.54.2");
    let before = project.lock("fuzz");
    assert_eq!(before.resolved("ranged", "winsys"), ["0.61.2"]);

    let report = project
        .refresh(&["--min-age", "7d"], Some(("runtime", "1.55.1")))
        .await;

    assert_eq!(project.lock("").versions("runtime"), ["1.55.0"]);
    let after = project.lock("fuzz");
    assert_eq!(after.versions("runtime"), ["1.55.0"], "{report}");
    assert_eq!(after.without("runtime"), before.without("runtime"));
    let held: Vec<&str> = report["lockfile_holds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hold| hold["lockfile"].as_str().unwrap())
        .collect();
    assert_eq!(held, ["Cargo.lock", "fuzz/Cargo.lock"], "{report}");
    project.assert_in_sync("fuzz");
}
