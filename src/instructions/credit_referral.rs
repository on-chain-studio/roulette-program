use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::{resize_ephemeral_account, EPHEMERAL_VAULT_ID};
use casino_core::referral::{self, Referral};
use casino_core::{pda, CoreError};
use pinocchio::sysvars::{clock::Clock, Sysvar};

use crate::constants::ANALYTICS;
use crate::state::analytics::Analytics;
use crate::state::spin::{Spin, SpinStatus};

/// Credits a referrer their cut of a stake: the house's task, scheduled when a referred player's
/// spin was paid out. The amount is the task's own, and only the house's executor signs one.
///
/// A referrer's spin of an earlier layout is brought to the current one here, unlinked, so no
/// credit waits on their next bet: one collected is grown in place; one still in play is left
/// alone, and the house keeps that cut.
///
/// A credit from a link names the player's spin after these, and links it to the referrer's spin
/// only once that can hold its credits; a player linked to someone else since is left alone, and so
/// is the cut.
/// Accounts: [executor (signer), house, spin (the referrer's), analytics, ephemeral_vault,
///            magic_program, player's spin?]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct CreditReferral {
    pub amount: u64,
}

impl CreditReferral {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        executor: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        analytics_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        rest: &[AccountInfo],
    ) -> ProgramResult {
        let program_id = &crate::ID;
        let house_bump = pda::validate(program_id, house, &[b"house"])?;
        referral::require_executor(executor, house)?;
        if *analytics_account.address() != ANALYTICS || *ephemeral_vault.address() != EPHEMERAL_VAULT_ID {
            return Err(CoreError::InvalidPDA.into());
        }
        if spin_account.data_len() < Spin::SIZE || !spin_account.owned_by(program_id) {
            return Ok(());
        }
        let user = Spin::load(spin_account)?.user;
        pda::validate(program_id, spin_account, &[b"spin", &user])?;
        if Spin::referral(spin_account).is_none()
            && !bring_up(spin_account, house, house_bump, analytics_account, ephemeral_vault, magic_program)?
        {
            return Ok(());
        }

        if let Some(player) = rest.first() {
            if player.address() == spin_account.address() || !player.owned_by(program_id) {
                return Ok(());
            }
            let owner = Spin::load(player)?.user;
            pda::validate(program_id, player, &[b"spin", &owner])?;
            let Some(mut linked) = Spin::referral(player) else { return Ok(()) };
            if !linked.link(spin_account.address(), Clock::get()?.unix_timestamp, Analytics::referrals(analytics_account)) {
                return Ok(());
            }
            Spin::write_referral(player, &linked)?;
            if self.amount == 0 {
                return Ok(());
            }
        }

        let mut section = Spin::referral(spin_account).ok_or(ProgramError::InvalidAccountData)?;
        referral::credit(&mut section, Analytics::referrals(analytics_account), self.amount);
        Spin::write_referral(spin_account, &section)
    }
}

/// Brings a referrer's spin of an earlier layout to the current one, unlinked, and counts its
/// player. False for one whose bet is still in play, which only its own next bet may change.
fn bring_up(
    spin_account: &AccountInfo,
    house: &AccountInfo,
    house_bump: u8,
    analytics_account: &AccountInfo,
    ephemeral_vault: &AccountInfo,
    magic_program: &AccountInfo,
) -> Result<bool, ProgramError> {
    if spin_account.data_len() < Spin::WITH_TERMS || Spin::load(spin_account)?.status != SpinStatus::Collected as u64 {
        return Ok(false);
    }
    resize_ephemeral_account(house, spin_account, ephemeral_vault, magic_program,
        Spin::OBSERVED_SIZE as u32, &[&[b"house", &[house_bump]]])?;
    // Collected, so its trailer shows nothing in play: its next bet writes a fresh one.
    spin_account.try_borrow_mut_data()?[Spin::REFERRAL_AT..].fill(0);
    Spin::write_referral(spin_account, &Referral::unlinked())?;
    referral::count_player(Analytics::referrals(analytics_account));
    Ok(true)
}

/// A paid-out spin's referrer gets their cut of the stake that rode the ball: scheduled for a
/// linked spin, once, as it is collected — whoever collects it. Only a SOL stake earns one, the
/// cut being owed in lamports. Without the magic accounts (an older client's collect) it earns
/// nothing, as an older client's bet once did.
pub(crate) fn credit_stake(
    spin_account: &AccountInfo,
    house: &AccountInfo,
    house_bump: u8,
    magic: Option<(&AccountInfo, &AccountInfo)>,
) -> ProgramResult {
    let Some((magic_context, magic_program)) = magic else { return Ok(()) };
    let Some(account) = Spin::referral(spin_account).and_then(|s| s.referrer()) else { return Ok(()) };
    if Spin::terms(spin_account)?.mint != [0; 32] {
        return Ok(());
    }
    let (stake, generation) = {
        let s = Spin::load(spin_account)?;
        (s.stake, s.generation)
    };
    referral::schedule_credit(
        &crate::ID, house, &[b"house", &[house_bump]], magic_context, magic_program,
        spin_account.address(), generation, &account, &ANALYTICS,
        crate::RouletteInstruction::CREDIT_REFERRAL, referral::cut(stake), false,
    )
}
