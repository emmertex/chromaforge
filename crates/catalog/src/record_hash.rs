//! The canonical encoding behind [`crate::record::fp`]: a record is reduced to one 128-bit value that depends on what
//! the record says and on nothing else about how it is held in memory or written.
//!
//! The value is built from any `serde::Serialize` value, bottom up. Each node is hashed with **SipHash-1-3, 128-bit
//! output** (the `siphasher` crate's `sip128::SipHasher13`, which the catalog already depends on; fixed keys; its output
//! is defined by the algorithm, so it is the same in every build, on every platform and across restarts). A node is
//! one of:
//!
//! | node | hashed bytes |
//! |---|---|
//! | `bool` | tag `B`, one byte |
//! | an integer of any width | tag `I`, the value as 16 little-endian bytes (`i128`); tag `U` and a `u128` only above `i128::MAX` |
//! | `f32`, `f64` | tag `F`, the bits of the `f64` as 8 little-endian bytes; `-0.0` is `0.0`, and every NaN is one NaN |
//! | `str`, `char` | tag `S`, the UTF-8 bytes |
//! | bytes | tag `Y`, the bytes |
//! | `None`, `()` | tag `N` |
//! | `Some(x)` | the node of `x` (a field that becomes optional keeps its value) |
//! | a unit variant | tag `v`, the name |
//! | a variant that holds something | tag `w`, the node of the name, the node of what it holds |
//! | a sequence, tuple | tag `Q`, the nodes of the elements **in order** |
//! | a map | tag `M`, one value per entry (tag `e`, key node, value node), **sorted** |
//! | a struct | tag `T`, one value per field that is not empty (tag `f`, node of the name, node of the value), **sorted** |
//!
//! So the order the fields of a struct are declared in, or the order a map is walked in, is not in the value, and a
//! change of an integer's width is not either. What is in it, and so changes it: a field's **name** (a rename), the type
//! family of a value (a number that becomes text), and a value.
//!
//! **A field that is empty is left out of the struct's value**: `None`, `()`, `false`, `0`, `0.0`, an empty string, an
//! empty sequence, an empty map, a struct that has nothing left in it. This is what keeps the value of a record stable
//! when a later version adds a field: with the field's empty value, the old record and the new one are the same record.
//! A field that is added with a default that is *not* empty (`1.0`, a variant) gives every old record a different value:
//! give such a field `#[serde(skip_serializing_if = ...)]` for its default, or keep it out of the compared fields. Only
//! fields are left out when empty: an element of a sequence and an entry of a map count whatever they hold, and
//! `Some(0)` is not empty.
//!
//! The encoding is not meant to be read back: it is a digest of the record's content.

use std::hash::Hasher as _;

use serde::ser::{self, Serialize};
use siphasher::sip128::{Hasher128 as _, SipHasher13};

const KEY0: u64 = 0x7265_636f_7264_6670; // "recordfp"
const KEY1: u64 = 0x0000_0000_0000_0001; // the number of this encoding: another number is another hash of every record

/// A node of the encoding: its hash, and whether it is empty (left out of a struct that holds it).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Node {
    pub h: u128,
    empty: bool,
}

impl Node {
    /// The 64 bits the stored value keeps: the two halves of the 128-bit hash folded together.
    pub fn fold(self) -> u64 {
        (self.h as u64) ^ ((self.h >> 64) as u64)
    }
}

/// A value that could not be reduced (a `Serialize` that reports an error).
#[derive(Debug)]
pub(crate) struct CanonError(String);

impl std::fmt::Display for CanonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CanonError {}

impl ser::Error for CanonError {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        CanonError(msg.to_string())
    }
}

fn hasher(tag: u8) -> SipHasher13 {
    let mut h = SipHasher13::new_with_keys(KEY0, KEY1);
    h.write(&[tag]);
    h
}

fn leaf(tag: u8, bytes: &[u8], empty: bool) -> Node {
    let mut h = hasher(tag);
    h.write(bytes);
    Node { h: h.finish128().as_u128(), empty }
}

fn of_nodes(tag: u8, nodes: &[u128]) -> u128 {
    let mut h = hasher(tag);
    for n in nodes {
        h.write(&n.to_le_bytes());
    }
    h.finish128().as_u128()
}

fn name(s: &str) -> u128 {
    leaf(b'S', s.as_bytes(), false).h
}

fn int(v: i128) -> Node {
    leaf(b'I', &v.to_le_bytes(), v == 0)
}

fn float(v: f64) -> Node {
    // equal numbers hash equal: `-0.0 == 0.0`, and a NaN has many bit patterns
    let bits = if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else if v == 0.0 {
        0
    } else {
        v.to_bits()
    };
    leaf(b'F', &bits.to_le_bytes(), v == 0.0)
}

fn variant(variant: &str, inner: Node) -> Node {
    Node { h: of_nodes(b'w', &[name(variant), inner.h]), empty: false }
}

/// Reduces `value` to its node.
pub(crate) fn node<T: Serialize + ?Sized>(value: &T) -> Result<Node, CanonError> {
    value.serialize(Canon)
}

pub(crate) struct Canon;

pub(crate) struct Items(Vec<u128>);

impl Items {
    fn push<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), CanonError> {
        self.0.push(node(v)?.h);
        Ok(())
    }

    fn done(self) -> Node {
        Node { h: of_nodes(b'Q', &self.0), empty: self.0.is_empty() }
    }
}

pub(crate) struct VariantItems(&'static str, Items);

pub(crate) struct Entries {
    entries: Vec<u128>,
    key: Option<u128>,
}

impl Entries {
    fn done(mut self) -> Node {
        self.entries.sort_unstable();
        Node { h: of_nodes(b'M', &self.entries), empty: self.entries.is_empty() }
    }
}

pub(crate) struct Fields(Vec<u128>);

impl Fields {
    fn field<T: Serialize + ?Sized>(&mut self, key: &str, v: &T) -> Result<(), CanonError> {
        let n = node(v)?;
        if !n.empty {
            self.0.push(of_nodes(b'f', &[name(key), n.h]));
        }
        Ok(())
    }

    fn done(mut self) -> Node {
        self.0.sort_unstable();
        Node { h: of_nodes(b'T', &self.0), empty: self.0.is_empty() }
    }
}

pub(crate) struct VariantFields(&'static str, Fields);

impl ser::Serializer for Canon {
    type Ok = Node;
    type Error = CanonError;
    type SerializeSeq = Items;
    type SerializeTuple = Items;
    type SerializeTupleStruct = Items;
    type SerializeTupleVariant = VariantItems;
    type SerializeMap = Entries;
    type SerializeStruct = Fields;
    type SerializeStructVariant = VariantFields;

    fn serialize_bool(self, v: bool) -> Result<Node, CanonError> {
        Ok(leaf(b'B', &[u8::from(v)], !v))
    }
    fn serialize_i8(self, v: i8) -> Result<Node, CanonError> {
        Ok(int(i128::from(v)))
    }
    fn serialize_i16(self, v: i16) -> Result<Node, CanonError> {
        Ok(int(i128::from(v)))
    }
    fn serialize_i32(self, v: i32) -> Result<Node, CanonError> {
        Ok(int(i128::from(v)))
    }
    fn serialize_i64(self, v: i64) -> Result<Node, CanonError> {
        Ok(int(i128::from(v)))
    }
    fn serialize_i128(self, v: i128) -> Result<Node, CanonError> {
        Ok(int(v))
    }
    fn serialize_u8(self, v: u8) -> Result<Node, CanonError> {
        Ok(int(i128::from(v)))
    }
    fn serialize_u16(self, v: u16) -> Result<Node, CanonError> {
        Ok(int(i128::from(v)))
    }
    fn serialize_u32(self, v: u32) -> Result<Node, CanonError> {
        Ok(int(i128::from(v)))
    }
    fn serialize_u64(self, v: u64) -> Result<Node, CanonError> {
        Ok(int(i128::from(v)))
    }
    fn serialize_u128(self, v: u128) -> Result<Node, CanonError> {
        Ok(match i128::try_from(v) {
            Ok(v) => int(v),
            Err(_) => leaf(b'U', &v.to_le_bytes(), false),
        })
    }
    fn serialize_f32(self, v: f32) -> Result<Node, CanonError> {
        Ok(float(f64::from(v)))
    }
    fn serialize_f64(self, v: f64) -> Result<Node, CanonError> {
        Ok(float(v))
    }
    fn serialize_char(self, v: char) -> Result<Node, CanonError> {
        let mut buf = [0u8; 4];
        Ok(leaf(b'S', v.encode_utf8(&mut buf).as_bytes(), false))
    }
    fn serialize_str(self, v: &str) -> Result<Node, CanonError> {
        Ok(leaf(b'S', v.as_bytes(), v.is_empty()))
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Node, CanonError> {
        Ok(leaf(b'Y', v, v.is_empty()))
    }
    fn serialize_none(self) -> Result<Node, CanonError> {
        Ok(leaf(b'N', &[], true))
    }
    fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<Node, CanonError> {
        // present, whatever it holds: `Some(0)` is not `None`
        Ok(Node { empty: false, ..node(v)? })
    }
    fn serialize_unit(self) -> Result<Node, CanonError> {
        Ok(leaf(b'N', &[], true))
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Node, CanonError> {
        Ok(leaf(b'N', &[], true))
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<Node, CanonError> {
        Ok(leaf(b'v', variant.as_bytes(), false))
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, v: &T) -> Result<Node, CanonError> {
        node(v)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(self, _: &'static str, _: u32, name: &'static str, v: &T) -> Result<Node, CanonError> {
        Ok(variant(name, node(v)?))
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<Items, CanonError> {
        // (the length is only a hint, and comes from the value: never trusted for an allocation)
        Ok(Items(Vec::with_capacity(len.unwrap_or(0).min(1024))))
    }
    fn serialize_tuple(self, len: usize) -> Result<Items, CanonError> {
        self.serialize_seq(Some(len))
    }
    fn serialize_tuple_struct(self, _: &'static str, len: usize) -> Result<Items, CanonError> {
        self.serialize_seq(Some(len))
    }
    fn serialize_tuple_variant(self, _: &'static str, _: u32, name: &'static str, len: usize) -> Result<VariantItems, CanonError> {
        Ok(VariantItems(name, self.serialize_seq(Some(len))?))
    }
    fn serialize_map(self, len: Option<usize>) -> Result<Entries, CanonError> {
        Ok(Entries { entries: Vec::with_capacity(len.unwrap_or(0).min(1024)), key: None })
    }
    fn serialize_struct(self, _: &'static str, len: usize) -> Result<Fields, CanonError> {
        Ok(Fields(Vec::with_capacity(len.min(1024))))
    }
    fn serialize_struct_variant(self, _: &'static str, _: u32, name: &'static str, len: usize) -> Result<VariantFields, CanonError> {
        Ok(VariantFields(name, self.serialize_struct("", len)?))
    }
}

impl ser::SerializeSeq for Items {
    type Ok = Node;
    type Error = CanonError;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), CanonError> {
        self.push(v)
    }
    fn end(self) -> Result<Node, CanonError> {
        Ok(self.done())
    }
}

impl ser::SerializeTuple for Items {
    type Ok = Node;
    type Error = CanonError;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), CanonError> {
        self.push(v)
    }
    fn end(self) -> Result<Node, CanonError> {
        Ok(self.done())
    }
}

impl ser::SerializeTupleStruct for Items {
    type Ok = Node;
    type Error = CanonError;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), CanonError> {
        self.push(v)
    }
    fn end(self) -> Result<Node, CanonError> {
        Ok(self.done())
    }
}

impl ser::SerializeTupleVariant for VariantItems {
    type Ok = Node;
    type Error = CanonError;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), CanonError> {
        self.1.push(v)
    }
    fn end(self) -> Result<Node, CanonError> {
        Ok(variant(self.0, self.1.done()))
    }
}

impl ser::SerializeMap for Entries {
    type Ok = Node;
    type Error = CanonError;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, k: &T) -> Result<(), CanonError> {
        self.key = Some(node(k)?.h);
        Ok(())
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), CanonError> {
        let key = self.key.take().ok_or_else(|| CanonError("a map value came before its key".into()))?;
        self.entries.push(of_nodes(b'e', &[key, node(v)?.h]));
        Ok(())
    }
    fn end(self) -> Result<Node, CanonError> {
        Ok(self.done())
    }
}

impl ser::SerializeStruct for Fields {
    type Ok = Node;
    type Error = CanonError;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, v: &T) -> Result<(), CanonError> {
        self.field(key, v)
    }
    fn end(self) -> Result<Node, CanonError> {
        Ok(self.done())
    }
}

impl ser::SerializeStructVariant for VariantFields {
    type Ok = Node;
    type Error = CanonError;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, v: &T) -> Result<(), CanonError> {
        self.1.field(key, v)
    }
    fn end(self) -> Result<Node, CanonError> {
        Ok(variant(self.0, self.1.done()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use serde::Serialize;

    use super::*;

    fn h<T: Serialize>(v: &T) -> u64 {
        node(v).unwrap().fold()
    }

    #[test]
    fn the_value_of_each_kind_of_node_is_pinned() {
        // the encoding of the module docs, node by node: a change of a tag, of the keys or of the byte order shows here
        #[derive(Serialize)]
        struct S {
            a: u8,
            b: &'static str,
        }
        #[derive(Serialize)]
        enum E {
            Unit,
            New(u8),
        }
        let got = [
            h(&true),
            h(&1u8),
            h(&-1i64),
            h(&1.5f64),
            h(&"a"),
            h(&Some(1u8)),
            h(&vec![1u8, 2]),
            h(&BTreeMap::from([("k", 1u8)])),
            h(&S { a: 1, b: "x" }),
            h(&E::Unit),
            h(&E::New(1)),
        ];
        assert_eq!(got, EXPECTED);
    }

    const EXPECTED: [u64; 11] = [
        0x37dd_3a9a_f669_1ebf,
        0x8ade_c587_5a1d_3caa,
        0xe6d2_116e_7bb4_6ace,
        0x8ed3_a2f5_be40_2106,
        0xac23_171c_bf6c_3496,
        0x8ade_c587_5a1d_3caa,
        0x5083_c5a9_2656_9c6f,
        0x7a4a_3155_eb03_036f,
        0x1da1_e0dc_18df_b013,
        0x098b_7353_59b7_a4f8,
        0xf21d_83ca_08ec_66d0,
    ];

    #[test]
    fn field_order_and_map_order_are_not_in_the_value() {
        #[derive(Serialize)]
        struct AB {
            a: u32,
            b: String,
        }
        #[derive(Serialize)]
        struct BA {
            b: String,
            a: u32,
        }
        assert_eq!(h(&AB { a: 1, b: "x".into() }), h(&BA { b: "x".into(), a: 1 }));
        let one: HashMap<String, u32> = (0..50).map(|i| (format!("k{i}"), i)).collect();
        let two: BTreeMap<String, u32> = (0..50).rev().map(|i| (format!("k{i}"), i)).collect();
        assert_eq!(h(&one), h(&two));
    }

    #[test]
    fn a_value_a_name_and_a_sequence_order_are_in_it() {
        #[derive(Serialize)]
        struct A {
            a: u32,
        }
        #[derive(Serialize)]
        struct B {
            b: u32,
        }
        assert_ne!(h(&A { a: 1 }), h(&A { a: 2 }));
        assert_ne!(h(&A { a: 1 }), h(&B { b: 1 }), "a rename changes the value");
        assert_ne!(h(&vec![1u32, 2]), h(&vec![2u32, 1]));
        assert_ne!(h(&vec![1u32]), h(&vec![1u32, 0]), "an element counts whatever it holds");
        assert_ne!(h(&vec!["ab", "c"]), h(&vec!["a", "bc"]), "nodes do not run together");
    }

    #[test]
    fn numbers_that_are_equal_hash_equal_and_ones_that_are_not_do_not() {
        assert_eq!(h(&0.0f64), h(&-0.0f64));
        assert_eq!(h(&f64::NAN), h(&-f64::NAN));
        assert_eq!(h(&f64::NAN), h(&f64::from_bits(0x7ff8_0000_0000_0001)));
        assert_ne!(h(&f64::NAN), h(&0.0f64));
        assert_ne!(h(&f64::INFINITY), h(&f64::NEG_INFINITY));
        assert_eq!(h(&1.5f32), h(&1.5f64), "an f32 widens exactly");
        assert_eq!(h(&7u8), h(&7u64));
        assert_eq!(h(&-7i16), h(&-7i64));
        assert_eq!(h(&u128::from(u64::MAX)), h(&u64::MAX));
        assert_ne!(h(&u128::MAX), h(&-1i128), "u128 above i128::MAX is its own value");
        assert_ne!(h(&7u32), h(&7.0f64), "an integer that becomes a float is another value");
        assert_ne!(h(&"7"), h(&7u32));
    }

    #[test]
    fn an_empty_field_is_left_out_so_an_added_field_with_its_empty_value_changes_nothing() {
        #[derive(Serialize)]
        struct V1 {
            a: u32,
            b: String,
        }
        #[derive(Serialize)]
        struct V2 {
            a: u32,
            b: String,
            c: Option<u8>,
            d: Vec<String>,
            e: u32,
            f: bool,
            g: String,
            h: BTreeMap<String, u8>,
            i: Option<()>,
            j: f32,
            k: (),
        }
        let v2 = |c, d: Vec<String>, e, f| V2 { a: 1, b: "x".into(), c, d, e, f, g: String::new(), h: BTreeMap::new(), i: None, j: 0.0, k: () };
        assert_eq!(h(&V1 { a: 1, b: "x".into() }), h(&v2(None, vec![], 0, false)));
        // ... and it does change when the field holds something
        assert_ne!(h(&V1 { a: 1, b: "x".into() }), h(&v2(Some(0), vec![], 0, false)), "Some(0) is not None");
        assert_ne!(h(&V1 { a: 1, b: "x".into() }), h(&v2(None, vec!["".into()], 0, false)), "an element counts");
        assert_ne!(h(&V1 { a: 1, b: "x".into() }), h(&v2(None, vec![], 1, false)));
        assert_ne!(h(&V1 { a: 1, b: "x".into() }), h(&v2(None, vec![], 0, true)));
    }

    #[test]
    fn an_added_field_whose_default_is_not_empty_changes_every_old_record() {
        // the limit of the rule, pinned: such a field has to skip its default (see the module docs)
        #[derive(Serialize)]
        struct V1 {
            a: u32,
        }
        #[derive(Serialize)]
        struct V2 {
            a: u32,
            scale: f32,
        }
        #[derive(Serialize)]
        struct V2Skipping {
            a: u32,
            #[serde(skip_serializing_if = "is_one")]
            scale: f32,
        }
        fn is_one(v: &f32) -> bool {
            *v == 1.0
        }
        assert_ne!(h(&V1 { a: 1 }), h(&V2 { a: 1, scale: 1.0 }));
        assert_eq!(h(&V1 { a: 1 }), h(&V2Skipping { a: 1, scale: 1.0 }));
    }

    #[test]
    fn an_option_and_its_value_agree_and_variants_keep_their_names() {
        assert_eq!(h(&Some(5u8)), h(&5u8));
        #[derive(Serialize)]
        enum E {
            A,
            B,
            C(u8),
            D { x: u8 },
        }
        assert_ne!(h(&E::A), h(&E::B));
        assert_ne!(h(&E::C(1)), h(&E::C(2)));
        assert_ne!(h(&E::C(1)), h(&E::D { x: 1 }));
        assert_ne!(h(&E::D { x: 1 }), h(&E::D { x: 2 }));
    }

    #[test]
    fn a_struct_with_nothing_left_is_empty_and_so_is_left_out_of_its_parent() {
        #[derive(Serialize)]
        struct Inner {
            a: String,
            b: Vec<u8>,
        }
        #[derive(Serialize)]
        struct Outer {
            n: u8,
            inner: Inner,
        }
        #[derive(Serialize)]
        struct Bare {
            n: u8,
        }
        assert_eq!(h(&Outer { n: 1, inner: Inner { a: String::new(), b: vec![] } }), h(&Bare { n: 1 }));
        assert_ne!(h(&Outer { n: 1, inner: Inner { a: "x".into(), b: vec![] } }), h(&Bare { n: 1 }));
    }
}
