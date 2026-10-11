use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{observe, pda, vault, CoreError};

use crate::constants::SPIN_SECS;
use crate::instructions::request_collect::payout;
use crate::state::analytics::Analytics;
use crate::state::spin::{Spin, SpinStatus};
use crate::state::table::Table;
use crate::utils::round;

/// The house paying a landed spin by itself: a `settle` from the house's ledger to the player's,
/// signed by the house — a credit needs no consent from the side credited — and the spin
/// collected, so the player's next bet finds it free. A loss moves nothing and is collected all
/// the same. The task the ball's callback schedules for every spin in the round fires this, so the
/// player is paid whether or not their page is still open.
///
/// Not before the ball has rolled its time from the betting's close, as the people at the table
/// watch it: the task's one paying fire lands then, and the arming fire the scheduler makes at once
/// is only noted (`Spin::arming`). A fire landing before then all the same — the rollup's clock a
/// moment behind — schedules the task again for the time that remains: a timer, not a retry, since
/// nothing has been attempted (a task from before this build, naming no Magic accounts, cannot,
/// and leaves the spin for `RequestCollect`). What the paying fire cannot pay stays uncollected,
/// for the player's own `RequestCollect`; it is never retried. A spin already collected
/// (its player collected it themselves) is left as it is. Only a task can run this: a client's
/// transaction naming a player's ledger is refused by the rollup, and `RequestCollect` is theirs.
/// Accounts: [house, house_ledger, spin, player_ledger, table, vault_program, analytics,
///            magic_context?, magic_program?]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct PaySpin;

impl PaySpin {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        house: &AccountInfo,
        house_ledger: &AccountInfo,
        spin_account: &AccountInfo,
        player_ledger: &AccountInfo,
        table_account: &AccountInfo,
        vault_program: &AccountInfo,
        analytics_account: &AccountInfo,
        magic: Option<(&AccountInfo, &AccountInfo)>,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        let house_bump = pda::validate(program_id, house, &[b"house"])?;
        if *house_ledger.address() != vault::ledger(house.address()) {
            return Err(CoreError::InvalidPDA.into());
        }
        pda::validate(program_id, analytics_account, &[b"analytics"])?;
        if spin_account.data_len() == 0 || !spin_account.owned_by(program_id) {
            return Ok(());
        }
        let terms = *Spin::terms(spin_account)?;
        let (user, table_id, round, amount) = {
            let spin = Spin::load(spin_account)?;
            if spin.status != SpinStatus::Rolled as u64 {
                return Ok(());
            }
            (Pubkey::new_from_array(spin.user), spin.table_id, spin.round as u64, payout(spin)?)
        };
        pda::validate(program_id, spin_account, &[b"spin", user.as_ref()])?;
        if *player_ledger.address() != vault::ledger(&user) {
            return Err(CoreError::InvalidPDA.into());
        }
        pda::validate(program_id, table_account, &[b"table", &Table::seeds(table_id)])?;
        if round != 0 {
            let t = Table::read(table_account)?;
            let rolled = t.closed_at as i64 + SPIN_SECS;
            let now = unix_timestamp()?;
            if t.round == round && now < rolled {
                let s = Spin::load_mut(spin_account)?;
                if s.arming != 0 {
                    s.arming = 0;
                    return Ok(());
                }
                let Some((magic_context, magic_program)) = magic else { return Ok(()) };
                s.arming = round::arms(rolled - now) as u8;
                return round::Payer::new().schedule(
                    house, &[b"house", &[house_bump]], magic_context, magic_program, spin_account.address(), &user,
                    table_account.address(), round, rolled - now,
                );
            }
        }

        if amount > 0 {
            vault::settle(
                vault_program, house_ledger, player_ledger, house, house, house.address(),
                &[b"house", &[house_bump]], &Pubkey::new_from_array(terms.mint), amount,
            )?;
        }
        let a = Analytics::load_mut(analytics_account)?;
        if amount > 0 {
            casino_core::analytics::record_payout(&mut a.payouts, &terms.mint, amount);
        }
        if let Some(slot) = a.spins_collected.get_mut(table_id as usize) {
            casino_core::analytics::count(slot);
        }
        Spin::load_mut(spin_account)?.status = SpinStatus::Collected as u64;
        Spin::observe(spin_account, observe::SETTLED, amount)
    }
}
