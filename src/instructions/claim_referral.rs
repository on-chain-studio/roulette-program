use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, referral};

use crate::constants::{ANALYTICS, HOUSE, HOUSE_SEEDS};
use crate::state::spin::Spin;
use crate::utils::accounts::{require, require_magic_context};

/// Asks the house to pay a referrer what they are owed: schedules its `PayReferral`, which settles
/// it into the referrer's ledger. Names no ledger, so anyone may send it; the money only ever goes
/// to the spin's own player. The payout's marker is written on the spin.
/// Accounts: [claimer (signer), user, house, spin, magic_context, magic_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ClaimReferral;

impl ClaimReferral {
    #[inline(always)]
    pub fn process(
        &self,
        claimer: &AccountInfo,
        user: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        magic_context: &AccountInfo,
        magic_program: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        if !claimer.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        require(house, &HOUSE)?;
        require_magic_context(magic_context)?;
        pda::validate(program_id, spin_account, &[b"spin", user.address().as_ref()])?;
        // Nothing owed, or no account at all, is not refused: a refusal would tell anyone who asks
        // whether a wallet has earnings waiting.
        let Some(section) = Spin::referral(spin_account) else { return Ok(()) };
        if section.owed == 0 {
            return Ok(());
        }
        referral::schedule_pay(
            program_id, house, HOUSE_SEEDS, magic_context, magic_program,
            spin_account, Spin::REFER_PAY_MARK, user.address(), &ANALYTICS, crate::RouletteInstruction::PAY_REFERRAL,
        )
    }
}
