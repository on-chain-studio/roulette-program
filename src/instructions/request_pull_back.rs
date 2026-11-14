use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, receipt, vault, CoreError};
use roulette_engine::MAX_BETS;

use crate::error::GameError;
use crate::instructions::request_bet::PlaceBet;
use crate::state::config::TableConfig;
use crate::state::spin::{Spin, SpinStatus};
use crate::state::table::{Phase, Table};
use crate::utils::layout;

/// Takes chips back off the felt while the round still takes bets: the player names the layout
/// they keep — nothing, to take the whole bet back — and a receipt returns the difference,
/// house → player. Betting is settling, and this is the same settle the other way round, so the
/// stake is back on the player's ledger the moment it lands. The settle callback writes the layout
/// that is left, or takes the spin out of the round if nothing is.
///
/// Only chips already down come back: every spot kept holds no more than it held, and what is
/// kept is a layout the table takes on its own. Only the player decides, by their wallet or the
/// session key that placed the bet, and only before the betting deadline; once the window shuts
/// the layout rides the ball as it stands.
/// Accounts: [wallet (signer), user, house, spin, table, receipt, ephemeral_vault, magic_program,
///            vault_program, house_ledger, magic_context]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct RequestPullBack {
    pub keep: Vec<PlaceBet>,
}

/// What a layout keeps after a pull-back, and what comes back: `keep` must be chips `spin` has
/// down, spot by spot, and a layout `spin`'s terms take, unless it is empty. Shared with the
/// settle callback, so the refund the receipt names and the one the callback records are one
/// computation.
pub fn refund(spin: &Spin, terms: &TableConfig, keep: &[PlaceBet]) -> Result<(u64, u64), ProgramError> {
    let kept = if keep.is_empty() { 0 } else { layout::check(terms, keep)? };
    for bet in keep {
        let on = |kind: u8, a: u8, b: u8| (kind, a, b) == (bet.kind, bet.a, bet.b);
        let down: u64 = spin.wagers().filter(|w| on(w.kind, w.a, w.b)).map(|w| w.amount).sum();
        let wanted: u64 = keep.iter().filter(|k| on(k.kind, k.a, k.b)).map(|k| k.amount).sum();
        if wanted > down {
            return Err(GameError::InvalidBet.into());
        }
    }
    match spin.stake.checked_sub(kept) {
        Some(back) if back > 0 && keep.len() <= MAX_BETS => Ok((kept, back)),
        _ => Err(GameError::InvalidBet.into()),
    }
}

impl RequestPullBack {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        wallet: &AccountInfo,
        user: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        table_account: &AccountInfo,
        receipt_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        vault_program: &AccountInfo,
        house_ledger: &AccountInfo,
        magic_context: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;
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
        if !spin_account.owned_by(program_id) {
            return Err(ProgramError::IllegalOwner);
        }

        let terms = *Spin::terms(spin_account)?;
        let (generation, stake, back) = {
            let spin = Spin::load(spin_account)?;
            if spin.user != user.address().to_bytes() {
                return Err(CoreError::Unauthorized.into());
            }
            // The player's decision, about the player's money.
            let key = wallet.address().to_bytes();
            if key != spin.user && key != spin.consenter {
                return Err(CoreError::Unauthorized.into());
            }
            if spin.status != SpinStatus::Bought as u64 || spin.round == 0 {
                return Err(CoreError::WrongStatus.into());
            }
            open_round(program_id, table_account, spin)?;
            (spin.generation, spin.stake, refund(spin, &terms, &self.keep)?.1)
        };

        let mut args = generation.to_le_bytes().to_vec();
        self.keep.serialize(&mut args).map_err(|_| ProgramError::InvalidInstructionData)?;
        args.extend_from_slice(&stake.to_le_bytes());
        receipt::create(
            vault_program, house, house_ledger, wallet, receipt_account, ephemeral_vault,
            magic_program, magic_context,
            program_id,
            &[b"house", &[house_bump]],
            &[*user.address(), *house.address()],
            crate::RouletteInstruction::RESOLVE_PULL_BACK,
            &args,
            &[receipt::Movement { mint: Pubkey::new_from_array(terms.mint), amount: back, from: 1, to: 0 }],
        )
    }
}

/// Refuses unless `spin` rides the round `table_account` has open, before its deadline.
pub fn open_round(program_id: &Pubkey, table_account: &AccountInfo, spin: &Spin) -> ProgramResult {
    pda::validate(program_id, table_account, &[b"table", &Table::seeds(spin.table_id)])?;
    let t = Table::load_mut(table_account)?;
    if t.round != spin.round as u64 || t.phase() != Phase::Betting || unix_timestamp()? >= t.deadline {
        return Err(crate::error::GameError::BettingClosed.into());
    }
    Ok(())
}
