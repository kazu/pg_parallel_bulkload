use std::cmp::Ordering;

use ppbl_ring::memkey::{self, Column, Kind, Value};

/// xorshift64*: a fixed sequence for the random values.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A test value that owns its bytes.
#[derive(Clone, Debug)]
enum Owned {
    Null,
    Int(i64),
    Float4(f32),
    Float8(f64),
    Bool(bool),
    Uuid([u8; 16]),
    Bytes(Vec<u8>),
    /// the numeric's bytes after the varlena header, and its value for the reference
    Numeric(Vec<u8>, Dec),
}

impl Owned {
    fn value(&self) -> Value<'_> {
        match self {
            Owned::Null => Value::Null,
            Owned::Int(v) => Value::Int(*v),
            Owned::Float4(v) => Value::Float4(*v),
            Owned::Float8(v) => Value::Float8(*v),
            Owned::Bool(v) => Value::Bool(*v),
            Owned::Uuid(v) => Value::Uuid(v),
            Owned::Bytes(v) => Value::Bytes(v),
            Owned::Numeric(raw, _) => Value::Numeric(raw),
        }
    }
}

/// A numeric's value for the reference: NaN, ±Inf, or sign and base-10 digits
/// with the position of the decimal point.
#[derive(Clone, Debug)]
enum Dec {
    NegInf,
    Finite {
        neg: bool,
        int: String,
        frac: String,
    },
    PosInf,
    NaN,
}

/// The value of base-10000 `digits` with `weight` as its base-10 integer and
/// fraction parts, without leading or trailing zeros.
fn decimal(neg: bool, weight: i16, digits: &[i16]) -> Dec {
    let (mut int, mut frac) = (String::new(), String::new());
    let first = weight as i32;
    let last = (weight as i32 - digits.len() as i32 + 1).min(0);
    for w in (last..=first.max(0)).rev() {
        let i = first - w;
        let d = if i >= 0 && (i as usize) < digits.len() {
            digits[i as usize]
        } else {
            0
        };
        let s = format!("{d:04}");
        if w >= 0 {
            int.push_str(&s);
        } else {
            frac.push_str(&s);
        }
    }
    let int = int.trim_start_matches('0').to_string();
    let frac = frac.trim_end_matches('0').to_string();
    let zero = int.is_empty() && frac.is_empty();
    Dec::Finite {
        neg: neg && !zero,
        int,
        frac,
    }
}

fn dec_cmp(a: &Dec, b: &Dec) -> Ordering {
    let rank = |d: &Dec| match d {
        Dec::NegInf => 0,
        Dec::Finite { .. } => 1,
        Dec::PosInf => 2,
        Dec::NaN => 3,
    };
    match (a, b) {
        (
            Dec::Finite {
                neg: na,
                int: ia,
                frac: fa,
            },
            Dec::Finite {
                neg: nb,
                int: ib,
                frac: fb,
            },
        ) => {
            let zero = |i: &String, f: &String| i.is_empty() && f.is_empty();
            let sign = |n: bool, i: &String, f: &String| {
                if zero(i, f) {
                    0
                } else if n {
                    -1
                } else {
                    1
                }
            };
            let (sa, sb) = (sign(*na, ia, fa), sign(*nb, ib, fb));
            if sa != sb {
                return sa.cmp(&sb);
            }
            let mag = ia
                .len()
                .cmp(&ib.len())
                .then_with(|| ia.cmp(ib))
                .then_with(|| fa.cmp(fb));
            if sa < 0 {
                mag.reverse()
            } else {
                mag
            }
        }
        _ => rank(a).cmp(&rank(b)),
    }
}

/// A numeric as PostgreSQL stores it after the varlena header: the short
/// form when `short` (and the weight fits), else the long one.
fn numeric(neg: bool, weight: i16, dscale: u16, digits: &[i16], short: bool) -> Owned {
    let mut raw = Vec::new();
    if short && (-64..64).contains(&weight) && dscale < 64 {
        let mut h: u16 = 0x8000 | (dscale << 7);
        if neg {
            h |= 0x2000;
        }
        if weight < 0 {
            h |= 0x0040;
        }
        h |= (weight as u16) & 0x003f;
        raw.extend_from_slice(&h.to_ne_bytes());
    } else {
        let h: u16 = if neg { 0x4000 } else { 0 } | dscale;
        raw.extend_from_slice(&h.to_ne_bytes());
        raw.extend_from_slice(&weight.to_ne_bytes());
    }
    for d in digits {
        raw.extend_from_slice(&d.to_ne_bytes());
    }
    Owned::Numeric(raw, decimal(neg, weight, digits))
}

fn special(header: u16, dec: Dec) -> Owned {
    Owned::Numeric(header.to_ne_bytes().to_vec(), dec)
}

/// The reference order of two values of one column, as PostgreSQL's
/// comparator and ApplySortComparator place them.
fn ref_cmp(col: &Column, a: &Owned, b: &Owned) -> Ordering {
    let c = match (a, b) {
        (Owned::Null, Owned::Null) => return Ordering::Equal,
        (Owned::Null, _) => {
            return if col.nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (_, Owned::Null) => {
            return if col.nulls_first {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (Owned::Int(x), Owned::Int(y)) => x.cmp(y),
        (Owned::Float4(x), Owned::Float4(y)) => float_cmp(*x as f64, *y as f64),
        (Owned::Float8(x), Owned::Float8(y)) => float_cmp(*x, *y),
        (Owned::Bool(x), Owned::Bool(y)) => x.cmp(y),
        (Owned::Uuid(x), Owned::Uuid(y)) => x.cmp(y),
        (Owned::Bytes(x), Owned::Bytes(y)) => x.cmp(y),
        (Owned::Numeric(_, x), Owned::Numeric(_, y)) => dec_cmp(x, y),
        _ => panic!("values of different kinds"),
    };
    if col.desc {
        c.reverse()
    } else {
        c
    }
}

/// float8_cmp_internal: NaNs equal and above everything, -0 = +0.
fn float_cmp(x: f64, y: f64) -> Ordering {
    match (x.is_nan(), y.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => x.partial_cmp(&y).expect("not NaN"),
    }
}

fn ref_key_cmp(cols: &[Column], a: &[Owned], b: &[Owned]) -> Ordering {
    for (i, col) in cols.iter().enumerate() {
        let c = ref_cmp(col, &a[i], &b[i]);
        if c != Ordering::Equal {
            return c;
        }
    }
    Ordering::Equal
}

fn key(cols: &[Column], row: &[Owned]) -> Vec<u8> {
    let mut out = Vec::new();
    for (col, v) in cols.iter().zip(row) {
        let v = v.value();
        let len = match v {
            Value::Bytes(x) | Value::Numeric(x) => x.len(),
            _ => 0,
        };
        let bound = memkey::column_bound(col.kind, len);
        let mut column = vec![0xa5u8; bound];
        let len = memkey::write_column(col, v, &mut column);
        assert!(len <= bound, "a column within its bound");
        out.extend_from_slice(&column[..len]);
    }
    out
}

fn boundaries(kind: Kind) -> Vec<Owned> {
    let ints = |min: i64, max: i64| {
        [min, min + 1, -1000, -1, 0, 1, 1000, max - 1, max]
            .into_iter()
            .map(Owned::Int)
            .collect::<Vec<_>>()
    };
    let mut v = match kind {
        Kind::Int2 => ints(i16::MIN as i64, i16::MAX as i64),
        Kind::Int4 => ints(i32::MIN as i64, i32::MAX as i64),
        Kind::Int8 => ints(i64::MIN, i64::MAX),
        Kind::Float4 => [
            f32::NEG_INFINITY,
            f32::MIN,
            -1.5,
            -f32::MIN_POSITIVE,
            -1e-45,
            -0.0,
            0.0,
            1e-45,
            f32::MIN_POSITIVE,
            1.5,
            f32::MAX,
            f32::INFINITY,
            f32::NAN,
            -f32::NAN,
            f32::from_bits(0x7fc0_0001),
        ]
        .into_iter()
        .map(Owned::Float4)
        .collect(),
        Kind::Float8 => [
            f64::NEG_INFINITY,
            f64::MIN,
            -1.5,
            -f64::MIN_POSITIVE,
            -5e-324,
            -0.0,
            0.0,
            5e-324,
            f64::MIN_POSITIVE,
            1.5,
            f64::MAX,
            f64::INFINITY,
            f64::NAN,
            -f64::NAN,
            f64::from_bits(0x7ff8_0000_0000_0001),
        ]
        .into_iter()
        .map(Owned::Float8)
        .collect(),
        Kind::Bool => vec![Owned::Bool(false), Owned::Bool(true)],
        Kind::Uuid => vec![
            Owned::Uuid([0; 16]),
            Owned::Uuid([0xff; 16]),
            Owned::Uuid([0x7f; 16]),
            Owned::Uuid([0x80; 16]),
        ],
        Kind::Bytes => [
            &b""[..],
            b"\0",
            b"\0\0",
            b"\0\x01",
            b"\x01",
            b"\xff",
            b"\xff\xff",
            b"\xff\0",
            b"a",
            b"a\0",
            b"a\0b",
            b"ab",
            b"a\xff",
        ]
        .into_iter()
        .map(|b| Owned::Bytes(b.to_vec()))
        .collect(),
        Kind::Numeric => vec![
            special(0xf000, Dec::NegInf),
            special(0xd000, Dec::PosInf),
            special(0xc000, Dec::NaN),
            numeric(false, 0, 0, &[], true),
            numeric(true, 0, 0, &[], false),
            numeric(false, 0, 1, &[1], true),
            numeric(false, 0, 2, &[1, 0], false),
            numeric(false, 1, 0, &[0, 1], false),
            numeric(true, 0, 0, &[1], true),
            numeric(true, 0, 3, &[1, 0, 0], false),
            numeric(false, -1, 4, &[5000], true),
            numeric(true, -1, 4, &[5000], false),
            numeric(false, 0, 4, &[1, 5000], true),
            numeric(false, 0, 4, &[1, 5001], false),
            numeric(false, 1, 0, &[1, 0], true),
            numeric(false, 1, 0, &[9999, 9999], true),
            numeric(false, 1000, 0, &[1], false),
            numeric(true, 1000, 0, &[1], false),
            numeric(false, -1000, 1000, &[1], false),
            numeric(false, 63, 0, &[1], true),
            numeric(false, -64, 0, &[1], true),
        ],
    };
    v.push(Owned::Null);
    v
}

fn random(kind: Kind, rng: &mut Rng) -> Owned {
    match kind {
        Kind::Int2 => Owned::Int(rng.next() as i16 as i64),
        Kind::Int4 => Owned::Int(rng.next() as i32 as i64),
        Kind::Int8 => Owned::Int(rng.next() as i64),
        // a few bit patterns repeat often enough to make equal values
        Kind::Float4 => Owned::Float4(f32::from_bits(rng.next() as u32 % 64 * 0x0101_0101)),
        Kind::Float8 => Owned::Float8(f64::from_bits(if rng.below(2) == 0 {
            rng.next()
        } else {
            rng.below(64) * 0x0101_0101_0101_0101
        })),
        Kind::Bool => Owned::Bool(rng.below(2) == 1),
        Kind::Uuid => {
            let mut u = [0u8; 16];
            for b in &mut u {
                *b = rng.below(3) as u8 * 0x7f;
            }
            Owned::Uuid(u)
        }
        Kind::Bytes => {
            // short ones dense with 0x00, longer ones (past a word) with one now and then
            let (len, zeros) = if rng.below(3) == 0 {
                (rng.below(40) as usize, 16)
            } else {
                (rng.below(6) as usize, 5)
            };
            Owned::Bytes(
                (0..len)
                    .map(|_| match rng.below(zeros) {
                        0 => 0,
                        _ => [1u8, 0x61, 0xfe, 0xff][rng.below(4) as usize],
                    })
                    .collect(),
            )
        }
        Kind::Numeric => match rng.below(20) {
            0 => special(0xc000, Dec::NaN),
            1 => special(0xd000, Dec::PosInf),
            2 => special(0xf000, Dec::NegInf),
            _ => {
                let n = rng.below(4) as usize;
                let digits: Vec<i16> = (0..n)
                    .map(|_| [0, 1, 5000, 9999][rng.below(4) as usize])
                    .collect();
                let weight = rng.below(7) as i16 - 3;
                numeric(
                    rng.below(2) == 1,
                    weight,
                    rng.below(8) as u16,
                    &digits,
                    rng.below(2) == 1,
                )
            }
        },
    }
}

const KINDS: [Kind; 9] = [
    Kind::Int2,
    Kind::Int4,
    Kind::Int8,
    Kind::Float4,
    Kind::Float8,
    Kind::Bool,
    Kind::Uuid,
    Kind::Bytes,
    Kind::Numeric,
];

fn directions(kind: Kind) -> Vec<Column> {
    let mut v = Vec::new();
    for desc in [false, true] {
        for nulls_first in [false, true] {
            v.push(Column {
                kind,
                desc,
                nulls_first,
            });
        }
    }
    v
}

#[test]
fn single_columns_order_as_the_comparator_on_every_pair() {
    let mut rng = Rng(42);
    for kind in KINDS {
        let mut values = boundaries(kind);
        for _ in 0..300 {
            values.push(random(kind, &mut rng));
        }
        for col in directions(kind) {
            let cols = [col];
            let keys: Vec<Vec<u8>> = values
                .iter()
                .map(|v| key(&cols, std::slice::from_ref(v)))
                .collect();
            for (i, a) in values.iter().enumerate() {
                for (j, b) in values.iter().enumerate() {
                    let want = ref_cmp(&col, a, b);
                    assert_eq!(keys[i].cmp(&keys[j]), want, "{col:?}: {a:?} against {b:?}");
                }
            }
        }
    }
}

#[test]
fn bytes_encode_escaped_and_terminated_at_every_length() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for _ in 0..20_000 {
        let len = rng.below(40) as usize;
        let v: Vec<u8> = (0..len)
            .map(|_| match rng.below(8) {
                0 => 0,
                _ => rng.below(256) as u8,
            })
            .collect();
        for desc in [false, true] {
            let col = Column {
                kind: Kind::Bytes,
                desc,
                nulls_first: false,
            };
            let m = if desc { 0xff } else { 0 };
            let mut want = vec![1u8];
            for &b in &v {
                want.push(b ^ m);
                if b == 0 {
                    want.push(0xff ^ m);
                }
            }
            want.extend([m, m]);
            let mut out = vec![0xa5; memkey::column_bound(Kind::Bytes, len)];
            let n = memkey::write_column(&col, Value::Bytes(&v), &mut out);
            assert_eq!(out[..n], want[..], "{v:?}, desc {desc}");
        }
    }
}

#[test]
fn equal_values_encode_to_the_same_bytes() {
    let cols = [Column {
        kind: Kind::Float8,
        desc: false,
        nulls_first: false,
    }];
    assert_eq!(
        key(&cols, &[Owned::Float8(-0.0)]),
        key(&cols, &[Owned::Float8(0.0)])
    );
    assert_eq!(
        key(&cols, &[Owned::Float8(f64::NAN)]),
        key(
            &cols,
            &[Owned::Float8(f64::from_bits(0xfff0_0000_0000_0001))]
        )
    );
    let cols = [Column {
        kind: Kind::Numeric,
        desc: true,
        nulls_first: false,
    }];
    // 1.0 and 1.00, 1 with a leading zero digit, and the two zeros
    let one = key(&cols, &[numeric(false, 0, 1, &[1], true)]);
    assert_eq!(one, key(&cols, &[numeric(false, 0, 2, &[1, 0], false)]));
    assert_eq!(one, key(&cols, &[numeric(false, 1, 0, &[0, 1], false)]));
    assert_eq!(
        key(&cols, &[numeric(false, 0, 0, &[], true)]),
        key(&cols, &[numeric(true, 2, 5, &[0, 0], false)])
    );
}

#[test]
fn several_columns_order_as_the_comparator_column_by_column() {
    let mut rng = Rng(7);
    let shapes: [&[Kind]; 4] = [
        &[Kind::Int4, Kind::Bytes],
        &[Kind::Bytes, Kind::Int8],
        &[Kind::Numeric, Kind::Float8, Kind::Bool],
        &[Kind::Bytes, Kind::Numeric, Kind::Bytes],
    ];
    for shape in shapes {
        for _ in 0..8 {
            let cols: Vec<Column> = shape
                .iter()
                .map(|&kind| Column {
                    kind,
                    desc: rng.below(2) == 1,
                    nulls_first: rng.below(2) == 1,
                })
                .collect();
            let rows: Vec<Vec<Owned>> = (0..400)
                .map(|_| {
                    shape
                        .iter()
                        .map(|&k| {
                            if rng.below(8) == 0 {
                                Owned::Null
                            } else {
                                random(k, &mut rng)
                            }
                        })
                        .collect()
                })
                .collect();
            let keys: Vec<Vec<u8>> = rows.iter().map(|r| key(&cols, r)).collect();
            for (i, a) in rows.iter().enumerate() {
                for (j, b) in rows.iter().enumerate() {
                    assert_eq!(
                        keys[i].cmp(&keys[j]),
                        ref_key_cmp(&cols, a, b),
                        "{cols:?}: {a:?} against {b:?}"
                    );
                }
                // equal keys agree on NULLs: the TID's NULL bit leaves their order be
                let hasnull = |r: &[Owned]| r.iter().any(|v| matches!(v, Owned::Null));
                for (j, b) in rows.iter().enumerate() {
                    if keys[i] == keys[j] {
                        assert_eq!(hasnull(a), hasnull(b), "{cols:?}: {a:?} against {b:?}");
                    }
                }
                let mut e = keys[i].clone();
                e.extend_from_slice(&memkey::tid_bytes(7, 3, hasnull(a)));
                assert_eq!(memkey::has_null(&e), hasnull(a), "{cols:?}: {a:?}");
            }
        }
    }
}

#[test]
fn the_tid_orders_equal_keys_and_a_key_alone_sorts_below_its_entries() {
    let cols = [
        Column {
            kind: Kind::Bytes,
            desc: true,
            nulls_first: true,
        },
        Column {
            kind: Kind::Int4,
            desc: false,
            nulls_first: false,
        },
    ];
    let entry = |row: &[Owned], block: u32, offset: u16| {
        let mut k = key(&cols, row);
        let hasnull = row.iter().any(|v| matches!(v, Owned::Null));
        k.extend_from_slice(&memkey::tid_bytes(block, offset, hasnull));
        k
    };
    let n = [Owned::Null, Owned::Int(5)];
    assert!(memkey::has_null(&entry(&n, 1, 1)));
    assert!(!memkey::has_null(&entry(
        &[Owned::Bytes(Vec::new()), Owned::Int(0)],
        1,
        1
    )));
    assert!(entry(&n, 1, 9) < entry(&n, 2, 1));
    assert!(entry(&n, 1, 2) < entry(&n, 1, 0x7fff));
    let a = [Owned::Bytes(b"ab".to_vec()), Owned::Int(5)];
    let b = [Owned::Bytes(b"a".to_vec()), Owned::Int(-5)];
    // DESC: "ab" before "a", whatever the TIDs
    assert!(entry(&a, u32::MAX, u16::MAX) < entry(&b, 0, 1));
    // equal keys: block, then offset, unsigned
    assert!(entry(&a, 1, 9) < entry(&a, 2, 1));
    assert!(entry(&a, 0x0001_0000, 1) > entry(&a, 0x0000_ffff, 9));
    assert!(entry(&a, 3, 1) < entry(&a, 3, 0x8000));
    // a pivot (the key alone) is below every entry of its key and above smaller keys
    let pivot = key(&cols, &a);
    assert!(pivot < entry(&a, 0, 0));
    assert!(
        pivot
            > entry(
                &[Owned::Bytes(b"b".to_vec()), Owned::Int(0)],
                u32::MAX,
                u16::MAX
            )
    );
    assert!(pivot < entry(&[Owned::Bytes(b"ab".to_vec()), Owned::Int(6)], 0, 0));
}

#[test]
fn the_comparison_functions_name_their_kinds() {
    let kinds = [
        (350, Kind::Int2),
        (351, Kind::Int4),
        (1092, Kind::Int4),
        (842, Kind::Int8),
        (1107, Kind::Int8),
        (2045, Kind::Int8),
        (1314, Kind::Int8),
        (354, Kind::Float4),
        (355, Kind::Float8),
        (1693, Kind::Bool),
        (2960, Kind::Uuid),
        (1954, Kind::Bytes),
        (1769, Kind::Numeric),
    ];
    for (proc, kind) in kinds {
        let asked = std::cell::Cell::new(false);
        assert_eq!(
            memkey::kind_of(proc, || asked.replace(true)),
            Ok(kind),
            "proc {proc}"
        );
        assert!(!asked.get(), "proc {proc} asked about its collation");
    }
    assert_eq!(memkey::kind_of(360, || true), Ok(Kind::Bytes));
    assert!(memkey::kind_of(360, || false).is_err());
    // btoidcmp, bpcharcmp, btnamecmp
    for proc in [356, 1078, 359] {
        assert!(memkey::kind_of(proc, || true).is_err(), "proc {proc}");
    }
}

#[test]
fn the_prefix_then_the_key_is_the_order_of_the_keys() {
    let mut rng = Rng(3);
    let keys: Vec<Vec<u8>> = (0..600)
        .map(|_| {
            let len = rng.below(12) as usize;
            (0..len)
                .map(|_| [0u8, 1, 0xff][rng.below(3) as usize])
                .collect()
        })
        .collect();
    for a in &keys {
        for b in &keys {
            let c = memkey::prefix(a)
                .cmp(&memkey::prefix(b))
                .then_with(|| a.cmp(b));
            assert_eq!(c, a.cmp(b), "{a:?} against {b:?}");
        }
    }
    assert_eq!(memkey::prefix(&[1, 2]), 0x0102_0000_0000_0000);
}

#[test]
fn the_key_prefix_then_the_key_is_the_order_of_the_keys() {
    let mut rng = Rng(5);
    let keys: Vec<Vec<u8>> = (0..600)
        .map(|_| {
            let len = rng.below(14) as usize;
            (0..len)
                .map(|_| [0u8, 1, 2, 0xff][rng.below(4) as usize])
                .collect()
        })
        .collect();
    for a in &keys {
        for b in &keys {
            let c = memkey::key_prefix(a)
                .cmp(&memkey::key_prefix(b))
                .then_with(|| a.cmp(b));
            assert_eq!(c, a.cmp(b), "{a:?} against {b:?}");
        }
    }
    // past the marker: every byte of an int8
    let col = Column {
        kind: Kind::Int8,
        desc: false,
        nulls_first: false,
    };
    let k = key(&[col], &[Owned::Int(0x0102_0304_0506_0708)]);
    assert_eq!(memkey::key_prefix(&k), 0x8102_0304_0506_0708);
}

#[test]
fn a_truncated_key_sorts_as_minus_infinity_in_its_missing_columns() {
    let cols = [
        Column {
            kind: Kind::Int8,
            desc: true,
            nulls_first: true,
        },
        Column {
            kind: Kind::Bytes,
            desc: false,
            nulls_first: false,
        },
    ];
    let full = key(&cols, &[Owned::Int(3), Owned::Null]);
    let prefix = key(&cols[..1], &[Owned::Int(3)]);
    assert!(prefix < full);
    assert!(prefix > key(&cols, &[Owned::Int(4), Owned::Bytes(b"z".to_vec())]));
    assert!(prefix < key(&cols, &[Owned::Int(2), Owned::Bytes(Vec::new())]));
}
