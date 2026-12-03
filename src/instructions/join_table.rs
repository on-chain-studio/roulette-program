use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::EPHEMERAL_VAULT_ID;
use casino_core::guard;

use crate::constants::{CONFIG, HOUSE};
use crate::state::table::{Bettors, Seated, Table};
use crate::state::Config;
use crate::utils::round;

/// A player sits down at a table, or says they are still there. The wheel rolls while anyone is
/// seated: the first player to sit at a still wheel starts it, with a round open at once, and it
/// rolls on, round after round, bets or not, until nobody is left. Sitting again refreshes the
/// player, so the client sends it with each bet; a player who neither sits again nor bets for
/// `SEATED_IDLE_SECS` is taken to have left. Makes the table's accounts on its first use.
///
/// The player is the wallet `user`, the one their bets refresh; the signer is that wallet or a key
/// its session store allows here. Anyone may sit; what it costs the house is the wheel turning,
/// which is free on the rollup, and the table holds at most `MAX_SEATED`.
/// Accounts: [signer, user, session_store, [`Wheel`]'s]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct JoinTable {
    pub table_id: u64,
}

impl JoinTable {
    #[inline(always)]
    pub fn process(&self, signer: &AccountInfo, user: &AccountInfo, session_store: &AccountInfo, wheel: &Wheel) -> ProgramResult {
        // No spin is named here, so no key is carried: the store is asked each time.
        guard::acts_for::<crate::Roulette>(signer, &user.address().to_bytes(), &mut [0; 32], Some(session_store))?;
        wheel.seat(self.table_id, &user.address().to_bytes())
    }
}

/// The accounts a player is seated over: `JoinTable`'s after the signer, the player and their
/// session store.
/// Accounts: [config, house (w), table (w), bettors (w), bettors_permission (w), seated (w),
///            seated_permission (w), ephemeral_vault (w), magic_program, permission_program,
///            magic_context (w)]
pub struct Wheel<'x> {
    pub config_account:     &'x AccountInfo,
    pub house:              &'x AccountInfo,
    pub table_account:      &'x AccountInfo,
    pub bettors_account:    &'x AccountInfo,
    pub bettors_permission: &'x AccountInfo,
    pub seated_account:     &'x AccountInfo,
    pub seated_permission:  &'x AccountInfo,
    pub ephemeral_vault:    &'x AccountInfo,
    pub magic_program:      &'x AccountInfo,
    pub permission_program: &'x AccountInfo,
    pub magic_context:      &'x AccountInfo,
}

impl Wheel<'_> {
    /// Seats `player` at table `table_id`, or refreshes them, and starts the wheel if it stands
    /// still.
    pub fn seat(&self, table_id: u64, player: &[u8; 32]) -> ProgramResult {
        guard::require(self.config_account, &CONFIG)?;
        guard::require(self.house, &HOUSE)?;
        guard::require(self.ephemeral_vault, &EPHEMERAL_VAULT_ID)?;
        guard::magic_context(self.magic_context)?;
        // Only a table on the shelf.
        Config::item(self.config_account, table_id)?;
        round::make_wheel(
            table_id, self.table_account, self.bettors_account, self.bettors_permission,
            Some((self.seated_account, self.seated_permission)), self.house, self.ephemeral_vault, self.magic_program,
            self.permission_program,
        )?;

        let now = unix_timestamp()?;
        Seated::load_mut(self.seated_account)?.sit(player, now)?;
        let t = Table::load_mut(self.table_account)?;
        if t.stopped(now) {
            round::open(
                t, Bettors::load_mut(self.bettors_account)?, self.house, self.magic_context, self.magic_program,
                self.table_account.address(), self.bettors_account.address(), self.seated_account.address(), now,
            )?;
        }
        Ok(())
    }
}
