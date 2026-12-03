//! The checks an instruction makes on a player's accounts before it reads them. The game's fixed
//! accounts and its signers are checked by `casino_core::guard`.

use casino_core::chain::*;
use casino_core::play::Play;
use casino_core::{guard, vault};

use crate::state::spin::Spin;

/// Refuses unless `spin_account` is `user`'s spin and `ledger` their vault ledger: what a task that
/// pays a player from the house names.
pub fn require_player(user: &Pubkey, spin_account: &AccountInfo, ledger: &AccountInfo) -> ProgramResult {
    Spin::validate(spin_account, user.as_ref())?;
    guard::require(ledger, &vault::ledger(user))
}
