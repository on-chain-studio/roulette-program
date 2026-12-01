use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::{self, Fire, Maker};
use casino_core::{referral, vault};

use crate::constants::{ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS};
use crate::error::GameError;
use crate::instructions::credit_referral::Credit;
use crate::state::spin::{Spin, SpinStatus};
use crate::utils::accounts::{require, require_player};
use crate::utils::{payout, round};

/// The house paying a landed spin by itself: a `settle` from the house's ledger to the player's,
/// signed by the house — a credit needs no consent from the side credited — and the spin
/// collected, so the player's next bet finds it free. A loss moves nothing and is collected all
/// the same. So a player is paid whether or not their page is still open.
///
/// It is the fire of the spin's payout crank (`round::pay_crank`), which the bet makes to fire
/// when the round's ball has rolled its time, and it is refused unless it is that crank's own
/// fire. Paying the spin closes the crank: a spin that is not collected has its crank, and one
/// that is has none.
///
/// A fire that cannot run — the player's ledger is not on the rollup — leaves the crank where it
/// is, and the spin as it landed: that is what the player is owed, and their own `RequestCollect`
/// pays it and closes the crank. A fire that finds the ball not landed yet fails, so the crank
/// stays due and is fired again a little later.
///
/// A spin whose bet was linked, or naming a code, names its referral crank after these: paying it
/// makes that crank credit the referrer their cut of the stake.
/// Accounts: [house (w), house_ledger (w), spin (w), player_ledger (w), vault_program,
///            analytics (w), the spin's referral crank (w)?, instructions, crank (w),
///            ephemeral_vault (w), magic_program, hydra]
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
        rest: &[AccountInfo],
    ) -> ProgramResult {
        require(house, &HOUSE)?;
        require(house_ledger, &HOUSE_LEDGER)?;
        require(analytics_account, &ANALYTICS)?;
        let (own, tail) = rest.split_at_checked(rest.len().wrapping_sub(crank::TAIL)).ok_or(ProgramError::NotEnoughAccountKeys)?;
        let fire = Fire { instructions: &tail[0], crank: &tail[1], vault: &tail[2], magic_program: &tail[3] };
        fire.require(&HOUSE, &round::pay_seed(spin_account.address()))?;
        let refer = || own.first().map(|crank| Maker { sponsor: house, sponsor_seeds: HOUSE_SEEDS, crank, vault: fire.vault, magic_program: fire.magic_program });

        let landed = payout::landed(spin_account)?.filter(|landed| require_player(&landed.user, spin_account, player_ledger).is_ok());
        let Some(landed) = landed else {
            // The ball has not landed yet: the fire fails, so the crank stays due and is fired
            // again a little later.
            if Spin::load(spin_account)?.status != SpinStatus::Collected as u64 {
                return Err(GameError::NotRolled.into());
            }
            // Collected by its player since: nothing is owed. Its referral crank was named, so it
            // is made — the rollup refuses a transaction naming one it does not make — to find no
            // code and close.
            if let Some(maker) = refer() {
                referral::schedule_link(
                    &crate::ID, &maker, &Pubkey::default(), spin_account.address(), crate::RouletteInstruction::LINK_REFERRAL, 0,
                )?;
            }
            return fire.close(house, HOUSE_SEEDS);
        };

        if landed.amount > 0 {
            vault::settle(
                vault_program, house_ledger, player_ledger, house, house, &HOUSE,
                HOUSE_SEEDS, &Pubkey::new_from_array(landed.mint), landed.amount,
            )?;
        }
        payout::collect(spin_account, analytics_account, &landed, refer().map_or(Credit::Nobody, Credit::Now))?;
        fire.close(house, HOUSE_SEEDS)
    }
}
