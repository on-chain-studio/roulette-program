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

// Every offset after the header is wire format: the CLI and the hosted watcher read them.
const _: () = assert!(size_of::<Analytics>() == 920);
const _: () = assert!(size_of::<Intake>() == 640);

/// `["analytics"]` — lifetime money counters. Written only by the settle callbacks, so every
/// number is settled money rather than a request that might still fail. Delegated to the rollup
/// alongside the house PDA, since that is where the callbacks run.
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
/// payouts. Appended rather than inserted, so every offset a reader of the counters above knows
/// stays where it was. An account created before it has no room for it, and counts SOL alone in
/// `lamports_in` until `initialize` grows it on basenet (the README has the steps).
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub struct Intake {
    pub stakes: [PayoutRow; TOKEN_SLOTS],
}

impl Analytics {
    pub const SIZE: usize = size_of::<Self>();

    /// The size `initialize` creates the account at, and grows a short one to.
    pub const WITH_INTAKE: usize = Self::SIZE + size_of::<Intake>();

    /// The size once grown to hold the referral counters, which follow the intake.
    pub const REFERRALS_SIZE: usize = Self::WITH_INTAKE + casino_core::referral::COUNTERS_SIZE;

    /// The referral counters, or `None` on an account not grown to hold them yet.
    pub fn referrals<'a>(account: &AccountInfo) -> Option<&'a mut casino_core::referral::Counters> {
        let mut data = account.try_borrow_mut_data().ok()?;
        let c = casino_core::referral::counters(&mut data, Self::WITH_INTAKE)?;
        Some(unsafe { &mut *(c as *mut casino_core::referral::Counters) })
    }

    /// The per-mint stakes, or `None` on an account from before they existed.
    pub fn intake_mut<'a>(account: &AccountInfo) -> Result<Option<&'a mut Intake>, ProgramError> {
        let mut data = account.try_borrow_mut_data()?;
        let Some(bytes) = data.get_mut(Self::SIZE..Self::WITH_INTAKE) else { return Ok(None) };
        bytemuck::try_from_bytes_mut::<Intake>(bytes)
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| Some(unsafe { &mut *(r as *mut Intake) }))
    }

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
