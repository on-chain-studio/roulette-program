use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::referral;

use crate::constants::{ANALYTICS, HOUSE, HOUSE_SEEDS};
use crate::state::spin::Spin;
use crate::utils::accounts::{require, require_magic_context};

/// Finds the referrer behind a referral code: the house's task, scheduled when an unlinked
/// player's stake settled naming one. The code is the referrer's player account in any game;
/// its owner's spin here gets the credit that links the player, if that spin exists.
/// Nobody signs it: the player's spin holds its marker, and the marker of the credit it schedules.
/// Accounts: [house, code, spin (the player's), magic_context, magic_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct LinkReferral {
    pub amount: u64,
    pub generation: u64,
}

impl LinkReferral {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        house: &AccountInfo,
        code: &AccountInfo,
        spin_account: &AccountInfo,
        magic_context: &AccountInfo,
        magic_program: &AccountInfo,
    ) -> ProgramResult {
        require(house, &HOUSE)?;
        require_magic_context(magic_context)?;
        referral::link(
            &crate::ID, house, HOUSE_SEEDS, code, spin_account,
            magic_context, magic_program, b"spin", &ANALYTICS,
            crate::RouletteInstruction::LINK_REFERRAL, crate::RouletteInstruction::CREDIT_REFERRAL,
            self.amount, self.generation, Spin::LINK_MARK, Spin::CREDIT_MARK,
        )
    }
}
