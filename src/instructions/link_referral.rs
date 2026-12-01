use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::Fire;
use casino_core::referral;

use crate::constants::{ANALYTICS, HOUSE, HOUSE_SEEDS};
use crate::utils::accounts::require;

/// Finds the referrer behind a referral code: the first step of the player's referral crank, made
/// when an unlinked player's stake settled naming one, and refused unless it is that crank's own
/// fire. The code is the referrer's player account in any game; its owner's spin here is then
/// looked at by the credit this step puts in its own place, which links the player if that spin
/// exists. A code that names no one closes the crank.
/// Accounts: [house (w), code, spin (the player's), instructions, crank (w), ephemeral_vault (w),
///            magic_program, hydra]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct LinkReferral {
    pub amount: u64,
}

impl LinkReferral {
    #[inline(always)]
    pub fn process(&self, house: &AccountInfo, code: &AccountInfo, spin_account: &AccountInfo, fire: &Fire) -> ProgramResult {
        require(house, &HOUSE)?;
        referral::link(
            &crate::ID, fire, house, HOUSE_SEEDS, code, spin_account, b"spin", &ANALYTICS,
            crate::RouletteInstruction::CREDIT_REFERRAL, self.amount,
        )
    }
}
