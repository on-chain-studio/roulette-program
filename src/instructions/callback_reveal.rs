use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{observe, pda, vrf, CoreError};

use crate::constants::{HOUSE, HOUSE_BUMP};
use crate::instructions::request_collect::payout;
use crate::state::spin::{Spin, SpinStatus};

/// The VRF oracle's answer: 32 bytes of randomness signed by the VRF identity scoped to this
/// program, and the pocket the ball lands in. There is no decision between the ball and the
/// payout, so the pocket is written here; the seed is kept so anyone can re-derive it.
///
/// The seed and the pocket are also the floor's result, with what the layout pays there. If a
/// station watches this bet, `RequestReveal` named the house, the Magic context and the Magic
/// program after the spin, and with them the house schedules the floor's publish. A callback
/// without them — requested before a station sat down, or before this program knew how — just
/// lands the ball.
/// Accounts: [vrf_identity (signer), spin, house?, magic_context?, magic_program?]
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
        rest: &[AccountInfo],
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

        let Some(mut trailer) = Spin::observable(spin_account) else { return Ok(()) };
        trailer.status = observe::RESULT;
        trailer.round = 0;
        trailer.result = Spin::shown(&spin.seed, spin.number);
        // What the layout returns there, as the collect will price it. It cannot overflow: the
        // bet's worst case over every pocket was bounded by the table when it was placed.
        trailer.paid = payout(spin)?;
        trailer.write(spin_account)?;

        if trailer.observer == [0; 32] {
            return Ok(());
        }
        // The accounts came from this program's own request, but the house still has to be the
        // house: it pays for the publish and signs for it. Anything else is a callback that
        // cannot publish, and the ball has landed all the same.
        if !observe::can_publish(&HOUSE, rest) {
            return Ok(());
        }
        observe::schedule_publish(
            program_id, &rest[0], &[b"house", &[HOUSE_BUMP]], &rest[1], &rest[2],
            spin_account, &trailer.observer, &spin.user,
        )
    }
}
