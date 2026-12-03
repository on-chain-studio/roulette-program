//! Accounts of an earlier layout, brought to today's. All of it is here: once no spin or list
//! from before is left, this file and its calls go.

use casino_core::chain::*;
use casino_core::magicblock::resize_ephemeral_account;
use casino_core::marker;
use casino_core::observe;

use crate::state::spin::{Spin, VERSION};

/// What every spin said before the version told its layout.
pub const UNVERSIONED_SPIN: u64 = 1;

/// How much of a spin of `size` bytes that says [`UNVERSIONED_SPIN`] is carried over as it stands.
/// Spins of that version came in several sizes, so here — and only here — the size tells the
/// layout. All of them begin alike, `[Spin][terms]`, and differ in what follows: the first had
/// no referral section, the next no quests, two had markers of another shape, the last is today's
/// layout whole.
/// A size no build ever wrote is none of them.
pub const fn carried(size: usize) -> Option<usize> {
    const NO_REFERRAL: usize = Spin::REFERRAL_AT + observe::SIZE;
    const NO_QUESTS: usize = Spin::QUESTS_AT + observe::SIZE;
    const NO_MARKERS: usize = Spin::MARKERS_AT + observe::SIZE;
    const THREE_MARKERS: usize = Spin::MARKERS_AT + 3 * marker::SIZE + observe::SIZE;
    const FOUR_MARKERS: usize = Spin::MARKERS_AT + 4 * marker::SIZE + observe::SIZE;
    match size {
        NO_REFERRAL => Some(Spin::REFERRAL_AT),
        NO_QUESTS => Some(Spin::QUESTS_AT),
        NO_MARKERS | THREE_MARKERS | FOUR_MARKERS => Some(Spin::MARKERS_AT),
        Spin::ACCOUNT_SIZE => Some(Spin::ACCOUNT_SIZE),
        _ => None,
    }
}

/// Brings a spin to today's layout with everything its player has on it: the bet, the result,
/// who referred them, what they are owed and have earned, their quests. The version on the
/// account decides. One that says [`UNVERSIONED_SPIN`] keeps what [`carried`] says and is brought
/// to today's size, the house sponsoring the difference; the rest reads as nothing, so a step the
/// house had scheduled under an older marker no longer lands and the player collects by asking.
/// A spin that cannot be told is refused, never written over.
pub fn migrate_spin(account: &AccountInfo, house: &AccountInfo, ephemeral_vault: &AccountInfo, magic_program: &AccountInfo, house_seeds: &[&[u8]]) -> ProgramResult {
    if account.data_len() == 0 || !account.owned_by(&crate::ID) || Spin::version(account) == Some(VERSION) {
        return Ok(());
    }
    if Spin::version(account) != Some(UNVERSIONED_SPIN) {
        return Err(ProgramError::InvalidAccountData);
    }
    let kept = carried(account.data_len()).ok_or(ProgramError::InvalidAccountData)?;
    if account.data_len() != Spin::ACCOUNT_SIZE {
        resize_ephemeral_account(house, account, ephemeral_vault, magic_program, Spin::ACCOUNT_SIZE as u32, &[house_seeds])?;
    }
    let mut data = account.try_borrow_mut_data()?;
    data.get_mut(kept..).ok_or(ProgramError::InvalidAccountData)?.fill(0);
    data[8..16].copy_from_slice(&VERSION.to_le_bytes());
    Ok(())
}

/// What every list said before its layouts were numbered.
pub const UNVERSIONED_LIST: u64 = 1;

/// Brings a table's list to `version`, today's layout of `size` bytes. A list that says `version`
/// is left alone, whatever its size. One that says [`UNVERSIONED_LIST`] is from before the version
/// told its layout, so here — and only here — its size does: shorter, it lacks the last field,
/// the marker of the round's tick, and is grown in place, the house sponsoring the difference, the
/// room reading as nothing. Then it says `version`.
pub fn migrate_list(list: &AccountInfo, version: u64, size: usize, house: &AccountInfo, ephemeral_vault: &AccountInfo, magic_program: &AccountInfo, house_seeds: &[&[u8]]) -> ProgramResult {
    let old = list.data_len();
    if old < 16 || list.try_borrow()?[8..16] == version.to_le_bytes() {
        return Ok(());
    }
    if old < size {
        resize_ephemeral_account(house, list, ephemeral_vault, magic_program, size as u32, &[house_seeds])?;
        list.try_borrow_mut_data()?[old..].fill(0);
    }
    list.try_borrow_mut_data()?[8..16].copy_from_slice(&version.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_size_a_spin_ever_had_carries_its_player_s_sections_and_no_other_size_is_guessed() {
        assert_eq!(carried(824), Some(Spin::REFERRAL_AT), "before referrals: body and terms");
        assert_eq!(carried(888), Some(Spin::QUESTS_AT), "before quests: body, terms, referral");
        for with_quests in [904, 1000, 1032] {
            assert_eq!(carried(with_quests), Some(Spin::MARKERS_AT), "{with_quests}: and the quests");
        }
        assert_eq!((Spin::ACCOUNT_SIZE, carried(Spin::ACCOUNT_SIZE)), (1008, Some(1008)), "today's layout, whole");
        for unknown in [0, 823, 825, 887, 905, 1007, 1009, 1033] {
            assert_eq!(carried(unknown), None);
        }
    }
}
