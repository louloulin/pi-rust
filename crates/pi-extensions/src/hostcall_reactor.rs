//! Hostcall reactor mesh.
//!
//! Mirrors `pi_agent_rust::extensions::HostcallReactorMesh`. A mesh
//! is a fixed set of shards; each shard owns a bounded FIFO of
//! pending hostcalls. The router decides which shard a call lands in.
//!
//! ## Why shards
//!
//! A single queue serialises every extension's hostcalls behind the
//! slowest one. Sharding lets a burst from extension A overlap with
//! a burst from extension B. The router picks the shard, and the
//! executor drains shards independently.
//!
//! ## Routing
//!
//! - [`HostcallRoute::Hash`] — sticky per call id. A call always
//!   lands in the same shard, so per-call ordering is preserved
//!   across dispatch. Use for calls with a response the caller is
//!   blocking on.
//! - [`HostcallRoute::RoundRobin`] — spreads unrelated calls evenly.
//!   Use for fire-and-forget notifications where ordering does not
//!   matter.
//!
//! ## Kill switch
//!
//! [`HostcallReactorMesh::apply_lane_kill_switch`] moves one
//! extension off the mesh entirely: its calls are refused with
//! [`HostcallRejection::Killed`] until the switch is lifted. This is
//! the runtime half of a drift report verdict — the loader refuses
//! to load, and the mesh stops anything already in flight.
//!
//! ## Concurrency
//!
//! Each shard is a `crossbeam_queue::ArrayQueue` — a real lock-free
//! bounded MPMC ring. `#![forbid(unsafe_code)]` rules out hand-rolling
//! the `UnsafeCell` ring a SPSC queue needs, and `crossbeam-queue`
//! already exposes one with a safe API, so the shard no longer pays a
//! mutex per submit. The router's round-robin cursor and the call-id
//! source are atomics, and the kill set is an `RwLock` that the hot
//! path only touches when at least one lane is killed.
//!
//! The first cut of this module used `parking_lot::Mutex<VecDeque<_>>`
//! per shard, which made the mesh *slower* than a single shared queue
//! under the single-threaded benchmark (Stage D's criterion) because
//! sharding added a hash and a cursor bump per submit without removing
//! any contention. Lock-free shards are what make the isolation worth
//! its routing cost.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crossbeam_queue::ArrayQueue;
use parking_lot::RwLock;

/// Default shard count. Four per concurrent executor thread is the
/// usual sweet spot: enough to keep shards busy when one extension
/// dominates, few enough that draining stays cheap.
pub const DEFAULT_SHARDS: usize = 16;

/// Default per-shard queue depth. 64 * 16 = 1024 pending hostcalls
/// before producers start seeing backpressure.
pub const DEFAULT_SHARD_CAPACITY: usize = 64;

/// How a call is assigned to a shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostcallRoute {
    /// Deterministic per `call_id`; preserves per-call ordering.
    Hash,
    /// Even spread; no ordering guarantee.
    RoundRobin,
}

/// Why a submit was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostcallRejection {
    /// The extension's lane is killed.
    Killed {
        /// Extension whose lane was killed.
        extension_id: String,
    },
    /// The target shard is full; the caller should retry later.
    ShardFull {
        /// Index of the shard that was full.
        shard: usize,
    },
    /// The mesh is shut down.
    Shutdown,
}

impl HostcallRejection {
    /// Whether this rejection killed the extension rather than the call.
    pub fn is_kill(&self) -> bool {
        matches!(self, HostcallRejection::Killed { .. })
    }
}

/// A unit of work on the mesh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hostcall {
    /// Monotonic id, assigned by the submitter. Used by [`HostcallRoute::Hash`].
    pub call_id: u64,
    /// Extension that issued the call.
    pub extension_id: String,
    /// Symbolic hostcall name, e.g. `"fs_read"`, `"exec"`, `"ui_select"`.
    pub kind: String,
    /// JSON-encoded arguments.
    pub payload: String,
}

/// One shard: a lock-free bounded ring.
#[derive(Debug)]
struct Shard {
    queue: ArrayQueue<Hostcall>,
}

impl Shard {
    fn new(capacity: usize) -> Self {
        Self {
            queue: ArrayQueue::new(capacity.max(1)),
        }
    }
}

/// A sharded hostcall router.
#[derive(Debug)]
pub struct HostcallReactorMesh {
    shards: Vec<Shard>,
    /// Round-robin cursor. `fetch_add` gives each producer a distinct
    /// start without a lock.
    rr: AtomicUsize,
    next_call_id: AtomicU64,
    /// Killed lane ids. Read-mostly, so `RwLock` keeps the read path
    /// cheap; `any_killed` short-circuits it entirely in the common
    /// case where no lane is killed.
    killed: RwLock<Vec<String>>,
    any_killed: AtomicBool,
}

impl Default for HostcallReactorMesh {
    fn default() -> Self {
        Self::new(DEFAULT_SHARDS, DEFAULT_SHARD_CAPACITY)
    }
}

impl HostcallReactorMesh {
    /// Mesh with `shards` lanes, each holding `shard_capacity` calls.
    pub fn new(shards: usize, shard_capacity: usize) -> Self {
        let n = shards.max(1);
        Self {
            shards: (0..n).map(|_| Shard::new(shard_capacity)).collect(),
            rr: AtomicUsize::new(0),
            next_call_id: AtomicU64::new(0),
            killed: RwLock::new(Vec::new()),
            any_killed: AtomicBool::new(false),
        }
    }

    /// Number of shards the mesh is split into.
    pub fn shard_count(&self) -> usize {
        self.shards.len()
    }

    /// Assign the next call id. Callers that need to correlate a
    /// response with a request use this before building the
    /// [`Hostcall`]. Ids start at 1.
    pub fn next_call_id(&self) -> u64 {
        self.next_call_id
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    /// Deterministic shard for a call id. Uses the same FxHash-style
    /// mixing that `ahash` uses so the mapping is cheap and has no
    /// adversarial input class in practice.
    pub fn hash_route(&self, call_id: u64, shards: usize) -> usize {
        let mut h = call_id;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51afd7ed558ccd);
        h ^= h >> 33;
        (h % shards.max(1) as u64) as usize
    }

    /// Advance and return the round-robin cursor.
    pub fn rr_route(&self) -> usize {
        let n = self.shards.len();
        self.rr.fetch_add(1, Ordering::Relaxed) % n
    }

    /// Submit a call. Returns the shard it landed in, or a
    /// [`HostcallRejection`].
    ///
    /// Checks the kill switch before touching any queue, so a killed
    /// extension costs one string compare.
    pub fn submit(
        &self,
        route: HostcallRoute,
        extension_id: &str,
        kind: &str,
        payload: &str,
    ) -> Result<usize, HostcallRejection> {
        // Check the kill switch before touching any queue, so a killed
        // extension costs one atomic load. The atomic is only a
        // short-circuit: the authoritative set is re-read under the
        // lock below when it says "something is killed".
        if self.any_killed.load(Ordering::Relaxed) && self.is_killed(extension_id) {
            return Err(HostcallRejection::Killed {
                extension_id: extension_id.to_string(),
            });
        }
        let call_id = self.next_call_id();
        let shard = self.assign(route, call_id);
        // The ring is bounded, so `push` is the backpressure point:
        // a full shard rejects only its own callers.
        self.shards[shard]
            .queue
            .push(Hostcall {
                call_id,
                extension_id: extension_id.to_string(),
                kind: kind.to_string(),
                payload: payload.to_string(),
            })
            .map_err(|_| HostcallRejection::ShardFull { shard })?;
        Ok(shard)
    }

    fn assign(&self, route: HostcallRoute, call_id: u64) -> usize {
        let n = self.shards.len();
        match route {
            // Sticky per call id — no cursor advance.
            HostcallRoute::Hash => self.hash_route(call_id, n),
            HostcallRoute::RoundRobin => self.rr_route(),
        }
    }

    /// Drain one shard, returning its pending calls in FIFO order.
    ///
    /// `ArrayQueue` is a FIFO ring, so popping until empty preserves
    /// the order the calls were submitted in.
    pub fn drain(&self, shard: usize) -> Vec<Hostcall> {
        let Some(s) = self.shards.get(shard) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(s.queue.len());
        while let Some(call) = s.queue.pop() {
            out.push(call);
        }
        out
    }

    /// Drain every shard. Order across shards is unspecified; within
    /// a shard, FIFO is preserved.
    pub fn drain_all(&self) -> Vec<Hostcall> {
        let mut out = Vec::new();
        for i in 0..self.shards.len() {
            out.extend(self.drain(i));
        }
        out
    }

    /// Pending count for one shard.
    pub fn pending(&self, shard: usize) -> usize {
        self.shards.get(shard).map_or(0, |s| s.queue.len())
    }

    /// Total pending across all shards.
    pub fn total_pending(&self) -> usize {
        (0..self.shards.len()).map(|i| self.pending(i)).sum()
    }

    /// Move one extension off the mesh. Its subsequent submits are
    /// refused with [`HostcallRejection::Killed`]. Idempotent.
    pub fn apply_lane_kill_switch(&self, extension_id: &str) {
        let mut killed = self.killed.write();
        if !killed.iter().any(|k| k == extension_id) {
            killed.push(extension_id.to_string());
        }
        self.any_killed.store(!killed.is_empty(), Ordering::Relaxed);
    }

    /// Lift a previously-applied kill switch. Idempotent.
    pub fn lift_lane_kill_switch(&self, extension_id: &str) {
        let mut killed = self.killed.write();
        killed.retain(|k| k != extension_id);
        self.any_killed.store(!killed.is_empty(), Ordering::Relaxed);
    }

    /// Whether `extension_id` is on the kill list.
    pub fn is_killed(&self, extension_id: &str) -> bool {
        self.killed.read().iter().any(|k| k == extension_id)
    }

    /// Ids of every currently killed extension.
    pub fn killed_lanes(&self) -> Vec<String> {
        self.killed.read().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn default_mesh_has_expected_shape() {
        let m = HostcallReactorMesh::default();
        assert_eq!(m.shard_count(), DEFAULT_SHARDS);
        assert_eq!(m.total_pending(), 0);
    }

    #[test]
    fn submit_lands_somewhere_and_drains_in_order() {
        let m = HostcallReactorMesh::new(1, 8);
        let s0 = m
            .submit(HostcallRoute::RoundRobin, "a", "fs_read", "{}")
            .unwrap();
        let s1 = m
            .submit(HostcallRoute::RoundRobin, "a", "fs_read", "{}")
            .unwrap();
        assert_eq!(s0, s1, "single-shard mesh routes everything to shard 0");
        assert_eq!(m.total_pending(), 2);
        let calls = m.drain(0);
        assert_eq!(calls.len(), 2);
        // FIFO preserved within a shard.
        assert!(calls[0].call_id < calls[1].call_id);
    }

    #[test]
    fn hash_route_is_sticky() {
        let m = HostcallReactorMesh::new(16, 8);
        let a = m.hash_route(42, 16);
        let b = m.hash_route(42, 16);
        assert_eq!(a, b);
    }

    #[test]
    fn rr_route_cycles_all_shards() {
        let m = HostcallReactorMesh::new(4, 8);
        let mut seen = HashSet::new();
        for _ in 0..8 {
            seen.insert(m.rr_route());
        }
        assert_eq!(seen.len(), 4, "rr_route should visit every shard");
    }

    #[test]
    fn shard_full_is_reported() {
        let m = HostcallReactorMesh::new(1, 2);
        m.submit(HostcallRoute::RoundRobin, "a", "k", "").unwrap();
        m.submit(HostcallRoute::RoundRobin, "a", "k", "").unwrap();
        let err = m
            .submit(HostcallRoute::RoundRobin, "a", "k", "")
            .unwrap_err();
        assert_eq!(err, HostcallRejection::ShardFull { shard: 0 });
    }

    #[test]
    fn kill_switch_refuses_and_lift_restores() {
        let m = HostcallReactorMesh::new(4, 8);
        m.apply_lane_kill_switch("bad-ext");
        assert!(m.is_killed("bad-ext"));
        let err = m
            .submit(HostcallRoute::RoundRobin, "bad-ext", "k", "")
            .unwrap_err();
        assert!(err.is_kill());
        // Other extensions are unaffected.
        assert!(m
            .submit(HostcallRoute::RoundRobin, "good-ext", "k", "")
            .is_ok());

        m.lift_lane_kill_switch("bad-ext");
        assert!(!m.is_killed("bad-ext"));
        assert!(m
            .submit(HostcallRoute::RoundRobin, "bad-ext", "k", "")
            .is_ok());
    }

    #[test]
    fn kill_switch_is_idempotent() {
        let m = HostcallReactorMesh::default();
        m.apply_lane_kill_switch("x");
        m.apply_lane_kill_switch("x");
        assert_eq!(m.killed_lanes(), vec!["x".to_string()]);
    }

    #[test]
    fn many_extensions_spread_across_shards() {
        let m = HostcallReactorMesh::new(16, 256);
        for i in 0..64 {
            m.submit(HostcallRoute::RoundRobin, &format!("ext{i}"), "exec", "{}")
                .unwrap();
        }
        assert_eq!(m.total_pending(), 64);
        // With 64 submits over 16 shards, more than one shard is used.
        let used = (0..16).filter(|&i| m.pending(i) > 0).count();
        assert!(used > 1, "expected spread across shards, got {used}");
    }
}
