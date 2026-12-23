//! Worker Pool for asynchronous job execution
//!
//! This module implements the rwf Worker Pool that executes jobs
//! asynchronously on a fixed number of worker threads.

use crate::backend::{ArchiveHandler, FilesystemBackend};
use crate::job::{JobEvent, JobExecutor, JobKind, JobSpec};
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

/// How long a job that only looks things up may hold a worker. A drive that stopped
/// answering keeps such a job waiting for up to `DirectoryReadTimeoutMs`; four of them
/// used to hold every worker, and with them the panes on healthy drives.
const LOOKUP_HOLD: Duration = Duration::from_millis(500);

/// Jobs that read directory or drive information and change nothing, so any number of
/// them can wait at once.
fn is_lookup(kind: &JobKind) -> bool {
    matches!(
        kind,
        JobKind::ReadDirectory { .. }
            | JobKind::CollectJumpCandidates { .. }
            | JobKind::CountDirectoryEntries { .. }
            | JobKind::ResolveFallbackPath { .. }
            | JobKind::ListDrives
    )
}

/// Worker pool managing background job execution
pub struct WorkerPool<B: FilesystemBackend, A: ArchiveHandler> {
    workers: Vec<tokio::task::JoinHandle<()>>,
    job_sender: mpsc::UnboundedSender<JobSpec>,
    event_receiver: mpsc::UnboundedReceiver<JobEvent>,
    backend: Arc<B>,
    _phantom: PhantomData<A>,
}

impl<B: FilesystemBackend + 'static, A: ArchiveHandler + 'static> WorkerPool<B, A> {
    /// Create a new worker pool with the specified number of workers
    ///
    /// # Arguments
    ///
    /// * `worker_count` - Number of worker threads to spawn (default: 4)
    /// * `backend` - The filesystem backend to use for operations
    /// * `archive_handler` - The archive handler for archive operations
    ///
    /// # Returns
    ///
    /// A new WorkerPool instance ready to accept jobs
    pub fn new(worker_count: usize, backend: Arc<B>, archive_handler: Arc<A>) -> Self {
        let (job_sender, job_receiver) = mpsc::unbounded_channel::<JobSpec>();
        let (event_sender, event_receiver) = mpsc::unbounded_channel::<JobEvent>();

        // Create a shared receiver that all workers can pull from
        let job_receiver = Arc::new(tokio::sync::Mutex::new(job_receiver));

        let mut workers = Vec::new();

        for worker_id in 0..worker_count {
            let job_rx = Arc::clone(&job_receiver);
            let event_tx = event_sender.clone();
            let backend = Arc::clone(&backend);
            let archive_handler = Arc::clone(&archive_handler);

            let handle = tokio::spawn(async move {
                tracing::debug!("Worker {} started", worker_id);

                // Create a JobExecutor for this worker
                let executor = Arc::new(JobExecutor::new(backend, archive_handler, event_tx));
                // Lookups that outlasted `LOOKUP_HOLD` and finish on their own.
                let mut waiting = JoinSet::new();

                loop {
                    // Lock the receiver and try to get a job
                    let spec = {
                        let mut rx = job_rx.lock().await;
                        rx.recv().await
                    };

                    match spec {
                        Some(spec) => {
                            tracing::debug!(
                                "Worker {} executing job job_id={:?} kind={:?}",
                                worker_id,
                                spec.id,
                                spec.kind
                            );

                            if is_lookup(&spec.kind) {
                                while waiting.try_join_next().is_some() {}
                                let executor = Arc::clone(&executor);
                                let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
                                waiting.spawn(async move {
                                    executor.execute(spec).await;
                                    drop(done_tx);
                                });
                                let _ = tokio::time::timeout(LOOKUP_HOLD, done_rx).await;
                            } else {
                                executor.execute(spec).await;
                            }
                        }
                        None => {
                            while waiting.join_next().await.is_some() {}
                            tracing::debug!("Worker {} shutting down", worker_id);
                            break;
                        }
                    }
                }
            });

            workers.push(handle);
        }

        Self {
            workers,
            job_sender,
            event_receiver,
            backend,
            _phantom: PhantomData,
        }
    }

    /// Detect file conflicts for a copy/move operation
    ///
    /// Returns a list of conflicts (source/dest pairs that exist)
    pub async fn detect_conflicts(
        &self,
        sources: &[crate::model::Location],
        dest: &crate::model::Location,
    ) -> Vec<crate::model::conflict::ConflictPair> {
        crate::job::detect_conflicts(
            sources,
            dest,
            self.backend.as_ref(),
            crate::job::JobId::new(),
            0,
        )
        .await
        .unwrap_or_default()
    }

    /// Submit a job to the worker pool
    ///
    /// Jobs are executed in FIFO order by available workers.
    ///
    /// # Arguments
    ///
    /// * `spec` - The job specification to execute
    pub fn submit_job(&self, spec: JobSpec) {
        if let Err(e) = self.job_sender.send(spec) {
            tracing::error!("Failed to submit job: {}", e);
        }
    }

    /// Try to receive a job event without blocking
    ///
    /// Returns None if no events are available.
    pub fn try_recv_event(&mut self) -> Option<JobEvent> {
        self.event_receiver.try_recv().ok()
    }

    /// Receive a job event, waiting if necessary
    ///
    /// Returns None if the event channel is closed.
    pub async fn recv_event(&mut self) -> Option<JobEvent> {
        self.event_receiver.recv().await
    }

    /// Shutdown the worker pool
    ///
    /// Drops the job sender, causing all workers to exit after completing
    /// their current jobs.
    pub async fn shutdown(self) {
        // Drop the sender to signal workers to exit
        drop(self.job_sender);

        // Wait for all workers to finish
        for worker in self.workers {
            if let Err(e) = worker.await {
                tracing::error!("Worker panicked during shutdown: {}", e);
            }
        }

        tracing::info!("Worker pool shut down");
    }

    /// Shut down like [`shutdown`](Self::shutdown), but stop waiting after `grace`.
    ///
    /// Cancellation is a flag the executor checks between steps; it cannot interrupt
    /// a blocking OS call already in flight. A listing of an unreachable SMB share
    /// sits in the OS for ~20 s, and quitting behind it froze the app for that long.
    /// Returns `false` when workers were abandoned; they die with the process.
    pub async fn shutdown_within(self, grace: std::time::Duration) -> bool {
        let finished = tokio::time::timeout(grace, self.shutdown()).await.is_ok();
        if !finished {
            tracing::warn!(
                "Worker pool still busy after {} ms; abandoning its jobs",
                grace.as_millis()
            );
        }
        finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::LocalFilesystemBackend;
    use crate::backend::MockArchiveHandler;
    use crate::job::{JobKind, JobSpec};
    use crate::model::Location;
    use std::path::PathBuf;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn test_worker_pool_creation() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let pool = WorkerPool::new(4, backend, archive_handler);

        // Pool should be created successfully
        assert_eq!(pool.workers.len(), 4);
    }

    #[tokio::test]
    async fn test_job_submission() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let mut pool = WorkerPool::new(2, backend, archive_handler);

        let spec = JobSpec::new(JobKind::ReadDirectory {
            location: Location::Local(PathBuf::from("/test")),
        });

        let job_id = spec.id;
        pool.submit_job(spec);

        // Should receive started event
        let event = pool.recv_event().await;
        assert!(matches!(event, Some(JobEvent::Started(id)) if id == job_id));

        // Should receive completed or failed event (directory may not exist)
        let event = pool.recv_event().await;
        assert!(
            matches!(event, Some(JobEvent::Completed(id, _) | JobEvent::Failed(id, _)) if id == job_id)
        );
    }

    #[tokio::test]
    async fn test_multiple_jobs_fifo() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let mut pool = WorkerPool::new(1, backend, archive_handler); // Single worker to ensure FIFO

        let spec1 = JobSpec::new(JobKind::ReadDirectory {
            location: Location::Local(PathBuf::from("/test1")),
        });
        let id1 = spec1.id;

        let spec2 = JobSpec::new(JobKind::ReadDirectory {
            location: Location::Local(PathBuf::from("/test2")),
        });
        let id2 = spec2.id;

        pool.submit_job(spec1);
        pool.submit_job(spec2);

        // First job should start first
        let event = pool.recv_event().await;
        assert!(matches!(event, Some(JobEvent::Started(id)) if id == id1));

        // First job should complete or fail
        let event = pool.recv_event().await;
        assert!(
            matches!(event, Some(JobEvent::Completed(id, _) | JobEvent::Failed(id, _)) if id == id1)
        );

        // Second job should start
        let event = pool.recv_event().await;
        assert!(matches!(event, Some(JobEvent::Started(id)) if id == id2));

        // Second job should complete or fail
        let event = pool.recv_event().await;
        assert!(
            matches!(event, Some(JobEvent::Completed(id, _) | JobEvent::Failed(id, _)) if id == id2)
        );
    }

    /// An archive on a drive that never answers: listing it ends only on cancellation.
    struct UnansweredArchive;

    #[async_trait::async_trait]
    impl ArchiveHandler for UnansweredArchive {
        async fn list_entries(
            &self,
            _location: &Location,
            cancel_token: &CancellationToken,
        ) -> anyhow::Result<Vec<crate::model::FileEntry>> {
            // Blocks its thread, as the real handlers do. The end is far beyond what the
            // test waits for, so that a failing test can still finish.
            for _ in 0..6000 {
                if cancel_token.is_cancelled() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            anyhow::bail!("Operation cancelled")
        }

        async fn extract_file(
            &self,
            _source: &Location,
            _dest: &Location,
            _cancel_token: &CancellationToken,
        ) -> anyhow::Result<()> {
            unimplemented!()
        }

        async fn extract_all(
            &self,
            _archive: &Location,
            _dest: &Location,
            _cancel_token: &CancellationToken,
        ) -> anyhow::Result<()> {
            unimplemented!()
        }

        async fn create_archive(
            &self,
            _sources: &[Location],
            _dest: &Location,
            _cancel_token: &CancellationToken,
        ) -> anyhow::Result<()> {
            unimplemented!()
        }

        fn is_archive(&self, _filename: &str) -> bool {
            true
        }
    }

    fn read(location: Location) -> JobSpec {
        JobSpec::new(JobKind::ReadDirectory { location })
    }

    /// Restoring tabs on unreachable drives must not hold back the other tabs.
    #[tokio::test]
    async fn unanswered_reads_do_not_hold_up_a_healthy_one() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let mut pool = WorkerPool::new(1, backend, Arc::new(UnansweredArchive));

        let mut stuck = Vec::new();
        for i in 0..3 {
            let file = dir.path().join(format!("{i}.zip"));
            std::fs::write(&file, "x").unwrap();
            let spec = read(Location::Archive {
                archive_path: Box::new(Location::Local(file)),
                inner_path: PathBuf::new(),
            });
            stuck.push((spec.id, spec.cancel_token.clone()));
            pool.submit_job(spec);
        }
        let healthy = read(Location::Local(dir.path().to_path_buf()));
        let healthy_id = healthy.id;
        pool.submit_job(healthy);

        let finished = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match pool.recv_event().await {
                    Some(JobEvent::Completed(id, _) | JobEvent::Failed(id, _)) => break id,
                    Some(_) => {}
                    None => panic!("pool closed"),
                }
            }
        })
        .await
        .expect("the healthy read finishes while the others wait");
        assert_eq!(finished, healthy_id);

        // Cancelling still reaches a read that no longer holds a worker.
        for (_, cancel) in &stuck {
            cancel.cancel();
        }
        assert!(pool.shutdown_within(Duration::from_secs(20)).await);
    }

    #[tokio::test]
    async fn test_shutdown() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let pool = WorkerPool::new(2, backend, archive_handler);

        // Shutdown should complete without hanging
        pool.shutdown().await;
    }

    #[tokio::test]
    async fn test_shutdown_within_finishes_idle_pool() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let pool = WorkerPool::new(2, backend, archive_handler);

        assert!(pool.shutdown_within(Duration::from_secs(5)).await);
    }

    /// A worker parked in a call that never returns — a directory listing on an
    /// unreachable SMB host holds ~20 s in the OS — must not hold quit hostage.
    #[tokio::test]
    async fn test_shutdown_within_gives_up_on_stuck_worker() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let mut pool = WorkerPool::new(1, backend, archive_handler);
        pool.workers
            .push(tokio::spawn(std::future::pending::<()>()));

        let started = std::time::Instant::now();
        assert!(!pool.shutdown_within(Duration::from_millis(100)).await);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
