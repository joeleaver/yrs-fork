//! The nesting limit on decoded `Any` values ([MAX_NESTING_DEPTH]).
//!
//! Decoding, encoding, comparing and dropping an `Any` recurse once per level of nested arrays and
//! maps, and a level costs a peer two bytes, so an update of about 1.2 KB used to overflow a 1 MiB
//! stack in a debug build while it was being decoded. Every decoder reads values through
//! `Any::decode` (v1 and v2 alike, and v2's JSON content too), which now refuses more than
//! [MAX_NESTING_DEPTH] levels; v1's JSON content goes through `Any::from_json`, which refuses them
//! before parsing.

use crate::any::MAX_NESTING_DEPTH;
use crate::encoding::read::{Cursor, Error, MalformedKind};
use crate::encoding::write::Write;
use crate::updates::decoder::{Decode, Decoder, DecoderV1};
use crate::{Any, Doc, Map, Out, ReadTxn, StateVector, Transact, Update};
use std::collections::HashMap;
use std::sync::Arc;

/// A 1 MiB stack: a browser's wasm stack and a Windows main thread.
const STACK: usize = 1 << 20;

/// Levels in about 1.2 KB of update: overflowed [STACK] while decoding, in a debug build.
const SMALL_UPDATE: usize = 600;

/// Levels that overflowed [STACK] in any build.
const HUGE: usize = 100_000;

/// A string `Any` that marks where nested bytes are spliced into an encoded update.
const MARK: &str = "nested-any-goes-here";

fn on_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

/// The encoding of `levels` arrays nested in each other, the innermost holding `null`, built as
/// bytes so that no deep `Any` exists before it is decoded. `maps` alternates maps in.
fn nested_bytes(levels: usize, maps: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(levels * 4 + 1);
    for i in 0..levels {
        if maps && i % 2 == 1 {
            // Map of one entry, key "k".
            out.extend_from_slice(&[118, 1, 1, b'k']);
        } else {
            // Array of one element.
            out.extend_from_slice(&[117, 1]);
        }
    }
    out.push(126);
    out
}

/// The same value as [nested_bytes], built in memory.
fn nested_any(levels: usize, maps: bool) -> Any {
    let mut any = Any::Null;
    for i in (0..levels).rev() {
        any = if maps && i % 2 == 1 {
            Any::Map(Arc::new(HashMap::from([("k".to_string(), any)])))
        } else {
            Any::Array(Arc::from(vec![any]))
        };
    }
    any
}

fn decode(bytes: &[u8]) -> Result<Any, Error> {
    Any::decode(&mut Cursor::new(bytes))
}

fn assert_too_deep<T: std::fmt::Debug>(r: Result<T, Error>, what: &str) {
    match r {
        Err(Error::Malformed(MalformedKind::NestingTooDeep)) => {}
        other => panic!("{}: expected NestingTooDeep, got {:?}", what, other),
    }
}

/// An update whose only item is the map entry `root["key"]` holding [nested_bytes].
fn update_with(levels: usize, maps: bool, v2: bool) -> Vec<u8> {
    let doc = Doc::new();
    let root = doc.get_or_insert_map("root");
    root.insert(&mut doc.transact_mut(), "key", Any::from(MARK));
    let txn = doc.transact();
    let encoded = if v2 {
        txn.encode_state_as_update_v2(&StateVector::default())
    } else {
        txn.encode_state_as_update_v1(&StateVector::default())
    };
    let mut marker = vec![119, MARK.len() as u8];
    marker.extend_from_slice(MARK.as_bytes());
    let at = encoded
        .windows(marker.len())
        .position(|w| w == marker)
        .expect("the marker string is in the update");
    let mut out = encoded[..at].to_vec();
    out.extend_from_slice(&nested_bytes(levels, maps));
    out.extend_from_slice(&encoded[at + marker.len()..]);
    out
}

fn decode_update(bytes: &[u8], v2: bool) -> Result<Update, Error> {
    if v2 {
        Update::decode_v2(bytes)
    } else {
        Update::decode_v1(bytes)
    }
}

#[test]
fn the_limit_is_256_levels() {
    assert_eq!(MAX_NESTING_DEPTH, 256);
}

#[test]
fn any_at_the_limit_decodes_and_one_level_more_does_not() {
    on_small_stack(|| {
        for maps in [false, true] {
            let bytes = nested_bytes(MAX_NESTING_DEPTH, maps);
            let any = decode(&bytes).unwrap();
            assert_eq!(any, nested_any(MAX_NESTING_DEPTH, maps));
            // Encoding is unchanged: the value encodes back to the same bytes.
            let mut again = Vec::new();
            any.encode(&mut again);
            assert_eq!(again, bytes);

            assert_too_deep(decode(&nested_bytes(MAX_NESTING_DEPTH + 1, maps)), "257");
        }
    });
}

#[test]
fn the_limit_counts_depth_not_size() {
    // 256 levels deep, with a second 255-level branch beside the deepest: still within the limit.
    let deep = nested_any(MAX_NESTING_DEPTH - 1, true);
    let wide = Any::Array(Arc::from(vec![deep.clone(), deep, Any::from(1.0)]));
    let mut bytes = Vec::new();
    wide.encode(&mut bytes);
    assert_eq!(decode(&bytes).unwrap(), wide);
}

#[test]
fn far_past_the_limit_is_an_error_not_an_overflow() {
    on_small_stack(|| {
        assert_too_deep(decode(&nested_bytes(HUGE, false)), "huge");
        assert_too_deep(decode(&nested_bytes(HUGE, true)), "huge, with maps");
    });
}

#[test]
fn updates_at_the_limit_apply_and_one_level_more_do_not_decode() {
    on_small_stack(|| {
        for v2 in [false, true] {
            let bytes = update_with(MAX_NESTING_DEPTH, true, v2);
            let doc = Doc::new();
            let root = doc.get_or_insert_map("root");
            doc.transact_mut()
                .apply_update(decode_update(&bytes, v2).unwrap())
                .unwrap();
            let txn = doc.transact();
            let Some(Out::Any(value)) = root.get(&txn, "key") else {
                panic!("root[\"key\"] is not a value")
            };
            assert_eq!(value, nested_any(MAX_NESTING_DEPTH, true));
            // A full-state sync re-encodes the value as it was sent.
            let again = if v2 {
                txn.encode_state_as_update_v2(&StateVector::default())
            } else {
                txn.encode_state_as_update_v1(&StateVector::default())
            };
            assert_eq!(again, bytes, "v2: {v2}");
            drop(txn);

            let over = update_with(MAX_NESTING_DEPTH + 1, true, v2);
            assert_too_deep(decode_update(&over, v2), "257 levels");
        }
    });
}

/// The issue's case: about 1.2 KB of v1 update, and one far bigger, are refused on a small
/// stack before anything is integrated.
#[test]
fn a_small_hostile_update_is_refused_on_a_small_stack() {
    on_small_stack(|| {
        for v2 in [false, true] {
            let small = update_with(SMALL_UPDATE, false, v2);
            assert!(small.len() < 1300, "{} bytes", small.len());
            assert_too_deep(decode_update(&small, v2), "small update");
            assert_too_deep(
                decode_update(&update_with(HUGE, true, v2), v2),
                "huge update",
            );
        }
    });
}

/// v1 writes embed and format content as JSON, read back with `Any::from_json`.
#[test]
fn json_nesting_is_bounded_before_parsing() {
    on_small_stack(|| {
        let deep = |levels: usize| "[".repeat(levels) + &"]".repeat(levels);
        assert_too_deep(Any::from_json(&deep(MAX_NESTING_DEPTH + 1)), "257");
        assert_too_deep(Any::from_json(&deep(HUGE)), "huge");
        let objects = "{\"k\":".repeat(HUGE) + "null" + &"}".repeat(HUGE);
        assert_too_deep(Any::from_json(&objects), "huge objects");
        // Within the limit, serde_json's own limit (128 levels unless built without one) decides.
        assert!(Any::from_json(&deep(100)).is_ok());
    });
}

/// Brackets inside JSON strings, escaped quotes included, are text, not nesting.
#[test]
fn json_brackets_in_strings_are_not_nesting() {
    let text = "[".repeat(MAX_NESTING_DEPTH * 2);
    let src = format!("{{\"a\\\"[\":\"{text}\\\\\",\"b\":[1]}}");
    let any = Any::from_json(&src).unwrap();
    let Any::Map(map) = any else {
        panic!("not a map: {:?}", any)
    };
    assert_eq!(map["a\"["], Any::from(format!("{text}\\")));
    assert_eq!(map["b"], Any::Array(Arc::from(vec![Any::from(1.0)])));
}

/// v1 reads embed and format content through `read_json`; a deep one is refused, not overflowed.
#[test]
fn a_deep_v1_json_value_is_refused() {
    on_small_stack(|| {
        let json = "[".repeat(HUGE) + &"]".repeat(HUGE);
        let mut bytes = Vec::new();
        bytes.write_string(&json);
        assert_too_deep(DecoderV1::from(bytes.as_slice()).read_json(), "v1 JSON");
    });
}
