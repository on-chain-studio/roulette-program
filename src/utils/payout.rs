//! What a landed spin pays, and the one way it is collected — by the house's own payout or by a
//! settle the player asked for.

use casino_core::chain::*;
use casino_core::{observe, quests};

use crate::instructions::credit_referral::credit_stake;
use crate::state::analytics::Analytics;
use crate::state::spin::{Spin, SpinStatus};

/// What a spin returns on the pocket its ball landed in: the engine's payout, folded over the
/// spin's bets where they lie. The one computation behind the number a receipt names, the number
/// the vault moves, the number the books record and the number the floor shows.
pub fn payout(spin: &Spin) -> Result<u64, ProgramError> {
    spin.wagers()
        .try_fold(0u64, |sum, w| sum.checked_add(roulette_engine::returns(&w, spin.number)?))
        .ok_or(ProgramError::ArithmeticOverflow)
}

/// A spin whose ball has landed, as paying it needs it.
pub struct Landed {
    pub user:     Pubkey,
    pub table_id: u64,
    pub mint:     [u8; 32],
    /// What the layout returns; nothing, on a loss.
    pub amount:   u64,
}

/// The spin at `account`, if its ball has landed and it is not collected yet.
pub fn landed(account: &AccountInfo) -> Result<Option<Landed>, ProgramError> {
    let spin = Spin::load(account)?;
    if spin.status != SpinStatus::Rolled as u64 {
        return Ok(None);
    }
    Ok(Some(Landed {
        user: Pubkey::new_from_array(spin.user),
        table_id: spin.table_id,
        mint: Spin::terms(account)?.mint,
        amount: payout(spin)?,
    }))
}

/// A landed spin, paid: booked, collected and free for the next bet, the floor shown the ball and
/// what it paid, the bet counted for the player's quests — here and not where it was placed,
/// since a bet may be taken off the felt before its ball — and its referrer, if it has one,
/// credited their cut of the stake.
pub fn collect(
    spin_account: &AccountInfo,
    analytics_account: &AccountInfo,
    landed: &Landed,
    house: &AccountInfo,
    magic: Option<(&AccountInfo, &AccountInfo)>,
) -> ProgramResult {
    Analytics::book_payout(analytics_account, landed.table_id, &landed.mint, landed.amount)?;
    Spin::load_mut(spin_account)?.status = SpinStatus::Collected as u64;
    Spin::observe(spin_account, observe::SETTLED, landed.amount)?;
    quests::count(spin_account, Spin::QUESTS_AT)?;
    credit_stake(spin_account, house, magic)
}
