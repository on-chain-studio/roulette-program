use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, task, vrf, CoreError};

use crate::constants::{HOUSE, HOUSE_BUMP, IDENTITY, IDENTITY_BUMP, RESULT_SECS, SPIN_SECS};
use crate::state::table::{Bettors, Phase, Seated, Table};
use crate::utils::round;

/// The table's round running itself, fired at its deadlines and nowhere between: at the betting's
/// close (task `tick_id`) and at the result's end (task `result_id`), each scheduled to land on its
/// deadline (`round::at`). Every move is gated by the phase and the clock, so the arming fire each
/// task makes at once, or any early or repeated fire, does nothing; and it is permissionless:
/// anyone holding the same accounts may crank a round whose task was lost.
///
/// At the betting deadline the round closes — no bet joins it from then on — and the house asks
/// the VRF for the ball, the callback named with the table and every spin in the round; a round
/// nobody bet in gets its ball all the same, so the people at the table see the wheel turn. The
/// same fire schedules the result's end: the ball rolls `SPIN_SECS` from the close and is on show
/// `RESULT_SECS`. The ball is asked for once: an answer that never comes leaves the round in the
/// air, waiting, and the tick never asks again; an answer landing late moves the result's end, and
/// its callback moves the task with it. At the result's end the wheel rolls on: the next round
/// opens, with its own task landing on its betting deadline, if anyone is still seated, and the
/// wheel stops if nobody is. A task from before deadlines (a fire every second) is cancelled by its
/// next fire once the table has moved on, or once the wheel has stopped.
///
/// A task scheduled before the seated list existed names one account fewer; with no list it takes
/// nobody to be seated, and stops the wheel when its round has landed.
/// Accounts: [table (w), bettors (w), house (w), magic_context (w), magic_program, identity,
///            oracle_queue (w), slot_hashes, system_program, vrf_program, seated?]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct Tick {
    pub round: u64,
}

impl Tick {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        table_account: &AccountInfo,
        bettors_account: &AccountInfo,
        house: &AccountInfo,
        magic_context: &AccountInfo,
        magic_program: &AccountInfo,
        identity: &AccountInfo,
        oracle_queue: &AccountInfo,
        slot_hashes: &AccountInfo,
        system_program: &AccountInfo,
        vrf_program: &AccountInfo,
        seated_account: Option<&AccountInfo>,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        if *house.address() != HOUSE || *identity.address() != IDENTITY {
            return Err(CoreError::InvalidPDA.into());
        }
        let house_seeds: &[&[u8]] = &[b"house", &[HOUSE_BUMP]];

        let t = Table::load_mut(table_account)?;
        let id = Table::seeds(t.id);
        pda::validate(program_id, table_account, &[b"table", &id])?;
        pda::validate(program_id, bettors_account, &[b"bettors", &id])?;
        if let Some(seated) = seated_account {
            pda::validate(program_id, seated, &[b"seated", &id])?;
        }
        let stop = || task::cancel(house, house_seeds, magic_context, magic_program, round::tick_id(table_account.address(), self.round));

        if t.round != self.round {
            // The table has moved on: this round's task stops here. A fire for a round still to
            // come (a hand-cranked tick) is nothing.
            return if self.round < t.round { stop() } else { Ok(()) };
        }

        let now = unix_timestamp()?;
        match t.phase() {
            Phase::Landed if t.deadline == 0 => stop(),
            Phase::Landed if now < t.deadline => Ok(()),
            Phase::Landed => {
                // The ball has been on show its time. Whoever is still seated keeps the wheel
                // rolling; nobody seated stops it.
                // Read, never written here: someone idle past the time does not count, and the next
                // player to sit down clears them out.
                let anyone = match seated_account.filter(|s| s.data_len() > 0) {
                    Some(seated) => Seated::read(seated)?.anyone(now),
                    None => false,
                };
                // The fire landing here is its task's last, so there is nothing to cancel.
                if anyone {
                    let next = t.open(Bettors::load_mut(bettors_account)?, now)?;
                    let seated = seated_account.map(|s| *s.address()).unwrap_or_default();
                    round::schedule_tick(
                        house, house_seeds, magic_context, magic_program, table_account.address(), bettors_account.address(),
                        &seated, next, round::tick_id(table_account.address(), next), t.deadline - now,
                    )
                } else {
                    t.deadline = 0;
                    Ok(())
                }
            }
            Phase::Spinning => Ok(()),
            Phase::Betting if now < t.deadline => Ok(()),
            Phase::Betting => {
                // Betting past its deadline closes, and the ball is asked for, for every spin in
                // the round — none, if nobody bet.
                t.close(now);
                let b = Bettors::read(bettors_account)?;
                let spins = if b.round == t.round { b.listed() } else { &[] };
                vrf::request_randomness(
                    program_id, house, identity, IDENTITY_BUMP, oracle_queue, system_program, slot_hashes, vrf_program,
                    round::caller_seed(table_account.address(), t.round),
                    crate::RouletteInstruction::CALLBACK_ROUND.to_le_bytes(),
                    round::callback_metas(table_account.address(), spins),
                    // The round rides the callback, so an answer for an earlier round can never land.
                    t.round.to_le_bytes().to_vec(),
                    house_seeds,
                    true,
                )?;
                let seated = seated_account.map(|s| *s.address()).unwrap_or_default();
                round::schedule_tick(
                    house, house_seeds, magic_context, magic_program, table_account.address(), bettors_account.address(),
                    &seated, t.round, round::result_id(table_account.address(), t.round), SPIN_SECS + RESULT_SECS,
                )
            }
        }
    }
}
