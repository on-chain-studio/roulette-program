use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;

use crate::state::table::Seated;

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
        if let Some(seated) = Seated::at(seated_account, self.table_id)? {
            seated.leave(&player.address().to_bytes());
        }
        Ok(())
    }
}
