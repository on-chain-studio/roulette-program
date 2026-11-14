use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;

use crate::instructions::join_table::Wheel;
use crate::utils::accounts::require_floor;

/// The casino floor seats a player at the table: `JoinTable`, but for the player's wallet, which
/// the floor names, rather than for whoever signs. The floor signs with its house when the player
/// sits down at a roulette station, so the seat follows the wallet — the one their bets refresh —
/// and never a session key. Seating someone already seated refreshes them; the first to sit at a
/// still wheel starts it, with a round open at once.
/// Accounts: [floor_house (signer), [`Wheel`]'s]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct SeatPlayer {
    pub table_id: u64,
    /// The player's wallet.
    pub player:   Pubkey,
}

impl SeatPlayer {
    #[inline(always)]
    pub fn process(&self, floor_house: &AccountInfo, wheel: &Wheel) -> ProgramResult {
        require_floor(floor_house)?;
        wheel.seat(self.table_id, &self.player.to_bytes())
    }
}
