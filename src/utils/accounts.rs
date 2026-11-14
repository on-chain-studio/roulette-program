//! The checks an instruction makes on the accounts it is handed before it reads them: each of the
//! program's fixed accounts against its constant, and each signer that stands for someone.

use casino_core::chain::*;
use casino_core::ids::FLOOR_HOUSE;
use casino_core::magicblock::MAGIC_CONTEXT_ID;
use casino_core::{pda, vault, CoreError};

use crate::constants::EXECUTOR;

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

/// Refuses unless the house's crank executor signed: the instruction is a task's own fire, and
/// nobody else's.
pub fn require_executor(executor: &AccountInfo) -> ProgramResult {
    if !executor.is_signer() || *executor.address() != EXECUTOR {
        return Err(CoreError::Unauthorized.into());
    }
    Ok(())
}

/// Refuses unless `spin_account` is `user`'s spin and `ledger` their vault ledger: what a task that
/// pays a player from the house names.
pub fn require_player(user: &Pubkey, spin_account: &AccountInfo, ledger: &AccountInfo) -> ProgramResult {
    pda::validate(&crate::ID, spin_account, &[b"spin", user.as_ref()])?;
    require(ledger, &vault::ledger(user))
}

/// Refuses unless the casino floor's house signed.
pub fn require_floor(floor_house: &AccountInfo) -> ProgramResult {
    if !floor_house.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if *floor_house.address() != FLOOR_HOUSE {
        return Err(CoreError::Unauthorized.into());
    }
    Ok(())
}
