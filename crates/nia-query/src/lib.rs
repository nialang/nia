// SPDX-License-Identifier: GPL-3.0-or-later
//! Incremental query storage, dependency tracking, and bounded task execution.
//!
//! The session owns cross-database dependency state and execution resources;
//! each `QueryDb` owns typed slots for one context. A slot may publish a cached
//! shared value or transfer one single-consumer value, never both.
//!
//! Providers request their dependencies through the database, which records
//! the dependency edges and fingerprint of each published product. Compiler
//! crates own query keys and products; invalidation is implemented only here.
//! Replacing a source revision enters a retirement barrier: new query
//! admission stops, active work drains, and retired keys, slots, and graph
//! edges are removed before new queries are admitted.
//!
//! Cycles are reported before a thread blocks. Thread-local recursion catches
//! a query asking for itself, and a process-wide wait-for graph catches
//! cross-thread waits that would otherwise deadlock.
//!
//! Parallel work holds one of the process's CPU permits, one per CPU the
//! process may use. The budget is the process's own: a parent build tool's
//! jobserver does not throttle it. LLVM work additionally holds a
//! process-wide memory permit: at most four lanes run at once, further capped
//! by the available CPUs and by half the observable system or cgroup memory
//! limit at 512 MiB per lane, with one lane when no limit is observable. A
//! further lane is admitted only while at least 1 GiB (the lane cost plus
//! 512 MiB headroom) is observed as available.

mod database;
mod dependency;
mod descriptor;
mod executor;
mod resources;
mod session;
mod stack;

pub(crate) use dependency::*;
pub use descriptor::*;
use stack::COMPILER_THREAD_STACK;
pub use stack::{COMPILER_STACK_MINIMUM, with_compiler_stack};

pub use resources::{
    ProcessMemoryPermit, acquire_llvm_memory_permit, effective_available_memory_bytes,
    effective_memory_limit_bytes, llvm_memory_task_capacity,
};

const SEMANTIC_VALUE_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.query.semantic-value");

use std::{
    any::{Any, TypeId},
    cell::RefCell,
    collections::VecDeque,
    fmt::{self, Debug},
    hash::Hash,
    num::NonZeroUsize,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
};

use nia_hash::{FastHashMap, FastHashSet};
use parking_lot::{Condvar, Mutex, RwLock};

// Keep enough lanes busy on modern hosts while the shared execution and
// memory budgets continue to cap aggregate pressure from nested queries.
const DEFAULT_MAX_QUERY_EXECUTOR_PARALLELISM: usize = 8;

/// Typed memoization database for one compiler context.
///
/// Databases created in the same [`QuerySession`] share dependency tracking and
/// execution resources, which allows invalidation to cross database boundaries.
pub struct QueryDb<C> {
    inner: Arc<QueryDbInner<C>>,
}

/// Quiescent capability exposed while cache retirement holds session admission.
///
/// While this value exists, the session admits no new outer query activity, so
/// invalidation and slot removal can update typed caches and dependency identity
/// atomically.
pub struct QueryRetirement<'a, C> {
    db: &'a QueryDb<C>,
}

/// Typed key selection for a single batch of slot retirements.
pub struct QueryRetirementSelection<'a, C> {
    db: &'a QueryDb<C>,
    nodes: FastHashSet<QueryNodeId>,
}

/// Shared execution, dependency, and retirement domain for query databases.
///
/// Cloning a session preserves identity. Constructing a new session deliberately
/// isolates invalidation dependencies, while the process execution budget still
/// limits aggregate worker pressure across sessions.
#[derive(Clone)]
pub struct QuerySession {
    inner: Arc<QuerySessionInner>,
}

struct QuerySessionInner {
    id: QuerySessionId,
    executor: QueryExecutor,
    databases: Mutex<FastHashMap<QueryDbId, Arc<dyn ErasedQueryDatabase>>>,
    dependencies: Mutex<QueryDependencyGraph>,
    activity: Mutex<QueryActivityState>,
    activity_ready: Condvar,
    internal_failure: OnceLock<nia_ice::Ice>,
}

#[derive(Default)]
struct QueryActivityState {
    active: usize,
    retiring: bool,
}

struct QueryActivityGuard<'a> {
    session: &'a QuerySessionInner,
}

/// Process-wide wait-for edges between queries that are currently blocked.
///
/// A thread-local query stack detects direct recursion, but two executor workers
/// can otherwise wait on each other through disjoint stacks. The graph is
/// process-wide because providers may call databases belonging to different
/// sessions. It is only live while a caller is blocked on a slot and remains
/// separate from the persistent dependency graph used for invalidation.
#[derive(Debug, Default)]
struct QueryWaitGraph {
    edges: FastHashMap<QueryNodeId, FastHashMap<QueryNodeId, usize>>,
    incoming: FastHashMap<QueryNodeId, usize>,
    frames: FastHashMap<QueryNodeId, QueryFrame>,
}

impl QueryWaitGraph {
    fn begin(
        &mut self,
        from: QueryNodeId,
        from_frame: QueryFrame,
        to: QueryNodeId,
        to_frame: QueryFrame,
    ) -> QueryResult<Option<Vec<QueryFrame>>> {
        if (from == to || self.edges.contains_key(&to))
            && let Some(path) = self.path(to, from)
        {
            let mut cycle = Vec::with_capacity(path.len() + 1);
            cycle.push(from);
            cycle.extend(path);
            let frames = cycle
                .into_iter()
                .map(|node_id| {
                    self.frames
                        .get(&node_id)
                        .cloned()
                        .or_else(|| (node_id == from).then(|| from_frame.clone()))
                        .or_else(|| (node_id == to).then(|| to_frame.clone()))
                        .ok_or_else(|| {
                            QueryError::internal("active query wait node has no retained frame")
                        })
                })
                .collect::<QueryResult<Vec<_>>>()?;
            return Ok(Some(frames));
        }
        let incoming_count = self
            .incoming
            .get(&to)
            .copied()
            .unwrap_or_default()
            .checked_add(1)
            .ok_or_else(|| QueryError::internal("query wait incoming edge count exhausted"))?;
        let edge_count = self
            .edges
            .get(&from)
            .and_then(|targets| targets.get(&to))
            .copied()
            .unwrap_or_default()
            .checked_add(1)
            .ok_or_else(|| QueryError::internal("query wait edge count exhausted"))?;
        self.edges.entry(from).or_default().insert(to, edge_count);
        self.incoming.insert(to, incoming_count);
        self.frames.entry(from).or_insert(from_frame);
        self.frames.entry(to).or_insert(to_frame);
        Ok(None)
    }

    fn path(&self, from: QueryNodeId, to: QueryNodeId) -> Option<Vec<QueryNodeId>> {
        if from == to {
            return Some(vec![from]);
        }
        let mut current = from;
        for index in 0..self.edges.len() {
            let targets = self.edges.get(&current)?;
            let Some(next) = (targets.len() == 1)
                .then(|| targets.keys().next().copied())
                .flatten()
            else {
                break;
            };
            current = next;
            if current == to {
                let mut path = vec![from];
                let mut current = from;
                while current != to {
                    current = *self.edges.get(&current)?.keys().next()?;
                    path.push(current);
                }
                return Some(path);
            }
            if index + 1 == self.edges.len() {
                return None;
            }
        }
        let mut pending = VecDeque::from([from]);
        let mut previous = FastHashMap::default();
        previous.insert(from, from);
        while let Some(current) = pending.pop_front() {
            let Some(edges) = self.edges.get(&current) else {
                continue;
            };
            let mut targets = edges.keys().copied().collect::<Vec<_>>();
            targets.sort_by_key(|node| (node.db_id.0, node.index));
            for target in targets {
                if target == to {
                    let mut path = vec![to, current];
                    let mut ancestor = current;
                    while ancestor != from {
                        ancestor = *previous.get(&ancestor)?;
                        path.push(ancestor);
                    }
                    path.reverse();
                    return Some(path);
                }
                if let std::collections::hash_map::Entry::Vacant(entry) = previous.entry(target) {
                    entry.insert(current);
                    pending.push_back(target);
                }
            }
        }
        None
    }

    fn end(&mut self, from: QueryNodeId, to: QueryNodeId) -> QueryResult<()> {
        let Some(edge_count) = self
            .edges
            .get(&from)
            .and_then(|targets| targets.get(&to))
            .copied()
        else {
            return Err(QueryError::internal(
                "query wait-for edge was released out of order",
            ));
        };
        let Some(incoming_count) = self.incoming.get(&to).copied() else {
            return Err(QueryError::internal(
                "query wait-for edge has no incoming reference count",
            ));
        };
        if incoming_count == 0 || edge_count == 0 {
            return Err(QueryError::internal(
                "query wait-for edge has an empty reference count",
            ));
        }

        let remove_source = {
            let targets = self.edges.get_mut(&from).expect("validated source edge");
            if edge_count == 1 {
                targets.remove(&to);
            } else {
                targets.insert(to, edge_count - 1);
            }
            targets.is_empty()
        };
        if remove_source {
            self.edges.remove(&from);
        }

        if incoming_count == 1 {
            self.incoming.remove(&to);
        } else {
            self.incoming.insert(to, incoming_count - 1);
        }

        for node in [from, to] {
            if !self.edges.contains_key(&node) && !self.incoming.contains_key(&node) {
                self.frames.remove(&node);
            }
        }
        Ok(())
    }
}

struct QueryWaitGuard {
    session: Arc<QuerySessionInner>,
    from: QueryNodeId,
    to: QueryNodeId,
}

fn query_wait_graph() -> &'static Mutex<QueryWaitGraph> {
    static GRAPH: OnceLock<Mutex<QueryWaitGraph>> = OnceLock::new();
    GRAPH.get_or_init(|| Mutex::new(QueryWaitGraph::default()))
}

struct QueryRetirementGuard<'a> {
    session: &'a QuerySessionInner,
}

struct QueryTask {
    batch: usize,
    settle: Box<dyn FnOnce(Option<nia_ice::Ice>) + Send + 'static>,
}

struct QueryExecutor {
    session_id: QuerySessionId,
    shared: Arc<QueryExecutorShared>,
    execution_budget: Arc<QueryExecutionBudget>,
    workers: Mutex<QueryExecutorWorkers>,
}

struct QueryExecutorShared {
    parallelism: usize,
    state: Mutex<QueryExecutorState>,
    ready: Condvar,
    peak_active: AtomicUsize,
}

#[derive(Default)]
struct QueryExecutorState {
    queue: VecDeque<QueryTask>,
    active: usize,
    shutdown: bool,
}

struct QueryExecutorWorkers {
    handles: Vec<JoinHandle<()>>,
}

struct QueryExecutorStackGuard {
    previous_depth: usize,
}

struct QueryExecutorActivityGuard {
    shared: Arc<QueryExecutorShared>,
    counts_activity: bool,
    _execution_permit: Option<QueryExecutionPermit>,
}

struct QueryExecutionBudget {
    shared: Arc<QueryExecutionBudgetShared>,
}

struct QueryExecutionBudgetShared {
    capacity: usize,
    state: Mutex<QueryExecutionBudgetState>,
    ready: Condvar,
    peak_active: AtomicUsize,
}

struct QueryExecutionBudgetState {
    waiting: usize,
    active: usize,
    failure: Option<nia_ice::Ice>,
}

struct QueryExecutionPermit {
    shared: Arc<QueryExecutionBudgetShared>,
}

struct QueryExecutionBudgetStackGuard {
    previous_depth: usize,
}

type QueryBatchOutcome<O> = nia_ice::IceResult<O>;
type QueryBatchProgress<O> = (Vec<(usize, QueryBatchOutcome<O>)>, bool);

enum QueryBatchSlot<O> {
    Pending,
    Ready(QueryBatchOutcome<O>),
    Taken,
}

struct QueryBatch<O> {
    state: Mutex<QueryBatchState<O>>,
}

struct QueryBatchState<O> {
    remaining: usize,
    outcomes: Vec<QueryBatchSlot<O>>,
    completed: VecDeque<usize>,
    failure: Option<nia_ice::Ice>,
}

struct TaskCompletionStream<'a, O> {
    executor: &'a QueryExecutor,
    batch: Arc<QueryBatch<O>>,
    batch_id: usize,
    pending: VecDeque<(usize, QueryBatchOutcome<O>)>,
    failure: Option<nia_ice::Ice>,
}

struct SpawnedQueryTask<O> {
    position: usize,
    batch: Arc<QueryBatch<O>>,
    batch_id: usize,
}

/// Incrementally submitted task set with a fixed in-flight capacity.
///
/// Submission applies backpressure once `capacity` tasks are pending. [`finish`](Self::finish)
/// drains every accepted task and restores submission order even when workers complete out of
/// order or one task reports an internal failure.
pub struct QueryTaskPool<'session, O: Send + 'static> {
    session: &'session QuerySession,
    _activity: QueryActivityGuard<'session>,
    capacity: usize,
    next_position: usize,
    pending: VecDeque<SpawnedQueryTask<O>>,
    completed: Vec<(usize, O)>,
    failure: Option<nia_ice::Ice>,
}

/// Completion-order view over a batch of owned query results.
///
/// Dependency facts from each completed worker are merged into the logical parent query before
/// the item is yielded, so streaming consumption preserves the same invalidation graph as
/// [`QueryDb::get_many_owned`].
pub struct QueryCompletionStream<'stream, 'executor, O> {
    tasks: &'stream mut TaskCompletionStream<'executor, (O, RecordedDependencies)>,
    dependencies: RecordedDependencies,
}

struct QueryDbInner<C> {
    id: QueryDbId,
    session: QuerySession,
    context: C,
    timings: nia_timing::TimingMode,
    registry: Option<QueryRegistry>,
    caches: RwLock<FastHashMap<TypeId, Box<dyn ErasedQueryCache>>>,
    slots: Mutex<QuerySlotTable<C>>,
}

struct QuerySlot<V> {
    node_id: QueryNodeId,
    identity: Arc<QuerySlotIdentity>,
    stats: QuerySlotStats,
    fingerprint_revision: AtomicU64,
    state: Mutex<QueryState<V>>,
    ready: Condvar,
}

impl<V> QuerySlot<V> {
    fn next_semantic_fingerprint(&self, query_name: &str) -> QueryFingerprint {
        let revision = self.fingerprint_revision.fetch_add(1, Ordering::Relaxed);
        let mut builder = QueryFingerprintBuilder::new(SEMANTIC_VALUE_DOMAIN);
        builder.write_str(query_name);
        builder.write_u64(u64::from(self.node_id.db_id.0));
        builder.write_u64(u64::from(self.node_id.index));
        builder.write_u64(revision);
        builder.finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct QueryDbId(u32);

impl QueryDbId {
    fn fresh() -> nia_ice::IceResult<Self> {
        static NEXT_QUERY_DB_ID: AtomicU32 = AtomicU32::new(1);
        let id = NEXT_QUERY_DB_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| nia_ice::Ice::new("query database identity space exhausted"))?;
        Ok(Self(id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct QuerySessionId(u32);

impl QuerySessionId {
    fn fresh() -> nia_ice::IceResult<Self> {
        static NEXT_QUERY_SESSION_ID: AtomicU32 = AtomicU32::new(1);
        let id = NEXT_QUERY_SESSION_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| nia_ice::Ice::new("query session identity space exhausted"))?;
        Ok(Self(id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct QueryNodeId {
    db_id: QueryDbId,
    index: u32,
}

struct QuerySlotTable<C> {
    next_index: u32,
    entries: FastHashMap<u32, QuerySlotRecord<C>>,
}

impl<C> Default for QuerySlotTable<C> {
    fn default() -> Self {
        Self {
            next_index: 0,
            entries: FastHashMap::default(),
        }
    }
}

type QueryEnsure<C> = dyn Fn(&QueryDb<C>) -> QueryResult<()> + Send + Sync;

struct QuerySlotRecord<C> {
    identity: Arc<QuerySlotIdentity>,
    slot: Arc<dyn ErasedQuerySlot>,
    ensure: Arc<QueryEnsure<C>>,
}

trait ErasedQueryCache: Any + Send + Sync {
    fn remove_nodes(&self, nodes: &FastHashSet<QueryNodeId>);
    fn as_any(&self) -> &dyn Any;
}

impl<K, V> ErasedQueryCache for Mutex<FastHashMap<Arc<K>, Arc<QuerySlot<V>>>>
where
    K: Eq + Hash + Send + Sync + 'static,
    V: Send + Sync + 'static,
{
    fn remove_nodes(&self, nodes: &FastHashSet<QueryNodeId>) {
        self.lock().retain(|_, slot| !nodes.contains(&slot.node_id));
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl<C> QuerySlotTable<C> {
    fn next_id(&mut self, db_id: QueryDbId) -> nia_ice::IceResult<QueryNodeId> {
        let index = self.next_index;
        self.next_index = self
            .next_index
            .checked_add(1)
            .ok_or_else(|| nia_ice::Ice::new("query node identity space exhausted"))?;
        Ok(QueryNodeId { db_id, index })
    }

    fn push(
        &mut self,
        node_id: QueryNodeId,
        identity: Arc<QuerySlotIdentity>,
        slot: Arc<dyn ErasedQuerySlot>,
        ensure: Arc<QueryEnsure<C>>,
    ) -> nia_ice::IceResult<()> {
        if self.entries.contains_key(&node_id.index) {
            return Err(nia_ice::Ice::new("query node identity was reused"));
        }
        self.entries.insert(
            node_id.index,
            QuerySlotRecord {
                identity,
                slot,
                ensure,
            },
        );
        Ok(())
    }

    fn get(&self, db_id: QueryDbId, node_id: QueryNodeId) -> Option<&QuerySlotRecord<C>> {
        if node_id.db_id != db_id {
            return None;
        }
        self.entries.get(&node_id.index)
    }

    fn remove(&mut self, db_id: QueryDbId, node_id: QueryNodeId) -> Option<QuerySlotRecord<C>> {
        (node_id.db_id == db_id)
            .then(|| self.entries.remove(&node_id.index))
            .flatten()
    }
}

#[derive(Debug, Default)]
struct QuerySlotStats {
    executions: AtomicUsize,
    cache_hits: AtomicUsize,
    waits: AtomicUsize,
    validations: AtomicUsize,
    green_validations: AtomicUsize,
}

impl QuerySlotStats {
    fn record_execution(&self) {
        self.executions.fetch_add(1, Ordering::Relaxed);
    }

    fn record_cache_hit(&self) {
        self.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    fn record_wait(&self) {
        self.waits.fetch_add(1, Ordering::Relaxed);
    }

    fn record_validation(&self) {
        self.validations.fetch_add(1, Ordering::Relaxed);
    }

    fn record_green_validation(&self) {
        self.green_validations.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> QueryFrameStats {
        QueryFrameStats {
            executions: self.executions.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            waits: self.waits.load(Ordering::Relaxed),
            validations: self.validations.load(Ordering::Relaxed),
            green_validations: self.green_validations.load(Ordering::Relaxed),
        }
    }
}

enum QueryState<V> {
    Empty,
    Consumed,
    Published {
        value: V,
    },
    Computing {
        invalidated: bool,
    },
    Validating {
        invalidated: bool,
    },
    Ready {
        value: Arc<V>,
        fingerprint: Option<QueryFingerprint>,
        dependency_fingerprints: DependencyFingerprints,
    },
    PotentiallyOutdated {
        value: Arc<V>,
        fingerprint: QueryFingerprint,
        dependency_fingerprints: DependencyFingerprints,
    },
}

// A provider can choose later reads based on an earlier result. Revalidate its
// reads in execution order so a changed condition retires the old branch.
type DependencyFingerprints =
    indexmap::IndexMap<QueryNodeId, DependencyValue, nia_hash::FastBuildHasher>;

#[derive(Clone, Copy)]
enum DependencyValue {
    Unavailable,
    Publication(u64),
    Fingerprint(QueryFingerprint),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryInvalidationDisposition {
    Cleared,
    PotentiallyOutdated,
}

trait ErasedQuerySlot: Send + Sync {
    fn invalidate(&self);
    fn mark_potentially_outdated(&self) -> QueryInvalidationDisposition;
    fn fingerprint(&self) -> Option<QueryFingerprint>;
    fn ready_publication(&self) -> Option<u64>;
    fn stats(&self) -> QueryFrameStats;
    fn stabilize(&self);
}

impl<V> ErasedQuerySlot for QuerySlot<V>
where
    V: Send + Sync + 'static,
{
    fn invalidate(&self) {
        let mut state = self.state.lock();
        match &mut *state {
            QueryState::Empty | QueryState::Consumed | QueryState::Published { .. } => {
                *state = QueryState::Empty;
            }
            QueryState::Computing { invalidated } | QueryState::Validating { invalidated } => {
                *invalidated = true;
            }
            QueryState::Ready { .. } | QueryState::PotentiallyOutdated { .. } => {
                *state = QueryState::Empty;
                self.ready.notify_all();
            }
        }
    }

    fn mark_potentially_outdated(&self) -> QueryInvalidationDisposition {
        let mut state = self.state.lock();
        let previous = std::mem::replace(&mut *state, QueryState::Empty);
        match previous {
            QueryState::Ready {
                value,
                fingerprint: Some(fingerprint),
                dependency_fingerprints,
            } => {
                *state = QueryState::PotentiallyOutdated {
                    value,
                    fingerprint,
                    dependency_fingerprints,
                };
                QueryInvalidationDisposition::PotentiallyOutdated
            }
            QueryState::PotentiallyOutdated {
                value,
                fingerprint,
                dependency_fingerprints,
            } => {
                *state = QueryState::PotentiallyOutdated {
                    value,
                    fingerprint,
                    dependency_fingerprints,
                };
                QueryInvalidationDisposition::PotentiallyOutdated
            }
            QueryState::Computing { .. } => {
                *state = QueryState::Computing { invalidated: true };
                QueryInvalidationDisposition::Cleared
            }
            QueryState::Validating { .. } => {
                *state = QueryState::Validating { invalidated: true };
                QueryInvalidationDisposition::Cleared
            }
            QueryState::Empty
            | QueryState::Consumed
            | QueryState::Published { .. }
            | QueryState::Ready { .. } => {
                self.ready.notify_all();
                QueryInvalidationDisposition::Cleared
            }
        }
    }

    fn fingerprint(&self) -> Option<QueryFingerprint> {
        let state = self.state.lock();
        match &*state {
            QueryState::Ready { fingerprint, .. } => *fingerprint,
            QueryState::Empty
            | QueryState::Consumed
            | QueryState::Published { .. }
            | QueryState::Computing { .. }
            | QueryState::Validating { .. }
            | QueryState::PotentiallyOutdated { .. } => None,
        }
    }

    fn stats(&self) -> QueryFrameStats {
        self.stats.snapshot()
    }

    fn ready_publication(&self) -> Option<u64> {
        let state = self.state.lock();
        matches!(
            &*state,
            QueryState::Ready {
                fingerprint: None,
                ..
            }
        )
        .then(|| self.fingerprint_revision.load(Ordering::Relaxed))
    }

    fn stabilize(&self) {
        let mut state = self.state.lock();
        match &mut *state {
            QueryState::Ready {
                dependency_fingerprints,
                ..
            }
            | QueryState::PotentiallyOutdated {
                dependency_fingerprints,
                ..
            } => dependency_fingerprints.clear(),
            _ => {}
        }
    }
}

/// Stable diagnostic identity for one typed query slot.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct QueryFrame {
    /// Stable query kind name.
    pub name: &'static str,
    /// Optional stable category for grouped query statistics.
    pub stats_category: Option<&'static str>,
    /// Debug-formatted key identity.
    pub key: Arc<str>,
    /// Human-readable query description.
    pub description: Arc<str>,
}

/// Directed read edge from one query frame to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryDependency {
    /// Query that reads the dependency.
    pub from: QueryFrame,
    /// Query whose value is read.
    pub to: QueryFrame,
}

/// Frames affected by one invalidation request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueryInvalidation {
    /// Root and dependent frames whose cached state was invalidated.
    pub invalidated: Vec<QueryFrame>,
}

struct QuerySlotIdentity {
    frame: QueryFrame,
}

impl QuerySlotIdentity {
    fn frame(&self) -> QueryFrame {
        self.frame.clone()
    }
}

#[derive(Debug, Default)]
struct QueryDependencyGraph {
    forward: FastHashMap<QueryNodeId, FastHashSet<QueryNodeId>>,
    reverse: FastHashMap<QueryNodeId, FastHashSet<QueryNodeId>>,
    validation_failures:
        FastHashMap<(QueryNodeId, QueryNodeId, QueryValidationFailureReason), usize>,
}

trait ErasedQueryDatabase: Send + Sync {
    fn frame(&self, node_id: QueryNodeId) -> Option<QueryFrame>;
    fn slot(&self, node_id: QueryNodeId) -> Option<Arc<dyn ErasedQuerySlot>>;
    fn validated_fingerprint(&self, node_id: QueryNodeId) -> QueryResult<Option<QueryFingerprint>>;
}

struct QueryDbRegistration<C> {
    inner: Weak<QueryDbInner<C>>,
}

/// A one-shot cancellation signal shared by a caller and its analysis.
#[derive(Clone, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    /// Requests cancellation at the next checkpoint.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Checks for cancellation between units of cached work.
    pub fn check(&self) -> QueryResult<()> {
        if self.0.load(Ordering::Relaxed) {
            Err(QueryError::Canceled)
        } else {
            Ok(())
        }
    }
}

/// Runs a query operation with cancellable cache access on this thread and its
/// query workers. Callers should keep state-changing transactions outside the scope.
pub fn with_cancellation<T>(
    token: Option<&CancellationToken>,
    execute: impl FnOnce() -> QueryResult<T>,
) -> QueryResult<T> {
    let _scope = token.map(|token| CancellationScope::install(Some(token.clone())));
    cancellation_checkpoint()?;
    let result = execute()?;
    cancellation_checkpoint()?;
    Ok(result)
}

struct CancellationScope(Option<CancellationToken>);

impl CancellationScope {
    fn install(token: Option<CancellationToken>) -> Self {
        Self(QUERY_CANCELLATION.replace(token))
    }
}

impl Drop for CancellationScope {
    fn drop(&mut self) {
        QUERY_CANCELLATION.replace(self.0.take());
    }
}

fn cancellation_checkpoint() -> QueryResult<()> {
    QUERY_CANCELLATION.with_borrow(|token| token.as_ref().map_or(Ok(()), CancellationToken::check))
}

/// Recoverable failure reported while executing or accessing a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    /// The caller canceled the enclosing analysis.
    Canceled,
    /// A query execution or wait-for cycle was detected.
    Cycle {
        /// Ordered frames that close the cycle.
        cycle: Vec<QueryFrame>,
    },
    /// A provider rejected a key or required externally published input.
    InvalidInput {
        /// Query frame whose input was rejected.
        query: QueryFrame,
        /// Provider or storage diagnostic.
        message: String,
    },
    /// The query provider or executor detected an internal compiler failure.
    Internal(nia_ice::Ice),
}

impl QueryError {
    /// Creates a structured internal query failure at the detection site.
    #[track_caller]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(nia_ice::Ice::new(message))
    }

    fn with_query_context(self, query: QueryFrame) -> Self {
        match self {
            Self::Internal(ice) => {
                Self::Internal(ice.with_context(format!("query `{}`", query.description)))
            }
            error => error,
        }
    }
}

impl From<nia_ice::Ice> for QueryError {
    fn from(ice: nia_ice::Ice) -> Self {
        Self::Internal(ice)
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::Canceled => f.write_str("Analysis canceled"),
            QueryError::Cycle { cycle } => {
                writeln!(f, "query cycle detected")?;
                for frame in cycle {
                    writeln!(f, "  {}", frame.description)?;
                }
                Ok(())
            }
            QueryError::InvalidInput { query, message } => {
                write!(
                    f,
                    "invalid query input for {}: {message}",
                    query.description
                )
            }
            QueryError::Internal(ice) => fmt::Display::fmt(ice, f),
        }
    }
}

impl std::error::Error for QueryError {}

/// Result returned by query execution and cache access.
pub type QueryResult<T> = Result<T, QueryError>;

/// Snapshot of persistent dependencies and per-slot counters.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueryTrace {
    /// Persistent dependency edges known to this session and database.
    pub dependencies: Vec<QueryDependency>,
    /// Per-slot execution and validation statistics.
    pub queries: Vec<QueryTraceQuery>,
    /// Dependency-driven red validation causes accumulated by query slots.
    pub validation_failures: Vec<QueryValidationFailure>,
}

/// Why a direct dependency prevented one cached query from validating green.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum QueryValidationFailureReason {
    /// A dependency from the previous execution no longer accepts its input.
    InvalidInput,
    /// The dependency did not publish a fingerprint that could be compared.
    Unfingerprinted,
    /// The dependency's validated fingerprint differs from the recorded value.
    Changed,
}

impl QueryValidationFailureReason {
    /// Stable counter label for timing and maintenance reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::Unfingerprinted => "unfingerprinted",
            Self::Changed => "changed",
        }
    }
}

/// Aggregated direct cause of dependency-driven red query validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryValidationFailure {
    /// Cached query whose validation failed.
    pub query: QueryFrame,
    /// Direct dependency that could not prove the cached query green.
    pub dependency: QueryFrame,
    /// Fingerprint condition that failed.
    pub reason: QueryValidationFailureReason,
    /// Number of times this slot observed the same cause.
    pub count: usize,
}

/// Execution and validation counters for one query slot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueryFrameStats {
    /// Number of provider executions.
    pub executions: usize,
    /// Number of shared-cache hits.
    pub cache_hits: usize,
    /// Number of waits for another worker's slot computation.
    pub waits: usize,
    /// Number of red/green dependency validations.
    pub validations: usize,
    /// Number of validations that proved the cached value green.
    pub green_validations: usize,
}

/// Trace entry pairing one query frame with its counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTraceQuery {
    /// Slot identity associated with these counters.
    pub frame: QueryFrame,
    /// Snapshot of the slot's counters.
    pub stats: QueryFrameStats,
}

#[derive(Clone)]
struct QueryStackEntry {
    session_id: QuerySessionId,
    node_id: QueryNodeId,
    identity: Arc<QuerySlotIdentity>,
    dependencies: FastHashSet<QueryNodeId>,
    dependency_fingerprints: Option<DependencyFingerprints>,
}

#[derive(Default)]
struct RecordedDependencies {
    nodes: FastHashSet<QueryNodeId>,
    fingerprints: Option<DependencyFingerprints>,
}

struct QueryStackGuard {
    active: bool,
}

struct QueryStackInstallGuard {
    previous: Vec<QueryStackEntry>,
}

impl<O> QueryCompletionStream<'_, '_, O> {
    /// Waits for and returns the next completed task in completion order.
    ///
    /// The returned index is the task's submission index. Worker dependency
    /// facts are merged into the logical parent before the value is yielded.
    pub fn wait_next(&mut self) -> nia_ice::IceResult<Option<(usize, O)>> {
        let Some((position, (value, task_dependencies))) = self.tasks.wait_next()? else {
            return Ok(None);
        };
        self.dependencies.nodes.extend(task_dependencies.nodes);
        if let (Some(dependencies), Some(task_dependencies)) = (
            self.dependencies.fingerprints.as_mut(),
            task_dependencies.fingerprints,
        ) {
            dependencies.extend(task_dependencies);
        }
        Ok(Some((position, value)))
    }
}

thread_local! {
    static QUERY_CANCELLATION: RefCell<Option<CancellationToken>> = const { RefCell::new(None) };
    static QUERY_STACK: RefCell<Vec<QueryStackEntry>> = const { RefCell::new(Vec::new()) };
    static QUERY_EXECUTOR_STACK: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static QUERY_EXECUTION_BUDGET_STACK: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static QUERY_ACTIVITY_DEPTHS: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

fn default_query_parallelism() -> usize {
    let available = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    available
        .div_ceil(2)
        .clamp(1, DEFAULT_MAX_QUERY_EXECUTOR_PARALLELISM)
}

// One permit per CPU the process may use; `available_parallelism` already
// honors affinity masks and Linux cgroup CPU quotas.
fn process_query_execution_budget() -> Arc<QueryExecutionBudget> {
    static BUDGET: OnceLock<Arc<QueryExecutionBudget>> = OnceLock::new();
    Arc::clone(BUDGET.get_or_init(|| {
        let cpus = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
        Arc::new(QueryExecutionBudget::new(cpus))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    include!("tests/core_fixture.rs");

    include!("tests/red_green_fixture.rs");

    include!("tests/storage_fixture.rs");

    include!("tests/dependency_fixture.rs");

    #[path = "storage_contracts.rs"]
    mod storage_contracts;

    #[path = "registry_contracts.rs"]
    mod registry_contracts;

    #[path = "session_dependencies.rs"]
    mod session_dependencies;

    #[path = "batch_access.rs"]
    mod batch_access;

    #[path = "session_tasks.rs"]
    mod session_tasks;

    #[path = "priority_tasks.rs"]
    mod priority_tasks;

    #[path = "executor_budget.rs"]
    mod executor_budget;

    #[path = "nested_execution.rs"]
    mod nested_execution;

    #[path = "error_recovery.rs"]
    mod error_recovery;

    #[path = "dependency_trace.rs"]
    mod dependency_trace;

    #[path = "revision_retirement.rs"]
    mod revision_retirement;

    #[path = "red_green_validation.rs"]
    mod red_green_validation;

    #[path = "red_green_advanced.rs"]
    mod red_green_advanced;

    #[path = "red_green_revisions.rs"]
    mod red_green_revisions;

    #[path = "invalidation_contracts.rs"]
    mod invalidation_contracts;
}

// Tests compile Nia in-process on many threads; they run on the allocator
// the `nia` binary uses.
#[cfg(test)]
nia_alloc::global_allocator!();
