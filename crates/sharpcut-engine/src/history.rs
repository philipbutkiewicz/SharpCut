/// Each step is a copy of the whole segment list.
const LIMIT: usize = 1000;

#[derive(Debug)]
pub(crate) struct History<S> {
    undo: Vec<S>,
    redo: Vec<S>,
}

impl<S> History<S> {
    pub(crate) fn new() -> Self {
        History {
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub(crate) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub(crate) fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Call only for a successful edit, with the state from before it.
    pub(crate) fn record(&mut self, before: S) {
        if self.undo.len() == LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
    }

    /// Applies a change that is not an edit to every stored state.
    pub(crate) fn amend(&mut self, f: impl FnMut(&mut S)) {
        self.undo.iter_mut().chain(&mut self.redo).for_each(f);
    }

    pub(crate) fn undo(&mut self, current: S) -> Option<S> {
        let prev = self.undo.pop()?;
        self.redo.push(current);
        Some(prev)
    }

    pub(crate) fn redo(&mut self, current: S) -> Option<S> {
        let next = self.redo.pop()?;
        self.undo.push(current);
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_steps_are_forgotten() {
        let mut h = History::new();
        for n in 0..LIMIT + 5 {
            h.record(n);
        }
        let mut state = 0;
        let mut steps = 0;
        while let Some(s) = h.undo(state) {
            state = s;
            steps += 1;
        }
        assert_eq!((steps, state), (LIMIT, 5));
    }
}
