//! `upd gitlab org summary`: the last job of a lock pipeline that lets some
//! projects fail.
//!
//! With `UPD_MAX_FAILED_PROJECTS` above zero, the jobs of the lock pipeline
//! may fail without failing it, and this job decides the pipeline's result.
//! It counts projects rather than jobs: when a project's `prepare` fails,
//! GitLab still starts the lane's other two jobs, which then fail as well.
//!
//! A pipeline whose `organization-run` left no report, or ended other than
//! its report says, did not do its work. That is never counted against the
//! limit; it fails the pipeline.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use super::Error;
use super::api::Client;
use super::org::{self, OrgSettings};
use super::plan::{self, ORGANIZATION_RUN};
use super::run::Lane;

/// The parts of the plan job's report this job reads.
#[derive(Deserialize)]
struct Planned {
    group: String,
    counts: Counts,
    handed_off: Vec<PlannedProject>,
}

#[derive(Deserialize)]
struct Counts {
    projects: usize,
}

#[derive(Deserialize)]
struct PlannedProject {
    id: u64,
    path: String,
    lanes: Vec<Lane>,
}

/// One lane that did not finish.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub lane: Lane,
    /// The first job of the lane that did not succeed.
    pub job: String,
    /// The job's status, or `missing` for a job the pipeline does not have.
    pub status: String,
    pub url: Option<String>,
    /// Why, where the job's report says so.
    pub message: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FailedProject {
    pub id: u64,
    pub path: String,
    pub failures: Vec<Failure>,
}

/// What the lock pipeline's jobs came to.
#[derive(Debug)]
pub struct Summary {
    pub group: String,
    /// Projects listed in the group, or in its shard.
    pub projects: usize,
    pub max_failed_projects: usize,
    /// In project id order.
    pub failed: Vec<FailedProject>,
    /// Why the run itself is broken, whatever the projects did.
    pub run_error: Option<String>,
}

impl Summary {
    /// Whether the pipeline should fail.
    pub fn is_failure(&self) -> bool {
        self.run_error.is_some() || self.failed.len() > self.max_failed_projects
    }

    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "command": "gitlab org summary",
            "group": self.group,
            "max_failed_projects": self.max_failed_projects,
            "counts": {"projects": self.projects, "failed": self.failed.len()},
            "failed": self.failed.iter().map(|project| json!({
                "id": project.id,
                "path": project.path,
                "failures": project.failures.iter().map(Failure::to_json).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        });
        if let Some(error) = &self.run_error {
            value["run_error"] = json!(error);
        }
        value
    }

    pub fn render_text(&self) -> String {
        let mut lines = Vec::new();
        for project in &self.failed {
            for failure in &project.failures {
                let lane = match failure.lane {
                    Lane::Ordinary => "",
                    Lane::Major => " (major lane)",
                };
                let detail = [failure.message.as_deref(), failure.url.as_deref()]
                    .into_iter()
                    .flatten()
                    .map(|text| format!(": {text}"))
                    .collect::<String>();
                lines.push(format!(
                    "{}{lane}: {} {}{detail}",
                    project.path, failure.job, failure.status
                ));
            }
        }
        if let Some(error) = &self.run_error {
            lines.push(format!("The run itself failed: {error}"));
        }
        lines.push(format!(
            "{} of {} projects in {} failed; UPD_MAX_FAILED_PROJECTS allows {}.",
            self.failed.len(),
            self.projects,
            self.group,
            self.max_failed_projects
        ));
        lines.join("\n")
    }
}

impl Failure {
    fn to_json(&self) -> Value {
        let mut value = json!({"lane": self.lane, "job": self.job, "status": self.status});
        if let Some(url) = &self.url {
            value["url"] = json!(url);
        }
        if let Some(message) = &self.message {
            value["message"] = json!(message);
        }
        value
    }
}

/// Sums up the pipeline this job runs in. `plan_report` is the report of
/// `gitlab org plan`, `run_report` that of the pipeline's `organization-run`.
pub async fn summary(
    settings: &OrgSettings,
    plan_report: &Path,
    run_report: &Path,
) -> Result<Summary, Error> {
    let project = settings.central_project.ok_or_else(|| {
        Error::Input("CI_PROJECT_ID is not set: GitLab CI provides it".to_string())
    })?;
    let pipeline = settings.pipeline_id.as_deref().ok_or_else(|| {
        Error::Input("CI_PIPELINE_ID is not set: GitLab CI provides it".to_string())
    })?;
    let planned = fs::read(plan_report)
        .map_err(|error| Error::Io(format!("cannot read {}: {error}", plan_report.display())))?;
    let planned: Planned = serde_json::from_slice(&planned).map_err(|error| {
        Error::Refused(format!(
            "{} is not a report of gitlab org plan: {error}",
            plan_report.display()
        ))
    })?;
    let run_report = fs::read(run_report)
        .map_err(|error| error.to_string())
        .and_then(|text| serde_json::from_slice(&text).map_err(|error| error.to_string()));
    let jobs = Client::new(&settings.api_url, &settings.token)?
        .pipeline_jobs(project, pipeline)
        .await?;
    Ok(sum_up(
        planned,
        &jobs,
        run_report,
        settings.max_failed_projects,
    ))
}

fn sum_up(
    planned: Planned,
    jobs: &[Value],
    run_report: Result<Value, String>,
    max_failed_projects: usize,
) -> Summary {
    let job = |name: &str| jobs.iter().find(|job| job["name"].as_str() == Some(name));
    let status = |job: Option<&Value>| match job {
        Some(job) => job["status"].as_str().unwrap_or("unknown").to_string(),
        None => "missing".to_string(),
    };
    let url = |job: Option<&Value>| Some(job?["web_url"].as_str()?.to_string());

    let mut failed: BTreeMap<u64, FailedProject> = BTreeMap::new();
    let mut fail = |id: u64, path: &str, failure: Failure| {
        failed
            .entry(id)
            .or_insert_with(|| FailedProject {
                id,
                path: path.to_string(),
                failures: Vec::new(),
            })
            .failures
            .push(failure);
    };
    for project in &planned.handed_off {
        for lane in &project.lanes {
            let first = plan::lane_jobs(project.id, *lane)
                .into_iter()
                .find(|name| status(job(name)) != "success");
            if let Some(name) = first {
                let job = job(&name);
                fail(
                    project.id,
                    &project.path,
                    Failure {
                        lane: *lane,
                        status: status(job),
                        url: url(job),
                        message: None,
                        job: name,
                    },
                );
            }
        }
    }

    let run = job(ORGANIZATION_RUN);
    let run_status = status(run);
    let reported = run_report.and_then(|report| {
        org::reported_failures(&report).ok_or_else(|| "it lists no projects".to_string())
    });
    let run_error = match (run_status.as_str(), reported) {
        ("success" | "failed", Err(error)) => Some(format!(
            "{ORGANIZATION_RUN} ended as {run_status} without a readable report ({error})"
        )),
        ("failed", Ok(reported)) if reported.is_empty() => Some(format!(
            "{ORGANIZATION_RUN} failed although its report names no failed project"
        )),
        ("success" | "failed", Ok(reported)) => {
            for failure in reported {
                fail(
                    failure.id,
                    &failure.path,
                    Failure {
                        lane: failure.lane,
                        job: ORGANIZATION_RUN.to_string(),
                        status: "failed".to_string(),
                        url: url(run),
                        message: Some(failure.message),
                    },
                );
            }
            None
        }
        _ => Some(format!(
            "{ORGANIZATION_RUN} did not finish: its status is {run_status}"
        )),
    };
    Summary {
        group: planned.group,
        projects: planned.counts.projects,
        max_failed_projects,
        failed: failed.into_values().collect(),
        run_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned() -> Planned {
        serde_json::from_value(json!({
            "command": "gitlab org plan",
            "group": "acme",
            "counts": {"projects": 5},
            "handed_off": [
                {"id": 11, "path": "acme/app", "lanes": ["ordinary"]},
                {"id": 12, "path": "acme/lib", "lanes": ["ordinary", "major"]},
            ],
        }))
        .unwrap()
    }

    /// Every job of the planned pipeline, successful unless `statuses` says
    /// otherwise; a `missing` one is left out.
    fn jobs(statuses: &[(&str, &str)]) -> Vec<Value> {
        let status = |name: &str| {
            statuses
                .iter()
                .find(|(job, _)| *job == name)
                .map_or("success", |(_, status)| *status)
        };
        planned()
            .handed_off
            .iter()
            .flat_map(|project| {
                project
                    .lanes
                    .iter()
                    .flat_map(|lane| plan::lane_jobs(project.id, *lane))
            })
            .chain([ORGANIZATION_RUN.to_string()])
            .filter(|name| status(name) != "missing")
            .map(|name| {
                json!({
                    "name": name,
                    "status": status(&name),
                    "web_url": format!("https://gitlab.example.test/jobs/{name}"),
                })
            })
            .collect()
    }

    fn report(projects: Value) -> Result<Value, String> {
        Ok(json!({"command": "gitlab org run", "projects": projects}))
    }

    fn failed_paths(summary: &Summary) -> Vec<&str> {
        summary
            .failed
            .iter()
            .map(|project| project.path.as_str())
            .collect()
    }

    #[test]
    fn a_lane_counts_once_and_names_the_job_that_failed_first() {
        let summary = sum_up(
            planned(),
            &jobs(&[
                ("prepare-11", "failed"),
                ("lock-11", "failed"),
                ("publish-11", "failed"),
            ]),
            report(json!([])),
            1,
        );
        assert_eq!(
            summary.failed,
            [FailedProject {
                id: 11,
                path: "acme/app".to_string(),
                failures: vec![Failure {
                    lane: Lane::Ordinary,
                    job: "prepare-11".to_string(),
                    status: "failed".to_string(),
                    url: Some("https://gitlab.example.test/jobs/prepare-11".to_string()),
                    message: None,
                }],
            }]
        );
        assert!(!summary.is_failure());
    }

    #[test]
    fn both_lanes_of_a_project_are_one_failed_project() {
        let summary = sum_up(
            planned(),
            &jobs(&[("lock-12", "failed"), ("publish-12-major", "canceled")]),
            report(json!([])),
            1,
        );
        assert_eq!(failed_paths(&summary), ["acme/lib"]);
        assert_eq!(summary.failed[0].failures.len(), 2);
        assert!(!summary.is_failure());
        let text = summary.render_text();
        assert!(
            text.contains("acme/lib (major lane): publish-12-major canceled: https://"),
            "{text}"
        );
    }

    #[test]
    fn the_limit_is_the_last_number_of_failed_projects_that_passes() {
        let run = |limit| {
            sum_up(
                planned(),
                &jobs(&[
                    ("publish-11", "failed"),
                    ("prepare-12", "missing"),
                    (ORGANIZATION_RUN, "failed"),
                ]),
                report(json!([
                    {"id": 13, "path": "acme/site", "state": "failed", "error": {"message": "boom"}},
                    {"id": 14, "path": "acme/ok", "state": "processed"},
                ])),
                limit,
            )
        };
        let summary = run(3);
        assert_eq!(
            failed_paths(&summary),
            ["acme/app", "acme/lib", "acme/site"]
        );
        assert_eq!(summary.failed[1].failures[0].status, "missing");
        assert!(!summary.is_failure());
        assert!(run(2).is_failure());
    }

    #[test]
    fn a_broken_organization_run_fails_whatever_the_limit() {
        for (status, report) in [
            ("failed", Err("No such file".to_string())),
            ("success", Err("No such file".to_string())),
            ("success", Ok(json!({"command": "gitlab org run"}))),
            ("failed", report(json!([]))),
            ("canceled", report(json!([]))),
            ("missing", report(json!([]))),
        ] {
            let case = format!("{status} {report:?}");
            let summary = sum_up(
                planned(),
                &jobs(&[(ORGANIZATION_RUN, status)]),
                report,
                usize::MAX,
            );
            assert!(summary.is_failure(), "{case}");
            assert!(summary.failed.is_empty(), "{case}");
            assert!(summary.to_json()["run_error"].is_string(), "{case}");
        }
    }
}
