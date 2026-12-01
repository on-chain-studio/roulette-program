use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::{Fire, Maker};
use casino_core::ids::SOL_MINT;
use casino_core::pda;
use casino_core::referral::{self, LINKS, WRITES};

use crate::constants::{ANALYTICS, HOUSE, HOUSE_SEEDS};
use crate::state::analytics::Analytics;
use crate::state::spin::Spin;
use crate::utils::accounts::require;

/// Credits a referrer their cut of a stake: a step of the player's referral crank
/// (`referral::refer_crank`), and refused unless it is that crank's own fire. The amount is the
/// crank's own. A referrer with no spin here is credited nothing, and the house keeps that cut.
///
/// It fires twice. First it looks at the referrer's spin, named read-only: with no such spin the
/// crank closes itself. Otherwise it puts the writing step in its own place (`WRITES`), which
/// credits the spin and closes the crank. So the step that writes the referrer's spin is only
/// ever made for a spin that is there.
///
/// A credit from a link (`LINKS`) writes the player's spin too, linking it to the referrer's; a
/// player linked to someone else since is left alone, and so is the cut.
/// Accounts: [house (w), spin (the referrer's), analytics (w), player's spin, instructions,
///            crank (w), ephemeral_vault (w), magic_program, hydra]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct CreditReferral {
    pub amount: u64,
    pub flags:  u8,
}

/// Whether `account` is a spin of this program's, at its player's address, that can hold a link.
pub(crate) fn is_spin(account: &AccountInfo) -> bool {
    let Ok(spin) = Spin::load(account) else { return false };
    pda::validate(&crate::ID, account, &[b"spin", &spin.user]).is_ok() && Spin::referral(account).is_some()
}

impl CreditReferral {
    #[inline(always)]
    pub fn process(
        &self,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        analytics_account: &AccountInfo,
        player: &AccountInfo,
        fire: &Fire,
    ) -> ProgramResult {
        require(house, &HOUSE)?;
        require(analytics_account, &ANALYTICS)?;
        let seed = referral::refer_seed(&crate::ID, player.address());
        fire.require(&HOUSE, &seed)?;
        let links = self.flags & LINKS != 0;

        if self.flags & WRITES == 0 {
            let there = is_spin(spin_account) && (!links || (player.address() != spin_account.address() && is_spin(player)));
            if !there {
                return fire.close(house, HOUSE_SEEDS);
            }
            let write = referral::credit_instruction(
                &crate::ID, &HOUSE, spin_account.address(), &ANALYTICS, crate::RouletteInstruction::CREDIT_REFERRAL,
                self.amount, player.address(), self.flags | WRITES,
            );
            return fire.maker(house, HOUSE_SEEDS).next(&write, seed);
        }

        self.write(spin_account, analytics_account, player, links)?;
        fire.close(house, HOUSE_SEEDS)
    }

    fn write(&self, spin_account: &AccountInfo, analytics_account: &AccountInfo, player: &AccountInfo, links: bool) -> ProgramResult {
        let Some(mut section) = Spin::referral(spin_account).filter(|_| is_spin(spin_account)) else { return Ok(()) };
        if links {
            let Some(mut linked) = Spin::referral(player).filter(|_| is_spin(player)) else { return Ok(()) };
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

/// How a collected spin's referrer comes to their cut.
pub enum Credit<'a> {
    /// Nobody is credited: the collect named no crank to do it with.
    Nobody,
    /// The round's payout crank credits it after its last payout: the spin is marked for it.
    AfterTheRound,
    /// The player's own referral crank credits it, made now.
    Now(Maker<'a>),
}

/// The referrer a paid-out spin's stake earns a cut for, and the cut: only a linked spin's, and
/// only a SOL stake's, the cut being owed in lamports.
pub(crate) fn owed_cut(spin_account: &AccountInfo) -> Result<Option<(Pubkey, u64)>, ProgramError> {
    let Some(referrer) = Spin::referral(spin_account).and_then(|section| section.referrer()) else { return Ok(None) };
    if Spin::terms(spin_account)?.mint != SOL_MINT {
        return Ok(None);
    }
    Ok(Some((referrer, referral::cut(Spin::load(spin_account)?.stake))))
}

/// A paid-out spin's referrer gets their cut of the stake that rode the ball, once, as it is
/// collected — whoever collects it.
pub(crate) fn credit_stake(spin_account: &AccountInfo, credit: Credit) -> ProgramResult {
    match credit {
        Credit::Nobody => Ok(()),
        Credit::AfterTheRound => {
            if owed_cut(spin_account)?.is_some() {
                Spin::load_mut(spin_account)?.arming = 1;
            }
            Ok(())
        }
        Credit::Now(maker) => match owed_cut(spin_account)? {
            Some((referrer, cut)) => referral::schedule_credit(
                &crate::ID, &maker, spin_account.address(), &referrer, &ANALYTICS,
                crate::RouletteInstruction::CREDIT_REFERRAL, cut, 0,
            ),
            // The crank was named, so it is made: the rollup refuses a transaction naming one it
            // does not make. It finds no code and closes.
            None => referral::schedule_link(
                &crate::ID, &maker, &Pubkey::default(), spin_account.address(), crate::RouletteInstruction::LINK_REFERRAL, 0,
            ),
        },
    }
}
