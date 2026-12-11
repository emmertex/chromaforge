//! The operators the inpainting models use, on [`Tensor`]s. Pure safe Rust; every size and index that comes from the
//! model file or from tensor contents is checked.

use rayon::prelude::*;

use super::tensor::{Data, MAX_ELEMS, NnError, Result, Tensor, err, numel, strides};

fn dim(shape: &[usize], i: usize) -> Result<usize> {
    shape.get(i).copied().map_or_else(|| err("tensor has too few dimensions"), Ok)
}

fn wrap_axis(axis: i64, rank: usize) -> Result<usize> {
    let r = rank as i64;
    let a = if axis < 0 { axis + r } else { axis };
    if (0..r).contains(&a) { Ok(a as usize) } else { err(format!("axis {axis} is out of range for rank {rank}")) }
}

fn too_large<T>() -> Result<T> {
    err("a result is too large")
}

fn count(shape: &[usize]) -> Result<usize> {
    numel(shape).map_or_else(too_large, Ok)
}

// ---------- element-wise ----------

pub fn unary(t: &Tensor, f: impl Fn(f32) -> f32 + Sync) -> Result<Tensor> {
    let v = t.as_f()?;
    Tensor::f(t.shape.clone(), v.par_iter().map(|&x| f(x)).collect())
}

pub fn neg(t: &Tensor) -> Result<Tensor> {
    match &t.data {
        Data::F(v) => Tensor::f(t.shape.clone(), v.iter().map(|x| -x).collect()),
        Data::I(v) => Tensor::i(t.shape.clone(), v.iter().map(|x| x.wrapping_neg()).collect()),
    }
}

fn broadcast_shape(a: &[usize], b: &[usize]) -> Result<Vec<usize>> {
    let n = a.len().max(b.len());
    let mut out = vec![1usize; n];
    for (i, o) in out.iter_mut().enumerate() {
        let da = if i + a.len() >= n { a[i + a.len() - n] } else { 1 };
        let db = if i + b.len() >= n { b[i + b.len() - n] } else { 1 };
        *o = match (da, db) {
            (x, y) if x == y => x,
            (1, y) => y,
            (x, 1) => x,
            _ => return err(format!("shapes {a:?} and {b:?} do not broadcast")),
        };
    }
    Ok(out)
}

/// The strides of `shape` as seen from an output of `out` dimensions (0 where broadcast).
fn bstrides(shape: &[usize], out: &[usize]) -> Vec<usize> {
    let st = strides(shape);
    let n = out.len();
    (0..n)
        .map(|i| {
            if i + shape.len() < n {
                return 0;
            }
            let j = i + shape.len() - n;
            if shape.get(j).copied() == Some(1) { 0 } else { st.get(j).copied().unwrap_or(0) }
        })
        .collect()
}

fn binary_generic<T: Copy + Send + Sync, R: Send>(
    a: &[T],
    ash: &[usize],
    b: &[T],
    bsh: &[usize],
    f: impl Fn(T, T) -> R + Sync,
) -> Result<(Vec<usize>, Vec<R>)> {
    let out = broadcast_shape(ash, bsh)?;
    let n = count(&out)?;
    if ash == bsh {
        return Ok((out, a.par_iter().zip(b.par_iter()).map(|(&x, &y)| f(x, y)).collect()));
    }
    if b.len() == 1 && ash == out.as_slice() {
        let y = b[0];
        return Ok((out, a.par_iter().map(|&x| f(x, y)).collect()));
    }
    if a.len() == 1 && bsh == out.as_slice() {
        let x = a[0];
        return Ok((out, b.par_iter().map(|&y| f(x, y)).collect()));
    }
    if n == 0 {
        return Ok((out, Vec::new()));
    }
    let (sa, sb) = (bstrides(ash, &out), bstrides(bsh, &out));
    let inner = out.last().copied().unwrap_or(1).max(1);
    let (ia, ib) = (sa.last().copied().unwrap_or(0), sb.last().copied().unwrap_or(0));
    let rows = n / inner;
    let outer_shape = &out[..out.len().saturating_sub(1)];
    let outer_strides = strides(outer_shape);
    let res: Vec<R> = (0..rows)
        .into_par_iter()
        .flat_map_iter(|r| {
            let (mut oa, mut ob, mut rem) = (0usize, 0usize, r);
            for (k, &st) in outer_strides.iter().enumerate() {
                let idx = rem / st.max(1);
                rem %= st.max(1);
                oa += idx * sa.get(k).copied().unwrap_or(0);
                ob += idx * sb.get(k).copied().unwrap_or(0);
            }
            let f = &f;
            (0..inner).map(move |i| f(a[oa + i * ia], b[ob + i * ib]))
        })
        .collect();
    Ok((out, res))
}

pub fn binary(op: &str, a: &Tensor, b: &Tensor) -> Result<Tensor> {
    match (&a.data, &b.data) {
        (Data::F(x), Data::F(y)) => {
            let (shape, v) = match op {
                "Add" => binary_generic(x, &a.shape, y, &b.shape, |p, q| p + q)?,
                "Sub" => binary_generic(x, &a.shape, y, &b.shape, |p, q| p - q)?,
                "Mul" => binary_generic(x, &a.shape, y, &b.shape, |p, q| p * q)?,
                "Div" => binary_generic(x, &a.shape, y, &b.shape, |p, q| p / q)?,
                _ => return err(format!("operator {op} is not supported")),
            };
            Tensor::f(shape, v)
        }
        (Data::I(x), Data::I(y)) => {
            let (shape, v) = match op {
                "Add" => binary_generic(x, &a.shape, y, &b.shape, |p: i64, q: i64| p.wrapping_add(q))?,
                "Sub" => binary_generic(x, &a.shape, y, &b.shape, |p: i64, q: i64| p.wrapping_sub(q))?,
                "Mul" => binary_generic(x, &a.shape, y, &b.shape, |p: i64, q: i64| p.wrapping_mul(q))?,
                "Div" => binary_generic(x, &a.shape, y, &b.shape, |p: i64, q: i64| p.checked_div(q).unwrap_or(0))?,
                _ => return err(format!("operator {op} is not supported")),
            };
            Tensor::i(shape, v)
        }
        _ => err(format!("{op} of a float and an integer tensor")),
    }
}

pub fn clip(x: &Tensor, lo: Option<f32>, hi: Option<f32>) -> Result<Tensor> {
    let (lo, hi) = (lo.unwrap_or(f32::NEG_INFINITY), hi.unwrap_or(f32::INFINITY));
    match &x.data {
        Data::F(v) => Tensor::f(x.shape.clone(), v.par_iter().map(|&p| p.max(lo).min(hi)).collect()),
        Data::I(v) => Tensor::i(x.shape.clone(), v.iter().map(|&p| (p as f32).max(lo).min(hi) as i64).collect()),
    }
}

/// `Cast` to an ONNX data type: 1 float, 2 uint8, 6 int32, 7 int64, 11 double. Integer images stay floats (uint8 is
/// a float holding 0..=255), which is all the models need.
pub fn cast(x: &Tensor, to: i64) -> Result<Tensor> {
    match (to, &x.data) {
        (1 | 11, Data::F(_)) => Ok(x.clone()),
        (1 | 11, Data::I(v)) => Tensor::f(x.shape.clone(), v.iter().map(|&i| i as f32).collect()),
        (7, Data::I(_)) => Ok(x.clone()),
        (7, Data::F(v)) => Tensor::i(x.shape.clone(), v.iter().map(|&f| f as i64).collect()),
        (6, Data::F(v)) => Tensor::i(x.shape.clone(), v.iter().map(|&f| f as i32 as i64).collect()),
        (6, Data::I(v)) => Tensor::i(x.shape.clone(), v.iter().map(|&i| i as i32 as i64).collect()),
        (2, Data::F(v)) => Tensor::f(x.shape.clone(), v.iter().map(|&f| f.trunc().clamp(0.0, 255.0)).collect()),
        (2, Data::I(v)) => Tensor::f(x.shape.clone(), v.iter().map(|&i| i.clamp(0, 255) as f32).collect()),
        (t, _) => err(format!("cast to type {t} is not supported")),
    }
}

// ---------- shape plumbing ----------

pub fn shape_of(x: &Tensor) -> Result<Tensor> {
    Tensor::i(vec![x.shape.len()], x.shape.iter().map(|&d| d as i64).collect())
}

pub fn reshape(x: Tensor, target: &[i64]) -> Result<Tensor> {
    let total = x.len();
    let mut out = Vec::with_capacity(target.len());
    let mut unknown = None;
    let mut known = 1usize;
    for (i, &d) in target.iter().enumerate() {
        let v = match d {
            -1 => {
                if unknown.replace(i).is_some() {
                    return err("a reshape with two unknown dimensions");
                }
                1
            }
            0 => dim(&x.shape, i)?,
            d if d > 0 => usize::try_from(d).or_else(|_| err("reshape size"))?,
            _ => return err("a negative reshape size"),
        };
        known = known.checked_mul(v).map_or_else(|| err("reshape size"), Ok)?;
        out.push(v);
    }
    if let Some(i) = unknown {
        if known == 0 || !total.is_multiple_of(known) {
            return err("reshape does not fit the tensor");
        }
        out[i] = total / known;
    }
    if numel(&out) != Some(total) {
        return err(format!("cannot reshape {:?} to {out:?}", x.shape));
    }
    Ok(Tensor { shape: out, data: x.data })
}

pub fn unsqueeze(x: Tensor, axes: &[i64]) -> Result<Tensor> {
    let rank = x.shape.len() + axes.len();
    let mut set = Vec::new();
    for &a in axes {
        let a = wrap_axis(a, rank)?;
        if set.contains(&a) {
            return err("repeated axis in Unsqueeze");
        }
        set.push(a);
    }
    let mut it = x.shape.iter();
    let mut shape = Vec::with_capacity(rank);
    for i in 0..rank {
        if set.contains(&i) {
            shape.push(1);
        } else {
            shape.push(*it.next().ok_or_else(|| NnError("Unsqueeze axes".into()))?);
        }
    }
    Ok(Tensor { shape, data: x.data })
}

pub fn squeeze(x: Tensor, axes: Option<&[i64]>) -> Result<Tensor> {
    let rank = x.shape.len();
    let drop: Vec<usize> = match axes {
        Some(a) => a.iter().map(|&i| wrap_axis(i, rank)).collect::<Result<_>>()?,
        None => (0..rank).filter(|&i| x.shape.get(i) == Some(&1)).collect(),
    };
    if drop.iter().any(|&i| x.shape.get(i) != Some(&1)) {
        return err("Squeeze of a dimension that is not 1");
    }
    let shape = x.shape.iter().enumerate().filter(|(i, _)| !drop.contains(i)).map(|(_, &d)| d).collect();
    Ok(Tensor { shape, data: x.data })
}

/// For an index-map gather: for every output coordinate the source offset is the sum of `maps[axis][coordinate]`.
/// Returns those offsets in output order.
fn offsets(maps: &[Vec<usize>]) -> Result<Vec<usize>> {
    let shape: Vec<usize> = maps.iter().map(Vec::len).collect();
    let n = count(&shape)?;
    let mut out = Vec::with_capacity(n);
    if n == 0 {
        return Ok(out);
    }
    out.push(0usize);
    for m in maps {
        let prev = std::mem::take(&mut out);
        out.reserve(prev.len() * m.len());
        for p in prev {
            for &o in m {
                out.push(p + o);
            }
        }
    }
    Ok(out)
}

fn take<T: Copy>(src: &[T], offs: &[usize]) -> Result<Vec<T>> {
    offs.iter().map(|&o| src.get(o).copied().map_or_else(|| err("index out of range"), Ok)).collect()
}

fn take_data(x: &Tensor, offs: &[usize], shape: Vec<usize>) -> Result<Tensor> {
    match &x.data {
        Data::F(v) => Tensor::f(shape, take(v, offs)?),
        Data::I(v) => Tensor::i(shape, take(v, offs)?),
    }
}

pub fn transpose(x: &Tensor, perm: Option<&[i64]>) -> Result<Tensor> {
    let rank = x.shape.len();
    let perm: Vec<usize> = match perm {
        Some(p) => p.iter().map(|&a| wrap_axis(a, rank)).collect::<Result<_>>()?,
        None => (0..rank).rev().collect(),
    };
    if perm.len() != rank {
        return err("Transpose permutation does not fit the tensor");
    }
    let st = strides(&x.shape);
    let maps: Vec<Vec<usize>> = perm.iter().map(|&a| (0..x.shape[a]).map(|i| i * st[a]).collect()).collect();
    let shape = perm.iter().map(|&a| x.shape[a]).collect();
    take_data(x, &offsets(&maps)?, shape)
}

pub fn slice(x: &Tensor, starts: &[i64], ends: &[i64], axes: Option<&[i64]>, steps: Option<&[i64]>) -> Result<Tensor> {
    let rank = x.shape.len();
    if starts.len() != ends.len() {
        return err("Slice starts and ends differ in length");
    }
    // (axis, start, step, count) per axis
    let mut sel: Vec<(usize, usize, i64, usize)> = (0..rank).map(|a| (a, 0, 1, x.shape[a])).collect();
    for (k, (&s0, &e0)) in starts.iter().zip(ends).enumerate() {
        let axis = match axes {
            Some(a) => wrap_axis(a.get(k).copied().ok_or_else(|| NnError("Slice axes".into()))?, rank)?,
            None => wrap_axis(k as i64, rank)?,
        };
        let step = steps.and_then(|s| s.get(k).copied()).unwrap_or(1);
        if step == 0 {
            return err("Slice step of 0");
        }
        let d = x.shape[axis] as i128;
        let wrap = |v: i64| {
            let v = i128::from(v);
            if v < 0 { v + d } else { v }
        };
        let (s, e) = (wrap(s0), wrap(e0));
        let (start, n) = if step > 0 {
            let (s, e) = (s.clamp(0, d), e.clamp(0, d));
            (s, if e > s { (e - s + i128::from(step) - 1) / i128::from(step) } else { 0 })
        } else {
            let (s, e) = (s.clamp(0, d - 1), e.clamp(-1, d - 1));
            (s, if s > e { (s - e + i128::from(-step) - 1) / i128::from(-step) } else { 0 })
        };
        sel[axis] = (axis, start.max(0) as usize, step, n as usize);
    }
    let st = strides(&x.shape);
    let maps: Vec<Vec<usize>> =
        sel.iter().map(|&(a, start, step, n)| (0..n).map(|i| ((start as i64 + i as i64 * step) as usize) * st[a]).collect()).collect();
    let shape = sel.iter().map(|s| s.3).collect();
    take_data(x, &offsets(&maps)?, shape)
}

pub fn gather(x: &Tensor, idx: &Tensor, axis: i64) -> Result<Tensor> {
    let axis = wrap_axis(axis, x.shape.len())?;
    let ids = idx.ints()?;
    let d = x.shape[axis];
    let mut shape: Vec<usize> = x.shape[..axis].to_vec();
    shape.extend(&idx.shape);
    shape.extend(&x.shape[axis + 1..]);
    let outer: usize = x.shape[..axis].iter().product();
    let inner: usize = x.shape[axis + 1..].iter().product();
    let n = count(&shape)?;
    let mut offs = Vec::with_capacity(n);
    for o in 0..outer {
        for &i in &ids {
            let i = if i < 0 { i + d as i64 } else { i };
            if i < 0 || i as usize >= d {
                return err("Gather index out of range");
            }
            let base = (o * d + i as usize) * inner;
            offs.extend(base..base + inner);
        }
    }
    take_data(x, &offs, shape)
}

pub fn concat(parts: &[&Tensor], axis: i64) -> Result<Tensor> {
    let Some(first) = parts.first() else { return err("Concat of nothing") };
    let rank = first.shape.len();
    let axis = wrap_axis(axis, rank)?;
    let mut shape = first.shape.clone();
    shape[axis] = 0;
    for p in parts {
        if p.shape.len() != rank || p.shape.iter().enumerate().any(|(i, &d)| i != axis && d != first.shape[i]) || p.is_float() != first.is_float() {
            return err("Concat of tensors that do not fit");
        }
        shape[axis] += p.shape[axis];
    }
    let outer: usize = shape[..axis].iter().product();
    let inner: usize = shape[axis + 1..].iter().product();
    count(&shape)?;
    macro_rules! join {
        ($variant:ident, $ctor:ident) => {{
            let mut out = Vec::new();
            for o in 0..outer {
                for p in parts {
                    let Data::$variant(v) = &p.data else { return err("Concat of mixed types") };
                    let chunk = p.shape[axis] * inner;
                    out.extend_from_slice(v.get(o * chunk..(o + 1) * chunk).ok_or_else(|| NnError("Concat".into()))?);
                }
            }
            Tensor::$ctor(shape, out)
        }};
    }
    if first.is_float() { join!(F, f) } else { join!(I, i) }
}

pub fn constant_of_shape(shape: &[i64], value: Option<&Tensor>) -> Result<Tensor> {
    let dims: Vec<usize> = shape.iter().map(|&d| usize::try_from(d).or_else(|_| err("a negative size"))).collect::<Result<_>>()?;
    let n = count(&dims)?;
    match value.map(|t| &t.data) {
        Some(Data::I(v)) => Tensor::i(dims, vec![v.first().copied().unwrap_or(0); n]),
        Some(Data::F(v)) => Tensor::f(dims, vec![v.first().copied().unwrap_or(0.0); n]),
        None => Tensor::f(dims, vec![0.0; n]),
    }
}

pub fn range(start: &Tensor, limit: &Tensor, delta: &Tensor) -> Result<Tensor> {
    let first = |t: &Tensor| -> Result<f64> {
        match &t.data {
            Data::F(v) => v.first().map(|&x| f64::from(x)),
            Data::I(v) => v.first().map(|&x| x as f64),
        }
        .map_or_else(|| err("Range of an empty value"), Ok)
    };
    let (s, l, d) = (first(start)?, first(limit)?, first(delta)?);
    if d == 0.0 || !(s.is_finite() && l.is_finite() && d.is_finite()) {
        return err("Range with a zero or non-finite step");
    }
    let n = (((l - s) / d).ceil().max(0.0)) as usize;
    if n > MAX_ELEMS {
        return err("a Range is too long");
    }
    if start.is_float() {
        Tensor::f(vec![n], (0..n).map(|i| (s + i as f64 * d) as f32).collect())
    } else {
        Tensor::i(vec![n], (0..n).map(|i| (s + i as f64 * d) as i64).collect())
    }
}

/// `Pad` with `pads` = begins then ends per axis. Modes: constant, reflect, edge.
pub fn pad(x: &Tensor, pads: &[i64], value: f32, mode: &str) -> Result<Tensor> {
    if mode != "constant" && mode != "reflect" && mode != "edge" {
        return err(format!("Pad mode {mode} is not supported"));
    }
    let rank = x.shape.len();
    if pads.len() != rank * 2 || rank == 0 {
        return err("Pad amounts do not fit the tensor");
    }
    let mut shape = Vec::with_capacity(rank);
    let mut maps: Vec<Vec<Option<usize>>> = Vec::with_capacity(rank);
    for a in 0..rank {
        let (b, e) = (pads[a], pads[a + rank]);
        let d = x.shape[a] as i64;
        let out = d.saturating_add(b).saturating_add(e);
        if out < 0 || out as u64 > MAX_ELEMS as u64 {
            return err("Pad does not fit the tensor");
        }
        shape.push(out as usize);
        let map = (0..out)
            .map(|i| {
                let s = i - b;
                if (0..d).contains(&s) {
                    return Some(s as usize);
                }
                match mode {
                    "reflect" if d > 1 => {
                        let period = 2 * (d - 1);
                        let m = s.rem_euclid(period);
                        Some((if m < d { m } else { period - m }) as usize)
                    }
                    "edge" if d > 0 => Some(s.clamp(0, d - 1) as usize),
                    _ => None,
                }
            })
            .collect();
        maps.push(map);
    }
    let n = count(&shape)?;
    let st = strides(&x.shape);
    let src = x.as_f()?;
    let ostr = strides(&shape);
    let last = rank - 1;
    let inner = shape[last];
    let mut out = vec![value; n];
    if inner == 0 || n == 0 {
        return Tensor::f(shape, out);
    }
    out.par_chunks_mut(inner).enumerate().for_each(|(r, row)| {
        let (mut off, mut rem, mut ok) = (0usize, r * inner, true);
        for a in 0..last {
            let i = rem / ostr[a];
            rem %= ostr[a];
            match maps[a][i] {
                Some(s) => off += s * st[a],
                None => ok = false,
            }
        }
        if !ok {
            return;
        }
        for (i, o) in row.iter_mut().enumerate() {
            if let Some(s) = maps[last][i]
                && let Some(v) = src.get(off + s)
            {
                *o = *v;
            }
        }
    });
    Tensor::f(shape, out)
}

// ---------- matrix products and convolutions ----------

fn candle_err(e: candle_core::Error) -> NnError {
    NnError(e.to_string())
}

/// `c[m×n] = a[m×k] · b[k×n]`, row-major. Large products go through candle's `gemm` (threads, SIMD); small ones are
/// plain loops.
pub fn matmul2(m: usize, k: usize, n: usize, a: &[f32], b: &[f32]) -> Result<Vec<f32>> {
    if a.len() != m.saturating_mul(k) || b.len() != k.saturating_mul(n) {
        return err("matrix sizes do not fit");
    }
    if m == 0 || n == 0 || k == 0 {
        return Ok(vec![0.0; m * n]);
    }
    if m * n * k < 20_000 {
        let mut c = vec![0.0f32; m * n];
        for i in 0..m {
            for p in 0..k {
                let av = a[i * k + p];
                for j in 0..n {
                    c[i * n + j] += av * b[p * n + j];
                }
            }
        }
        return Ok(c);
    }
    let dev = candle_core::Device::Cpu;
    let ta = candle_core::Tensor::from_slice(a, (m, k), &dev).map_err(candle_err)?;
    let tb = candle_core::Tensor::from_slice(b, (k, n), &dev).map_err(candle_err)?;
    let c = ta.matmul(&tb).map_err(candle_err)?;
    c.flatten_all().and_then(|t| t.to_vec1::<f32>()).map_err(candle_err)
}

pub fn matmul(a: &Tensor, b: &Tensor) -> Result<Tensor> {
    let (ra, rb) = (a.shape.len(), b.shape.len());
    if ra < 2 || rb < 2 {
        return err("MatMul of a vector is not supported");
    }
    let (m, k, k2, n) = (a.shape[ra - 2], a.shape[ra - 1], b.shape[rb - 2], b.shape[rb - 1]);
    if k != k2 {
        return err(format!("MatMul of {:?} and {:?}", a.shape, b.shape));
    }
    let batch = broadcast_shape(&a.shape[..ra - 2], &b.shape[..rb - 2])?;
    let nb: usize = batch.iter().product();
    let (sa, sb) = (bstrides(&a.shape[..ra - 2], &batch), bstrides(&b.shape[..rb - 2], &batch));
    let bst = strides(&batch);
    let (av, bv) = (a.as_f()?, b.as_f()?);
    let mut shape = batch.clone();
    shape.extend([m, n]);
    count(&shape)?;
    let mut out = Vec::with_capacity(nb * m * n);
    for i in 0..nb {
        let (mut oa, mut ob, mut rem) = (0usize, 0usize, i);
        for (d, &s) in bst.iter().enumerate() {
            let idx = rem / s.max(1);
            rem %= s.max(1);
            oa += idx * sa[d];
            ob += idx * sb[d];
        }
        let asl = av.get(oa * m * k..(oa + 1) * m * k).ok_or_else(|| NnError("MatMul".into()))?;
        let bsl = bv.get(ob * k * n..(ob + 1) * k * n).ok_or_else(|| NnError("MatMul".into()))?;
        out.extend(matmul2(m, k, n, asl, bsl)?);
    }
    Tensor::f(shape, out)
}

/// The most values one im2col band holds (16 MB of f32).
const BAND_VALUES: usize = 4 << 20;

pub struct ConvParams {
    pub strides: [usize; 2],
    /// top, left, bottom, right
    pub pads: [usize; 4],
    pub dilations: [usize; 2],
    pub group: usize,
}

fn out_len(input: usize, pad: usize, dil: usize, k: usize, stride: usize) -> Result<usize> {
    let eff = dil.checked_mul(k.saturating_sub(1)).and_then(|v| v.checked_add(1));
    match (input.checked_add(pad), eff) {
        (Some(padded), Some(eff)) if padded >= eff && stride > 0 => Ok((padded - eff) / stride + 1),
        _ => err("a convolution larger than its input"),
    }
}

pub fn conv(x: &Tensor, w: &Tensor, bias: Option<&Tensor>, p: &ConvParams) -> Result<Tensor> {
    if x.shape.len() != 4 || w.shape.len() != 4 {
        return err("only 2-D convolutions are supported");
    }
    let (n, c, h, wd) = (x.shape[0], x.shape[1], x.shape[2], x.shape[3]);
    let (m, cg, kh, kw) = (w.shape[0], w.shape[1], w.shape[2], w.shape[3]);
    let g = p.group.max(1);
    if cg.checked_mul(g) != Some(c) || m % g != 0 {
        return err(format!("convolution of {:?} with weights {:?} in {g} groups", x.shape, w.shape));
    }
    let oh = out_len(h, p.pads[0] + p.pads[2], p.dilations[0], kh, p.strides[0])?;
    let ow = out_len(wd, p.pads[1] + p.pads[3], p.dilations[1], kw, p.strides[1])?;
    let shape = vec![n, m, oh, ow];
    let total = count(&shape)?;
    let (xv, wv) = (x.as_f()?, w.as_f()?);
    let bv = match bias {
        Some(b) => {
            let v = b.as_f()?;
            if v.len() != m {
                return err("convolution bias does not fit");
            }
            Some(v)
        }
        None => None,
    };
    let mut out = vec![0.0f32; total];
    let plane = oh * ow;
    let (sy, sx, dy, dx) = (p.strides[0], p.strides[1], p.dilations[0], p.dilations[1]);
    let (pt, pl) = (p.pads[0] as isize, p.pads[1] as isize);
    for b in 0..n {
        let xb = &xv[b * c * h * wd..(b + 1) * c * h * wd];
        let ob = &mut out[b * m * plane..(b + 1) * m * plane];
        if g == c && cg == 1 && m == c {
            // depthwise: one filter per channel
            ob.par_chunks_mut(plane.max(1)).enumerate().for_each(|(ch, o)| {
                let xc = &xb[ch * h * wd..(ch + 1) * h * wd];
                let wc = &wv[ch * kh * kw..(ch + 1) * kh * kw];
                let bias = bv.map_or(0.0, |v| v[ch]);
                for oy in 0..oh {
                    for ox in 0..ow {
                        let mut acc = bias;
                        for ky in 0..kh {
                            let iy = (oy * sy) as isize - pt + (ky * dy) as isize;
                            if iy < 0 || iy >= h as isize {
                                continue;
                            }
                            for kx in 0..kw {
                                let ix = (ox * sx) as isize - pl + (kx * dx) as isize;
                                if ix < 0 || ix >= wd as isize {
                                    continue;
                                }
                                acc += xc[iy as usize * wd + ix as usize] * wc[ky * kw + kx];
                            }
                        }
                        o[oy * ow + ox] = acc;
                    }
                }
            });
            continue;
        }
        let mg = m / g;
        let rows = cg * kh * kw;
        for gi in 0..g {
            let xg = &xb[gi * cg * h * wd..(gi + 1) * cg * h * wd];
            let wg = &wv[gi * mg * rows..(gi + 1) * mg * rows];
            let pointwise = kh == 1 && kw == 1 && sy == 1 && sx == 1 && pt == 0 && pl == 0;
            if pointwise {
                let res = matmul2(mg, rows, plane, wg, xg)?;
                ob[gi * mg * plane..(gi + 1) * mg * plane].copy_from_slice(&res);
            } else {
                // im2col in bands of output rows, so the column matrix stays a few million values
                let band = (BAND_VALUES / (rows.max(1) * ow.max(1))).clamp(1, oh.max(1));
                let mut y0 = 0;
                while y0 < oh {
                    let y1 = (y0 + band).min(oh);
                    let bp = (y1 - y0) * ow;
                    let mut cols = vec![0.0f32; count(&[rows, bp])?];
                    cols.par_chunks_mut(bp.max(1)).enumerate().for_each(|(row, dst)| {
                        let (ci, ky, kx) = (row / (kh * kw), (row / kw) % kh, row % kw);
                        let xc = &xg[ci * h * wd..(ci + 1) * h * wd];
                        for oy in y0..y1 {
                            let iy = (oy * sy) as isize - pt + (ky * dy) as isize;
                            if iy < 0 || iy >= h as isize {
                                continue;
                            }
                            for ox in 0..ow {
                                let ix = (ox * sx) as isize - pl + (kx * dx) as isize;
                                if ix >= 0 && ix < wd as isize {
                                    dst[(oy - y0) * ow + ox] = xc[iy as usize * wd + ix as usize];
                                }
                            }
                        }
                    });
                    let res = matmul2(mg, rows, bp, wg, &cols)?;
                    for mi in 0..mg {
                        let dst0 = (gi * mg + mi) * plane + y0 * ow;
                        let (Some(dst), Some(src)) = (ob.get_mut(dst0..dst0 + bp), res.get(mi * bp..(mi + 1) * bp)) else {
                            return err("convolution output does not fit");
                        };
                        dst.copy_from_slice(src);
                    }
                    y0 = y1;
                }
            }
        }
        if let Some(bv) = bv {
            ob.par_chunks_mut(plane.max(1)).enumerate().for_each(|(ch, o)| o.iter_mut().for_each(|v| *v += bv[ch]));
        }
    }
    Tensor::f(shape, out)
}

pub fn conv_transpose(x: &Tensor, w: &Tensor, bias: Option<&Tensor>, strides: [usize; 2], pads: [usize; 4], out_pad: [usize; 2]) -> Result<Tensor> {
    if x.shape.len() != 4 || w.shape.len() != 4 {
        return err("only 2-D transposed convolutions are supported");
    }
    let (n, c, h, wd) = (x.shape[0], x.shape[1], x.shape[2], x.shape[3]);
    let (wc, m, kh, kw) = (w.shape[0], w.shape[1], w.shape[2], w.shape[3]);
    if wc != c {
        return err("transposed convolution weights do not fit");
    }
    let dimension = |inp: usize, k: usize, s: usize, p0: usize, p1: usize, op: usize| -> Result<usize> {
        let full = inp.saturating_sub(1).saturating_mul(s).saturating_add(k).saturating_add(op);
        full.checked_sub(p0 + p1).filter(|&v| v > 0).map_or_else(|| err("a transposed convolution with no output"), Ok)
    };
    let oh = dimension(h, kh, strides[0], pads[0], pads[2], out_pad[0])?;
    let ow = dimension(wd, kw, strides[1], pads[1], pads[3], out_pad[1])?;
    let shape = vec![n, m, oh, ow];
    let total = count(&shape)?;
    let (xv, wv) = (x.as_f()?, w.as_f()?);
    let bv = bias.map(Tensor::as_f).transpose()?;
    if bv.is_some_and(|v| v.len() != m) {
        return err("transposed convolution bias does not fit");
    }
    let kk = kh * kw;
    // wt[(m, ky, kx), c] = w[c, m, ky, kx]
    let mut wt = vec![0.0f32; count(&[m * kk, c])?];
    for ci in 0..c {
        for r in 0..m * kk {
            wt[r * c + ci] = wv[ci * m * kk + r];
        }
    }
    let mut out = vec![0.0f32; total];
    for b in 0..n {
        let xb = &xv[b * c * h * wd..(b + 1) * c * h * wd];
        let cols = matmul2(m * kk, c, h * wd, &wt, xb)?;
        let ob = &mut out[b * m * oh * ow..(b + 1) * m * oh * ow];
        ob.par_chunks_mut(oh * ow).enumerate().for_each(|(mi, o)| {
            let bias = bv.map_or(0.0, |v| v[mi]);
            o.iter_mut().for_each(|v| *v = bias);
            for ky in 0..kh {
                for kx in 0..kw {
                    let r = mi * kk + ky * kw + kx;
                    let row = &cols[r * h * wd..(r + 1) * h * wd];
                    for iy in 0..h {
                        let oy = (iy * strides[0] + ky) as isize - pads[0] as isize;
                        if oy < 0 || oy >= oh as isize {
                            continue;
                        }
                        for ix in 0..wd {
                            let ox = (ix * strides[1] + kx) as isize - pads[1] as isize;
                            if ox >= 0 && ox < ow as isize {
                                o[oy as usize * ow + ox as usize] += row[iy * wd + ix];
                            }
                        }
                    }
                }
            }
        });
    }
    Tensor::f(shape, out)
}

pub fn batch_norm(x: &Tensor, scale: &Tensor, b: &Tensor, mean: &Tensor, var: &Tensor, eps: f32) -> Result<Tensor> {
    let c = dim(&x.shape, 1)?;
    let (s, bb, mu, va) = (scale.as_f()?, b.as_f()?, mean.as_f()?, var.as_f()?);
    if [s.len(), bb.len(), mu.len(), va.len()].iter().any(|&l| l != c) {
        return err("BatchNormalization parameters do not fit");
    }
    let inner: usize = x.shape[2..].iter().product();
    let mut out = x.as_f()?.to_vec();
    if inner > 0 {
        out.par_chunks_mut(inner).enumerate().for_each(|(i, o)| {
            let ch = i % c;
            let k = s[ch] / (va[ch] + eps).sqrt();
            let off = bb[ch] - mu[ch] * k;
            o.iter_mut().for_each(|v| *v = *v * k + off);
        });
    }
    Tensor::f(x.shape.clone(), out)
}

/// `Resize` of an NCHW tensor in its two spatial dimensions. `mode`: `nearest` or `linear`; `coord`: `asymmetric`,
/// `half_pixel` or `pytorch_half_pixel`. `scales`: the scale factors when the model gives them (else out / in).
pub fn resize(x: &Tensor, out_hw: (usize, usize), scales: Option<(f32, f32)>, mode: &str, coord: &str) -> Result<Tensor> {
    if x.shape.len() != 4 {
        return err("only NCHW tensors can be resized");
    }
    if coord != "asymmetric" && coord != "half_pixel" && coord != "pytorch_half_pixel" {
        return err(format!("Resize coordinate mode {coord} is not supported"));
    }
    let (n, c, h, w) = (x.shape[0], x.shape[1], x.shape[2], x.shape[3]);
    let (oh, ow) = out_hw;
    let shape = vec![n, c, oh, ow];
    let total = count(&shape)?;
    if (h == 0 || w == 0) && total > 0 {
        return err("cannot resize an empty image");
    }
    let (sy, sx) = scales.unwrap_or((oh as f32 / h.max(1) as f32, ow as f32 / w.max(1) as f32));
    let linear = mode == "linear";
    let map = |o: usize, out_len: usize, in_len: usize, scale: f32| -> f32 {
        let v = match coord {
            "asymmetric" => o as f32 / scale,
            "pytorch_half_pixel" if out_len <= 1 => 0.0,
            _ => (o as f32 + 0.5) / scale - 0.5,
        };
        v.clamp(if linear { 0.0 } else { f32::MIN }, in_len.saturating_sub(1) as f32)
    };
    let xv = x.as_f()?;
    let mut out = vec![0.0f32; total];
    if total == 0 {
        return Tensor::f(shape, out);
    }
    match mode {
        "nearest" => {
            let ys: Vec<usize> = (0..oh).map(|o| map(o, oh, h, sy).floor().max(0.0) as usize).collect();
            let xs: Vec<usize> = (0..ow).map(|o| map(o, ow, w, sx).floor().max(0.0) as usize).collect();
            out.par_chunks_mut(oh * ow).enumerate().for_each(|(pl, o)| {
                let src = &xv[pl * h * w..(pl + 1) * h * w];
                for (y, &iy) in ys.iter().enumerate() {
                    for (xq, &ix) in xs.iter().enumerate() {
                        o[y * ow + xq] = src[iy.min(h - 1) * w + ix.min(w - 1)];
                    }
                }
            });
        }
        "linear" => {
            let tap = |o: usize, out_len: usize, in_len: usize, s: f32| {
                let f = map(o, out_len, in_len, s);
                let i0 = f.floor() as usize;
                (i0.min(in_len - 1), (i0 + 1).min(in_len - 1), f - i0 as f32)
            };
            let ys: Vec<_> = (0..oh).map(|o| tap(o, oh, h, sy)).collect();
            let xs: Vec<_> = (0..ow).map(|o| tap(o, ow, w, sx)).collect();
            out.par_chunks_mut(oh * ow).enumerate().for_each(|(pl, o)| {
                let src = &xv[pl * h * w..(pl + 1) * h * w];
                for (y, &(y0, y1, fy)) in ys.iter().enumerate() {
                    for (xq, &(x0, x1, fx)) in xs.iter().enumerate() {
                        let top = src[y0 * w + x0] * (1.0 - fx) + src[y0 * w + x1] * fx;
                        let bot = src[y1 * w + x0] * (1.0 - fx) + src[y1 * w + x1] * fx;
                        o[y * ow + xq] = top * (1.0 - fy) + bot * fy;
                    }
                }
            });
        }
        m => return err(format!("Resize mode {m} is not supported")),
    }
    Tensor::f(shape, out)
}
