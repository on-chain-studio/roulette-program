use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::EPHEMERAL_VAULT_ID;
use casino_core::crank::Maker;
use casino_core::{observe, pda, vrf, CoreError};

use crate::constants::{HOUSE, HOUSE_SEEDS, RESULT_SECS, SPIN_SECS};
use crate::utils::accounts::require;
use crate::utils::round::Clock;
use crate::state::spin::{Spin, SpinStatus};
use crate::state::table::{Bettors, Phase, Table};
use crate::utils::payout::payout;
use crate::utils::round;

/// The VRF oracle's answer for a table's round: 32 bytes of randomness signed by the VRF identity
/// scoped to this program. The ball lands on the table — its number, its seed, the history — and
/// on every spin in the round, each priced as its payout will price it; then the house makes the
/// table's payout crank (`PayRound`, which starts when the ball has rolled its `SPIN_SECS` from
/// the betting's close) and schedules the floor's publish of each spin
/// a station watches. An answer late enough to push the result's end past the one the closing tick
/// set moves the table's clock to the new end, so the wheel rolls on from it.
///
/// One spin can never keep the ball off the others: a spin that is no longer in this round (closed
/// by the admin since, or anything that is not a spin of this table's round still waiting) is
/// passed over, and the round lands for the rest. The round itself must be the one in the air, so
/// a late or repeated answer is refused whole.
/// Accounts: [vrf_identity (signer), table, house, magic_context, magic_program, clock (w),
///            ephemeral_vault (w), hydra, bettors, spins…, the table's payout crank (w) if any]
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
        // house signs for the payouts and the publishes, so it has to be the house. The table's
        // clock, the rollup's vault and Hydra follow, then the table's list of its spins, the
        // spins themselves and, if there are any, the crank that will pay them.
        if !observe::can_publish(&HOUSE, rest) || rest.len() < 7 {
            return Err(CoreError::InvalidPDA.into());
        }
        let (fixed, spins) = rest.split_at(7);
        let (house, magic_context, magic_program) = (&fixed[0], &fixed[1], &fixed[2]);
        let (tick_crank, ephemeral_vault, bettors_account) = (&fixed[3], &fixed[4], &fixed[6]);
        require(ephemeral_vault, &EPHEMERAL_VAULT_ID)?;
        let (pay_crank, spins) = match spins.split_last() {
            Some((crank, spins)) => (Some(crank), spins),
            None => (None, spins),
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
            // A late answer: the table's clock moves to the new end of the result.
            let clock = Clock { house, crank: tick_crank, ephemeral_vault, magic_program };
            round::schedule_tick(
                &clock, table_account.address(), bettors_account.address(), &round::seated_key(t.id), t.round, t.deadline, now,
            )?;
        }

        let mut landed = Vec::with_capacity(spins.len());
        for spin_account in spins {
            if self.land(spin_account, t, number, house, magic_context, magic_program)?.is_some() {
                landed.push(*spin_account.address());
            }
        }
        // The house pays them by itself, one fire each, as the ball comes to rest.
        let Some(pay_crank) = pay_crank else { return Ok(()) };
        let maker = Maker { sponsor: house, sponsor_seeds: HOUSE_SEEDS, crank: pay_crank, vault: ephemeral_vault, magic_program };
        round::schedule_pay(&maker, table_account.address(), t.round, &landed, rolled - now)
    }

    /// The ball, on one spin of the round: its result, and its publish if a station watches it.
    /// Returns the spin's player if it landed. A spin that is not this round's, waiting at this
    /// table, is left as it is — only a bet's settle writes a spin, at its player's address, so
    /// that needs no search.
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
    ) -> Result<Option<Pubkey>, ProgramError> {
        let Ok(spin) = Spin::load_mut(spin_account) else { return Ok(None) };
        if spin.table_id != t.id || spin.round as u64 != t.round || spin.status != SpinStatus::Bought as u64 {
            return Ok(None);
        }
        // What the layout returns there, as its payout will price it. It cannot overflow — the
        // table bounded the layout's worst pocket when it was placed — and were it ever to, this
        // spin alone would wait for the admin while the round lands for the rest.
        let last = spin.number;
        spin.number = number;
        let Ok(paid) = payout(spin) else {
            spin.number = last;
            return Ok(None);
        };
        spin.seed = self.randomness;
        spin.status = SpinStatus::Rolled as u64;
        spin.arming = 0;
        let user = Pubkey::new_from_array(spin.user);

        let Some(mut trailer) = Spin::observable(spin_account) else { return Ok(Some(user)) };
        trailer.status = observe::RESULT;
        trailer.round = t.round;
        trailer.result = Spin::shown(&self.randomness, number);
        trailer.paid = paid;
        trailer.write(spin_account)?;

        if trailer.observer == [0; 32] {
            return Ok(Some(user));
        }
        observe::schedule_publish(
            &crate::ID, house, HOUSE_SEEDS, magic_context, magic_program, spin_account, &trailer.observer, &user.to_bytes(),
        )?;
        Ok(Some(user))
    }
}
