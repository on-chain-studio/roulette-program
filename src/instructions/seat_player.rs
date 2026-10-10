use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::ids::FLOOR_HOUSE;
use casino_core::CoreError;

use crate::instructions::join_table::seat;

/// The casino floor seats a player at the table: `JoinTable`, but for the player's wallet, which
/// the floor names, rather than for whoever signs. The floor signs with its house when the player
/// sits down at a roulette station, so the seat follows the wallet — the one their bets refresh —
/// and never a session key. Seating someone already seated refreshes them; the first to sit at a
/// still wheel starts it, with a round open at once.
/// Accounts: [floor_house (signer), config, house (w), table (w), bettors (w), bettors_permission (w),
///            seated (w), seated_permission (w), ephemeral_vault (w), magic_program,
///            permission_program, magic_context (w)]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct SeatPlayer {
    pub table_id: u64,
    /// The player's wallet.
    pub player:   Pubkey,
}

impl SeatPlayer {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        floor_house: &AccountInfo,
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
        if !floor_house.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        if *floor_house.address() != FLOOR_HOUSE {
            return Err(CoreError::Unauthorized.into());
        }
        seat(
            self.table_id, &self.player.to_bytes(), config_account, house, table_account, bettors_account,
            bettors_permission, seated_account, seated_permission, ephemeral_vault, magic_program, permission_program,
            magic_context,
        )
    }
}
