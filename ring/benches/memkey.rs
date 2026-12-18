//! The memcomparable encoding of one key column (`memkey::write_column`),
//! in nanoseconds per value: the median of 7 passes over 1 Mi values.
use std::hint::black_box;
use std::time::Instant;

use ppbl_ring::memkey::{self, Column, Kind, Value};

const N: usize = 1 << 20;

/// xorshift64: a fixed sequence for the values.
fn values(seed: u64) -> Vec<u64> {
    let mut x = seed;
    (0..N)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        })
        .collect()
}

fn case<'a>(name: &str, kind: Kind, desc: bool, value: impl Fn(usize) -> Value<'a>) {
    let col = Column {
        kind,
        desc,
        nulls_first: false,
    };
    let bound: usize = (0..N)
        .map(|i| match value(i) {
            Value::Bytes(x) | Value::Numeric(x) => memkey::column_bound(kind, x.len()),
            _ => memkey::column_bound(kind, 0),
        })
        .sum();
    let mut out = vec![0u8; bound];
    let mut passes: Vec<f64> = (0..7)
        .map(|_| {
            let start = Instant::now();
            let mut at = 0;
            for i in 0..N {
                at += memkey::write_column(&col, black_box(value(i)), &mut out[at..]);
            }
            black_box(&out);
            start.elapsed().as_secs_f64() * 1e9 / N as f64
        })
        .collect();
    passes.sort_by(f64::total_cmp);
    println!("{name}\t{:.2}", passes[3]);
}

fn main() {
    let v = values(0x9e37_79b9_7f4a_7c15);
    // 8 to 15 bytes, a 0x00 in one value of 8
    let bytes: Vec<Vec<u8>> = v
        .iter()
        .map(|&x| {
            let mut b = x.to_le_bytes().to_vec();
            b.extend_from_slice(&x.to_be_bytes()[..(x % 8) as usize]);
            if x % 8 == 0 {
                b[3] = 0;
            }
            b
        })
        .collect();
    let text: Vec<Vec<u8>> = v
        .iter()
        .map(|&x| format!("{:012x}", x >> 16).into_bytes())
        .collect();
    case("int8", Kind::Int8, false, |i| Value::Int(v[i] as i64));
    case("int4_desc", Kind::Int4, true, |i| {
        Value::Int(v[i] as i32 as i64)
    });
    case("text12", Kind::Bytes, false, |i| Value::Bytes(&text[i]));
    case("text12_desc", Kind::Bytes, true, |i| Value::Bytes(&text[i]));
    case("bytea8_15", Kind::Bytes, false, |i| Value::Bytes(&bytes[i]));
}
