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

/// `["identity"]` and its bump, written out like the house: the program's VRF identity, which the
/// round's task names when it is scheduled and the tick checks rather than searches for.
pub const IDENTITY: Pubkey = Pubkey::from_str_const("HzWS4JAyhZESRGdmB7xEsG99JDhthnQ7JDZnkRDwXcin");
pub const IDENTITY_BUMP: u8 = 253;

/// The oracle queue a table's round asks for its ball on: the rollup's, as every client's reveal
/// names it. Fixed, because the round's task is scheduled by whoever bets first and must not take
/// a queue from them; a hand-cranked `Tick` may name another.
pub const ORACLE_QUEUE: Pubkey = Pubkey::from_str_const("5hBR571xnXppuCPveTrctfTU7tJLSN94nq7kv7FRK5Tc");
pub const SLOT_HASHES: Pubkey = Pubkey::from_str_const("SysvarS1otHashes111111111111111111111111111");

/// How long a table takes bets once a round is open. While anyone is seated the wheel rolls on by
/// itself — betting, the ball, its result, the next betting — whether or not anyone bets; every bet
/// at the table in the window rides the same ball.
pub const BETTING_SECS: i64 = 18;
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

/// How long the ball may stay in the air before the oracle is asked again. An answer usually
/// lands within a couple of seconds.
pub const SPIN_TIMEOUT_SECS: i64 = 10;

/// The round's task: fired every `TICK_MS`, at most `TICK_ITERATIONS` times. It closes the
/// betting at the first fire past the deadline (so up to a second late), asks the oracle again
/// while the ball does not land, and cancels itself at the first fire after it has. Ninety fires
/// cover the window and seven more asks; a round outliving them waits for a hand-cranked `Tick`.
pub const TICK_MS: u64 = 1_000;
/// A landed spin's payout task: fired every `PAY_MS`, at most `PAY_ATTEMPTS` times. It pays at the
/// first fire once the ball has rolled its `SPIN_SECS`, and the fires after find the spin paid.
pub const PAY_MS: u64 = 1_000;
pub const PAY_ATTEMPTS: u64 = 15;
pub const TICK_ITERATIONS: u64 = 90;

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
        assert_eq!(Pubkey::find_program_address(&[b"identity"], &crate::ID), (IDENTITY, IDENTITY_BUMP));
    }

    #[test]
    fn a_round_s_task_outlasts_its_window() {
        // The betting window and at least a few re-asks of the oracle fit in the task's fires.
        let covered = (TICK_ITERATIONS - 1) * TICK_MS / 1_000;
        assert!(covered as i64 >= BETTING_SECS + 3 * SPIN_TIMEOUT_SECS);
        assert!(TICK_MS > 0, "the scheduler refuses an interval of zero");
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
