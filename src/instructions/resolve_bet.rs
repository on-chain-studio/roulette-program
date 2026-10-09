use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::{create_ephemeral_account, resize_ephemeral_account, EPHEMERAL_VAULT_ID, MEMBER_READ};
use casino_core::ids::SOL_MINT;
use casino_core::observe::{self, Observable};
use casino_core::permission;
use casino_core::{pda, receipt, CoreError};
use roulette_engine::MAX_BETS;

use crate::constants::PRIVATE_CASINO;
use crate::instructions::request_bet::PlaceBet;
use crate::state::analytics::Analytics;
use crate::state::spin::{self, Bet, Spin, SpinStatus, NO_NUMBER};
use crate::state::Config;
use crate::utils::layout;

/// Turns a settled stake into a spin waiting for its ball. The seed comes later via
/// `RequestReveal`, so a failed VRF request cannot unwind a bet that is already paid for.
///
/// A player seated at a casino floor station names it as one more account after these (the vault
/// forwards a settle's trailing accounts); it becomes the spin's observer for this bet alone, so
/// the ball's callback can tell the floor where it landed. A bet without one clears it.
/// Accounts: [receipt, vault_authority (signer), config, house, spin, ephemeral_vault,
///            magic_program, analytics, spin_permission, permission_program, station?]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ResolveBet {
    pub human:     Pubkey,
    pub table_id:  u64,
    /// The session key that consented to the receipt. The vault checked it against the user's
    /// session store before settling, which is the only authorisation this program could not do
    /// itself.
    pub consenter: Pubkey,
    pub bets:      Vec<PlaceBet>,
}

impl ResolveBet {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process<'a>(
        &self,
        _receipt_account: &AccountInfo,
        vault_authority: &AccountInfo,
        config_account: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        analytics_account: &AccountInfo,
        spin_permission: &AccountInfo,
        permission_program: &AccountInfo,
        rest: &[AccountInfo],
    ) -> ProgramResult {
        let program_id = &crate::ID;

        if *ephemeral_vault.address() != EPHEMERAL_VAULT_ID {
            return Err(CoreError::InvalidPDA.into());
        }
        pda::validate(program_id, config_account, &[b"config"])?;
        let house_bump = pda::validate(program_id, house, &[b"house"])?;

        receipt::require_callback(vault_authority)?;

        let spin_bump = pda::validate(program_id, spin_account, &[b"spin", self.human.as_ref()])?;

        // The spin is reused: the previous bet on it must be paid out first. A second stake
        // settling while one is live fails here — and having failed, the vault's post-CPI
        // assertion unwinds the whole settle, so the player is not charged for it. The previous
        // spin is read by its head alone, so one left at an older layout still carries its
        // generation on.
        let (generation, number, seed) = if spin_account.data_len() == 0 {
            (1, NO_NUMBER, [0; 32])
        } else {
            if !spin_account.owned_by(program_id) {
                return Err(ProgramError::IllegalOwner);
            }
            let previous = Spin::head(spin_account)?;
            if previous.user != self.human.to_bytes() || previous.discriminator != spin::DISCRIMINATOR {
                return Err(CoreError::Unauthorized.into());
            }
            if previous.status != SpinStatus::Collected as u64 {
                return Err(CoreError::AlreadyInitialized.into());
            }
            // The last result carries over from a spin with this body and terms, whatever trailer
            // follows them, if any; any other starts blank.
            let (number, seed) = match Spin::load(spin_account) {
                Ok(s) if matches!(
                    spin_account.data_len(),
                    Spin::WITH_TERMS | Spin::FIRST_OBSERVED_SIZE | Spin::OBSERVED_SIZE
                ) => (s.number, s.seed),
                _ => (NO_NUMBER, [0; 32]),
            };
            (previous.generation.checked_add(1).ok_or(ProgramError::ArithmeticOverflow)?, number, seed)
        };

        let terms = *Config::item(config_account, self.table_id)?;
        let stake = layout::check(&terms, &self.bets)?;

        if spin_account.data_len() == 0 {
            create_ephemeral_account(
                house, spin_account, ephemeral_vault, magic_program,
                Spin::OBSERVED_SIZE as u32,
                &[&[b"house", &[house_bump]], &[b"spin", self.human.as_ref(), &[spin_bump]]],
            )?;
        } else if spin_account.data_len() != Spin::OBSERVED_SIZE {
            // Left at another layout — before the trailer, or at its first: brought to this one
            // in place, so its address, and the permission keyed to it, stay. The house sponsors
            // the difference, as it did the rent.
            resize_ephemeral_account(
                house, spin_account, ephemeral_vault, magic_program,
                Spin::OBSERVED_SIZE as u32,
                &[&[b"house", &[house_bump]]],
            )?;
        }
        // The trailer is written over the last bytes, whatever they are: never over a body.
        if spin_account.data_len() != Spin::OBSERVED_SIZE {
            return Err(ProgramError::InvalidAccountData);
        }

        let placed = {
            let s = Spin::overwrite(spin_account)?;
            s.discriminator = spin::DISCRIMINATOR;
            s.version = spin::VERSION;
            s.user = self.human.to_bytes();
            s.consenter = self.consenter.to_bytes();
            s.table_id = self.table_id;
            s.status = SpinStatus::Bought as u64;
            s.generation = generation;
            s.stake = stake;
            // The last result stays readable until this bet's ball lands over it.
            s.number = number;
            s.seed = seed;
            s.count = self.bets.len() as u8;
            s._pad = [0; 6];
            s.bets = [Bet { amount: 0, kind: 0, a: 0, b: 0, _pad: [0; 5] }; MAX_BETS];
            for (slot, bet) in s.bets.iter_mut().zip(&self.bets) {
                *slot = Bet { amount: bet.amount, kind: bet.kind, a: bet.a, b: bet.b, _pad: [0; 5] };
            }
            s.placed()
        };
        Spin::write_terms(spin_account, &terms)?;
        // The chips are down, and nothing is paid yet. What the floor was last shown of the ball
        // stays on show until this bet's lands over it.
        Observable {
            status: observe::PENDING,
            generation,
            round: 0,
            config_id: self.table_id,
            stake,
            paid: 0,
            observer: observe::observer_from(rest),
            result: Spin::shown(&seed, number),
            bet: placed,
            ..Observable::new(observe::KIND_ROULETTE)
        }
        .write(spin_account)?;

        permission::upgrade_ephemeral(
            program_id, permission_program, spin_account, &[b"spin", self.human.as_ref(), &[spin_bump]],
            spin_permission, house, &[b"house", &[house_bump]], ephemeral_vault, magic_program,
            spin_members(&self.human), MEMBER_READ,
        )?;

        // This callback only fires on a settled stake, so the count is settled money. Each mint
        // is counted as itself: lamports are only ever added to lamports.
        pda::validate(program_id, analytics_account, &[b"analytics"])?;
        {
            let a = Analytics::load_mut(analytics_account)?;
            if terms.mint == SOL_MINT {
                a.lamports_in = a.lamports_in.saturating_add(stake);
            }
            if let Some(slot) = a.spins_placed.get_mut(self.table_id as usize) {
                casino_core::analytics::count(slot);
            }
        }
        if let Some(intake) = Analytics::intake_mut(analytics_account)? {
            casino_core::analytics::record_payout(&mut intake.stakes, &terms.mint, stake);
        }

        Ok(())
    }
}

/// Who may read a spin on the rollup: the vault, called back over it, the player, and the casino
/// floor that plays on the player's behalf.
pub fn spin_members(human: &Pubkey) -> Vec<Pubkey> {
    permission::ephemeral_members(&[*human, PRIVATE_CASINO])
}
