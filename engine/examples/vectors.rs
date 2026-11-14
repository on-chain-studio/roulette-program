//! Dumps parity vectors for a client: the pocket each of a run of deterministic seeds lands on,
//! and for a set of layouts that between them use every kind of bet, what each returns on every
//! pocket, its stake and its worst case — the numbers the chain settles. A client running
//! `roulette_engine.wasm` (or a port of the rules) pins itself against this file, so the ball
//! the player watches and the money the chain pays cannot disagree. `tests/vectors.rs` holds the
//! engine to the committed copy.
//!
//!   cargo run --example vectors > vectors.json

use roulette_engine::*;
use serde_json::{json, Value};

/// The same spread slots' vectors use: word w of seed n is `n * (GOLDEN + w)`, little-endian.
fn seed_bytes(n: u64) -> [u8; 32] {
    let mut out = [0u8; 32];
    for w in 0..4u64 {
        let v = n.wrapping_mul(0x9e3779b97f4a7c15u64.wrapping_add(w));
        out[w as usize * 8..][..8].copy_from_slice(&v.to_le_bytes());
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

const CHIP: u64 = 10_000_000;

fn bet(kind: u8, a: u8, b: u8, chips: u64) -> Wager {
    Wager { kind, a, b, amount: chips * CHIP }
}

/// Layouts that between them stake every kind of bet, the zero's included, stacked chips and the
/// widest layout a table takes.
fn layouts() -> Vec<(&'static str, Vec<Wager>)> {
    vec![
        ("red", vec![bet(RED_BET, 0, 0, 1)]),
        ("straight up on 17", vec![bet(STRAIGHT, 17, 0, 1)]),
        (
            "the zero, every way",
            vec![bet(STRAIGHT, 0, 0, 1), bet(SPLIT, 0, 1, 1), bet(SPLIT, 0, 2, 2), bet(TRIO, 1, 0, 1), bet(FIRST_FOUR, 0, 0, 3)],
        ),
        (
            "the double zero, every way",
            vec![
                bet(STRAIGHT, DOUBLE_ZERO, 0, 1), bet(SPLIT, 0, DOUBLE_ZERO, 1), bet(SPLIT, 2, DOUBLE_ZERO, 2),
                bet(SPLIT, 3, DOUBLE_ZERO, 1), bet(TRIO, 3, 0, 1), bet(TRIO, 4, 0, 2),
            ],
        ),
        (
            "inside",
            vec![bet(SPLIT, 14, 17, 2), bet(SPLIT, 20, 21, 1), bet(STREET, 13, 0, 1), bet(CORNER, 13, 0, 4), bet(SIX_LINE, 31, 0, 1)],
        ),
        (
            "outside",
            vec![
                bet(COLUMN, 2, 0, 1), bet(DOZEN, 3, 0, 2), bet(BLACK_BET, 0, 0, 1), bet(ODD, 0, 0, 1), bet(EVEN, 0, 0, 1),
                bet(LOW, 0, 0, 1), bet(HIGH, 0, 0, 1),
            ],
        ),
        ("chips stacked on one spot", vec![bet(RED_BET, 0, 0, 2), bet(STRAIGHT, 32, 0, 1), bet(RED_BET, 0, 0, 3)]),
        ("sixteen spots", (0..MAX_BETS as u8).map(|n| bet(STRAIGHT, n * 2, 0, 1 + n as u64 % 3)).collect()),
    ]
}

fn main() {
    // The first 64 seeds, then the first seed past them for every pocket they miss — 00 among
    // them — so every pocket a client draws is pinned.
    let mut seeds: Vec<u64> = (0..64).collect();
    let mut hit = [false; POCKETS as usize];
    for &n in &seeds {
        hit[spin(&seed_bytes(n)) as usize] = true;
    }
    let mut n = 64;
    while hit.iter().any(|h| !h) {
        let pocket = spin(&seed_bytes(n)) as usize;
        if !hit[pocket] {
            hit[pocket] = true;
            seeds.push(n);
        }
        n += 1;
    }
    let spins: Vec<Value> = seeds
        .into_iter()
        .map(|n| {
            let seed = seed_bytes(n);
            json!({ "seed": n, "bytes": hex(&seed), "pocket": spin(&seed) })
        })
        .collect();
    let layouts: Vec<Value> = layouts()
        .into_iter()
        .map(|(name, wagers)| {
            let payouts: Vec<u64> = (0..POCKETS).map(|n| payout(&wagers, n).unwrap()).collect();
            json!({
                "name": name,
                "bets": wagers.iter().map(|w| json!([w.kind, w.a, w.b, w.amount])).collect::<Vec<_>>(),
                "stake": stake(&wagers).unwrap(),
                "worstCase": worst_case(&wagers).unwrap(),
                "payouts": payouts,
            })
        })
        .collect();
    // One entry a line: a diff of this file reads as the vectors that moved.
    let lines = |entries: &[Value]| entries.iter().map(|e| format!("    {e}")).collect::<Vec<_>>().join(",\n");
    println!("{{");
    println!("  \"seeds\": \"word w of seed n is n * (0x9e3779b97f4a7c15 + w), little-endian\",");
    println!("  \"spins\": [\n{}\n  ],", lines(&spins));
    println!("  \"layouts\": [\n{}\n  ]", lines(&layouts));
    println!("}}");
}
