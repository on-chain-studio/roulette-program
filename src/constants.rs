//! What this program says about itself. Everything else it calls — the vault, MagicBlock, the
//! VRF — is a property of the chain and lives in `casino_core::ids`, and so do the keys that
//! operate every game on the shelf.

use casino_core::chain::*;
use casino_core::ids::OPS_ONLY;
use casino_core::permission;
use casino_core::Casino;

use crate::Roulette;

/// The casino floor program. It is top-level over spins, so it must be a member of their permission.
pub const PRIVATE_CASINO: Pubkey = Pubkey::from_str_const("EzQPZpLj8DccG7M7VCyr9kEm4wFLZi6pDGfxrAsLNz6z");

// The program's own fixed accounts, written out: an instruction compares the account it is handed
// with the constant instead of searching for the address, which costs about 4,700 CU a search.
// `the_fixed_accounts_agree_with_their_derivation` holds each to its seeds.

/// `["config"]`, the shelf.
pub const CONFIG: Pubkey = Pubkey::from_str_const("3EqnNjR49Lpf7VeuhBgja9SXFeWdwmPsAjhCo1m2h6WB");

/// `["analytics"]`.
pub const ANALYTICS: Pubkey = Pubkey::from_str_const("Cyq3h7s6P5y8VkmhbFDU77Eo2heX6SzcQ2fuJ1qRyNB7");

/// `["house"]`, its bump, the seeds it signs with and its vault ledger.
pub const HOUSE: Pubkey = Pubkey::from_str_const("6tUq481avL54kVnfujn1Zt6jV2sNijssda1tmomxQ8kY");
pub const HOUSE_BUMP: u8 = 253;
pub const HOUSE_SEEDS: &[&[u8]] = &[b"house", &[HOUSE_BUMP]];
pub const HOUSE_LEDGER: Pubkey = Pubkey::from_str_const("Ap1bfuh4611cP3eyVB8byQ2RCiZb5tffnq8BP2yDjeNP");

/// `["identity"]` and its bump: the program's VRF identity.
pub const IDENTITY: Pubkey = Pubkey::from_str_const("4BxzduaJjyoJTLHkVak2aL9sNMASSRnuidfPFcMiDgxK");
pub const IDENTITY_BUMP: u8 = 252;


/// The oracle queue a table's round asks for its ball on: the rollup's. Fixed, with the sysvar and
/// the system program the request names: the house signs it, and casino-core's request refuses any other.
pub use casino_core::chain::SYSTEM_PROGRAM;
pub use casino_core::ids::{ORACLE_QUEUE, SLOT_HASHES};

/// How long a table takes bets once a round is open. While anyone is seated the wheel rolls on by
/// itself — betting, the ball, its result, the next betting — whether or not anyone bets; every bet
/// at the table in the window rides the same ball.
pub const BETTING_SECS: i64 = 19;
/// How long the ball rolls once the betting shuts, as the people at the table watch it: the next
/// round opens no sooner than this and [`RESULT_SECS`] after the betting shut.
pub const SPIN_SECS: i64 = 6;
/// How long a landed ball is on show before the next round opens.
pub const RESULT_SECS: i64 = 5;
/// How long a player stays seated without joining again or betting; a page that closed without
/// leaving is taken to have left after it. A minute short of the casino floor's own five minutes
/// without a bet, so the table has let a player go before the floor stands them up: the floor
/// never removes someone the table still counts as sitting at it.
pub const SEATED_IDLE_SECS: i64 = 240;

/// Who a table's two private lists (its bettors, who is seated) name besides the program. The
/// rollup takes a transaction over a private account only from a top-level program its permission
/// names, and two others write the lists: the vault, over whose settle a bet lists its spin and
/// refreshes its player, and the casino floor, which reads them. No player is
/// named: who bets and who sits stays hidden from everyone at the wheel.
pub fn list_members() -> Vec<Pubkey> {
    permission::ephemeral_members(&[PRIVATE_CASINO])
}

/// Just the house. The whole edge is the zero, so there is no pot to feed.
pub const TREASURIES: [&[u8]; 1] = [b"house"];

impl Casino for Roulette {
    const ID: Pubkey = crate::ID;
    /// The ops key alone, which is kept private. The dev key is handled like a hot wallet — it
    /// must never move or reprice anything.
    const ADMINS: &'static [Pubkey] = &OPS_ONLY;
    // Mainnet's vault does not know the add-caller instruction yet, so the floor is no caller of
    // the house ledger here. It stays a reader of the lists and spins.
    const CALLERS: &'static [Pubkey] = &[];
    const TREASURIES: &'static [&'static [u8]] = &TREASURIES;
    type Play = crate::state::spin::Spin;
    const HOUSE: Pubkey = HOUSE;
    const HOUSE_BUMP: u8 = HOUSE_BUMP;
    const HOUSE_SEEDS: &'static [&'static [u8]] = HOUSE_SEEDS;
    const HOUSE_LEDGER: Pubkey = HOUSE_LEDGER;
    const ANALYTICS: Pubkey = ANALYTICS;
}

#[cfg(test)]
mod tests {
    use super::*;
    use casino_core::ids::{DEV_KEY, OPS_KEY};

    #[test]
    fn only_the_ops_key_signs_admin_instructions() {
        assert!(Roulette::is_admin(&OPS_KEY));
        assert!(!Roulette::is_admin(&DEV_KEY), "the dev key is a hot wallet");
    }

    #[test]
    fn the_fixed_accounts_agree_with_their_derivation() {
        let find = |seed: &[u8]| Pubkey::find_program_address(&[seed], &crate::ID);
        assert_eq!(find(b"config").0, CONFIG);
        assert_eq!(find(b"analytics").0, ANALYTICS);
        assert_eq!(find(b"house"), (HOUSE, HOUSE_BUMP));
        assert_eq!(find(b"identity"), (IDENTITY, IDENTITY_BUMP));
        assert_eq!(casino_core::vault::ledger(&HOUSE), HOUSE_LEDGER);
    }

    #[test]
    fn a_task_lands_a_second_past_its_deadline() {
        use crate::utils::round::{at, LATE_SECS};
        // A fire reading a clock short of its time does nothing and is the task's last, so the
        // landing fire is aimed past the deadline, never on it.
        assert_eq!(LATE_SECS, 1);
        assert_eq!(at(BETTING_SECS), ((BETTING_SECS + LATE_SECS) as u64 * 1_000, 2), "a fire at once, then one past the deadline");
        assert_eq!(at(SPIN_SECS + RESULT_SECS), (12_000, 2));
        assert_eq!(at(0), (1, 1), "due already: one fire, at once (the scheduler refuses an interval of zero)");
        assert_eq!(at(-4), (1, 1));
    }

}
