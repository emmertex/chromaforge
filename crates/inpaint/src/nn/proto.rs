//! Bounded decoding of an `.onnx` file (protobuf), from the public Apache-2.0 schema
//! <https://github.com/onnx/onnx/blob/main/onnx/onnx.proto3>. No generated code, no recursion into subgraphs,
//! no external tensor files. A malformed or oversized file is an error, never a panic.

use std::collections::HashMap;

use super::tensor::{Data, NnError, Result, Tensor, err, numel};

/// Largest model file read (bytes).
pub const MAX_BYTES: usize = 512 << 20;
const MAX_NODES: usize = 200_000;
const MAX_ITEMS: usize = 1 << 22;
const MAX_STRING: usize = 4096;

fn bad<T>() -> Result<T> {
    err("not a valid ONNX model")
}

#[derive(Clone, Debug)]
pub enum Attr {
    F(f32),
    I(i64),
    S(String),
    T(Tensor),
    Floats(Vec<f32>),
    Ints(Vec<i64>),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub op: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub attrs: HashMap<String, Attr>,
}

#[derive(Debug, Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub initializers: HashMap<String, Tensor>,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

enum Wire<'a> {
    Int(u64),
    Bytes(&'a [u8]),
    F32(f32),
    Skip,
}

struct Fields<'a> {
    rest: &'a [u8],
    count: usize,
}

fn varint(rest: &mut &[u8]) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let Some((b, tail)) = rest.split_first() else { return bad() };
        *rest = tail;
        if shift == 63 && *b > 1 {
            return bad();
        }
        value |= u64::from(*b & 127) << shift;
        if b & 128 == 0 {
            return Ok(value);
        }
    }
    bad()
}

impl<'a> Fields<'a> {
    fn new(rest: &'a [u8]) -> Self {
        Self { rest, count: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (Some(out), Some(tail)) = (self.rest.get(..n), self.rest.get(n..)) else { return bad() };
        self.rest = tail;
        Ok(out)
    }

    fn next(&mut self) -> Result<Option<(u32, Wire<'a>)>> {
        if self.rest.is_empty() {
            return Ok(None);
        }
        self.count += 1;
        if self.count > MAX_ITEMS * 8 {
            return bad();
        }
        let tag = varint(&mut self.rest)?;
        let number = u32::try_from(tag >> 3).or_else(|_| bad())?;
        if number == 0 {
            return bad();
        }
        let wire = match tag & 7 {
            0 => Wire::Int(varint(&mut self.rest)?),
            1 => {
                self.take(8)?;
                Wire::Skip
            }
            2 => {
                let n = usize::try_from(varint(&mut self.rest)?).or_else(|_| bad())?;
                Wire::Bytes(self.take(n)?)
            }
            5 => {
                let b: [u8; 4] = self.take(4)?.try_into().or_else(|_| bad())?;
                Wire::F32(f32::from_le_bytes(b))
            }
            _ => return bad(),
        };
        Ok(Some((number, wire)))
    }
}

fn string(b: &[u8]) -> Result<String> {
    if b.len() > MAX_STRING {
        return bad();
    }
    std::str::from_utf8(b).map(str::to_owned).or_else(|_| bad())
}

fn push<T>(v: &mut Vec<T>, x: T) -> Result<()> {
    if v.len() >= MAX_ITEMS {
        return bad();
    }
    v.push(x);
    Ok(())
}

fn ints(w: Wire<'_>, out: &mut Vec<i64>) -> Result<()> {
    match w {
        Wire::Int(v) => push(out, v as i64),
        Wire::Bytes(mut b) => {
            while !b.is_empty() {
                let v = varint(&mut b)?;
                push(out, v as i64)?;
            }
            Ok(())
        }
        _ => bad(),
    }
}

fn floats(w: Wire<'_>, out: &mut Vec<f32>) -> Result<()> {
    match w {
        Wire::F32(v) => push(out, v),
        Wire::Bytes(b) => {
            if b.len() % 4 != 0 || b.len() / 4 > MAX_ITEMS * 64 {
                return bad();
            }
            out.extend(b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)));
            Ok(())
        }
        _ => bad(),
    }
}

/// `TensorProto` → a [`Tensor`] (floats, doubles, half floats as floats; integer types as integers).
fn tensor(bytes: &[u8]) -> Result<(String, Tensor)> {
    let (mut dims, mut kind, mut name) = (Vec::<i64>::new(), 0i64, String::new());
    let (mut raw, mut fl, mut i64s, mut dbl) = (&[][..], Vec::<f32>::new(), Vec::<i64>::new(), Vec::<f64>::new());
    let mut i32s = Vec::<i64>::new();
    let mut f = Fields::new(bytes);
    while let Some((n, w)) = f.next()? {
        match (n, w) {
            (1, w) => ints(w, &mut dims)?,
            (2, Wire::Int(v)) => kind = v as i64,
            (4, w) => floats(w, &mut fl)?,
            (5, w) => ints(w, &mut i32s)?,
            (7, w) => ints(w, &mut i64s)?,
            (8, Wire::Bytes(b)) => name = string(b)?,
            (9, Wire::Bytes(b)) => raw = b,
            (10, Wire::Bytes(b)) => {
                if b.len() % 8 != 0 {
                    return bad();
                }
                dbl.extend(b.as_chunks::<8>().0.iter().map(|c| f64::from_le_bytes(*c)));
            }
            (13, _) | (14, _) => return err("a model with external tensor files is not supported"),
            _ => {}
        }
    }
    let mut shape = Vec::with_capacity(dims.len());
    for d in dims {
        shape.push(usize::try_from(d).or_else(|_| bad())?);
    }
    let n = numel(&shape).ok_or_else(|| NnError("a tensor in the model is too large".into()))?;
    let data = match kind {
        1 => {
            if !raw.is_empty() {
                if raw.len() != n * 4 {
                    return bad();
                }
                Data::F(raw.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
            } else {
                Data::F(fl)
            }
        }
        10 => {
            if raw.len() != n * 2 {
                return err("a half-float tensor with no raw data is not supported");
            }
            Data::F(raw.as_chunks::<2>().0.iter().map(|c| half_to_f32(u16::from_le_bytes(*c))).collect())
        }
        11 => {
            if !raw.is_empty() {
                if raw.len() != n * 8 {
                    return bad();
                }
                Data::F(raw.as_chunks::<8>().0.iter().map(|c| f64::from_le_bytes(*c) as f32).collect())
            } else {
                Data::F(dbl.iter().map(|&x| x as f32).collect())
            }
        }
        7 => {
            if !raw.is_empty() {
                if raw.len() != n * 8 {
                    return bad();
                }
                Data::I(raw.as_chunks::<8>().0.iter().map(|c| i64::from_le_bytes(*c)).collect())
            } else {
                Data::I(i64s)
            }
        }
        6 => {
            if !raw.is_empty() {
                if raw.len() != n * 4 {
                    return bad();
                }
                Data::I(raw.as_chunks::<4>().0.iter().map(|c| i64::from(i32::from_le_bytes(*c))).collect())
            } else {
                Data::I(i32s)
            }
        }
        2 | 3 | 9 => {
            if !raw.is_empty() {
                if raw.len() != n {
                    return bad();
                }
                Data::I(raw.iter().map(|&b| if kind == 3 { i64::from(b as i8) } else { i64::from(b) }).collect())
            } else {
                Data::I(i32s)
            }
        }
        k => return err(format!("tensor type {k} is not supported")),
    };
    let t = match data {
        Data::F(v) => Tensor::f(shape, v)?,
        Data::I(v) => Tensor::i(shape, v)?,
    };
    Ok((name, t))
}

fn half_to_f32(h: u16) -> f32 {
    let (s, e, m) = (u32::from(h >> 15), u32::from((h >> 10) & 31), u32::from(h & 1023));
    let bits = match (e, m) {
        (0, 0) => s << 31,
        (0, m) => {
            // subnormal half: normalise
            let mut e = 127 - 15 + 1;
            let mut m = m;
            while m & 1024 == 0 {
                m <<= 1;
                e -= 1;
            }
            (s << 31) | ((e as u32) << 23) | ((m & 1023) << 13)
        }
        (31, m) => (s << 31) | (255 << 23) | (m << 13),
        (e, m) => (s << 31) | ((e + 127 - 15) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

fn attribute(bytes: &[u8]) -> Result<(String, Attr)> {
    let mut name = String::new();
    let (mut f, mut i, mut s, mut t) = (None, None, None, None);
    let (mut fs, mut is) = (Vec::new(), Vec::new());
    let mut kind = 0u64;
    let mut it = Fields::new(bytes);
    while let Some((n, w)) = it.next()? {
        match (n, w) {
            (1, Wire::Bytes(b)) => name = string(b)?,
            (2, Wire::F32(v)) => f = Some(v),
            (3, Wire::Int(v)) => i = Some(v as i64),
            (4, Wire::Bytes(b)) => s = Some(string(b).unwrap_or_default()),
            (5, Wire::Bytes(b)) => t = Some(tensor(b)?.1),
            (7, w) => floats(w, &mut fs)?,
            (8, w) => ints(w, &mut is)?,
            (20, Wire::Int(v)) => kind = v,
            _ => {}
        }
    }
    let a = match kind {
        1 => Attr::F(f.unwrap_or(0.0)),
        2 => Attr::I(i.unwrap_or(0)),
        3 => Attr::S(s.unwrap_or_default()),
        4 => Attr::T(t.ok_or_else(|| NnError("a tensor attribute with no tensor".into()))?),
        6 => Attr::Floats(fs),
        7 => Attr::Ints(is),
        0 => {
            // old files omit the type: take what is there
            if let Some(t) = t {
                Attr::T(t)
            } else if !is.is_empty() {
                Attr::Ints(is)
            } else if !fs.is_empty() {
                Attr::Floats(fs)
            } else if let Some(s) = s {
                Attr::S(s)
            } else if let Some(f) = f {
                Attr::F(f)
            } else {
                Attr::I(i.unwrap_or(0))
            }
        }
        k => return err(format!("attribute type {k} is not supported")),
    };
    Ok((name, a))
}

fn node(bytes: &[u8]) -> Result<Node> {
    let mut n = Node { op: String::new(), inputs: Vec::new(), outputs: Vec::new(), attrs: HashMap::new() };
    let mut f = Fields::new(bytes);
    while let Some((num, w)) = f.next()? {
        match (num, w) {
            (1, Wire::Bytes(b)) => push(&mut n.inputs, string(b)?)?,
            (2, Wire::Bytes(b)) => push(&mut n.outputs, string(b)?)?,
            (4, Wire::Bytes(b)) => n.op = string(b)?,
            (5, Wire::Bytes(b)) => {
                let (k, v) = attribute(b)?;
                n.attrs.insert(k, v);
            }
            (7, Wire::Bytes(b)) => {
                let d = string(b)?;
                if !d.is_empty() && d != "ai.onnx" {
                    return err(format!("operator domain {d} is not supported"));
                }
            }
            _ => {}
        }
    }
    Ok(n)
}

fn value_name(bytes: &[u8]) -> Result<String> {
    let mut f = Fields::new(bytes);
    while let Some((n, w)) = f.next()? {
        if let (1, Wire::Bytes(b)) = (n, w) {
            return string(b);
        }
    }
    Ok(String::new())
}

/// Decode `bytes` (an `.onnx` file).
pub fn decode(bytes: &[u8]) -> Result<Graph> {
    if bytes.len() > MAX_BYTES {
        return err("the model file is too large");
    }
    let mut graph_bytes = None;
    let mut m = Fields::new(bytes);
    while let Some((n, w)) = m.next()? {
        if let (7, Wire::Bytes(b)) = (n, w) {
            graph_bytes = Some(b);
        }
    }
    let Some(gb) = graph_bytes else { return bad() };
    let mut g = Graph::default();
    let mut all_inputs = Vec::new();
    let mut f = Fields::new(gb);
    while let Some((n, w)) = f.next()? {
        match (n, w) {
            (1, Wire::Bytes(b)) => {
                if g.nodes.len() >= MAX_NODES {
                    return bad();
                }
                g.nodes.push(node(b)?);
            }
            (5, Wire::Bytes(b)) => {
                let (name, t) = tensor(b)?;
                g.initializers.insert(name, t);
            }
            (11, Wire::Bytes(b)) => all_inputs.push(value_name(b)?),
            (12, Wire::Bytes(b)) => g.outputs.push(value_name(b)?),
            _ => {}
        }
    }
    g.inputs = all_inputs.into_iter().filter(|n| !g.initializers.contains_key(n)).collect();
    Ok(g)
}
