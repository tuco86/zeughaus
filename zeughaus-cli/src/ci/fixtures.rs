//! The text builders the omp plugin ports (omp-plugin/src/text.ts) and the
//! cases both are held to: each case of a fixture names the builder's inputs
//! as the CI's wire JSON and the text it answers with.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use zeughaus_link::{CiOverview, DocView, JobTiming, PipelineView, StateView};

use super::{docs, tools};

fn cases<T: DeserializeOwned>(json: &str) -> Vec<T> {
    serde_json::from_str(json).expect("a fixture of the plugin")
}

#[test]
fn the_status_matches_the_shared_plugin_fixtures() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        overview: CiOverview,
        now: u64,
        text: String,
    }
    for case in cases::<Case>(include_str!("../../../omp-plugin/fixtures/status.json")) {
        let text = tools::status_text(&case.overview, case.now);
        assert_eq!(text, case.text, "{}", case.name);
    }
}

#[test]
fn the_pipeline_list_matches_the_shared_plugin_fixtures() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        repo: String,
        channel: String,
        pipelines: Vec<PipelineView>,
        text: String,
    }
    for case in cases::<Case>(include_str!("../../../omp-plugin/fixtures/pipelines.json")) {
        let text = tools::pipelines_text(&case.repo, &case.channel, &case.pipelines);
        assert_eq!(text, case.text, "{}", case.name);
    }
}

#[test]
fn a_pipeline_matches_the_shared_plugin_fixtures() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        view: PipelineView,
        text: String,
    }
    for case in cases::<Case>(include_str!("../../../omp-plugin/fixtures/pipeline.json")) {
        assert_eq!(tools::pipeline_text(&case.view), case.text, "{}", case.name);
    }
}

#[test]
fn a_log_matches_the_shared_plugin_fixtures() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        log: String,
        finished: bool,
        text: String,
    }
    for case in cases::<Case>(include_str!("../../../omp-plugin/fixtures/log.json")) {
        let text = tools::log_text(&case.log, case.finished);
        assert_eq!(text, case.text, "{}", case.name);
    }
}

/// A pipeline's timing names `view`; a job's names `repo`, `number`, `job`
/// and `timing`.
#[test]
fn the_timing_matches_the_shared_plugin_fixtures() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        view: Option<PipelineView>,
        repo: Option<String>,
        number: Option<u64>,
        job: Option<String>,
        timing: Option<JobTiming>,
        text: String,
    }
    for case in cases::<Case>(include_str!("../../../omp-plugin/fixtures/timing.json")) {
        let text = match (&case.view, &case.repo, case.number, &case.job, &case.timing) {
            (Some(view), None, None, None, None) => tools::timing_text(view),
            (None, Some(repo), Some(number), Some(job), Some(timing)) => {
                tools::job_timing_text(repo, number, job, timing)
            }
            _ => panic!("{}: a pipeline's timing or a job's", case.name),
        };
        assert_eq!(text, case.text, "{}", case.name);
    }
}

#[test]
fn the_states_match_the_shared_plugin_fixtures() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        repo: String,
        store: Option<String>,
        states: Vec<StateView>,
        now: u64,
        text: Option<String>,
        error: Option<String>,
    }
    for case in cases::<Case>(include_str!("../../../omp-plugin/fixtures/states.json")) {
        let expected = case.text.ok_or(case.error.unwrap_or_default());
        let actual = tools::states_text(&case.repo, &case.states, case.store.as_deref(), case.now);
        assert_eq!(actual, expected, "{}", case.name);
    }
}

#[test]
fn the_ticket_list_matches_the_shared_plugin_fixtures() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        docs: Vec<DocView>,
        now: u64,
        text: String,
    }
    for case in cases::<Case>(include_str!("../../../omp-plugin/fixtures/docs.json")) {
        let text = docs::docs_text(&case.docs, case.now);
        assert_eq!(text, case.text, "{}", case.name);
    }
}

#[test]
fn a_ticket_matches_the_shared_plugin_fixtures() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        doc: DocView,
        docs: Vec<DocView>,
        now: u64,
        text: String,
    }
    for case in cases::<Case>(include_str!("../../../omp-plugin/fixtures/doc.json")) {
        let text = docs::doc_text(&case.doc, &case.docs, case.now);
        assert_eq!(text, case.text, "{}", case.name);
    }
}
