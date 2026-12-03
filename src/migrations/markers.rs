//! Accounts of an earlier layout, brought to today's. All of it is here: once no spin or list
//! from before is left, this file and its calls go.

use casino_core::chain::*;
use casino_core::magicblock::resize_ephemeral_account;

use crate::state::spin::{Spin, VERSION};

/// A spin of any version but today's cannot be read, so it is written anew: today's size, its
/// player's, nothing on it. The version on the account decides, never its size.
pub fn migrate_spin(account: &AccountInfo, user: &Pubkey, house: &AccountInfo, ephemeral_vault: &AccountInfo, magic_program: &AccountInfo, house_seeds: &[&[u8]]) -> ProgramResult {
    if account.data_len() == 0 || !account.owned_by(&crate::ID) || Spin::version(account) == Some(VERSION) {
        return Ok(());
    }
    if account.data_len() != Spin::ACCOUNT_SIZE {
        resize_ephemeral_account(house, account, ephemeral_vault, magic_program, Spin::ACCOUNT_SIZE as u32, &[house_seeds])?;
    }
    Spin::renew(account, user)
}

/// A table's list from before its last field, the marker of the round's tick: grown in place to
/// `size`, the house sponsoring the difference. The room reads as nothing.
pub fn grow_list(list: &AccountInfo, size: usize, house: &AccountInfo, ephemeral_vault: &AccountInfo, magic_program: &AccountInfo, house_seeds: &[&[u8]]) -> ProgramResult {
    let old = list.data_len();
    if old == 0 || old >= size {
        return Ok(());
    }
    resize_ephemeral_account(house, list, ephemeral_vault, magic_program, size as u32, &[house_seeds])?;
    list.try_borrow_mut_data()?[old..].fill(0);
    Ok(())
}
