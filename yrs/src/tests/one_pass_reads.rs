//! Joined blocks, client ids, and the readers that answer for many places at once.

use crate::types::text::YChange;
use crate::types::{Attrs, Delta};
use crate::updates::decoder::Decode;
use crate::{
    Any, ClientID, Differences, Doc, GetString, IdSet, Observable, OffsetKind, Options, ReadTxn, StateVector,
    Text, TextRef, Transact, Update, ID,
};
use std::sync::{Arc, Mutex};

fn doc(client: u64) -> (Doc, TextRef) {
    let doc = Doc::with_options(Options {
        client_id: ClientID::new(client),
        offset_kind: OffsetKind::Utf16,
        ..Options::default()
    });
    let text = doc.get_or_insert_text("t");
    (doc, text)
}

fn state(doc: &Doc) -> Vec<u8> {
    let txn = doc.transact();
    txn.encode_state_as_update_v1(&StateVector::default())
}

fn apply(doc: &Doc, update: &[u8]) {
    let update = Update::decode_v1(update).unwrap();
    doc.transact_mut().apply_update(update).unwrap();
}

fn bold(value: impl Into<Any>) -> Attrs {
    Attrs::from([(Arc::from("b"), value.into())])
}

/// Text typed one letter at a time is encoded as when it is typed at once, whether the letters
/// arrive one by one or together.
#[test]
fn typed_letters_are_joined() {
    let letters = "a letter 😀 at a time";
    let (at_once, text) = doc(1);
    text.insert(&mut at_once.transact_mut(), 0, letters);
    let (typed, text) = doc(1);
    let (one_by_one, _) = doc(2);
    for letter in letters.chars() {
        let mut txn = typed.transact_mut();
        let end = text.len(&txn);
        text.insert(&mut txn, end, &letter.to_string());
        apply(&one_by_one, &txn.encode_update_v1());
    }
    let (together, _) = doc(3);
    apply(&together, &state(&typed));
    for doc in [&typed, &one_by_one, &together] {
        assert_eq!(state(doc), state(&at_once));
    }
}

#[test]
fn an_update_is_compared_with_what_a_document_has() {
    let (ours, text) = doc(1);
    text.insert(&mut ours.transact_mut(), 0, "same");
    let (theirs, text) = doc(1);
    text.insert(&mut theirs.transact_mut(), 0, "same and more");
    let (others, text) = doc(1);
    text.insert(&mut others.transact_mut(), 0, "other");
    let compared = |doc: &Doc| {
        let update = Update::decode_v1(&state(doc)).unwrap();
        update.differences(&ours.transact())
    };
    assert_eq!(compared(&ours), Differences::default());
    assert_eq!(compared(&theirs), Differences::default());
    assert_eq!(compared(&others).other, Some(ID::new(ClientID::new(1), 0)));
    // half of the text is gone in one of them
    let (deleted, text) = doc(2);
    apply(&deleted, &state(&ours));
    text.remove_range(&mut deleted.transact_mut(), 1, 2);
    let mut gone = IdSet::new();
    gone.insert(ID::new(ClientID::new(1), 1), 2);
    let found = compared(&deleted);
    assert_eq!((found.other, &found.gone), (None, &gone));
    let mut update = Update::new();
    update.delete(found.gone);
    ours.transact_mut().apply_update(update).unwrap();
    assert_eq!(state(&ours), state(&deleted));
}

#[test]
fn a_document_goes_on_under_another_id() {
    let (d, text) = doc(1);
    text.insert(&mut d.transact_mut(), 0, "ab");
    d.transact_mut().set_client_id(ClientID::new(5));
    text.insert(&mut d.transact_mut(), 2, "c");
    assert_eq!(d.client_id(), ClientID::new(5));
    let seen = d.transact().state_vector();
    assert_eq!(
        (seen.get(&ClientID::new(1)), seen.get(&ClientID::new(5))),
        (2, 1)
    );
    let (copy, text) = doc(2);
    apply(&copy, &state(&d));
    assert_eq!(text.get_string(&copy.transact()), "abc");
}

#[test]
fn places_are_found_together() {
    let (d, text) = doc(1);
    let mut txn = d.transact_mut();
    text.insert(&mut txn, 0, "a😀bc");
    text.insert_with_attributes(&mut txn, 1, "x", bold(true));
    let one = |at| text.ids_at(&txn, &[at]).pop().unwrap();
    let all: Vec<_> = (0..8).map(one).collect();
    assert_eq!(text.ids_at(&txn, &[0, 1, 2, 3, 4, 5, 6, 7]), all);
    assert_eq!(all[0], Some(ID::new(ClientID::new(1), 0)));
    assert_eq!(all[4], Some(ID::new(ClientID::new(1), 3)));
    assert_eq!(&all[6..], &[None, None]);
    let ids: Vec<ID> = all.into_iter().flatten().collect();
    let has = txn.formats_at(&ids, "b");
    let is_x: Vec<bool> = has.iter().map(|value| value.is_some()).collect();
    assert_eq!(is_x, [false, true, false, false, false, false]);
    assert!(txn.live_formats(&IdSet::new(), "b", 'x').is_empty());
}

#[test]
fn a_diff_keeps_to_its_limit() {
    let (d, text) = doc(1);
    let mut txn = d.transact_mut();
    text.insert(&mut txn, 0, "abc");
    text.format(&mut txn, 1, 1, bold(true));
    let diff = text.diff(&txn, YChange::identity);
    assert_eq!(diff.len(), 3);
    assert_eq!(text.diff_within(&txn, YChange::identity, |_| 1), Some(diff));
    assert_eq!(text.diff_within(&txn, YChange::identity, |_| 0), None);
}

#[test]
fn a_delta_can_leave_the_attributes_out() {
    let (d, text) = doc(1);
    text.insert(&mut d.transact_mut(), 0, "abcd");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let deltas = seen.clone();
    text.observe("delta", move |txn, e| {
        let whole = e.delta(txn).to_vec();
        *deltas.lock().unwrap() = vec![whole, e.delta_without_attributes(txn)];
    });
    text.format(&mut d.transact_mut(), 1, 2, bold(true));
    let expected = |attrs| {
        vec![
            Delta::Retain(1, None),
            Delta::Retain(2, Some(Box::new(attrs))),
        ]
    };
    let seen = seen.lock().unwrap();
    assert_eq!(seen[..], [expected(bold(true)), expected(Attrs::new())]);
}
