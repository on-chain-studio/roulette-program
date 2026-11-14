use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::{MAGIC_CONTEXT_ID, MAGIC_PROGRAM_ID};
use casino_core::vault;

use crate::constants::{ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS};
use crate::state::spin::Spin;
use crate::utils::accounts::{require, require_executor, require_player};
use crate::utils::payout;

/// The house paying a landed spin by itself: a `settle` from the house's ledger to the player's,
/// signed by the house — a credit needs no consent from the side credited — and the spin
/// collected, so the player's next bet finds it free. A loss moves nothing and is collected all
/// the same. The task the ball's callback schedules for every spin in the round fires this, so the
/// player is paid whether or not their page is still open.
///
/// Only that task runs it, signed by the house's crank executor. Its one paying fire lands when
/// the ball has rolled its time from the betting's close, as the people at the table watch it;
/// the at-once fire the scheduler makes first is only noted (`Spin::arming`). What the paying fire
/// cannot pay stays uncollected, for the player's own `RequestCollect`; it is never retried. A
/// spin already collected, or closed since, is left as it is.
/// Accounts: [house, house_ledger, spin, player_ledger, vault_program, analytics, executor (s),
///            magic_context, magic_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct PaySpin;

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
        executor: &AccountInfo,
        magic_context: &AccountInfo,
        magic_program: &AccountInfo,
    ) -> ProgramResult {
        require(house, &HOUSE)?;
        require(house_ledger, &HOUSE_LEDGER)?;
        require(analytics_account, &ANALYTICS)?;
        require(magic_context, &MAGIC_CONTEXT_ID)?;
        require(magic_program, &MAGIC_PROGRAM_ID)?;
        require_executor(executor)?;

        if spin_account.data_len() == 0 {
            return Ok(());
        }
        let Some(landed) = payout::landed(spin_account)? else { return Ok(()) };
        require_player(&landed.user, spin_account, player_ledger)?;
        let s = Spin::load_mut(spin_account)?;
        if s.arming != 0 {
            s.arming = 0;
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
