use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::{EPHEMERAL_VAULT_ID, MAGIC_CONTEXT_ID, MAGIC_PROGRAM_ID};
use casino_core::{observe, pda, receipt, CoreError};

use crate::instructions::credit_referral::credit_stake;
use crate::instructions::request_collect::payout;
use crate::state::analytics::Analytics;
use crate::state::spin::{Spin, SpinStatus};

/// The settle callback: the payout has moved (or there was none), so the spin is collected and
/// ready for the next bet. The result stays on it until then.
/// A referred spin's referrer is credited their cut of its stake as it is collected here; that
/// takes the magic context after these, which an older client does not send.
/// Accounts: [receipt, vault_authority (signer), house, spin, ephemeral_vault, magic_program,
///            analytics, magic_context?]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ResolveCollect {
    pub human: Pubkey,
}

impl ResolveCollect {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process<'a>(
        &self,
        _receipt_account: &AccountInfo,
        vault_authority: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        analytics_account: &AccountInfo,
        rest: &[AccountInfo],
    ) -> ProgramResult {
        let program_id = &crate::ID;

        if *ephemeral_vault.address() != EPHEMERAL_VAULT_ID {
            return Err(CoreError::InvalidPDA.into());
        }
        let house_bump = pda::validate(program_id, house, &[b"house"])?;

        receipt::require_callback(vault_authority)?;

        pda::validate(program_id, spin_account, &[b"spin", self.human.as_ref()])?;
        let (table_id, amount, mint) = {
            let terms = *Spin::terms(spin_account)?;
            let spin = Spin::load(spin_account)?;
            if spin.user != self.human.to_bytes() {
                return Err(CoreError::Unauthorized.into());
            }
            // Still `Rolled`: a second settle in the same slot finds it collected and dies before
            // it can pay twice.
            if spin.status != SpinStatus::Rolled as u64 {
                return Err(CoreError::WrongStatus.into());
            }
            (spin.table_id, payout(spin)?, terms.mint)
        };

        pda::validate(program_id, analytics_account, &[b"analytics"])?;
        let a = Analytics::load_mut(analytics_account)?;
        if amount > 0 {
            casino_core::analytics::record_payout(&mut a.payouts, &mint, amount);
        }
        if let Some(slot) = a.spins_collected.get_mut(table_id as usize) {
            casino_core::analytics::count(slot);
        }

        Spin::load_mut(spin_account)?.status = SpinStatus::Collected as u64;
        // Paid out: the floor shows the ball and what it paid until the next bet, settled.
        Spin::observe(spin_account, observe::SETTLED, amount)?;
        // The house signs the schedule into the magic program, so it must be the real one.
        let magic = rest
            .iter()
            .find(|a| *a.address() == MAGIC_CONTEXT_ID)
            .filter(|_| *magic_program.address() == MAGIC_PROGRAM_ID)
            .map(|context| (context, magic_program));
        credit_stake(spin_account, house, house_bump, magic)
    }
}
