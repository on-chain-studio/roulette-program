//! What this program says about itself. Everything else it calls — the vault, MagicBlock, the
//! VRF — is a property of the chain and lives in `casino_core::ids`, and so do the keys that
//! operate every game on the shelf.

use casino_core::chain::*;
use casino_core::ids::{OPS_KEY, OPS_ONLY};
use casino_core::permission;
use casino_core::Casino;

use crate::Roulette;

/// The dev key. Written out here because casino-core's `DEV_KEY` names a compromised key, which
/// must not read the books.
pub const DEV_KEY: Pubkey = Pubkey::from_str_const("devXX1gTXh7fNSsbhrcVHGR2qmPnQD6TZRcNaUtxvKp");

/// Who may read the analytics counters on the TEE: the dev key (its token feeds the hosted
/// analytics watcher) and the ops key. Reading is all the dev key does here — it signs no admin
/// instruction, see `ADMINS` below.
/// The one key `PlayedEnough` answers: MagicBlock Quests' lookup signs its simulations with it.
pub const QUEST_VERIFIER: Pubkey = Pubkey::from_str_const("4cd9zCgws9FKUmkLudUnyXzszc5zh71i1LFRerWkwcVr");

pub const ANALYTICS_READERS: [Pubkey; 2] = [DEV_KEY, OPS_KEY];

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

/// The signer the rollup's scheduler fires the house's tasks with
/// (`casino_core::observe::executor(HOUSE)`): an instruction it signs is a task's own fire.
pub const EXECUTOR: Pubkey = Pubkey::from_str_const("Bd7Lm7t3km5n8nvhQQLsTTTggq8iLBwub7abvDyNT8jX");

/// The oracle queue a table's round asks for its ball on: the rollup's. Fixed, with the sysvar and
/// the system program the request names: the house signs it (`round::require_vrf`).
pub const ORACLE_QUEUE: Pubkey = Pubkey::from_str_const("5hBR571xnXppuCPveTrctfTU7tJLSN94nq7kv7FRK5Tc");
pub const SLOT_HASHES: Pubkey = Pubkey::from_str_const("SysvarS1otHashes111111111111111111111111111");
pub const SYSTEM_PROGRAM: Pubkey = Pubkey::from_str_const("11111111111111111111111111111111");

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

/// Who the analytics permission names: the program and the vault, which are top-level over the
/// settles that write the counters, then the analytics readers and the casino floor. `initialize`
/// creates the permission with these; `sync_analytics_permission` brings a live one back to them.
pub fn analytics_members() -> Vec<Pubkey> {
    permission::members(&crate::ID, &[ANALYTICS_READERS.as_slice(), &[PRIVATE_CASINO]].concat())
}

/// Who may read a spin on the rollup besides the program: the vault, called back over it, the
/// player, and the casino floor that plays on the player's behalf.
pub fn spin_members(human: &Pubkey) -> Vec<Pubkey> {
    permission::ephemeral_members(&[*human, PRIVATE_CASINO])
}

/// Who a table's two private lists (its bettors, who is seated) name besides the program. The
/// rollup takes a transaction over a private account only from a top-level program its permission
/// names, and two others write the lists: the vault, over whose settle a bet lists its spin and
/// refreshes its player, and the casino floor, which seats and unseats players. No player is
/// named: who bets and who sits stays hidden from everyone at the wheel.
pub fn list_members() -> Vec<Pubkey> {
    permission::ephemeral_members(&[PRIVATE_CASINO])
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
        assert!(!Roulette::is_admin(&casino_core::ids::DEV_KEY), "the compromised 691a key");
        assert!(!ANALYTICS_READERS.contains(&casino_core::ids::DEV_KEY), "691a reads nothing");
    }

    #[test]
    fn the_fixed_accounts_agree_with_their_derivation() {
        let find = |seed: &[u8]| Pubkey::find_program_address(&[seed], &crate::ID);
        assert_eq!(find(b"config").0, CONFIG);
        assert_eq!(find(b"analytics").0, ANALYTICS);
        assert_eq!(find(b"house"), (HOUSE, HOUSE_BUMP));
        assert_eq!(find(b"identity"), (IDENTITY, IDENTITY_BUMP));
        assert_eq!(casino_core::vault::ledger(&HOUSE), HOUSE_LEDGER);
        assert_eq!(casino_core::observe::executor(&HOUSE), EXECUTOR);
    }

    #[test]
    fn a_task_lands_on_its_deadline() {
        use crate::utils::round::at;
        assert_eq!(at(BETTING_SECS), (BETTING_SECS as u64 * 1_000, 2), "armed at once, then on the deadline");
        assert_eq!(at(SPIN_SECS + RESULT_SECS), (11_000, 2));
        assert_eq!(at(0), (1, 1), "due already: one fire, at once (the scheduler refuses an interval of zero)");
        assert_eq!(at(-4), (1, 1));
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
