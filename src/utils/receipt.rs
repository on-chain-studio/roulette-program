//! A request and its settle. Every move of money is a vault receipt: a request prices it and opens
//! the receipt, and the vault settles it in the same transaction — moving the money, then calling
//! the game back to write what was paid for. A settle that fails unwinds the money with it.

use casino_core::chain::*;
use casino_core::magicblock::EPHEMERAL_VAULT_ID;
use casino_core::receipt::{self, Movement};
use casino_core::CoreError;

use crate::constants::{HOUSE, HOUSE_LEDGER, HOUSE_SEEDS};
use crate::utils::accounts::{require, require_magic_context};

/// The accounts every request opens its receipt over.
/// Accounts: [wallet (signer, consents), user, house, receipt, ephemeral_vault, magic_program,
///            vault_program, house_ledger, magic_context]
pub struct Request<'x> {
    pub wallet:          &'x AccountInfo,
    pub user:            &'x AccountInfo,
    pub house:           &'x AccountInfo,
    pub receipt:         &'x AccountInfo,
    pub ephemeral_vault: &'x AccountInfo,
    pub magic_program:   &'x AccountInfo,
    pub vault_program:   &'x AccountInfo,
    pub house_ledger:    &'x AccountInfo,
    pub magic_context:   &'x AccountInfo,
}

impl Request<'_> {
    /// Refuses unless the wallet signed, the house, its ledger and the Magic context are what
    /// they must be, and the receipt is the wallet's.
    pub fn check(&self) -> ProgramResult {
        if !self.wallet.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        require(self.house, &HOUSE)?;
        require(self.house_ledger, &HOUSE_LEDGER)?;
        require_magic_context(self.magic_context)?;
        if *self.receipt.address() != receipt::address(&crate::ID, self.wallet.address()) {
            return Err(CoreError::InvalidPDA.into());
        }
        Ok(())
    }

    /// Opens the receipt: `movements` between the player and the house, which the vault settles
    /// by calling `callback` back with the player first, then `args`.
    pub fn open(&self, callback: u64, args: &[u8], movements: &[Movement]) -> ProgramResult {
        receipt::create(
            self.vault_program, self.house, self.house_ledger, self.wallet, self.receipt, self.ephemeral_vault,
            self.magic_program, self.magic_context,
            &crate::ID,
            HOUSE_SEEDS,
            &[*self.user.address(), HOUSE],
            callback,
            args,
            movements,
        )
    }
}

/// `amount` of `mint`, player → house.
pub fn to_house(mint: &[u8; 32], amount: u64) -> Movement {
    Movement { mint: Pubkey::new_from_array(*mint), amount, from: 0, to: 1 }
}

/// `amount` of `mint`, house → player.
pub fn to_player(mint: &[u8; 32], amount: u64) -> Movement {
    Movement { mint: Pubkey::new_from_array(*mint), amount, from: 1, to: 0 }
}

/// Refuses unless this is the vault settling a receipt of the house's: every settle callback's
/// first check.
pub fn settled(vault_authority: &AccountInfo, house: &AccountInfo, ephemeral_vault: &AccountInfo) -> ProgramResult {
    receipt::require_callback(vault_authority)?;
    require(house, &HOUSE)?;
    require(ephemeral_vault, &EPHEMERAL_VAULT_ID)
}
