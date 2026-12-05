//! The queue, the running jobs and the finished history (a port of `Jobs/*.cs`).
//!
//! The list lives in memory and is mirrored to `.kea-state/jobs.json` in the library after
//! every change, in exactly the C# file format, so either server can pick up the other's queue.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kea_core::downloader::{Downloader, Progress};
use kea_core::models::{DownloadOptions, DownloadProgress, DownloadReport, SeriesJob};
use kea_core::{naming, netpath, sources, SaveFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::KeaOptions;
use crate::json::{self, NetTime};
use crate::library::{self, KeaMeta, Library, META_FILE};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn is_active(self) -> bool {
        matches!(self, JobStatus::Queued | JobStatus::Running)
    }
}

/// What the browser posts to start a download, and what the job list keeps of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRequest {
    pub urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    pub start: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<i32>,
    pub comic_folders: bool,
    pub chapter_folders: bool,
    /// Set by the server for a "check for new chapters" job, so its result can say so.
    /// Never read from a posted body.
    #[serde(default, skip_serializing_if = "is_false")]
    pub recheck: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The job that looks for chapters after the last one a comic's folder has.
pub fn recheck_request(meta: &KeaMeta) -> JobRequest {
    JobRequest {
        urls: vec![meta.url.clone()],
        format: Some(meta.format.clone()),
        start: meta.last_chapter + 1,
        end: None,
        comic_folders: meta.comic_folders,
        chapter_folders: meta.chapter_folders,
        recheck: true,
    }
}

impl Default for JobRequest {
    fn default() -> Self {
        JobRequest {
            urls: Vec::new(),
            format: Some("pdf".into()),
            start: 1,
            end: None,
            comic_folders: true,
            chapter_folders: true,
            recheck: false,
        }
    }
}

/// Why a request body could not be read.
#[derive(Debug, PartialEq)]
pub enum BodyError {
    /// The C# server would throw a JSON error: a 400.
    Invalid(String),
    /// `urls` was null, which the C# server tripped over with a 500.
    NullUrls,
}

fn int_from(v: &Value, path: &str) -> Result<i32, BodyError> {
    let bad = || {
        BodyError::Invalid(format!(
            "The JSON value could not be converted to System.Int32. Path: $.{path}"
        ))
    };
    match v {
        Value::Number(n) => n.as_i64().and_then(|i| i32::try_from(i).ok()).ok_or_else(bad),
        // The web defaults also read numbers written as strings.
        Value::String(s) if !s.is_empty() && s.trim() == s => s.parse::<i32>().map_err(|_| bad()),
        _ => Err(bad()),
    }
}

impl JobRequest {
    /// Reads a request body with ASP.NET's web rules: names ignoring case, numbers also from
    /// strings, unknown fields ignored. `Ok(None)` is a literal `null`.
    pub fn from_body(body: &[u8]) -> Result<Option<JobRequest>, BodyError> {
        let v: Value = serde_json::from_slice(body).map_err(|e| BodyError::Invalid(e.to_string()))?;
        let obj = match v {
            Value::Null => return Ok(None),
            Value::Object(o) => o,
            _ => {
                return Err(BodyError::Invalid(
                    "The JSON value could not be converted to Kea.Web.Jobs.JobRequest. Path: $".into(),
                ))
            }
        };
        let mut r = JobRequest::default();
        for (k, v) in &obj {
            let key = k.to_lowercase();
            let bool_of = |v: &Value| {
                v.as_bool().ok_or_else(|| {
                    BodyError::Invalid(format!(
                        "The JSON value could not be converted to System.Boolean. Path: $.{k}"
                    ))
                })
            };
            match key.as_str() {
                "urls" => match v {
                    Value::Null => return Err(BodyError::NullUrls),
                    Value::Array(items) => {
                        let mut urls = Vec::with_capacity(items.len());
                        for item in items {
                            match item {
                                Value::String(s) => urls.push(s.clone()),
                                // A null entry: the C# parser then reports it as an empty line.
                                Value::Null => urls.push(String::new()),
                                _ => {
                                    return Err(BodyError::Invalid(format!(
                                        "The JSON value could not be converted to System.String. Path: $.{k}"
                                    )))
                                }
                            }
                        }
                        r.urls = urls;
                    }
                    _ => {
                        return Err(BodyError::Invalid(format!(
                            "The JSON value could not be converted to System.Collections.Generic.List`1[System.String]. Path: $.{k}"
                        )))
                    }
                },
                "format" => {
                    r.format = match v {
                        Value::Null => None,
                        Value::String(s) => Some(s.clone()),
                        _ => {
                            return Err(BodyError::Invalid(format!(
                                "The JSON value could not be converted to System.String. Path: $.{k}"
                            )))
                        }
                    }
                }
                "start" => r.start = int_from(v, k)?,
                "end" => r.end = if v.is_null() { None } else { Some(int_from(v, k)?) },
                "comicfolders" => r.comic_folders = bool_of(v)?,
                "chapterfolders" => r.chapter_folders = bool_of(v)?,
                _ => {}
            }
        }
        Ok(Some(r))
    }
}

/// A chapter outcome, flattened for JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterOutcome {
    pub comic: String,
    pub chapter_number: i32,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

/// A snapshot of a job, as the API and the event stream send it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub id: String,
    pub status: JobStatus,
    pub status_text: String,
    pub progress: f64,
    pub comics: Vec<String>,
    pub format: String,
    pub start: i32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub end: Option<i32>,
    pub created_at: NetTime,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub started_at: Option<NetTime>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub finished_at: Option<NetTime>,
    pub succeeded: usize,
    pub failed: usize,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    pub chapters: Vec<ChapterOutcome>,
    /// A "check for new chapters" job. Left out when false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub recheck: bool,
}

/// One entry of `jobs.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedJob {
    pub request: JobRequest,
    pub view: JobView,
}

#[derive(Debug, Clone)]
pub struct JobEvent {
    pub kind: &'static str,
    pub job: JobView,
}

struct State {
    status: JobStatus,
    status_text: String,
    progress: f64,
    started_at: Option<NetTime>,
    finished_at: Option<NetTime>,
    error: Option<String>,
    /// Outcomes with absolute file paths.
    chapters: Vec<ChapterOutcome>,
}

pub struct JobRecord {
    pub id: Uuid,
    pub request: JobRequest,
    pub jobs: Vec<SeriesJob>,
    pub options: DownloadOptions,
    pub format: SaveFormat,
    pub start: i32,
    pub end: Option<i32>,
    pub comics: Vec<String>,
    pub created_at: NetTime,
    pub cancel: CancellationToken,
    state: Mutex<State>,
}

fn to_relative(path: Option<&str>, root: &str) -> Option<String> {
    let path = path.filter(|p| !p.is_empty())?;
    let r = netpath::relative_path(root, path);
    (!r.starts_with("..")).then_some(r)
}

impl JobRecord {
    fn new(jobs: Vec<SeriesJob>, options: DownloadOptions, format: SaveFormat, request: JobRequest) -> Self {
        JobRecord {
            id: Uuid::new_v4(),
            start: request.start,
            end: request.end,
            comics: jobs.iter().map(|j| j.name().to_string()).collect(),
            request,
            jobs,
            options,
            format,
            created_at: NetTime::now(),
            cancel: CancellationToken::new(),
            state: Mutex::new(State {
                status: JobStatus::Queued,
                status_text: "queued".into(),
                progress: 0.0,
                started_at: None,
                finished_at: None,
                error: None,
                chapters: Vec::new(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> JobStatus {
        self.lock().status
    }

    fn mark_running(&self) {
        let mut s = self.lock();
        s.status = JobStatus::Running;
        s.status_text = "starting".into();
        s.started_at = Some(NetTime::now());
    }

    fn report_progress(&self, update: &DownloadProgress) {
        let mut s = self.lock();
        s.status_text = update.status.clone();
        if let Some(f) = update.fraction {
            s.progress = f.clamp(0.0, 1.0);
        }
    }

    fn complete(&self, report: &DownloadReport) {
        let mut s = self.lock();
        s.chapters = report
            .chapters
            .iter()
            .map(|c| ChapterOutcome {
                comic: c.comic.clone(),
                chapter_number: c.chapter_number,
                name: c.name.clone(),
                file: c.output_path.clone(),
                error: c.error.clone(),
            })
            .collect();
        let (ok, bad) = (report.succeeded(), report.failed());
        s.status = if bad == 0 {
            JobStatus::Completed
        } else {
            JobStatus::Failed
        };
        s.status_text = if bad == 0 && self.request.recheck {
            match ok {
                0 => "No new chapters".into(),
                1 => "1 new chapter".into(),
                n => format!("{n} new chapters"),
            }
        } else if bad == 0 {
            format!("done, {ok} chapter(s) saved")
        } else {
            format!("done with errors: {ok} saved, {bad} failed")
        };
        s.progress = 1.0;
        s.finished_at = Some(NetTime::now());
    }

    fn fail(&self, error: String) {
        let mut s = self.lock();
        s.status = JobStatus::Failed;
        s.status_text = "failed".into();
        s.error = Some(error);
        s.finished_at = Some(NetTime::now());
    }

    fn cancelled_by_user(&self) {
        let mut s = self.lock();
        s.status = JobStatus::Cancelled;
        s.status_text = "cancelled".into();
        s.finished_at = Some(NetTime::now());
    }

    /// A consistent snapshot, with library-relative file paths.
    pub fn view(&self, root: &str) -> JobView {
        let s = self.lock();
        let chapters: Vec<ChapterOutcome> = s
            .chapters
            .iter()
            .map(|c| ChapterOutcome {
                file: to_relative(c.file.as_deref(), root),
                ..c.clone()
            })
            .collect();
        JobView {
            id: self.id.to_string(),
            status: s.status,
            status_text: s.status_text.clone(),
            progress: s.progress,
            comics: self.comics.clone(),
            format: self.format.cli_name().into(),
            start: self.start,
            end: self.end,
            created_at: self.created_at,
            started_at: s.started_at,
            finished_at: s.finished_at,
            succeeded: chapters.iter().filter(|c| c.error.is_none()).count(),
            failed: chapters.iter().filter(|c| c.error.is_some()).count(),
            error: s.error.clone(),
            chapters,
            recheck: self.request.recheck,
        }
    }

    /// Rebuilds a saved job. Finished ones come back as history; one that was waiting or
    /// running when the server stopped comes back queued, to run again.
    fn restore(
        saved: PersistedJob,
        jobs: Vec<SeriesJob>,
        options: DownloadOptions,
        format: SaveFormat,
        root: &str,
    ) -> Self {
        let v = saved.view;
        let interrupted = v.status.is_active();
        let mut r = JobRecord::new(jobs, options, format, saved.request);
        r.id = Uuid::parse_str(&v.id).unwrap_or_else(|_| Uuid::new_v4());
        r.created_at = v.created_at;
        r.start = v.start;
        r.end = v.end;
        {
            let mut s = r.lock();
            s.status = if interrupted { JobStatus::Queued } else { v.status };
            s.status_text = if interrupted {
                "queued again after a restart".into()
            } else {
                v.status_text
            };
            s.progress = if interrupted { 0.0 } else { v.progress };
            s.started_at = if interrupted { None } else { v.started_at };
            s.finished_at = v.finished_at;
            s.error = v.error;
            if !interrupted {
                s.chapters = v
                    .chapters
                    .into_iter()
                    .map(|c| ChapterOutcome {
                        file: c.file.filter(|f| !f.is_empty()).map(|f| netpath::combine(root, &f)),
                        ..c
                    })
                    .collect();
            }
        }
        r
    }
}

/// Keeps the job list in `.kea-state/jobs.json`, written to a temporary name and moved over.
pub struct JobStore {
    path: String,
    gate: Mutex<()>,
}

impl JobStore {
    pub const FOLDER: &'static str = ".kea-state";

    pub fn new(library_root: &str) -> Self {
        JobStore {
            path: netpath::combine(&netpath::combine(library_root, Self::FOLDER), "jobs.json"),
            gate: Mutex::new(()),
        }
    }

    pub fn load(&self) -> Vec<PersistedJob> {
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let text = match std::fs::read(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                tracing::error!(
                    "Could not read the saved job list at {}; starting empty: {e}",
                    self.path
                );
                return Vec::new();
            }
        };
        match serde_json::from_slice::<Option<Vec<PersistedJob>>>(&text) {
            Ok(list) => list.unwrap_or_default(),
            Err(e) => {
                tracing::error!(
                    "Could not read the saved job list at {}; starting empty: {e}",
                    self.path
                );
                Vec::new()
            }
        }
    }

    pub fn save(&self, jobs: &[PersistedJob]) {
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let result = (|| -> std::io::Result<()> {
            if let Some(dir) = netpath::directory_name(&self.path) {
                std::fs::create_dir_all(dir)?;
            }
            let temp = format!("{}.tmp", self.path);
            std::fs::write(&temp, json::to_vec_indented(jobs))?;
            std::fs::rename(&temp, &self.path)
        })();
        if let Err(e) = result {
            tracing::error!("Could not save the job list to {}: {e}", self.path);
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum SubmitError {
    /// The request cannot become a job (a 400).
    Invalid(String),
    /// The queue is full (a 503).
    Full(String),
}

pub struct JobQueue {
    options: KeaOptions,
    jobs: Mutex<HashMap<Uuid, Arc<JobRecord>>>,
    pending_tx: mpsc::Sender<Uuid>,
    pending_rx: tokio::sync::Mutex<mpsc::Receiver<Uuid>>,
    events: broadcast::Sender<JobEvent>,
    store: JobStore,
    last_progress_save: Mutex<Option<Instant>>,
}

fn truncate(value: &str) -> String {
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() <= 80 {
        value.to_string()
    } else {
        format!("{}...", String::from_utf16_lossy(&units[..77]))
    }
}

impl JobQueue {
    pub fn new(options: KeaOptions) -> Arc<Self> {
        let (tx, rx) = mpsc::channel(options.max_queued_jobs);
        let (events, _) = broadcast::channel(256);
        let q = Arc::new(JobQueue {
            store: JobStore::new(&options.library_path),
            options,
            jobs: Mutex::new(HashMap::new()),
            pending_tx: tx,
            pending_rx: tokio::sync::Mutex::new(rx),
            events,
            last_progress_save: Mutex::new(None),
        });
        q.restore();
        q
    }

    fn root(&self) -> &str {
        &self.options.library_path
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Arc<JobRecord>>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<JobEvent> {
        self.events.subscribe()
    }

    fn build_options(&self, request: &JobRequest, format: SaveFormat) -> DownloadOptions {
        DownloadOptions {
            save_path: self.options.library_path.clone(),
            format,
            comic_folders: request.comic_folders,
            chapter_folders: request.chapter_folders,
            max_parallel_downloads: self.options.max_parallel_downloads,
            max_stitched_height: self.options.max_stitched_height,
        }
    }

    fn restore(&self) {
        let mut saved = self.store.load();
        saved.sort_by_key(|j| j.view.created_at);
        let mut to_run = Vec::new();
        for job in saved {
            let Some(format) = SaveFormat::parse(job.request.format.as_deref()) else {
                continue;
            };
            let series: Vec<SeriesJob> = job
                .request
                .urls
                .iter()
                .filter_map(|raw| sources::parse_link(Some(raw)).ok())
                .filter_map(|(_, s)| SeriesJob::new(s, job.request.start, job.request.end).ok())
                .collect();
            let options = self.build_options(&job.request, format);
            let record = Arc::new(JobRecord::restore(job, series, options, format, self.root()));
            if record.status() == JobStatus::Queued {
                to_run.push(record.clone());
            }
            self.map().insert(record.id, record);
        }
        for record in &to_run {
            if self.pending_tx.try_send(record.id).is_err() {
                record.fail("The queue was full after a restart.".into());
            }
        }
        if !to_run.is_empty() {
            self.save();
        }
    }

    fn save(&self) {
        let mut records: Vec<Arc<JobRecord>> = self.map().values().cloned().collect();
        records.sort_by_key(|r| r.created_at);
        let list: Vec<PersistedJob> = records
            .iter()
            .map(|r| PersistedJob {
                request: r.request.clone(),
                view: r.view(self.root()),
            })
            .collect();
        self.store.save(&list);
    }

    pub fn active_count(&self) -> usize {
        self.map().values().filter(|j| j.status().is_active()).count()
    }

    /// Validates a submission and queues it.
    pub fn submit(&self, request: JobRequest) -> Result<JobView, SubmitError> {
        let invalid = |m: String| Err(SubmitError::Invalid(m));
        if request.urls.is_empty() {
            return invalid("Add at least one comic link.".into());
        }
        if request.urls.len() > self.options.max_urls_per_job {
            return invalid(format!("At most {} links per job.", self.options.max_urls_per_job));
        }
        let Some(format) = SaveFormat::parse(request.format.as_deref()) else {
            return invalid(format!("Unknown format '{}'.", request.format.as_deref().unwrap_or("")));
        };
        if request.start < 1 {
            return invalid("The start chapter must be greater than zero.".into());
        }
        if matches!(request.end, Some(e) if e < request.start) {
            return invalid("The start chapter must be smaller than the end chapter.".into());
        }

        let mut jobs = Vec::new();
        let mut seen = HashSet::new();
        let mut rejected = Vec::new();
        for raw in &request.urls {
            match sources::parse_link(Some(raw)) {
                Err(e) => rejected.push(format!("{} \u{2014} {e}", truncate(raw))),
                Ok((_, series)) => {
                    if !seen.insert((series.source, series.key.clone())) {
                        continue;
                    }
                    match SeriesJob::new(series, request.start, request.end) {
                        Ok(j) => jobs.push(j),
                        Err(e) => return invalid(e),
                    }
                }
            }
        }
        if jobs.is_empty() {
            return invalid(if rejected.is_empty() {
                "No usable links.".into()
            } else {
                format!("No usable links. {}", rejected.join("; "))
            });
        }

        let options = self.build_options(&request, format);
        let record = Arc::new(JobRecord::new(jobs, options, format, request));
        self.map().insert(record.id, record.clone());
        if self.pending_tx.try_send(record.id).is_err() {
            self.map().remove(&record.id);
            return Err(SubmitError::Full(
                "The queue is full. Try again once something finishes.".into(),
            ));
        }
        self.trim();
        self.save();
        let view = record.view(self.root());
        let _ = self.events.send(JobEvent {
            kind: "created",
            job: view.clone(),
        });
        Ok(view)
    }

    pub fn list(&self) -> Vec<JobView> {
        let mut records: Vec<Arc<JobRecord>> = self.map().values().cloned().collect();
        records.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        records.iter().map(|r| r.view(self.root())).collect()
    }

    pub fn get(&self, id: Uuid) -> Option<JobView> {
        let record = self.map().get(&id).cloned();
        record.map(|r| r.view(self.root()))
    }

    /// Asks a queued or running job to stop.
    pub fn cancel(&self, id: Uuid) -> bool {
        let Some(record) = self.map().get(&id).cloned() else {
            return false;
        };
        if !record.status().is_active() {
            return false;
        }
        record.cancel.cancel();
        true
    }

    /// Removes a finished job from the history.
    pub fn remove(&self, id: Uuid) -> bool {
        let record = {
            let mut map = self.map();
            match map.get(&id) {
                Some(r) if !r.status().is_active() => map.remove(&id),
                _ => return false,
            }
        };
        let Some(record) = record else { return false };
        self.save();
        let _ = self.events.send(JobEvent {
            kind: "removed",
            job: record.view(self.root()),
        });
        true
    }

    fn publish(&self, kind: &'static str, record: &JobRecord) {
        let _ = self.events.send(JobEvent {
            kind,
            job: record.view(self.root()),
        });
        if kind != "progress" {
            self.save();
            return;
        }
        // Progress is saved only now and then, so a long download does not rewrite the file
        // for every image.
        let mut last = self.last_progress_save.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        self.save();
    }

    /// Drops the oldest finished jobs once the history passes its limit.
    fn trim(&self) {
        let mut map = self.map();
        let mut finished: Vec<(NetTime, Uuid)> = map
            .values()
            .filter(|j| !j.status().is_active())
            .map(|j| (j.created_at, j.id))
            .collect();
        finished.sort_by_key(|f| std::cmp::Reverse(f.0));
        for (_, id) in finished.into_iter().skip(self.options.job_history_limit) {
            map.remove(&id);
        }
    }

    /// Starts one worker per allowed concurrent job, plus the hourly recheck sweep.
    pub fn start(self: &Arc<Self>, library: Arc<Library>, stopping: CancellationToken) {
        for _ in 0..self.options.max_concurrent_jobs {
            let q = self.clone();
            let stop = stopping.clone();
            tokio::spawn(async move { q.worker(stop).await });
        }
        let q = self.clone();
        tokio::spawn(async move { q.recheck_loop(library, stopping).await });
    }

    async fn worker(self: Arc<Self>, stopping: CancellationToken) {
        let downloader = Arc::new(Downloader::default());
        loop {
            let id = {
                let mut rx = self.pending_rx.lock().await;
                tokio::select! {
                    _ = stopping.cancelled() => return,
                    id = rx.recv() => match id { Some(id) => id, None => return },
                }
            };
            let Some(record) = self.map().get(&id).cloned() else {
                continue;
            };
            self.run(&record, &downloader, &stopping).await;
        }
    }

    async fn run(self: &Arc<Self>, record: &Arc<JobRecord>, downloader: &Downloader, stopping: &CancellationToken) {
        if record.cancel.is_cancelled() {
            record.cancelled_by_user();
            self.publish("updated", record);
            return;
        }
        let token = stopping.child_token();
        let watch = {
            let (user, token) = (record.cancel.clone(), token.clone());
            tokio::spawn(async move {
                tokio::select! {
                    _ = user.cancelled() => token.cancel(),
                    _ = token.cancelled() => {}
                }
            })
        };

        record.mark_running();
        self.publish("updated", record);

        let last_publish = Arc::new(Mutex::new(None::<Instant>));
        let progress: Progress = {
            let (q, rec, last) = (self.clone(), record.clone(), last_publish.clone());
            Arc::new(move |update: DownloadProgress| {
                rec.report_progress(&update);
                let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
                if l.is_some_and(|t| t.elapsed() < Duration::from_millis(400)) {
                    return;
                }
                *l = Some(Instant::now());
                drop(l);
                q.publish("progress", &rec);
            })
        };

        let outcome = downloader
            .download(&record.jobs, &record.options, progress, &token)
            .await;
        token.cancel();
        let _ = watch.await;
        match outcome {
            Ok(report) => {
                record.complete(&report);
                write_meta(record, &report);
            }
            Err(e) if e.is_cancelled() && record.cancel.is_cancelled() => record.cancelled_by_user(),
            // Shutting down: leave it saved as running, so the next start runs it again.
            Err(e) if e.is_cancelled() && stopping.is_cancelled() => {}
            Err(e) => {
                tracing::error!("Job {} failed: {e}", record.id);
                record.fail(e.to_string());
            }
        }
        self.publish("updated", record);
    }

    async fn recheck_loop(self: Arc<Self>, library: Arc<Library>, stopping: CancellationToken) {
        // Staggered so it does not fire the instant the server starts.
        let mut wait = Duration::from_secs(5 * 60);
        loop {
            tokio::select! {
                _ = stopping.cancelled() => return,
                _ = tokio::time::sleep(wait) => {}
            }
            self.run_checks(&library);
            wait = Duration::from_secs(60 * 60);
        }
    }

    /// Queues a check for new chapters of one comic folder and stamps `lastCheckedAt`.
    pub fn queue_recheck(
        &self,
        library: &Library,
        relative: &str,
        mut meta: KeaMeta,
        now: NetTime,
    ) -> Result<JobView, SubmitError> {
        let view = self.submit(recheck_request(&meta))?;
        meta.last_checked_at = Some(now);
        if !library.write_meta(Some(relative), &meta) {
            tracing::warn!("Could not stamp the check time in '{relative}'.");
        }
        Ok(view)
    }

    /// Queues a check for every top-level comic that knows its link. Returns the queued jobs
    /// and, for the ones that could not be queued, the folder and why.
    pub fn recheck_all(&self, library: &Library) -> (Vec<JobView>, Vec<(String, SubmitError)>) {
        let now = NetTime::now();
        let (mut queued, mut skipped) = (Vec::new(), Vec::new());
        for (relative, meta) in library.comics_with_meta() {
            match self.queue_recheck(library, &relative, meta, now) {
                Ok(v) => queued.push(v),
                Err(e) => skipped.push((relative, e)),
            }
        }
        (queued, skipped)
    }

    /// The link of the newest job in the history that saved into this top-level folder.
    pub fn link_from_history(&self, folder: &str) -> Option<String> {
        let mut records: Vec<Arc<JobRecord>> = self.map().values().cloned().collect();
        records.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        records.iter().filter(|r| r.options.comic_folders).find_map(|r| {
            r.jobs
                .iter()
                .find(|j| naming::sanitize(Some(j.name()), "comic") == folder)
                .map(|j| j.series.url.clone())
        })
    }

    /// Queues a recheck for every comic whose schedule has come round.
    pub fn run_checks(&self, library: &Library) {
        let now = NetTime::now();
        for (relative, meta) in library.scheduled_comics() {
            let last = meta.last_checked_at.unwrap_or_else(NetTime::min);
            let interval = chrono::Duration::days(meta.recheck_interval_days as i64);
            if now.utc() - last.utc() < interval {
                continue;
            }
            let days = meta.recheck_interval_days;
            match self.queue_recheck(library, &relative, meta, now) {
                Ok(_) => {
                    tracing::info!(
                        "Scheduled recheck queued for '{relative}' (interval {}d, last check {}).",
                        days,
                        last.format()
                    );
                }
                Err(e) => tracing::warn!("Could not queue scheduled recheck for '{relative}': {e:?}"),
            }
        }
    }
}

/// Writes `.kea-meta.json` so the library knows how to queue an update later.
///
/// Unlike the C# server, this keeps an existing schedule (`recheckIntervalDays` and
/// `lastCheckedAt`): the old code wrote a fresh file after every download, which switched a
/// weekly or monthly check off the first time it found new chapters.
fn write_meta(record: &JobRecord, report: &DownloadReport) {
    if !record.options.comic_folders {
        return;
    }
    for job in &record.jobs {
        let last = report
            .chapters
            .iter()
            .filter(|c| c.comic == job.name() && c.error.is_none())
            .map(|c| c.chapter_number)
            .max()
            .unwrap_or(0);
        if last == 0 {
            continue;
        }
        let dir = netpath::combine(&record.options.save_path, &naming::sanitize(Some(job.name()), "comic"));
        if !std::path::Path::new(&dir).is_dir() {
            continue;
        }
        let path = netpath::combine(&dir, META_FILE);
        let previous = library::read_meta_file(&path);
        let meta = KeaMeta {
            url: job.series.url.clone(),
            format: record.format.cli_name().into(),
            comic_folders: record.options.comic_folders,
            chapter_folders: record.options.chapter_folders,
            last_chapter: last,
            recheck_interval_days: previous.as_ref().map_or(0, |p| p.recheck_interval_days),
            last_checked_at: previous.and_then(|p| p.last_checked_at),
        };
        if let Err(e) = std::fs::write(&path, meta.to_json()) {
            tracing::warn!("Could not write {path}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_bodies_follow_the_web_rules() {
        let r = JobRequest::from_body(br#"{"URLS":["a"],"Start":"3","end":null,"comicFolders":false,"x":1}"#)
            .unwrap()
            .unwrap();
        assert_eq!(r.urls, vec!["a"]);
        assert_eq!(r.start, 3);
        assert!(!r.comic_folders);
        assert!(r.chapter_folders);
        assert_eq!(r.format.as_deref(), Some("pdf"));
        assert_eq!(JobRequest::from_body(b"null").unwrap(), None);
        assert!(matches!(
            JobRequest::from_body(br#"{"start":1.5}"#),
            Err(BodyError::Invalid(_))
        ));
        assert!(matches!(
            JobRequest::from_body(br#"{"urls":null}"#),
            Err(BodyError::NullUrls)
        ));
        assert!(matches!(JobRequest::from_body(b""), Err(BodyError::Invalid(_))));
    }

    fn finished(recheck: bool, saved: usize) -> JobView {
        let request = JobRequest {
            urls: vec!["u".into()],
            recheck,
            ..Default::default()
        };
        let record = JobRecord::new(
            Vec::new(),
            DownloadOptions {
                save_path: "/lib".into(),
                format: SaveFormat::Cbz,
                comic_folders: true,
                chapter_folders: false,
                max_parallel_downloads: 1,
                max_stitched_height: 1,
            },
            SaveFormat::Cbz,
            request,
        );
        let chapters = (1..=saved as i32)
            .map(|n| kea_core::models::ChapterResult {
                comic: "c".into(),
                chapter_number: n,
                name: "x".into(),
                output_path: Some(format!("/lib/c/({n}) x.cbz")),
                error: None,
            })
            .collect();
        record.complete(&DownloadReport { chapters });
        record.view("/lib")
    }

    #[test]
    fn a_check_that_finds_nothing_succeeds_and_says_so() {
        let v = finished(true, 0);
        assert_eq!(v.status, JobStatus::Completed);
        assert_eq!(v.status_text, "No new chapters");
        assert!(v.recheck);
        assert_eq!(finished(true, 1).status_text, "1 new chapter");
        assert_eq!(finished(true, 3).status_text, "3 new chapters");
        let plain = finished(false, 2);
        assert_eq!(plain.status_text, "done, 2 chapter(s) saved");
        assert!(!String::from_utf8(json::to_vec(&plain)).unwrap().contains("recheck"));
    }

    #[test]
    fn a_posted_body_cannot_mark_itself_a_recheck() {
        let r = JobRequest::from_body(br#"{"urls":["a"],"recheck":true}"#)
            .unwrap()
            .unwrap();
        assert!(!r.recheck);
    }

    #[test]
    fn the_saved_request_omits_nulls() {
        let r = JobRequest {
            urls: vec!["u".into()],
            ..Default::default()
        };
        assert_eq!(
            String::from_utf8(json::to_vec(&r)).unwrap(),
            r#"{"urls":["u"],"format":"pdf","start":1,"comicFolders":true,"chapterFolders":true}"#
        );
    }
}
