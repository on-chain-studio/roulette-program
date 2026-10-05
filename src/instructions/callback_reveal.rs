use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, vrf, CoreError};

use crate::state::spin::{Spin, SpinStatus};

/// The VRF oracle's answer: 32 bytes of randomness signed by the VRF identity scoped to this
/// program, and the pocket the ball lands in. There is no decision between the ball and the
/// payout, so the pocket is written here; the seed is kept so anyone can re-derive it.
/// Accounts: [vrf_identity (signer), spin]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct CallbackReveal {
    pub randomness: [u8; 32],
    /// The bet this seed was requested for, echoed from the request's callback args.
    pub generation: u64,
}

impl CallbackReveal {
    #[inline(always)]
    pub fn process<'a>(
        &self,
        vrf_identity: &AccountInfo,
        spin_account: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;

        if !vrf_identity.is_signer() || *vrf_identity.address() != vrf::scoped_identity(program_id) {
            return Err(ProgramError::MissingRequiredSignature);
        }

        let spin = Spin::load_mut(spin_account)?;
        if spin.status != SpinStatus::Requested as u64 || spin.generation != self.generation {
            return Err(CoreError::WrongStatus.into());
        }
        // The VRF identity signs whatever request named it; bind the callback to this user's spin.
        pda::validate(program_id, spin_account, &[b"spin", spin.user.as_ref()])?;

        spin.seed = self.randomness;
        spin.number = roulette_engine::spin(&self.randomness);
        spin.status = SpinStatus::Rolled as u64;

        Ok(())
    }
}
