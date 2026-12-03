use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::{MAGIC_CONTEXT_ID, MAGIC_PROGRAM_ID};
use casino_core::{pda, CoreError};

use crate::constants::ANALYTICS;
use casino_core::guard;
use casino_core::request;

use crate::utils::payout;

/// The vault's settle callback for a `RequestCollect`: the payout has moved (or there was none),
/// so the spin is collected and free for the next bet. The result stays on it until then.
///
/// A referred spin's referrer is credited their cut of its stake as it is collected; scheduling
/// that takes the Magic context after these accounts, and a collect that does not name it credits
/// nobody.
/// Accounts: [receipt, vault_authority (signer), house, spin, ephemeral_vault, magic_program,
///            analytics, magic_context?]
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
        request::settled::<crate::Roulette>(vault_authority, house, ephemeral_vault)?;
        guard::require(analytics_account, &ANALYTICS)?;
        pda::validate(&crate::ID, spin_account, &[b"spin", self.human.as_ref()])?;

        // Still `Rolled`: a second settle in the same slot finds the spin collected and dies
        // before it can pay twice.
        let Some(landed) = payout::landed(spin_account)? else {
            return Err(CoreError::WrongStatus.into());
        };
        if landed.user != self.human {
            return Err(CoreError::Unauthorized.into());
        }

        // The house signs the credit's schedule into the Magic program, so it must be the real one.
        let magic = rest
            .iter()
            .find(|a| *a.address() == MAGIC_CONTEXT_ID)
            .filter(|_| *magic_program.address() == MAGIC_PROGRAM_ID)
            .map(|context| (context, magic_program));
        payout::collect(spin_account, analytics_account, &landed, house, magic)
    }
}
