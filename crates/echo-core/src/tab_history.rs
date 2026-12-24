//! Visit order of the tabs, for going back and forward between them.

use crate::tab_state::TabId;
use std::collections::VecDeque;

/// Visits kept in each direction; the oldest is dropped past this.
const MAX_VISITS: usize = 32;

/// Which tabs were visited before the current one, and which were left by
/// going back. Closed tabs stay listed until a step skips them, so a caller
/// passes which ids still exist.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabHistory {
    /// Newest last.
    back: VecDeque<TabId>,
    /// Next one to go forward to last.
    forward: VecDeque<TabId>,
}

impl TabHistory {
    /// Record that `left` was left for another tab by choosing it, which ends
    /// the forward run.
    pub fn visit(&mut self, left: TabId) {
        push_bounded(&mut self.back, left);
        self.forward.clear();
    }

    /// The tab to go back to from `current`.
    pub fn go_back(&mut self, current: &str, is_open: impl Fn(&str) -> bool) -> Option<TabId> {
        step(&mut self.back, &mut self.forward, current, is_open)
    }

    /// The tab to go forward to from `current`.
    pub fn go_forward(&mut self, current: &str, is_open: impl Fn(&str) -> bool) -> Option<TabId> {
        step(&mut self.forward, &mut self.back, current, is_open)
    }
}

fn step(
    from: &mut VecDeque<TabId>,
    to: &mut VecDeque<TabId>,
    current: &str,
    is_open: impl Fn(&str) -> bool,
) -> Option<TabId> {
    while let Some(id) = from.pop_back() {
        if id != current && is_open(&id) {
            push_bounded(to, current.to_owned());
            return Some(id);
        }
    }
    None
}

fn push_bounded(visits: &mut VecDeque<TabId>, id: TabId) {
    if visits.len() >= MAX_VISITS {
        visits.pop_front();
    }
    visits.push_back(id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visited(ids: &[&str]) -> TabHistory {
        let mut history = TabHistory::default();
        for id in ids {
            history.visit((*id).to_owned());
        }
        history
    }

    #[test]
    fn steps_back_and_forward_through_visits() {
        // a, then b, then c is current.
        let mut history = visited(&["a", "b"]);
        assert_eq!(history.go_back("c", |_| true).as_deref(), Some("b"));
        assert_eq!(history.go_back("b", |_| true).as_deref(), Some("a"));
        assert_eq!(history.go_back("a", |_| true), None);
        assert_eq!(history.go_forward("a", |_| true).as_deref(), Some("b"));
        assert_eq!(history.go_forward("b", |_| true).as_deref(), Some("c"));
        assert_eq!(history.go_forward("c", |_| true), None);
    }

    #[test]
    fn a_new_visit_ends_the_forward_run() {
        let mut history = visited(&["a", "b"]);
        history.go_back("c", |_| true);
        history.visit("b".to_owned());
        assert_eq!(history.go_forward("d", |_| true), None);
        assert_eq!(history.go_back("d", |_| true).as_deref(), Some("b"));
    }

    #[test]
    fn closed_tabs_and_the_current_tab_are_skipped() {
        let mut history = visited(&["a", "b", "closed", "c"]);
        // "c" is current again because closing a tab selected it.
        assert_eq!(
            history.go_back("c", |id| id != "closed").as_deref(),
            Some("b")
        );
        assert_eq!(
            history.go_forward("b", |id| id != "closed").as_deref(),
            Some("c")
        );
    }

    #[test]
    fn visits_are_bounded() {
        let mut history = TabHistory::default();
        for id in 0..100 {
            history.visit(id.to_string());
        }
        let mut current = "now".to_owned();
        let mut steps = 0;
        while let Some(id) = history.go_back(&current, |_| true) {
            current = id;
            steps += 1;
        }
        assert_eq!(steps, MAX_VISITS);
        assert_eq!(history.forward.len(), MAX_VISITS);
    }
}
