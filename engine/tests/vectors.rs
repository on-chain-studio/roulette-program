//! The engine against the parity vectors a client pins itself to (`vectors.json`, written by
//! `examples/vectors.rs`). If one of these fails, the engine has changed what a seed lands on or
//! what a layout pays: every client and every deployed program disagree with it until they move
//! together, and the vectors are regenerated in the same change.

use roulette_engine::*;
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../vectors.json")).expect("vectors.json")
}

fn bytes(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    out
}

fn wagers(layout: &Value) -> Vec<Wager> {
    layout["bets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            let n = |i: usize| b[i].as_u64().unwrap();
            Wager { kind: n(0) as u8, a: n(1) as u8, b: n(2) as u8, amount: n(3) }
        })
        .collect()
}

#[test]
fn every_seed_lands_where_the_vectors_say() {
    let v = vectors();
    let spins = v["spins"].as_array().unwrap();
    assert!(spins.len() >= 64);
    let mut pockets: Vec<u64> = spins.iter().map(|s| s["pocket"].as_u64().unwrap()).collect();
    pockets.sort();
    pockets.dedup();
    assert_eq!(pockets, (0..POCKETS as u64).collect::<Vec<_>>(), "every pocket pinned, 00 among them");
    for s in spins {
        let seed = bytes(s["bytes"].as_str().unwrap());
        assert_eq!(spin(&seed) as u64, s["pocket"].as_u64().unwrap(), "seed {}", s["seed"]);
    }
}

#[test]
fn every_layout_pays_what_the_vectors_say_on_every_pocket() {
    let v = vectors();
    for layout in v["layouts"].as_array().unwrap() {
        let name = layout["name"].as_str().unwrap();
        let w = wagers(layout);
        let payouts: Vec<u64> = layout["payouts"].as_array().unwrap().iter().map(|p| p.as_u64().unwrap()).collect();
        assert_eq!(payouts.len(), POCKETS as usize, "{name}");
        for (n, paid) in payouts.iter().enumerate() {
            assert_eq!(payout(&w, n as u8), Some(*paid), "{name} on {n}");
        }
        assert_eq!(stake(&w), layout["stake"].as_u64(), "{name}");
        assert_eq!(worst_case(&w), layout["worstCase"].as_u64(), "{name}");
    }
}

#[test]
fn the_wasm_buffer_reads_a_layout_as_the_wire_writes_it() {
    // `layout_buffer` is handed bets as eleven bytes each — PlaceBet's borsh — after a count.
    let v = vectors();
    for layout in v["layouts"].as_array().unwrap() {
        let w = wagers(layout);
        let mut buf = vec![w.len() as u8];
        for wager in &w {
            buf.extend_from_slice(&[wager.kind, wager.a, wager.b]);
            buf.extend_from_slice(&wager.amount.to_le_bytes());
        }
        assert_eq!(buf.len(), 1 + w.len() * BET_BYTES);
        let (read, count) = read_layout(&buf).unwrap();
        assert_eq!(&read[..count], &w[..]);
    }
    assert!(read_layout(&[MAX_BETS as u8 + 1]).is_none(), "more bets than a layout holds");
    assert!(read_layout(&[2, 9, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]).is_none(), "fewer bytes than the count says");
    assert!(32 + 2 + MAX_BETS * BET_BYTES == BUF_LEN);
}
