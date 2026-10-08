//! What this program says about itself. Everything else it calls — the vault, MagicBlock, the
//! VRF — is a property of the chain and lives in `casino_core::ids`, and so do the keys that
//! operate every game on the shelf.

use casino_core::chain::*;
use casino_core::ids::{DEV_KEY, OPS_KEY, OPS_ONLY};
use casino_core::permission;
use casino_core::Casino;

use crate::Roulette;

/// Who may read the analytics counters on the TEE: the dev key (its token feeds the hosted
/// analytics watcher) and the ops key. Reading is all the dev key does here — it signs no admin
/// instruction, see `ADMINS` below.
pub const ANALYTICS_READERS: [Pubkey; 2] = [DEV_KEY, OPS_KEY];

/// The casino floor program. It is top-level over spins, so it must be a member of their permission.
pub const PRIVATE_CASINO: Pubkey = Pubkey::from_str_const("EzQPZpLj8DccG7M7VCyr9kEm4wFLZi6pDGfxrAsLNz6z");

/// `["house"]` and its bump, written out: the ball's callback checks the house it is handed for a
/// floor publish against these instead of searching for them, which costs about 4,700 CU.
pub const HOUSE: Pubkey = Pubkey::from_str_const("3ruv8H1UiA42NxZSneKzM2BNfFhxGV241Ca7QULysDCe");
pub const HOUSE_BUMP: u8 = 253;

/// Who the analytics permission names: the program and the vault, which are top-level over the
/// settles that write the counters, then the analytics readers and the casino floor. `initialize`
/// creates the permission with these; `sync_analytics_permission` brings a live one back to them.
pub fn analytics_members() -> Vec<Pubkey> {
    permission::members(&crate::ID, &[ANALYTICS_READERS.as_slice(), &[PRIVATE_CASINO]].concat())
}

/// Just the house. The whole edge is the zero, so there is no pot to feed.
pub const TREASURIES: [&[u8]; 1] = [b"house"];

impl Casino for Roulette {
    const ID: Pubkey = crate::ID;
    /// The ops key alone, which is kept private. The dev key is handled like a hot wallet — it
    /// may read the books (`ANALYTICS_READERS`) but it must never move or reprice anything.
    const ADMINS: &'static [Pubkey] = &OPS_ONLY;
    const CALLERS: &'static [Pubkey] = &[PRIVATE_CASINO];
    const TREASURIES: &'static [&'static [u8]] = &TREASURIES;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_ops_key_signs_admin_instructions() {
        assert!(Roulette::is_admin(&OPS_KEY));
        assert!(!Roulette::is_admin(&DEV_KEY), "the dev key is a hot wallet");
        assert!(!Roulette::is_admin(&Pubkey::from_str_const("GqJs9BAtFcxYGB6z1fsSsnnAsMfY7g971pRNKwVsSLuP")), "the old test admin");
    }

    #[test]
    fn the_house_constants_agree_with_their_derivation() {
        assert_eq!(Pubkey::find_program_address(&[b"house"], &crate::ID), (HOUSE, HOUSE_BUMP));
    }

    #[test]
    fn the_floor_is_a_caller_and_reads_the_books_with_the_analytics_readers() {
        assert_eq!(Roulette::CALLERS, &[PRIVATE_CASINO]);
        assert_eq!(ANALYTICS_READERS, [DEV_KEY, OPS_KEY]);
        assert_eq!(
            analytics_members(),
            [crate::ID, casino_core::ids::VAULT_PROGRAM, DEV_KEY, OPS_KEY, PRIVATE_CASINO],
            "the program and the vault first, then the readers and the floor — and nobody else"
        );
    }
}
