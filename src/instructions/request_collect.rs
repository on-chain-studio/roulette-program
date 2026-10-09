use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, receipt, vault, CoreError};

use crate::error::GameError;
use crate::state::spin::{Spin, SpinStatus};

/// Prices the landed spin and asks the vault to pay it. The session key fires this as soon as the
/// ball lands; with nothing left to decide it is permissionless, so an abandoned spin can still
/// be paid out by anyone — to its player.
///
/// Only a successful settlement marks the spin collected. Marking it here would let an abandoned
/// payout request consume a win without paying it.
/// Accounts: [user, house, spin, receipt, ephemeral_vault, magic_program, vault_program,
///            wallet (signer), house_ledger, magic_context]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct RequestCollect;

/// What a landed spin pays. Pure, and shared with `resolve_collect` and the ball's callback, so
/// the number the receipt names, the number the vault moves, the number analytics records and the
/// number the floor shows are all one computation: the engine's payout, folded over the spin's bets
/// where they lie rather than over a copy, since the ball's callback runs it too.
pub fn payout(spin: &Spin) -> Result<u64, ProgramError> {
    spin.wagers()
        .try_fold(0u64, |sum, w| sum.checked_add(roulette_engine::returns(&w, spin.number)?))
        .ok_or(ProgramError::ArithmeticOverflow)
}

impl RequestCollect {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process<'a>(
        &self,
        user: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        receipt_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        vault_program: &AccountInfo,
        wallet: &AccountInfo,
        house_ledger: &AccountInfo,
        magic_context: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;

        // A win may open a new token slot on the player's ledger; the vault needs the owner's
        // consent, which is the session key signing here.
        if !wallet.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }

        let house_bump = pda::validate(program_id, house, &[b"house"])?;
        if *house_ledger.address() != vault::ledger(house.address()) {
            return Err(CoreError::InvalidPDA.into());
        }
        if *receipt_account.address() != receipt::address(program_id, wallet.address()) {
            return Err(CoreError::InvalidPDA.into());
        }
        pda::validate(program_id, spin_account, &[b"spin", user.address().as_ref()])?;

        let terms = *Spin::terms(spin_account)?;
        let amount = {
            let spin = Spin::load(spin_account)?;
            if spin.user != user.address().to_bytes() {
                return Err(CoreError::Unauthorized.into());
            }
            if spin.status != SpinStatus::Rolled as u64 {
                return Err(GameError::NotRolled.into());
            }
            payout(spin)?
        };

        // A loss is an empty receipt: the settle moves nothing and still fires the callback,
        // which marks the spin collected.
        let mut movements = Vec::new();
        if amount > 0 {
            movements.push(receipt::Movement { mint: Pubkey::new_from_array(terms.mint), amount, from: 1, to: 0 });
        }

        receipt::create(
            vault_program, house, house_ledger, wallet, receipt_account, ephemeral_vault,
            magic_program, magic_context,
            program_id,
            &[b"house", &[house_bump]],
            &[*user.address(), *house.address()],
            crate::RouletteInstruction::RESOLVE_COLLECT,
            &[],
            &movements,
        )
    }
}
