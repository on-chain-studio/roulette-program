use bytemuck::{Pod, Zeroable};
use casino_core::analytics::PayoutRow;
use casino_core::chain::*;

pub const DISCRIMINATOR: u64 = 4;
pub const VERSION:       u64 = 1;

/// Room for per-table counters and payout rows. Caps, not the live shelf: the shelf can grow
/// past these, and a spin or payout beyond them still moves the money — only the count is
/// dropped, because analytics must never be the reason a bet or a collect fails.
pub const TABLE_SLOTS: usize = 16;
pub const TOKEN_SLOTS: usize = 16;

/// `["analytics"]` — lifetime money counters. Written only by the settle callbacks, so every
/// number is settled money rather than a request that might still fail. Delegated to the rollup
/// alongside the house PDA, since that is where the callbacks run.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub struct Analytics {
    pub discriminator: u64,
    pub version:       u64,
    /// Gross stakes taken, in each table's own base units folded together — exact while the
    /// shelf is SOL-only, indicative once token tables exist (the per-mint rows stay exact).
    pub lamports_in:     u64,
    pub spins_placed:    [u64; TABLE_SLOTS],
    pub spins_collected: [u64; TABLE_SLOTS],
    /// Lifetime payouts per mint; SOL is the all-zero mint.
    pub payouts:         [PayoutRow; TOKEN_SLOTS],
}

impl Analytics {
    pub const SIZE: usize = size_of::<Self>();

    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        let mut data = account.try_borrow_mut_data()?;
        if data.len() < Self::SIZE { return Err(ProgramError::InvalidAccountData); }
        let s = bytemuck::try_from_bytes_mut::<Self>(&mut data[..Self::SIZE])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &mut *(r as *mut Self) })?;
        if s.version != 0 && s.version != VERSION { return Err(ProgramError::InvalidAccountData); }
        Ok(s)
    }
}
