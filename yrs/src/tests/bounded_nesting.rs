//! The bound on nested types ([Options::max_nesting]).

use crate::updates::decoder::Decode;
use crate::{
    ClientID, Doc, Map, MapPrelim, OffsetKind, Options, Out, ReadTxn, StateVector, Transact,
    Update, ID,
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
