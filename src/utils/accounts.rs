//! The checks an instruction makes on the accounts it is handed before it reads them: each of the
//! program's fixed accounts against its constant, and each signer that stands for someone.

use casino_core::chain::*;
use casino_core::magicblock::MAGIC_CONTEXT_ID;
use casino_core::{pda, session, vault, CoreError};

/// Refuses unless `account` is the one at `key`.
pub fn require(account: &AccountInfo, key: &Pubkey) -> ProgramResult {
    if account.address() != key {
        return Err(CoreError::InvalidPDA.into());
    }
    Ok(())
}

/// Refuses unless `magic_context` is the rollup's Magic context: the house signs what it
/// schedules there.
pub fn require_magic_context(magic_context: &AccountInfo) -> ProgramResult {
    require(magic_context, &MAGIC_CONTEXT_ID)
}

/// Refuses unless `spin_account` is `user`'s spin and `ledger` their vault ledger: what a task that
/// pays a player from the house names.
pub fn require_player(user: &Pubkey, spin_account: &AccountInfo, ledger: &AccountInfo) -> ProgramResult {
    pda::validate(&crate::ID, spin_account, &[b"spin", user.as_ref()])?;
    require(ledger, &vault::ledger(user))
}

/// Refuses unless `signer` signed and may act for the wallet `user` here: it is the wallet, or a
/// key the wallet's session `store` at the vault allows this program now. No key is kept: whoever
/// signs is checked against the wallet each time.
pub fn require_acts_for(signer: &AccountInfo, user: &AccountInfo, store: &AccountInfo) -> ProgramResult {
    if !signer.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !session::acts_for(signer, store, &crate::ID, &user.address().to_bytes())? {
        return Err(CoreError::Unauthorized.into());
    }
    Ok(())
}
