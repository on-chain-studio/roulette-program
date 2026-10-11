use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{observe, pda, vrf, CoreError};

use crate::constants::{HOUSE, HOUSE_BUMP, RESULT_SECS, SPIN_SECS};
use crate::instructions::request_collect::payout;
use crate::state::spin::{Spin, SpinStatus};
use crate::state::table::{Bettors, Phase, Table};
use crate::utils::round;

/// The VRF oracle's answer for a table's round: 32 bytes of randomness signed by the VRF identity
/// scoped to this program. The ball lands on the table — its number, its seed, the history — and
/// on every spin in the round, each priced as the collect will price it; then the house schedules
/// each spin's payout (`PaySpin`, one fire landing when the ball has rolled its `SPIN_SECS` from
/// the betting's close) and the floor's publish of each spin a station watches. An answer late
/// enough to push the result's end past the one the closing tick scheduled moves that task to the
/// new end, so the wheel rolls on from it.
///
/// One spin can never keep the ball off the others: a spin that is no longer in this round (closed
/// by the admin since, or anything that is not a spin of this table's round still waiting) is
/// passed over, and the round lands for the rest. The round itself must be the one in the air, so
/// a late or repeated answer is refused whole.
/// Accounts: [vrf_identity (signer), table, house, magic_context, magic_program, spins…]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct CallbackRound {
    pub randomness: [u8; 32],
    /// The round this seed was asked for, echoed from the request's callback args.
    pub round: u64,
}

impl CallbackRound {
    #[inline(always)]
    pub fn process<'a>(&self, vrf_identity: &AccountInfo, table_account: &AccountInfo, rest: &[AccountInfo]) -> ProgramResult {
        let program_id = &crate::ID;

        if !vrf_identity.is_signer() || *vrf_identity.address() != vrf::scoped_identity(program_id) {
            return Err(ProgramError::MissingRequiredSignature);
        }
        // The tick that asked named the house, the Magic context and the Magic program first; the
        // house signs for the publishes, so it has to be the house.
        if !observe::can_publish(&HOUSE, rest) {
            return Err(CoreError::InvalidPDA.into());
        }
        let (publish, mut spins) = rest.split_at(3);

        let t = Table::load_mut(table_account)?;
        pda::validate(program_id, table_account, &[b"table", &Table::seeds(t.id)])?;
        if t.phase() != Phase::Spinning || t.round != self.round {
            return Err(CoreError::WrongStatus.into());
        }
        let now = unix_timestamp()?;
        let number = t.land(&self.randomness, now);
        let (table_id, round) = (t.id, t.round);
        // The bettors' list rides last, after the spins (a request from before it did not).
        let bettors = match spins.split_last() {
            Some((last, rest)) if last.owned_by(program_id) => match Bettors::load_mut(last) {
                Ok(b) if b.id == table_id => {
                    spins = rest;
                    Some((last, b))
                }
                _ => None,
            },
            _ => None,
        };
        let rolled = t.closed_at as i64 + SPIN_SECS;
        if t.deadline > rolled + RESULT_SECS {
            // A late answer: the round's task moves to the new end of the result. Without the
            // list to note its arming fire on, it is left where it was — the table, overdue, starts
            // again with the next player to sit or bet.
            if let Some((account, b)) = bettors {
                b.arming = round::arms(t.deadline - now);
                round::schedule_tick(
                    &publish[0], &[b"house", &[HOUSE_BUMP]], &publish[1], &publish[2], table_account.address(),
                    account.address(), &round::seated_key(table_id), round, t.deadline, now,
                )?;
            }
        }

        let payer = (!spins.is_empty()).then(round::Payer::new);
        for spin_account in spins {
            self.land(program_id, spin_account, table_account, table_id, round, number, publish, payer.as_ref(), rolled - now)?;
        }
        Ok(())
    }

    /// The ball, on one spin of the round, and its publish if a station watches it. A spin that
    /// is not this round's, waiting at this table, is left as it is.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn land(
        &self,
        program_id: &Pubkey,
        spin_account: &AccountInfo,
        table_account: &AccountInfo,
        table_id: u64,
        round: u64,
        number: u8,
        publish: &[AccountInfo],
        payer: Option<&round::Payer>,
        pay_in: i64,
    ) -> ProgramResult {
        // Owned by this program and reading as a spin at this layout: only `resolve_bet` writes
        // one, at the player's PDA, so the address needs no search.
        if !spin_account.owned_by(program_id) {
            return Ok(());
        }
        let Ok(spin) = Spin::load_mut(spin_account) else { return Ok(()) };
        if spin.table_id != table_id || spin.round as u64 != round || spin.status != SpinStatus::Bought as u64 {
            return Ok(());
        }
        // What the layout returns there, as the collect will price it. It cannot overflow — the
        // table bounded the layout's worst pocket when it was placed — and were it ever to, this
        // spin alone would wait for the admin while the round lands for the rest.
        let last = spin.number;
        spin.number = number;
        let Ok(paid) = payout(spin) else {
            spin.number = last;
            return Ok(());
        };
        spin.seed = self.randomness;
        spin.status = SpinStatus::Rolled as u64;
        spin.arming = if payer.is_some() { round::arms(pay_in) as u8 } else { 0 };
        let user = Pubkey::new_from_array(spin.user);
        // The house pays it by itself, as the ball comes to rest.
        if let Some(payer) = payer {
            payer.schedule(
                &publish[0], &[b"house", &[HOUSE_BUMP]], &publish[1], &publish[2], spin_account.address(), &user,
                table_account.address(), round, pay_in,
            )?;
        }

        let Some(mut trailer) = Spin::observable(spin_account) else { return Ok(()) };
        trailer.status = observe::RESULT;
        trailer.round = round;
        trailer.result = Spin::shown(&self.randomness, number);
        trailer.paid = paid;
        trailer.write(spin_account)?;

        if trailer.observer == [0; 32] {
            return Ok(());
        }
        observe::schedule_publish(
            program_id, &publish[0], &[b"house", &[HOUSE_BUMP]], &publish[1], &publish[2],
            spin_account, &trailer.observer, &user.to_bytes(),
        )
    }
}
