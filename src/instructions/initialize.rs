use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::ids::PERMISSION_PROGRAM;
use casino_core::permission;
use casino_core::pda;
use casino_core::CoreError;

use casino_core::Casino;

use crate::constants::{analytics_members, TREASURIES};
use crate::Roulette;
use crate::state::analytics::{self, Analytics};
use crate::state::config::{self, Config, INITIAL_TABLES};

/// Creates `["config"]`, the house PDA and `["analytics"]`, and sets the table count. Admin
/// only, idempotent — re-running it after a `GrowConfig` must not shrink the shelf or re-create
/// a treasury that already holds the float.
///
/// The house is program-owned so it can be delegated to the rollup: it is the payer inside it,
/// sponsoring each spin's ephemeral rent and every VRF request. Analytics is delegated the same
/// way, since the settle callbacks that write it run there; its TEE permission names
/// `analytics_members()`. Re-run on an analytics account from before the per-mint stakes, while
/// it is undelegated, it grows the account to make room for them.
/// Accounts: [initializer, config, house, analytics, permission, permission_program,
///            system_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct Initialize {
    pub table_count: u8,
}

impl Initialize {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process<'a>(
        &self,
        initializer: &AccountInfo,
        config_account: &AccountInfo,
        house: &AccountInfo,
        analytics_account: &AccountInfo,
        permission: &AccountInfo,
        permission_program: &AccountInfo,
        system_program: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        // One account per `TREASURIES` seed, in order.
        let treasuries: [&AccountInfo; TREASURIES.len()] = [house];

        Roulette::require_admin(initializer)?;
        if *permission_program.address() != PERMISSION_PROGRAM {
            return Err(CoreError::InvalidPDA.into());
        }
        let config_bump = pda::validate(program_id, config_account, &[b"config"])?;

        let initial = Config::size_for(INITIAL_TABLES);
        if config_account.data_len() == 0 {
            invoke_signed(
                &system_instruction::create_account(
                    initializer.address(),
                    config_account.address(),
                    pda::min_balance(initial),
                    initial as u64,
                    program_id,
                ),
                &[initializer.clone(), config_account.clone()],
                &[&[b"config", &[config_bump]]],
            )?;
        }

        for (i, seed) in TREASURIES.iter().enumerate() {
            let Some(account) = treasuries.get(i) else {
                return Err(ProgramError::NotEnoughAccountKeys);
            };
            let bump = pda::validate(program_id, account, &[seed])?;
            if account.data_len() == 0 && account.lamports() == 0 {
                invoke_signed(
                    &system_instruction::create_account(
                        initializer.address(),
                        account.address(),
                        pda::min_balance(0),
                        0,
                        program_id,
                    ),
                    &[initializer.clone(), (*account).clone()],
                    &[&[seed, &[bump]]],
                )?;
            }
        }

        let analytics_bump = pda::validate(program_id, analytics_account, &[b"analytics"])?;
        if analytics_account.data_len() == 0 {
            invoke_signed(
                &system_instruction::create_account(
                    initializer.address(),
                    analytics_account.address(),
                    pda::min_balance(Analytics::REFERRALS_SIZE),
                    Analytics::REFERRALS_SIZE as u64,
                    program_id,
                ),
                &[initializer.clone(), analytics_account.clone()],
                &[&[b"analytics", &[analytics_bump]]],
            )?;
            let a = Analytics::load_mut(analytics_account)?;
            a.discriminator = analytics::DISCRIMINATOR;
            a.version = analytics::VERSION;
        } else if analytics_account.data_len() < Analytics::REFERRALS_SIZE && analytics_account.owned_by(program_id) {
            // Made before the per-mint stakes or the referral counters: grown in place, the
            // counters kept. Only while it is home — a delegated copy cannot be resized, and is
            // left counting without them until it is brought back (undelegate, re-run this,
            // delegate again).
            top_up(initializer, analytics_account, system_program, Analytics::REFERRALS_SIZE)?;
            analytics_account.resize(Analytics::REFERRALS_SIZE)?;
        }

        // The TEE permission: counters are the house's books, so only the analytics readers and
        // the casino floor may read the live copy. Both programs are members because the rollup
        // admits an instruction that touches a permissioned account only when the *invoked
        // program* is a member — and the settle that writes these counters is a vault
        // instruction, exactly the reason every ledger's permission names the vault and the game
        // alike. Created here once; an existing one is left as it is, and brought back to these
        // members by `sync_analytics_permission`.
        permission::set(
            permission_program,
            analytics_account,
            &[b"analytics", &[analytics_bump]],
            permission,
            initializer,
            system_program,
            analytics_members(),
        )?;

        // Grow a short shelf up to the starting size, never shrink — it may hold live tables.
        if config_account.data_len() < initial {
            top_up(initializer, config_account, system_program, initial)?;
            config_account.resize(initial)?;
        }

        let count = self.table_count as u64;
        if count as usize > Config::capacity(config_account) {
            return Err(CoreError::ShelfFull.into());
        }

        let c = Config::load_mut(config_account)?;
        c.discriminator = config::DISCRIMINATOR;
        c.version = config::VERSION;
        c.authority = initializer.address().to_bytes();
        // Never shrinks: a table someone can be mid-spin on must not vanish from under them.
        // Retiring one is a `SetTable` that rewrites the slot, not a lower count.
        c.count = c.count.max(count);

        Ok(())
    }
}

/// Rent for `account` at `size`, from the initializer, before it grows there: a resize without
/// it fails the runtime's exemption check.
fn top_up(initializer: &AccountInfo, account: &AccountInfo, system_program: &AccountInfo, size: usize) -> ProgramResult {
    let required = pda::min_balance(size);
    let held = account.lamports();
    if held < required {
        invoke(
            &system_instruction::transfer(initializer.address(), account.address(), required - held),
            &[initializer.clone(), account.clone(), system_program.clone()],
        )?;
    }
    Ok(())
}
