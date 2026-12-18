//! Memcomparable B-tree keys: an entry's key columns written once as bytes
//! whose memcmp order is the order of the index's comparators (DESC and
//! NULLS FIRST included), so the sorts, merges and range cuts compare bytes
//! instead of calling PostgreSQL's comparator.  Values PostgreSQL holds
//! equal get equal bytes, so a unique check compares bytes too.
//!
//! Each column is a NULL marker and, for a value, its bytes (inverted for
//! DESC).  Every column delimits itself, so a key that stops after its
//! first k columns (a pivot, a truncated separator) sorts below every key
//! that continues those columns: its missing columns are minus infinity.
//! An entry's key is followed by its TID (`tid_bytes`).

/// The value bytes of a column, by the comparator they follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `btint2cmp`
    Int2,
    /// `btint4cmp`; also `date_cmp` (DateADT is an int32)
    Int4,
    /// `btint8cmp`; also `time_cmp` (TimeADT) and `timestamp_cmp` /
    /// `timestamptz_cmp` (`timestamp_cmp_internal`), all int64
    Int8,
    /// `btfloat4cmp` (`float4_cmp_internal`)
    Float4,
    /// `btfloat8cmp` (`float8_cmp_internal`)
    Float8,
    /// `btboolcmp`
    Bool,
    /// `uuid_cmp` (`uuid_internal_cmp`: memcmp of the 16 bytes)
    Uuid,
    /// `byteacmp`, and `bttextcmp` under a C collation (`varstr_cmp`'s
    /// `collate_is_c` branch): memcmp of the common length, then the length
    Bytes,
    /// `numeric_cmp` (`cmp_numerics`)
    Numeric,
}

/// A key column: its kind and its place in the index's order.
#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub kind: Kind,
    pub desc: bool,
    pub nulls_first: bool,
}

/// A key column's value as the encoder reads it.
#[derive(Clone, Copy, Debug)]
pub enum Value<'a> {
    Null,
    /// an int2, int4, int8, date, time, timestamp or timestamptz
    Int(i64),
    Float4(f32),
    Float8(f64),
    Bool(bool),
    Uuid(&'a [u8; 16]),
    /// a bytea's or text's data, without the varlena header
    Bytes(&'a [u8]),
    /// a numeric as stored, after the varlena header: its `n_header` (or
    /// `n_sign_dscale` and `n_weight`) and its base-10000 digits
    Numeric(&'a [u8]),
}

/// The bytes of an entry's TID after its key.
pub const TID_LEN: usize = 6;

/// The kind of a key column whose B-tree comparison function (its operator
/// class's support function 1) is the built-in `proc`, by its pg_proc OID
/// (`pg_proc.dat`), or why the column has none.  `bttextcmp` (text and
/// varchar) has one only under a C collation, which only it asks about.
pub fn kind_of(proc: u32, collate_is_c: impl FnOnce() -> bool) -> Result<Kind, &'static str> {
    Ok(match proc {
        350 => Kind::Int2,
        // btint4cmp, date_cmp
        351 | 1092 => Kind::Int4,
        // btint8cmp, time_cmp, timestamp_cmp, timestamptz_cmp
        842 | 1107 | 2045 | 1314 => Kind::Int8,
        354 => Kind::Float4,
        355 => Kind::Float8,
        1693 => Kind::Bool,
        2960 => Kind::Uuid,
        // byteacmp, bttextcmp
        1954 => Kind::Bytes,
        360 if collate_is_c() => Kind::Bytes,
        360 => return Err("text under a collation other than C"),
        1769 => Kind::Numeric,
        _ => return Err("a comparison function without a memcomparable form"),
    })
}

/// The first 8 bytes of a key as one integer, zero-padded: comparing these
/// first and the whole keys on a tie is the keys' order, and most
/// comparisons end on the integer (PostgreSQL's abbreviated keys).
#[inline]
pub fn prefix(key: &[u8]) -> u64 {
    if let Some(head) = key.first_chunk::<8>() {
        return u64::from_be_bytes(*head);
    }
    let mut head = [0u8; 8];
    let n = key.len().min(8);
    head[..n].copy_from_slice(&key[..n]);
    u64::from_be_bytes(head)
}

/// `prefix` of a memcomparable key without its first column's NULL
/// marker, so that its first eight value bytes take part (all of an
/// int8's): a NULL first or last is 0 or `u64::MAX`, the marker's order.
/// These integers then the whole keys are still the keys' order.
#[inline]
pub fn key_prefix(key: &[u8]) -> u64 {
    match key.first() {
        None | Some(&NULL_FIRST) => 0,
        Some(&NOT_NULL) => prefix(&key[1..]),
        Some(_) => u64::MAX,
    }
}

// ApplySortComparator places NULLs by NULLS FIRST alone, whatever the direction
const NULL_FIRST: u8 = 0x00;
const NOT_NULL: u8 = 0x01;
const NULL_LAST: u8 = 0x02;

// cmp_numerics: -Inf < negatives < 0 < positives < +Inf < NaN (all NaNs equal)
const NUM_NEG_INF: u8 = 1;
const NUM_NEG: u8 = 2;
const NUM_ZERO: u8 = 3;
const NUM_POS: u8 = 4;
const NUM_POS_INF: u8 = 5;
const NUM_NAN: u8 = 6;

/// At least the bytes of a column of `kind`, NULL or not: for a varlena
/// kind (`is_varlena`) a value of `len` data bytes, for the others any
/// value whatever `len`.  A key is its columns one after another.
#[inline]
pub fn column_bound(kind: Kind, len: usize) -> usize {
    match kind {
        Kind::Int2 | Kind::Int4 | Kind::Int8 | Kind::Float8 => 9,
        Kind::Float4 => 5,
        Kind::Bool => 2,
        Kind::Uuid => 17,
        // each byte at most escaped, then the terminator
        Kind::Bytes => 3 + 2 * len,
        // the class, the weight, a u16 per stored digit, the terminator
        Kind::Numeric => 8 + len,
    }
}

impl Kind {
    /// Whether a value of the kind is a varlena, its bound its length's.
    #[inline]
    pub fn is_varlena(self) -> bool {
        matches!(self, Kind::Bytes | Kind::Numeric)
    }
}

/// Column `col` of `v` into the front of `out`, which holds at least
/// `column_bound` bytes: its length.
#[inline(always)]
pub fn write_column(col: &Column, v: Value, out: &mut [u8]) -> usize {
    debug_assert!(
        matches!(
            (col.kind, v),
            (_, Value::Null)
                | (Kind::Int2 | Kind::Int4 | Kind::Int8, Value::Int(_))
                | (Kind::Float4, Value::Float4(_))
                | (Kind::Float8, Value::Float8(_))
                | (Kind::Bool, Value::Bool(_))
                | (Kind::Uuid, Value::Uuid(_))
                | (Kind::Bytes, Value::Bytes(_))
                | (Kind::Numeric, Value::Numeric(_))
        ),
        "a {v:?} for a {:?} key column",
        col.kind
    );
    if let Value::Null = v {
        out[0] = if col.nulls_first {
            NULL_FIRST
        } else {
            NULL_LAST
        };
        return 1;
    }
    out[0] = NOT_NULL;
    // DESC inverts the value's bytes: every bit of the word at once
    let (m, body) = (0u128.wrapping_sub(col.desc as u128), &mut out[1..]);
    // by the value first: a caller that knows it leaves no branch here
    1 + match v {
        Value::Null => unreachable!(),
        Value::Int(x) => match col.kind {
            Kind::Int2 => put(body, (x as i16 as u16 ^ 0x8000 ^ m as u16).to_be_bytes()),
            Kind::Int4 => put(
                body,
                (x as i32 as u32 ^ 0x8000_0000 ^ m as u32).to_be_bytes(),
            ),
            Kind::Int8 => put(body, (x as u64 ^ (1 << 63) ^ m as u64).to_be_bytes()),
            kind => panic!("an integer for a {kind:?} key column"),
        },
        Value::Float4(x) => put(body, (float4_bits(x) ^ m as u32).to_be_bytes()),
        Value::Float8(x) => put(body, (float8_bits(x) ^ m as u64).to_be_bytes()),
        Value::Bool(x) => put(body, [x as u8 ^ m as u8]),
        Value::Uuid(x) => put(body, (u128::from_be_bytes(*x) ^ m).to_be_bytes()),
        Value::Bytes(x) => write_bytes(body, x, m as u8),
        Value::Numeric(x) => write_numeric(body, x, m as u8),
    }
}

/// `b` at the front of `out`: its length.
fn put<const N: usize>(out: &mut [u8], b: [u8; N]) -> usize {
    out[..N].copy_from_slice(&b);
    N
}

/// A TID after its entry's key: equal keys in ItemPointerCompare's order
/// (block, then offset, both unsigned), ascending in either direction.
/// The offset's top bit, above MaxOffsetNumber, says whether a key column
/// is NULL (`has_null`); equal keys share it, so it leaves their order be.
#[inline]
pub fn tid_bytes(block: u32, offset: u16, hasnull: bool) -> [u8; TID_LEN] {
    let offset = if hasnull { offset | 0x8000 } else { offset };
    let (b, o) = (block.to_be_bytes(), offset.to_be_bytes());
    [b[0], b[1], b[2], b[3], o[0], o[1]]
}

/// float4_cmp_internal's and float8_cmp_internal's order: every NaN one
/// value above +Inf, -0 = +0.
macro_rules! float_bits {
    ($name:ident, $f:ty, $u:ty, $nan:expr) => {
        fn $name(x: $f) -> $u {
            let b: $u = if x.is_nan() {
                $nan
            } else if x == 0.0 {
                0
            } else {
                x.to_bits()
            };
            let top: $u = 1 << (<$u>::BITS - 1);
            if b & top != 0 {
                !b
            } else {
                b ^ top
            }
        }
    };
}
float_bits!(float4_bits, f32, u32, 0x7fc0_0000);
float_bits!(float8_bits, f64, u64, 0x7ff8_0000_0000_0000);

/// memcmp order with the shorter first: each 0x00 as 0x00 0xFF, then 0x00 0x00.
#[inline]
fn write_bytes(out: &mut [u8], bytes: &[u8], m: u8) -> usize {
    const ONES: u64 = 0x0101_0101_0101_0101;
    let (n, mm) = (bytes.len(), ONES * u64::from(m));
    let zero_in = |v: u64| v.wrapping_sub(ONES) & !v & (ONES << 7) != 0;
    // until a 0x00, 8 bytes at a time as words, the last over the tail
    let words = bytes.as_chunks::<8>().0;
    let mut at = 0;
    if n >= 8 {
        at = words.len() * 8;
        for (i, w) in words.iter().enumerate() {
            let v = u64::from_ne_bytes(*w);
            if zero_in(v) {
                at = i * 8;
                break;
            }
            put(&mut out[i * 8..], (v ^ mm).to_ne_bytes());
        }
        let last = u64::from_ne_bytes(bytes[n - 8..].try_into().expect("8 bytes"));
        if at == words.len() * 8 && !zero_in(last) {
            put(&mut out[n - 8..], (last ^ mm).to_ne_bytes());
            at = n;
        }
    }
    // from the first 0x00 (or a short value), byte by byte
    let at = if at == n {
        n
    } else {
        at + escape(&mut out[at..], &bytes[at..], m)
    };
    at + put(&mut out[at..], [m, m])
}

/// `bytes`, each 0x00 followed by 0xFF, XORed with `m`: its length.
#[inline]
fn escape(out: &mut [u8], bytes: &[u8], m: u8) -> usize {
    let mut at = 0;
    for &b in bytes {
        out[at] = b ^ m;
        at += 1;
        if b == 0 {
            out[at] = 0xff ^ m;
            at += 1;
        }
    }
    at
}

/// cmp_numerics' order: the class, then for a nonzero value its weight and
/// digits without leading or trailing zero digits (the display scale does
/// not count), inverted for a negative one, ending in 0x0000.
fn write_numeric(out: &mut [u8], raw: &[u8], m: u8) -> usize {
    let header = u16::from_ne_bytes([raw[0], raw[1]]);
    // NUMERIC_SPECIAL: NaN 0xC000, +Inf 0xD000, -Inf 0xF000
    if header & 0xc000 == 0xc000 {
        let class = match header & 0xf000 {
            0xf000 => NUM_NEG_INF,
            0xd000 => NUM_POS_INF,
            _ => NUM_NAN,
        };
        return put(out, [class ^ m]);
    }
    let (neg, weight, at) = if header & 0x8000 != 0 {
        // NUMERIC_SHORT: sign 0x2000, weight sign 0x0040, weight 0x003F
        let w = (header & 0x003f) as i32;
        let w = if header & 0x0040 != 0 { w - 64 } else { w };
        (header & 0x2000 != 0, w, 2)
    } else {
        // the long form: n_sign_dscale (NUMERIC_NEG 0x4000), then n_weight
        let w = i16::from_ne_bytes([raw[2], raw[3]]) as i32;
        (header & 0x4000 != 0, w, 4)
    };
    let digit = |i: usize| i16::from_ne_bytes([raw[at + 2 * i], raw[at + 2 * i + 1]]);
    let n = (raw.len() - at) / 2;
    let first = (0..n).find(|&i| digit(i) != 0).unwrap_or(n);
    let end = (first..n)
        .rfind(|&i| digit(i) != 0)
        .map_or(first, |i| i + 1);
    if first == end {
        return put(out, [NUM_ZERO ^ m]);
    }
    let mut at = put(out, [if neg { NUM_NEG } else { NUM_POS } ^ m]);
    let body = m ^ if neg { 0xff } else { 0 };
    let weight = (weight - first as i32) as u32 ^ 0x8000_0000;
    let (body32, body16) = (u32::from(body) * 0x0101_0101, u16::from(body) * 0x0101);
    at += put(&mut out[at..], (weight ^ body32).to_be_bytes());
    for i in first..end {
        let d = (digit(i) as u16 + 1) ^ body16;
        at += put(&mut out[at..], d.to_be_bytes());
    }
    at + put(&mut out[at..], [body, body])
}

/// Whether a key column of the entry `entry` (a key and its TID) is NULL,
/// as `tid_bytes` noted it.
#[inline]
pub fn has_null(entry: &[u8]) -> bool {
    entry[entry.len() - 2] & 0x80 != 0
}
