//! What makes a layout of bets acceptable at a table. Pure, and shared by `request_bet`, which
//! prices the receipt from it, and `resolve_bet`, which writes the layout it was paid for — so the
//! two can never accept different layouts.

use casino_core::chain::*;
use roulette_engine::{cover, stake, worst_case, Wager, MAX_BETS};

use crate::error::GameError;
use crate::instructions::request_bet::PlaceBet;
use crate::state::config::TableConfig;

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
    let wagers: Vec<Wager> = bets.iter().map(PlaceBet::wager).collect();
    for (i, w) in wagers.iter().enumerate() {
        if cover(w.kind, w.a, w.b).is_none() {
            return Err(GameError::InvalidBet.into());
        }
        if w.amount == 0 || w.amount % table.step != 0 {
            return Err(GameError::BetOutOfLimits.into());
        }
        // The limits are per spot: every chip the layout stacks on the same spot counts together.
        let same = |o: &&Wager| (o.kind, o.a, o.b) == (w.kind, w.a, w.b);
        if wagers[..i].iter().any(|o| same(&o)) {
            continue;
        }
        let on_spot = wagers[i..].iter().filter(same).try_fold(0u64, |sum, o| sum.checked_add(o.amount));
        match on_spot {
            Some(total) if total >= table.min_bet && total <= table.max_bet => {}
            _ => return Err(GameError::BetOutOfLimits.into()),
        }
    }
    match worst_case(&wagers) {
        Some(worst) if worst <= table.max_payout => {}
        _ => return Err(GameError::PayoutTooLarge.into()),
    }
    stake(&wagers).ok_or(ProgramError::ArithmeticOverflow)
}
