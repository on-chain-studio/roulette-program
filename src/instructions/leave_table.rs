use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;

use crate::state::table::Seated;
use crate::utils::accounts::require_acts_for;

/// A player gets up from a table. A round already open plays out — its bets are paid on its ball
/// — and once that ball has been on show the wheel stops if nobody is left. Leaving a table one is
/// not seated at does nothing. Signed by the wallet `user` or a key its session store allows here.
/// Accounts: [signer, user, session_store, seated (w)]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct LeaveTable {
    pub table_id: u64,
}

impl LeaveTable {
    #[inline(always)]
    pub fn process(&self, signer: &AccountInfo, user: &AccountInfo, session_store: &AccountInfo, seated_account: &AccountInfo) -> ProgramResult {
        require_acts_for(signer, user, session_store)?;
        if let Some(seated) = Seated::at(seated_account, self.table_id)? {
            seated.leave(&user.address().to_bytes());
        }
        Ok(())
    }
}
