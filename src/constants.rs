//! What this program says about itself. Everything else it calls — the vault, MagicBlock, the
//! VRF — is a property of the chain and lives in `casino_core::ids`, and so does the admin pair
//! that operates every game on the shelf.

use casino_core::chain::*;
use casino_core::Casino;

use crate::Roulette;

/// The casino floor program. It is top-level over spins, so it must be a member of their permission.
pub const PRIVATE_CASINO: Pubkey = Pubkey::from_str_const("EzQPZpLj8DccG7M7VCyr9kEm4wFLZi6pDGfxrAsLNz6z");

/// Just the house. The whole edge is the zero, so there is no pot to feed.
pub const TREASURIES: [&[u8]; 1] = [b"house"];

/// Testing on devnet: the deployer's wallet operates this program alongside the casino's pair.
/// Take it out before the program goes anywhere real.
pub const TEST_ADMIN: Pubkey = Pubkey::from_str_const("GqJs9BAtFcxYGB6z1fsSsnnAsMfY7g971pRNKwVsSLuP");
/// Every key that may sign admin instructions.
pub const ADMINS: [Pubkey; 3] = [casino_core::ids::DEV_KEY, casino_core::ids::OPS_KEY, TEST_ADMIN];

impl Casino for Roulette {
    const ID: Pubkey = crate::ID;
    const ADMINS: &'static [Pubkey] = &ADMINS;
    const TREASURIES: &'static [&'static [u8]] = &TREASURIES;
}
