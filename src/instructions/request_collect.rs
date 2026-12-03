use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, CoreError};

use crate::constants::HOUSE_SEEDS;
use crate::error::GameError;
use crate::utils::payout;
use casino_core::request::{self, Request};

/// Prices the landed spin and asks the vault to pay it: what a player's client sends for a spin
/// the house's own payout (`PaySpin`) has not collected. With the ball down there is nothing left
/// to decide, so anyone may ask — the payout goes to the spin's player.
///
/// Only a successful settle marks the spin collected. Marking it here would let an abandoned
/// request consume a win without paying it.
/// Accounts: [user, house, spin, receipt, ephemeral_vault, magic_program, vault_program,
///            wallet (signer), house_ledger, magic_context]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct RequestCollect;

impl RequestCollect {
    #[inline(always)]
    pub fn process(&self, request: &Request, spin_account: &AccountInfo) -> ProgramResult {
        // A win may open a new token slot on the player's ledger; the vault needs the owner's
        // consent for that, which is the wallet signing here.
        request.check::<crate::Roulette>()?;
        pda::validate(&crate::ID, spin_account, &[b"spin", request.user.address().as_ref()])?;

        crate::migrations::markers::migrate_spin(spin_account, request.user.address(), request.house, request.ephemeral_vault, request.magic_program, HOUSE_SEEDS)?;
        let Some(landed) = payout::landed(spin_account)? else {
            return Err(GameError::NotRolled.into());
        };
        if landed.user != *request.user.address() {
            return Err(CoreError::Unauthorized.into());
        }

        // A loss is an empty receipt: the settle moves nothing and still calls back, which marks
        // the spin collected.
        let movements = if landed.amount > 0 { vec![request::to_player(&landed.mint, landed.amount)] } else { vec![] };
        request.open::<crate::Roulette>(crate::RouletteInstruction::RESOLVE_COLLECT, &[], &movements)
    }
}
