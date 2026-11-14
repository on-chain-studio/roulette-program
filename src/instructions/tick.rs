use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, task, vrf, CoreError};

use crate::constants::{EXECUTOR, HOUSE, HOUSE_BUMP, IDENTITY, IDENTITY_BUMP, RESULT_SECS, SPIN_SECS};
use crate::state::table::{Bettors, Phase, Seated, Table};
use crate::utils::round;

/// The table's round running itself, fired at its deadlines and nowhere between: the round's one
/// task (`tick_id`) lands on the betting's close, and is scheduled again from that fire, under the
/// same id, to land on the result's end (`round::at`). Every move is gated by the phase and the
/// clock. Only the task fires it, signed by the house's crank executor: a fire is the deadline it
/// was armed for (its data names it) whatever the rollup's clock reads. The scheduler's at-once
/// arming fire is only noted (`Bettors::arming`), and a fire for a deadline the table has moved
/// past does nothing. Nobody else may tick — a wheel whose task ran out is started again by the
/// next player to sit or bet (`Table::stopped`). The VRF accounts are pinned (`round::require_vrf`):
/// the house signs the request.
///
/// At the betting deadline the round closes — no bet joins it from then on — and the house asks
/// the VRF for the ball, the callback named with the table and every spin in the round; a round
/// nobody bet in gets its ball all the same, so the people at the table see the wheel turn. The
/// same fire schedules the result's end: the ball rolls `SPIN_SECS` from the close and is on show
/// `RESULT_SECS`. The ball is asked for once: an answer that never comes leaves the round in the
/// air, waiting, and the tick never asks again; an answer landing late moves the result's end, and
/// its callback moves the task with it (or the task, landing before the new end, follows it). At the result's end the wheel rolls on: the next round
/// opens, with its own task landing on its betting deadline, if anyone is still seated, and the
/// wheel stops if nobody is. A task from before deadlines (a fire every second) is cancelled by its
/// next fire once the table has moved on, or once the wheel has stopped.
///
/// A task scheduled before the seated list existed names one account fewer; with no list it takes
/// nobody to be seated, and stops the wheel when its round has landed.
/// Accounts: [table (w), bettors (w), house (w), magic_context (w), magic_program, identity,
///            oracle_queue (w), slot_hashes, system_program, vrf_program, seated?, executor (s)?]
pub struct Tick {
    pub round: u64,
    /// The deadline the round's task was scheduled to land on. A task from before deadlines names
    /// none, and does nothing but stop once the table has moved on.
    pub deadline: Option<i64>,
}

// Written out so a task from before the deadline rode in its data (eight bytes, the round alone)
// still reads: the deadline is there only when its eight bytes are.
impl BorshDeserialize for Tick {
    fn deserialize_reader<R: borsh::io::Read>(reader: &mut R) -> borsh::io::Result<Self> {
        let round = u64::deserialize_reader(reader)?;
        let mut bytes = [0u8; 8];
        let deadline = match reader.read(&mut bytes)? {
            0 => None,
            8 => Some(i64::from_le_bytes(bytes)),
            _ => return Err(borsh::io::Error::new(borsh::io::ErrorKind::InvalidData, "a deadline is eight bytes")),
        };
        Ok(Self { round, deadline })
    }
}

impl BorshSerialize for Tick {
    fn serialize<W: borsh::io::Write>(&self, writer: &mut W) -> borsh::io::Result<()> {
        self.round.serialize(writer)?;
        match self.deadline {
            Some(deadline) => deadline.serialize(writer),
            None => Ok(()),
        }
    }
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
        executor: Option<&AccountInfo>,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        if *house.address() != HOUSE || *identity.address() != IDENTITY {
            return Err(CoreError::InvalidPDA.into());
        }
        // Only the round's own task runs the wheel: a tick is fired by the scheduler, signed by
        // the house's crank executor, and by nobody else.
        if !executor.is_some_and(|e| e.is_signer() && *e.address() == EXECUTOR) {
            return Err(CoreError::Unauthorized.into());
        }
        round::require_vrf(oracle_queue, slot_hashes, system_program, vrf_program)?;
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

        let mut now = unix_timestamp()?;
        let seated = seated_account.map(|s| *s.address()).unwrap_or_default();
        let b = Bettors::load_mut(bettors_account)?;
        // The fire is the deadline it was armed for, whatever the rollup's clock reads — but not
        // the scheduler's at-once arming fire, which is only noted, and not a fire for a deadline
        // the table has moved past.
        if b.arming != 0 {
            b.arming = 0;
            return Ok(());
        }
        match self.deadline {
            Some(deadline) if deadline != 0 && deadline == t.deadline => now = now.max(deadline),
            _ => return Ok(()),
        }
        // Schedules `round`'s task to land on `deadline`, and notes whether its at-once fire is
        // still to come.
        let arm = |b: &mut Bettors, round: u64, deadline: i64, now: i64| {
            b.arming = round::arms(deadline - now);
            round::schedule_tick(
                house, house_seeds, magic_context, magic_program, table_account.address(), bettors_account.address(),
                &seated, round, deadline, now,
            )
        };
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
                    let next = t.open(b, now)?;
                    arm(b, next, t.deadline, now)
                } else {
                    t.deadline = 0;
                    Ok(())
                }
            }
            // No deadline while the ball is in the air: the oracle's answer sets the next.
            Phase::Spinning => Ok(()),
            Phase::Betting if now < t.deadline => Ok(()),
            Phase::Betting => {
                // Betting past its deadline closes, and the ball is asked for, for every spin in
                // the round — none, if nobody bet. The same task then lands on the result's end.
                t.close(now);
                let spins = if b.round == t.round { b.listed() } else { &[] };
                vrf::request_randomness(
                    program_id, house, identity, IDENTITY_BUMP, oracle_queue, system_program, slot_hashes, vrf_program,
                    round::caller_seed(table_account.address(), t.round),
                    crate::RouletteInstruction::CALLBACK_ROUND.to_le_bytes(),
                    round::callback_metas(table_account.address(), spins, bettors_account.address()),
                    // The round rides the callback, so an answer for an earlier round can never land.
                    t.round.to_le_bytes().to_vec(),
                    house_seeds,
                    true,
                )?;
                arm(b, t.round, now + SPIN_SECS + RESULT_SECS, now)
            }
        }
    }
}
