//! What makes a layout of bets acceptable at a table. Pure, and shared by `request_bet`, which
//! prices the receipt from it, and `resolve_bet`, which writes the layout it was paid for — so the
//! two can never accept different layouts.

use casino_core::chain::*;
use roulette_engine::{cover, stake, worst_case, Wager, MAX_BETS};

use crate::error::GameError;
use crate::instructions::request_bet::PlaceBet;
use crate::state::config::TableConfig;

/// What a handful of chips costs, once each is on a spot of the layout in whole chips: what
/// `request_bet` charges. Placing chips is the bet — they may join a layout already down this
/// round — so the table's limits are judged by `resolve_bet` on the layout they make ([`check`]).
pub fn chips(table: &TableConfig, bets: &[PlaceBet]) -> Result<u64, ProgramError> {
    if table.step == 0 {
        return Err(GameError::InvalidTable.into());
    }
    if bets.is_empty() || bets.len() > MAX_BETS {
        return Err(GameError::InvalidBet.into());
    }
    let mut total = 0u64;
    for b in bets {
        if cover(b.kind, b.a, b.b).is_none() {
            return Err(GameError::InvalidBet.into());
        }
        if b.amount == 0 || b.amount % table.step != 0 {
            return Err(GameError::BetOutOfLimits.into());
        }
        total = total.checked_add(b.amount).ok_or(ProgramError::ArithmeticOverflow)?;
    }
    Ok(total)
}

/// `layout` with `chips` placed on it: a chip on a spot already bet adds to it; one on a new spot
/// is a new bet at the end. Refused past `MAX_BETS` spots (`InvalidBet`).
pub fn merge(layout: &[PlaceBet], chips: &[PlaceBet]) -> Result<Vec<PlaceBet>, ProgramError> {
    let mut merged = Vec::with_capacity(MAX_BETS);
    merged.extend_from_slice(layout);
    for c in chips {
        match merged.iter().position(|b: &PlaceBet| (b.kind, b.a, b.b) == (c.kind, c.a, c.b)) {
            Some(i) => merged[i].amount = merged[i].amount.checked_add(c.amount).ok_or(ProgramError::ArithmeticOverflow)?,
            None if merged.len() < MAX_BETS => merged.push(*c),
            None => return Err(GameError::InvalidBet.into()),
        }
    }
    Ok(merged)
}

/// The layout's total stake, once every bet is on the layout and within the table's limits and
/// the worst pocket is within what the table pays.
pub fn check(table: &TableConfig, bets: &[PlaceBet]) -> Result<u64, ProgramError> {
    // A zeroed slot is not a table: `set_table` never publishes one, and this keeps a chip of
    // zero from reaching the division below on a shelf written before it refused them.
    if table.step == 0 {
        return Err(GameError::InvalidTable.into());
    }
    if bets.is_empty() || bets.len() > MAX_BETS {
        return Err(GameError::InvalidBet.into());
    }
    // On the stack: the layout is at most MAX_BETS long, and this runs twice per bet.
    let mut wagers = [Wager::default(); MAX_BETS];
    for (slot, bet) in wagers.iter_mut().zip(bets) {
        *slot = bet.wager();
    }
    let wagers = &mut wagers[..bets.len()];
    for w in wagers.iter() {
        if cover(w.kind, w.a, w.b).is_none() {
            return Err(GameError::InvalidBet.into());
        }
        if w.amount == 0 || w.amount % table.step != 0 {
            return Err(GameError::BetOutOfLimits.into());
        }
    }
    // The worst case and the stake do not depend on the order, so the layout is sorted by spot
    // first: the limits are per spot, every chip the layout stacks on one counting together, and
    // sorted, each spot's chips sit side by side — one pass, not a scan per bet.
    wagers.sort_unstable_by_key(|w| (w.kind, w.a, w.b));
    for spot in wagers.chunk_by(|x, y| (x.kind, x.a, x.b) == (y.kind, y.a, y.b)) {
        match spot.iter().try_fold(0u64, |sum, w| sum.checked_add(w.amount)) {
            Some(total) if total >= table.min_bet && total <= table.max_bet => {}
            _ => return Err(GameError::BetOutOfLimits.into()),
        }
    }
    match worst_case(wagers) {
        Some(worst) if worst <= table.max_payout => {}
        _ => return Err(GameError::PayoutTooLarge.into()),
    }
    stake(wagers).ok_or(ProgramError::ArithmeticOverflow)
}
