//! Accounts made before markers, brought to the layout that holds them. All of it is here: once no
//! spin or list from before is left, this file and its two calls go.

use casino_core::chain::*;
use casino_core::magicblock::resize_ephemeral_account;

use crate::state::spin::Spin;

/// A spin from before the quests and the markers, grown to the size a spin has: both sections
/// read as nothing when zero, and the trailer, which moved, is the bet's to write.
pub fn grow_spin(account: &AccountInfo, house: &AccountInfo, ephemeral_vault: &AccountInfo, magic_program: &AccountInfo, house_seeds: &[&[u8]]) -> ProgramResult {
    if account.data_len() == 0 || account.data_len() >= Spin::ACCOUNT_SIZE || !account.owned_by(&crate::ID) {
        return Ok(());
    }
    resize_ephemeral_account(house, account, ephemeral_vault, magic_program, Spin::ACCOUNT_SIZE as u32, &[house_seeds])?;
    account.try_borrow_mut_data()?[Spin::QUESTS_AT..].fill(0);
    Ok(())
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
