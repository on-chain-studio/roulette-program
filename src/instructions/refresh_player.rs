use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::ids::FLOOR_HOUSE;
use casino_core::{pda, CoreError};

use crate::state::table::{Seated, Table};

/// The casino floor says a seated player is still at the table: their seat is refreshed as of now,
/// so the table does not let them go idle while the floor keeps them. The floor's table timer sends
/// it each betting window a player bets in, signing with its house — a bet's settle names no seated
/// list, so without it a player who bets every round would go idle after `SEATED_IDLE_SECS`. Seats
/// nobody: a player who is not seated — gone idle and cleared out, or never seated — and a table
/// nobody has sat at are nothing to do.
/// Accounts: [floor_house (signer), seated (w)]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct RefreshPlayer {
    pub table_id: u64,
    /// The player's wallet.
    pub player:   Pubkey,
}

impl RefreshPlayer {
    #[inline(always)]
    pub fn process(&self, floor_house: &AccountInfo, seated_account: &AccountInfo) -> ProgramResult {
        if !floor_house.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        if *floor_house.address() != FLOOR_HOUSE {
            return Err(CoreError::Unauthorized.into());
        }
        pda::validate(&crate::ID, seated_account, &[b"seated", &Table::seeds(self.table_id)])?;
        if seated_account.data_len() == 0 {
            return Ok(());
        }
        Seated::load_mut(seated_account)?.refresh(&self.player.to_bytes(), unix_timestamp()?);
        Ok(())
    }
}
