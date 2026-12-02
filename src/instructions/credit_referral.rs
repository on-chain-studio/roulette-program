use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::ids::SOL_MINT;
use casino_core::pda;
use casino_core::referral;

use crate::constants::{ANALYTICS, HOUSE, HOUSE_SEEDS};
use crate::state::analytics::Analytics;
use crate::state::spin::Spin;
use crate::utils::accounts::require;

/// Credits a referrer their cut of a stake: the house's task, scheduled when a referred player's
/// spin was paid out. Nobody signs it: the spin of the player whose stake it is holds its marker
/// (`Spin::CREDIT_MARK`), and a credit that is not the one the house scheduled does nothing. A
/// referrer with no spin here is credited nothing, and the house keeps that cut.
///
/// A credit from a link also links the player's spin to the referrer's spin; a player linked to
/// someone else since is left alone, and so is the cut.
///
/// The task is casino-core's, the same for every game, and names the ephemeral vault and the Magic
/// program for the games that need them; roulette does not.
/// Accounts: [house, spin (the referrer's), analytics, ephemeral_vault, magic_program,
///            player's spin]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct CreditReferral {
    pub amount: u64,
    pub link:   bool,
}

impl CreditReferral {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        analytics_account: &AccountInfo,
        _ephemeral_vault: &AccountInfo,
        _magic_program: &AccountInfo,
        player: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        require(house, &HOUSE)?;
        require(analytics_account, &ANALYTICS)?;

        let Ok(staking) = Spin::load(player) else { return Ok(()) };
        pda::validate(program_id, player, &[b"spin", &staking.user])?;
        if !referral::credit_scheduled(
            program_id, &HOUSE, spin_account.address(), &ANALYTICS, crate::RouletteInstruction::CREDIT_REFERRAL,
            self.amount, player, self.link, Spin::CREDIT_MARK,
        )? {
            return Ok(());
        }

        let Ok(referrer) = Spin::load(spin_account) else { return Ok(()) };
        pda::validate(program_id, spin_account, &[b"spin", &referrer.user])?;
        let Some(mut section) = Spin::referral(spin_account) else { return Ok(()) };

        if self.link {
            if player.address() == spin_account.address() {
                return Ok(());
            }
            let Some(mut linked) = Spin::referral(player) else { return Ok(()) };
            if !linked.link(spin_account.address(), unix_timestamp()?, Analytics::referrals(analytics_account)) {
                return Ok(());
            }
            Spin::write_referral(player, &linked)?;
        }
        if self.amount == 0 {
            return Ok(());
        }
        referral::credit(&mut section, Analytics::referrals(analytics_account), self.amount);
        Spin::write_referral(spin_account, &section)
    }
}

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
        &crate::ID, house, HOUSE_SEEDS, magic_context, magic_program,
        spin_account, Spin::CREDIT_MARK, generation, &referrer, &ANALYTICS,
        crate::RouletteInstruction::CREDIT_REFERRAL, referral::cut(stake), false,
    )
}
