use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::admin::close_player_account;
use casino_core::chain::*;
use casino_core::{referral, Casino};

use crate::constants::ANALYTICS;
use crate::error::GameError;
use crate::state::analytics::Analytics;
use crate::state::spin::Spin;
use crate::utils::accounts::require;
use crate::utils::round;
use crate::Roulette;

/// Drops a spin and returns its rent to the house. Admin only — a spin is paid-for, so closing
/// one at will would destroy a player's bet; this is the escape hatch for a stranded one. A spin
/// whose player is owed referral earnings is refused until they are paid: what is owed lives on
/// the spin, so closing it would hand the referrer's money to the house. Its player comes off the
/// referral counts with it, so a player who comes back is counted once.
/// A spin with a bet still down has its payout crank, which is named after these and closed with
/// it.
/// Accounts: [admin (signer), house, spin, ephemeral_vault, magic_program, analytics, then the
///            spin's payout crank (w) and hydra, if it has one]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct CloseSpin {
    pub user: Pubkey,
}

impl CloseSpin {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        admin: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        analytics_account: &AccountInfo,
        rest: &[AccountInfo],
    ) -> ProgramResult {
        Roulette::require_admin(admin)?;
        require(analytics_account, &ANALYTICS)?;
        if let Some(pay) = round::pay_maker(house, ephemeral_vault, magic_program, spin_account.address(), rest) {
            round::close_pay(&pay)?;
        }
        if let Some(section) = Spin::referral(spin_account) {
            if section.owed > 0 {
                return Err(GameError::StillOwed.into());
            }
            referral::uncount_player(Analytics::referrals(analytics_account), &section);
        }
        close_player_account::<Roulette>(b"spin", &self.user, admin, house, spin_account, ephemeral_vault, magic_program)
    }
}
