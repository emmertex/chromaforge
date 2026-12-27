//! `.tflite` models written by hand, for the tests of this crate and of the code that loads models through it: any
//! graph of operators over float, int and live tensors, and objects that many tables point at, as a crafted file can.

pub const FLOAT32: u8 = 0;
pub const FLOAT16: u8 = 1;
pub const INT32: u8 = 2;

/// A flatbuffer value: a scalar in its table, or an object the table points at.
pub enum V {
    U8(u8),
    I32(i32),
    U32(u32),
    Ints(Vec<i32>),
    Bytes(Vec<u8>),
    Str(String),
    T(Vec<Option<V>>),
    Ts(Vec<Vec<Option<V>>>),
    /// The object at this index of [`flatbuffer`]'s `shared`: written once, pointed at by every use.
    Shared(usize),
}

struct Writer {
    out: Vec<u8>,
    shared: Vec<(usize, usize)>,
}

impl Writer {
    fn align(&mut self) {
        while !self.out.len().is_multiple_of(4) {
            self.out.push(0);
        }
    }

    fn patch(&mut self, at: usize, target: usize) {
        let off = (target.saturating_sub(at) as u32).to_le_bytes();
        if let Some(d) = self.out.get_mut(at..at + 4) {
            d.copy_from_slice(&off);
        }
    }

    fn table(&mut self, fields: &[Option<V>]) -> usize {
        self.align();
        let vt = self.out.len();
        let n = fields.len();
        self.out.extend(((4 + 2 * n) as u16).to_le_bytes());
        self.out.extend(((4 + 4 * n) as u16).to_le_bytes());
        for (i, f) in fields.iter().enumerate() {
            self.out.extend((if f.is_some() { 4 + 4 * i as u16 } else { 0 }).to_le_bytes());
        }
        self.align();
        let pos = self.out.len();
        self.out.extend(((pos - vt) as i32).to_le_bytes());
        let mut pending = Vec::new();
        for f in fields {
            let at = self.out.len();
            match f {
                None => self.out.extend([0; 4]),
                Some(V::U8(v)) => self.out.extend([*v, 0, 0, 0]),
                Some(V::I32(v)) => self.out.extend(v.to_le_bytes()),
                Some(V::U32(v)) => self.out.extend(v.to_le_bytes()),
                Some(V::Shared(i)) => {
                    self.out.extend([0; 4]);
                    self.shared.push((at, *i));
                }
                Some(v) => {
                    self.out.extend([0; 4]);
                    pending.push((at, v));
                }
            }
        }
        for (at, v) in pending {
            let target = self.object(v);
            self.patch(at, target);
        }
        pos
    }

    fn object(&mut self, v: &V) -> usize {
        self.align();
        let p = self.out.len();
        match v {
            V::Ints(xs) => {
                self.out.extend((xs.len() as u32).to_le_bytes());
                xs.iter().for_each(|x| self.out.extend(x.to_le_bytes()));
            }
            V::Bytes(b) => {
                self.out.extend((b.len() as u32).to_le_bytes());
                self.out.extend(b);
            }
            V::Str(s) => {
                self.out.extend((s.len() as u32).to_le_bytes());
                self.out.extend(s.as_bytes());
                self.out.push(0);
            }
            V::T(f) => return self.table(f),
            V::Ts(ts) => {
                self.out.extend((ts.len() as u32).to_le_bytes());
                let first = self.out.len();
                self.out.resize(first + 4 * ts.len(), 0);
                for (i, t) in ts.iter().enumerate() {
                    let target = self.table(t);
                    self.patch(first + 4 * i, target);
                }
            }
            // scalars live in their tables, and a shared object is named there
            V::U8(_) | V::I32(_) | V::U32(_) | V::Shared(_) => {}
        }
        p
    }
}

/// The file whose root table is `root`. `shared` objects are written after everything that points at them.
pub fn flatbuffer(root: &[Option<V>], shared: &[V]) -> Vec<u8> {
    let mut w = Writer { out: vec![0; 4], shared: Vec::new() };
    let r = w.table(root);
    w.patch(0, r);
    let at: Vec<usize> = shared.iter().map(|v| w.object(v)).collect();
    for (from, i) in std::mem::take(&mut w.shared) {
        if let Some(&target) = at.get(i) {
            w.patch(from, target);
        }
    }
    w.out
}

/// Where a tensor's data is.
pub enum Data {
    /// None: the tensor is a graph input, or an operator computes it.
    Live,
    Bytes(Vec<u8>),
    /// The buffer of the tensor at this index.
    SameAs(usize),
}

pub struct Tensor {
    pub shape: Vec<i32>,
    pub dtype: u8,
    pub data: Data,
    /// The tensor's name is the shared object at this index, rather than one of its own.
    pub shared_name: Option<usize>,
}

impl Tensor {
    pub fn new(shape: &[i32], dtype: u8, data: Data) -> Tensor {
        Tensor { shape: shape.to_vec(), dtype, data, shared_name: None }
    }

    /// A float32 tensor without data.
    pub fn live(shape: &[i32]) -> Tensor {
        Tensor::new(shape, FLOAT32, Data::Live)
    }

    pub fn floats(shape: &[i32], values: &[f32]) -> Tensor {
        Tensor::new(shape, FLOAT32, Data::Bytes(values.iter().flat_map(|v| v.to_le_bytes()).collect()))
    }

    pub fn ints(shape: &[i32], values: &[i32]) -> Tensor {
        Tensor::new(shape, INT32, Data::Bytes(values.iter().flat_map(|v| v.to_le_bytes()).collect()))
    }
}

pub struct Operator {
    pub code: i32,
    pub ins: Vec<i32>,
    pub outs: Vec<i32>,
    /// The options table with the union type it declares (0 declares none).
    pub options: Option<(u8, Vec<Option<V>>)>,
    /// The operand list is the shared object at this index, rather than `ins`.
    pub shared_ins: Option<usize>,
}

impl Operator {
    pub fn new(code: i32, ins: &[i32], out: i32) -> Operator {
        Operator { code, ins: ins.to_vec(), outs: vec![out], options: None, shared_ins: None }
    }

    /// With an options table that declares no union type.
    pub fn with(code: i32, ins: &[i32], out: i32, options: Vec<Option<V>>) -> Operator {
        Operator { options: Some((0, options)), ..Operator::new(code, ins, out) }
    }
}

/// The model of one subgraph: `tensors` (named `t0`, `t1`, ...), with `inputs`, `outputs` and `ops` over them.
pub fn model(tensors: Vec<Tensor>, inputs: &[i32], outputs: &[i32], ops: Vec<Operator>, shared: &[V]) -> Vec<u8> {
    let mut buffers: Vec<Vec<Option<V>>> = vec![vec![]];
    let mut buffer_of: Vec<u32> = Vec::with_capacity(tensors.len());
    let mut tables = Vec::with_capacity(tensors.len());
    for (i, t) in tensors.into_iter().enumerate() {
        let buffer = match t.data {
            Data::Live => 0,
            Data::SameAs(j) => buffer_of.get(j).copied().unwrap_or(0),
            Data::Bytes(b) => {
                buffers.push(vec![Some(V::Bytes(b))]);
                (buffers.len() - 1) as u32
            }
        };
        buffer_of.push(buffer);
        let name = t.shared_name.map_or_else(|| V::Str(format!("t{i}")), V::Shared);
        tables.push(vec![Some(V::Ints(t.shape)), Some(V::U8(t.dtype)), Some(V::U32(buffer)), Some(name)]);
    }
    let mut codes: Vec<i32> = Vec::new();
    let mut operators = Vec::with_capacity(ops.len());
    for o in ops {
        let at = codes.iter().position(|&c| c == o.code).unwrap_or_else(|| {
            codes.push(o.code);
            codes.len() - 1
        });
        let (tag, table) = match o.options {
            Some((tag, table)) => (Some(V::U8(tag)), Some(V::T(table))),
            None => (None, None),
        };
        let ins = o.shared_ins.map_or_else(|| V::Ints(o.ins), V::Shared);
        operators.push(vec![Some(V::U32(at as u32)), Some(ins), Some(V::Ints(o.outs)), tag, table]);
    }
    let graph = vec![Some(V::Ts(tables)), Some(V::Ints(inputs.to_vec())), Some(V::Ints(outputs.to_vec())), Some(V::Ts(operators))];
    let codes = codes.into_iter().map(operator_code).collect();
    flatbuffer(&[Some(V::U32(3)), Some(V::Ts(codes)), Some(V::Ts(vec![graph])), Some(V::Str("test".into())), Some(V::Ts(buffers))], shared)
}

/// An `OperatorCode` table for the builtin operator `code`.
pub fn operator_code(code: i32) -> Vec<Option<V>> {
    vec![Some(V::U8(code.min(127) as u8)), None, Some(V::I32(1)), Some(V::I32(code))]
}
