//! The double-zero (American) roulette engine: which numbers a bet covers, the pocket a seed lands
//! on, and what a layout of bets returns there.
//!
//! The Solana program calls this crate; the client runs it as well. Both must land the same pocket
//! from the same seed and pay a layout the same lamports, or a player watches one spin and is paid
//! for another — which is why every number here is integer arithmetic.
//!
//! ## The rules
//!
//! Thirty-eight pockets: 0, 00 and 1 to 36. 00 is pocket [`DOUBLE_ZERO`], 37, in every encoding
//! here. A bet covers a set of pockets and, when the ball lands in that set, returns its stake times
//! `36 / covered`: a straight-up number returns 36×, red returns 2×. The house edge is the two
//! zeros — 2/38 of every stake, on every bet — and no bet type is shaded beyond it. The zeros lose
//! every outside bet; only the bets that cover them (straight-ups, their splits, the trios and the
//! first four) can win on them.

#![cfg_attr(not(feature = "std"), no_std)]

// Only the wasm build is no_std, and only a final artefact may carry this. The program links the
// crate with `std` on and brings its own.
#[cfg(all(not(feature = "std"), target_arch = "wasm32"))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

pub use casino_core::rng::Rng;

/// Pockets on the wheel: 0 to 36, and 00.
pub const POCKETS: u8 = 38;

/// 00, as every pocket, cover and bet here names it.
pub const DOUBLE_ZERO: u8 = 37;

/// What a winning bet returns per lamport staked, times the numbers it covers. A bet covering `n`
/// numbers returns `stake × RETURN / n` — the stake included.
pub const RETURN: u64 = 36;

/// The most bets one spin may carry. Bounds the account, the receipt and every loop below.
pub const MAX_BETS: usize = 16;

/// The red numbers. Every other number from 1 to 36 is black; zero is neither.
pub const RED: [u8; 18] = [1, 3, 5, 7, 9, 12, 14, 16, 18, 19, 21, 23, 25, 27, 30, 32, 34, 36];

/// The pockets in the order they sit around an American wheel, clockwise from zero, 00 directly
/// opposite it. Not read by anything here — the pocket is drawn by number — but it is what a wheel
/// is drawn from.
pub const WHEEL: [u8; 38] = [
    0, 28, 9, 26, 30, 11, 7, 20, 32, 17, 5, 22, 34, 15, 3, 24, 36, 13, 1, DOUBLE_ZERO, 27, 10, 25, 29, 12, 8,
    19, 31, 18, 6, 21, 33, 16, 4, 23, 35, 14, 2,
];

// What a bet is, as one byte. Dense and append-only: the program stores these on a spin, so a
// renumbering would repoint every open bet.
/// `a`: the number, 00 as 37.
pub const STRAIGHT: u8 = 0;
/// `a < b`, side by side on the layout: 0 with 1, 2 or 00; 00 with 2 or 3.
pub const SPLIT: u8 = 1;
/// `a`: the first number of the row of three (1, 4, … 34).
pub const STREET: u8 = 2;
/// `a`: the top-left number of the square of four (not in the right-hand column, at most 32).
pub const CORNER: u8 = 3;
/// `a`: the first number of the two rows (1, 4, … 31).
pub const SIX_LINE: u8 = 4;
/// `a`: 1 for 0-1-2, 3 for 00-2-3, 4 for 0-00-2: the three spots where the zeros meet the first
/// row. 00 sits over 3 and 0 over 1, so there is no 0-2-3 and no 0-1-2-3.
pub const TRIO: u8 = 5;
// 6 names no bet.
/// `a`: 1 to 3, the column whose bottom number is `a`.
pub const COLUMN: u8 = 7;
/// `a`: 1 to 3 — 1-12, 13-24, 25-36.
pub const DOZEN: u8 = 8;
pub const RED_BET: u8 = 9;
pub const BLACK_BET: u8 = 10;
pub const ODD: u8 = 11;
pub const EVEN: u8 = 12;
/// 1-18.
pub const LOW: u8 = 13;
/// 19-36.
pub const HIGH: u8 = 14;

/// One bet: where it sits and what it stakes.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Wager {
    pub kind: u8,
    pub a: u8,
    pub b: u8,
    pub amount: u64,
}

/// A set of pockets, bit `n` for number `n`.
pub type Cover = u64;

/// Every number from `from` to `to`, both included (`to` at most 36).
const fn range(from: u8, to: u8) -> Cover {
    ((1 << (to + 1)) - 1) & !((1 << from) - 1)
}

/// Every `step`th number from `from` up to 36.
const fn every(step: u8, from: u8) -> Cover {
    let mut m = 0;
    let mut n = from;
    while n <= 36 {
        m |= 1 << n;
        n += step;
    }
    m
}

/// The red numbers as a cover. A layout's price is checked on chain for every bet, twice, so the
/// fixed covers below are worked out at compile time rather than by a scan per bet.
const RED_COVER: Cover = {
    let mut m = 0;
    let mut i = 0;
    while i < RED.len() {
        m |= 1 << RED[i];
        i += 1;
    }
    m
};
const BLACK_COVER: Cover = range(1, 36) & !RED_COVER;
const ODD_COVER: Cover = every(2, 1);
const EVEN_COVER: Cover = every(2, 2);
const COLUMN_COVERS: [Cover; 3] = [every(3, 1), every(3, 2), every(3, 3)];

#[cfg(test)]
fn is_red(n: u8) -> bool {
    RED_COVER & (1 << n) != 0
}

/// The pockets a bet covers, or `None` for a spot that is not on the layout. This is the whole
/// definition of the layout: the program refuses any bet it returns `None` for.
pub fn cover(kind: u8, a: u8, b: u8) -> Option<Cover> {
    let c = match kind {
        STRAIGHT if a <= DOUBLE_ZERO => 1 << a,
        SPLIT if a < b && b <= DOUBLE_ZERO => {
            let zero = (a == 0 && matches!(b, 1 | 2 | DOUBLE_ZERO)) || (matches!(a, 2 | 3) && b == DOUBLE_ZERO);
            if b == DOUBLE_ZERO && !zero {
                return None;
            }
            // Up and down the layout, or across a row of three without wrapping into the next.
            let vertical = a > 0 && b == a + 3;
            let across = a > 0 && b == a + 1 && (a - 1) / 3 == (b - 1) / 3;
            if !(zero || vertical || across) {
                return None;
            }
            1 << a | 1 << b
        }
        STREET if (1..=34).contains(&a) && a % 3 == 1 => range(a, a + 2),
        CORNER if (1..=32).contains(&a) && a % 3 != 0 => 1 << a | 1 << (a + 1) | 1 << (a + 3) | 1 << (a + 4),
        SIX_LINE if (1..=31).contains(&a) && a % 3 == 1 => range(a, a + 5),
        TRIO if a == 1 => 1 | 1 << 1 | 1 << 2,
        TRIO if a == 3 => 1 << DOUBLE_ZERO | 1 << 2 | 1 << 3,
        TRIO if a == 4 => 1 | 1 << DOUBLE_ZERO | 1 << 2,
        COLUMN if (1..=3).contains(&a) => COLUMN_COVERS[a as usize - 1],
        DOZEN if (1..=3).contains(&a) => range((a - 1) * 12 + 1, a * 12),
        RED_BET => RED_COVER,
        BLACK_BET => BLACK_COVER,
        ODD => ODD_COVER,
        EVEN => EVEN_COVER,
        LOW => range(1, 18),
        HIGH => range(19, 36),
        _ => return None,
    };
    // The spots that ignore their numbers must name them as zero, so one bet has one encoding.
    let uses = match kind {
        STRAIGHT | STREET | CORNER | SIX_LINE | TRIO | COLUMN | DOZEN => (true, false),
        SPLIT => (true, true),
        _ => (false, false),
    };
    if (!uses.0 && a != 0) || (!uses.1 && b != 0) {
        return None;
    }
    Some(c)
}

/// Whether `cover` holds pocket `n`.
pub fn covers(cover: Cover, n: u8) -> bool {
    n < POCKETS && cover & (1 << n) != 0
}

/// The pocket a seed lands on.
pub fn spin(seed: &[u8; 32]) -> u8 {
    Rng::from_bytes(seed).below(POCKETS as u64) as u8
}

/// What one bet returns when the ball lands on `number`, its stake included: zero if it loses.
/// `None` for a bet that is not on the layout, or a return too large to count.
pub fn returns(wager: &Wager, number: u8) -> Option<u64> {
    let c = cover(wager.kind, wager.a, wager.b)?;
    if !covers(c, number) {
        return Some(0);
    }
    wager.amount.checked_mul(RETURN).map(|r| r / c.count_ones() as u64)
}

/// What a layout returns when the ball lands on `number`.
pub fn payout(wagers: &[Wager], number: u8) -> Option<u64> {
    wagers.iter().try_fold(0u64, |sum, w| sum.checked_add(returns(w, number)?))
}

/// The most a layout can return, over every pocket — what the house must be able to pay. Each
/// bet's cover is worked out once and its return added to each pocket it covers, visiting only
/// those, so the cost is one pass over the layout rather than one per pocket.
pub fn worst_case(wagers: &[Wager]) -> Option<u64> {
    let mut totals = [0u64; POCKETS as usize];
    for w in wagers {
        let mut c = cover(w.kind, w.a, w.b)?;
        let paid = w.amount.checked_mul(RETURN)? / c.count_ones() as u64;
        while c != 0 {
            let n = c.trailing_zeros() as usize;
            totals[n] = totals[n].checked_add(paid)?;
            c &= c - 1;
        }
    }
    totals.into_iter().max()
}

/// Everything a layout stakes.
pub fn stake(wagers: &[Wager]) -> Option<u64> {
    wagers.iter().try_fold(0u64, |sum, w| sum.checked_add(w.amount))
}

// ── wasm ───────────────────────────────────────────────────────────────────────────────────

/// The size of one bet in the buffer: `kind`, `a`, `b`, then the amount as a little-endian u64 —
/// the same eleven bytes `PlaceBet` is on the wire.
pub const BET_BYTES: usize = 11;

/// Shared in/out buffer — no allocator here, so the host writes and reads the result in place.
///
/// In:  the 32-byte seed; the pocket to price (`NO_POCKET` to land it from the seed); the number
///      of bets; then up to `MAX_BETS` bets of `BET_BYTES` each.
/// Out: (`layout_buffer`) the pocket at 32, then from 0 the payout there, the stake and the worst
///      case, each a little-endian u64. The seed is overwritten; the layout is left as it was.
pub const BUF_LEN: usize = 32 + 1 + 1 + MAX_BETS * BET_BYTES;

/// Every kind of bet, in the order `rules_buffer` writes their bytes: a client names a bet by the
/// byte it reads here, never by a number of its own.
pub const KINDS: [u8; 14] =
    [STRAIGHT, SPLIT, STREET, CORNER, SIX_LINE, TRIO, COLUMN, DOZEN, RED_BET, BLACK_BET, ODD, EVEN, LOW, HIGH];

/// What `rules_buffer` writes: the pocket count, 00's pocket, the most bets a spin may carry, the
/// wheel's order, the red numbers as a little-endian cover, then `KINDS`.
pub const RULES_BYTES: usize = 3 + POCKETS as usize + 8 + KINDS.len();

/// In the buffer's pocket byte: no pocket given, land one from the seed.
pub const NO_POCKET: u8 = u8::MAX;

/// Reads a layout the way the wasm buffer holds it: a count, then that many bets.
pub fn read_layout(bytes: &[u8]) -> Option<([Wager; MAX_BETS], usize)> {
    let count = *bytes.first()? as usize;
    if count > MAX_BETS {
        return None;
    }
    let mut wagers = [Wager::default(); MAX_BETS];
    for (i, w) in wagers.iter_mut().take(count).enumerate() {
        let b = bytes.get(1 + i * BET_BYTES..1 + (i + 1) * BET_BYTES)?;
        let mut amount = [0u8; 8];
        amount.copy_from_slice(&b[3..11]);
        *w = Wager { kind: b[0], a: b[1], b: b[2], amount: u64::from_le_bytes(amount) };
    }
    Some((wagers, count))
}

// Leaves the ABI out under `no-abi`: its unmangled names are the same in every engine, and a Rust
// wasm binary that links several engines as libraries would carry each of them twice.
#[cfg(all(target_arch = "wasm32", not(feature = "no-abi")))]
mod wasm_abi {
    use super::*;

    static mut BUF: [u8; BUF_LEN] = [0; BUF_LEN];

    #[no_mangle]
    pub extern "C" fn buffer() -> *mut u8 {
        core::ptr::addr_of_mut!(BUF) as *mut u8
    }

    #[no_mangle]
    pub extern "C" fn buffer_len() -> i32 {
        BUF_LEN as i32
    }

    /// The pocket the seed in the buffer lands on. Nothing is written back.
    #[no_mangle]
    pub extern "C" fn spin_buffer() -> i32 {
        let buf = unsafe { &*core::ptr::addr_of!(BUF) };
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&buf[..32]);
        spin(&seed) as i32
    }

    /// The table as a client draws it, written from the start of the buffer as `RULES_BYTES`
    /// says: how many bytes that is.
    #[no_mangle]
    pub extern "C" fn rules_buffer() -> i32 {
        let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
        buf[0] = POCKETS;
        buf[1] = DOUBLE_ZERO;
        buf[2] = MAX_BETS as u8;
        buf[3..3 + WHEEL.len()].copy_from_slice(&WHEEL);
        let kinds = RULES_BYTES - KINDS.len();
        buf[3 + WHEEL.len()..kinds].copy_from_slice(&RED_COVER.to_le_bytes());
        buf[kinds..RULES_BYTES].copy_from_slice(&KINDS);
        RULES_BYTES as i32
    }

    /// The pockets the spot in the buffer's first three bytes (`kind`, `a`, `b`) covers, written
    /// back from its start as a little-endian cover: 0, or -1 for a spot that is not on the table.
    #[no_mangle]
    pub extern "C" fn cover_buffer() -> i32 {
        let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
        let Some(c) = cover(buf[0], buf[1], buf[2]) else { return -1 };
        buf[..8].copy_from_slice(&c.to_le_bytes());
        0
    }

    /// Prices the layout in the buffer at its pocket, landing one from the seed if none is
    /// given: 0, with the results written as `BUF_LEN` says, or -1 for a layout with a spot that
    /// is not on the table, a pocket past 00, or a sum too large to count.
    #[no_mangle]
    pub extern "C" fn layout_buffer() -> i32 {
        let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
        let Some((wagers, count)) = read_layout(&buf[33..]) else { return -1 };
        let wagers = &wagers[..count];
        let pocket = match buf[32] {
            NO_POCKET => {
                let mut seed = [0u8; 32];
                seed.copy_from_slice(&buf[..32]);
                spin(&seed)
            }
            n if n < POCKETS => n,
            _ => return -1,
        };
        let (Some(paid), Some(staked), Some(worst)) = (payout(wagers, pocket), stake(wagers), worst_case(wagers)) else {
            return -1;
        };
        buf[32] = pocket;
        buf[..8].copy_from_slice(&paid.to_le_bytes());
        buf[8..16].copy_from_slice(&staked.to_le_bytes());
        buf[16..24].copy_from_slice(&worst.to_le_bytes());
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition `worst_case` must keep agreeing with: the largest payout over every pocket.
    fn worst_by_pocket(wagers: &[Wager]) -> Option<u64> {
        (0..POCKETS).try_fold(0u64, |worst, n| Some(worst.max(payout(wagers, n)?)))
    }

    #[test]
    fn the_worst_case_is_the_largest_payout_over_every_pocket() {
        let mut rng = Rng::from_bytes(&[3; 32]);
        let spots: Vec<(u8, u8, u8)> = (0..=DOUBLE_ZERO)
            .flat_map(|a| (0..=DOUBLE_ZERO).flat_map(move |b| (0..=14u8).map(move |k| (k, a, b))))
            .filter(|&(k, a, b)| cover(k, a, b).is_some())
            .collect();
        for _ in 0..500 {
            let count = 1 + rng.below(MAX_BETS as u64) as usize;
            let layout: Vec<Wager> = (0..count)
                .map(|_| {
                    let (kind, a, b) = spots[rng.below(spots.len() as u64) as usize];
                    Wager { kind, a, b, amount: 1 + rng.below(1_000_000) }
                })
                .collect();
            assert_eq!(worst_case(&layout), worst_by_pocket(&layout));
        }
        let huge = [Wager { kind: STRAIGHT, a: 7, b: 0, amount: u64::MAX / 2 }];
        assert_eq!(worst_case(&huge), None, "An overflowing layout is refused either way");
        assert_eq!(worst_by_pocket(&huge), None);
        assert_eq!((1..=36).filter(|&n| is_red(n)).count(), 18);
    }

    fn bet(kind: u8, a: u8, b: u8) -> Wager {
        Wager { kind, a, b, amount: 1_000 }
    }

    /// Every spot on a real layout, each once.
    fn layout() -> Vec<(u8, u8, u8)> {
        let mut spots = vec![];
        for n in 0..=DOUBLE_ZERO {
            spots.push((STRAIGHT, n, 0));
        }
        for a in 0..=DOUBLE_ZERO {
            for b in a + 1..=DOUBLE_ZERO {
                if cover(SPLIT, a, b).is_some() {
                    spots.push((SPLIT, a, b));
                }
            }
        }
        for a in 0..=DOUBLE_ZERO {
            for kind in [STREET, CORNER, SIX_LINE, TRIO, COLUMN, DOZEN] {
                if cover(kind, a, 0).is_some() {
                    spots.push((kind, a, 0));
                }
            }
        }
        for kind in [RED_BET, BLACK_BET, ODD, EVEN, LOW, HIGH] {
            spots.push((kind, 0, 0));
        }
        spots
    }

    #[test]
    fn the_layout_has_every_spot_a_table_has() {
        let count = |kind| layout().iter().filter(|s| s.0 == kind).count();
        assert_eq!(count(STRAIGHT), 38);
        // 24 across, 33 up and down, and 0-1, 0-2, 0-00, 00-2, 00-3 off the zeros.
        assert_eq!(count(SPLIT), 62);
        assert_eq!(count(STREET), 12);
        assert_eq!(count(CORNER), 22);
        assert_eq!(count(SIX_LINE), 11);
        assert_eq!(count(TRIO), 3);
        assert_eq!(count(COLUMN), 3);
        assert_eq!(count(DOZEN), 3);
    }

    #[test]
    fn every_bet_returns_thirty_six_units_across_the_wheel() {
        // The defining property of the pays: summed over all 38 pockets a bet returns exactly 36
        // stakes, so it loses two stakes in 38 — the zeros — and no more.
        for (kind, a, b) in layout() {
            let w = bet(kind, a, b);
            let total: u64 = (0..POCKETS).map(|n| returns(&w, n).unwrap()).sum();
            assert_eq!(total, 36 * w.amount, "{kind} {a} {b}");
        }
    }

    #[test]
    fn spots_off_the_layout_are_refused() {
        for (kind, a, b) in [
            (STRAIGHT, 38, 0),
            (SPLIT, 2, 1),
            (SPLIT, 0, 3),
            (SPLIT, 1, DOUBLE_ZERO),
            (SPLIT, 4, DOUBLE_ZERO),
            (TRIO, 2, 0),
            (TRIO, 5, 0),
            (SPLIT, 3, 4),
            (SPLIT, 0, 4),
            (SPLIT, 1, 1),
            (STREET, 2, 0),
            (STREET, 37, 0),
            (CORNER, 3, 0),
            (CORNER, 33, 0),
            (SIX_LINE, 34, 0),
            (COLUMN, 0, 0),
            (COLUMN, 4, 0),
            (DOZEN, 4, 0),
            (RED_BET, 1, 0),
            (STRAIGHT, 5, 1),
            (15, 0, 0),
        ] {
            assert_eq!(cover(kind, a, b), None, "{kind} {a} {b}");
        }
    }

    #[test]
    fn the_zeros_lose_the_outside_bets() {
        for zero in [0, DOUBLE_ZERO] {
            for kind in [RED_BET, BLACK_BET, ODD, EVEN, LOW, HIGH] {
                assert_eq!(returns(&bet(kind, 0, 0), zero), Some(0));
            }
            assert_eq!(returns(&bet(COLUMN, 1, 0), zero), Some(0));
            assert_eq!(returns(&bet(DOZEN, 3, 0), zero), Some(0));
        }
        assert_eq!(returns(&bet(STRAIGHT, 0, 0), 0), Some(36_000));
        assert_eq!(returns(&bet(STRAIGHT, DOUBLE_ZERO, 0), DOUBLE_ZERO), Some(36_000));
        assert_eq!(returns(&bet(STRAIGHT, 0, 0), DOUBLE_ZERO), Some(0));
        assert_eq!(returns(&bet(SPLIT, 0, DOUBLE_ZERO), DOUBLE_ZERO), Some(18_000));
        assert_eq!(returns(&bet(TRIO, 3, 0), DOUBLE_ZERO), Some(12_000));
        assert_eq!(returns(&bet(TRIO, 4, 0), 0), Some(12_000));
        assert_eq!(cover(6, 0, 0), None, "no 0-1-2-3 on a double-zero layout");
        assert_eq!(cover(TRIO, 2, 0), None, "nor 0-2-3");
    }

    #[test]
    fn the_fixed_covers_are_the_numbers_they_name() {
        // Worked out at compile time by bit arithmetic; checked here against the plain reading.
        let of = |keep: &dyn Fn(u8) -> bool| (0..=36u8).filter(|&n| keep(n)).fold(0u64, |m, n| m | 1 << n);
        assert_eq!(cover(RED_BET, 0, 0), Some(of(&|n| RED.contains(&n))));
        assert_eq!(cover(BLACK_BET, 0, 0), Some(of(&|n| n > 0 && !RED.contains(&n))));
        assert_eq!(cover(ODD, 0, 0), Some(of(&|n| n % 2 == 1)));
        assert_eq!(cover(EVEN, 0, 0), Some(of(&|n| n > 0 && n % 2 == 0)));
        assert_eq!(cover(LOW, 0, 0), Some(of(&|n| (1..=18).contains(&n))));
        assert_eq!(cover(HIGH, 0, 0), Some(of(&|n| n >= 19)));
        for a in 1..=3u8 {
            assert_eq!(cover(COLUMN, a, 0), Some(of(&|n| n > 0 && n % 3 == a % 3)));
            assert_eq!(cover(DOZEN, a, 0), Some(of(&|n| n > 12 * (a - 1) && n <= 12 * a)));
        }
        for a in (1..=34u8).step_by(3) {
            assert_eq!(cover(STREET, a, 0), Some(of(&|n| (a..a + 3).contains(&n))));
        }
    }

    #[test]
    fn colours_split_the_numbers() {
        let red = cover(RED_BET, 0, 0).unwrap();
        let black = cover(BLACK_BET, 0, 0).unwrap();
        assert_eq!(red & black, 0);
        assert_eq!(red | black, range(1, 36));
        assert!(covers(red, 32) && covers(black, 15));
    }

    #[test]
    fn a_layout_pays_each_bet_it_wins() {
        let layout = [
            Wager { kind: STRAIGHT, a: 17, b: 0, amount: 100 },
            Wager { kind: RED_BET, a: 0, b: 0, amount: 1_000 },
            Wager { kind: CORNER, a: 13, b: 0, amount: 200 },
        ];
        // 17 is black: the straight-up and the corner (13, 14, 16, 17) win, red loses.
        assert_eq!(payout(&layout, 17), Some(3_600 + 1_800));
        assert_eq!(stake(&layout), Some(1_300));
        // No pocket wins all three: 17 is not red, so the worst case is 17 itself.
        assert_eq!(worst_case(&layout), Some(3_600 + 1_800));
    }

    #[test]
    fn the_wheel_holds_every_pocket_once() {
        let mut seen = [false; 38];
        for n in WHEEL {
            assert!(!seen[n as usize]);
            seen[n as usize] = true;
        }
    }

    #[test]
    fn spins_cover_the_wheel_and_are_stable() {
        let mut seen = [0u32; 38];
        for i in 0..20_000u32 {
            let mut seed = [0u8; 32];
            seed[..4].copy_from_slice(&i.to_le_bytes());
            seen[spin(&seed) as usize] += 1;
        }
        assert!(seen.iter().all(|&c| c > 400 && c < 700), "{seen:?}");
    }

    #[test]
    fn fixed_seeds_land_on_fixed_pockets() {
        // Pinned: the program and every client must land the same pocket from the same seed, and
        // a change to the draw must show up here, not on a live table. `tests/vectors.rs` pins
        // sixty-four more, against the file clients use.
        for (byte, pocket) in [(0x00u8, 9u8), (0x5a, 29), (0xa5, 14), (0xff, 26), (0x01, 17), (0x42, 9)] {
            assert_eq!(spin(&[byte; 32]), pocket, "[{byte:#04x}; 32]");
        }
        let mut seed = [0u8; 32];
        seed[..4].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(spin(&seed), 9);
    }
}
