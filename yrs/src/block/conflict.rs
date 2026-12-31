//! Where an item goes among others that were put at the same place at the same time.

use super::{Item, ItemPtr};
use crate::block_store::BlockStore;
use crate::branch::BranchPtr;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

/// Finds the item that `item` goes to the right of. `first` is the first one that may conflict
/// with it.
pub(super) fn find_left(
    item: &Item,
    first: Option<ItemPtr>,
    blocks: &BlockStore,
) -> Option<ItemPtr> {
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
    left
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

fn address(item: ItemPtr) -> usize {
    let item: &Item = &item;
    item as *const Item as usize
}

/// Hashes the address of an item, which only has to be spread.
#[derive(Default)]
struct AddressHasher(u64);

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

    /// Forgets all: to be called before items are taken away.
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}
