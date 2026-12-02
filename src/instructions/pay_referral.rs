use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::referral;

use crate::constants::{ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS};
use crate::state::analytics::Analytics;
use crate::state::spin::Spin;
use crate::utils::accounts::{require, require_player};

/// The house paying a referrer what they are owed, fired by the task a claim schedules. Nobody
/// signs it and it carries no marker: it only pays the spin's own player what the spin says they
/// are owed, once, which anyone may ask for with a claim. Nothing owed by the time it fires is
/// nothing to do.
/// Accounts: [house, house_ledger, spin, player_ledger, vault_program, analytics]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct PayReferral;

impl PayReferral {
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
    ) -> ProgramResult {
        require(house, &HOUSE)?;
        require(house_ledger, &HOUSE_LEDGER)?;
        require(analytics_account, &ANALYTICS)?;
        let Some(mut section) = Spin::referral(spin_account) else { return Ok(()) };
        let user = Pubkey::new_from_array(Spin::load(spin_account)?.user);
        require_player(&user, spin_account, player_ledger)?;
        let owed = referral::take_owed(&mut section, Analytics::referrals(analytics_account));
        if owed == 0 {
            return Ok(());
        }
        Spin::write_referral(spin_account, &section)?;
        referral::pay(vault_program, house, house_ledger, player_ledger, HOUSE_SEEDS, owed)
    }
}
