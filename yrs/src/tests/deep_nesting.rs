//! Deleting shared types nested very deep, on a small stack.
//!
//! A remote peer can nest shared types as deep as it likes, one level per transaction, so that
//! nothing on its side recurses. Deleting the outermost type deletes every item nested in it, and
//! garbage collection then collects them; both used to recurse once per level, about 1.3 KB of
//! stack a level in a debug build, so a few thousand levels overflowed a 1 MiB stack in the peer
//! that deleted and in every replica that integrated the delete. Both now keep a work list.

use crate::types::ToJson;
use crate::updates::decoder::Decode;
use crate::{
    Any, Array, ArrayPrelim, ArrayRef, ClientID, Doc, Map, MapPrelim, MapRef, Options, ReadTxn,
    StateVector, Transact, Update,
};

/// A 1 MiB stack: a browser's wasm stack and a Windows main thread.
const STACK: usize = 1 << 20;

/// Levels of nesting: far more than the recursion survived on [STACK].
const DEEP: usize = 5000;

fn on_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

fn doc(client_id: u64, skip_gc: bool) -> Doc {
    let mut options = Options::with_client_id(ClientID::new(client_id));
    options.skip_gc = skip_gc;
    Doc::with_options(options)
}

/// Nests `levels` shared types under the root array `content`, alternating a map and an array
/// so that both kinds of children are walked, one transaction a level. Each level also holds a
/// plain value beside the nested type, so a level has more than one item to delete.
fn nest(doc: &Doc, levels: usize) {
    let mut list: ArrayRef = doc.get_or_insert_array("content");
    for i in 0..levels {
        let mut txn = doc.transact_mut();
        let map: MapRef = list.insert(&mut txn, 0, MapPrelim::default());
        list.insert(&mut txn, 1, Any::from(i as f64));
        map.insert(&mut txn, "level", Any::from(i as f64));
        list = map.insert(&mut txn, "content", ArrayPrelim::default());
    }
}

fn sync(from: &Doc, to: &Doc) {
    let update = from
        .transact()
        .encode_state_as_update_v1(&to.transact().state_vector());
    to.transact_mut()
        .apply_update(Update::decode_v1(&update).unwrap())
        .unwrap();
}

/// A peer nests [DEEP] levels and a replica integrates them; then the peer deletes the outermost
/// level and the replica integrates the delete. Both survive on [STACK] and agree afterwards.
fn delete_deeply_nested(skip_gc: bool) {
    on_small_stack(move || {
        let peer = doc(1, skip_gc);
        let replica = doc(2, skip_gc);
        nest(&peer, DEEP);
        sync(&peer, &replica);
        let before = replica.transact().state_vector();

        let content = peer.get_or_insert_array("content");
        content.remove_range(&mut peer.transact_mut(), 0, 2);
        let delete = peer.transact().encode_state_as_update_v1(&before);
        replica
            .transact_mut()
            .apply_update(Update::decode_v1(&delete).unwrap())
            .unwrap();

        for d in [&peer, &replica] {
            let content = d.get_or_insert_array("content");
            assert_eq!(content.len(&d.transact()), 0);
            assert_eq!(
                content.to_json(&d.transact()),
                Any::Array(Vec::new().into())
            );
        }
        let sv = StateVector::default();
        assert_eq!(
            peer.transact().encode_state_as_update_v1(&sv),
            replica.transact().encode_state_as_update_v1(&sv)
        );
    });
}

#[test]
fn delete_of_deeply_nested_types_with_gc() {
    delete_deeply_nested(false);
}

#[test]
fn delete_of_deeply_nested_types_without_gc() {
    delete_deeply_nested(true);
}

/// An explicit [crate::TransactionMut::gc] of a deep tree deleted earlier with GC skipped.
#[test]
fn explicit_gc_of_deeply_nested_types() {
    on_small_stack(|| {
        let d = doc(1, true);
        nest(&d, DEEP);
        let content = d.get_or_insert_array("content");
        content.remove_range(&mut d.transact_mut(), 0, 2);
        let before = d
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        d.transact_mut().gc(None);
        let after = d
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        // Collected: the deleted items' content is gone.
        assert!(
            after.len() < before.len() / 4,
            "{} -> {}",
            before.len(),
            after.len()
        );
    });
}
