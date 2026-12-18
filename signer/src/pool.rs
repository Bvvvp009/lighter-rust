//! A persistent pool of signing threads.
//!
//! Signing is CPU-bound arithmetic, so the way to sign many transactions faster is more cores —
//! not more concurrency. The distinction matters, because the obvious implementations both lose:
//!
//! * **Spawn per batch** (`std::thread::scope`) costs ~10–30 µs per thread to create, which is a
//!   large fraction of a single signature and swamps the win for the small batches a market maker
//!   actually places (2–10 orders per tick).
//! * **Oversubscribe** — two threads per physical core — is worse than useless. Measured on a
//!   6-core/12-thread i7-10750H: p99.9 went **165 µs → 8 340 µs** moving from 1 thread per core to
//!   2 per core, and aggregate throughput *fell*. The tail is kernel preemption, not crypto.
//!
//! So this pool keeps a fixed set of threads alive (one per **physical** core by default), hands
//! each contiguous slice of the batch, and signs the first slice on the calling thread so the
//! caller contributes instead of blocking on a reply. A batch of `n` signatures costs about
//! `ceil(n / (threads + 1))` signatures of wall-clock latency.
//!
//! ```
//! # use signer::{KeyManager, SigningPool};
//! # fn main() -> signer::Result<()> {
//! let key = KeyManager::generate_ecdsa();
//! let pool = SigningPool::with_default_threads(key);
//!
//! let hashes = [[7u8; 40]; 8];
//! let signatures = pool.sign_batch(&hashes)?;
//! assert_eq!(signatures.len(), 8);
//! # Ok(())
//! # }
//! ```
//!
//! Single signatures are signed inline with no channel traffic, so using the pool never makes the
//! one-order case slower.
//!
//! The pool owns its own key. A `LighterClient` keeps its key private (and a key is deliberately not
//! cloneable), so pair them by constructing both from the same hex: the client does HTTP/TLS and
//! transaction building, the pool does the signing. Keeping them separate also means the signing
//! threads never touch the network and the network thread never blocks on the CPU.

use crate::{KeyKind, KeyManager, Result, Signature, SignerError};
use std::sync::{mpsc, Arc};

/// Best-effort count of **physical** cores.
///
/// Signing has nothing to gain from simultaneous multithreading: the work is a single dependent
/// chain of 64-bit multiplies, so the second logical thread on a core competes with the first for
/// the same execution ports. One thread per physical core is the measured optimum, which means the
/// pool has to know how many physical cores there are — `available_parallelism()` reports logical
/// ones and is off by 2× on every machine with SMT enabled.
///
/// On x86-64 the SMT ratio is read from CPUID. Everywhere else, and on any x86-64 machine that
/// declines to answer, this falls back to `logical / 2`, which under-subscribes on a chip without
/// SMT. That is the safe direction to be wrong in: too few threads only costs throughput, while too
/// many costs an order of magnitude at the tail.
pub fn physical_cores() -> usize {
    let logical = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    #[cfg(target_arch = "x86_64")]
    if let Some(per_core) = x86_threads_per_core() {
        return (logical / per_core).max(1);
    }

    (logical / 2).max(1)
}

/// The pool's default size: one thread per physical core.
///
/// Override it if the signing threads would starve other work — them being idle is free, but they
/// are not polite when busy.
pub fn recommended_threads() -> usize {
    physical_cores()
}

/// Logical processors per physical core, from CPUID. `None` if the CPU declines to say.
///
/// `__cpuid` is a plain register read with no preconditions. It was unsafe in older
/// rustc and became safe later; the `unsafe` blocks + `allow(unused_unsafe)` keep this
/// compiling on both.
#[cfg(target_arch = "x86_64")]
fn x86_threads_per_core() -> Option<usize> {
    #![allow(unused_unsafe)]
    use std::arch::x86_64::__cpuid;

    // Leaf 0 reports the highest supported basic leaf.
    let max_leaf = unsafe { __cpuid(0) }.eax;

    // Leaf 0x1F (V2 extended topology) and its predecessor 0xB both answer sub-leaf 0 with the
    // SMT level, whose EBX[15:0] is the number of logical processors per core. Prefer 0x1F: 0xB
    // wraps at 256 logical processors.
    for leaf in [0x1F_u32, 0x0B_u32] {
        if max_leaf < leaf {
            continue;
        }
        let smt = unsafe { __cpuid(leaf) };
        let level_type = (smt.ecx >> 8) & 0xFF;
        let per_core = (smt.ebx & 0xFFFF) as usize;
        if level_type != 0 && per_core > 0 {
            return Some(per_core);
        }
    }

    // Older fallback: leaf 1 HTT flag, and 0x80000008 gives cores per package.
    let leaf1 = unsafe { __cpuid(1) };
    let hyperthreading = (leaf1.edx >> 28) & 1 == 1;
    if !hyperthreading {
        return Some(1);
    }
    let extensions = unsafe { __cpuid(0x8000_0000) }.eax;
    if extensions >= 0x8000_0008 {
        let cores = (unsafe { __cpuid(0x8000_0008) }.ecx & 0xFF) as usize + 1;
        let per_package = ((leaf1.ebx >> 16) & 0xFF) as usize;
        if cores > 0 && per_package > 0 && per_package.is_multiple_of(cores) {
            return Some(per_package / cores);
        }
    }
    None
}

/// A slice of one batch, handed to a worker.
struct Job {
    /// The whole batch, shared so a dispatch costs one `Arc` bump rather than a copy per worker.
    hashes: Arc<Vec<[u8; 40]>>,
    /// Half-open range this worker owns.
    start: usize,
    end: usize,
    reply: mpsc::Sender<Result<Vec<Signature>>>,
}

/// A fixed set of threads that sign batches of L2 hashes in parallel.
///
/// The key is shared, not cloned: signing takes `&self`, and every scheme here is deterministic in
/// its inputs apart from the Schnorr nonce, which comes from a thread-local CSPRNG. No secret
/// crosses a thread boundary.
pub struct SigningPool {
    key: Arc<KeyManager>,
    workers: Vec<mpsc::Sender<Job>>,
}

impl SigningPool {
    /// Builds a pool with exactly `threads` worker threads (minimum 1).
    ///
    /// The Schnorr generator table is built **here**, on the calling thread, if the key is Schnorr.
    /// Construction is the right place to pay a one-off 1.8 ms: paying it lazily would land it on
    /// the first batch, spread across workers that then race for the same `OnceLock`.
    pub fn new(key: KeyManager, threads: usize) -> Self {
        if key.kind() == KeyKind::Schnorr {
            crate::warmup();
        }

        let key = Arc::new(key);
        let requested = threads.max(1);
        let mut workers = Vec::with_capacity(requested);

        for index in 0..requested {
            let (sender, receiver) = mpsc::channel::<Job>();
            let worker_key = Arc::clone(&key);
            match std::thread::Builder::new()
                .name(format!("lighter-signer-{index}"))
                .spawn(move || worker_loop(&receiver, &worker_key))
            {
                // Dropping the handle detaches the thread; dropping `sender` on pool drop is what
                // makes it exit, so there is nothing to join.
                Ok(_handle) => workers.push(sender),
                Err(error) => {
                    // Degrading is better than failing: the pool still signs correctly, just with
                    // fewer lanes.
                    log::warn!(
                        "could not spawn signing thread {index}: {error}; continuing with {} thread(s)",
                        workers.len()
                    );
                    break;
                }
            }
        }

        Self { key, workers }
    }

    /// Builds a pool sized by [`recommended_threads`].
    pub fn with_default_threads(key: KeyManager) -> Self {
        Self::new(key, recommended_threads())
    }

    /// Number of live worker threads. The calling thread adds one more lane during a batch.
    pub fn threads(&self) -> usize {
        self.workers.len()
    }

    /// Signature scheme this pool signs with.
    pub fn key_kind(&self) -> KeyKind {
        self.key.kind()
    }

    /// Signs one hash on the calling thread.
    ///
    /// Deliberately not dispatched to a worker: a round trip through a channel costs a couple of
    /// microseconds and buys nothing when there is no parallelism to exploit.
    pub fn sign(&self, hash: &[u8; 40]) -> Result<Signature> {
        self.key.sign(hash)
    }

    /// Signs a batch, returning signatures **in input order**.
    ///
    /// The batch is split into contiguous slices: one per worker, plus one the calling thread signs
    /// itself. Results are reassembled by position, so ordering is independent of completion order
    /// (which is what nonce sequencing and anything that zips signatures back onto transactions
    /// depend on).
    ///
    /// Blocks the calling thread. In async code, call it from a blocking context or expect it to
    /// occupy that runtime thread for `ceil(n / (threads + 1))` signatures' worth of time.
    pub fn sign_batch(&self, hashes: &[[u8; 40]]) -> Result<Vec<Signature>> {
        let total = hashes.len();
        if total == 0 {
            return Ok(Vec::new());
        }
        // One hash, or no workers: parallelism cannot help, so skip the channel traffic entirely.
        if total == 1 || self.workers.is_empty() {
            return hashes.iter().map(|hash| self.key.sign(hash)).collect();
        }

        let shared = Arc::new(hashes.to_vec());
        let lanes = self.workers.len() + 1;
        // Ceiling division: `div_ceil` would be clearer but the SDK targets older toolchains.
        let chunk = total / lanes + usize::from(!total.is_multiple_of(lanes));

        let mut out: Vec<Option<Signature>> = vec![None; total];
        let mut pending = Vec::with_capacity(self.workers.len());
        let mut error: Option<SignerError> = None;

        // Dispatch first so the workers start while the caller is still setting up its own slice.
        for (lane, worker) in self.workers.iter().enumerate() {
            let start = chunk * (lane + 1);
            if start >= total {
                break;
            }
            let end = (start + chunk).min(total);
            let (reply, receiver) = mpsc::channel();
            let job = Job {
                hashes: Arc::clone(&shared),
                start,
                end,
                reply,
            };
            if worker.send(job).is_err() {
                error = Some(SignerError::PoolWorker("worker thread is gone".to_string()));
                break;
            }
            pending.push((start, receiver));
        }

        // The caller's own slice: this is why a batch of `lanes` costs one signature of latency
        // rather than `lanes` signatures.
        if error.is_none() {
            for (offset, hash) in hashes[..chunk.min(total)].iter().enumerate() {
                match self.key.sign(hash) {
                    Ok(signature) => out[offset] = Some(signature),
                    Err(sign_error) => {
                        error = Some(sign_error);
                        break;
                    }
                }
            }
        }

        // Always drain, even after an error: the workers are already computing and abandoning their
        // replies would leave them writing into closed channels.
        for (start, receiver) in pending {
            match receiver.recv() {
                Ok(Ok(signatures)) => {
                    for (offset, signature) in signatures.into_iter().enumerate() {
                        out[start + offset] = Some(signature);
                    }
                }
                Ok(Err(sign_error)) => {
                    error.get_or_insert(sign_error);
                }
                Err(_) => {
                    error.get_or_insert(SignerError::PoolWorker(
                        "worker dropped its reply channel without answering (panicked?)"
                            .to_string(),
                    ));
                }
            }
        }

        if let Some(sign_error) = error {
            return Err(sign_error);
        }

        Ok(out
            .into_iter()
            .map(|slot| slot.expect("every batch position is owned by exactly one lane"))
            .collect())
    }
}

fn worker_loop(receiver: &mpsc::Receiver<Job>, key: &KeyManager) {
    // `recv` fails only when every sender is dropped, i.e. the pool was dropped.
    while let Ok(job) = receiver.recv() {
        let mut signatures = Vec::with_capacity(job.end.saturating_sub(job.start));
        let mut error = None;
        for hash in &job.hashes[job.start..job.end] {
            match key.sign(hash) {
                Ok(signature) => signatures.push(signature),
                Err(sign_error) => {
                    error = Some(sign_error);
                    break;
                }
            }
        }
        // `send` fails only if the caller vanished mid-batch (it panicked), which is not our
        // problem to report — the worker just moves on to the next job.
        let _ = match error {
            Some(sign_error) => job.reply.send(Err(sign_error)),
            None => job.reply.send(Ok(signatures)),
        };
    }
}

impl std::fmt::Debug for SigningPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the key, only what it is.
        f.debug_struct("SigningPool")
            .field("key_kind", &self.key_kind())
            .field("threads", &self.threads())
            .finish()
    }
}
