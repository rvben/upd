//! Undoing the downgrades a targeted `cargo update` leaves in `Cargo.lock`.
//!
//! `cargo update -p runtime` on a lockfile that meets every requirement
//! unlocks `runtime` and every crate below it, then prefers the releases that
//! are still locked. A crate that accepts a range
//! (`windows-sys = ">=0.52, <0.62"`) and was resolved to an unlocked copy is
//! therefore moved to an older copy that stayed locked for another crate,
//! although neither it nor its requirement changed. `--precise` does the same,
//! as does raising a direct requirement on such a ranged dependency.
//!
//! [`undo_downgrades`] compares the lockfile with what it was before the
//! command and points such a crate back at the release line it had. Cargo
//! resolves every repaired lockfile again, and a repair stands only when cargo
//! keeps it as written.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use colored::Colorize;
use toml_edit::{Array, DocumentMut, Table, value};

use crate::config::normalize_package_name;
use crate::lockfile::{cargo_compat_key, containing_dir, tool_command};
use crate::path_display::display_path;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PackageId {
    name: String,
    version: String,
    /// `None` for a workspace member or path dependency.
    source: Option<String>,
}

impl PackageId {
    fn same_crate(&self, other: &Self) -> bool {
        self.name == other.name && self.source == other.source
    }

    /// The source as a dependency edge names it.
    fn edge_source(&self) -> Option<&str> {
        self.source.as_deref().map(without_commit)
    }

    fn older_than(&self, other: &Self) -> bool {
        match (
            semver::Version::parse(&self.version),
            semver::Version::parse(&other.version),
        ) {
            (Ok(this), Ok(other)) => this < other,
            _ => false,
        }
    }
}

/// `source` without the commit a git package is locked at, which cargo records
/// in the package's own entry only.
fn without_commit(source: &str) -> &str {
    source.split_once('#').map_or(source, |(url, _)| url)
}

/// Every locked package with the packages it resolves to.
type Graph = BTreeMap<PackageId, BTreeSet<PackageId>>;

/// The graph a `Cargo.lock` records, or `None` when it cannot be parsed or
/// one of its edges does not name exactly one locked package.
fn parse(content: &str) -> Option<Graph> {
    #[derive(serde::Deserialize)]
    struct Lock {
        #[serde(default)]
        package: Vec<Package>,
    }
    #[derive(serde::Deserialize)]
    struct Package {
        name: String,
        version: String,
        source: Option<String>,
        #[serde(default)]
        dependencies: Vec<String>,
    }

    let lock: Lock = toml::from_str(content).ok()?;
    let ids: Vec<PackageId> = lock
        .package
        .iter()
        .map(|package| PackageId {
            name: package.name.clone(),
            version: package.version.clone(),
            source: package.source.clone(),
        })
        .collect();
    let find = |edge: &str| {
        let mut parts = edge.splitn(3, ' ');
        let name = parts.next()?;
        let version = parts.next();
        let source = parts
            .next()
            .map(|source| without_commit(source.trim_matches(['(', ')'])));
        let named: Vec<&PackageId> = ids
            .iter()
            .filter(|id| {
                id.name == name
                    && version.is_none_or(|version| version == id.version)
                    && source.is_none_or(|source| id.edge_source() == Some(source))
            })
            .collect();
        if let [only] = named[..] {
            return Some(only.clone());
        }
        // Among packages of one version, the edge without a source is the one
        // to the package that has none.
        version?;
        let mut local = named.into_iter().filter(|id| id.source.is_none());
        let found = local.next()?;
        local.next().is_none().then(|| found.clone())
    };
    lock.package
        .iter()
        .zip(&ids)
        .map(|(package, id)| {
            let edges = package.dependencies.iter().map(|edge| find(edge));
            Some((id.clone(), edges.collect::<Option<_>>()?))
        })
        .collect()
}

/// An unchanged package that no longer resolves to `from`.
#[derive(Debug, PartialEq, Eq)]
struct Lowered {
    owner: PackageId,
    from: PackageId,
    /// The older release that took the place of `from`, or `None` when the
    /// package already resolved to that one as well.
    to: Option<PackageId>,
}

/// The edges of packages in both graphs that moved to an older release.
fn lowered_edges(before: &Graph, after: &Graph) -> Vec<Lowered> {
    let mut lowered = Vec::new();
    for (owner, now) in after {
        let Some(was) = before.get(owner) else {
            continue;
        };
        let mut gained: Vec<&PackageId> = now.difference(was).collect();
        for from in was.difference(now) {
            if gained
                .iter()
                .any(|id| id.same_crate(from) && from.older_than(id))
            {
                continue;
            }
            let replacement = gained
                .iter()
                .position(|id| id.same_crate(from) && id.older_than(from));
            let to = replacement.map(|index| gained.remove(index).clone());
            if to.is_some()
                || now
                    .iter()
                    .any(|id| id.same_crate(from) && id.older_than(from))
            {
                lowered.push(Lowered {
                    owner: owner.clone(),
                    from: from.clone(),
                    to,
                });
            }
        }
    }
    lowered
}

/// The entry of `graph` on the release line of `id`. A line the graph does not
/// have is taken from `before` with everything below it. `None` when that
/// would bring back a release of a crate in `leaving`.
fn settle(
    graph: &mut Graph,
    before: &Graph,
    id: &PackageId,
    leaving: &BTreeSet<String>,
) -> Option<PackageId> {
    let leaves = leaving.contains(&normalize_package_name(&id.name));
    let line = cargo_compat_key(&id.version);
    if let Some(locked) = graph
        .keys()
        .find(|locked| locked.same_crate(id) && cargo_compat_key(&locked.version) == line)
    {
        return (!leaves || locked != id).then(|| locked.clone());
    }
    if leaves {
        return None;
    }
    let below = before.get(id)?;
    // Present before its own dependencies are settled, so a cycle ends here.
    graph.insert(id.clone(), BTreeSet::new());
    let edges = below
        .iter()
        .map(|dependency| settle(graph, before, dependency, leaving))
        .collect::<Option<_>>()?;
    graph.insert(id.clone(), edges);
    Some(id.clone())
}

/// `graph` with `edge` back on the release line it had, or `None` when there
/// is nothing to put back.
fn rewired(
    graph: &Graph,
    before: &Graph,
    edge: &Lowered,
    leaving: &BTreeSet<String>,
) -> Option<Graph> {
    let mut graph = graph.clone();
    let target = settle(&mut graph, before, &edge.from, leaving)?;
    let edges = graph.get_mut(&edge.owner)?;
    if let Some(to) = &edge.to {
        edges.remove(to);
    }
    // The only release left on that line is the one cargo chose.
    if !edges.insert(target.clone()) || edge.to.as_ref() == Some(&target) {
        return None;
    }
    Some(graph)
}

fn id_of(table: &Table) -> Option<PackageId> {
    let field = |key: &str| Some(table.get(key)?.as_str()?.to_string());
    Some(PackageId {
        name: field("name")?,
        version: field("version")?,
        source: field("source"),
    })
}

/// `after` as a lockfile that records `graph`, with the entries it lacks
/// copied from `before`. Cargo puts it in its canonical form.
fn render(after: &str, before: &str, graph: &Graph) -> Option<String> {
    let mut document: DocumentMut = after.parse().ok()?;
    let earlier: DocumentMut = before.parse().ok()?;
    let packages = document.get_mut("package")?.as_array_of_tables_mut()?;
    let locked: BTreeSet<PackageId> = packages.iter().filter_map(id_of).collect();
    for table in earlier.get("package")?.as_array_of_tables()? {
        let id = id_of(table)?;
        if graph.contains_key(&id) && !locked.contains(&id) {
            packages.push(table.clone());
        }
    }
    for table in packages.iter_mut() {
        let edges = graph.get(&id_of(table)?)?;
        if edges.is_empty() {
            table.remove("dependencies");
            continue;
        }
        let edges: Array = edges
            .iter()
            .map(|edge| {
                let twins = graph
                    .keys()
                    .filter(|id| id.name == edge.name && id.version == edge.version);
                match edge.edge_source() {
                    Some(source) if twins.count() > 1 => {
                        format!("{} {} ({source})", edge.name, edge.version)
                    }
                    _ => format!("{} {}", edge.name, edge.version),
                }
            })
            .collect();
        table.insert("dependencies", value(edges));
    }
    Some(document.to_string())
}

/// Write `text` to `lock_path` and have cargo resolve it. Returns the lockfile
/// in cargo's own form when it records `graph`, from which only entries nothing
/// depends on any more may be missing. `None` when cargo refused the repair or
/// resolved something differently.
fn resolve(lock_path: &Path, text: &str, graph: &Graph, verbose: bool) -> Option<String> {
    let dir = containing_dir(lock_path);
    if verbose {
        println!(
            "{}",
            format!(
                "Keeping unrelated crates at their release with `cargo update --workspace` in {}...",
                display_path(dir)
            )
            .cyan()
        );
    }
    std::fs::write(lock_path, text).ok()?;
    let output = tool_command("cargo")
        .args(["update", "--workspace"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let content = std::fs::read_to_string(lock_path).ok()?;
    parse(&content)?
        .iter()
        .all(|(id, edges)| graph.get(id) == Some(edges))
        .then_some(content)
}

/// Put crates the `cargo update` just run at `lock_path` had no reason to move
/// back on the release line they had in `before`, the lockfile's bytes from
/// before that command.
///
/// `leaving` names the crates whose locked release the command replaced for
/// good, such as a vulnerable one: that release is never brought back.
///
/// A move cargo insists on stays as cargo made it. The error is for a lockfile
/// that could not be put back to what cargo made of it.
pub(crate) fn undo_downgrades(
    lock_path: &Path,
    before: &[u8],
    leaving: &[String],
    verbose: bool,
) -> Result<(), String> {
    let (Ok(before), Ok(after)) = (
        std::str::from_utf8(before),
        std::fs::read_to_string(lock_path),
    ) else {
        return Ok(());
    };
    let (Some(old), Some(new)) = (parse(before), parse(&after)) else {
        return Ok(());
    };
    let leaving: BTreeSet<String> = leaving
        .iter()
        .map(|name| normalize_package_name(name))
        .collect();

    let mut all = new.clone();
    let mut edges = lowered_edges(&old, &new);
    edges.retain(|edge| match rewired(&all, &old, edge, &leaving) {
        Some(graph) => {
            all = graph;
            true
        }
        None => false,
    });
    if edges.is_empty() {
        return Ok(());
    }

    let attempt = |graph: &Graph| {
        let text = render(&after, before, graph)?;
        resolve(lock_path, &text, graph, verbose)
    };
    if attempt(&all).is_some() {
        return Ok(());
    }
    let mut settled = after.clone();
    // One move cargo insists on must not cost the others their repair.
    if edges.len() > 1 {
        let mut graph = new;
        for edge in &edges {
            let Some(next) = rewired(&graph, &old, edge, &leaving) else {
                continue;
            };
            if let Some(content) = attempt(&next) {
                settled = content;
                graph = next;
            }
        }
    }
    std::fs::write(lock_path, settled).map_err(|e| {
        format!(
            "{} could not be put back after a repair cargo did not keep: {e}",
            display_path(lock_path)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

    fn id(name: &str, version: &str) -> PackageId {
        PackageId {
            name: name.to_string(),
            version: version.to_string(),
            source: Some(CRATES_IO.to_string()),
        }
    }

    /// A lockfile of crates.io entries, given as `(name, version, edges)`.
    fn lock(packages: &[(&str, &str, &[&str])]) -> String {
        let mut lock = String::from("# Generated by Cargo.\nversion = 4\n");
        for (name, version, edges) in packages {
            lock.push_str(&format!(
                "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{CRATES_IO}\"\nchecksum = \"{name}-{version}\"\n"
            ));
            if !edges.is_empty() {
                lock.push_str(&format!("dependencies = {edges:?}\n"));
            }
        }
        lock
    }

    fn graph(packages: &[(&str, &str, &[&str])]) -> Graph {
        parse(&lock(packages)).unwrap()
    }

    fn lowered(before: &[(&str, &str, &[&str])], after: &[(&str, &str, &[&str])]) -> Vec<Lowered> {
        lowered_edges(&graph(before), &graph(after))
    }

    #[test]
    fn edges_name_a_package_by_name_version_and_source() {
        let git = "git+https://example.com/a?rev=0000";
        let content = format!(
            "{}\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\n\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsource = \"{git}#0000\"\n",
            lock(&[
                ("a", "1.0.0", &[]),
                ("b", "1.0.0", &[]),
                ("b", "2.0.0", &[]),
                ("c", "1.0.0", &[]),
                (
                    "owner",
                    "1.0.0",
                    &[&format!("a 1.0.0 ({git})"), "a 1.0.0", "b 2.0.0", "c"]
                ),
            ])
        );

        let graph = parse(&content).unwrap();

        let from = |source: Option<String>| PackageId {
            source,
            ..id("a", "1.0.0")
        };
        assert_eq!(
            graph[&id("owner", "1.0.0")],
            BTreeSet::from([
                from(Some(format!("{git}#0000"))),
                from(None),
                id("b", "2.0.0"),
                id("c", "1.0.0")
            ])
        );
        // Written back, only the edge two sources share the version of needs
        // its source.
        let written = render(&content, &content, &graph).unwrap();
        assert_eq!(parse(&written).as_ref(), Some(&graph));
        for edge in [
            &format!("\"a 1.0.0 ({git})\""),
            "\"a 1.0.0\"",
            "\"b 2.0.0\"",
        ] {
            assert!(written.contains(edge), "{edge} in {written}");
        }
    }

    #[test]
    fn a_lockfile_with_an_edge_that_names_no_single_package_has_no_graph() {
        for edge in ["gone", "b", "b 3.0.0"] {
            let content = lock(&[
                ("b", "1.0.0", &[]),
                ("b", "2.0.0", &[]),
                ("owner", "1.0.0", &[edge]),
            ]);
            assert_eq!(parse(&content), None, "{edge}");
        }
        assert_eq!(parse("not a lockfile"), None);
    }

    #[test]
    fn only_a_move_of_an_unchanged_crate_to_an_older_release_is_a_downgrade() {
        let before: &[(&str, &str, &[&str])] = &[
            ("sys", "0.52.0", &[]),
            ("sys", "0.61.2", &[]),
            ("owner", "1.0.0", &["sys 0.61.2"]),
        ];
        let owned = |version: &str, edges: &[&str]| {
            lowered(
                before,
                &[
                    ("sys", "0.52.0", &[]),
                    ("sys", "0.61.2", &[]),
                    ("sys", "0.62.0", &[]),
                    ("owner", version, edges),
                ],
            )
        };

        assert_eq!(
            owned("1.0.0", &["sys 0.52.0"]),
            [Lowered {
                owner: id("owner", "1.0.0"),
                from: id("sys", "0.61.2"),
                to: Some(id("sys", "0.52.0")),
            }]
        );
        assert_eq!(owned("1.0.0", &["sys 0.61.2"]), []);
        assert_eq!(owned("1.0.0", &["sys 0.62.0"]), []);
        assert_eq!(owned("1.0.0", &[]), []);
        assert_eq!(
            owned("1.0.1", &["sys 0.52.0"]),
            [],
            "a new release of the owner may well need the older one"
        );
    }

    #[test]
    fn versions_are_compared_as_versions() {
        let before = &[("owner", "1.0.0", &["sys"][..]), ("sys", "0.100.0", &[])];
        let after = &[("owner", "1.0.0", &["sys"][..]), ("sys", "0.61.2", &[])];

        assert_eq!(lowered(before, after).len(), 1);
        assert_eq!(lowered(after, before), []);
    }

    #[test]
    fn a_crate_that_used_two_releases_and_kept_the_older_one_was_downgraded() {
        let both = &[
            ("owner", "1.0.0", &["sys 0.52.0", "sys 0.61.2"][..]),
            ("sys", "0.52.0", &[]),
            ("sys", "0.61.2", &[]),
        ];
        let older = &[("owner", "1.0.0", &["sys"][..]), ("sys", "0.52.0", &[])];

        let edges = lowered(both, older);

        assert_eq!(
            edges,
            [Lowered {
                owner: id("owner", "1.0.0"),
                from: id("sys", "0.61.2"),
                to: None,
            }]
        );
        let (before, after) = (graph(both), graph(older));
        assert_eq!(
            rewired(&after, &before, &edges[0], &BTreeSet::new()),
            Some(before)
        );
    }

    /// `owner` used `sys` 0.61, which needs `link`, and was moved to 0.52.
    fn dropped(link: &str) -> (Graph, Graph, Lowered) {
        let before = graph(&[
            ("link", "0.2.1", &[]),
            ("owner", "1.0.0", &["sys 0.61.2"]),
            ("sys", "0.52.0", &[]),
            ("sys", "0.61.2", &["link"]),
        ]);
        let mut after = before.clone();
        after.remove(&id("sys", "0.61.2"));
        after.remove(&id("link", "0.2.1"));
        if !link.is_empty() {
            after.insert(id("link", link), BTreeSet::new());
        }
        let older = BTreeSet::from([id("sys", "0.52.0")]);
        after.insert(id("owner", "1.0.0"), older);
        let edge = lowered_edges(&before, &after).remove(0);
        (before, after, edge)
    }

    #[test]
    fn a_release_that_left_the_lockfile_returns_with_what_it_needs() {
        let (before, after, edge) = dropped("");
        assert_eq!(
            rewired(&after, &before, &edge, &BTreeSet::new()),
            Some(before)
        );

        // A dependency still locked on its line is used as it is now.
        let (before, after, edge) = dropped("0.2.4");
        let graph = rewired(&after, &before, &edge, &BTreeSet::new()).unwrap();
        assert_eq!(
            graph[&id("sys", "0.61.2")],
            BTreeSet::from([id("link", "0.2.4")])
        );
        assert!(!graph.contains_key(&id("link", "0.2.1")));
    }

    #[test]
    fn a_release_being_replaced_does_not_return() {
        let (before, after, edge) = dropped("");
        for name in ["sys", "link"] {
            let leaving = BTreeSet::from([name.to_string()]);
            assert_eq!(rewired(&after, &before, &edge, &leaving), None, "{name}");
        }

        // Another release on its line is no reason to stay on an older line.
        let mut after = after;
        after.insert(id("sys", "0.61.3"), BTreeSet::new());
        let leaving = BTreeSet::from(["sys".to_string()]);
        let graph = rewired(&after, &before, &edge, &leaving).unwrap();
        assert_eq!(
            graph[&id("owner", "1.0.0")],
            BTreeSet::from([id("sys", "0.61.3")])
        );
    }

    #[test]
    fn a_release_moved_back_on_its_own_line_is_what_the_command_chose() {
        let before = graph(&[("owner", "1.0.0", &["sys"]), ("sys", "1.5.1", &[])]);
        let after = graph(&[("owner", "1.0.0", &["sys"]), ("sys", "1.5.0", &[])]);
        let edge = lowered_edges(&before, &after).remove(0);

        assert_eq!(rewired(&after, &before, &edge, &BTreeSet::new()), None);
    }

    #[test]
    fn a_dependency_cycle_is_restored_whole() {
        let before = graph(&[
            ("a", "2.0.0", &["b"]),
            ("a", "1.0.0", &[]),
            ("b", "2.0.0", &["a 2.0.0"]),
            ("owner", "1.0.0", &["a 2.0.0"]),
        ]);
        let after = graph(&[("a", "1.0.0", &[]), ("owner", "1.0.0", &["a"])]);
        let edge = lowered_edges(&before, &after).remove(0);

        assert_eq!(
            rewired(&after, &before, &edge, &BTreeSet::new()),
            Some(before)
        );
    }

    #[test]
    fn a_restored_entry_keeps_its_checksum_and_the_file_its_header() {
        let (before, after) = (
            lock(&[("owner", "1.0.0", &["sys"]), ("sys", "0.61.2", &[])]),
            lock(&[("owner", "1.0.0", &["sys"]), ("sys", "0.52.0", &[])]),
        );
        let (old, new) = (parse(&before).unwrap(), parse(&after).unwrap());
        let edge = lowered_edges(&old, &new).remove(0);
        let graph = rewired(&new, &old, &edge, &BTreeSet::new()).unwrap();

        let written = render(&after, &before, &graph).unwrap();

        assert_eq!(parse(&written), Some(graph));
        assert!(written.starts_with("# Generated by Cargo.\nversion = 4\n"));
        assert!(written.contains("checksum = \"sys-0.61.2\""), "{written}");
    }

    #[test]
    fn a_repair_cargo_cannot_resolve_leaves_what_the_command_made() {
        // Without a Cargo.toml beside it, cargo refuses to touch the lockfile.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Cargo.lock");
        let before = lock(&[("owner", "1.0.0", &["sys"]), ("sys", "0.61.2", &[])]);
        let after = lock(&[("owner", "1.0.0", &["sys"]), ("sys", "0.52.0", &[])]);
        std::fs::write(&path, &after).unwrap();

        let result = undo_downgrades(&path, before.as_bytes(), &[], false);

        assert_eq!(result, Ok(()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
    }
}
