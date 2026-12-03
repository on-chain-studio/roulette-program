use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::guard;

use crate::state::table::Seated;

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
        // No spin is named here, so no key is carried: the store is asked each time.
        guard::acts_for::<crate::Roulette>(signer, &user.address().to_bytes(), &mut [0; 32], Some(session_store))?;
        if let Some(seated) = Seated::at(seated_account, self.table_id)? {
            seated.leave(&user.address().to_bytes());
        }
        Ok(())
    }
}
