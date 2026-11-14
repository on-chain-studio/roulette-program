use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{observe, pda, vrf, CoreError};

use crate::constants::{HOUSE, HOUSE_SEEDS, RESULT_SECS, SPIN_SECS};
use crate::state::spin::{Spin, SpinStatus};
use crate::state::table::{Bettors, Phase, Table};
use crate::utils::payout::payout;
use crate::utils::round;

/// The VRF oracle's answer for a table's round: 32 bytes of randomness signed by the VRF identity
/// scoped to this program. The ball lands on the table — its number, its seed, the history — and
/// on every spin in the round, each priced as its payout will price it; then the house schedules
/// each spin's payout (`PaySpin`, one fire landing when the ball has rolled its `SPIN_SECS` from
/// the betting's close) and the floor's publish of each spin a station watches. An answer late
/// enough to push the result's end past the one the closing tick scheduled moves that task to the
/// new end, so the wheel rolls on from it.
///
/// One spin can never keep the ball off the others: a spin that is no longer in this round (closed
/// by the admin since, or anything that is not a spin of this table's round still waiting) is
/// passed over, and the round lands for the rest. The round itself must be the one in the air, so
/// a late or repeated answer is refused whole.
/// Accounts: [vrf_identity (signer), table, house, magic_context, magic_program, spins…, bettors]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct CallbackRound {
    pub randomness: [u8; 32],
    /// The round this seed was asked for, echoed from the request's callback args.
    pub round: u64,
}

impl CallbackRound {
    #[inline(always)]
    pub fn process(&self, vrf_identity: &AccountInfo, table_account: &AccountInfo, rest: &[AccountInfo]) -> ProgramResult {
        let program_id = &crate::ID;

        if !vrf_identity.is_signer() || *vrf_identity.address() != vrf::scoped_identity(program_id) {
            return Err(ProgramError::MissingRequiredSignature);
        }
        // The tick that asked named the house, the Magic context and the Magic program first: the
        // house signs for the payouts and the publishes, so it has to be the house. The round's
        // spins follow, then the table's list of them.
        if !observe::can_publish(&HOUSE, rest) {
            return Err(CoreError::InvalidPDA.into());
        }
        let (magic, rest) = rest.split_at(3);
        let (house, magic_context, magic_program) = (&magic[0], &magic[1], &magic[2]);
        let Some((bettors_account, spins)) = rest.split_last() else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };

        let t = Table::load_mut(table_account)?;
        pda::validate(program_id, table_account, &[b"table", &Table::seeds(t.id)])?;
        if t.phase() != Phase::Spinning || t.round != self.round {
            return Err(CoreError::WrongStatus.into());
        }
        // Only `make_wheel` makes a list, with its table's id written in: no address search.
        let b = Bettors::load_mut(bettors_account)?;
        if b.id != t.id {
            return Err(CoreError::InvalidPDA.into());
        }

        let now = unix_timestamp()?;
        let number = t.land(&self.randomness, now);
        let rolled = t.closed_at as i64 + SPIN_SECS;
        if t.deadline > rolled + RESULT_SECS {
            // A late answer: the round's task moves to the new end of the result.
            round::schedule_tick(
                b, house, magic_context, magic_program, table_account.address(), bettors_account.address(),
                &round::seated_key(t.id), t.round, t.deadline, now,
            )?;
        }

        for spin_account in spins {
            self.land(spin_account, t, number, house, magic_context, magic_program, rolled - now)?;
        }
        Ok(())
    }

    /// The ball, on one spin of the round: its result, its payout's task, and its publish if a
    /// station watches it. A spin that is not this round's, waiting at this table, is left as it
    /// is — only a bet's settle writes a spin, at its player's address, so that needs no search.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn land(
        &self,
        spin_account: &AccountInfo,
        t: &Table,
        number: u8,
        house: &AccountInfo,
        magic_context: &AccountInfo,
        magic_program: &AccountInfo,
        pay_in: i64,
    ) -> ProgramResult {
        let Ok(spin) = Spin::load_mut(spin_account) else { return Ok(()) };
        if spin.table_id != t.id || spin.round as u64 != t.round || spin.status != SpinStatus::Bought as u64 {
            return Ok(());
        }
        // What the layout returns there, as its payout will price it. It cannot overflow — the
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
        spin.arming = round::arms(pay_in) as u8;
        let user = Pubkey::new_from_array(spin.user);
        // The house pays it by itself, as the ball comes to rest.
        round::schedule_pay(house, magic_context, magic_program, spin_account.address(), &user, t.round, pay_in)?;

        let Some(mut trailer) = Spin::observable(spin_account) else { return Ok(()) };
        trailer.status = observe::RESULT;
        trailer.round = t.round;
        trailer.result = Spin::shown(&self.randomness, number);
        trailer.paid = paid;
        trailer.write(spin_account)?;

        if trailer.observer == [0; 32] {
            return Ok(());
        }
        observe::schedule_publish(
            &crate::ID, house, HOUSE_SEEDS, magic_context, magic_program, spin_account, &trailer.observer, &user.to_bytes(),
        )
    }
}
