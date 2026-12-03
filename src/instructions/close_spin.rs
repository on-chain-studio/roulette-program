use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::admin::close_player_account;
use casino_core::chain::*;
use casino_core::play::Referred;
use casino_core::referral;
use casino_core::guard;
use casino_core::Casino;

use crate::constants::ANALYTICS;
use crate::error::GameError;
use crate::state::analytics::Analytics;
use crate::state::spin::Spin;
use crate::Roulette;

/// Drops a spin and returns its rent to the house. Admin only — a spin is paid-for, so closing
/// one at will would destroy a player's bet; this is the escape hatch for a stranded one. A spin
/// whose player is owed referral earnings is refused until they are paid: what is owed lives on
/// the spin, so closing it would hand the referrer's money to the house. Its player comes off the
/// referral counts with it, so a player who comes back is counted once.
/// Accounts: [admin (signer), house, spin, ephemeral_vault, magic_program, analytics]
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
    ) -> ProgramResult {
        // Before anything is read: a stranger learns nothing of the spin, not even that it is owed.
        Roulette::require_admin(admin)?;
        guard::require(analytics_account, &ANALYTICS)?;
        if let Some(section) = Spin::referral(spin_account) {
            if section.owed > 0 {
                return Err(GameError::StillOwed.into());
            }
            referral::uncount_player(Analytics::referrals(analytics_account), &section);
        }
        close_player_account::<Roulette>(b"spin", &self.user, admin, house, spin_account, ephemeral_vault, magic_program)
    }
}
