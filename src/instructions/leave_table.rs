use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::pda;

use crate::state::table::{Seated, Table};

/// A player gets up from a table. A round already open plays out — its bets are paid on its ball
/// — and once that ball has been on show the wheel stops if nobody is left. Leaving a table one is
/// not seated at does nothing.
/// Accounts: [player (signer), seated (w)]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct LeaveTable {
    pub table_id: u64,
}

impl LeaveTable {
    #[inline(always)]
    pub fn process(&self, player: &AccountInfo, seated_account: &AccountInfo) -> ProgramResult {
        if !player.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        pda::validate(&crate::ID, seated_account, &[b"seated", &Table::seeds(self.table_id)])?;
        if seated_account.data_len() == 0 {
            return Ok(());
        }
        Seated::load_mut(seated_account)?.leave(&player.address().to_bytes());
        Ok(())
    }
}
