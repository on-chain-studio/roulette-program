use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, task, vrf, CoreError};

use crate::constants::{HOUSE, HOUSE_BUMP, IDENTITY, IDENTITY_BUMP, SPIN_TIMEOUT_SECS};
use crate::state::table::{Bettors, Phase, Table};
use crate::utils::round;

/// The table's round running itself, fired every second by the task the round's first bet
/// scheduled. Every move is gated by the phase and the clock, so an early or a repeated fire does
/// nothing, and it is permissionless: anyone holding the same accounts may crank a round whose
/// task has run out.
///
/// At the first fire past the betting deadline the round closes — no bet joins it from then on —
/// and the house asks the VRF for the ball, the callback named with the table and every spin in
/// the round. If the ball has not landed `SPIN_TIMEOUT_SECS` later, it asks again; a late first
/// answer then finds the round landed and is refused. Once the round has landed, or the table has
/// moved on to a later one, the tick cancels its own task.
/// Accounts: [table (w), bettors, house (w), magic_context (w), magic_program, identity,
///            oracle_queue (w), slot_hashes, system_program, vrf_program]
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

        if t.round != self.round || t.phase() == Phase::Landed {
            // This round is over. Its own task stops here; a fire for a round still to come (a
            // hand-cranked tick) is nothing.
            if self.round <= t.round {
                return task::cancel(house, house_seeds, magic_context, magic_program, round::tick_id(table_account.address(), self.round));
            }
            return Ok(());
        }

        let now = unix_timestamp()?;
        if now < t.deadline {
            return Ok(());
        }
        // Betting past its deadline closes; a ball in the air past its own is asked for again.
        let b = Bettors::read(bettors_account)?;
        let spins = if b.round == t.round { b.listed() } else { &[] };
        if spins.is_empty() {
            // Unreachable — a round is opened by a bet — but a round with nobody in it has no ball
            // to throw.
            t.phase = Phase::Landed as u8;
            t.deadline = 0;
            return Ok(());
        }
        t.phase = Phase::Spinning as u8;
        t.deadline = now + SPIN_TIMEOUT_SECS;
        vrf::request_randomness(
            program_id, house, identity, IDENTITY_BUMP, oracle_queue, system_program, slot_hashes, vrf_program,
            round::caller_seed(table_account.address(), t.round),
            crate::RouletteInstruction::CALLBACK_ROUND.to_le_bytes(),
            round::callback_metas(table_account.address(), spins),
            // The round rides the callback, so an answer for an earlier round can never land.
            t.round.to_le_bytes().to_vec(),
            house_seeds,
            true,
        )
    }
}
