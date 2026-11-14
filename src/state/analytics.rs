use bytemuck::{Pod, Zeroable};
use casino_core::analytics::PayoutRow;
use casino_core::chain::*;
use casino_core::ids::SOL_MINT;
use casino_core::referral;

pub const DISCRIMINATOR: u64 = 4;
pub const VERSION:       u64 = 1;

/// Room for per-table counters and payout rows. Caps, not the live shelf: the shelf can grow
/// past these, and a spin or payout beyond them still moves the money — only the count is
/// dropped, because analytics must never be the reason a bet or a collect fails.
pub const TABLE_SLOTS: usize = 16;
pub const TOKEN_SLOTS: usize = 16;

// Every offset after the header is wire format: the CLI and the hosted watcher read them.
const _: () = assert!(size_of::<Analytics>() == 920);
const _: () = assert!(size_of::<Intake>() == 640);

/// `["analytics"]` — lifetime money counters. Written only by the settles and the house's own
/// payouts, so every number is settled money rather than a request that might still fail.
/// Delegated to the rollup alongside the house PDA, since that is where they run.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub struct Analytics {
    pub discriminator: u64,
    pub version:       u64,
    /// Gross stakes taken at SOL tables, in lamports. A token table's stakes are counted in
    /// [`Intake`] alone, never folded in here.
    pub lamports_in:     u64,
    pub spins_placed:    [u64; TABLE_SLOTS],
    pub spins_collected: [u64; TABLE_SLOTS],
    /// Lifetime payouts per mint; SOL is the all-zero mint.
    pub payouts:         [PayoutRow; TOKEN_SLOTS],
}

/// After the counters: lifetime stakes per mint, SOL's included, claimed row by row like the
/// payouts. After them, the referral counters (`casino_core::referral::Counters`).
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub struct Intake {
    pub stakes: [PayoutRow; TOKEN_SLOTS],
}

impl Analytics {
    pub const SIZE: usize = size_of::<Self>();

    /// Where the per-mint stakes end and the referral counters start.
    pub const WITH_INTAKE: usize = Self::SIZE + size_of::<Intake>();

    /// The size of the account: the counters, the per-mint stakes, the referral counters.
    pub const ACCOUNT_SIZE: usize = Self::WITH_INTAKE + referral::COUNTERS_SIZE;

    /// Marks a just-created account as the analytics.
    pub fn init(account: &AccountInfo) -> ProgramResult {
        let mut data = account.try_borrow_mut_data()?;
        data[..8].copy_from_slice(&DISCRIMINATOR.to_le_bytes());
        data[8..16].copy_from_slice(&VERSION.to_le_bytes());
        Ok(())
    }

    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        let mut data = account.try_borrow_mut_data()?;
        if data.len() < Self::ACCOUNT_SIZE { return Err(ProgramError::InvalidAccountData); }
        let s = bytemuck::try_from_bytes_mut::<Self>(&mut data[..Self::SIZE])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &mut *(r as *mut Self) })?;
        if s.discriminator != DISCRIMINATOR || s.version != VERSION { return Err(ProgramError::InvalidAccountData); }
        Ok(s)
    }

    fn intake_mut<'a>(account: &AccountInfo) -> Result<&'a mut Intake, ProgramError> {
        let mut data = account.try_borrow_mut_data()?;
        let bytes = data.get_mut(Self::SIZE..Self::WITH_INTAKE).ok_or(ProgramError::InvalidAccountData)?;
        bytemuck::try_from_bytes_mut::<Intake>(bytes)
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &mut *(r as *mut Intake) })
    }

    /// The referral counters.
    pub fn referrals<'a>(account: &AccountInfo) -> Option<&'a mut referral::Counters> {
        let mut data = account.try_borrow_mut_data().ok()?;
        let c = referral::counters(&mut data, Self::WITH_INTAKE)?;
        Some(unsafe { &mut *(c as *mut referral::Counters) })
    }

    /// The books for a layout going from `before` to `after` staked in `mint`: the intake moves by
    /// the difference, each mint counted as itself.
    pub fn book_stake(account: &AccountInfo, mint: &[u8; 32], before: u64, after: u64) -> ProgramResult {
        let (up, back) = (after.saturating_sub(before), before.saturating_sub(after));
        let a = Self::load_mut(account)?;
        if *mint == SOL_MINT {
            a.lamports_in = a.lamports_in.saturating_add(up).saturating_sub(back);
        }
        let intake = Self::intake_mut(account)?;
        if up > 0 {
            casino_core::analytics::record_payout(&mut intake.stakes, mint, up);
        }
        if let Some(row) = intake.stakes.iter_mut().find(|row| row.mint == *mint) {
            row.amount = row.amount.saturating_sub(back);
        }
        Ok(())
    }

    /// Counts a spin placed at `table_id`.
    pub fn count_placed(account: &AccountInfo, table_id: u64) -> ProgramResult {
        if let Some(slot) = Self::load_mut(account)?.spins_placed.get_mut(table_id as usize) {
            casino_core::analytics::count(slot);
        }
        Ok(())
    }

    /// Uncounts a spin taken off the felt at `table_id` whole.
    pub fn uncount_placed(account: &AccountInfo, table_id: u64) -> ProgramResult {
        if let Some(slot) = Self::load_mut(account)?.spins_placed.get_mut(table_id as usize) {
            *slot = slot.saturating_sub(1);
        }
        Ok(())
    }

    /// The books for a spin collected at `table_id`, paid `amount` of `mint` (nothing, on a loss).
    pub fn book_payout(account: &AccountInfo, table_id: u64, mint: &[u8; 32], amount: u64) -> ProgramResult {
        let a = Self::load_mut(account)?;
        if amount > 0 {
            casino_core::analytics::record_payout(&mut a.payouts, mint, amount);
        }
        if let Some(slot) = a.spins_collected.get_mut(table_id as usize) {
            casino_core::analytics::count(slot);
        }
        Ok(())
    }
}
