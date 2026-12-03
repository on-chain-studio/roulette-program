use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::admin::StandUp;
use casino_core::chain::*;
use casino_core::CoreError;

use crate::state::analytics::Analytics;
use crate::state::config::{self, Config, INITIAL_TABLES};
use crate::Roulette;

/// Creates `["config"]`, the house PDA and `["analytics"]`, and sets the table count. Admin
/// only, idempotent — re-running it after a `GrowConfig` must not shrink the shelf or re-create
/// a treasury that already holds the float.
///
/// The house is program-owned so it can be delegated to the rollup: it is the payer inside it,
/// sponsoring each spin's ephemeral rent and every VRF request. Analytics is delegated the same
/// way, since the settle callbacks that write it run there; its TEE permission names
/// `analytics_members()`.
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
        let stand = StandUp {
            initializer,
            config: config_account,
            treasuries: &[house],
            analytics: analytics_account,
            permission,
            permission_program,
            system_program,
        };
        let initial = Config::size_for(INITIAL_TABLES);
        if stand.process::<Roulette>(initial, Analytics::ACCOUNT_SIZE)?.analytics {
            Analytics::init(analytics_account)?;
        }
        // A short shelf grows to the starting size, never shrinks — it may hold live tables.
        stand.grow_config(initial)?;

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
