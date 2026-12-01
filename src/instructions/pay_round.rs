use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{crank, vault};

use crate::constants::{ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS};
use crate::utils::accounts::{require, require_player};
use crate::utils::{payout, round};

/// The house paying a round's landed spins by itself, one each fire: a `settle` from the house's
/// ledger to the player's, signed by the house — a credit needs no consent from the side credited
/// — and the spin collected, so the player's next bet finds it free. A loss moves nothing and is
/// collected all the same. So a player is paid whether or not their page is still open.
///
/// Only the round's own crank fires it (`round::pay_crank`, made by the ball's callback): a fire
/// for each landed spin, a slot apart, the first when the ball has rolled its time from the
/// betting's close, as the people at the table watch it. Each fire pays the first spin still
/// waiting; the fire that leaves none closes the crank. A spin already collected, or closed
/// since, is passed over.
///
/// It credits no referrer: that credit is a task of its own, which this fire has no crank for.
/// Accounts: [house (w), house_ledger (w), vault_program, analytics (w), then a spin (w) and its
///            player's ledger (w) for each, then instructions, crank (w), ephemeral_vault (w),
///            magic_program, hydra]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct PayRound {
    pub table: [u8; 32],
    pub round: u64,
}

impl PayRound {
    #[inline(always)]
    pub fn process(
        &self,
        house: &AccountInfo,
        house_ledger: &AccountInfo,
        vault_program: &AccountInfo,
        analytics_account: &AccountInfo,
        rest: &[AccountInfo],
    ) -> ProgramResult {
        require(house, &HOUSE)?;
        require(house_ledger, &HOUSE_LEDGER)?;
        require(analytics_account, &ANALYTICS)?;
        if rest.len() < crank::TAIL {
            return Err(ProgramError::NotEnoughAccountKeys);
        }
        let (spins, tail) = rest.split_at(rest.len() - crank::TAIL);
        let fire = crank::Fire { instructions: &tail[0], crank: &tail[1], vault: &tail[2], magic_program: &tail[3] };
        fire.require(&HOUSE, &round::pay_seed(&Pubkey::new_from_array(self.table), self.round))?;

        let mut paid = false;
        for pair in spins.chunks_exact(2) {
            let (spin_account, player_ledger) = (&pair[0], &pair[1]);
            if spin_account.data_len() == 0 {
                continue;
            }
            let Ok(Some(landed)) = payout::landed(spin_account) else { continue };
            if require_player(&landed.user, spin_account, player_ledger).is_err() {
                continue;
            }
            if paid {
                // Another is still waiting: the crank's next fire is its.
                return Ok(());
            }
            if landed.amount > 0 {
                vault::settle(
                    vault_program, house_ledger, player_ledger, house, house, &HOUSE,
                    HOUSE_SEEDS, &Pubkey::new_from_array(landed.mint), landed.amount,
                )?;
            }
            payout::collect(spin_account, analytics_account, &landed, house, None)?;
            paid = true;
        }
        fire.close(house, HOUSE_SEEDS)
    }
}
