//! Background transcriptions (a file, or an entry transcribed again), one at
//! a time in chunks that yield to dictation. Progress is kept in memory.

use anyhow::{anyhow, Result};
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

use crate::actions::process_transcription_output;
use crate::audio_toolkit::audio::save_wav_to_writer;
use crate::audio_toolkit::{decode_audio_file, read_wav_samples};
use crate::managers::history::{HistoryEntry, HistoryManager};
use crate::managers::transcription::{
    panic_payload_message, ChunkControl, Transcription, TranscriptionManager,
};
use crate::notices::{self, Notice, NoticeCode, NoticeSource};

/// How often a waiting chunk checks whether dictation has finished.
const DICTATION_POLL: Duration = Duration::from_millis(200);

static IMPORT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Owns both names from exclusive reservation until the history row is saved.
/// Failed imports can only remove their own files, never another job's WAV.
struct ReservedImport {
    recording: PathBuf,
    partial: PathBuf,
    keep: bool,
}

impl ReservedImport {
    fn new(
        directory: &Path,
        timestamp: i64,
        sequence: &AtomicU64,
    ) -> Result<(Self, std::fs::File)> {
        for _ in 0..1000 {
            let id = sequence.fetch_add(1, Ordering::Relaxed);
            let recording = directory.join(format!(
                "handy-file-{timestamp}-{}-{id}.wav",
                std::process::id()
            ));
            let reservation = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&recording)
            {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            };
            drop(reservation);
            let partial = recording.with_extension("wav.partial");
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
            {
                Ok(file) => {
                    return Ok((
                        Self {
                            recording,
                            partial,
                            keep: false,
                        },
                        file,
                    ))
                }
                Err(e) => {
                    remove_recording(&recording);
                    if e.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(e.into());
                    }
                }
            }
        }
        Err(anyhow!("Could not reserve a unique imported recording"))
    }

    fn write(&self, partial_file: std::fs::File, samples: &[f32]) -> Result<()> {
        save_wav_to_writer(std::io::BufWriter::new(partial_file), samples)?;
        // Both paths are ours. Only publish the completed WAV to History.
        std::fs::rename(&self.partial, &self.recording)?;
        Ok(())
    }
}

impl Drop for ReservedImport {
    fn drop(&mut self) {
        remove_recording(&self.partial);
        if !self.keep {
            remove_recording(&self.recording);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TranscriptionJobStatus {
    /// Waiting behind another job.
    Queued,
    /// `percent` of the audio is transcribed.
    Running {
        percent: u8,
    },
    /// The entry has its new text, or the job was cancelled.
    Finished,
    Failed {
        error: String,
    },
}

/// A background transcription of one History entry.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct TranscriptionJob {
    pub entry_id: i64,
    pub status: TranscriptionJobStatus,
}

struct Running {
    entry_id: i64,
    cancelled: Arc<AtomicBool>,
    whole_clip: bool,
}

impl Running {
    fn cancel(&self, dictation_in_progress: bool, interrupt: impl FnOnce()) {
        self.cancelled.store(true, Ordering::Release);
        if self.whole_clip && !dictation_in_progress {
            interrupt();
        }
    }
}

#[derive(Default)]
struct Jobs {
    /// Entry ids waiting to be transcribed again. They go before files:
    /// someone is waiting on them.
    retries: VecDeque<i64>,
    /// Entry ids of files waiting to be transcribed.
    files: VecDeque<i64>,
    running: Option<Running>,
}

impl Jobs {
    fn has(&self, entry_id: i64) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.entry_id == entry_id)
            || self.retries.contains(&entry_id)
            || self.files.contains(&entry_id)
    }

    fn is_idle(&self) -> bool {
        self.running.is_none() && self.retries.is_empty() && self.files.is_empty()
    }

    /// Drops the entry from the queues; whether it was in one.
    fn unqueue(&mut self, entry_id: i64) -> bool {
        let before = self.retries.len() + self.files.len();
        self.retries.retain(|&id| id != entry_id);
        self.files.retain(|&id| id != entry_id);
        self.retries.len() + self.files.len() != before
    }
}

pub struct TranscriptionJobManager {
    app: AppHandle,
    jobs: Mutex<Jobs>,
    wake: Condvar,
}

impl TranscriptionJobManager {
    /// Starts the thread that runs the jobs.
    pub fn new(app: &AppHandle) -> Arc<Self> {
        let manager = Arc::new(Self {
            app: app.clone(),
            jobs: Mutex::new(Jobs::default()),
            wake: Condvar::new(),
        });
        let runner = Arc::clone(&manager);
        thread::Builder::new()
            .name("transcription-jobs".into())
            .spawn(move || runner.run_jobs())
            .expect("Failed to start the transcription job thread");
        manager
    }

    fn lock(&self) -> MutexGuard<'_, Jobs> {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Decodes `path` into a recording, then adds it to History and queues
    /// it. The recording exists first, so no entry is ever without audio.
    pub fn transcribe_file(&self, path: PathBuf) -> Result<HistoryEntry> {
        // A malformed file may panic the decoder.
        let samples = catch_unwind(AssertUnwindSafe(|| decode_audio_file(&path))).unwrap_or_else(
            |payload| {
                Err(anyhow!(
                    "Failed to read the file: {}",
                    panic_payload_message(payload.as_ref())
                ))
            },
        )?;
        if samples.is_empty() {
            return Err(anyhow!("The file has no audio"));
        }

        let hm = self.app.state::<Arc<HistoryManager>>();
        let directory = hm.get_audio_file_path("");
        let (mut recording, partial_file) = ReservedImport::new(
            &directory,
            chrono::Utc::now().timestamp_millis(),
            &IMPORT_SEQUENCE,
        )?;
        recording.write(partial_file, &samples)?;
        let file_name = recording
            .recording
            .file_name()
            .ok_or_else(|| anyhow!("Imported recording has no file name"))?
            .to_string_lossy()
            .into_owned();
        drop(samples);

        let source_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let entry = hm.save_file_entry(file_name, source_name)?;
        recording.keep = true;
        info!("Queued file transcription for history entry {}", entry.id);
        self.queue(entry.id, false);
        Ok(entry)
    }

    /// Queues the entry to be transcribed again from its recording, ahead
    /// of any file.
    pub fn retry(&self, entry_id: i64) {
        self.queue(entry_id, true);
    }

    /// Queues the entry to be transcribed from its recording, unless it
    /// already is.
    fn queue(&self, entry_id: i64, retry: bool) {
        {
            let mut jobs = self.lock();
            if jobs.has(entry_id) {
                return;
            }
            if retry {
                jobs.retries.push_back(entry_id);
            } else {
                jobs.files.push_back(entry_id);
            }
            self.sync_job_active(&jobs);
        }
        self.emit(entry_id, TranscriptionJobStatus::Queued);
        crate::tray::update_tray_menu(&self.app);
        self.wake.notify_one();
    }

    /// Stops the entry's job: a queued one is dropped, a running one stops
    /// before its next chunk.
    pub fn cancel(&self, entry_id: i64) {
        let (was_queued, idle) = {
            let mut jobs = self.lock();
            let was_queued = jobs.unqueue(entry_id);
            if let Some(running) = jobs.running.as_ref().filter(|r| r.entry_id == entry_id) {
                running.cancel(crate::tray::dictation_in_progress(&self.app), || {
                    self.app
                        .state::<Arc<TranscriptionManager>>()
                        .cancel_transcription();
                });
            }
            self.sync_job_active(&jobs);
            (was_queued, jobs.is_idle())
        };
        // A running job reports its own end from the job loop; a queued one
        // never reaches it, so it is reported here.
        if was_queued {
            if idle && !crate::tray::dictation_in_progress(&self.app) {
                self.app
                    .state::<Arc<TranscriptionManager>>()
                    .maybe_unload_immediately("background transcription");
            }
            crate::tray::update_tray_menu(&self.app);
            self.emit(entry_id, TranscriptionJobStatus::Finished);
        }
    }

    /// Keeps the model held for as long as any job is queued or running.
    fn sync_job_active(&self, jobs: &Jobs) {
        self.app
            .state::<Arc<TranscriptionManager>>()
            .set_job_active(!jobs.is_idle());
    }

    fn emit(&self, entry_id: i64, status: TranscriptionJobStatus) {
        if let Err(e) = (TranscriptionJob { entry_id, status }).emit(&self.app) {
            error!("Failed to emit transcription job event: {}", e);
        }
    }

    fn run_jobs(&self) {
        loop {
            let (entry_id, cancelled) = {
                let mut jobs = self.lock();
                let entry_id = loop {
                    if let Some(entry_id) =
                        jobs.retries.pop_front().or_else(|| jobs.files.pop_front())
                    {
                        break entry_id;
                    }
                    jobs = self
                        .wake
                        .wait(jobs)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                };
                let cancelled = Arc::new(AtomicBool::new(false));
                jobs.running = Some(Running {
                    entry_id,
                    cancelled: Arc::clone(&cancelled),
                    whole_clip: false,
                });
                (entry_id, cancelled)
            };
            self.emit(entry_id, TranscriptionJobStatus::Running { percent: 0 });

            // A panic fails only this job; the rest of the loop still has to
            // run, or the model would stay held and the queue stuck.
            let result = catch_unwind(AssertUnwindSafe(|| self.run_job(entry_id, &cancelled)))
                .unwrap_or_else(|payload| Err(crashed(payload.as_ref())));

            let idle = {
                let mut jobs = self.lock();
                jobs.running = None;
                self.sync_job_active(&jobs);
                jobs.is_idle()
            };
            let tm = self.app.state::<Arc<TranscriptionManager>>();
            if idle {
                // A dictation under way unloads the model itself when it ends.
                if !crate::tray::dictation_in_progress(&self.app) {
                    tm.maybe_unload_immediately("background transcription");
                }
                crate::tray::update_tray_menu(&self.app);
            }
            let status = match result {
                Err(e) if !cancelled.load(Ordering::Acquire) => {
                    warn!("Transcription of history entry {} failed: {}", entry_id, e);
                    notices::raise(
                        &self.app,
                        Notice::new(NoticeCode::FileTranscriptionFailed, NoticeSource::File)
                            .with_detail(e.to_string()),
                    );
                    TranscriptionJobStatus::Failed {
                        error: e.to_string(),
                    }
                }
                Ok(JobEnd::Finished {
                    post_process_failed,
                }) => {
                    // Clear first, so the warning about this job survives it.
                    notices::clear(&self.app, NoticeSource::File);
                    if post_process_failed {
                        notices::raise(
                            &self.app,
                            Notice::new(NoticeCode::FilePostProcessFailed, NoticeSource::File),
                        );
                    }
                    TranscriptionJobStatus::Finished
                }
                _ => TranscriptionJobStatus::Finished,
            };
            self.emit(entry_id, status);
        }
    }

    fn run_job(&self, entry_id: i64, cancelled: &AtomicBool) -> Result<JobEnd> {
        let hm = Arc::clone(&self.app.state::<Arc<HistoryManager>>());
        let tm = Arc::clone(&self.app.state::<Arc<TranscriptionManager>>());
        let entry = tauri::async_runtime::block_on(hm.get_entry_by_id(entry_id))?
            .ok_or_else(|| anyhow!("History entry {} not found", entry_id))?;
        let samples = read_wav_samples(hm.get_audio_file_path(&entry.file_name))
            .map_err(|e| anyhow!("Failed to load audio: {}", e))?;
        if samples.is_empty() {
            return Err(anyhow!("Recording has no audio samples"));
        }

        let control = Control {
            jobs: &self.jobs,
            dictation_in_progress: &|| crate::tray::dictation_in_progress(&self.app),
            emit_progress: &|percent| {
                self.emit(entry.id, TranscriptionJobStatus::Running { percent });
            },
            entry_id: entry.id,
            cancelled,
            percent: Cell::new(0),
        };
        let Some(Transcription { text, language }) =
            tm.transcribe_in_chunks(samples, entry.source_name.as_deref(), &control)?
        else {
            return Ok(JobEnd::Cancelled);
        };
        if text.is_empty() {
            hm.mark_no_speech(entry.id)?;
            return Err(anyhow!("Recording contains no speech"));
        }
        if cancelled.load(Ordering::Acquire) {
            return Ok(JobEnd::Cancelled);
        }

        let processed = tauri::async_runtime::block_on(process_transcription_output(
            &self.app,
            &text,
            entry.post_process_requested,
        ));
        // Post-processing can take a while; a cancel during it still wins.
        if cancelled.load(Ordering::Acquire) {
            return Ok(JobEnd::Cancelled);
        }
        let post_process_failed = processed.post_process_failed;
        hm.update_transcription(
            entry.id,
            text,
            processed.post_processed_text,
            processed.post_process_prompt,
            language,
        )?;
        Ok(JobEnd::Finished {
            post_process_failed,
        })
    }
}

/// A cancelled job changes no notices.
enum JobEnd {
    Finished { post_process_failed: bool },
    Cancelled,
}

/// Best-effort cleanup; the caller is already reporting the failure.
fn remove_recording(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            error!("Failed to remove {}: {}", path.display(), e);
        }
    }
}

fn crashed(payload: &(dyn std::any::Any + Send)) -> anyhow::Error {
    anyhow!("Transcription crashed: {}", panic_payload_message(payload))
}

struct Control<'a> {
    jobs: &'a Mutex<Jobs>,
    dictation_in_progress: &'a dyn Fn() -> bool,
    emit_progress: &'a dyn Fn(u8),
    entry_id: i64,
    cancelled: &'a AtomicBool,
    /// The last percent reported; the job starts at 0.
    percent: Cell<u8>,
}

impl ChunkControl for Control<'_> {
    fn started(&self, whole_clip: bool) {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(running) = jobs.running.as_mut() {
            if running.entry_id == self.entry_id {
                running.whole_clip = whole_clip;
            }
        }
    }

    fn proceed(&self) -> bool {
        // Dictation goes first: wait out a recording and its transcription.
        // A chunk started while a stream is open would end that stream.
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return false;
            }
            if !(self.dictation_in_progress)() {
                return true;
            }
            thread::sleep(DICTATION_POLL);
        }
    }

    fn progress(&self, done: usize, total: usize) {
        // The chunk a cancel caught still finishes; don't report it as running.
        if self.cancelled.load(Ordering::Acquire) {
            return;
        }
        let percent = (done * 100 / total.max(1)).min(100) as u8;
        if self.percent.replace(percent) == percent {
            return;
        }
        (self.emit_progress)(percent);
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;

    #[test]
    fn control_started_sets_cancel_policy_for_only_its_running_job() {
        for (entry_id, whole_clip, dictation, expected_interrupts) in [
            (1, true, false, 1),
            (1, true, true, 0),
            (1, false, false, 0),
            (2, true, false, 0),
        ] {
            let cancelled = Arc::new(AtomicBool::new(false));
            let jobs = Mutex::new(Jobs {
                running: Some(Running {
                    entry_id: 1,
                    cancelled: Arc::clone(&cancelled),
                    whole_clip: entry_id == 1 && !whole_clip,
                }),
                ..Jobs::default()
            });
            let progress = Cell::new(0);
            let control = Control {
                jobs: &jobs,
                dictation_in_progress: &|| dictation,
                emit_progress: &|percent| progress.set(percent),
                entry_id,
                cancelled: &cancelled,
                percent: Cell::new(0),
            };
            control.started(whole_clip);
            if !dictation {
                assert!(control.proceed());
            }
            control.progress(1, 4);
            assert_eq!(progress.get(), 25);
            let interrupts = Cell::new(0);
            jobs.lock()
                .unwrap()
                .running
                .as_ref()
                .unwrap()
                .cancel(dictation, || {
                    interrupts.set(interrupts.get() + 1);
                });
            assert!(cancelled.load(Ordering::Acquire));
            assert_eq!(interrupts.get(), expected_interrupts);
            assert!(!control.proceed());
            control.progress(1, 1);
            assert_eq!(
                progress.get(),
                25,
                "cancelled jobs must not report progress"
            );
        }
    }

    #[test]
    fn cancelling_whole_retry_interrupts_engine_only_without_dictation() {
        for (whole_clip, dictation, expected_interrupts) in
            [(true, false, 1), (true, true, 0), (false, false, 0)]
        {
            let running = Running {
                entry_id: 1,
                cancelled: Arc::new(AtomicBool::new(false)),
                whole_clip,
            };
            let interrupts = Cell::new(0);
            running.cancel(dictation, || interrupts.set(interrupts.get() + 1));
            assert!(running.cancelled.load(Ordering::Acquire));
            assert_eq!(interrupts.get(), expected_interrupts);
        }
    }

    #[test]
    fn concurrent_imports_at_identical_time_own_distinct_wavs() {
        let directory = tempfile::tempdir().unwrap();
        let sequence = AtomicU64::new(0);
        let barrier = std::sync::Barrier::new(2);
        let paths = std::thread::scope(|scope| {
            let handles: Vec<_> = [0.25_f32, -0.25]
                .into_iter()
                .map(|sample| {
                    let (directory, sequence, barrier) = (directory.path(), &sequence, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        let (mut reserved, file) =
                            ReservedImport::new(directory, 123, sequence).unwrap();
                        reserved.write(file, &[sample; 100]).unwrap();
                        reserved.keep = true;
                        reserved.recording.clone()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_ne!(paths[0], paths[1]);
        assert!(read_wav_samples(&paths[0]).unwrap()[0] > 0.0);
        assert!(read_wav_samples(&paths[1]).unwrap()[0] < 0.0);
    }

    #[test]
    fn collision_and_failed_import_do_not_truncate_or_remove_existing_recording() {
        let directory = tempfile::tempdir().unwrap();
        let sequence = AtomicU64::new(0);
        let existing = directory
            .path()
            .join(format!("handy-file-123-{}-0.wav", std::process::id()));
        std::fs::write(&existing, b"existing recording").unwrap();
        let (reserved, file) = ReservedImport::new(directory.path(), 123, &sequence).unwrap();
        assert_ne!(reserved.recording, existing);
        let owned = reserved.recording.clone();
        let partial = reserved.partial.clone();
        drop(file);
        drop(reserved); // Failure before History save cleans up only our reservation.
        assert_eq!(std::fs::read(existing).unwrap(), b"existing recording");
        assert!(!owned.exists());
        assert!(!partial.exists());
    }
}
