use borsh::{BorshDeserialize, BorshSerialize};
use bytemuck::Zeroable;
use casino_core::chain::*;
use casino_core::{pda, Casino};
use roulette_engine::{MAX_BETS, RETURN};

use crate::error::GameError;
use crate::state::config::*;
use crate::Roulette;

/// Writes one table of the public shelf: its chip, its limits and the most a spin may pay.
/// Admin only. One table per transaction, at an index already published (a rewrite) or the next
/// one (an addition) — never past it, which would publish the zeroed slots in between.
/// Accounts: [admin (signer), config]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct SetTable {
    pub index:      u8,
    pub step:       u64,
    pub min_bet:    u64,
    pub max_bet:    u64,
    pub max_payout: u64,
    pub mint:       [u8; 32],
    pub shown_in:   u32,
}

const BAD: ProgramError = ProgramError::InvalidInstructionData;

fn need(ok: bool) -> Result<(), ProgramError> {
    if ok { Ok(()) } else { Err(BAD) }
}

impl SetTable {
    /// Everything a bet relies on, plus what an admin can plausibly mistype. A published table is
    /// played from a copy of these bytes, so limits a layout can never meet would only strand the
    /// table, and limits a layout cannot be paid under would strand a bet.
    pub fn validate(&self) -> Result<(), ProgramError> {
        need(self.step > 0)?;
        need(self.min_bet >= self.step && self.min_bet % self.step == 0)?;
        need(self.max_bet >= self.min_bet && self.max_bet % self.step == 0)?;
        // A straight-up at the minimum must be payable, or the table refuses its own smallest bet.
        let smallest = self.min_bet.checked_mul(RETURN).ok_or(BAD)?;
        need(self.max_payout >= smallest)?;
        // A typo guard, not a design limit: no layout can return more than every bet at the
        // maximum, each straight-up and each winning.
        let largest = self.max_bet.checked_mul(RETURN).and_then(|r| r.checked_mul(MAX_BETS as u64)).ok_or(BAD)?;
        need(self.max_payout <= largest)?;
        Ok(())
    }

    #[doc(hidden)]
    pub fn build_for_test(&self) -> TableConfig { self.build() }

    fn build(&self) -> TableConfig {
        let mut t = TableConfig::zeroed();
        t.step = self.step;
        t.min_bet = self.min_bet;
        t.max_bet = self.max_bet;
        t.max_payout = self.max_payout;
        t.shown_in = self.shown_in;
        t.mint = self.mint;
        t
    }

    #[inline(always)]
    pub fn process<'a>(
        &self,
        admin: &AccountInfo,
        config_account: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;

        Roulette::require_admin(admin)?;
        pda::validate(program_id, config_account, &[b"config"])?;
        self.validate()?;

        let index = self.index as usize;
        if index as u64 > Config::load(config_account)?.count {
            return Err(GameError::InvalidTable.into());
        }
        *Config::slot_mut(config_account, index)? = self.build();
        Config::publish(config_account, index)
    }
}
