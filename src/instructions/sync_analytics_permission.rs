use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::ids::PERMISSION_PROGRAM;
use casino_core::{pda, permission, Casino};
use ephemeral_rollups_pinocchio::acl::{cpi_update_permission, Member, MemberFlags, MembersArgs, Permission};
use pinocchio::cpi::{Seed, Signer};

use crate::constants::analytics_members;
use crate::Roulette;

/// Rewrites the analytics permission to name exactly `analytics_members()` — the program, the
/// vault, the analytics readers and the casino floor — dropping anyone else. Admin only, and a
/// no-op when it already does.
///
/// `initialize` creates the permission once and never touches it again, so a reader list changed
/// after a deploy reaches the live account only through here. `add_caller` can add the floor but
/// never take a key out; this is what took the old test admin off devnet's copy. Every member
/// keeps the plain membership `initialize` gives them: the ACL program's update replaces the
/// list whole, and the analytics PDA signs it by its seeds, delegated or not.
/// Accounts: [admin (signer), analytics, permission, permission_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct SyncAnalyticsPermission;

impl SyncAnalyticsPermission {
    #[inline(always)]
    pub fn process(
        &self,
        admin: &AccountInfo,
        analytics: &AccountInfo,
        permission: &AccountInfo,
        permission_program: &AccountInfo,
    ) -> ProgramResult {
        Roulette::require_admin(admin)?;
        let bump = pda::validate(&crate::ID, analytics, &[b"analytics"])?;
        if *permission_program.address() != PERMISSION_PROGRAM || !permission.owned_by(&PERMISSION_PROGRAM) {
            return Err(ProgramError::IncorrectProgramId);
        }
        if *permission.address() != permission::address(analytics.address()) {
            return Err(ProgramError::InvalidSeeds);
        }

        let wanted: Vec<Member> = analytics_members()
            .into_iter()
            .map(|pubkey| Member { flags: MemberFlags::default(), pubkey })
            .collect();
        {
            let data = permission.try_borrow()?;
            let current = Permission::try_from_slice(&data)?;
            if current.discriminator != 0 || current.permissioned_account != *analytics.address() {
                return Err(ProgramError::InvalidAccountData);
            }
            let same = current.members.is_some_and(|members| {
                members.len() == wanted.len()
                    && wanted.iter().all(|w| members.iter().any(|m| m.pubkey == w.pubkey && m.flags.as_u8() == w.flags.as_u8()))
            });
            if same {
                return Ok(());
            }
        }

        let bump = [bump];
        let seeds = [Seed::from(b"analytics".as_slice()), Seed::from(bump.as_slice())];
        cpi_update_permission(
            analytics, analytics, permission, permission_program.address(), false, true,
            MembersArgs { members: Some(&wanted) },
            Some(Signer::from(seeds.as_slice())),
        )
    }
}
