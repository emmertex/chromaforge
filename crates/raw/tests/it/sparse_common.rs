//! What the byte-range planner's tests share: a TIFF writer that lays a file out byte by byte (classic and BigTIFF, either
//! byte order, with entries a reader must drop), the plan driver that loads what a plan asks for, and what a header
//! probe and a preview consumer observe of a buffer (so a partly loaded one can be compared with the whole file).

use lcc_raw::sparse::{HeaderPlan, Ranges, header_plan, preview_plan};

pub const KIB: u64 = 1024;

/// The values of one directory entry, encoded in the file's byte order when written.
#[derive(Clone, Debug)]
pub enum Val {
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    U64(Vec<u64>),
    /// The entry's value field exactly as an integer (an offset, or an inline value), whatever count and type say.
    Field(u64),
}

/// One directory entry: a tag, a field type number (a number the reader may not know), a count and its values.
#[derive(Clone, Debug)]
pub struct E {
    pub tag: u16,
    pub typ: u16,
    pub count: u64,
    pub val: Val,
    /// The reader drops this entry (an unknown type, a count that overflows, values past the file): its values are not
    /// among the bytes a walk of the file covers.
    pub dropped: bool,
}

pub const BYTE: u16 = 1;
pub const ASCII: u16 = 2;
pub const SHORT: u16 = 3;
pub const LONG: u16 = 4;
pub const RATIONAL: u16 = 5;
pub const DOUBLE: u16 = 12;
pub const LONG8: u16 = 16;

impl E {
    pub fn bytes(tag: u16, typ: u16, v: Vec<u8>) -> E {
        E { tag, typ, count: v.len() as u64, val: Val::U8(v), dropped: false }
    }

    pub fn short(tag: u16, v: &[u16]) -> E {
        E { tag, typ: SHORT, count: v.len() as u64, val: Val::U16(v.to_vec()), dropped: false }
    }

    pub fn long(tag: u16, v: &[u32]) -> E {
        E { tag, typ: LONG, count: v.len() as u64, val: Val::U32(v.to_vec()), dropped: false }
    }

    pub fn long8(tag: u16, v: &[u64]) -> E {
        E { tag, typ: LONG8, count: v.len() as u64, val: Val::U64(v.to_vec()), dropped: false }
    }

    /// An offset-sized pointer value of the file's own kind: `LONG` in a classic TIFF, `LONG8` in a BigTIFF.
    pub fn pointer(big: bool, tag: u16, v: &[u64]) -> E {
        if big { E::long8(tag, v) } else { E::long(tag, &v.iter().map(|&x| x as u32).collect::<Vec<_>>()) }
    }

    pub fn ascii(tag: u16, text: &str) -> E {
        let mut v = text.as_bytes().to_vec();
        v.push(0);
        E::bytes(tag, ASCII, v)
    }

    /// An entry whose type, count and value field are exactly these (a pointer past the file, a count that overflows).
    pub fn raw(tag: u16, typ: u16, count: u64, field: u64) -> E {
        E { tag, typ, count, val: Val::Field(field), dropped: true }
    }

    /// The entry as a reader drops it.
    pub fn dropped(mut self) -> E {
        self.dropped = true;
        self
    }

    /// The entry with a type number of its own (the values stay as written).
    pub fn typed(mut self, typ: u16) -> E {
        self.typ = typ;
        self
    }

    /// The entry with these value bytes and this count (the type stays).
    pub fn with_bytes(mut self, bytes: Vec<u8>, count: u64) -> E {
        self.val = Val::U8(bytes);
        self.count = count;
        self
    }

    /// The same entry claiming `count` values.
    pub fn counting(mut self, count: u64) -> E {
        self.count = count;
        self
    }
}

/// Where [`Tiff::write_ifd`] put a directory.
pub struct Written {
    /// The directory's table.
    pub at: u64,
    /// Where each entry's value bytes are: its tag and the absolute position of its inline field or out-of-line values.
    pub values: Vec<(u16, u64)>,
}

impl Written {
    pub fn value_at(&self, tag: u16) -> u64 {
        self.values.iter().find(|v| v.0 == tag).map(|v| v.1).unwrap_or_else(|| panic!("no entry {tag}"))
    }
}

/// A TIFF being laid out: directories and values are appended, offsets patched in afterwards.
pub struct Tiff {
    pub big: bool,
    pub be: bool,
    pub out: Vec<u8>,
    /// What a walk of the file's directories covers, as its author knows it: the header, every directory written with
    /// [`Tiff::write_ifd`] (table and next pointer), and the out-of-line values of its entries the reader keeps.
    pub covered: Vec<(u64, u64)>,
    /// The directories written with [`Tiff::write_ifd`]: the ones a reader visits.
    pub visited: Vec<u64>,
}

impl Tiff {
    /// The header of a TIFF whose first directory is the next thing written (see [`Tiff::set_first`] for another).
    pub fn new(big: bool, be: bool) -> Tiff {
        let mut t = Tiff { big, be, out: Vec::new(), covered: Vec::new(), visited: Vec::new() };
        t.out.extend_from_slice(if be { b"MM" } else { b"II" });
        if big {
            t.out.extend_from_slice(&t.u16(43));
            t.out.extend_from_slice(&t.u16(8));
            t.out.extend_from_slice(&t.u16(0));
            t.out.extend_from_slice(&t.u64(16));
        } else {
            t.out.extend_from_slice(&t.u16(42));
            t.out.extend_from_slice(&t.u32(8));
        }
        t.covered.push((0, t.len()));
        t
    }

    pub fn u16(&self, v: u16) -> [u8; 2] {
        if self.be { v.to_be_bytes() } else { v.to_le_bytes() }
    }

    pub fn u32(&self, v: u32) -> [u8; 4] {
        if self.be { v.to_be_bytes() } else { v.to_le_bytes() }
    }

    pub fn u64(&self, v: u64) -> [u8; 8] {
        if self.be { v.to_be_bytes() } else { v.to_le_bytes() }
    }

    /// An offset field: 4 bytes in a classic TIFF, 8 in a BigTIFF.
    pub fn offset_bytes(&self, v: u64) -> Vec<u8> {
        if self.big { self.u64(v).to_vec() } else { self.u32(v as u32).to_vec() }
    }

    pub fn len(&self) -> u64 {
        self.out.len() as u64
    }

    /// The bytes a complete walk of the file covers ([`Tiff::covered`]).
    pub fn expected(&self) -> Ranges {
        let mut r = Ranges::new();
        r.extend(self.covered.iter().copied());
        r
    }

    pub fn set_first(&mut self, off: u64) {
        let at = if self.big { 8 } else { 4 };
        let b = self.offset_bytes(off);
        self.patch(at, &b);
    }

    pub fn patch(&mut self, at: u64, bytes: &[u8]) {
        let at = at as usize;
        self.out[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// Zero-fill to an even length (every table and value starts on one).
    pub fn pad_even(&mut self) {
        if self.out.len() % 2 == 1 {
            self.out.push(0);
        }
    }

    /// `bytes` at the next even position; where it starts.
    pub fn append(&mut self, bytes: &[u8]) -> u64 {
        self.pad_even();
        let at = self.len();
        self.out.extend_from_slice(bytes);
        at
    }

    /// Zero-fill up to `len` bytes.
    pub fn zero_to(&mut self, len: u64) {
        assert!(len >= self.len(), "the file is already {} bytes", self.len());
        self.out.resize(len as usize, 0);
    }

    fn encode(&self, v: &Val) -> Vec<u8> {
        match v {
            Val::U8(v) => v.clone(),
            Val::U16(v) => v.iter().flat_map(|&x| self.u16(x)).collect(),
            Val::U32(v) => v.iter().flat_map(|&x| self.u32(x)).collect(),
            Val::U64(v) => v.iter().flat_map(|&x| self.u64(x)).collect(),
            Val::Field(f) => self.offset_bytes(*f),
        }
    }

    /// A directory: its table, then the values that do not fit an entry's value field. `entries` are written in the
    /// order given (a reader sorts them). Returns where it all went.
    pub fn write_ifd(&mut self, entries: &[E], next: u64) -> Written {
        self.write_ifd_as(entries, next, true)
    }

    /// [`Tiff::write_ifd`] for a directory nothing points at that a reader follows: not among the ones visited or covered.
    pub fn write_ifd_unvisited(&mut self, entries: &[E], next: u64) -> Written {
        self.write_ifd_as(entries, next, false)
    }

    fn write_ifd_as(&mut self, entries: &[E], next: u64, visited: bool) -> Written {
        self.pad_even();
        let at = self.len();
        let (head, entry, inline) = if self.big { (8u64, 20u64, 8u64) } else { (2, 12, 4) };
        let table_end = at + head + entry * entries.len() as u64 + inline;
        let mut values_at = table_end;
        let mut out_of_line: Vec<u8> = Vec::new();
        let mut table: Vec<u8> = if self.big { self.u64(entries.len() as u64).to_vec() } else { self.u16(entries.len() as u16).to_vec() };
        let mut positions = Vec::new();
        for (i, e) in entries.iter().enumerate() {
            table.extend_from_slice(&self.u16(e.tag));
            table.extend_from_slice(&self.u16(e.typ));
            table.extend_from_slice(&if self.big { self.u64(e.count).to_vec() } else { self.u32(e.count as u32).to_vec() });
            let field_pos = at + head + entry * i as u64 + if self.big { 12 } else { 8 };
            let mut bytes = self.encode(&e.val);
            let fits = match e.val {
                Val::Field(_) => true,
                _ => bytes.len() as u64 <= inline,
            };
            if fits {
                bytes.resize(inline as usize, 0);
                positions.push((e.tag, field_pos));
                table.extend_from_slice(&bytes);
            } else {
                if values_at % 2 == 1 {
                    out_of_line.push(0);
                    values_at += 1;
                }
                positions.push((e.tag, values_at));
                table.extend_from_slice(&self.offset_bytes(values_at));
                if visited && !e.dropped {
                    self.covered.push((values_at, values_at + bytes.len() as u64));
                }
                values_at += bytes.len() as u64;
                out_of_line.extend_from_slice(&bytes);
            }
        }
        table.extend_from_slice(&self.offset_bytes(next));
        debug_assert_eq!(at + table.len() as u64, table_end);
        self.out.extend_from_slice(&table);
        self.out.extend_from_slice(&out_of_line);
        if visited {
            self.covered.push((at, table_end));
            self.visited.push(at);
        }
        Written { at, values: positions }
    }

    /// The size [`Tiff::write_ifd`] gives `entries` (table and out-of-line values), for laying out what follows: the same
    /// wherever it is written, a directory starting on an even position.
    pub fn ifd_size(&self, entries: &[E]) -> u64 {
        let mut scratch = Tiff { big: self.big, be: self.be, out: Vec::new(), covered: Vec::new(), visited: Vec::new() };
        scratch.write_ifd(entries, 0);
        scratch.len()
    }
}

/// The tags of a minimal DNG's raw image: `strips` (offset, byte count) in a single IFD, one row per strip.
pub fn dng_ifd_entries(big: bool, photometric: u16, strips: &[(u64, u64)]) -> Vec<E> {
    let rows = strips.len() as u32;
    let offsets: Vec<u64> = strips.iter().map(|s| s.0).collect();
    let counts: Vec<u64> = strips.iter().map(|s| s.1).collect();
    vec![
        E::long(254, &[0]),
        E::long(256, &[1]),
        E::long(257, &[rows]),
        E::short(258, &[16]),
        E::short(259, &[1]),
        E::short(262, &[photometric]),
        E::pointer(big, 273, &offsets),
        E::long(278, &[1]),
        E::pointer(big, 279, &counts),
        E::bytes(50706, BYTE, vec![1, 4, 0, 0]),
    ]
}

/// What running a plan to its end gave.
pub struct Run {
    pub plan: HeaderPlan,
    /// The buffer: the file's bytes where loaded, `fill` elsewhere.
    pub buf: Vec<u8>,
    pub loaded: Ranges,
    pub rounds: usize,
}

/// Run `plan_fn` as the importer and the preview loader do: the file's first `prefix` bytes are loaded, then what the plan
/// names, until it says Ready or Whole. Every round's ranges are loaded in one merge. The buffer's other bytes are `fill`.
pub fn run_with(file: &[u8], prefix: u64, fill: u8, plan_fn: impl Fn(&[u8], &Ranges) -> HeaderPlan) -> Run {
    let mut buf = vec![fill; file.len()];
    let mut loaded = Ranges::new();
    let prefix = prefix.min(file.len() as u64) as usize;
    buf[..prefix].copy_from_slice(&file[..prefix]);
    loaded.insert(0, prefix as u64);
    for round in 1..=32 {
        match plan_fn(&buf, &loaded) {
            HeaderPlan::Need(r) => {
                for &(a, b) in r.spans() {
                    assert!(!loaded.overlaps(a, b), "asked again for {a}..{b}");
                    // (no range of a plan lies past the file: a loader that reads what it names is never asked for bytes that
                    // do not exist)
                    assert!(a < b && b <= file.len() as u64, "asked for {a}..{b} of a file of {} bytes", file.len());
                    buf[a as usize..b as usize].copy_from_slice(&file[a as usize..b as usize]);
                }
                loaded.extend(r.spans().iter().copied());
            }
            done => return Run { plan: done, buf, loaded, rounds: round },
        }
    }
    panic!("no answer after 32 rounds");
}

pub fn run(file: &[u8], prefix: u64, fill: u8) -> Run {
    run_with(file, prefix, fill, header_plan)
}

pub fn run_preview(file: &[u8], prefix: u64, fill: u8) -> Run {
    run_with(file, prefix, fill, preview_plan)
}

/// A digest of a byte string (FNV-1a), so what two previews are can be compared and printed without printing megabytes.
fn digest(b: &[u8]) -> (usize, u64) {
    (b.len(), b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3)))
}

/// Everything a consumer of the planner's buffer asks of it: the header probe and the metadata an import reads, the
/// embedded previews at several sizes with their colour space, and the sensor window.
#[derive(Debug, PartialEq)]
pub struct Seen {
    pub format: Option<lcc_raw::RawFormat>,
    pub info: String,
    pub meta: String,
    pub xmp: String,
    pub preview: Option<(usize, u64)>,
    pub covering: Vec<Option<(usize, u64)>>,
    pub color_space: Option<lcc_raw::PreviewColorSpace>,
    pub window: Option<lcc_raw::SensorWindow>,
}

pub fn observe(bytes: &[u8]) -> Seen {
    let info = lcc_raw::probe_info(bytes);
    let active = info.as_ref().map_or([0, 0], |i| [i.active_area.width, i.active_area.height]);
    Seen {
        format: lcc_raw::probe(bytes),
        info: format!("{info:?}"),
        meta: format!("{:?}", lcc_meta::extract(bytes)),
        xmp: format!("{:?}", lcc_meta::embedded(bytes).xmp),
        preview: lcc_raw::embedded_preview(bytes).as_deref().map(digest),
        covering: [1u32, 512, 1500, 100_000].iter().map(|&edge| lcc_raw::embedded_preview_covering(bytes, edge).as_deref().map(digest)).collect(),
        color_space: lcc_raw::embedded_preview_color_space(bytes),
        window: lcc_raw::sensor_window(bytes, active),
    }
}
