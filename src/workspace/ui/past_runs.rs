//! The results a query tab has shown before: each run leaves one, to be
//! looked at again without running anything.
//!
//! Rows are kept in memory, so how many is a budget. The oldest go first; a
//! pinned one stays until it is let go of, and does not count.

/// How many unpinned runs a tab keeps besides the latest.
const MAX_RUNS: usize = 20;
/// How much their rows may take, roughly.
const MAX_BYTES: usize = 128 << 20;

struct Kept<T> {
    run: T,
    bytes: usize,
    /// The run left rows: what is worth going back to.
    has_rows: bool,
    pinned: bool,
}

pub struct PastRuns<T> {
    /// Oldest first; the last is the latest run.
    runs: Vec<Kept<T>>,
    /// The run on screen. `None` while one is under way, and when what shows
    /// is not a run: a plan, a profile.
    shown: Option<usize>,
}

impl<T> Default for PastRuns<T> {
    fn default() -> Self {
        Self {
            runs: Vec::new(),
            shown: None,
        }
    }
}

impl<T> PastRuns<T> {
    /// `run` has finished, and shows.
    pub fn push(&mut self, run: T, bytes: usize, has_rows: bool) {
        // A failure or a count is not worth going back to.
        if self.runs.last().is_some_and(|last| !last.has_rows) {
            self.runs.pop();
        }
        self.runs.push(Kept {
            run,
            bytes,
            has_rows,
            pinned: false,
        });
        self.evict();
        self.shown = Some(self.runs.len() - 1);
    }

    /// Lets the oldest unpinned runs go until the rest fit, never the latest.
    fn evict(&mut self) {
        let past = self.runs.len().saturating_sub(1);
        let (mut count, mut bytes) = (0, 0usize);
        let mut keep = vec![true; self.runs.len()];
        for ix in (0..past).rev().filter(|&ix| !self.runs[ix].pinned) {
            count += 1;
            bytes = bytes.saturating_add(self.runs[ix].bytes);
            keep[ix] = count <= MAX_RUNS && bytes <= MAX_BYTES;
        }
        let mut keep = keep.into_iter();
        self.runs.retain(|_| keep.next().unwrap_or(true));
    }

    pub fn len(&self) -> usize {
        self.runs.len()
    }

    pub fn shown(&self) -> Option<usize> {
        self.shown
    }

    /// The run on screen, when it is not the latest.
    pub fn shown_past(&self) -> Option<&T> {
        let ix = self.shown.filter(|&ix| ix + 1 < self.runs.len())?;
        self.get(ix)
    }

    pub fn get(&self, ix: usize) -> Option<&T> {
        self.runs.get(ix).map(|kept| &kept.run)
    }

    pub fn is_pinned(&self, ix: usize) -> bool {
        self.runs.get(ix).is_some_and(|kept| kept.pinned)
    }

    pub fn toggle_pin(&mut self, ix: usize) {
        if let Some(kept) = self.runs.get_mut(ix) {
            kept.pinned = !kept.pinned;
        }
    }

    /// The latest run, while it is the one on screen.
    pub fn latest_shown_mut(&mut self) -> Option<&mut T> {
        let last = self.runs.len().checked_sub(1)?;
        (self.shown == Some(last)).then(|| &mut self.runs[last].run)
    }

    pub fn show(&mut self, ix: usize) {
        if ix < self.runs.len() {
            self.shown = Some(ix);
        }
    }

    /// Something that is not a run shows.
    pub fn show_none(&mut self) {
        self.shown = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(past: &PastRuns<u32>) -> Vec<u32> {
        (0..past.len()).map(|ix| *past.get(ix).unwrap()).collect()
    }

    #[test]
    fn a_failure_shows_and_gives_way_to_the_next_run() {
        let mut past = PastRuns::default();
        past.push(1, 10, true);
        past.push(2, 0, false);
        assert_eq!((runs(&past), past.shown()), (vec![1, 2], Some(1)));
        past.push(3, 10, true);
        assert_eq!((runs(&past), past.shown()), (vec![1, 3], Some(1)));
        past.show(0);
        assert_eq!(past.shown_past(), Some(&1));
        assert_eq!(past.latest_shown_mut(), None);
    }

    #[test]
    fn the_oldest_go_first_and_pinned_ones_stay() {
        let mut past = PastRuns::default();
        past.push(0, 10, true);
        past.toggle_pin(0);
        for run in 1..=MAX_RUNS as u32 + 5 {
            past.push(run, 10, true);
        }
        let kept = runs(&past);
        assert_eq!(kept.len(), MAX_RUNS + 2, "{kept:?}");
        assert_eq!(kept[..2], [0, 5]);
        assert_eq!(past.shown(), Some(kept.len() - 1));
    }

    #[test]
    fn a_result_past_the_budget_shows_but_is_not_kept() {
        let mut past = PastRuns::default();
        past.push(1, MAX_BYTES + 1, true);
        assert_eq!(runs(&past), [1]);
        past.push(2, MAX_BYTES / 2, true);
        assert_eq!(runs(&past), [2]);
        past.push(3, MAX_BYTES / 2, true);
        past.push(4, MAX_BYTES / 2, true);
        assert_eq!(runs(&past), [2, 3, 4]);
        past.push(5, 1, true);
        assert_eq!(runs(&past), [3, 4, 5]);
    }
}
