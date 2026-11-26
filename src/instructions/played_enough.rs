use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, quests};

use crate::constants::QUEST_VERIFIER;
use crate::error::GameError;
use crate::state::spin::Spin;

/// Whether `wallet` has had at least `times` bets ride a ball, and on at least `days` days of the
/// running week (Monday to Sunday, UTC), for MagicBlock Quests. Once and no days asks whether the
/// wallet has ever played.
///
/// Answers the quest verifier key alone, and only by simulation: a spin is private to its player
/// on the TEE, so nobody else may learn even that it exists. Every other caller gets the same
/// `Unauthorized`, refused before the spin is looked at, whether it is there or not.
///
/// The answer is success or `NotPlayed`, never return data: the TEE runs a simulation that names
/// an account the caller may not read, then blanks its logs, compute units and return data — but
/// not its result.
/// Accounts: [verifier (signer), spin]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct PlayedEnough {
    pub wallet: Pubkey,
    pub times:  u64,
    pub days:   u8,
}

impl PlayedEnough {
    #[inline(always)]
    pub fn process(&self, verifier: &AccountInfo, spin: &AccountInfo) -> ProgramResult {
        quests::require_verifier(verifier, &QUEST_VERIFIER)?;
        pda::validate(&crate::ID, spin, &[b"spin", self.wallet.as_ref()])?;
        match Spin::quests(spin) {
            Some(q) if q.played(self.times, self.days, unix_timestamp()?) => Ok(()),
            _ => Err(GameError::NotPlayed.into()),
        }
    }
}
