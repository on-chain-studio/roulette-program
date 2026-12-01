use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::Maker;
use casino_core::{pda, referral, CoreError};

use crate::constants::{ANALYTICS, HOUSE, HOUSE_SEEDS};
use crate::instructions::credit_referral::Credit;
use crate::utils::accounts::require;
use crate::utils::{payout, receipt};

/// The vault's settle callback for a `RequestCollect`: the payout has moved (or there was none),
/// so the spin is collected and free for the next bet. The result stays on it until then.
///
/// A referred spin's referrer is credited their cut of its stake as it is collected: that is the
/// spin's referral crank's to do, which is named after these accounts, and a collect that does not
/// name it credits nobody.
/// Accounts: [receipt, vault_authority (signer), house, spin, ephemeral_vault, magic_program,
///            analytics, then the spin's referral crank (w) and hydra?]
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

        let credit = match rest.first() {
            Some(crank) if *crank.address() == referral::refer_crank(&crate::ID, &HOUSE, spin_account.address()) => {
                Credit::Now(Maker { sponsor: house, sponsor_seeds: HOUSE_SEEDS, crank, vault: ephemeral_vault, magic_program })
            }
            _ => Credit::Nobody,
        };
        payout::collect(spin_account, analytics_account, &landed, credit)
    }
}
