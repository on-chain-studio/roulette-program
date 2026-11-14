use bytemuck::{Pod, Zeroable};
use casino_core::chain::*;
use casino_core::observe::{self, Observable};
use casino_core::referral::{self, Referral};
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
/// else can read a layout or a result. After the terms, last, comes the casino floor's
/// [`Observable`] trailer: `[Spin][terms][trailer]`.
///
/// The fields up to `generation` are the [`Head`]: no layout change may move them, because the
/// next bet reads them off whatever layout the account was left at. Everything after may change,
/// with `VERSION`; `resolve_bet` resizes a spin left at another size before it writes the new one.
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
    /// 1 while the at-once fire of the spin's payout task, scheduled to land when the ball has
    /// rolled, is still to come; 0 once it has (see `PaySpin`). A byte every spin wrote as zero.
    pub arming:        u8,
    pub _pad:          [u8; 1],
    /// The table's round this layout joined, whose ball it is paid on; 0 for a spin bought
    /// before tables had rounds, which draws its own ball (`RequestReveal`). Bytes every spin
    /// wrote as zero before, so an older spin reads as one of those. A round lasts fifteen
    /// seconds at the least: four billion of them outlast the program.
    pub round:         u32,
    /// The randomness the ball landed by, kept so anyone can re-derive the pocket.
    pub seed:          [u8; 32],
    pub bets:          [Bet; MAX_BETS],
}

/// The part of a spin every layout keeps in place: whose it is, where it stands, and how many bets
/// it has carried. Enough for the next bet to refuse a live spin and to carry the generation on,
/// whatever version the account was written at.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub struct Head {
    pub discriminator: u64,
    pub version:       u64,
    pub user:          [u8; 32],
    pub consenter:     [u8; 32],
    pub table_id:      u64,
    pub status:        u64,
    pub generation:    u64,
}

const _: () = assert!(size_of::<Bet>() == 16);
const _: () = assert!(size_of::<Spin>() == 408);
const _: () = assert!(size_of::<Head>() == 104);
// Every bet a layout may hold fits where the floor shows them.
const _: () = assert!(1 + MAX_BETS * observe::BET_SIZE <= 192);
// The head is the spin's own prefix, field for field.
const _: () = assert!(core::mem::offset_of!(Spin, user) == core::mem::offset_of!(Head, user));
const _: () = assert!(core::mem::offset_of!(Spin, status) == core::mem::offset_of!(Head, status));
const _: () = assert!(core::mem::offset_of!(Spin, generation) == core::mem::offset_of!(Head, generation));
const _: () = assert!(core::mem::offset_of!(Spin, stake) == size_of::<Head>());
const _: () = assert!(core::mem::offset_of!(Spin, round) == 116);

impl Spin {
    pub const SIZE: usize = size_of::<Self>();

    /// A spin with its terms printed after it: the size every spin is created at, and the size
    /// `resolve_bet` brings an account left at another layout back to.
    pub const WITH_TERMS: usize = Self::SIZE + size_of::<TableConfig>();

    /// Where the player's [`Referral`] section sits: right after the terms, before the floor's
    /// trailer, which stays the account's last bytes.
    pub const REFERRAL_AT: usize = Self::WITH_TERMS;

    /// `[Spin][terms][referral][trailer]`: the size every spin is created at now, and the size
    /// `resolve_bet` brings an account left at any other back to. A spin at `WITH_TERMS` is this
    /// layout from before the trailer: the same body and terms, with nothing after them.
    pub const OBSERVED_SIZE: usize = Self::WITH_TERMS + referral::SIZE + observe::SIZE;

    /// The layout from before referrals: the trailer straight after the terms. Its next bet grows
    /// it in place, its last ball carrying over.
    pub const PRE_REFERRAL_SIZE: usize = Self::WITH_TERMS + observe::SIZE;

    /// The same body and terms with the trailer's first layout after them (`OBSERVE1`, 136
    /// bytes), which no floor ever read: a spin left at it is resized like one from before the
    /// trailer, and its last ball carries over the same way.
    pub const FIRST_OBSERVED_SIZE: usize = Self::WITH_TERMS + 136;

    pub fn wagers(&self) -> impl Iterator<Item = Wager> + '_ {
        self.bets[..(self.count as usize).min(MAX_BETS)].iter().map(Bet::wager)
    }

    /// The head of whatever spin the account holds, at any version. Nothing is checked but its
    /// size: the caller judges the discriminator, the owner and the status.
    pub fn head(account: &AccountInfo) -> Result<Head, ProgramError> {
        let data = account.try_borrow()?;
        let bytes = data.get(..size_of::<Head>()).ok_or(ProgramError::InvalidAccountData)?;
        bytemuck::try_pod_read_unaligned::<Head>(bytes).map_err(|_| ProgramError::InvalidAccountData)
    }

    /// Read-only, for the paths that must not write — `request_collect` reads a spin it is
    /// deliberately forbidden to mark, since asking for a payout is permissionless.
    pub fn load<'a>(account: &AccountInfo) -> Result<&'a Self, ProgramError> {
        let data = account.try_borrow()?;
        if data.len() < Self::SIZE { return Err(ProgramError::InvalidAccountData); }
        let s = bytemuck::try_from_bytes::<Self>(&data[..Self::SIZE])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &*(r as *const Self) })?;
        if s.discriminator != DISCRIMINATOR || s.version != VERSION { return Err(ProgramError::InvalidAccountData); }
        Ok(s)
    }

    /// For the writers that move a live spin along — the reveal, its callback, the collect. As
    /// strict as `load`: a spin that is not one, or not at this layout, is never written.
    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        let s = Self::overwrite(account)?;
        if s.discriminator != DISCRIMINATOR || s.version != VERSION { return Err(ProgramError::InvalidAccountData); }
        Ok(s)
    }

    /// The account as a spin, whatever it holds: for `resolve_bet` alone, which writes every field
    /// of a just-created or just-collected spin before anything reads it.
    pub fn overwrite<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        let mut data = account.try_borrow_mut_data()?;
        if data.len() < Self::SIZE { return Err(ProgramError::InvalidAccountData); }
        bytemuck::try_from_bytes_mut::<Self>(&mut data[..Self::SIZE])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &mut *(r as *mut Self) })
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

    /// What the floor shows of a ball: the seed it landed by, then the pocket (`NO_NUMBER` for
    /// none yet).
    pub fn shown(seed: &[u8; 32], number: u8) -> [u8; 64] {
        let mut result = [0; 64];
        result[..32].copy_from_slice(seed);
        result[32] = number;
        result
    }

    /// Where the chips sit, as the floor shows them: the number of bets, then each in the order
    /// it was placed as its kind, `a`, `b` and its amount (little-endian), `observe::BET_SIZE`
    /// bytes apiece.
    pub fn placed(&self) -> [u8; 192] {
        let mut bet = [0; 192];
        let mut at = 1;
        for w in self.wagers() {
            bet[at..at + 3].copy_from_slice(&[w.kind, w.a, w.b]);
            bet[at + 3..at + observe::BET_SIZE].copy_from_slice(&w.amount.to_le_bytes());
            bet[0] += 1;
            at += observe::BET_SIZE;
        }
        bet
    }

    /// The floor's view of this spin, on a spin that has one: a spin last bet on before the
    /// trailer existed gets it with its next bet, and until then there is nothing to show.
    pub fn observable(account: &AccountInfo) -> Option<Observable> {
        if !Self::is_observed(account) { return None; }
        Observable::read_account(account)
    }

    /// Moves the trailer to `status` with what the spin `paid`, keeping its observer, its stake,
    /// its bets and its last result. Nothing to do on a spin without one.
    pub fn observe(account: &AccountInfo, status: u8, paid: u64) -> ProgramResult {
        match Self::observable(account) {
            Some(trailer) => Observable { status, paid, ..trailer }.write(account),
            None => Ok(()),
        }
    }

    /// The player's referral section, on a spin at the current size.
    pub fn referral(account: &AccountInfo) -> Option<Referral> {
        if account.data_len() != Self::OBSERVED_SIZE { return None; }
        Referral::read(&account.try_borrow().ok()?, Self::REFERRAL_AT)
    }

    pub fn write_referral(account: &AccountInfo, section: &Referral) -> ProgramResult {
        if account.data_len() != Self::OBSERVED_SIZE { return Err(ProgramError::InvalidAccountData); }
        section.write(&mut account.try_borrow_mut_data()?, Self::REFERRAL_AT)
    }

    /// Whether the account holds a body, terms and a trailer: the current layout or the one from
    /// before referrals, whose bet in play is still a bet.
    pub fn is_observed(account: &AccountInfo) -> bool {
        matches!(account.data_len(), Self::OBSERVED_SIZE | Self::PRE_REFERRAL_SIZE)
    }

    /// The version of the layout `SetLayout` last wrote for this bet's round: the copy of the
    /// terms' unused `_pad`, which the shelf writes as zero — so a new bet starts at 0.
    pub fn layout_version(account: &AccountInfo) -> Result<u32, ProgramError> {
        Ok(Self::terms(account)?._pad)
    }

    pub fn set_layout_version(account: &AccountInfo, version: u32) -> ProgramResult {
        if account.data_len() < Self::WITH_TERMS {
            return Err(ProgramError::AccountDataTooSmall);
        }
        let mut data = account.try_borrow_mut_data()?;
        let at = Self::SIZE + core::mem::offset_of!(TableConfig, _pad);
        data[at..at + 4].copy_from_slice(&version.to_le_bytes());
        Ok(())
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
