use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::{self, Fire};
use casino_core::magicblock::same_rollup;
use casino_core::referral;

use crate::constants::{ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS};
use crate::instructions::credit_referral::is_spin;
use crate::state::analytics::Analytics;
use crate::state::spin::Spin;
use crate::utils::accounts::{require, require_player};

/// The house paying a referrer what they are owed: a step of the spin's payout crank, which a
/// claim makes, and refused unless it is that crank's own fire.
///
/// It fires twice. First it looks: at the spin and what it is owed, and at whether the referrer's
/// ledger is this rollup's to write — a ledger taken home still reads as present here, so it is
/// its delegation record that is looked at, beside the house ledger's own. Nothing owed, or a
/// ledger that cannot be paid, closes the crank and what is owed stays owed. Otherwise it puts the
/// paying step in its own place (`pays`), which settles it and closes the crank.
/// To look — accounts: [house (w), spin, player_ledger, its delegation record, the house ledger's
///            delegation record, instructions, crank (w), ephemeral_vault (w), magic_program, hydra]
/// To pay — accounts: [house (w), house_ledger (w), spin (w), player_ledger (w), vault_program,
///            analytics (w), instructions, crank (w), ephemeral_vault (w), magic_program, hydra]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct PayReferral {
    pub pays: bool,
}

impl PayReferral {
    #[inline(always)]
    pub fn process(&self, house: &AccountInfo, rest: &[AccountInfo]) -> ProgramResult {
        require(house, &HOUSE)?;
        let (own, tail) = rest.split_at_checked(rest.len().wrapping_sub(crank::TAIL)).ok_or(ProgramError::NotEnoughAccountKeys)?;
        let fire = Fire { instructions: &tail[0], crank: &tail[1], vault: &tail[2], magic_program: &tail[3] };

        if !self.pays {
            let [spin_account, _ledger, record, house_record] = own else { return Err(ProgramError::NotEnoughAccountKeys) };
            fire.require(&HOUSE, &referral::pay_seed(&crate::ID, spin_account.address()))?;
            let owed = is_spin(spin_account) && Spin::referral(spin_account).is_some_and(|section| section.owed > 0);
            if !owed || !same_rollup(record, house_record) {
                return fire.close(house, HOUSE_SEEDS);
            }
            let user = Pubkey::new_from_array(Spin::load(spin_account)?.user);
            let pay = referral::pay_instruction(
                &crate::ID, &HOUSE, spin_account.address(), &user, &ANALYTICS, crate::RouletteInstruction::PAY_REFERRAL, true,
            );
            return fire.maker(house, HOUSE_SEEDS).next(&pay, referral::pay_seed(&crate::ID, spin_account.address()));
        }

        let [house_ledger, spin_account, player_ledger, vault_program, analytics_account] = own else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        fire.require(&HOUSE, &referral::pay_seed(&crate::ID, spin_account.address()))?;
        require(house_ledger, &HOUSE_LEDGER)?;
        require(analytics_account, &ANALYTICS)?;
        if let Some(mut section) = Spin::referral(spin_account).filter(|_| is_spin(spin_account)) {
            let user = Pubkey::new_from_array(Spin::load(spin_account)?.user);
            require_player(&user, spin_account, player_ledger)?;
            let owed = referral::take_owed(&mut section, Analytics::referrals(analytics_account));
            if owed > 0 {
                Spin::write_referral(spin_account, &section)?;
                referral::pay(vault_program, house, house_ledger, player_ledger, HOUSE_SEEDS, owed)?;
            }
        }
        fire.close(house, HOUSE_SEEDS)
    }
}
