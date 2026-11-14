use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::ids::SOL_MINT;
use casino_core::magicblock::EPHEMERAL_VAULT_ID;
use casino_core::observe::{self, Observable};
use casino_core::{pda, receipt, CoreError};
use roulette_engine::MAX_BETS;

use crate::instructions::request_bet::PlaceBet;
use crate::instructions::request_pull_back::{open_round, refund};
use crate::state::analytics::Analytics;
use crate::state::spin::{Bet, Spin, SpinStatus};
use crate::state::table::{Bettors, Table};

/// The settle callback for chips taken back: the difference is back on the player's ledger, so the
/// spin keeps only the layout named. A layout taken back whole leaves the round — off the table's
/// list of bettors, the spin collected and free for the next bet — and the floor shows the chips
/// gone; one taken back in part rides the ball with what is left. The refund is computed again
/// here, from the spin as it stands, the same way the request computed it — and only from the
/// stake the request priced it on: two receipts can settle in one transaction (the wallet's and
/// the session key's), so a layout moved by the other since this request is refused, or this
/// refund would be priced on a layout its receipt never saw.
/// Accounts: [receipt, vault_authority (signer), house, spin, table, bettors, analytics]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ResolvePullBack {
    pub human:      Pubkey,
    /// The bet the request was made on: a pull-back for an earlier bet on this spin is refused.
    pub generation: u64,
    pub keep:       Vec<PlaceBet>,
    /// The spin's stake the request priced the refund on.
    pub seen:       u64,
}

impl ResolvePullBack {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        _receipt_account: &AccountInfo,
        vault_authority: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        table_account: &AccountInfo,
        bettors_account: &AccountInfo,
        analytics_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        if *ephemeral_vault.address() != EPHEMERAL_VAULT_ID {
            return Err(CoreError::InvalidPDA.into());
        }
        pda::validate(program_id, house, &[b"house"])?;
        receipt::require_callback(vault_authority)?;
        pda::validate(program_id, spin_account, &[b"spin", self.human.as_ref()])?;

        let terms = *Spin::terms(spin_account)?;
        let spin = Spin::load_mut(spin_account)?;
        if spin.user != self.human.to_bytes() {
            return Err(CoreError::Unauthorized.into());
        }
        if spin.status != SpinStatus::Bought as u64 || spin.round == 0 || spin.generation != self.generation {
            return Err(CoreError::WrongStatus.into());
        }
        if spin.stake != self.seen {
            return Err(crate::error::GameError::LayoutMoved.into());
        }
        open_round(program_id, table_account, spin)?;
        let (kept, back) = refund(spin, &terms, &self.keep)?;

        spin.stake = kept;
        spin.count = self.keep.len().min(MAX_BETS) as u8;
        spin.bets = [Bet { amount: 0, kind: 0, a: 0, b: 0, _pad: [0; 5] }; MAX_BETS];
        for (slot, bet) in spin.bets.iter_mut().zip(&self.keep) {
            *slot = Bet { amount: bet.amount, kind: bet.kind, a: bet.a, b: bet.b, _pad: [0; 5] };
        }
        let gone = self.keep.is_empty();
        if gone {
            spin.status = SpinStatus::Collected as u64;
            let id = Table::seeds(spin.table_id);
            pda::validate(program_id, bettors_account, &[b"bettors", &id])?;
            let b = Bettors::load_mut(bettors_account)?;
            let key = spin_account.address().to_bytes();
            let len = b.listed().len();
            if let Some(at) = b.listed().iter().position(|k| *k == key) {
                b.spins.copy_within(at + 1..len, at);
                b.spins[len - 1] = [0; 32];
                b.count -= 1;
            }
            Table::load_mut(table_account)?.bettors = b.count as u8;
        }
        let (table_id, placed) = (spin.table_id, spin.placed());

        // The floor shows what is left on the felt, or nothing.
        if let Some(trailer) = Spin::observable(spin_account) {
            let status = if gone { observe::IDLE } else { trailer.status };
            Observable { status, stake: kept, bet: placed, ..trailer }.write(spin_account)?;
        }

        // Intake is settled money, and this much of it went back.
        pda::validate(program_id, analytics_account, &[b"analytics"])?;
        let a = Analytics::load_mut(analytics_account)?;
        if terms.mint == SOL_MINT {
            a.lamports_in = a.lamports_in.saturating_sub(back);
        }
        if gone {
            if let Some(slot) = a.spins_placed.get_mut(table_id as usize) {
                *slot = slot.saturating_sub(1);
            }
        }
        if let Some(intake) = Analytics::intake_mut(analytics_account)? {
            if let Some(row) = intake.stakes.iter_mut().find(|row| row.mint == terms.mint) {
                row.amount = row.amount.saturating_sub(back);
            }
        }
        Ok(())
    }
}
