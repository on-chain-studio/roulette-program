use casino_core::chain::*;
use casino_core::magicblock::MEMBER_READ;
use casino_core::{pda, permission};

use crate::constants::{spin_members, HOUSE, HOUSE_SEEDS};
use crate::utils::accounts::require;

/// Brings a spin's permission up to the members `spin_members` names, keeping every member
/// it already has. The next bet does the same on its own; this is for a spin that is not being
/// played, when a new top-level program (a second floor, say) must read it before then.
///
/// Permissionless: the members are the program's, never the caller's, so the worst anyone can do
/// is pay for a no-op. A spin that has no permission yet is left alone — its first bet makes it.
/// Accounts: [user, spin, spin_permission, house, ephemeral_vault, magic_program,
///            permission_program]
pub struct UpgradePermissions;

impl UpgradePermissions {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        user: &AccountInfo,
        spin: &AccountInfo,
        spin_permission: &AccountInfo,
        house: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        permission_program: &AccountInfo,
    ) -> ProgramResult {
        let spin_bump = pda::validate(&crate::ID, spin, &[b"spin", user.address().as_ref()])?;
        require(house, &HOUSE)?;
        if spin_permission.data_len() == 0 {
            return Ok(());
        }
        if spin_permission.address() != &permission::address(spin.address()) {
            return Err(ProgramError::InvalidSeeds);
        }
        permission::upgrade_ephemeral(
            &crate::ID, permission_program, spin, &[b"spin", user.address().as_ref(), &[spin_bump]],
            spin_permission, house, HOUSE_SEEDS, ephemeral_vault, magic_program,
            spin_members(user.address()), MEMBER_READ,
        )
    }
}
