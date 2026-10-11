use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::EPHEMERAL_VAULT_ID;
use casino_core::{pda, CoreError};

use crate::state::table::{Bettors, Seated, Table};
use crate::state::Config;
use crate::utils::round;

/// A player sits down at a table, or says they are still there. The wheel rolls while anyone is
/// seated: the first player to sit at a still wheel starts it, with a round open at once, and it
/// rolls on, round after round, bets or not, until nobody is left. Sitting again refreshes the
/// player, so the client sends it with each bet; a player who neither sits again nor bets for
/// `SEATED_IDLE_SECS` is taken to have left. Makes the table's accounts on its first use.
///
/// The player is whoever signs — a session key or a wallet. Anyone may sit; what it costs the
/// house is the wheel turning, which is free on the rollup, and the table holds at most
/// `MAX_SEATED`.
/// Accounts: [player (signer), config, house (w), table (w), bettors (w), bettors_permission (w),
///            seated (w), seated_permission (w), ephemeral_vault (w), magic_program,
///            permission_program, magic_context (w)]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct JoinTable {
    pub table_id: u64,
}

impl JoinTable {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        player: &AccountInfo,
        config_account: &AccountInfo,
        house: &AccountInfo,
        table_account: &AccountInfo,
        bettors_account: &AccountInfo,
        bettors_permission: &AccountInfo,
        seated_account: &AccountInfo,
        seated_permission: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        permission_program: &AccountInfo,
        magic_context: &AccountInfo,
    ) -> ProgramResult {
        if !player.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        seat(
            self.table_id, &player.address().to_bytes(), config_account, house, table_account, bettors_account,
            bettors_permission, seated_account, seated_permission, ephemeral_vault, magic_program, permission_program,
            magic_context,
        )
    }
}

/// Seats `player` at table `table_id`, or refreshes them, and starts the wheel if it stands still:
/// what `JoinTable` does for whoever signs it, and `SeatPlayer` for the wallet the floor names.
#[allow(clippy::too_many_arguments)]
pub fn seat(
    table_id: u64,
    player: &[u8; 32],
    config_account: &AccountInfo,
    house: &AccountInfo,
    table_account: &AccountInfo,
    bettors_account: &AccountInfo,
    bettors_permission: &AccountInfo,
    seated_account: &AccountInfo,
    seated_permission: &AccountInfo,
    ephemeral_vault: &AccountInfo,
    magic_program: &AccountInfo,
    permission_program: &AccountInfo,
    magic_context: &AccountInfo,
) -> ProgramResult {
    let program_id = &crate::ID;
    if *ephemeral_vault.address() != EPHEMERAL_VAULT_ID {
        return Err(CoreError::InvalidPDA.into());
    }
    pda::validate(program_id, config_account, &[b"config"])?;
    // Only a table on the shelf.
    Config::item(config_account, table_id)?;
    let house_bump = pda::validate(program_id, house, &[b"house"])?;
    let house_seeds: &[&[u8]] = &[b"house", &[house_bump]];

    round::make_wheel(
        program_id, table_id, table_account, bettors_account, bettors_permission,
        Some((seated_account, seated_permission)), house, house_seeds, ephemeral_vault, magic_program,
        permission_program,
    )?;

    let now = unix_timestamp()?;
    Seated::load_mut(seated_account)?.sit(player, now)?;

    let t = Table::load_mut(table_account)?;
    if t.stopped(now) {
        let b = Bettors::load_mut(bettors_account)?;
        let round = t.open(b, now)?;
        b.arming = round::arms(t.deadline - now);
        round::schedule_tick(
            house, house_seeds, magic_context, magic_program, table_account.address(), bettors_account.address(),
            seated_account.address(), round, t.deadline - now,
        )?;
    }
    Ok(())
}
