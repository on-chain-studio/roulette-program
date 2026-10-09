use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::{create_ephemeral_account, resize_ephemeral_account, EPHEMERAL_VAULT_ID, MEMBER_READ};
use casino_core::ids::SOL_MINT;
use casino_core::observe::{self, Observable};
use casino_core::permission;
use casino_core::{pda, receipt, CoreError};
use roulette_engine::MAX_BETS;

use crate::constants::{BETTING_SECS, PRIVATE_CASINO};
use crate::error::GameError;
use crate::instructions::request_bet::PlaceBet;
use crate::state::analytics::Analytics;
use crate::state::spin::{self, Bet, Spin, SpinStatus, NO_NUMBER};
use crate::state::table::{Bettors, Phase, Table, MAX_BETTORS};
use crate::state::Config;
use crate::utils::{layout, round};

/// Turns a settled stake into a spin in the table's round, waiting for the table's ball. The
/// table's first bet makes the table (public) and its list of bettors (private); a bet at a table
/// with no round open opens one, `BETTING_SECS` long, and schedules the task that closes it; any
/// other bet joins the round open, until its deadline. A bet once the window has shut, or while
/// the ball is in the air, is refused — and the vault unwinds the settle with it, so the player is
/// charged nothing and bets on the next round. The ball comes from the round's own VRF request, so
/// a failed request cannot unwind a bet that is already paid for.
///
/// A player seated at a casino floor station names it as one more account after these (the vault
/// forwards a settle's trailing accounts); it becomes the spin's observer for this bet alone, so
/// the ball's callback can tell the floor where it landed. A bet without one clears it.
/// Accounts: [receipt, vault_authority (signer), config, house, spin, ephemeral_vault,
///            magic_program, analytics, spin_permission, permission_program, table, bettors,
///            bettors_permission, magic_context, station?]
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
        table_account: &AccountInfo,
        bettors_account: &AccountInfo,
        bettors_permission: &AccountInfo,
        magic_context: &AccountInfo,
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

        // The round this layout rides, refused here if the table is not taking bets — before the
        // spin is touched.
        let house_seeds: &[&[u8]] = &[b"house", &[house_bump]];
        let round = self.join(
            program_id, table_account, bettors_account, bettors_permission, house, house_seeds, ephemeral_vault,
            magic_program, magic_context, permission_program, spin_account,
        )?;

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
            s._pad = [0; 2];
            s.round = u32::try_from(round).map_err(|_| ProgramError::ArithmeticOverflow)?;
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
            round,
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

impl ResolveBet {
    /// Puts the spin in the table's round: the round open, or a new one if none is. Makes the
    /// table and its bettors' list on the table's first bet. Returns the round.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn join(
        &self,
        program_id: &Pubkey,
        table_account: &AccountInfo,
        bettors_account: &AccountInfo,
        bettors_permission: &AccountInfo,
        house: &AccountInfo,
        house_seeds: &[&[u8]],
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        magic_context: &AccountInfo,
        permission_program: &AccountInfo,
        spin_account: &AccountInfo,
    ) -> Result<u64, ProgramError> {
        let id = Table::seeds(self.table_id);
        let table_bump = pda::validate(program_id, table_account, &[b"table", &id])?;
        let bettors_bump = pda::validate(program_id, bettors_account, &[b"bettors", &id])?;
        if *bettors_permission.address() != permission::address(bettors_account.address()) {
            return Err(CoreError::InvalidPDA.into());
        }

        // Made once per table and kept: the house sponsors both, as it does the spins. The table
        // has no permission — everyone at the wheel reads it — and the list has one from birth.
        if table_account.data_len() == 0 {
            create_ephemeral_account(
                house, table_account, ephemeral_vault, magic_program, Table::SIZE as u32,
                &[house_seeds, &[b"table", &id, &[table_bump]]],
            )?;
            let mut data = table_account.try_borrow_mut_data()?;
            data[..Table::SIZE].copy_from_slice(bytemuck::bytes_of(&Table::new(self.table_id)));
        }
        let bettors_seeds: &[&[u8]] = &[b"bettors", &id, &[bettors_bump]];
        if bettors_account.data_len() == 0 {
            create_ephemeral_account(
                house, bettors_account, ephemeral_vault, magic_program, Bettors::SIZE as u32,
                &[house_seeds, bettors_seeds],
            )?;
            let mut data = bettors_account.try_borrow_mut_data()?;
            data[..Bettors::SIZE].copy_from_slice(bytemuck::bytes_of(&Bettors::new(self.table_id)));
        }
        if bettors_permission.data_len() == 0 {
            permission::create_ephemeral(
                permission_program, bettors_account, bettors_seeds, bettors_permission,
                house, house_seeds, ephemeral_vault, magic_program, bettors_members(), MEMBER_READ,
            )?;
        }

        let t = Table::load_mut(table_account)?;
        let b = Bettors::load_mut(bettors_account)?;
        let now = unix_timestamp()?;
        match t.phase() {
            Phase::Landed => {
                // The first bet since the last ball: a new round, and the task that closes it.
                t.round = t.round.checked_add(1).ok_or(ProgramError::ArithmeticOverflow)?;
                t.phase = Phase::Betting as u8;
                t.deadline = now + BETTING_SECS;
                t.bettors = 0;
                b.round = t.round;
                b.count = 0;
                round::schedule_tick(house, house_seeds, magic_context, magic_program, table_account.address(), bettors_account.address(), t.round)?;
            }
            Phase::Betting if now < t.deadline => {}
            _ => return Err(GameError::BettingClosed.into()),
        }
        if b.round != t.round {
            return Err(ProgramError::InvalidAccountData);
        }

        // A spin closed by the admin and bought again inside one round is listed once.
        let key = spin_account.address().to_bytes();
        if !b.listed().contains(&key) {
            let at = b.count as usize;
            if at >= MAX_BETTORS {
                return Err(GameError::TableFull.into());
            }
            b.spins[at] = key;
            b.count += 1;
        }
        t.bettors = b.count as u8;
        Ok(t.round)
    }
}

/// Who may read a table's bettors on the rollup besides the program: the vault, over whose settle
/// a bet lists its spin, and the casino floor, which places bets for its players.
pub fn bettors_members() -> Vec<Pubkey> {
    permission::ephemeral_members(&[PRIVATE_CASINO])
}

/// Who may read a spin on the rollup: the vault, called back over it, the player, and the casino
/// floor that plays on the player's behalf.
pub fn spin_members(human: &Pubkey) -> Vec<Pubkey> {
    permission::ephemeral_members(&[*human, PRIVATE_CASINO])
}
