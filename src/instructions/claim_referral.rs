use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::Maker;
use casino_core::magicblock::EPHEMERAL_VAULT_ID;
use casino_core::{pda, referral, CoreError};

use crate::constants::{ANALYTICS, HOUSE, HOUSE_SEEDS};
use crate::utils::accounts::require;

/// Asks the house to pay a referrer what they are owed: makes the spin's payout crank
/// (`referral::pay_crank`), whose `PayReferral` looks at what is owed and at the referrer's
/// ledger, and settles it there if it can. Names no ledger, so anyone may send it; the money only
/// ever goes to the spin's own player.
///
/// The crank is made whatever the spin holds, or whether there is one: a claim that did less for
/// a spin with nothing owed would tell anyone who asks whether a wallet has earnings waiting.
/// Accounts: [claimer (signer), user, house (w), spin, crank (w), ephemeral_vault (w),
///            magic_program, hydra]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ClaimReferral;

impl ClaimReferral {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        claimer: &AccountInfo,
        user: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        crank: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        if !claimer.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        require(house, &HOUSE)?;
        require(ephemeral_vault, &EPHEMERAL_VAULT_ID)?;
        pda::validate(program_id, spin_account, &[b"spin", user.address().as_ref()])?;
        if *crank.address() != referral::pay_crank(program_id, &HOUSE, spin_account.address()) {
            return Err(CoreError::InvalidPDA.into());
        }
        let maker = Maker { sponsor: house, sponsor_seeds: HOUSE_SEEDS, crank, vault: ephemeral_vault, magic_program };
        referral::schedule_pay(
            program_id, &maker, spin_account.address(), user.address(), &ANALYTICS, crate::RouletteInstruction::PAY_REFERRAL,
        )
    }
}
