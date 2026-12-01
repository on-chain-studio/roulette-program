use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::{self, Fire};
use casino_core::ids::VAULT_PROGRAM;
use casino_core::magicblock::{delegation_record, same_rollup};
use casino_core::{referral, vault};

use crate::constants::{ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS};
use crate::instructions::credit_referral::{is_spin, owed_cut, Credit};
use crate::state::analytics::Analytics;
use crate::state::spin::Spin;
use crate::utils::accounts::{require, require_player};
use crate::utils::round::{self, pay_instruction};
use crate::utils::payout;

/// Finds each landed spin's player ledger and that ledger's delegation record.
pub const RESOLVE: u8 = 0;
/// Looks at which of those ledgers are this rollup's to write.
pub const LOOK: u8 = 1;
/// Pays one spin a fire.
pub const PAY: u8 = 2;
/// Looks at which of the paid spins' referrers have a spin here.
pub const CREDIT_LOOK: u8 = 3;
/// Credits those referrers.
pub const CREDIT: u8 = 4;

/// The house paying a round's landed spins by itself, and crediting their referrers: the steps of
/// the table's payout crank (`round::pay_crank`), which the ball's callback makes to fire when the
/// ball has rolled its time. Each step is refused unless it is that crank's own fire, and each
/// puts the next in its own place:
///
/// - `RESOLVE` reads each landed spin's player and names their ledger and its delegation record.
/// - `LOOK` keeps the spins whose ledger is this rollup's to write. A ledger taken home still
///   reads as present here but cannot be written; a fire that named it would be refused, and the
///   rest of the table with it. A spin left out stays for its player's own `RequestCollect`.
/// - `PAY` fires once for each spin kept: a `settle` from the house's ledger to the player's,
///   signed by the house, and the spin collected. A loss moves nothing and is collected all the
///   same. A spin already collected, or closed since, is passed over.
/// - `CREDIT_LOOK` and `CREDIT` then give each paid spin's referrer their cut: the referrers'
///   spins are looked at, named read-only, and only those that are there are written.
///
/// Any step with nothing left to do closes the crank.
/// Accounts: [house (w), the step's own, then instructions, crank (w), ephemeral_vault (w),
///            magic_program, hydra]. The step's own —
///   `RESOLVE`:     [spin…]
///   `LOOK`:        [the house ledger's delegation record, then for each spin: spin, its player's
///                   ledger, that ledger's delegation record]
///   `PAY`:         [house_ledger (w), vault_program, analytics (w), then for each: spin (w),
///                   ledger (w)]
///   `CREDIT_LOOK`: [a referrer's spin for each of `amounts`]
///   `CREDIT`:      [analytics (w), then a referrer's spin (w) for each of `amounts`]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct PayRound {
    pub table:   [u8; 32],
    pub round:   u64,
    pub stage:   u8,
    pub amounts: Vec<u64>,
}

fn read(key: &Pubkey) -> AccountMeta {
    AccountMeta::new_readonly(*key, false)
}

fn write(key: &Pubkey) -> AccountMeta {
    AccountMeta::new(*key, false)
}

impl PayRound {
    #[inline(always)]
    pub fn process(&self, house: &AccountInfo, rest: &[AccountInfo]) -> ProgramResult {
        require(house, &HOUSE)?;
        let (own, tail) = rest.split_at_checked(rest.len().wrapping_sub(crank::TAIL)).ok_or(ProgramError::NotEnoughAccountKeys)?;
        let fire = Fire { instructions: &tail[0], crank: &tail[1], vault: &tail[2], magic_program: &tail[3] };
        let table = Pubkey::new_from_array(self.table);
        let seed = round::pay_seed(&table);
        fire.require(&HOUSE, &seed)?;
        let maker = fire.maker(house, HOUSE_SEEDS);
        let step = |stage: u8, accounts: Vec<AccountMeta>, amounts: &[u64]| pay_instruction(&table, self.round, stage, accounts, amounts);

        match self.stage {
            RESOLVE => {
                let mut next = vec![read(&delegation_record(&HOUSE_LEDGER))];
                for spin_account in own {
                    let Ok(Some(landed)) = payout::landed(spin_account) else { continue };
                    let ledger = vault::ledger(&landed.user);
                    next.extend([read(spin_account.address()), read(&ledger), read(&delegation_record(&ledger))]);
                }
                if next.len() == 1 {
                    return fire.close(house, HOUSE_SEEDS);
                }
                maker.next(&step(LOOK, next, &[]), seed)
            }
            LOOK => {
                let Some((house_record, spins)) = own.split_first() else { return Err(ProgramError::NotEnoughAccountKeys) };
                let mut next = vec![write(&HOUSE_LEDGER), read(&VAULT_PROGRAM), write(&ANALYTICS)];
                let mut kept = 0u64;
                for spin in spins.chunks_exact(3) {
                    if same_rollup(&spin[2], house_record) && matches!(payout::landed(&spin[0]), Ok(Some(_))) {
                        next.extend([write(spin[0].address()), write(spin[1].address())]);
                        kept += 1;
                    }
                }
                if kept == 0 {
                    return fire.close(house, HOUSE_SEEDS);
                }
                maker.schedule(&step(PAY, next, &[]), seed, crank::slot()? + 1, kept)
            }
            PAY => {
                let [house_ledger, vault_program, analytics_account, spins @ ..] = own else {
                    return Err(ProgramError::NotEnoughAccountKeys);
                };
                require(house_ledger, &HOUSE_LEDGER)?;
                require(analytics_account, &ANALYTICS)?;
                let mut paid = false;
                for pair in spins.chunks_exact(2) {
                    let (spin_account, player_ledger) = (&pair[0], &pair[1]);
                    let Ok(Some(landed)) = payout::landed(spin_account) else { continue };
                    if require_player(&landed.user, spin_account, player_ledger).is_err() {
                        continue;
                    }
                    if paid {
                        // Another is still waiting: the crank's next fire is its.
                        return Ok(());
                    }
                    if landed.amount > 0 {
                        vault::settle(
                            vault_program, house_ledger, player_ledger, house, house, &HOUSE,
                            HOUSE_SEEDS, &Pubkey::new_from_array(landed.mint), landed.amount,
                        )?;
                    }
                    payout::collect(spin_account, analytics_account, &landed, Credit::AfterTheRound)?;
                    paid = true;
                }
                // Every spin is paid: the referrers of the ones this crank paid are next.
                let (mut next, mut amounts) = (Vec::new(), Vec::new());
                for pair in spins.chunks_exact(2) {
                    let Ok(spin) = Spin::load_mut(&pair[0]) else { continue };
                    if spin.arming == 0 {
                        continue;
                    }
                    spin.arming = 0;
                    if let Some((referrer, cut)) = owed_cut(&pair[0])? {
                        next.push(read(&referrer));
                        amounts.push(cut);
                    }
                }
                if next.is_empty() {
                    return fire.close(house, HOUSE_SEEDS);
                }
                maker.next(&step(CREDIT_LOOK, next, &amounts), seed)
            }
            CREDIT_LOOK => {
                let mut next = vec![write(&ANALYTICS)];
                let mut amounts = Vec::new();
                for (referrer, amount) in own.iter().zip(&self.amounts) {
                    if is_spin(referrer) {
                        next.push(write(referrer.address()));
                        amounts.push(*amount);
                    }
                }
                if amounts.is_empty() {
                    return fire.close(house, HOUSE_SEEDS);
                }
                maker.next(&step(CREDIT, next, &amounts), seed)
            }
            CREDIT => {
                let Some((analytics_account, referrers)) = own.split_first() else { return Err(ProgramError::NotEnoughAccountKeys) };
                require(analytics_account, &ANALYTICS)?;
                for (referrer, amount) in referrers.iter().zip(&self.amounts) {
                    let Some(mut section) = Spin::referral(referrer).filter(|_| is_spin(referrer)) else { continue };
                    referral::credit(&mut section, Analytics::referrals(analytics_account), *amount);
                    Spin::write_referral(referrer, &section)?;
                }
                fire.close(house, HOUSE_SEEDS)
            }
            _ => Err(ProgramError::InvalidInstructionData),
        }
    }
}
