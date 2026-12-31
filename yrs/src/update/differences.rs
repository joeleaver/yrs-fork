//! Whether an update says of the blocks a document has what that has of them.

use super::Update;
use crate::any::{Any, Number};
use crate::block::{Block, ClientID, Item, ItemContent, ID};
use crate::block_store::ClientBlockList;
use crate::transaction::ReadTxn;
use crate::types::TypePtr;
use crate::IdSet;
use std::collections::VecDeque;
use std::str::EncodeUtf16;

/// What an update says otherwise than a document of the ids both have.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Differences {
    /// Of each client the first id with another content in the update, or another place. Two
    /// replicas that wrote under one client id make such blocks. Applying the update does not
    /// show them: a document keeps the block it has.
    pub other: Vec<ID>,
    /// What the document has and the update holds without content: it was deleted where the
    /// update comes from. The update need not have that in its delete set.
    pub gone: IdSet,
}

impl Update {
    /// Compares the blocks this update holds with those the document of `txn` has at the same
    /// clocks. What the document has no more (its content was deleted, or it was collected),
    /// and ids that only one of the two has, are no difference.
    pub fn differences<T: ReadTxn>(&self, txn: &T) -> Differences {
        let mut found = Differences::default();
        let store = &txn.store().blocks;
        for (client, theirs) in self.blocks.clients.iter() {
            if let Some(ours) = store.get_client(client) {
                compare(*client, theirs, ours, &mut found);
            }
        }
        found
    }

    /// Deletes `ids` as well.
    pub fn delete(&mut self, ids: IdSet) {
        self.delete_set.merge_with(ids);
    }
}

fn compare(
    client: ClientID,
    theirs: &VecDeque<Block>,
    ours: &ClientBlockList,
    found: &mut Differences,
) {
    let mut our = Reader::default();
    let mut other = None;
    let mut index = 0;
    for block in theirs {
        if block.is_skip() || block.len() == 0 {
            continue;
        }
        let (mut clock, last) = block.clock_range();
        let mut their = Reader::default();
        while clock <= last {
            index = match at(ours, index, clock) {
                Some(index) => index,
                None => break,
            };
            let end = ours[index].clock_range().1.min(last);
            let len = end - clock + 1;
            if let Block::Item(own) = &ours[index] {
                match block {
                    _ if is_gone(own) => {}
                    Block::Item(block) if !is_gone(block) => {
                        let same = same_place(own, block, clock)
                            && same_content((own, &mut our), (block, &mut their), clock, len);
                        if !same && other.is_none() {
                            other = Some(ID::new(client, clock));
                            found.other.extend(other);
                        }
                    }
                    _ if own.is_deleted() => {}
                    _ => found.gone.insert(ID::new(client, clock), len),
                }
            }
            match end.checked_add(1) {
                Some(next) => clock = next,
                None => return,
            }
        }
    }
}

/// The index of the block with `clock`, which is likely the one at `near` or the next.
fn at(blocks: &ClientBlockList, near: usize, clock: u32) -> Option<usize> {
    (near..blocks.len().min(near + 2))
        .find(|&index| {
            let (first, last) = blocks[index].clock_range();
            (first..=last).contains(&clock)
        })
        .or_else(|| blocks.find_index(clock))
}

fn is_gone(item: &Item) -> bool {
    matches!(item.content, ItemContent::Deleted(_))
}

/// Whether the units from `clock` on were put at the same place in both.
fn same_place(own: &Item, their: &Item, clock: u32) -> bool {
    let origin = |item: &Item| {
        if item.id.clock == clock {
            item.origin
        } else {
            Some(ID::new(item.id.client, clock - 1))
        }
    };
    if origin(own) != origin(their) || own.right_origin != their.right_origin {
        return false;
    }
    if their.origin.is_some() || their.right_origin.is_some() {
        // the update does not say more than that
        return true;
    }
    let same_parent = match (&own.parent, &their.parent) {
        (TypePtr::Branch(own), TypePtr::Named(name)) => own.name.as_ref() == Some(name),
        (TypePtr::Branch(own), TypePtr::ID(id)) => own.item.is_some_and(|item| item.id() == id),
        _ => true,
    };
    same_parent && own.parent_sub == their.parent_sub
}

/// The place in the text of a block up to which it was compared: a block can meet many small
/// ones, and to find a unit takes a look at all before it.
#[derive(Default)]
struct Reader<'a>(Option<(ID, u32, EncodeUtf16<'a>)>);

impl<'a> Reader<'a> {
    /// The units of `text`, which `item` has, from the one with `clock` on.
    fn units(&mut self, item: &Item, text: &'a str, clock: u32) -> &mut EncodeUtf16<'a> {
        let behind = matches!(&self.0, Some((id, next, _)) if *id == item.id && *next <= clock);
        if !behind {
            self.0 = Some((item.id, item.id.clock, text.encode_utf16()));
        }
        let (_, next, units) = self.0.as_mut().unwrap();
        if let Some(between) = (clock - *next).checked_sub(1) {
            units.nth(between as usize);
        }
        *next = clock;
        units
    }

    fn passed(&mut self, len: u32) {
        if let Some((_, next, _)) = &mut self.0 {
            *next = next.saturating_add(len);
        }
    }
}

/// Whether the `len` units from `clock` on are the same in both.
fn same_content<'a>(
    (own, own_reader): (&'a Item, &mut Reader<'a>),
    (their, their_reader): (&'a Item, &mut Reader<'a>),
    clock: u32,
    len: u32,
) -> bool {
    let (from, to) = (
        (clock - own.id.clock) as usize,
        (clock - their.id.clock) as usize,
    );
    let count = len as usize;
    match (&own.content, &their.content) {
        (ItemContent::String(a), ItemContent::String(b)) => {
            let a = own_reader.units(own, a.as_str(), clock);
            let b = their_reader.units(their, b.as_str(), clock);
            let same = (0..count).all(|_| match (a.next(), b.next()) {
                (Some(a), Some(b)) => same_unit(a, b),
                _ => false,
            });
            own_reader.passed(len);
            their_reader.passed(len);
            same
        }
        (ItemContent::Any(a), ItemContent::Any(b)) => {
            match (a.get(from..from + count), b.get(to..to + count)) {
                (Some(a), Some(b)) => a.iter().zip(b).all(|(a, b)| same_value(a, b)),
                _ => false,
            }
        }
        (ItemContent::JSON(a), ItemContent::JSON(b)) => {
            a.get(from..from + count) == b.get(to..to + count)
        }
        (ItemContent::Binary(a), ItemContent::Binary(b)) => a == b,
        (ItemContent::Embed(a), ItemContent::Embed(b)) => same_value(a, b),
        (ItemContent::Format(key, a), ItemContent::Format(other, b)) => {
            key == other && same_value(a, b)
        }
        (ItemContent::Type(a), ItemContent::Type(b)) => a.type_ref == b.type_ref,
        (ItemContent::Doc(_, a), ItemContent::Doc(_, b)) => a.guid() == b.guid(),
        _ => false,
    }
}

/// Half of a surrogate pair that was split is a replacement character in one of the two.
fn same_unit(a: u16, b: u16) -> bool {
    const REPLACEMENT: u16 = 0xFFFD;
    let is_half = |unit: u16| (0xD800..0xE000).contains(&unit);
    a == b || (a == REPLACEMENT && is_half(b)) || (b == REPLACEMENT && is_half(a))
}

fn float(number: &Number) -> f64 {
    match number {
        Number::Int(number) => *number as f64,
        Number::Float(number) => *number,
    }
}

/// Whether two values are the same but for what encoding makes of them: how a number is kept,
/// and values that JSON has no word for.
fn same_value(a: &Any, b: &Any) -> bool {
    let is_empty = |value: &Any| match value {
        Any::Null | Any::Undefined => true,
        Any::Number(number) => !float(number).is_finite(),
        _ => false,
    };
    match (a, b) {
        (Any::Number(a), Any::Number(b)) if float(a) == float(b) => true,
        (Any::Array(a), Any::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| same_value(a, b))
        }
        (Any::Map(a), Any::Map(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same_value(a, b)))
        }
        (Any::Buffer(a), Any::Buffer(b)) => a == b,
        // JSON writes a buffer in another way
        (Any::Buffer(_), _) | (_, Any::Buffer(_)) => true,
        _ => a == b || (is_empty(a) && is_empty(b)),
    }
}
