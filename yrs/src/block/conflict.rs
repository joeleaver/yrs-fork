//! Where an item goes among others that were put at the same place at the same time.

use super::order::Order;
use super::{Item, ItemPtr};
use crate::block_store::BlockStore;
use crate::branch::BranchPtr;
use crate::types::TypePtr;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

/// How many items a search passes before it asks for the order of the list, and how many the
/// searches in one list pass before it is worth making. The tests want it made at once.
const SHORT: usize = if cfg!(test) { 1 } else { 64 };
const WORTH_AN_ORDER: usize = if cfg!(test) { 4 } else { 4096 };

/// What searches in a transaction found out about the lists they were in.
///
/// Items are added to a list and split, but none goes away before the transaction is cleaned
/// up.
#[derive(Default)]
pub(crate) struct Conflicts {
    /// The first value of map entries that have many.
    pub(crate) starts: EntryStarts,
    lists: HashMap<(BranchPtr, Option<Arc<str>>), List>,
    has_order: bool,
    /// How many searches an order answered.
    #[cfg(test)]
    pub(crate) asked: usize,
}

#[derive(Default)]
struct List {
    /// How many items searches passed.
    passed: usize,
    order: Option<Order>,
}

impl Conflicts {
    /// Finds the item that `item` goes to the right of, in `parent`. `first` is the first one
    /// that may conflict with it.
    pub(super) fn find_left(
        &mut self,
        item: &Item,
        first: Option<ItemPtr>,
        parent: BranchPtr,
        blocks: &mut BlockStore,
    ) -> Option<ItemPtr> {
        if let Some(left) = find_left(item, first, blocks, SHORT).0 {
            return left;
        }
        self.note_splits(blocks);
        let list = self.lists.entry((parent, item.parent_sub.clone()));
        let list = list.or_default();
        if let (Some(first), true) = (first, list.passed >= WORTH_AN_ORDER) {
            let order = list.order.get_or_insert_with(|| Order::new(first, blocks));
            self.has_order = true;
            blocks.splits.get_or_insert_with(Vec::new);
            if let Some(left) = order.find_left(item, first, blocks) {
                #[cfg(test)]
                {
                    let (searched, _) = find_left(item, Some(first), blocks, usize::MAX);
                    assert_eq!(searched, Some(left));
                    self.asked += 1;
                }
                return left;
            }
        }
        let (left, passed) = find_left(item, first, blocks, usize::MAX);
        list.passed += passed;
        left.unwrap_or(item.left)
    }

    /// To be called when `item` is where it goes.
    pub(super) fn inserted(&mut self, item: ItemPtr, blocks: &mut BlockStore) {
        if !self.has_order {
            return;
        }
        // It may be next to a piece of an item that was split.
        self.note_splits(blocks);
        if let Some(order) = self.order_of(item) {
            order.insert(item, item.left);
            order.count(item, blocks);
        }
    }

    fn note_splits(&mut self, blocks: &mut BlockStore) {
        let Some(splits) = &mut blocks.splits else {
            return;
        };
        let splits = std::mem::take(splits);
        // An item can be split more than once: all pieces have to be known before the origins
        // that are in them are looked for.
        for &(left, right) in &splits {
            if let Some(order) = self.order_of(left) {
                order.was_split(left, right);
            }
        }
        for (_, right) in splits {
            if let Some(order) = self.order_of(right) {
                order.count(right, blocks);
            }
        }
    }

    fn order_of(&mut self, item: ItemPtr) -> Option<&mut Order> {
        let TypePtr::Branch(parent) = item.parent else {
            return None;
        };
        let list = self.lists.get_mut(&(parent, item.parent_sub.clone()))?;
        list.order.as_mut()
    }

    /// Forgets all: to be called before items are taken away or joined.
    pub(crate) fn clear(&mut self, blocks: &mut BlockStore) {
        self.starts.0.clear();
        self.lists.clear();
        self.has_order = false;
        blocks.splits = None;
    }
}

/// Finds the item that `item` goes to the right of, and says how many it passed. `first` is the
/// first one that may conflict with it. Without an answer if that would pass more than `limit`.
///
/// [`Order::find_left`] gives the same answer.
fn find_left(
    item: &Item,
    first: Option<ItemPtr>,
    blocks: &BlockStore,
    limit: usize,
) -> (Option<Option<ItemPtr>>, usize) {
    let mut left = item.left;
    let mut passed = Passed::new(first);
    // Of the items that were passed, those from this one on are in conflict with `item`.
    let mut conflicting = 0;
    let mut previous: Option<ItemPtr> = None;
    let mut index = 0;
    let mut o = first;

    // Let c in conflicting items, b in items before origin
    // ***{origin}bbbb{this}{c,b}{c,b}{o}***
    // Note that the conflicting items are a part of the items before origin
    while let Some(other) = o {
        if item.right == Some(other) {
            break;
        }
        if index == limit {
            return (None, index);
        }
        if item.origin == other.origin {
            // case 1
            if other.id.client < item.id.client {
                left = Some(other);
                conflicting = index + 1;
            } else if item.right_origin == other.right_origin {
                // `item` and `other` are conflicting and point to the same integration
                // points. The id decides which item comes first. Since `item` is to
                // the left of `other`, we can break here.
                break;
            } // else, o might be integrated before an item that this conflicts with. If so, we will find it in the next iterations
        } else if let Some(origin) = &other.origin {
            let origin_index = match previous {
                Some(previous) if previous.contains(origin) => Some(index - 1),
                _ => blocks
                    .get_item(origin)
                    .and_then(|origin| passed.index_of(origin, index)),
            };
            match origin_index {
                // case 2
                Some(at) if at < conflicting => {
                    left = Some(other);
                    conflicting = index + 1;
                }
                Some(_) => {}
                None => break,
            }
        } else {
            break;
        }
        previous = Some(other);
        index += 1;
        o = other.right;
    }
    (Some(left), index)
}

/// The items that were passed, by the order they were passed in. Most searches never ask for
/// one, so they are only noted when one is asked for.
struct Passed {
    noted: HashMap<usize, usize, BuildHasherDefault<AddressHasher>>,
    next: Option<ItemPtr>,
}

impl Passed {
    fn new(first: Option<ItemPtr>) -> Self {
        Passed {
            noted: HashMap::default(),
            next: first,
        }
    }

    /// The place of `item` among the first `count` that were passed, and the one after them.
    fn index_of(&mut self, item: ItemPtr, count: usize) -> Option<usize> {
        while self.noted.len() <= count {
            let Some(next) = self.next else { break };
            self.noted.insert(address(next), self.noted.len());
            self.next = next.right;
        }
        self.noted.get(&address(item)).copied()
    }
}

pub(super) fn address(item: ItemPtr) -> usize {
    let item: &Item = &item;
    item as *const Item as usize
}

/// Hashes the address of an item, which only has to be spread.
#[derive(Default)]
pub(super) struct AddressHasher(u64);

impl Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_usize(self.0 as usize ^ byte as usize);
        }
    }

    fn write_usize(&mut self, address: usize) {
        let spread = (address as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = spread ^ (spread >> 32);
    }
}

/// The first value of map entries that have many, as far as it was looked for in a transaction.
///
/// An entry points to its last value, and an item can come in front of all of them. Values are
/// added at any place, but none goes away before the transaction is cleaned up: so the way to
/// the first one starts where it ended the last time.
#[derive(Default)]
pub(crate) struct EntryStarts(HashMap<(BranchPtr, Arc<str>), ItemPtr>);

impl EntryStarts {
    /// Entries with fewer values are not kept.
    const SHORT: usize = 16;

    pub(crate) fn first(&mut self, parent: BranchPtr, key: &Arc<str>) -> Option<ItemPtr> {
        let mut first = *parent.map.get(key)?;
        for _ in 0..Self::SHORT {
            match first.left {
                Some(left) => first = left,
                None => return Some(first),
            }
        }
        let known = self.0.entry((parent, key.clone())).or_insert(first);
        while let Some(left) = known.left {
            *known = left;
        }
        Some(*known)
    }
}
