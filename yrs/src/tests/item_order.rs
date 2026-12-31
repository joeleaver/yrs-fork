//! Items that several clients put at any place of a list go where a search through the list says.
//! In the tests of this crate every search that asks [`crate::block::order`] is compared with
//! one that goes through the list.

use crate::block::{Item, ItemContent, ItemPtr, SplittableString};
use crate::types::TypePtr;
use crate::{Any, ClientID, Doc, OffsetKind, Options, Transact, ID};
use fastrand::Rng;

/// Puts items between any two units of what is there, or beside one, or none.
fn fill(seed: u64, items: usize) -> usize {
    let mut rng = Rng::with_seed(seed);
    let mut options = Options::with_client_id(ClientID::new(1));
    options.offset_kind = OffsetKind::Utf16;
    let doc = Doc::with_options(options);
    let root = doc.get_or_insert_text("list");
    let clients = rng.u64(1..6);
    let spread = rng.usize(1..40);
    let key = rng.bool().then(|| "key".into());
    let mut searches = 0;
    let mut txn = doc.transact_mut();
    let parent = crate::branch::BranchPtr::from(AsRef::<crate::branch::Branch>::as_ref(&root));
    let mut ids: Vec<ID> = Vec::new();
    for _ in 0..items {
        if rng.usize(0..200) == 0 {
            // the next one is in another transaction
            drop(txn);
            txn = doc.transact_mut();
        }
        let mut any = |ids: &[ID]| {
            let from = if rng.bool() {
                ids.len().saturating_sub(spread)
            } else {
                0
            };
            (rng.usize(0..4) > 0 && !ids.is_empty()).then(|| ids[rng.usize(from..ids.len())])
        };
        let (origin, right_origin) = (any(&ids), any(&ids));
        let store = txn.store_mut();
        let left = origin.and_then(|id| store.blocks.get_item_clean_end(&id));
        let left = left.map(|slice| store.materialize(slice));
        let right = right_origin.and_then(|id| store.blocks.get_item_clean_start(&id));
        let right: Option<ItemPtr> = right.map(|slice| store.materialize(slice));
        let client = ClientID::new(rng.u64(0..clients) + 2);
        let id = ID::new(client, store.blocks.get_clock(&client));
        let content = match rng.usize(0..3) {
            0 => ItemContent::Embed(Any::from(1)),
            1 => ItemContent::Deleted(rng.u32(1..4)),
            _ => ItemContent::String(SplittableString::from("abcde")),
        };
        let parent = TypePtr::Branch(parent);
        let item = Item::new(
            id,
            left,
            origin,
            right,
            right_origin,
            parent,
            key.clone(),
            content,
        );
        let item = item.unwrap();
        ids.extend((0..item.len).map(|unit| ID::new(client, id.clock + unit)));
        txn.integrate_item(item, 0);
        searches += txn.conflicts.asked;
        txn.conflicts.asked = 0;
    }
    searches
}

#[test]
fn items_put_anywhere_go_where_a_search_says() {
    let searches: usize = (0..300).map(|seed| fill(seed, 150)).sum();
    assert!(searches > 10_000, "{}", searches);
}
