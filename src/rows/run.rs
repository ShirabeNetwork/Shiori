//! Schedule proven blocks. Tasks synchronize once per block, never per row.
use super::block::{Block, Decoder, Progress, Window};
use super::source::Work;
use super::{BoxError, Pipeline, RowContext, RowStats, RowsError, Shape};
use crate::inline;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Blocks decoded ahead of an ordered consumer, per worker.
const LOOKAHEAD: usize = 3;

impl<P> Decoder<'_, P> {
    /// Block boundaries, or `None` to decode on the calling thread. That
    /// needs no proof in advance: each record's end is established on the way.
    fn divide<'a>(&self, work: &mut Work<'a>) -> Option<(Window<'a>, Blocks)> {
        let Work(window, known) = work;
        let bytes = window.bytes();
        if (bytes.len() - window.from) / window.block < 2 || rayon::current_num_threads() == 1 {
            return None;
        }
        let (from, last, block) = (window.from, window.last, window.block);
        let blocks = match self.shape {
            Shape::Tables(layout) => {
                let cuts = layout.cuts(bytes, from, last, block);
                Blocks {
                    starts: cuts.starts,
                    progress: Progress {
                        end: cuts.end,
                        closed: false,
                    },
                }
            }
            Shape::Inline(_) => known
                .take()
                .unwrap_or_else(|| inline::cuts(bytes, from, last, block))
                .into(),
        };
        Some((*window, blocks))
    }

    fn sequential<'a>(
        &self,
        work: Work<'a>,
        stats: &mut RowStats,
        sink: impl FnMut(P::Item) -> Result<(), BoxError>,
    ) -> Result<Progress, RowsError>
    where
        P: Pipeline<'a>,
    {
        stats.blocks += 1;
        let Work(window, _) = work;
        let bytes = window.bytes();
        let end = match self.shape {
            Shape::Tables(layout) if !window.last => {
                match layout.last_candidate(bytes, window.from) {
                    Some(end) => end,
                    None => {
                        return Ok(Progress {
                            end: window.from,
                            closed: false,
                        });
                    }
                }
            }
            _ => bytes.len(),
        };
        let block = Block {
            range: window.from..end,
            limit: bytes.len(),
            closed: window.last,
        };
        self.decode(&window, block, stats, sink)
    }

    /// Consume in the decoding loop of each worker. No row is stored.
    /// Partial results are merged into `total` in source order.
    pub fn unordered<'a, A: Send>(
        &self,
        mut work: Work<'a>,
        context: RowContext,
        (total, stats): (&mut Option<A>, &mut RowStats),
        init: &(impl Fn() -> A + Sync),
        step: &(impl Fn(&mut A, RowContext, P::Item) -> Result<(), BoxError> + Sync),
        merge: &(impl Fn(A, A) -> A + Sync),
    ) -> Result<Progress, RowsError>
    where
        P: Pipeline<'a>,
    {
        stats.batches += 1;
        let Some((window, blocks)) = self.divide(&mut work) else {
            let acc = total.get_or_insert_with(init);
            return self.sequential(work, stats, |row| step(acc, context, row));
        };
        struct Partial<A> {
            acc: Option<A>,
            stats: RowStats,
            error: Option<RowsError>,
        }
        let empty = || Partial {
            acc: None,
            stats: RowStats::default(),
            error: None,
        };
        let failed = AtomicBool::new(false);
        let result = (0..blocks.starts.len())
            .into_par_iter()
            .fold(empty, |mut part: Partial<A>, i| {
                if !failed.load(Ordering::Relaxed) {
                    let acc = part.acc.get_or_insert_with(init);
                    part.stats.blocks += 1;
                    let result = self.decode(&window, blocks.block(i), &mut part.stats, |row| {
                        step(acc, context, row)
                    });
                    if let Err(error) = result {
                        failed.store(true, Ordering::Relaxed);
                        part.error.get_or_insert(error);
                    }
                }
                part
            })
            .reduce(empty, |mut a, b| {
                a.stats.add(b.stats);
                a.error = a.error.or(b.error);
                a.acc = join(a.acc, b.acc, merge);
                a
            });
        if let Some(error) = result.error {
            return Err(error);
        }
        stats.add(result.stats);
        *total = join(total.take(), result.acc, merge);
        Ok(blocks.progress)
    }

    /// Consume on the calling thread in source order while workers decode
    /// ahead. The caller decodes any block that nobody has started, passing
    /// its rows on without storing them. While another worker finishes the
    /// next block, the caller decodes a later one instead of waiting.
    pub fn ordered<'a>(
        &self,
        mut work: Work<'a>,
        stats: &mut RowStats,
        mut sink: impl FnMut(P::Item) -> Result<(), BoxError>,
    ) -> Result<Progress, RowsError>
    where
        P: Pipeline<'a>,
    {
        stats.batches += 1;
        let Some((window, blocks)) = self.divide(&mut work) else {
            return self.sequential(work, stats, sink);
        };
        let threads = rayon::current_num_threads();
        let workers = threads - usize::from(rayon::current_thread_index().is_some());
        let queue = Queue::new(blocks.starts.len(), workers, threads * LOOKAHEAD);
        let ahead = |i, mut rows: Vec<P::Item>| {
            let mut stats = RowStats::default();
            let result = self.decode(&window, blocks.block(i), &mut stats, |row| {
                rows.push(row);
                Ok(())
            });
            queue.store(
                i,
                Decoded {
                    rows,
                    stats,
                    error: result.err(),
                },
            );
        };
        let worker = || {
            let panicked = CloseOnDrop(&queue);
            while let Some((i, rows)) = queue.work() {
                ahead(i, rows);
            }
            std::mem::forget(panicked);
        };
        rayon::in_place_scope(|scope| {
            // Workers stop at their next claim if the consumer leaves early.
            let _close = CloseOnDrop(&queue);
            for i in 0..blocks.starts.len() {
                loop {
                    let (next, hire) = queue.next(i);
                    for _ in 0..hire {
                        scope.spawn(|_| worker());
                    }
                    match next {
                        Next::Ready(mut done) => {
                            for row in done.rows.drain(..) {
                                sink(row).map_err(RowsError::Consumer)?;
                            }
                            if let Some(error) = done.error {
                                return Err(error);
                            }
                            stats.add(done.stats);
                            queue.recycle(done.rows);
                        }
                        Next::Unclaimed => {
                            self.decode(&window, blocks.block(i), stats, &mut sink)?;
                        }
                        Next::Ahead(j, rows) => {
                            ahead(j, rows);
                            continue;
                        }
                        // The scope is about to resume this panic.
                        Next::Closed => {
                            return Err(RowsError::Consumer("a worker panicked".into()));
                        }
                    }
                    break;
                }
            }
            stats.blocks += blocks.starts.len() as u64;
            Ok(blocks.progress)
        })
    }
}

fn join<A>(a: Option<A>, b: Option<A>, merge: impl Fn(A, A) -> A) -> Option<A> {
    match (a, b) {
        (Some(a), Some(b)) => Some(merge(a, b)),
        (a, b) => a.or(b),
    }
}

/// Proven starts of independent tasks, for either shape.
struct Blocks {
    starts: Vec<usize>,
    progress: Progress,
}

impl From<inline::Cuts> for Blocks {
    fn from(cuts: inline::Cuts) -> Self {
        Self {
            starts: cuts.starts,
            progress: Progress {
                end: cuts.end,
                closed: cuts.closed,
            },
        }
    }
}

impl Blocks {
    fn block(&self, i: usize) -> Block {
        let end = self.starts.get(i + 1).copied();
        let end = end.unwrap_or(self.progress.end);
        Block {
            range: self.starts[i]..end,
            limit: end,
            closed: true,
        }
    }
}

struct Decoded<T> {
    rows: Vec<T>,
    stats: RowStats,
    /// Applies after the rows.
    error: Option<RowsError>,
}

enum Next<T> {
    Ready(Decoded<T>),
    Unclaimed,
    Ahead(usize, Vec<T>),
    Closed,
}

/// Block numbers handed out in order, with a bounded number of results in
/// flight. The lock is held for a few instructions and never by user code.
struct Queue<T> {
    state: Mutex<State<T>>,
    ready: Condvar,
}

struct State<T> {
    claimed: usize,
    /// Claims stop here until the consumer advances.
    limit: usize,
    /// Workers that are neither running nor scheduled.
    idle: usize,
    closed: bool,
    lookahead: usize,
    done: Vec<Option<Decoded<T>>>,
    /// Row storage that has been consumed. Avoids an allocation per block.
    spare: Vec<Vec<T>>,
}

impl<T> State<T> {
    fn claim(&mut self) -> Option<(usize, Vec<T>)> {
        if self.closed || self.claimed >= self.limit {
            return None;
        }
        let i = self.claimed;
        self.claimed += 1;
        Some((i, self.spare.pop().unwrap_or_default()))
    }

    fn hire(&mut self) -> usize {
        let hire = self.idle.min(self.limit.saturating_sub(self.claimed));
        self.idle -= hire;
        hire
    }
}

impl<T> Queue<T> {
    fn new(blocks: usize, workers: usize, lookahead: usize) -> Self {
        Self {
            state: Mutex::new(State {
                claimed: 0,
                limit: 0,
                idle: workers,
                closed: false,
                lookahead,
                done: (0..blocks).map(|_| None).collect(),
                spare: Vec::new(),
            }),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next block for a worker, which retires on `None`.
    fn work(&self) -> Option<(usize, Vec<T>)> {
        let mut state = self.lock();
        let claim = state.claim();
        state.idle += usize::from(claim.is_none());
        claim
    }

    /// What the consumer does to make progress on block `i`, and how many
    /// workers to start first. Every earlier block has been consumed.
    fn next(&self, i: usize) -> (Next<T>, usize) {
        let mut state = self.lock();
        state.limit = state.done.len().min(i + state.lookahead);
        let next = loop {
            if state.closed {
                break Next::Closed;
            }
            if let Some(done) = state.done[i].take() {
                break Next::Ready(done);
            }
            if state.claimed == i {
                state.claimed += 1;
                break Next::Unclaimed;
            }
            if let Some((j, rows)) = state.claim() {
                break Next::Ahead(j, rows);
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        };
        let hire = state.hire();
        (next, hire)
    }

    fn store(&self, i: usize, done: Decoded<T>) {
        self.lock().done[i] = Some(done);
        self.ready.notify_one();
    }

    fn recycle(&self, rows: Vec<T>) {
        self.lock().spare.push(rows);
    }
}

struct CloseOnDrop<'q, T>(&'q Queue<T>);

impl<T> Drop for CloseOnDrop<'_, T> {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.ready.notify_one();
    }
}
