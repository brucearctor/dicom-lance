use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Reembed,
    Compact,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reembed => "reembed",
            Self::Compact => "compact",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobProgress {
    pub phase: String,
    pub completed: usize,
    pub total: usize,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub kind: JobKind,
    pub status: JobStatus,
    pub created_at_ms: u64,
    pub started_at_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
    pub progress: JobProgress,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobCancelError {
    NotFound(String),
    AlreadyFinished(JobStatus),
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

#[derive(Debug)]
pub struct JobManager {
    max_retained: usize,
    next_seq: AtomicU64,
    jobs: RwLock<VecDeque<JobRecord>>,
    cancel_flags: RwLock<HashMap<String, Arc<AtomicBool>>>,
    notify: Notify,
}

impl Default for JobManager {
    fn default() -> Self {
        Self::new()
    }
}

impl JobManager {
    pub fn new() -> Self {
        Self::with_capacity(100)
    }

    pub fn with_capacity(max_retained: usize) -> Self {
        Self {
            max_retained: max_retained.max(1),
            next_seq: AtomicU64::new(0),
            jobs: RwLock::new(VecDeque::new()),
            cancel_flags: RwLock::new(HashMap::new()),
            notify: Notify::new(),
        }
    }

    pub fn create_job(&self, kind: JobKind, initial_phase: impl Into<String>) -> (JobRecord, Arc<AtomicBool>) {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("job-{seq:06}");
        let cancel = Arc::new(AtomicBool::new(false));
        let record = JobRecord {
            id: id.clone(),
            kind,
            status: JobStatus::Queued,
            created_at_ms: now_millis(),
            started_at_ms: None,
            finished_at_ms: None,
            progress: JobProgress {
                phase: initial_phase.into(),
                completed: 0,
                total: 0,
                percent: None,
            },
            result: None,
            error: None,
        };

        if let Ok(mut flags) = self.cancel_flags.write() {
            flags.insert(id, Arc::clone(&cancel));
        }

        if let Ok(mut jobs) = self.jobs.write() {
            jobs.push_front(record.clone());
            while jobs.len() > self.max_retained {
                if let Some(pos) = jobs.iter().rposition(|j| j.status.is_terminal()) {
                    if let Some(removed) = jobs.remove(pos) {
                        if let Ok(mut flags) = self.cancel_flags.write() {
                            flags.remove(&removed.id);
                        }
                    }
                } else if let Some(removed) = jobs.pop_back() {
                    if let Ok(mut flags) = self.cancel_flags.write() {
                        flags.remove(&removed.id);
                    }
                } else {
                    break;
                }
            }
        }

        (record, cancel)
    }

    pub fn mark_running(&self, id: &str, phase: impl Into<String>) {
        let phase_str = phase.into();
        if let Ok(mut jobs) = self.jobs.write() {
            if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
                if job.status == JobStatus::Queued {
                    job.status = JobStatus::Running;
                    job.started_at_ms = Some(now_millis());
                    job.progress.phase = phase_str;
                }
            }
        }
    }

    pub fn update_progress(&self, id: &str, phase: impl Into<String>, completed: usize, total: usize) {
        let phase_str = phase.into();
        let percent = (completed.min(total).saturating_mul(100))
            .checked_div(total)
            .map(|p| p.min(100) as u8);
        if let Ok(mut jobs) = self.jobs.write() {
            if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
                if !job.status.is_terminal() {
                    job.progress = JobProgress {
                        phase: phase_str,
                        completed,
                        total,
                        percent,
                    };
                }
            }
        }
    }

    pub fn mark_succeeded(&self, id: &str, result: serde_json::Value) {
        if let Ok(mut jobs) = self.jobs.write() {
            if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
                job.status = JobStatus::Succeeded;
                job.finished_at_ms = Some(now_millis());
                job.progress.phase = "completed".to_string();
                job.progress.percent = Some(100);
                if job.progress.total > 0 {
                    job.progress.completed = job.progress.total;
                }
                job.result = Some(result);
            }
        }
        if let Ok(mut flags) = self.cancel_flags.write() {
            flags.remove(id);
        }
        self.notify.notify_waiters();
    }

    pub fn mark_failed(&self, id: &str, error: String) {
        if let Ok(mut jobs) = self.jobs.write() {
            if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
                job.status = JobStatus::Failed;
                job.finished_at_ms = Some(now_millis());
                job.progress.phase = "failed".to_string();
                job.error = Some(error);
            }
        }
        if let Ok(mut flags) = self.cancel_flags.write() {
            flags.remove(id);
        }
        self.notify.notify_waiters();
    }

    pub fn mark_cancelled(&self, id: &str, phase: impl Into<String>) {
        let phase_str = phase.into();
        if let Ok(mut jobs) = self.jobs.write() {
            if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
                job.status = JobStatus::Cancelled;
                job.finished_at_ms = Some(now_millis());
                job.progress.phase = phase_str;
            }
        }
        if let Ok(mut flags) = self.cancel_flags.write() {
            flags.remove(id);
        }
        self.notify.notify_waiters();
    }

    pub fn request_cancel(&self, id: &str) -> Result<JobRecord, JobCancelError> {
        let mut notify_now = false;
        let out = {
            let mut jobs = self
                .jobs
                .write()
                .map_err(|_| JobCancelError::NotFound(id.to_string()))?;
            let Some(job) = jobs.iter_mut().find(|j| j.id == id) else {
                return Err(JobCancelError::NotFound(id.to_string()));
            };
            if job.status.is_terminal() {
                return Err(JobCancelError::AlreadyFinished(job.status));
            }
            if let Ok(flags) = self.cancel_flags.read() {
                if let Some(flag) = flags.get(id) {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            if job.status == JobStatus::Queued {
                job.status = JobStatus::Cancelled;
                job.finished_at_ms = Some(now_millis());
                job.progress.phase = "cancelled".to_string();
                notify_now = true;
            } else {
                job.progress.phase = "cancelling".to_string();
            }
            job.clone()
        };
        if notify_now {
            if let Ok(mut flags) = self.cancel_flags.write() {
                flags.remove(id);
            }
            self.notify.notify_waiters();
        }
        Ok(out)
    }

    pub fn get_job(&self, id: &str) -> Option<JobRecord> {
        self.jobs
            .read()
            .ok()
            .and_then(|jobs| jobs.iter().find(|j| j.id == id).cloned())
    }

    pub fn list_jobs(&self, limit: usize) -> Vec<JobRecord> {
        let clamped = limit.clamp(1, self.max_retained);
        self.jobs
            .read()
            .map(|jobs| jobs.iter().take(clamped).cloned().collect())
            .unwrap_or_default()
    }

    pub fn active_count(&self) -> usize {
        self.jobs
            .read()
            .map(|jobs| jobs.iter().filter(|j| !j.status.is_terminal()).count())
            .unwrap_or(0)
    }

    pub async fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if self.active_count() == 0 {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return self.active_count() == 0;
            }
        }
    }
}
