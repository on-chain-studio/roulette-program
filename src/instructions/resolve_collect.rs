use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::Maker;
use casino_core::{pda, referral, CoreError};

use crate::constants::{ANALYTICS, HOUSE, HOUSE_SEEDS};
use crate::instructions::credit_referral::Credit;
use crate::utils::accounts::require;
use crate::utils::{payout, receipt, round};

/// The vault's settle callback for a `RequestCollect`: the payout has moved (or there was none),
/// so the spin is collected and free for the next bet. The result stays on it until then.
///
/// The spin's payout crank is named after these accounts and closed: a spin its player collects
/// is one the crank has not paid, so the crank is there, waiting or refused. A referred spin's
/// referrer is credited their cut of its stake as it is collected: that is the spin's referral
/// crank's to do, named beside it, and a collect that does not name it credits nobody.
/// Accounts: [receipt, vault_authority (signer), house, spin, ephemeral_vault, magic_program,
///            analytics, then the spin's payout crank (w), its referral crank (w)? and hydra]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ResolveCollect {
    pub human: Pubkey,
}

impl ResolveCollect {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        vault_authority: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        analytics_account: &AccountInfo,
        rest: &[AccountInfo],
    ) -> ProgramResult {
        receipt::settled(vault_authority, house, ephemeral_vault)?;
        require(analytics_account, &ANALYTICS)?;
        pda::validate(&crate::ID, spin_account, &[b"spin", self.human.as_ref()])?;

        // Still `Rolled`: a second settle in the same slot finds the spin collected and dies
        // before it can pay twice.
        let Some(landed) = payout::landed(spin_account)? else {
            return Err(CoreError::WrongStatus.into());
        };
        if landed.user != self.human {
            return Err(CoreError::Unauthorized.into());
        }

        if let Some(pay) = round::pay_maker(house, ephemeral_vault, magic_program, spin_account.address(), rest) {
            round::close_pay(&pay)?;
        }
        let refer = referral::refer_crank(&crate::ID, &HOUSE, spin_account.address());
        let credit = match rest.iter().find(|account| *account.address() == refer) {
            Some(crank) => Credit::Now(Maker { sponsor: house, sponsor_seeds: HOUSE_SEEDS, crank, vault: ephemeral_vault, magic_program }),
            None => Credit::Nobody,
        };
        payout::collect(spin_account, analytics_account, &landed, credit)
    }
}
