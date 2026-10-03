//! Compatibility-only fixtures. These are not production adapters.

use std::sync::{Condvar, Mutex};

#[derive(Default)]
pub struct Readiness {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    ready: bool,
    stopped: bool,
}

impl Readiness {
    pub fn wait(&self) -> Result<(), &'static str> {
        self.wait_with_notification(|| {})
    }

    pub fn wait_with_notification(&self, on_waiting: impl FnOnce()) -> Result<(), &'static str> {
        let mut state = self.state.lock().expect("readiness lock poisoned");
        let mut on_waiting = Some(on_waiting);
        while !state.ready && !state.stopped {
            if let Some(notify) = on_waiting.take() {
                notify();
            }
            state = self.changed.wait(state).expect("readiness lock poisoned");
        }
        if state.stopped {
            Err("stopped")
        } else {
            Ok(())
        }
    }

    pub fn mark_ready(&self) {
        let mut state = self.state.lock().expect("readiness lock poisoned");
        state.ready = true;
        self.changed.notify_all();
    }

    pub fn stop(&self) {
        let mut state = self.state.lock().expect("readiness lock poisoned");
        state.stopped = true;
        self.changed.notify_all();
    }
}
