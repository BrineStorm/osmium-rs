// Written for this library.
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Runs work on several processors.

use std::ffi::OsStr;
use std::num::NonZero;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;

/// More threads need more memory than the time they save is worth.
const DEFAULT_THREADS: usize = 8;

/// The highest number that the environment variable can set.
const MAX_THREADS: usize = 32;

type Job = Box<dyn FnOnce() + Send>;

/// The number of large jobs of the program that no thread has started.
static LARGE_JOBS: AtomicUsize = AtomicUsize::new(0);

/// The number of threads in the pool, from `OSMIUM_POOL_THREADS` or from the
/// number of processors.
pub(crate) fn threads() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let processors = thread::available_parallelism().map_or(1, NonZero::get);
        let setting = std::env::var_os("OSMIUM_POOL_THREADS");
        pool_size(setting.as_deref(), processors)
    })
}

/// A negative setting leaves that many processors unused. Zero and texts that
/// are not numbers are the same as no setting.
fn pool_size(setting: Option<&OsStr>, processors: usize) -> usize {
    let setting = setting
        .and_then(OsStr::to_str)
        .and_then(|text| text.trim_ascii_start().parse::<i32>().ok())
        .unwrap_or(0);
    let number = setting.unsigned_abs() as usize;
    match setting {
        0 => processors.min(DEFAULT_THREADS),
        1.. => number.min(MAX_THREADS),
        _ => processors.saturating_sub(number).clamp(1, MAX_THREADS),
    }
}

/// Threads that wait for work. They start when they are first needed and end
/// after the last job when the pool is dropped.
pub(crate) struct Pool {
    jobs: Sender<Job>,
    waiting: Arc<Mutex<Receiver<Job>>>,
    started: Mutex<usize>,
    limit: usize,
}

impl Pool {
    pub fn new(limit: usize) -> Self {
        let (jobs, waiting) = channel();
        Self {
            jobs,
            waiting: Arc::new(Mutex::new(waiting)),
            started: Mutex::new(0),
            limit,
        }
    }

    /// Starts one more thread if there can be more. Returns whether the pool
    /// has any.
    fn start(&self) -> bool {
        let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        if *started < self.limit {
            let waiting = Arc::clone(&self.waiting);
            let handle = thread::Builder::new().spawn(move || work(&waiting));
            *started += usize::from(handle.is_ok());
        }
        *started > 0
    }

    /// Runs the job in another thread, or at once when there is none. A job
    /// must not wait for other jobs of the same pool.
    pub fn run<T: Send + 'static>(&self, job: impl FnOnce() -> T + Send + 'static) -> Task<T> {
        let (sender, result) = channel();
        let job: Job = Box::new(move || {
            // Nobody wants the result when the task is dropped.
            let _ = sender.send(catch_unwind(AssertUnwindSafe(job)));
        });
        if self.start() {
            if let Err(job) = self.jobs.send(job) {
                (job.0)();
            }
        } else {
            job();
        }
        Task { result, done: None }
    }
}

fn work(waiting: &Mutex<Receiver<Job>>) {
    loop {
        let job = waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv();
        match job {
            Ok(job) => job(),
            Err(_) => return,
        }
    }
}

/// Runs a job that needs only the processor in the pool of the program.
pub(crate) fn run<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Task<T> {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new(threads())).run(job)
}

/// Like `run` for a job with much memory. Runs it at once when many of them wait
/// already, so that the memory does not grow with the number of files.
pub(crate) fn run_large<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Task<T> {
    if LARGE_JOBS.load(Ordering::Relaxed) >= 2 * threads() {
        return Task::ready(job());
    }
    LARGE_JOBS.fetch_add(1, Ordering::Relaxed);
    run(move || {
        LARGE_JOBS.fetch_sub(1, Ordering::Relaxed);
        job()
    })
}

/// The result of a job, which may still be running.
pub(crate) struct Task<T> {
    result: Receiver<thread::Result<T>>,
    done: Option<thread::Result<T>>,
}

impl<T> Task<T> {
    /// A task that is done already.
    pub fn ready(value: T) -> Self {
        Self {
            result: channel().1,
            done: Some(Ok(value)),
        }
    }

    pub fn is_done(&mut self) -> bool {
        if self.done.is_none() {
            self.done = self.result.try_recv().ok();
        }
        self.done.is_some()
    }

    /// Waits for the result. A panic of the job continues here.
    pub fn wait(self) -> T {
        let result = match self.done {
            Some(done) => done,
            None => self.result.recv().unwrap_or_else(|e| Err(Box::new(e))),
        };
        result.unwrap_or_else(|panic| resume_unwind(panic))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_of_the_pool() {
        let size = |setting: &str, processors| pool_size(Some(OsStr::new(setting)), processors);
        for (processors, default) in [(1, 1), (4, 4), (8, 8), (22, 8), (64, 8)] {
            assert_eq!(pool_size(None, processors), default);
            for setting in ["", " ", "0", "-0", "x", "4x", "4 ", "1.5", "99999999999"] {
                assert_eq!(size(setting, processors), default, "{setting}");
            }
        }
        for (setting, expected) in [("1", 1), ("+3", 3), (" 9", 9), ("32", 32), ("33", 32)] {
            assert_eq!(size(setting, 4), expected);
        }
        for (setting, expected) in [("-1", 21), ("-2", 20), ("-21", 1), ("-22", 1), ("-99", 1)] {
            assert_eq!(size(setting, 22), expected);
        }
        assert_eq!(size("-2", 64), 32);
        assert_eq!(size("-2147483648", 64), 1);
    }

    #[test]
    fn order() {
        for limit in [0, 1, 4] {
            let pool = Pool::new(limit);
            let mut tasks: Vec<_> = (0..1000).map(|n| pool.run(move || n * 2)).collect();
            tasks[999].is_done();
            let results: Vec<usize> = tasks.into_iter().map(Task::wait).collect();
            assert!(results.into_iter().eq((0..1000).map(|n| n * 2)));
        }
    }

    #[test]
    fn large_jobs_keep_their_order() {
        let tasks: Vec<_> = (0..1000).map(|n| run_large(move || n * 2)).collect();
        let results: Vec<usize> = tasks.into_iter().map(Task::wait).collect();
        assert!(results.into_iter().eq((0..1000).map(|n| n * 2)));
    }

    #[test]
    fn a_panic_stops_only_its_own_job() {
        let pool = Pool::new(1);
        let task = pool.run(|| resume_unwind(Box::new(5)));
        let next = pool.run(|| 1);
        let panic = catch_unwind(AssertUnwindSafe(|| -> () { task.wait() }));
        assert_eq!(panic.unwrap_err().downcast_ref(), Some(&5));
        assert_eq!(next.wait(), 1);
    }
}
