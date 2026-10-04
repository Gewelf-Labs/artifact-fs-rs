pub(crate) type WaiterId = u64;
pub(crate) struct Inflight<T> {
    next_id: WaiterId,
    entries: std::collections::HashMap<String, Vec<(WaiterId, std::sync::mpsc::Sender<T>)>>,
}
impl<T> Default for Inflight<T> {
    fn default() -> Self {
        Self {
            next_id: 0,
            entries: std::collections::HashMap::new(),
        }
    }
}
impl<T> Inflight<T> {
    pub(crate) fn add(
        &mut self,
        key: String,
        sender: std::sync::mpsc::Sender<T>,
    ) -> (WaiterId, bool) {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        let waiters = self.entries.entry(key).or_default();
        let first = waiters.is_empty();
        waiters.push((id, sender));
        (id, first)
    }
    pub(crate) fn remove(&mut self, key: &str, id: WaiterId) {
        if let Some(waiters) = self.entries.get_mut(key) {
            waiters.retain(|(waiter_id, _)| *waiter_id != id);
            if waiters.is_empty() {
                self.entries.remove(key);
            }
        }
    }
    pub(crate) fn take(&mut self, key: &str) -> Vec<std::sync::mpsc::Sender<T>> {
        self.entries
            .remove(key)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, sender)| sender)
            .collect()
    }
    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }
    #[cfg(test)]
    pub(crate) fn len(&self, key: &str) -> usize {
        self.entries.get(key).map_or(0, Vec::len)
    }
    pub(crate) fn close_all(&mut self, value: T)
    where
        T: Clone,
    {
        let entries = std::mem::take(&mut self.entries);
        for (_, waiters) in entries {
            for (_, sender) in waiters {
                let _ = sender.send(value.clone());
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    #[test]
    fn first_waiter_is_reported_and_cancelled_waiter_does_not_remove_peer() {
        let mut map = Inflight::<usize>::default();
        let (a_tx, a_rx) = mpsc::channel();
        let (b_tx, b_rx) = mpsc::channel();
        let (a, first) = map.add("repo:oid".into(), a_tx);
        let (b, second) = map.add("repo:oid".into(), b_tx);
        assert!(first);
        assert!(!second);
        map.remove("repo:oid", a);
        assert!(map.contains_key("repo:oid"));
        for waiter in map.take("repo:oid") {
            waiter.send(7).unwrap();
        }
        assert_eq!(a_rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert_eq!(b_rx.recv().unwrap(), 7);
        assert!(!map.contains_key("repo:oid"));
        assert_ne!(a, b);
    }
    #[test]
    fn taking_a_key_completes_each_waiter_once() {
        let mut map = Inflight::<usize>::default();
        let mut receivers = Vec::new();
        for _ in 0..3 {
            let (tx, rx) = mpsc::channel();
            map.add("k".into(), tx);
            receivers.push(rx);
        }
        let waiters = map.take("k");
        assert_eq!(waiters.len(), 3);
        for waiter in waiters {
            waiter.send(11).unwrap();
        }
        assert!(receivers.into_iter().all(|rx| rx.recv().unwrap() == 11));
    }
}
