use crate::model::{Error, OpContext};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

#[derive(Clone)]
struct State {
    ready: bool,
    failure: Option<Error>,
    epoch: u64,
}

/// Retryable readiness state for repositories prepared asynchronously.
pub struct ReadyGate {
    state: Mutex<State>,
    changed: Condvar,
    #[cfg(all(test, target_os = "linux"))]
    waiting: std::sync::atomic::AtomicUsize,
}

impl ReadyGate {
    pub fn new(ready: bool) -> Self {
        Self {
            state: Mutex::new(State {
                ready,
                failure: None,
                epoch: 0,
            }),
            changed: Condvar::new(),
            #[cfg(all(test, target_os = "linux"))]
            waiting: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub fn wait(&self, ctx: &OpContext) -> Result<(), Error> {
        #[cfg(all(test, target_os = "linux"))]
        let _waiting = Waiting::new(&self.waiting);
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let epoch = state.epoch;
        loop {
            if state.ready {
                return Ok(());
            }
            if let Some(error) = &state.failure {
                return Err(error.clone());
            }
            ctx.check()?;
            let (next, _) = self
                .changed
                .wait_timeout(state, Duration::from_millis(20))
                .unwrap_or_else(|p| p.into_inner());
            state = next;
            if state.ready {
                return Ok(());
            }
            if state.epoch != epoch {
                return Err(state.failure.clone().unwrap_or_else(|| {
                    Error::not_ready("repository readiness changed while waiting")
                }));
            }
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn waiting_count(&self) -> usize {
        self.waiting.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn reset(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.ready || state.failure.is_some() {
            state.ready = false;
            state.failure = None;
            state.epoch = state.epoch.wrapping_add(1);
            self.changed.notify_all();
        }
    }

    pub fn mark_ready(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.ready {
            state.ready = true;
            state.failure = None;
            state.epoch = state.epoch.wrapping_add(1);
            self.changed.notify_all();
        }
    }

    pub fn mark_failed(&self, error: Option<Error>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.ready {
            return;
        }
        state.failure = Some(error.unwrap_or_else(|| Error::not_ready("repository is not ready")));
        state.epoch = state.epoch.wrapping_add(1);
        self.changed.notify_all();
    }
}

#[cfg(all(test, target_os = "linux"))]
struct Waiting<'a>(&'a std::sync::atomic::AtomicUsize);
#[cfg(all(test, target_os = "linux"))]
impl<'a> Waiting<'a> {
    fn new(waiting: &'a std::sync::atomic::AtomicUsize) -> Self {
        waiting.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(waiting)
    }
}
#[cfg(all(test, target_os = "linux"))]
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ErrorKind;
    use std::{
        sync::{Arc, mpsc},
        thread,
        time::Duration,
    };

    #[test]
    fn ready_gate_starts_open_or_closed() {
        assert!(ReadyGate::new(true).wait(&OpContext::background()).is_ok());
        let gate = ReadyGate::new(false);
        assert_eq!(
            gate.wait(&OpContext::background().with_timeout(Duration::from_millis(1)))
                .unwrap_err()
                .kind(),
            &ErrorKind::DeadlineExceeded
        );
    }
    #[test]
    fn failed_gate_recovers_when_marked_ready() {
        let gate = ReadyGate::new(false);
        gate.mark_failed(Some(Error::repo_changed("prepare failed")));
        assert_eq!(
            gate.wait(&OpContext::background()).unwrap_err().kind(),
            &ErrorKind::RepoChanged
        );
        gate.mark_ready();
        assert!(gate.wait(&OpContext::background()).is_ok());
    }
    #[test]
    fn waiter_from_old_attempt_returns_not_ready_after_reset() {
        let gate = Arc::new(ReadyGate::new(false));
        let (started_tx, started_rx) = mpsc::channel();
        let waiter_gate = gate.clone();
        let waiter = thread::spawn(move || {
            started_tx.send(()).unwrap();
            waiter_gate.wait(&OpContext::background())
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        thread::sleep(Duration::from_millis(10));
        gate.mark_failed(None);
        gate.reset();
        assert_eq!(
            waiter.join().unwrap().unwrap_err().kind(),
            &ErrorKind::NotReady
        );
        assert_eq!(
            gate.wait(&OpContext::background().with_timeout(Duration::from_millis(1)))
                .unwrap_err()
                .kind(),
            &ErrorKind::DeadlineExceeded
        );
    }

    #[test]
    fn blocked_waiter_proceeds_when_gate_becomes_ready() {
        let gate = Arc::new(ReadyGate::new(false));
        let (started_tx, started_rx) = mpsc::channel();
        let waiter_gate = gate.clone();
        let waiter = thread::spawn(move || {
            started_tx.send(()).unwrap();
            waiter_gate.wait(&OpContext::background())
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        thread::sleep(Duration::from_millis(30));
        gate.mark_ready();
        assert!(waiter.join().unwrap().is_ok());
    }

    #[test]
    fn cancelled_wait_does_not_change_gate_state() {
        let gate = Arc::new(ReadyGate::new(false));
        let context = OpContext::background();
        let waiter_context = context.clone();
        let waiter_gate = gate.clone();
        let waiter = thread::spawn(move || waiter_gate.wait(&waiter_context));
        context.cancel();
        assert!(waiter.join().unwrap().unwrap_err().is_cancelled());
        gate.mark_ready();
        assert!(gate.wait(&OpContext::background()).is_ok());
    }
}
