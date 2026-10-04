//! Coalesce hydrated object sizes before persisting them to a snapshot.

use crate::{
    logging::{Field, Level, Logger},
    model::OpContext,
    snapshot::Store,
};
use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

const FLUSH_INTERVAL: Duration = Duration::from_millis(100);

struct Pending {
    stopped: bool,
    batches: HashMap<i64, HashMap<String, i64>>,
}

struct Lifecycle {
    started: bool,
    stopping: bool,
    stopped: bool,
    worker_context: Option<OpContext>,
    worker: Option<JoinHandle<()>>,
}

struct Inner {
    snapshot: Arc<Store>,
    logger: Option<Logger>,
    repo_name: String,
    pending: Mutex<Pending>,
}

/// Coalesce size discoveries and persist each generation's latest OID sizes.
pub struct SizeUpdateBatcher {
    inner: Arc<Inner>,
    lifecycle: Mutex<Lifecycle>,
    stopped: Condvar,
}

impl SizeUpdateBatcher {
    pub fn new(snapshot: Arc<Store>, logger: Option<Logger>, repo_name: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(Inner {
                snapshot,
                logger,
                repo_name: repo_name.into(),
                pending: Mutex::new(Pending {
                    stopped: false,
                    batches: HashMap::new(),
                }),
            }),
            lifecycle: Mutex::new(Lifecycle {
                started: false,
                stopping: false,
                stopped: false,
                worker_context: None,
                worker: None,
            }),
            stopped: Condvar::new(),
        }
    }

    pub fn add(&self, generation: i64, object_oid: &str, size: i64) {
        if generation <= 0 || object_oid.trim().is_empty() {
            return;
        }
        let mut pending = self
            .inner
            .pending
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if pending.stopped {
            return;
        }
        pending
            .batches
            .entry(generation)
            .or_default()
            .insert(object_oid.to_owned(), size);
    }

    pub fn start(&self, ctx: &OpContext) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if lifecycle.started || lifecycle.stopping || lifecycle.stopped {
            return;
        }
        lifecycle.started = true;
        let worker_context = ctx.child();
        lifecycle.worker_context = Some(worker_context.clone());
        let inner = self.inner.clone();
        lifecycle.worker = Some(thread::spawn(move || run_worker(inner, worker_context)));
    }

    pub fn stop(&self) {
        let (worker_context, worker) = {
            let mut lifecycle = self
                .lifecycle
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if lifecycle.stopped {
                return;
            }
            if lifecycle.stopping {
                while !lifecycle.stopped {
                    lifecycle = self
                        .stopped
                        .wait(lifecycle)
                        .unwrap_or_else(|poison| poison.into_inner());
                }
                return;
            }
            lifecycle.stopping = true;
            let worker_context = lifecycle.worker_context.take();
            let worker = lifecycle.worker.take();
            (worker_context, worker)
        };

        {
            let mut pending = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            pending.stopped = true;
        }
        if let Some(context) = worker_context {
            context.cancel();
        }
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        flush(&self.inner);

        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        lifecycle.stopped = true;
        self.stopped.notify_all();
    }
}

fn run_worker(inner: Arc<Inner>, context: OpContext) {
    loop {
        let tick = context.with_timeout(FLUSH_INTERVAL);
        let _ = tick.wait_cancelled();
        match context.check() {
            Ok(()) => flush(&inner),
            Err(_) => break,
        }
    }
    flush(&inner);
}

fn flush(inner: &Inner) {
    let pending = {
        let mut pending = inner
            .pending
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        std::mem::take(&mut pending.batches)
    };
    for (generation, sizes) in pending {
        if let Err(error) =
            inner
                .snapshot
                .update_sizes(&OpContext::background(), generation, &sizes)
        {
            if let Some(logger) = &inner.logger {
                let _ = logger.log(
                    Level::Warn,
                    "snapshot size backfill failed",
                    &[
                        Field::string("repo", inner.repo_name.clone()),
                        Field::number("generation", generation),
                        Field::string("error", error.to_string()),
                    ],
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{self, BaseNode, NodeType, RepoId, SizeState, SnapshotStore};

    fn fixture() -> (tempfile::TempDir, Arc<Store>, i64) {
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(
            Store::open(&OpContext::background(), &temp.path().join("snap.sqlite")).unwrap(),
        );
        let generation = store
            .publish_generation(
                &OpContext::background(),
                "head",
                "main",
                &[
                    BaseNode {
                        repo_id: RepoId("repo".into()),
                        path: model::clean_path(b"."),
                        node_type: NodeType::Dir,
                        mode: 0o755,
                        object_oid: String::new(),
                        size_state: SizeState::Known,
                        size_bytes: 0,
                    },
                    BaseNode {
                        repo_id: RepoId("repo".into()),
                        path: model::clean_path(b"a"),
                        node_type: NodeType::File,
                        mode: 0o644,
                        object_oid: "oid-a".into(),
                        size_state: SizeState::Unknown,
                        size_bytes: 0,
                    },
                    BaseNode {
                        repo_id: RepoId("repo".into()),
                        path: model::clean_path(b"b"),
                        node_type: NodeType::File,
                        mode: 0o644,
                        object_oid: "oid-b".into(),
                        size_state: SizeState::Unknown,
                        size_bytes: 0,
                    },
                ],
            )
            .unwrap();
        (temp, store, generation)
    }

    #[test]
    fn stopped_batcher_flushes_pending_generation_and_oids() {
        let (_temp, store, generation) = fixture();
        let batcher = SizeUpdateBatcher::new(store.clone(), None, "repo");
        batcher.add(generation, "oid-a", 10);
        batcher.add(generation, "oid-b", 20);
        batcher.stop();
        for (path, expected) in [(b"a".as_slice(), 10), (b"b".as_slice(), 20)] {
            let node = store
                .get_node(generation, &model::clean_path(path))
                .unwrap();
            assert_eq!(node.size_state, SizeState::Known);
            assert_eq!(node.size_bytes, expected);
        }
    }

    #[test]
    fn cancellation_flushes_and_duplicate_oids_keep_last_size() {
        let (_temp, store, generation) = fixture();
        let batcher = SizeUpdateBatcher::new(store.clone(), None, "repo");
        let context = OpContext::background();
        batcher.start(&context);
        batcher.add(generation, "oid-a", 8);
        batcher.add(generation, "oid-a", 12);
        context.cancel();
        batcher.stop();
        let node = store
            .get_node(generation, &model::clean_path(b"a"))
            .unwrap();
        assert_eq!(node.size_bytes, 12);
    }

    #[test]
    fn add_after_stop_is_ignored() {
        let (_temp, store, generation) = fixture();
        let batcher = SizeUpdateBatcher::new(store.clone(), None, "repo");
        batcher.add(generation, "oid-a", 4);
        batcher.stop();
        batcher.add(generation, "oid-a", 99);
        batcher.stop();
        let node = store
            .get_node(generation, &model::clean_path(b"a"))
            .unwrap();
        assert_eq!(node.size_bytes, 4);
    }
}
