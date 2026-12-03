use casino_core::chain::*;
use casino_core::ids::SOL_MINT;
use casino_core::play::Referred;
use casino_core::{referral, Casino};

use crate::state::spin::Spin;
use crate::Roulette;

/// A paid-out spin's referrer gets their cut of the stake that rode the ball: scheduled for a
/// linked spin, once, as it is collected — whoever collects it. Only a SOL stake earns one, the
/// cut being owed in lamports. Without the Magic accounts to schedule with it earns nothing.
pub(crate) fn credit_stake(spin_account: &AccountInfo, house: &AccountInfo, magic: Option<(&AccountInfo, &AccountInfo)>) -> ProgramResult {
    let Some((magic_context, magic_program)) = magic else { return Ok(()) };
    let Some(referrer) = Spin::referral(spin_account).and_then(|section| section.referrer()) else { return Ok(()) };
    if Spin::terms(spin_account)?.mint != SOL_MINT {
        return Ok(());
    }
    let (stake, generation) = {
        let s = Spin::load(spin_account)?;
        (s.stake, s.generation)
    };
    referral::schedule_credit(
        &crate::ID, house, Roulette::HOUSE_SEEDS, magic_context, magic_program,
        spin_account, Spin::CREDIT_MARK, generation, &referrer, &Roulette::ANALYTICS,
        Spin::CREDIT, referral::cut(stake), false,
    )
}
