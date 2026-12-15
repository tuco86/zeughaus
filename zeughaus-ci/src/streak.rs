//! The red streak of a repository's default branch: per job, the first
//! pipeline of its current run of failures, and the last pipeline whose
//! deploy jobs all succeeded.
//!
//! Computed from the pipeline records, so `ci status` and the scheduler see
//! the same thing and a restart forgets nothing. Push, nightly and upstream
//! pipelines of the branch count; a job that a pipeline skipped or did not select
//! says nothing about it, so the streak looks past that pipeline. A
//! cancelled pipeline says nothing about the commit either and is left out
//! whole.

use crate::event::EventKind;
use crate::scheduler::{JobStatus, Pipeline, PipelineStatus};

/// One job of the default branch that failed in its latest result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Red {
    pub job: String,
    /// The first failing pipeline of the current run of failures.
    pub since: u64,
    pub since_sha: Option<String>,
    /// When that pipeline was created, in seconds since the epoch.
    pub since_created: u64,
    /// Pipelines of the branch from `since` to the newest, both included.
    pub pipelines: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Streak {
    pub red: Vec<Red>,
    /// The newest pipeline in which every deploy job (one without `on`, run
    /// only because what it needs ran, that no other job needs) succeeded,
    /// and those jobs.
    pub last_deploy: Option<(u64, Vec<String>)>,
}

/// Whether `pipeline` ran for `branch` itself: a push to it, a nightly or an
/// upstream event, both of which run at its head. A manual run has the
/// default branch as its ref and is neither: what it ran is a working tree
/// no branch holds.
pub fn is_branch(pipeline: &Pipeline, branch: &str) -> bool {
    pipeline.event.git_ref == branch
        && matches!(
            pipeline.event.kind,
            EventKind::Push | EventKind::Nightly | EventKind::Upstream
        )
}

/// The streak of `branch` over `pipelines`, the records of one repository
/// in any order. Running pipelines count with the jobs that have finished.
pub fn of_branch(pipelines: &[Pipeline], branch: &str) -> Streak {
    let mut branch_pipelines: Vec<&Pipeline> = pipelines
        .iter()
        .filter(|p| {
            is_branch(p, branch) && !p.jobs.is_empty() && p.status != PipelineStatus::Cancelled
        })
        .collect();
    branch_pipelines.sort_by_key(|p| std::cmp::Reverse(p.number));

    let mut names: Vec<&str> = branch_pipelines
        .iter()
        .flat_map(|p| p.jobs.iter().map(|j| j.def.name.as_str()))
        .collect();
    names.sort_unstable();
    names.dedup();

    let mut red = Vec::new();
    for name in names {
        let mut since = None;
        for pipeline in &branch_pipelines {
            match pipeline
                .jobs
                .iter()
                .find(|j| j.def.name == name)
                .map(|j| j.status)
            {
                Some(JobStatus::Failed) => since = Some(*pipeline),
                Some(JobStatus::Succeeded) => break,
                _ => {}
            }
        }
        if let Some(since) = since {
            red.push(Red {
                job: name.to_owned(),
                since: since.number,
                since_sha: since.sha.clone(),
                since_created: since.created,
                pipelines: branch_pipelines
                    .iter()
                    .filter(|p| p.number >= since.number)
                    .count(),
            });
        }
    }

    let last_deploy = branch_pipelines.iter().find_map(|p| {
        let needed = |name: &str| p.jobs.iter().any(|j| j.def.needs.iter().any(|n| n == name));
        let deploy: Vec<_> = p
            .jobs
            .iter()
            .filter(|j| j.def.on.is_empty() && !needed(&j.def.name))
            .collect();
        (!deploy.is_empty() && deploy.iter().all(|j| j.status == JobStatus::Succeeded)).then(|| {
            (
                p.number,
                deploy.iter().map(|j| j.def.name.clone()).collect(),
            )
        })
    });
    Streak { red, last_deploy }
}

/// `17 h`, `40 min`, `3 d`.
pub fn age(secs: u64) -> String {
    match secs {
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 48 * 3600 => format!("{} h", s / 3600),
        s => format!("{} d", s / 86_400),
    }
}

impl Red {
    /// `windows red since #138 (79e9035, 17 h, 13 pipelines)`.
    pub fn describe(&self, now: u64) -> String {
        let sha = self.since_sha.as_deref().unwrap_or("-");
        format!(
            "{} red since #{} ({}, {}, {} pipeline{})",
            self.job,
            self.since,
            &sha[..sha.len().min(7)],
            age(now.saturating_sub(self.since_created)),
            self.pipelines,
            if self.pipelines == 1 { "" } else { "s" }
        )
    }
}

impl Streak {
    /// `windows red since #138 (...); last publish #136`, or `green`.
    pub fn describe(&self, now: u64) -> String {
        if self.red.is_empty() {
            return "green".to_owned();
        }
        let mut text = self
            .red
            .iter()
            .map(|r| r.describe(now))
            .collect::<Vec<_>>()
            .join("; ");
        if let Some((number, jobs)) = &self.last_deploy {
            text.push_str(&format!("; last {} #{number}", jobs.join(", ")));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::CiEvent;
    use crate::header::JobDef;
    use crate::scheduler::{JobRecord, PipelineStatus};

    fn job(name: &str, on: &[&str], status: JobStatus) -> JobRecord {
        JobRecord {
            def: JobDef {
                name: name.to_owned(),
                file: format!("{name}.sh"),
                on: on.iter().map(|s| (*s).to_owned()).collect(),
                needs: Vec::new(),
                image: None,
                machine: None,
                platform: None,
                ignored_keys: Vec::new(),
                channels: Vec::new(),
                secrets: Vec::new(),
                env: Default::default(),
                timeout_minutes: 60,
                interpreter: "sh".to_owned(),
                state: Vec::new(),
                state_save: zeughaus_link::enlist::StateSave::Success,
                publish: false,
            },
            status,
            note: String::new(),
            code: None,
            started: None,
            assigned: None,
            transfers: Vec::new(),
            finished: None,
            runner: None,
            place: None,
            artifacts: false,
            excerpt: None,
            expected_secs: None,
            shared_with: None,
            terminal: None,
        }
    }

    fn needing(mut record: JobRecord, need: &str) -> JobRecord {
        record.def.needs = vec![need.to_owned()];
        record
    }

    fn pipeline(number: u64, git_ref: &str, windows: JobStatus, publish: JobStatus) -> Pipeline {
        let after_windows = match windows {
            JobStatus::Succeeded => JobStatus::Succeeded,
            _ => JobStatus::Skipped,
        };
        Pipeline {
            repo: "griasdi".to_owned(),
            number,
            key: String::new(),
            event: CiEvent {
                repo: "griasdi".to_owned(),
                kind: EventKind::Push,
                git_ref: git_ref.to_owned(),
                sha: None,
                actor: "test".to_owned(),
                delivery: None,
                upload: None,
                upstream: None,
                received: 0,
            },
            sha: Some(format!("{number:07}abcdef")),
            subject: String::new(),
            status: PipelineStatus::Failed,
            note: String::new(),
            created: number * 3600,
            finished: None,
            jobs: vec![
                job("check", &["push *"], JobStatus::Succeeded),
                job("windows", &["push *"], windows),
                // Runs because `windows` ran, and `publish` needs it: not a
                // deploy job of its own.
                needing(job("check-windows", &[], after_windows), "windows"),
                needing(job("publish", &[], publish), "check-windows"),
            ],
            channel: String::new(),
            cancelled: false,
            clean: false,
        }
    }

    #[test]
    fn the_streak_starts_at_the_first_failure_after_the_last_success() {
        use JobStatus::{Failed, Skipped, Succeeded};
        let pipelines = vec![
            pipeline(136, "main", Succeeded, Succeeded),
            pipeline(137, "main", Failed, Skipped),
            pipeline(138, "main", Succeeded, Succeeded),
            pipeline(139, "main", Failed, Skipped),
            // A branch's failure is not the default branch's.
            pipeline(140, "feature", Succeeded, Succeeded),
            pipeline(141, "main", Skipped, Skipped),
            pipeline(142, "main", Failed, Skipped),
        ];
        let streak = of_branch(&pipelines, "main");
        assert_eq!(streak.red.len(), 1);
        let red = &streak.red[0];
        assert_eq!(
            (red.job.as_str(), red.since, red.pipelines),
            ("windows", 139, 3)
        );
        assert_eq!(streak.last_deploy, Some((138, vec!["publish".to_owned()])));
        assert_eq!(
            streak.describe(142 * 3600 + 120),
            "windows red since #139 (0000139, 3 h, 3 pipelines); last publish #138"
        );
    }

    #[test]
    fn a_success_ends_the_streak() {
        use JobStatus::{Failed, Skipped, Succeeded};
        let pipelines = vec![
            pipeline(1, "main", Failed, Skipped),
            pipeline(2, "main", Succeeded, Succeeded),
        ];
        let streak = of_branch(&pipelines, "main");
        assert!(streak.red.is_empty());
        assert_eq!(streak.describe(0), "green");
    }

    #[test]
    fn a_cancelled_pipeline_is_neither_red_nor_green() {
        use JobStatus::{Failed, Skipped, Succeeded};
        let mut cancelled = pipeline(3, "main", Failed, Skipped);
        cancelled.status = PipelineStatus::Cancelled;
        let mut green = pipeline(4, "main", Succeeded, Succeeded);
        green.status = PipelineStatus::Cancelled;
        let pipelines = vec![pipeline(1, "main", Failed, Skipped), cancelled];
        let streak = of_branch(&pipelines, "main");
        assert_eq!(streak.red.len(), 1);
        assert_eq!(
            (streak.red[0].since, streak.red[0].pipelines),
            (1, 1),
            "the cancelled pipeline neither extends the streak nor counts"
        );
        // It does not end a streak either.
        let pipelines = vec![pipeline(1, "main", Failed, Skipped), green];
        assert_eq!(of_branch(&pipelines, "main").red.len(), 1);
    }

    #[test]
    fn a_manual_run_of_the_default_branch_is_none_of_its_pipelines() {
        use JobStatus::{Failed, Skipped, Succeeded};
        let mut manual = pipeline(2, "main", Failed, Skipped);
        manual.event.kind = EventKind::Manual;
        let pipelines = vec![pipeline(1, "main", Succeeded, Succeeded), manual];
        assert!(!is_branch(&pipelines[1], "main"));
        assert!(of_branch(&pipelines, "main").red.is_empty());
    }

    #[test]
    fn an_upstream_pipeline_runs_the_branch_itself() {
        let mut upstream = pipeline(1, "main", JobStatus::Failed, JobStatus::Skipped);
        upstream.event.kind = EventKind::Upstream;
        assert!(is_branch(&upstream, "main"));
    }
}
