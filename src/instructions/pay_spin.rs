use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::MAGIC_PROGRAM_ID;
use casino_core::{marker, vault};
use casino_core::guard;

use crate::constants::{ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS};
use crate::state::spin::Spin;
use crate::utils::accounts::require_player;
use crate::utils::{payout, round};

/// The house paying a landed spin by itself: a `settle` from the house's ledger to the player's,
/// signed by the house — a credit needs no consent from the side credited — and the spin
/// collected, so the player's next bet finds it free. A loss moves nothing and is collected all
/// the same. The task the ball's callback schedules for every spin in the round fires this, so the
/// player is paid whether or not their page is still open.
///
/// Nobody signs it. The house wrote the marker of the one payout it scheduled on the spin
/// (`Spin::PAY_MARK`); a payout that is not that one does nothing. Its paying fire lands when the
/// ball has rolled its time from the betting's close, as the people at the table watch it: sent
/// before `after` — the scheduler's at-once fire is — it does nothing. What the paying fire cannot
/// pay stays uncollected, for the player's own `RequestCollect`; it is never retried. A spin
/// already collected, or closed since, is left as it is.
/// Accounts: [house, house_ledger, spin, player_ledger, vault_program, analytics, magic_context,
///            magic_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct PaySpin {
    /// The time the ball has rolled by.
    pub after: i64,
}

impl PaySpin {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        house: &AccountInfo,
        house_ledger: &AccountInfo,
        spin_account: &AccountInfo,
        player_ledger: &AccountInfo,
        vault_program: &AccountInfo,
        analytics_account: &AccountInfo,
        magic_context: &AccountInfo,
        magic_program: &AccountInfo,
    ) -> ProgramResult {
        guard::require(house, &HOUSE)?;
        guard::require(house_ledger, &HOUSE_LEDGER)?;
        guard::require(analytics_account, &ANALYTICS)?;
        guard::magic_context(magic_context)?;
        guard::require(magic_program, &MAGIC_PROGRAM_ID)?;

        if spin_account.data_len() == 0 {
            return Ok(());
        }
        let Some(landed) = payout::landed(spin_account)? else { return Ok(()) };
        require_player(&landed.user, spin_account, player_ledger)?;
        let scheduled = round::pay_instruction(spin_account.address(), player_ledger.address(), self.after);
        if !marker::take(spin_account, Spin::PAY_MARK, &marker::of_instruction(&scheduled), self.after)? {
            return Ok(());
        }

        if landed.amount > 0 {
            vault::settle(
                vault_program, house_ledger, player_ledger, house, house, &HOUSE,
                HOUSE_SEEDS, &Pubkey::new_from_array(landed.mint), landed.amount,
            )?;
        }
        payout::collect(spin_account, analytics_account, &landed, house, Some((magic_context, magic_program)))
    }
}
