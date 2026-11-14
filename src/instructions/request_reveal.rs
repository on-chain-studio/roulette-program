use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{observe, pda, vrf, CoreError};

use crate::error::GameError;
use crate::state::spin::{Spin, SpinStatus};

/// Asks the VRF for the ball of a spin bought before tables had rounds (`round` 0): what such a
/// spin, left unrevealed across the upgrade, is finished by. A spin in a table's round is paid on
/// the table's ball, and is refused here. Permissionless, and asked once: only a `Bought` spin may
/// ask, and a second ask finds it `Requested` and is refused. An answer that never comes leaves the
/// spin waiting.
///
/// When a casino floor station watches this bet, the callback is also handed the house, the Magic
/// context and the Magic program, which is what it needs to schedule the floor's publish.
/// Accounts: [user, house, spin, identity, oracle_queue, slot_hashes, system_program, vrf_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct RequestReveal;

impl RequestReveal {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process<'a>(
        &self,
        user: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        identity: &AccountInfo,
        oracle_queue: &AccountInfo,
        slot_hashes: &AccountInfo,
        system_program: &AccountInfo,
        vrf_program: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        crate::utils::round::require_vrf(oracle_queue, slot_hashes, system_program, vrf_program)?;

        let house_bump = pda::validate(program_id, house, &[b"house"])?;
        let identity_bump = pda::validate(program_id, identity, &[b"identity"])?;
        pda::validate(program_id, spin_account, &[b"spin", user.address().as_ref()])?;

        let generation = {
            let spin = Spin::load_mut(spin_account)?;
            if spin.user != user.address().to_bytes() {
                return Err(CoreError::Unauthorized.into());
            }
            if spin.round != 0 {
                return Err(GameError::TableSpin.into());
            }
            if spin.status != SpinStatus::Bought as u64 {
                return Err(CoreError::WrongStatus.into());
            }
            spin.status = SpinStatus::Requested as u64;
            spin.generation
        };

        // Unique per bet, so no request repeats an earlier input.
        let mut caller_seed = spin_account.address().to_bytes();
        for (i, b) in generation.to_le_bytes().iter().enumerate() {
            caller_seed[i] ^= b;
        }

        let mut callback_accounts = vec![vrf::SerializableAccountMeta {
            pubkey: *spin_account.address(),
            is_signer: false,
            is_writable: true,
        }];
        if Spin::observable(spin_account).is_some_and(|trailer| trailer.observer != [0; 32]) {
            callback_accounts.extend(observe::callback_metas(house.address()));
        }

        vrf::request_randomness(
            program_id, house, identity, identity_bump, oracle_queue, system_program,
            slot_hashes, vrf_program,
            caller_seed,
            crate::RouletteInstruction::CALLBACK_REVEAL.to_le_bytes(),
            callback_accounts,
            // The generation rides the callback so a late answer to an earlier bet is refused
            // rather than landing as this one's ball.
            generation.to_le_bytes().to_vec(),
            &[b"house", &[house_bump]],
            true,
        )
    }
}
