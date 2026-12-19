//! Single-writer queue. Only the reducer can authorize the next operation.
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Queued,
    Consent,
    Executing,
    Sent,
    Partial,
    Acknowledged,
    Cancelled,
    Refused,
}

#[derive(Debug, Clone)]
pub struct Scheduler<T> {
    active: Option<String>,
    queue: VecDeque<(String, T)>,
    history: VecDeque<(String, Status)>,
}
impl<T> Default for Scheduler<T> {
    fn default() -> Self {
        Self {
            active: None,
            queue: VecDeque::new(),
            history: VecDeque::new(),
        }
    }
}
impl<T> Scheduler<T> {
    pub fn busy(&self) -> bool {
        self.active.is_some()
    }
    pub fn pending_len(&self) -> usize {
        self.queue.len()
    }
    pub fn record(&mut self, id: &str, state: Status) {
        if self.history.len() == 128 {
            self.history.pop_front();
        }
        self.history.push_back((id.to_owned(), state));
    }
    pub fn defer(&mut self, id: String, item: T) -> bool {
        if self.queue.len() >= 7 || self.queue.iter().any(|(key, _)| key == &id) {
            return false;
        }
        self.record(&id, Status::Queued);
        self.queue.push_back((id, item));
        true
    }
    pub fn start(&mut self, id: &str) {
        assert!(!self.busy());
        self.active = Some(id.to_owned());
        self.record(id, Status::Executing);
    }
    pub fn mark(&mut self, id: &str, state: Status) -> bool {
        if self.active.as_deref() != Some(id) {
            return false;
        }
        self.record(id, state);
        true
    }
    pub fn finish(&mut self, id: &str) -> bool {
        if !self.mark(id, Status::Acknowledged) {
            return false;
        }
        self.active = None;
        true
    }
    /// Marks the active step as refused without pausing the task, clears the
    /// active slot, and cancels any queued tail steps so dependent actions in a
    /// batch never run after an earlier step failed.
    pub fn fail(&mut self, id: &str) -> bool {
        if !self.mark(id, Status::Refused) {
            return false;
        }
        self.active = None;
        while let Some((queued_id, _)) = self.queue.pop_front() {
            self.record(&queued_id, Status::Cancelled);
        }
        true
    }
    pub fn next_pending(&mut self) -> Option<T> {
        self.queue.pop_front().map(|(_, v)| v)
    }
    pub fn cancel(&mut self) {
        if let Some(id) = self.active.take() {
            self.record(&id, Status::Cancelled)
        }
        while let Some((id, _)) = self.queue.pop_front() {
            self.record(&id, Status::Cancelled)
        }
    }
    pub fn acknowledgements(&self) -> Vec<String> {
        self.history
            .iter()
            .filter(|(_, s)| *s == Status::Acknowledged)
            .map(|(id, _)| id.clone())
            .collect()
    }
    pub fn refused(&self) -> Vec<String> {
        self.history
            .iter()
            .filter(|(_, s)| *s == Status::Refused)
            .map(|(id, _)| id.clone())
            .collect()
    }
    pub fn cancelled(&self) -> Vec<String> {
        self.history
            .iter()
            .filter(|(_, s)| *s == Status::Cancelled)
            .map(|(id, _)| id.clone())
            .collect()
    }
    pub fn history(&self) -> impl Iterator<Item = &(String, Status)> {
        self.history.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_late_ack_and_discards_tail() {
        let mut q = Scheduler::default();
        q.start("a");
        assert!(q.defer("b".into(), 2));
        assert!(!q.finish("b"));
        assert!(q.busy());
        q.cancel();
        assert!(!q.finish("a"));
        assert_eq!(q.next_pending(), None);
        assert_eq!(q.history().last().unwrap().1, Status::Cancelled);
    }

    #[test]
    fn fail_discards_queued_tail_and_frees_scheduler() {
        let mut q = Scheduler::default();
        q.start("step-1");
        assert!(q.defer("step-2".into(), 2));
        assert!(q.defer("step-3".into(), 3));
        assert!(!q.fail("step-2"));
        assert!(q.fail("step-1"));
        assert!(!q.busy());
        assert_eq!(q.pending_len(), 0);
        assert_eq!(q.refused(), vec!["step-1".to_string()]);
        assert!(q.acknowledgements().is_empty());
        assert!(!q.finish("step-1"));
        q.start("step-4");
        assert!(q.finish("step-4"));
        assert_eq!(q.acknowledgements(), vec!["step-4".to_string()]);
    }
}
