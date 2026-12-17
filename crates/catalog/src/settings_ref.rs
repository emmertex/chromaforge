//! `Arc<DevelopSettings>` serde: inline JSON in op-logs/snapshots, or 128-bit SipHash-1-3 hex
//! refs in v4 checkpoints (`encode_scope` / `decode_scope`) for deduplication.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hasher;
use std::sync::Arc;

use lcc_develop::DevelopSettings;
use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize, Serializer};

#[derive(Default)]
pub(crate) struct Encoder {
    by_ptr: HashMap<usize, u128>,
    /// Keep recent `Arc`s alive so their addresses aren't reused.
    recent: Vec<(Arc<DevelopSettings>, u128)>,
    pub(crate) new: HashMap<u128, Vec<u8>>,
}

pub(crate) type Resolver = Arc<HashMap<u128, Arc<DevelopSettings>>>;

thread_local! {
    static ENCODE: RefCell<Option<(Encoder, Arc<dyn Fn(u128) -> bool + Send + Sync>)>> = const { RefCell::new(None) };
    static DECODE: RefCell<Option<Resolver>> = const { RefCell::new(None) };
}

pub(crate) fn hash(json: &[u8]) -> u128 {
    let mut h = siphasher::sip128::SipHasher13::new_with_keys(0x5eed_0f5e_7715_9a51, 0x0dd5_e771_e65f_00d4);
    h.write(json);
    siphasher::sip128::Hasher128::finish128(&h).as_u128()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn encode_scope<T>(known: Arc<dyn Fn(u128) -> bool + Send + Sync>, f: impl FnOnce() -> T) -> (T, HashMap<u128, Vec<u8>>) {
    ENCODE.with(|e| *e.borrow_mut() = Some((Encoder::default(), known)));
    let out = f();
    let enc = ENCODE.with(|e| e.borrow_mut().take());
    (out, enc.map(|(e, _)| e.new).unwrap_or_default())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn decode_scope<T>(r: Resolver, f: impl FnOnce() -> T) -> T {
    DECODE.with(|d| *d.borrow_mut() = Some(r));
    let out = f();
    DECODE.with(|d| *d.borrow_mut() = None);
    out
}

fn reference(v: &Arc<DevelopSettings>) -> Option<Result<u128, String>> {
    ENCODE.with(|e| {
        let mut e = e.borrow_mut();
        let (enc, known) = e.as_mut()?;
        let ptr = Arc::as_ptr(v) as usize;
        if let Some(h) = enc.by_ptr.get(&ptr) {
            return Some(Ok(*h));
        }
        if let Some((_, h)) = enc.recent.iter().find(|(s, _)| **s == **v) {
            let h = *h;
            enc.by_ptr.insert(ptr, h);
            return Some(Ok(h));
        }
        // Reject non-finite floats before serializing (JSON writes them as `null`).
        if let Some(field) = crate::finite::non_finite_field(v.as_ref()) {
            return Some(Err(format!("develop settings hold a value that can't be saved (`{field}` is not a finite number)")));
        }
        let json = match serde_json::to_vec(v.as_ref()) {
            Ok(j) => j,
            Err(err) => return Some(Err(err.to_string())),
        };
        let h = hash(&json);
        enc.by_ptr.insert(ptr, h);
        if enc.recent.len() >= 4 {
            enc.recent.remove(0);
        }
        enc.recent.push((v.clone(), h));
        if !known(h) {
            enc.new.entry(h).or_insert(json);
        }
        Some(Ok(h))
    })
}

pub fn serialize<S: Serializer>(v: &Arc<DevelopSettings>, s: S) -> Result<S::Ok, S::Error> {
    match reference(v) {
        Some(Ok(h)) => s.serialize_str(&format!("{h:032x}")),
        Some(Err(e)) => Err(serde::ser::Error::custom(e)),
        None => v.as_ref().serialize(s),
    }
}

struct V;

impl<'de> Visitor<'de> for V {
    type Value = Arc<DevelopSettings>;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("develop settings or a settings reference")
    }
    fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
        let h = u128::from_str_radix(s, 16).map_err(|_| E::custom(format!("bad settings reference {s:?}")))?;
        DECODE.with(|d| d.borrow().as_ref().and_then(|r| r.get(&h).cloned())).ok_or_else(|| E::custom(format!("unknown settings reference {s}")))
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        DevelopSettings::deserialize(de::value::MapAccessDeserializer::new(map)).map(Arc::new)
    }
}

pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<DevelopSettings>, D::Error> {
    d.deserialize_any(V)
}

pub mod opt {
    use super::*;

    pub fn serialize<S: Serializer>(v: &Option<Arc<DevelopSettings>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(v) => super::serialize(v, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Arc<DevelopSettings>>, D::Error> {
        #[derive(Deserialize)]
        struct W(#[serde(deserialize_with = "super::deserialize")] Arc<DevelopSettings>);
        Ok(Option::<W>::deserialize(d)?.map(|w| w.0))
    }
}
