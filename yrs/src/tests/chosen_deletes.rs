//! What rinch parts an update with (rinch #3964): [TransactionMut::apply_update_with],
//! [ReadTxn::live_map_entries], [ReadTxn::live_formats] and [DecoderV1::position].

use crate::encoding::read::Read;
use crate::updates::decoder::{Decode, DecoderV1};
use crate::{
    Any, Array, Doc, IdSet, LiveMapEntry, Map, MapPrelim, MapRef, Out, ReadTxn, StateVector, Text,
    Transact, TransactionMut, Update,
};

/// `list: [{type: "p", attrs: {id: 1}}]`, and the map in it.
fn block() -> (Doc, MapRef) {
    let doc = Doc::with_client_id(1);
    let list = doc.get_or_insert_array("list");
    let block = {
        let mut txn = doc.transact_mut();
        let block = list.push_back(&mut txn, MapPrelim::default());
        block.insert(&mut txn, "type", "p");
        let attrs = block.insert(&mut txn, "attrs", MapPrelim::default());
        attrs.insert(&mut txn, "id", 1);
        block
    };
    (doc, block)
}

fn all_of(doc: &Doc) -> Update {
    let bytes = doc.transact().encode_diff_v1(&StateVector::default());
    Update::decode_v1(&bytes).unwrap()
}

fn copy_of(doc: &Doc) -> Doc {
    let copy = Doc::with_client_id(9);
    copy.transact_mut().apply_update(all_of(doc)).unwrap();
    copy
}

fn block_in(doc: &Doc) -> MapRef {
    let list = doc.get_or_insert_array("list");
    let Some(Out::YMap(block)) = list.get(&doc.transact(), 0) else {
        panic!("no map");
    };
    block
}

fn keys(entries: &[LiveMapEntry]) -> Vec<(&str, Option<&str>)> {
    let mut keys: Vec<_> = entries
        .iter()
        .map(|e| (&*e.key, e.map_key.as_deref()))
        .collect();
    keys.sort();
    keys
}

/// Takes the current value of `type` out of the deletions.
fn spare_type(txn: &TransactionMut, ids: &mut IdSet) {
    for entry in txn.live_map_entries(ids) {
        if &*entry.key == "type" {
            ids.remove_range(&entry.block);
        }
    }
}

#[test]
fn a_deletion_that_is_taken_out_is_not_made_nor_pending() {
    let (doc, block) = block();
    let copy = copy_of(&doc);
    block.remove(&mut doc.transact_mut(), "type");
    block.remove(&mut doc.transact_mut(), "attrs");
    copy.transact_mut()
        .apply_update_with(all_of(&doc), spare_type)
        .unwrap();
    let there = block_in(&copy);
    let txn = copy.transact();
    assert_eq!(there.get(&txn, "type"), Some(Out::Any(Any::from("p"))));
    assert_eq!(there.get(&txn, "attrs"), None);
    assert!(!txn.has_missing_updates());
}

/// The new value is in when the deletions are offered, and has deleted the old one.
#[test]
fn a_value_that_was_replaced_is_not_live() {
    let (doc, block) = block();
    let copy = copy_of(&doc);
    block.insert(&mut doc.transact_mut(), "type", "h");
    copy.transact_mut()
        .apply_update_with(all_of(&doc), |txn, ids| {
            assert!(!ids.is_empty());
            assert_eq!(txn.live_map_entries(ids), vec![]);
        })
        .unwrap();
    let there = block_in(&copy);
    let value = there.get(&copy.transact(), "type");
    assert_eq!(value, Some(Out::Any(Any::from("h"))));
}

#[test]
fn live_entries_are_named_with_the_key_of_their_map() {
    let (doc, block) = block();
    let everything = all_of(&doc).insertions(true);
    // The block is among the ids, so what is in it goes with it.
    assert_eq!(doc.transact().live_map_entries(&everything), vec![]);
    let mut ids = everything;
    ids.remove_range(&crate::block::BlockRange::new(
        crate::ID::new(crate::ClientID::new(1), 0),
        1,
    ));
    let entries = doc.transact().live_map_entries(&ids);
    assert_eq!(keys(&entries), [("attrs", None), ("type", None)]);
    // And without the attributes' map.
    let attrs = entries.iter().find(|e| &*e.key == "attrs").unwrap();
    ids.remove_range(&attrs.block);
    let entries = doc.transact().live_map_entries(&ids);
    assert_eq!(keys(&entries), [("id", Some("attrs")), ("type", None)]);
    block.remove(&mut doc.transact_mut(), "attrs");
    let entries = doc.transact().live_map_entries(&ids);
    assert_eq!(keys(&entries), [("type", None)]);
}

#[test]
fn a_decoder_says_how_far_it_read() {
    let mut decoder = DecoderV1::from([1u8, 0x80, 0x01, 7].as_slice());
    assert_eq!(decoder.position(), 0);
    decoder.read_u8().unwrap();
    decoder.read_var::<u32>().unwrap();
    assert_eq!(decoder.position(), 3);
}

#[test]
fn a_marker_is_live_only_for_what_it_leaves_unformatted() {
    let doc = Doc::with_client_id(1);
    let text = doc.get_or_insert_text("text");
    let bold = |on: bool| crate::types::Attrs::from([("b".into(), Any::Bool(on))]);
    text.insert(&mut doc.transact_mut(), 0, "a\u{1F600}bc");
    let before = doc.transact().state_vector();
    // `bc`, after three units of UTF-16.
    text.format(&mut doc.transact_mut(), 5, 2, bold(true));
    let markers = Update::decode_v1(&doc.transact().encode_diff_v1(&before)).unwrap();
    let ids = markers.insertions(true);
    let id = |clock| crate::ID::new(crate::ClientID::new(1), clock);
    let live = |ids: &IdSet, key: &str, char| {
        let formats = doc.transact().live_formats(ids, key, char);
        formats.into_iter().map(|f| f.chars).collect::<Vec<_>>()
    };
    assert_eq!(live(&ids, "b", 'b'), [[id(3)]]);
    // Not only the first one after it.
    assert_eq!(live(&ids, "b", 'c'), [[id(4)]]);
    assert_eq!(live(&ids, "b", 'a'), Vec::<Vec<_>>::new());
    assert_eq!(live(&ids, "i", 'b'), Vec::<Vec<_>>::new());
    assert_eq!(doc.transact().format_at(&id(3), "b"), Some(Any::Bool(true)));

    // A character that goes too needs none.
    let mut more = ids.clone();
    more.insert(id(3), 1);
    assert_eq!(live(&more, "b", 'b'), Vec::<Vec<_>>::new());

    // Another marker takes over.
    text.format(&mut doc.transact_mut(), 5, 2, bold(false));
    assert_eq!(live(&ids, "b", 'b'), Vec::<Vec<_>>::new());
}

#[test]
fn a_value_that_was_replaced_is_known_as_one() {
    let doc = Doc::with_client_id(1);
    let (map, text) = (doc.get_or_insert_map("map"), doc.get_or_insert_text("text"));
    map.insert(&mut doc.transact_mut(), "key", 1);
    map.insert(&mut doc.transact_mut(), "key", 2);
    text.insert(&mut doc.transact_mut(), 0, "a");
    let value = |clock| {
        let id = crate::ID::new(crate::ClientID::new(1), clock);
        let value = doc.transact().map_value(&id)?;
        Some((value.is_last, value.is_deleted))
    };
    assert_eq!(value(0), Some((false, true)));
    assert_eq!(value(1), Some((true, false)));
    assert_eq!(value(2), None);
    assert_eq!(value(3), None);
    map.remove(&mut doc.transact_mut(), "key");
    assert_eq!(value(1), Some((true, true)));
}
