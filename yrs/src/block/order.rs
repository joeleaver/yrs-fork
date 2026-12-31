//! The order of one list of items, kept so that [`super::conflict::find_left`] need not go
//! through all of it for each item that is put there.
//!
//! The list is cut into chunks, and each chunk knows of its items what a search asks: whether
//! it ends among them, which of them the new item goes to the right of, and how far that
//! reaches. A search looks at every chunk, and into a few. Chunks have about as many items as
//! there are chunks.
//!
//! In a search for an item with the origin `o`, an item it passes is a *sibling* if its origin
//! is `o` too; the origin of each other one is among those that were passed. An item is behind
//! its origin, but for one that names a right neighbor in front of it: a search ends at such an
//! item unless it is a sibling.

use super::{ClientID, Item, ItemPtr, ID};
use crate::block_store::BlockStore;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use super::conflict::{address, AddressHasher};

/// The number of an item in [`Order::entries`].
type Number = u32;

/// How many items a chunk has at first. The tests want many chunks of few items.
const CHUNK: usize = if cfg!(test) { 2 } else { 64 };

/// How many origins a chunk has to know so that one is not that of the siblings, which can be
/// both in front of an item and behind it.
const LOWEST: usize = 3;

pub(super) struct Order {
    entries: Vec<Entry>,
    numbers: HashMap<usize, Number, BuildHasherDefault<AddressHasher>>,
    chunks: Vec<Chunk>,
    /// The chunks as they follow each other.
    sequence: Vec<u32>,
    /// A chunk with twice as many items is cut in two.
    size: usize,
}

struct Entry {
    item: ItemPtr,
    id: ID,
    len: u32,
    origin: Option<ID>,
    right_origin: Option<ID>,
    /// Where the origin was found the last time.
    source: Source,
    chunk: u32,
    /// Its index in the chunk.
    at: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Unknown,
    /// The origin is in no item of this list.
    Elsewhere,
    Entry(Number),
}

/// What an origin is to the list and the item that has it.
#[derive(Clone, Copy)]
enum Origin {
    None,
    /// Not in the list, or behind the item.
    NotBefore(ID),
    Before(ID, Number),
}

impl Origin {
    fn id(&self) -> Option<ID> {
        match self {
            Origin::None => None,
            Origin::NotBefore(id) | Origin::Before(id, _) => Some(*id),
        }
    }
}

struct Chunk {
    entries: Vec<Number>,
    /// Its index in [`Order::sequence`].
    index: u32,
    /// The first [`LOWEST`] different origins its items have, by their order in the list; those
    /// no search passes come first.
    first: Vec<Origin>,
    /// The lowest client of the items with an origin.
    lowest: HashMap<Option<ID>, ClientID>,
    /// The highest client of the items with these two neighbors.
    highest: HashMap<(Option<ID>, Option<ID>), ClientID>,
    /// See [`Order::sum_up_ends`].
    ends: Option<HashMap<Option<ID>, u32>>,
}

/// A place in the list: the index of a chunk, and one in it.
type Place = (u32, u32);

impl Order {
    /// Of the list that `item` is in.
    pub(super) fn new(item: ItemPtr, blocks: &BlockStore) -> Self {
        let mut order = Order {
            entries: Vec::new(),
            numbers: HashMap::default(),
            chunks: Vec::new(),
            sequence: Vec::new(),
            size: CHUNK,
        };
        let mut start = item;
        while let Some(left) = start.left {
            start = left;
        }
        let mut next = Some(start);
        while let Some(item) = next {
            order.add_entry(item);
            next = item.right;
        }
        while order.size * order.size < order.entries.len() {
            order.size *= 2;
        }
        let numbers: Vec<Number> = (0..order.entries.len() as Number).collect();
        for numbers in numbers.chunks(order.size) {
            let index = order.chunks.len() as u32;
            order.sequence.push(index);
            order.chunks.push(Chunk::new(numbers.to_vec(), index));
            order.number_entries(index);
        }
        for chunk in 0..order.chunks.len() as u32 {
            order.sum_up(chunk, blocks);
        }
        order
    }

    fn add_entry(&mut self, item: ItemPtr) -> Number {
        let number = self.entries.len() as Number;
        self.numbers.insert(address(item), number);
        self.entries.push(Entry {
            item,
            id: item.id,
            len: item.len,
            origin: item.origin,
            right_origin: item.right_origin,
            source: Source::Unknown,
            chunk: 0,
            at: 0,
        });
        number
    }

    fn number(&self, item: ItemPtr) -> Option<Number> {
        self.numbers.get(&address(item)).copied()
    }

    fn place(&self, number: Number) -> Place {
        let entry = &self.entries[number as usize];
        (self.chunks[entry.chunk as usize].index, entry.at)
    }

    /// The entry with the unit `id`, looking at `source` first.
    fn find(&self, id: ID, source: Source, blocks: &BlockStore) -> Source {
        match source {
            Source::Elsewhere => return source,
            Source::Entry(number) => {
                let entry = &self.entries[number as usize];
                if entry.id.client == id.client
                    && (entry.id.clock..entry.id.clock + entry.len).contains(&id.clock)
                {
                    return source;
                }
            }
            Source::Unknown => {}
        }
        let number = blocks.get_item(&id).and_then(|item| self.number(item));
        number.map_or(Source::Elsewhere, Source::Entry)
    }

    /// The origin of an entry. What it is in can have been split since the last time.
    fn origin(&mut self, number: Number, blocks: &BlockStore) -> Origin {
        let Entry { origin, source, .. } = self.entries[number as usize];
        let Some(id) = origin else {
            return Origin::None;
        };
        let source = self.find(id, source, blocks);
        self.entries[number as usize].source = source;
        match source {
            Source::Entry(source) if self.place(source) < self.place(number) => {
                Origin::Before(id, source)
            }
            _ => Origin::NotBefore(id),
        }
    }

    /// The same origin, where it is now.
    fn renewed(&self, origin: Origin, blocks: &BlockStore) -> Origin {
        match origin {
            Origin::Before(id, number) => match self.find(id, Source::Entry(number), blocks) {
                Source::Entry(number) => Origin::Before(id, number),
                _ => Origin::NotBefore(id),
            },
            other => other,
        }
    }

    /// By the order in the list. Both have to be [renewed](Self::renewed).
    fn compare(&self, a: &Origin, b: &Origin) -> Ordering {
        let rank = |origin: &Origin| match origin {
            Origin::None => 0,
            Origin::NotBefore(_) => 1,
            Origin::Before(..) => 2,
        };
        match (a, b) {
            (Origin::NotBefore(a), Origin::NotBefore(b)) => a.cmp(b),
            (Origin::Before(a, at), Origin::Before(b, other)) => {
                (self.place(*at), a.clock).cmp(&(self.place(*other), b.clock))
            }
            _ => rank(a).cmp(&rank(b)),
        }
    }

    fn number_entries(&mut self, chunk: u32) {
        for (at, &number) in self.chunks[chunk as usize].entries.iter().enumerate() {
            let entry = &mut self.entries[number as usize];
            entry.chunk = chunk;
            entry.at = at as u32;
        }
    }

    fn sum_up(&mut self, chunk: u32, blocks: &BlockStore) {
        let numbers = std::mem::take(&mut self.chunks[chunk as usize].entries);
        let index = self.chunks[chunk as usize].index;
        self.chunks[chunk as usize] = Chunk::new(Vec::new(), index);
        for &number in &numbers {
            self.count_in(chunk, number, blocks);
        }
        self.chunks[chunk as usize].entries = numbers;
    }

    /// Adds what the chunk knows of all its items that of one more.
    fn count_in(&mut self, chunk: u32, number: Number, blocks: &BlockStore) {
        let origin = self.origin(number, blocks);
        let mut first = std::mem::take(&mut self.chunks[chunk as usize].first);
        for origin in &mut first {
            *origin = self.renewed(*origin, blocks);
        }
        if let Err(at) = first.binary_search_by(|other| self.compare(other, &origin)) {
            first.insert(at, origin);
            first.truncate(LOWEST);
        }

        let entry = &self.entries[number as usize];
        let client = entry.id.client;
        let chunk = &mut self.chunks[chunk as usize];
        chunk.first = first;
        chunk.ends = None;
        let lowest = chunk.lowest.entry(entry.origin).or_insert(client);
        *lowest = client.min(*lowest);
        let neighbors = (entry.origin, entry.right_origin);
        let highest = chunk.highest.entry(neighbors).or_insert(client);
        *highest = client.max(*highest);
    }

    /// `item` was put to the right of `left`, by itself or as a piece of that. It is to be
    /// [counted](Self::count) after this.
    pub(super) fn insert(&mut self, item: ItemPtr, left: Option<ItemPtr>) {
        let (chunk, at) = match left.and_then(|left| self.number(left)) {
            Some(left) => {
                let entry = &self.entries[left as usize];
                (entry.chunk, entry.at as usize + 1)
            }
            None => (self.sequence[0], 0),
        };
        let number = self.add_entry(item);
        self.chunks[chunk as usize].entries.insert(at, number);
        for (at, &number) in (at..).zip(&self.chunks[chunk as usize].entries[at..]) {
            let entry = &mut self.entries[number as usize];
            entry.chunk = chunk;
            entry.at = at as u32;
        }
        self.chunks[chunk as usize].ends = None;
    }

    /// An item ends earlier than it did: what was behind is an item of its own.
    pub(super) fn was_split(&mut self, left: ItemPtr, right: ItemPtr) {
        if let Some(number) = self.number(left) {
            self.entries[number as usize].len = left.len;
            self.insert(right, Some(left));
        }
    }

    /// Lets the chunk of an item that was put there know of it.
    pub(super) fn count(&mut self, item: ItemPtr, blocks: &BlockStore) {
        let Some(number) = self.number(item) else {
            return;
        };
        let chunk = self.entries[number as usize].chunk;
        self.count_in(chunk, number, blocks);
        if self.chunks[chunk as usize].entries.len() > 2 * self.size {
            self.cut(chunk, blocks);
        }
    }

    fn cut(&mut self, chunk: u32, blocks: &BlockStore) {
        let entries = &mut self.chunks[chunk as usize].entries;
        let rest = entries.split_off(entries.len() / 2);
        let new = self.chunks.len() as u32;
        self.chunks.push(Chunk::new(rest, 0));
        let index = self.chunks[chunk as usize].index as usize + 1;
        self.sequence.insert(index, new);
        for (index, &chunk) in self.sequence.iter().enumerate().skip(index) {
            self.chunks[chunk as usize].index = index as u32;
        }
        self.number_entries(new);
        self.sum_up(chunk, blocks);
        self.sum_up(new, blocks);
        if self.chunks.len() > 4 * self.size {
            self.size *= 2;
        }
    }

    /// The chunk at `index` in the list.
    fn chunk(&self, index: u32) -> &Chunk {
        &self.chunks[self.sequence[index as usize] as usize]
    }

    /// The item that `item` goes to the right of, as [`super::conflict::find_left`] says it.
    /// `None` if `first` is not in the list.
    pub(super) fn find_left(
        &mut self,
        item: &Item,
        first: ItemPtr,
        blocks: &BlockStore,
    ) -> Option<Option<ItemPtr>> {
        let from = self.place(self.number(first)?);
        let right = item.right.and_then(|right| self.number(right));
        let mut search = Search {
            order: self,
            blocks,
            origin: item.origin,
            origin_is_in_front: item.left.map(|left| left.last_id()) == item.origin,
            right_origin: item.right_origin,
            client: item.id.client,
            right,
            from,
        };
        let end = search.end();
        let Some(sibling) = search.last_lower_sibling(end) else {
            return Some(item.left);
        };
        let last = search.reach(sibling, end);
        Some(Some(self.entries[last as usize].item))
    }

    /// Finds for each origin the first item with it that ends what a search takes along through
    /// the chunk: behind that one, no item with another origin has it in front of that one.
    ///
    /// A search that takes along one item of the chunk (its origin is in front of the chunk)
    /// takes along each one behind it whose origin is not behind the last it took. The siblings
    /// it does not, so it takes none that hangs from one of them, and has all up to the first
    /// sibling with nothing behind it that hangs from further ahead. The sibling's origin says
    /// which items are siblings, so this is the same for all searches.
    fn sum_up_ends(&mut self, chunk: u32, blocks: &BlockStore) {
        if self.chunks[chunk as usize].ends.is_some() {
            return;
        }
        let mut ends = HashMap::new();
        // The two first origins of the items behind.
        let mut first: Vec<Origin> = Vec::with_capacity(LOWEST);
        for at in (0..self.chunks[chunk as usize].entries.len()).rev() {
            let number = self.chunks[chunk as usize].entries[at];
            let id = self.entries[number as usize].origin;
            let place = self.place(number);
            let is_end = match first.iter().find(|origin| origin.id() != id) {
                Some(Origin::Before(_, source)) => self.place(*source) >= place,
                Some(_) => false,
                None => true,
            };
            if is_end {
                ends.insert(id, at as u32);
            }
            let origin = self.origin(number, blocks);
            if let Err(at) = first.binary_search_by(|other| self.compare(other, &origin)) {
                first.insert(at, origin);
                first.truncate(LOWEST);
            }
        }
        self.chunks[chunk as usize].ends = Some(ends);
    }
}

impl Chunk {
    fn new(entries: Vec<Number>, index: u32) -> Self {
        Chunk {
            entries,
            index,
            first: Vec::new(),
            lowest: HashMap::new(),
            highest: HashMap::new(),
            ends: None,
        }
    }
}

struct Search<'a> {
    order: &'a mut Order,
    blocks: &'a BlockStore,
    origin: Option<ID>,
    /// Whether the origin is where the left neighbor ends, or there is neither.
    origin_is_in_front: bool,
    right_origin: Option<ID>,
    client: ClientID,
    right: Option<Number>,
    /// The first item that is looked at.
    from: Place,
}

impl Search<'_> {
    fn is_sibling(&self, number: Number) -> bool {
        self.order.entries[number as usize].origin == self.origin
    }

    /// Whether the search ends in front of this item.
    fn ends_at(&mut self, number: Number) -> bool {
        if self.right == Some(number) {
            return true;
        }
        if self.is_sibling(number) {
            let entry = &self.order.entries[number as usize];
            return entry.id.client >= self.client && entry.right_origin == self.right_origin;
        }
        match self.order.origin(number, self.blocks) {
            Origin::Before(_, source) => self.order.place(source) < self.from,
            _ => true,
        }
    }

    /// Whether the search ends in this chunk, behind the one it began in.
    fn ends_in(&self, index: u32) -> bool {
        if self
            .right
            .is_some_and(|right| self.order.place(right).0 == index)
        {
            return true;
        }
        if self.may_have_siblings(index) {
            let highest = &self.order.chunk(index).highest;
            let highest = highest.get(&(self.origin, self.right_origin));
            if highest.is_some_and(|&highest| highest >= self.client) {
                return true;
            }
        }
        match self.first_other(index) {
            Some(Origin::Before(_, source)) => self.order.place(source) < self.from,
            Some(_) => true,
            None => false,
        }
    }

    /// Whether the chunk can have siblings that a search comes to. Saves most of the lookups: an
    /// origin in front of all that is searched is the first of a chunk that is passed, and one
    /// that no search passes ends it.
    fn may_have_siblings(&self, index: u32) -> bool {
        let mut first = self.order.chunk(index).first.iter();
        !self.origin_is_in_front || first.any(|origin| origin.id() == self.origin)
    }

    /// The first origin of the items of a chunk that are no siblings.
    fn first_other(&self, index: u32) -> Option<Origin> {
        let mut first = self.order.chunk(index).first.iter();
        let other = first.find(|origin| origin.id() != self.origin)?;
        Some(self.order.renewed(*other, self.blocks))
    }

    /// The place of the first item that is not passed.
    fn end(&mut self) -> Place {
        let (start, mut at) = self.from;
        for index in start..self.order.sequence.len() as u32 {
            if index == start || self.ends_in(index) {
                while let Some(&number) = self.order.chunk(index).entries.get(at as usize) {
                    if self.ends_at(number) {
                        return (index, at);
                    }
                    at += 1;
                }
                at = 0;
            }
        }
        (self.order.sequence.len() as u32, 0)
    }

    /// The last sibling before `end` with a client lower than the item's: the item goes to the
    /// right of it.
    fn last_lower_sibling(&self, end: Place) -> Option<Number> {
        let last = end.0.min(self.order.sequence.len() as u32 - 1);
        for index in (self.from.0..=last).rev() {
            let chunk = self.order.chunk(index);
            let is_whole = index != self.from.0 && index != end.0;
            if is_whole && !self.may_have_siblings(index) {
                continue;
            }
            let lowest = chunk.lowest.get(&self.origin);
            if lowest.map_or(true, |&lowest| lowest >= self.client) {
                continue;
            }
            let found = chunk
                .entries
                .iter()
                .enumerate()
                .rev()
                .find(|(at, &number)| {
                    let place = (index, *at as u32);
                    (self.from..end).contains(&place)
                        && self.is_sibling(number)
                        && self.order.entries[number as usize].id.client < self.client
                });
            if let Some((_, &number)) = found {
                return Some(number);
            }
        }
        None
    }

    /// How far what goes with `sibling` reaches: each item behind it whose origin is not behind
    /// all that reaches so far.
    fn reach(&mut self, sibling: Number, end: Place) -> Number {
        let mut last = sibling;
        let (start, at) = self.order.place(sibling);
        let mut at = at + 1;
        for index in start..(end.0 + 1).min(self.order.sequence.len() as u32) {
            if index == start || index == end.0 {
                while let Some(&number) = self.order.chunk(index).entries.get(at as usize) {
                    if (index, at) >= end {
                        return last;
                    }
                    if !self.is_sibling(number) && self.reaches(last, number) {
                        last = number;
                    }
                    at += 1;
                }
                at = 0;
                continue;
            }
            // The search passes the whole chunk.
            let Some(Origin::Before(_, source)) = self.first_other(index) else {
                continue;
            };
            if self.order.place(source) > self.order.place(last) {
                continue;
            }
            if !self.may_have_siblings(index) {
                last = *self.order.chunk(index).entries.last().unwrap_or(&last);
                continue;
            }
            let chunk = self.order.sequence[index as usize];
            self.order.sum_up_ends(chunk, self.blocks);
            let chunk = &self.order.chunks[chunk as usize];
            let ends = chunk.ends.as_ref().and_then(|ends| ends.get(&self.origin));
            let count = ends.map_or(chunk.entries.len(), |&at| at as usize);
            last = chunk.entries[count - 1];
        }
        last
    }

    fn reaches(&mut self, last: Number, number: Number) -> bool {
        match self.order.origin(number, self.blocks) {
            Origin::Before(_, source) => self.order.place(source) <= self.order.place(last),
            _ => false,
        }
    }
}
