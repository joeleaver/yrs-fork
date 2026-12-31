//! The bound on nested types ([Options::max_nesting]), and content that a list is read
//! through whole.

use crate::updates::decoder::Decode;
use crate::{
    Any, Array, ClientID, Doc, GetString, Map, MapPrelim, OffsetKind, Options, Out, ReadTxn,
    StateVector, Text, Transact, Update, ID,
};

const BOUND: u32 = 4;

fn doc(client: u64, max_nesting: Option<u32>) -> Doc {
    Doc::with_options(Options {
        client_id: ClientID::new(client),
        offset_kind: OffsetKind::Utf16,
        max_nesting,
        ..Options::default()
    })
}

/// Nests `levels` maps in the root "m", one update each.
fn nested(levels: usize) -> (Doc, Vec<Vec<u8>>) {
    let d = doc(1, None);
    let mut map = d.get_or_insert_map("m");
    let mut updates = Vec::new();
    for _ in 0..levels {
        let mut txn = d.transact_mut();
        map = map.insert(&mut txn, "n", MapPrelim::default());
        updates.push(txn.encode_update_v1());
    }
    (d, updates)
}

fn depth(d: &Doc) -> u32 {
    let mut map = d.get_or_insert_map("m");
    let txn = d.transact();
    let mut depth = 0;
    while let Some(Out::YMap(inner)) = map.get(&txn, "n") {
        map = inner;
        depth += 1;
    }
    depth
}

fn apply(d: &Doc, update: &[u8]) {
    let update = Update::decode_v1(update).unwrap();
    d.transact_mut().apply_update(update).unwrap();
}

fn state(d: &Doc) -> Vec<u8> {
    let txn = d.transact();
    txn.encode_state_as_update_v1(&StateVector::default())
}

#[test]
fn types_nest_as_deep_as_the_bound_and_no_deeper() {
    for (levels, kept) in [(3, 3), (4, 4), (5, 4), (9, 4)] {
        let (all, _) = nested(levels);
        let d = doc(2, Some(BOUND));
        apply(&d, &state(&all));
        assert_eq!(depth(&d), kept);
        assert_eq!(d.transact().state_vector(), all.transact().state_vector());
        let unbounded = doc(3, None);
        apply(&unbounded, &state(&all));
        assert_eq!(depth(&unbounded) as usize, levels);
    }
}

/// What is dropped goes by the item alone, so replicas agree in whatever order it came.
#[test]
fn every_replica_drops_the_same() {
    let (all, updates) = nested(8);
    let (whole, forward, backward) = (doc(2, Some(4)), doc(3, Some(4)), doc(4, Some(4)));
    apply(&whole, &state(&all));
    updates.iter().for_each(|u| apply(&forward, u));
    updates.iter().rev().for_each(|u| apply(&backward, u));
    let kept = whole.transact().snapshot();
    for d in [&forward, &backward] {
        assert_eq!(depth(d), BOUND);
        assert!(!d.transact().has_missing_updates());
        assert_eq!(d.transact().snapshot(), kept);
    }
    // A replica without the bound learns of it as of any deletion.
    apply(&all, &state(&forward));
    assert_eq!(depth(&all), BOUND);
    assert_eq!(all.transact().snapshot(), kept);
}

#[test]
fn a_local_edit_keeps_to_the_bound() {
    let d = doc(1, Some(2));
    let root = d.get_or_insert_map("m");
    let mut txn = d.transact_mut();
    let one = root.insert(&mut txn, "n", MapPrelim::default());
    let two = one.insert(&mut txn, "n", MapPrelim::default());
    two.insert(&mut txn, "n", 1);
    assert_eq!(two.get(&txn, "n"), None);
    one.insert(&mut txn, "k", 1);
    assert_eq!(one.get(&txn, "k"), Some(Out::Any(1.into())));
}

/// A value in a type at the bound counts as one in a deleted type.
#[test]
fn a_value_past_the_bound_is_in_a_deleted_map() {
    let (all, _) = nested(5);
    let d = doc(2, Some(BOUND));
    apply(&d, &state(&all));
    let value = |clock| {
        let id = ID::new(ClientID::new(1), clock);
        d.transact().map_value(&id).unwrap()
    };
    assert!(!value(3).in_deleted && !value(3).is_deleted);
    assert!(value(4).in_deleted && value(4).is_deleted);
}

/// An array read through gives as many elements as it counts, whatever its text takes.
#[test]
fn text_in_an_array_is_read_to_its_end() {
    for kind in [OffsetKind::Utf16, OffsetKind::Bytes] {
        for text in ["ab", "é", "😀", "a😀é"] {
            let source = doc(1, None);
            let root = source.get_or_insert_text("list");
            root.insert(&mut source.transact_mut(), 0, text);
            let d = Doc::with_options(Options {
                offset_kind: kind,
                ..Options::default()
            });
            let list = d.get_or_insert_array("list");
            apply(&d, &state(&source));
            let txn = d.transact();
            let read: Vec<Out> = list.iter(&txn).take(100).collect();
            let units = match kind {
                OffsetKind::Utf16 => text.encode_utf16().count(),
                OffsetKind::Bytes => text.len(),
            };
            assert_eq!(read.len(), units, "{text}");
            let joined: String = read.into_iter().map(|v| v.to_string(&txn)).collect();
            assert_eq!(joined, text);
        }
    }
}

/// Numbers an update cannot mean are an error.
#[test]
fn an_update_out_of_range_is_refused() {
    // One client with one block: its length and count come first, then the client, the clock
    // and a collected range.
    let block = |client: &[u8], clock: &[u8], len: &[u8]| {
        let mut update = vec![1, 1];
        update.extend(client);
        update.extend(clock);
        update.push(0);
        update.extend(len);
        update.push(0);
        update
    };
    let last = [0xff, 0xff, 0xff, 0xff, 0x0f];
    assert!(Update::decode_v1(&block(&[1], &[0], &last)).is_ok());
    assert!(Update::decode_v1(&block(&[1], &[1], &last)).is_err());
    assert!(Update::decode_v1(&block(&[0xff; 9], &[0], &[1])).is_err());
    // A deleted range past the last clock.
    let mut deletes = vec![0, 1, 1, 1];
    deletes.extend(last);
    deletes.push(1);
    assert!(Update::decode_v1(&deletes).is_err());
    // Two stretches of one client: the second has to go on where the first ends.
    let twice = |clock| [2, 1, 1, 0, 0, 3, 1, 1, clock, 0, 1, 0];
    assert!(Update::decode_v1(&twice(3)).is_ok());
    assert!(Update::decode_v1(&twice(1)).is_err());
}

/// An item stands in one sequence, its left neighbor's, whatever else the update names.
#[test]
fn an_item_goes_where_its_left_neighbor_is() {
    // Client 1: 1 under the key "k" of the root "m", "a" in the root "t".
    let start = [
        1, 2, 1, 0, 0x28, 1, 1, b'm', 1, b'k', 1, 125, 1, 4, 1, 1, b't', 1, b'a', 0,
    ];
    // Client 1 again, its text two longer and in the root "m".
    let longer = [1, 1, 1, 1, 4, 1, 1, b'm', 3, b'a', b'b', b'c', 0];
    // Client 2: a text between the two.
    let between = [1, 1, 2, 0, 0xc4, 1, 1, 1, 0, 1, b'z', 0];
    for update in [&longer[..], &between[..]] {
        let d = doc(9, None);
        let text = d.get_or_insert_text("t");
        let map = d.get_or_insert_map("m");
        apply(&d, &start);
        apply(&d, update);
        let mut txn = d.transact_mut();
        assert_eq!(map.get(&txn, "k"), Some(Out::Any(1.into())));
        assert_eq!(map.len(&txn), 1);
        assert_eq!(text.get_string(&txn).len() as u32, text.len(&txn));
        let len = text.len(&txn);
        text.remove_range(&mut txn, 0, len);
        assert_eq!(text.get_string(&txn), "");
    }
}

/// Of a map entry's several values, the ones cut off by an update go with the map too.
#[test]
fn every_value_of_an_entry_is_deleted_with_its_map() {
    // Client 1: a map in the root array "a", with 1, 2, 3 under its key "k".
    let start = [
        1, 2, 1, 0, 7, 1, 1, b'a', 1, 0x28, 0, 1, 0, 1, b'k', 3, 125, 1, 125, 2, 125, 3, 0,
    ];
    // Client 2: another value after the first of them.
    let update = [1, 1, 2, 0, 0x88, 1, 1, 1, 125, 9, 0];
    let d = doc(9, None);
    let list = d.get_or_insert_array("a");
    apply(&d, &start);
    apply(&d, &update);
    list.remove(&mut d.transact_mut(), 0);
    let copy = doc(10, None);
    apply(&copy, &state(&d));
    for d in [&d, &copy] {
        for (client, len) in [(1, 4), (2, 1)] {
            let ids = d.transact().snapshot().delete_set;
            let range = ids.get(&ClientID::new(client)).unwrap();
            assert!(
                (0..len).all(|clock| range.contains_clock(clock)),
                "{client}"
            );
        }
    }
}
