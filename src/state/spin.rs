use bytemuck::{Pod, Zeroable};
use casino_core::chain::*;
use roulette_engine::{Wager, MAX_BETS};

use crate::state::config::TableConfig;

pub const DISCRIMINATOR: u64 = 3;
pub const VERSION:       u64 = 1;

/// `number` before the first ball of an account has landed.
pub const NO_NUMBER: u8 = u8::MAX;

#[repr(u64)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SpinStatus {
    /// Paid, and waiting for the ball to be asked for.
    Bought    = 0,
    /// The VRF has been asked. A dropped callback is re-fired from here.
    Requested = 1,
    /// The ball has landed on `number`; the layout is owed what it returns there.
    Rolled    = 2,
    /// Paid out. The account stays, with this result on it, until the next bet reuses it.
    Collected = 3,
}

/// One bet as a spin stores it: the engine's `Wager`, padded to a word.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy, PartialEq, Debug)]
pub struct Bet {
    pub amount: u64,
    pub kind:   u8,
    pub a:      u8,
    pub b:      u8,
    pub _pad:   [u8; 5],
}

impl Bet {
    pub fn wager(&self) -> Wager {
        Wager { kind: self.kind, a: self.a, b: self.b, amount: self.amount }
    }
}

/// `["spin", user]` — the player's spin, reused from one bet to the next so its rent is paid once.
///
/// Carries its own `terms`, copied from the shelf at purchase, so a re-tuned table cannot rewrite
/// a bet someone already owns. Private on the rollup: its permission names the player, so nobody
/// else can read a layout or a result.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub struct Spin {
    pub discriminator: u64,
    pub version:       u64,
    pub user:          [u8; 32],
    /// The session key that consented to the buying receipt.
    pub consenter:     [u8; 32],
    pub table_id:      u64,
    pub status:        u64,
    /// Counts the bets this account has carried. Rides the VRF request and its callback, so an
    /// answer meant for an earlier bet can never land on this one.
    pub generation:    u64,
    /// Everything the layout stakes.
    pub stake:         u64,
    /// Where the ball landed, once `Rolled`; the previous result, or `NO_NUMBER`, before.
    pub number:        u8,
    /// Bets in the layout. Only this many of `bets` are meaningful.
    pub count:         u8,
    pub _pad:          [u8; 6],
    /// The randomness the ball landed by, kept so anyone can re-derive the pocket.
    pub seed:          [u8; 32],
    pub bets:          [Bet; MAX_BETS],
}

const _: () = assert!(size_of::<Bet>() == 16);
const _: () = assert!(size_of::<Spin>() == 408);

impl Spin {
    pub const SIZE: usize = size_of::<Self>();

    /// A spin with its terms printed after it.
    pub const WITH_TERMS: usize = Self::SIZE + size_of::<TableConfig>();

    pub fn wagers(&self) -> impl Iterator<Item = Wager> + '_ {
        self.bets[..(self.count as usize).min(MAX_BETS)].iter().map(Bet::wager)
    }

    /// Read-only, for the paths that must not write — `request_collect` reads a spin it is
    /// deliberately forbidden to mark, since asking for a payout is permissionless.
    pub fn load<'a>(account: &AccountInfo) -> Result<&'a Self, ProgramError> {
        let data = account.try_borrow()?;
        if data.len() < Self::SIZE { return Err(ProgramError::InvalidAccountData); }
        let s = bytemuck::try_from_bytes::<Self>(&data[..Self::SIZE])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &*(r as *const Self) })?;
        if s.version != VERSION { return Err(ProgramError::InvalidAccountData); }
        Ok(s)
    }

    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        let mut data = account.try_borrow_mut_data()?;
        if data.len() < Self::SIZE { return Err(ProgramError::InvalidAccountData); }
        let s = bytemuck::try_from_bytes_mut::<Self>(&mut data[..Self::SIZE])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &mut *(r as *mut Self) })?;
        // 0 is a just-created account the settle callback is about to initialise. Every other
        // writer is gated on a status a zeroed spin cannot have. Reads use `load`, which is strict.
        if s.version != 0 && s.version != VERSION { return Err(ProgramError::InvalidAccountData); }
        Ok(s)
    }

    /// The terms this spin was bought under.
    pub fn terms<'a>(account: &AccountInfo) -> Result<&'a TableConfig, ProgramError> {
        if account.data_len() < Self::WITH_TERMS {
            return Err(ProgramError::AccountDataTooSmall);
        }
        let data = account.try_borrow()?;
        bytemuck::try_from_bytes::<TableConfig>(&data[Self::SIZE..Self::WITH_TERMS])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &*(r as *const TableConfig) })
    }

    pub fn write_terms(account: &AccountInfo, terms: &TableConfig) -> ProgramResult {
        if account.data_len() < Self::WITH_TERMS {
            return Err(ProgramError::AccountDataTooSmall);
        }
        let mut data = account.try_borrow_mut_data()?;
        data[Self::SIZE..Self::WITH_TERMS].copy_from_slice(bytemuck::bytes_of(terms));
        Ok(())
    }
}
