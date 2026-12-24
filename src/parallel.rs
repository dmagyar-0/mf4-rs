//! Work split over the processor's cores, and results shared between the
//! parts. On `wasm32` everything runs on the calling thread.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::error::MdfError;
use crate::signal::Signal;

/// Samples (or bytes / 8) below which starting threads costs more than it
/// saves: about a millisecond of decoding.
const WORTH_SPLITTING: u64 = 1 << 18;

/// Most threads used at once: beyond this, memory is the limit.
const MAX_THREADS: usize = 8;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Threads worth using for `work` samples: 1 for little work, and inside a
/// part of a larger split.
pub(crate) fn threads(work: u64) -> usize {
    #[cfg(target_arch = "wasm32")]
    let _ = (work, WORTH_SPLITTING, MAX_THREADS);
    #[cfg(not(target_arch = "wasm32"))]
    if work >= WORTH_SPLITTING && !split::IN_A_PART.get() {
        static CORES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        return *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS)));
    }
    1
}

/// `f(0)`, …, `f(count - 1)`, on several cores when `work` (in samples) is
/// worth it.
pub(crate) fn map<T: Send>(count: usize, work: u64, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let threads = threads(work).min(count);
    #[cfg(not(target_arch = "wasm32"))]
    if threads > 1 {
        return split::map(threads, count, f);
    }
    let _ = threads;
    (0..count).map(f).collect()
}

#[cfg(not(target_arch = "wasm32"))]
mod split {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    thread_local! {
        /// Whether this thread works on a part of a split, which is not split again.
        pub(super) static IN_A_PART: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn map<T: Send>(threads: usize, count: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
        let next = AtomicUsize::new(0);
        let done = Mutex::new(Vec::with_capacity(count));
        let work = || {
            struct Leave;
            impl Drop for Leave {
                fn drop(&mut self) {
                    IN_A_PART.set(false);
                }
            }
            IN_A_PART.set(true);
            let _leave = Leave;
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= count {
                    break;
                }
                let result = f(i);
                super::lock(&done).push((i, result));
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..threads {
                // Without a further thread the ones there are do all the work.
                if std::thread::Builder::new().spawn_scoped(scope, work).is_err() {
                    break;
                }
            }
            work();
        });
        let mut done = done.into_inner().unwrap_or_else(|e| e.into_inner());
        done.sort_unstable_by_key(|(i, _)| *i);
        done.into_iter().map(|(_, result)| result).collect()
    }
}

/// `read(0)`, …, `read(count - 1)` as `read_many` returns them, or the first
/// error. `samples` is the size of the whole read; `None` means that the first
/// signal has to tell it (a time window).
pub(crate) fn signals(
    count: usize,
    samples: Option<u64>,
    read: impl Fn(usize) -> Result<Signal, MdfError> + Sync,
) -> Result<Vec<Signal>, MdfError> {
    let mut signals = Vec::with_capacity(count);
    if samples.is_none() && count > 0 {
        signals.push(read(0)?);
    }
    let first = signals.len();
    let samples = samples.unwrap_or_else(|| {
        let each = signals.first().map_or(0, |s| s.values.len() as u64);
        each.saturating_mul((count - first) as u64)
    });
    if threads(samples) == 1 {
        // Stops at the first error.
        for i in first..count {
            signals.push(read(i)?);
        }
        return Ok(signals);
    }
    for signal in map(count - first, samples, |i| read(first + i)) {
        signals.push(signal?);
    }
    Ok(signals)
}

/// Results that several channels need, such as a time axis: each is made
/// once, by the first to ask; others wait for it.
pub(crate) struct Shared<K, V>(Mutex<HashMap<K, Slot<V>>>);

type Slot<V> = Arc<Mutex<Option<Arc<V>>>>;

impl<K: Hash + Eq, V> Shared<K, V> {
    pub(crate) fn new() -> Self {
        Shared(Mutex::new(HashMap::new()))
    }

    /// The result for `key`, made by `make` if there is none yet. An error is
    /// not kept.
    pub(crate) fn get(&self, key: K, make: impl FnOnce() -> Result<V, MdfError>) -> Result<Arc<V>, MdfError> {
        let slot = lock(&self.0).entry(key).or_default().clone();
        let mut slot = lock(&slot);
        if let Some(made) = &*slot {
            return Ok(made.clone());
        }
        let made = Arc::new(make()?);
        *slot = Some(made.clone());
        Ok(made)
    }
}

#[cfg(test)]
mod tests {
    use super::{Shared, map, signals, threads};
    use crate::error::MdfError;
    use crate::signal::Signal;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn results_keep_their_order_and_parts_are_not_split_again() {
        for work in [0, u64::MAX] {
            let got = map(1000, work, |i| {
                let inner = map(3, u64::MAX, |j| j);
                assert_eq!(inner, [0, 1, 2]);
                (i, threads(u64::MAX))
            });
            assert!(got.iter().enumerate().all(|(i, (at, _))| i == *at));
            assert!(work == 0 || threads(work) == 1 || got.iter().all(|(_, inner)| *inner == 1));
        }
        assert!(map(0, u64::MAX, |i| i).is_empty());
    }

    #[test]
    fn a_panic_in_a_part_reaches_the_caller_and_leaves_the_thread_usable() {
        let before = threads(u64::MAX);
        let result = std::panic::catch_unwind(|| map(8, u64::MAX, |i| assert_ne!(i, 5)));
        assert!(result.is_err());
        assert_eq!(threads(u64::MAX), before);
    }

    #[test]
    fn the_first_error_in_order_is_returned() {
        let read = |i: usize| match i {
            3 | 6 => Err(MdfError::InvalidArgument(format!("signal {i}"))),
            _ => Ok(Signal {
                name: i.to_string(),
                unit: None,
                timestamps: Vec::new(),
                values: vec![None; 1 << 18],
            }),
        };
        for samples in [Some(0), Some(u64::MAX), None] {
            let error = signals(8, samples, read).unwrap_err().to_string();
            assert!(error.contains("signal 3"), "{error}");
            let names: Vec<_> = signals(3, samples, read).unwrap().into_iter().map(|s| s.name).collect();
            assert_eq!(names, ["0", "1", "2"]);
        }
    }

    #[test]
    fn a_shared_result_is_made_once_and_errors_are_not_kept() {
        let shared = Shared::new();
        let made = AtomicUsize::new(0);
        assert!(shared.get(1, || Err(MdfError::InvalidArgument("no".into()))).is_err());
        map(64, u64::MAX, |_| {
            let value = shared.get(1, || Ok(made.fetch_add(1, Ordering::Relaxed)));
            assert_eq!(*value.unwrap(), 0);
        });
        assert_eq!(made.into_inner(), 1);
    }
}
