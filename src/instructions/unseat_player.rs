use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::ids::FLOOR_HOUSE;
use casino_core::{pda, CoreError};

use crate::state::table::{Seated, Table};

/// The casino floor takes a player off the table, when they leave the station or are booted from
/// it: `LeaveTable`, for the wallet the floor names. A round already open plays out, and once its
/// ball has been on show the wheel stops if nobody is left. A player who is not seated — gone idle
/// and cleared out already, or never seated — and a table nobody has sat at are nothing to do.
/// Accounts: [floor_house (signer), seated (w)]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct UnseatPlayer {
    pub table_id: u64,
    /// The player's wallet.
    pub player:   Pubkey,
}

impl UnseatPlayer {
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
        Seated::load_mut(seated_account)?.leave(&self.player.to_bytes());
        Ok(())
    }
}
