//! One blocking consumer for local accounting, separate from the transcript and
//! upload workers. No lock on the scheduler is held during file or database I/O.
use crate::model::repository::metrics_db::MetricsDatabase;
use crate::model::repository::sqlite::poisoned_lock;
use crate::model::repository::streams_db::StreamsDatabase;
use crate::operations::streams::token_ingest::{Mode, Progress, ingest};
use crate::operations::streams::token_usage::Stop;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

// One consumer owns both the SQLite connection and the drain barrier.
const CONCURRENCY: usize = 1;
const CAPACITY: usize = 64;
const RETRY_LIMIT: u32 = 5;
const RETRY_DELAY: Duration = Duration::from_millis(250);
const SWEEP_INTERVAL: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
struct Pending {
    ready: VecDeque<(i64, bool)>,
    delayed: HashMap<i64, (Instant, u32)>,
    scan: Option<i64>,
    rescan: bool,
    stopped: bool,
}

#[derive(PartialEq, Debug)]
enum Work {
    Source(i64, u32),
    Scan(i64),
}

impl Pending {
    fn enqueue(&mut self, key: i64, immediate: bool) {
        if self.delayed.contains_key(&key) {
            return;
        }
        if let Some((_, urgent)) = self.ready.iter_mut().find(|(id, _)| *id == key) {
            *urgent |= immediate;
            return;
        }
        if self.ready.len() == CAPACITY {
            // The registry is durable. Recover omitted keys with a paged scan.
            self.rescan = true;
            if immediate && let Some(pos) = self.ready.iter().rposition(|(_, urgent)| !urgent) {
                self.ready.remove(pos);
            } else {
                return;
            }
        }
        self.ready.push_back((key, immediate));
    }

    fn failed(&mut self, key: i64, attempt: u32, now: Instant) {
        self.ready.retain(|(id, _)| *id != key);
        if attempt < RETRY_LIMIT && self.delayed.len() < CAPACITY {
            self.delayed
                .insert(key, (now + RETRY_DELAY * (1 << attempt), attempt + 1));
        }
    }

    fn take(&mut self, now: Instant) -> Option<Work> {
        if let Some(pos) = self.ready.iter().position(|(_, urgent)| *urgent) {
            return self.ready.remove(pos).map(|(id, _)| Work::Source(id, 0));
        }
        if let Some((&key, &(_, attempt))) = self.delayed.iter().find(|(_, (due, _))| *due <= now) {
            self.delayed.remove(&key);
            return Some(Work::Source(key, attempt));
        }
        if let Some((id, _)) = self.ready.pop_front() {
            return Some(Work::Source(id, 0));
        }
        if self.scan.is_none() && std::mem::take(&mut self.rescan) {
            self.scan = Some(1);
        }
        self.scan.map(Work::Scan)
    }
}

struct Queue {
    pending: Mutex<Pending>,
    wake: Condvar,
    idle: watch::Sender<bool>,
}

#[derive(Clone)]
pub(super) struct Handle(Arc<Queue>);

impl Handle {
    pub(super) fn enqueue(&self, key: i64, immediate: bool) {
        let mut pending = poisoned_lock(&self.0.pending);
        if pending.stopped {
            return;
        }
        pending.enqueue(key, immediate);
        self.0.idle.send_replace(false);
        self.0.wake.notify_one();
    }

    pub(super) fn stop(&self) {
        poisoned_lock(&self.0.pending).stopped = true;
        self.0.wake.notify_one();
    }

    pub(super) async fn drain(&self) {
        let mut rx = self.0.idle.subscribe();
        let _ = rx.wait_for(|idle| *idle).await;
    }
}

pub(super) fn spawn(streams: Arc<StreamsDatabase>) -> Option<Handle> {
    const { assert!(CONCURRENCY == 1, "drain requires one consumer") };
    let sweep = crate::config::Config::get()
        .feature_flags()
        .transcript_sweep;
    let queue = Arc::new(Queue {
        pending: Mutex::new(Pending {
            rescan: sweep,
            ..Default::default()
        }),
        wake: Condvar::new(),
        idle: watch::channel(!sweep).0,
    });
    let handle = Handle(queue.clone());
    if std::thread::Builder::new()
        .name("token-worker".into())
        .spawn(move || queue.run(streams, sweep))
        .is_err()
    {
        tracing::warn!("could not start token worker");
        return None;
    }
    Some(handle)
}

impl Queue {
    fn next(&self, sweep_at: &mut Option<Instant>) -> Option<Work> {
        let mut pending = poisoned_lock(&self.pending);
        loop {
            if pending.stopped {
                self.idle.send_replace(true);
                return None;
            }
            let now = Instant::now();
            if sweep_at.is_some_and(|due| due <= now) {
                pending.rescan = true;
                *sweep_at = Some(now + SWEEP_INTERVAL);
            }
            if let Some(work) = pending.take(now) {
                self.idle.send_replace(false);
                return Some(work);
            }
            // Await only drains ready work. Future retries keep their backoff.
            self.idle.send_replace(true);
            let next = pending
                .delayed
                .values()
                .map(|(due, _)| *due)
                .chain(*sweep_at)
                .min();
            let delay = next.map_or(SWEEP_INTERVAL, |due| due.saturating_duration_since(now));
            pending = self
                .wake
                .wait_timeout(pending, delay)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn run(&self, streams: Arc<StreamsDatabase>, sweep: bool) {
        let mut sweep_at = sweep.then(|| Instant::now() + SWEEP_INTERVAL);
        let lookback = crate::config::Config::get().transcript_streaming_lookback_days();
        let mut db = None;
        let mut scanned = 0usize;
        while let Some(work) = self.next(&mut sweep_at) {
            let (key, attempt) = match work {
                Work::Scan(first) => {
                    let next = streams.token_stream(first, i64::MAX);
                    let mut pending = poisoned_lock(&self.pending);
                    match next {
                        Ok(Some((key, _))) => {
                            pending.scan = key.checked_add(1);
                            pending.enqueue(key, false);
                            scanned += 1;
                        }
                        Ok(None) => {
                            tracing::debug!(scanned, "token sweep complete");
                            scanned = 0;
                            pending.scan = None;
                        }
                        Err(_) => {
                            tracing::warn!(scanned, "token sweep interrupted");
                            pending.scan = None;
                            scanned = 0;
                        }
                    }
                    continue;
                }
                Work::Source(key, attempt) => (key, attempt),
            };

            let result = (|| {
                let Some((_, source)) = streams.token_stream(key, key)? else {
                    return Ok(Progress::Skipped);
                };
                let writer = match &mut db {
                    Some(writer) => writer,
                    None => db.insert(MetricsDatabase::new()?),
                };
                ingest(
                    writer,
                    source,
                    Mode::Stream {
                        lookback_days: lookback,
                    },
                )
            })();
            match result {
                Ok(Progress::Read {
                    stop: Stop::Limit, ..
                }) => poisoned_lock(&self.pending).enqueue(key, false),
                Err(_) => {
                    poisoned_lock(&self.pending).failed(key, attempt, Instant::now());
                    tracing::debug!(attempt, "token batch deferred");
                }
                Ok(Progress::Read {
                    stop: Stop::End | Stop::Partial,
                    ..
                }) => {}
                Ok(Progress::Read { .. }) => {
                    tracing::debug!("token cursor held at incomplete evidence")
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_promote_sweep_work_and_coalesce() {
        let now = Instant::now();
        let mut pending = Pending::default();
        pending.enqueue(1, false);
        pending.enqueue(2, false);
        pending.enqueue(2, true);
        pending.enqueue(2, false);
        pending.enqueue(2, true);
        assert_eq!(pending.take(now), Some(Work::Source(2, 0)));
        assert_eq!(pending.take(now), Some(Work::Source(1, 0)));
        assert_eq!(pending.take(now), None);
    }

    #[test]
    fn pressure_replaces_low_priority_work_and_schedules_one_scan() {
        let now = Instant::now();
        let mut pending = Pending::default();
        for id in 1..=CAPACITY {
            pending.enqueue(id as i64, false);
        }
        pending.enqueue(1001, true);
        pending.enqueue(1002, false);
        assert_eq!(pending.ready.len(), CAPACITY);
        assert_eq!(pending.take(now), Some(Work::Source(1001, 0)));
        for id in 1..CAPACITY {
            assert_eq!(pending.take(now), Some(Work::Source(id as i64, 0)));
        }
        assert_eq!(pending.take(now), Some(Work::Scan(1)));
        assert!(!pending.rescan);
    }

    #[test]
    fn retry_backoff_survives_notifications_and_stops_at_the_limit() {
        let mut now = Instant::now();
        let mut pending = Pending::default();
        for attempt in 0..RETRY_LIMIT {
            pending.failed(1, attempt, now);
            pending.enqueue(1, true);
            pending.enqueue(2, false);
            assert_eq!(pending.take(now), Some(Work::Source(2, 0)));
            now += RETRY_DELAY * (1 << attempt);
            assert_eq!(pending.take(now - Duration::from_millis(1)), None);
            assert_eq!(pending.take(now), Some(Work::Source(1, attempt + 1)));
        }
        pending.failed(1, RETRY_LIMIT, now);
        assert_eq!(pending.take(now + SWEEP_INTERVAL), None);
    }
}
