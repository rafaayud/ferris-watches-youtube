//! Driving adapter: HTTP job API. Runs take minutes, so the API is submit-then-poll,
//! with an optional server-side wait.

use crate::mcp;
use anyhow::Result;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tower_http::services::ServeDir;
use ytt_core::domain::TranscriptSource;
use ytt_core::{Artifact, Options, Stage, Transcriber, VideoId};

pub struct App {
    svc: Transcriber,
    jobs: Mutex<HashMap<String, TrackedJob>>,
    data_dir: PathBuf,
    /// Where DATA_DIR appears on the host (differs inside Docker).
    host_dir: PathBuf,
}

struct TrackedJob {
    job: Job,
    finished: Arc<Notify>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Job {
    pub id: String,
    pub title: String,
    pub state: JobState,
    #[serde(skip)]
    options: Options,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<Stage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<TranscriptSource>,
    pub screenshots: usize,
    /// HTTP path of the markdown; frames resolve relative to it.
    pub markdown_url: String,
}

impl Job {
    fn running(id: &str, title: &str, options: Options) -> Self {
        Self {
            id: id.to_owned(),
            title: title.to_owned(),
            state: JobState::Running,
            options,
            stage: None,
            error: None,
            markdown_path: None,
            pdf_path: None,
            source: None,
            screenshots: 0,
            markdown_url: format!("/files/{id}/transcript.md"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submit {
    pub url: String,
    #[serde(default)]
    pub force: bool,
    #[serde(flatten)]
    pub options: Options,
}

pub type Shared = Arc<App>;

impl App {
    fn host(&self, p: &std::path::Path) -> PathBuf {
        p.strip_prefix(&self.data_dir)
            .map_or_else(|_| p.to_owned(), |rel| self.host_dir.join(rel))
    }

    fn done(&self, a: &Artifact) -> Job {
        Job {
            id: a.id.as_str().to_owned(),
            title: a.title.clone(),
            state: JobState::Done,
            options: a.options.clone(),
            stage: None,
            error: None,
            markdown_path: Some(self.host(&a.markdown)),
            pdf_path: a.pdf.as_deref().map(|p| self.host(p)),
            source: Some(a.source.clone()),
            screenshots: a.screenshots,
            markdown_url: format!("/files/{}/transcript.md", a.id.as_str()),
        }
    }

    fn set(&self, id: &str, f: impl FnOnce(&mut Job)) {
        if let Some(j) = self
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(id)
        {
            f(&mut j.job);
        }
    }

    fn finish(&self, id: &str, error: Option<anyhow::Error>) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        let Some(tracked) = jobs.get_mut(id) else {
            return;
        };
        let finished = tracked.finished.clone();
        if let Some(e) = error {
            tracked.job.state = JobState::Failed;
            tracked.job.error = Some(format!("{e:#}"));
        } else {
            // Completed jobs, including those from a previous process, live on disk.
            jobs.remove(id);
        }
        drop(jobs);
        finished.notify_waiters();
    }

    pub fn status(&self, id: &str) -> Result<Job, ApiError> {
        if let Some(j) = self.jobs.lock().unwrap_or_else(|p| p.into_inner()).get(id) {
            return Ok(j.job.clone());
        }
        VideoId::parse(id)
            .ok()
            .and_then(|id| self.svc.store.find(&id))
            .map(|a| self.done(&a))
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no job {id}")))
    }

    pub fn markdown(&self, job: &Job) -> Result<String, ApiError> {
        // A forced refresh can change the title or source without changing any option.
        let jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        if jobs.contains_key(&job.id) {
            return Err(ApiError::replaced(&job.id));
        }
        let id = VideoId::parse(&job.id).map_err(ApiError::invalid)?;
        let artifact = self
            .svc
            .store
            .find(&id)
            .filter(|a| &self.done(a) == job)
            .ok_or_else(|| ApiError::replaced(&job.id))?;
        std::fs::read_to_string(artifact.markdown)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    }
}

pub async fn submit(app: Shared, req: Submit) -> Result<Job, ApiError> {
    req.options.validate().map_err(ApiError::invalid)?;
    tokio::task::spawn_blocking(move || start(app, req))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

fn start(app: Shared, req: Submit) -> Result<Job, ApiError> {
    let meta = app.svc.resolve(&req.url).map_err(ApiError::invalid)?;
    let id = meta.id.as_str().to_owned();
    let job = {
        let mut jobs = app.jobs.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(running) = jobs
            .get(&id)
            .map(|j| &j.job)
            .filter(|j| j.state == JobState::Running)
        {
            if req.force || running.options != req.options {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("job {id} is running with a different request"),
                ));
            }
            return Ok(running.clone());
        }
        if !req.force
            && let Some(art) = app.svc.cached(&meta.id, &req.options)
        {
            jobs.remove(&id);
            return Ok(app.done(&art));
        }
        let job = Job::running(&id, &meta.title, req.options.clone());
        jobs.insert(
            id.clone(),
            TrackedJob {
                job: job.clone(),
                finished: Arc::default(),
            },
        );
        job
    };
    tokio::spawn(async move {
        let worker = app.clone();
        let result = tokio::task::spawn_blocking(move || {
            worker.svc.run(&meta, &req.options, &|s| {
                worker.set(meta.id.as_str(), |j| j.stage = Some(s))
            })
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        app.finish(&id, result.err());
    });
    Ok(job)
}

/// Waits until the job leaves `Running` or `secs` elapse.
pub async fn wait(app: &App, mut job: Job, secs: u64) -> Result<Job, ApiError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs.min(600));
    while job.state == JobState::Running && tokio::time::Instant::now() < deadline {
        // Register under the same lock as completion so a fast job cannot lose a wakeup.
        let finished = {
            let jobs = app.jobs.lock().unwrap_or_else(|p| p.into_inner());
            jobs.get(&job.id)
                .filter(|j| j.job.state == JobState::Running && j.job.options == job.options)
                .map(|j| j.finished.clone().notified_owned())
        };
        if let Some(finished) = finished {
            let _ = tokio::time::timeout_at(deadline, finished).await;
        }
        let next = app.status(&job.id)?;
        if next.options != job.options {
            return Err(ApiError::replaced(&job.id));
        }
        job = next;
    }
    Ok(job)
}

#[derive(Debug)]
pub struct ApiError(StatusCode, pub String);

impl ApiError {
    fn replaced(id: &str) -> Self {
        Self(
            StatusCode::CONFLICT,
            format!("job {id} was replaced during the request"),
        )
    }

    fn invalid(error: anyhow::Error) -> Self {
        Self(StatusCode::BAD_REQUEST, format!("{error:#}"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

async fn post_job(
    State(app): State<Shared>,
    Json(req): Json<Submit>,
) -> Result<Json<Job>, ApiError> {
    submit(app, req).await.map(Json)
}

#[derive(Deserialize)]
struct WaitQuery {
    #[serde(default)]
    wait: u64,
}

async fn get_job(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<WaitQuery>,
) -> Result<Json<Job>, ApiError> {
    wait(&app, app.status(&id)?, q.wait).await.map(Json)
}

pub fn serve(svc: Transcriber, bind: String) -> Result<()> {
    let data_dir = crate::data_dir();
    std::fs::create_dir_all(&data_dir)?;
    let host_dir = std::env::var("HOST_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_dir.canonicalize().unwrap_or(data_dir.clone()));
    let app = Arc::new(App {
        svc,
        jobs: Mutex::default(),
        data_dir: data_dir.clone(),
        host_dir,
    });
    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/jobs", post(post_job))
        .route("/jobs/{id}", get(get_job))
        .route(
            "/mcp",
            post(mcp::handle).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
        )
        .nest_service("/files", ServeDir::new(data_dir))
        .with_state(app);
    tokio::runtime::Runtime::new()?.block_on(async {
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        eprintln!("listening on http://{bind} (MCP at /mcp)");
        axum::serve(listener, router).await?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reject_unknown_options_instead_of_silently_ignoring_them() {
        let valid = json!({"url":"https://example.org/talk","language":"de","pdf":true});
        assert!(serde_json::from_value::<Submit>(valid).is_ok());
        let typo = json!({"url":"https://example.org/talk","screenshot":true});
        assert!(serde_json::from_value::<Submit>(typo).is_err());
    }

    #[tokio::test]
    async fn a_waiter_cannot_receive_a_replacement_in_another_language() {
        let mut first = Job::running("lesson", "Talk", Options::default());
        first.options.language = Some("en".into());
        let mut second = first.clone();
        second.options.language = Some("pt".into());
        let app = App {
            svc: crate::compose(),
            jobs: Mutex::new(HashMap::from([(
                second.id.clone(),
                TrackedJob {
                    job: second,
                    finished: Arc::default(),
                },
            )])),
            data_dir: PathBuf::new(),
            host_dir: PathBuf::new(),
        };
        let error = wait(&app, first, 1).await.unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn failure_wakes_all_waiters_and_is_visible_to_late_arrivals() {
        let job = Job::running("lesson", "Talk", Options::default());
        let tracked = TrackedJob {
            job: job.clone(),
            finished: Arc::default(),
        };
        let app = App {
            svc: crate::compose(),
            jobs: Mutex::new(HashMap::from([(job.id.clone(), tracked)])),
            data_dir: PathBuf::new(),
            host_dir: PathBuf::new(),
        };
        let first = wait(&app, job.clone(), 30);
        let second = wait(&app, job.clone(), 30);
        let finish = async {
            tokio::task::yield_now().await;
            app.finish(&job.id, Some(anyhow::anyhow!("no speech")));
            wait(&app, job.clone(), 30).await
        };
        let (a, b, c) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(first, second, finish)
        })
        .await
        .unwrap();
        for result in [a, b, c] {
            let failed = result.unwrap();
            assert_eq!(failed.state, JobState::Failed);
            assert_eq!(failed.error.as_deref(), Some("no speech"));
        }
    }

    #[test]
    fn markdown_rejects_metadata_from_before_a_same_options_refresh() {
        let dir = std::env::temp_dir().join(format!("ytt-refresh-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let mut svc = crate::compose();
        svc.store = Box::new(ytt_adapters::FsStore { root: dir.clone() });
        let app = App {
            svc,
            jobs: Mutex::default(),
            data_dir: dir.clone(),
            host_dir: dir.clone(),
        };
        let mut meta = ytt_core::VideoMeta {
            id: VideoId::parse("lesson").unwrap(),
            title: "First".into(),
            url: "https://example.org/lesson".into(),
            language: Some("en".into()),
            manual_captions: vec!["en".into()],
            duration_s: None,
            uploader: None,
            upload_date: None,
            source_info: String::new(),
        };
        let publish = |meta: &ytt_core::VideoMeta| {
            let store = &app.svc.store;
            let source = TranscriptSource::Captions {
                language: "en".into(),
            };
            store.workdir(&meta.id).unwrap();
            let staged = store
                .stage(meta, &meta.title, &[], source, &Options::default())
                .unwrap();
            store.publish(staged).unwrap();
            store.finish(&meta.id).unwrap();
            app.status(meta.id.as_str()).unwrap()
        };
        let old = publish(&meta);
        meta.title = "Other".into();
        let current = publish(&meta);
        let stale = app.markdown(&old);
        let fresh = app.markdown(&current);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(stale.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(fresh.unwrap(), "Other");
    }
}
