//! Joining blocks of one client with their left neighbors.
//!
//! Which blocks join is decided first, on the list as it is: whether two neighbors do depends
//! only on those two, not on what else is joined. Then each run of them is put together from
//! its left end, and what was joined is taken out of the list in one pass.

use super::ClientBlockList;
use crate::block::{Block, ItemPtr};
use crate::id_set::IdRange;
use crate::types::TypePtr;
use std::collections::HashMap;

impl ClientBlockList {
    /// Whether the block at `index` can be made a part of the one before it.
    fn joins(&self, index: usize) -> bool {
        match (&self[index - 1], &self[index]) {
            (Block::Item(left), Block::Item(right)) => {
                ItemPtr::from(left.as_ref()).can_squash(ItemPtr::from(right.as_ref()))
            }
            (Block::GC(_), Block::GC(_)) | (Block::Skip(_), Block::Skip(_)) => true,
            _ => false,
        }
    }

    /// Makes each block in `joined` (in ascending order) a part of the one before it.
    fn join(&mut self, joined: &[usize]) {
        let Some(&first) = joined.first() else {
            return;
        };
        let mut head = first - 1;
        let mut previous = first - 1;
        for &index in joined {
            if index != previous + 1 {
                head = index - 1;
            }
            previous = index;
            let left = unsafe { &mut *self.inner[head].get() };
            let right = unsafe { &*self.inner[index].get() };
            match (left, right) {
                (Block::Item(left), Block::Item(right)) => {
                    let mut left = ItemPtr::from(left);
                    let right = ItemPtr::from(right.as_ref());
                    left.squash(right);
                    // update parent's map entry if necessary
                    if let (Some(key), TypePtr::Branch(mut parent)) =
                        (right.parent_sub.as_deref(), right.parent.clone())
                    {
                        if let Some(entry) = parent.map.get_mut(key) {
                            if *entry == right {
                                *entry = left;
                            }
                        }
                    }
                }
                (Block::GC(left), Block::GC(right)) | (Block::Skip(left), Block::Skip(right)) => {
                    left.merge(right)
                }
                _ => unreachable!("only blocks of one kind are joined"),
            }
        }

        let mut kept = first;
        let mut next = joined.iter().copied().peekable();
        for index in first..self.inner.len() {
            if next.peek() == Some(&index) {
                next.next();
            } else {
                self.inner.swap(kept, index);
                kept += 1;
            }
        }
        self.inner.truncate(kept);
    }

    /// Joins all that can be from the block at `first` on (`first` is above 0), and what is
    /// before it as far as that joins without a break.
    pub(crate) fn squash_from(&mut self, first: usize) {
        let mut start = first;
        while start > 0 && start < self.len() && self.joins(start) {
            start -= 1;
        }
        let from = if start < first { start + 1 } else { first };
        let joined: Vec<usize> = (from..self.len()).filter(|&i| self.joins(i)).collect();
        self.join(&joined);
    }

    /// Joins the blocks in `ranges`, and the one after each range, with what is before them.
    pub(crate) fn squash_ranges(&mut self, ranges: &IdRange) {
        if self.inner.is_empty() {
            return;
        }
        let mut joined = Vec::new();
        for (range, _) in ranges.iter().rev() {
            // start with merging the item next to the last deleted item
            let last = self.find_index(range.end - 1).unwrap_or_default();
            let mut index = (self.len() - 1).min(1 + last);
            while index > 0 && self[index].clock_start() >= range.start {
                // The block after this range is the first of the next one, if that is there.
                if joined.last() != Some(&index) && !self[index].is_skip() && self.joins(index) {
                    joined.push(index);
                }
                index -= 1;
            }
        }
        joined.reverse();
        self.join(&joined);
    }

    /// For the block at each of `clocks` in turn: joins the one after it, or itself if it is the
    /// last, with what is before that as far as it joins.
    pub(crate) fn squash_after(&mut self, clocks: &[u32]) {
        // Each block that joins, and one after it from which on to look for the next that does not.
        let mut joined: HashMap<usize, usize> = HashMap::new();
        for &clock in clocks {
            if self.inner.is_empty() {
                return;
            }
            let Some(found) = self.find_index(clock) else {
                continue;
            };
            let next = next_apart(&mut joined, found + 1);
            let mut index = if next < self.len() { next } else { found };
            // Where a run that was joined begins, nothing more joins.
            while index > 0 && !joined.contains_key(&index) && self.joins(index) {
                joined.insert(index, index + 1);
                index -= 1;
            }
        }
        let mut joined: Vec<usize> = joined.into_keys().collect();
        joined.sort_unstable();
        self.join(&joined);
    }
}

/// The first block from `index` on that is not in `joined`. The way there is shortened for the
/// next one who asks.
fn next_apart(joined: &mut HashMap<usize, usize>, mut index: usize) -> usize {
    let mut passed = Vec::new();
    while let Some(&next) = joined.get(&index) {
        passed.push(index);
        index = next;
    }
    for at in passed {
        joined.insert(at, index);
    }
    index
}
