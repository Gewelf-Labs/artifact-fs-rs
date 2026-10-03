use super::error::Error;
use std::{
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct Cancellation {
    cancelled: AtomicBool,
    lock: Mutex<()>,
    wake: Condvar,
    children: Mutex<Vec<Weak<Cancellation>>>,
    parent: Option<Weak<Cancellation>>,
}

impl Cancellation {
    fn new(parent: Option<Weak<Cancellation>>) -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            lock: Mutex::new(()),
            wake: Condvar::new(),
            children: Mutex::new(Vec::new()),
            parent,
        }
    }
}

impl Cancellation {
    fn cancel(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        self.wake.notify_all();
        let children = self
            .children
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        for child in children.into_iter().filter_map(|child| child.upgrade()) {
            child.cancel();
        }
    }
    fn add_child(&self, child: &Arc<Cancellation>) {
        let mut children = self.children.lock().unwrap_or_else(|p| p.into_inner());
        children.retain(|child| child.strong_count() > 0);
        if self.cancelled.load(Ordering::Acquire) {
            child.cancel();
        } else {
            children.push(Arc::downgrade(child));
        }
    }
}

impl Drop for Cancellation {
    fn drop(&mut self) {
        if let Some(parent) = self.parent.as_ref().and_then(Weak::upgrade) {
            parent
                .children
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|child| child.strong_count() > 0);
        }
    }
}

/// Synchronous cancellation and monotonic deadline shared by one operation tree.
#[derive(Clone)]
pub struct OpContext {
    cancellation: Arc<Cancellation>,
    deadline: Option<Instant>,
}

impl OpContext {
    pub fn background() -> Self {
        Self {
            cancellation: Arc::new(Cancellation::new(None)),
            deadline: None,
        }
    }
    pub fn child(&self) -> Self {
        let cancellation = Arc::new(Cancellation::new(Some(Arc::downgrade(&self.cancellation))));
        self.cancellation.add_child(&cancellation);
        Self {
            cancellation,
            deadline: self.deadline,
        }
    }
    pub fn with_timeout(&self, timeout: Duration) -> Self {
        let mut child = self.child();
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        child.deadline = Some(
            child
                .deadline
                .map_or(deadline, |parent| parent.min(deadline)),
        );
        child
    }
    /// Creates an independent status/cleanup context with its own bounded lifetime.
    pub fn detached_with_timeout(timeout: Duration) -> Self {
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        Self {
            cancellation: Arc::new(Cancellation::new(None)),
            deadline: Some(deadline),
        }
    }
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }
    pub fn check(&self) -> Result<(), Error> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(Error::deadline_exceeded());
        }
        if self.cancellation.cancelled.load(Ordering::Acquire) {
            return Err(Error::cancelled());
        }
        Ok(())
    }
    pub fn wait_cancelled(&self) -> Error {
        let mut guard = self
            .cancellation
            .lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        loop {
            if let Err(error) = self.check() {
                return error;
            }
            let timeout = self
                .deadline
                .map(|deadline| deadline.saturating_duration_since(Instant::now()));
            match timeout {
                Some(duration) => {
                    let (next, result) = self
                        .cancellation
                        .wake
                        .wait_timeout(guard, duration)
                        .unwrap_or_else(|p| p.into_inner());
                    guard = next;
                    if result.timed_out()
                        && self
                            .deadline
                            .is_some_and(|deadline| Instant::now() >= deadline)
                    {
                        return Error::deadline_exceeded();
                    }
                }
                None => {
                    guard = self
                        .cancellation
                        .wake
                        .wait(guard)
                        .unwrap_or_else(|p| p.into_inner())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread};

    #[test]
    fn detached_status_context_survives_parent_cancellation() {
        let parent = OpContext::background();
        let detached = OpContext::detached_with_timeout(Duration::from_secs(5));
        parent.cancel();
        assert!(parent.check().unwrap_err().is_cancelled());
        assert!(detached.check().is_ok());
    }
    #[test]
    fn cancellation_wakes_waiter() {
        let context = OpContext::background();
        let waiter = context.clone();
        let (sent, received) = mpsc::channel();
        let thread =
            thread::spawn(move || sent.send(waiter.wait_cancelled().is_cancelled()).unwrap());
        context.cancel();
        assert!(received.recv_timeout(Duration::from_secs(1)).unwrap());
        thread.join().unwrap();
    }
    #[test]
    fn deadline_is_distinct() {
        let context = OpContext::background().with_timeout(Duration::from_millis(2));
        assert!(context.wait_cancelled().is_deadline_exceeded());
    }
    #[test]
    fn child_cancel_does_not_cancel_parent_and_parent_cancels_child() {
        let parent = OpContext::background();
        let child = parent.child();
        child.cancel();
        assert!(child.check().unwrap_err().is_cancelled());
        assert!(parent.check().is_ok());
        let another_child = parent.child();
        parent.cancel();
        assert!(another_child.check().unwrap_err().is_cancelled());
    }

    #[test]
    fn dropped_children_unregister_from_long_lived_parent() {
        let parent = OpContext::background();
        for _ in 0..1024 {
            drop(parent.child());
        }
        assert!(parent.cancellation.children.lock().unwrap().is_empty());
    }
}
