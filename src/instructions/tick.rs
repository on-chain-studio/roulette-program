use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{crank, pda, vrf};

use crate::constants::{HOUSE, HOUSE_SEEDS, IDENTITY, IDENTITY_BUMP, RESULT_SECS, SPIN_SECS};
use crate::state::table::{Bettors, Phase, Seated, Table};
use crate::utils::accounts::require;
use crate::utils::round::{self, Clock};

/// The table's round running itself, fired at its deadlines and nowhere between: the table's
/// clock (`round::tick_crank`, a Hydra crank the house makes) lands on the betting's close, and is
/// set again from that fire to land on the result's end.
///
/// Only that crank's fire runs it (`crank::Fire::require`): the crank's address is the house's
/// own, so nobody else can have made it, and Hydra fires it no earlier than its slot. A fire is
/// the deadline it was set for (its data names it), whatever the rollup's clock reads; a fire for
/// a round or a deadline the table has moved past does nothing. A wheel whose clock ran out stands
/// still until the next player sits or bets (`Table::stopped`).
///
/// At the betting deadline the round closes — no bet joins it from then on — and the house asks
/// the VRF for the ball, once, the callback named with the table and every spin in the round; a
/// round nobody bet in gets its ball all the same, so the people at the table see the wheel turn.
/// The house signs that request, so its accounts are pinned (`round::require_vrf`). The same fire
/// schedules the result's end: the ball rolls `SPIN_SECS` from the close and is on show
/// `RESULT_SECS`; an answer landing late moves that end, and its callback moves the task with it.
/// At the result's end the wheel rolls on — the next round opens, with its own task — if anyone is
/// still seated, and stops if nobody is.
/// Accounts: [table (w), bettors (w), house (w), identity, oracle_queue (w), slot_hashes,
///            system_program, vrf_program, seated, instructions, crank (w), ephemeral_vault (w),
///            magic_program, hydra]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct Tick {
    pub round:    u64,
    /// The deadline the round's task was scheduled to land on.
    pub deadline: i64,
}

impl Tick {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        table_account: &AccountInfo,
        bettors_account: &AccountInfo,
        house: &AccountInfo,
        identity: &AccountInfo,
        oracle_queue: &AccountInfo,
        slot_hashes: &AccountInfo,
        system_program: &AccountInfo,
        vrf_program: &AccountInfo,
        seated_account: &AccountInfo,
        fire: &crank::Fire,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        require(house, &HOUSE)?;
        require(identity, &IDENTITY)?;
        fire.require(&HOUSE, &round::tick_seed(table_account.address()))?;
        round::require_vrf(oracle_queue, slot_hashes, system_program, vrf_program)?;
        let clock = Clock { house, crank: fire.crank, ephemeral_vault: fire.vault, magic_program: fire.magic_program };

        let t = Table::load_mut(table_account)?;
        let id = Table::seeds(t.id);
        pda::validate(program_id, table_account, &[b"table", &id])?;
        pda::validate(program_id, bettors_account, &[b"bettors", &id])?;
        pda::validate(program_id, seated_account, &[b"seated", &id])?;
        if t.round != self.round {
            return Ok(());
        }
        let b = Bettors::load_mut(bettors_account)?;
        if self.deadline == 0 || self.deadline != t.deadline {
            return Ok(());
        }
        let now = unix_timestamp()?.max(self.deadline);

        match t.phase() {
            // The ball has been on show its time. Whoever is still seated keeps the wheel rolling;
            // nobody seated stops it. The list is only read: someone idle past the time does not
            // count, and the next player to sit down clears them out. A table nobody has sat at
            // has no list.
            Phase::Landed => {
                let anyone = seated_account.data_len() > 0 && Seated::read(seated_account)?.anyone(now);
                if !anyone {
                    t.deadline = 0;
                    return fire.close(house, HOUSE_SEEDS);
                }
                round::open(t, b, &clock, table_account.address(), bettors_account.address(), seated_account.address(), now)?;
                Ok(())
            }
            // The betting closes, and the ball is asked for, for every spin in the round — none,
            // if nobody bet. The same task then lands on the result's end.
            Phase::Betting => {
                t.close(now);
                let spins = if b.round == t.round { b.listed() } else { &[] };
                vrf::request_randomness(
                    program_id, house, identity, IDENTITY_BUMP, oracle_queue, system_program, slot_hashes, vrf_program,
                    round::caller_seed(table_account.address(), t.round),
                    crate::RouletteInstruction::CALLBACK_ROUND.to_le_bytes(),
                    round::callback_metas(table_account.address(), t.round, spins, bettors_account.address()),
                    // The round rides the callback, so an answer for an earlier round can never land.
                    t.round.to_le_bytes().to_vec(),
                    HOUSE_SEEDS,
                    true,
                )?;
                let round = t.round;
                round::schedule_tick(
                    &clock, table_account.address(), bettors_account.address(), seated_account.address(), round,
                    now + SPIN_SECS + RESULT_SECS, now,
                )
            }
            // No deadline while the ball is in the air: the oracle's answer sets the next. The
            // crank is left where it is, fired out, for that answer to replace: the answer's
            // callback names it, and the rollup refuses a transaction naming one that is gone.
            Phase::Spinning => Ok(()),
        }
    }
}
