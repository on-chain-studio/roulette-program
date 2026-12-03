use bytemuck::{Pod, Zeroable};
use casino_core::chain::*;
use casino_core::marker;
use casino_core::observe::{self, Observable};
use casino_core::play::{Play, Quested, Referred};
use casino_core::quests::{self, Quests};
use casino_core::referral::{self, Referral};
use roulette_engine::{Wager, MAX_BETS};

use crate::constants::PRIVATE_CASINO;
use crate::error::GameError;
use crate::state::analytics::Analytics;
use crate::state::config::TableConfig;
use crate::utils::layout::PlaceBet;
use crate::Roulette;

pub const DISCRIMINATOR: u64 = 3;
/// The layout's number: every change to what a spin account holds raises it.
pub const VERSION:       u64 = 2;

/// `number` before the first ball of an account has landed.
pub const NO_NUMBER: u8 = u8::MAX;

#[repr(u64)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SpinStatus {
    /// Paid, in a table's round, waiting for its ball.
    Bought    = 0,
    /// The ball has landed on `number`; the layout is owed what it returns there.
    Rolled    = 2,
    /// Paid out, or taken off the felt. The account stays, with its last result on it, until the
    /// next bet reuses it.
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

impl From<&PlaceBet> for Bet {
    fn from(bet: &PlaceBet) -> Self {
        Self { amount: bet.amount, kind: bet.kind, a: bet.a, b: bet.b, _pad: [0; 5] }
    }
}

/// `["spin", user]` — the player's spin, reused from one bet to the next so its rent is paid once.
///
/// The account is `[Spin][terms][referral][quests][markers][trailer]`: the spin, the terms of the
/// round it rides (the table's copy, so a re-tuned table cannot rewrite a bet someone already
/// owns), the player's [`Referral`] and [`Quests`] sections, the markers of what the house has
/// scheduled for this spin, and last the casino floor's [`Observable`] trailer. Private on the
/// rollup: its permission names the player, so nobody else can read a layout or a result.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub struct Spin {
    pub discriminator: u64,
    pub version:       u64,
    pub user:          [u8; 32],
    /// The key that last proved it may act for this user: the one that signed the round's bet
    /// or layout. It stays good for that round (`casino_core::guard::acts_for`).
    pub consenter:     [u8; 32],
    pub table_id:      u64,
    pub status:        u64,
    /// Counts the bets this account has carried: one per round bet in, whatever chips join it.
    pub generation:    u64,
    /// Everything the layout stakes.
    pub stake:         u64,
    /// Where the ball landed, once `Rolled`; the previous result, or `NO_NUMBER`, before.
    pub number:        u8,
    /// Bets in the layout. Only this many of `bets` are meaningful.
    pub count:         u8,
    pub _pad:          [u8; 2],
    /// The table's round this layout joined, whose ball it is paid on. A round lasts thirty
    /// seconds: four billion of them outlast the program.
    pub round:         u32,
    /// The randomness the ball landed by, kept so anyone can re-derive the pocket.
    pub seed:          [u8; 32],
    pub bets:          [Bet; MAX_BETS],
}

const _: () = assert!(size_of::<Bet>() == 16);
const _: () = assert!(size_of::<Spin>() == 408);
// Every bet a layout may hold fits where the floor shows them.
const _: () = assert!(1 + MAX_BETS * observe::BET_SIZE <= 192);
// Wire format: clients read the spin by offset.
const _: () = assert!(core::mem::offset_of!(Spin, stake) == 104);
const _: () = assert!(core::mem::offset_of!(Spin, round) == 116);

impl Spin {
    pub const SIZE: usize = size_of::<Self>();

    /// Where the terms end.
    pub const WITH_TERMS: usize = Self::SIZE + size_of::<TableConfig>();

    /// Where the player's [`Referral`] section sits: after the terms.
    pub const REFERRAL_AT: usize = Self::WITH_TERMS;

    /// Where the player's [`Quests`] section sits: after the referral section, before the floor's
    /// trailer, which is the account's last bytes.
    pub const QUESTS_AT: usize = Self::REFERRAL_AT + referral::SIZE;

    /// Where the markers sit, one slot per step the house schedules for a spin: its payout, the
    /// link of its player to a referrer and the credit of a stake's cut, with the amount still
    /// pending beside it (`referral::CREDIT_SLOT`).
    pub const MARKERS_AT: usize = Self::QUESTS_AT + quests::SIZE;
    pub const PAY_MARK: usize = Self::MARKERS_AT;

    /// The size of every spin account.
    pub const ACCOUNT_SIZE: usize = <Self as Referred>::CREDIT_MARK + referral::CREDIT_SLOT + observe::SIZE;

    pub fn wagers(&self) -> impl Iterator<Item = Wager> + '_ {
        self.bets[..(self.count as usize).min(MAX_BETS)].iter().map(Bet::wager)
    }

    /// The layout, as the wire carries one.
    pub fn layout(&self) -> Vec<PlaceBet> {
        self.wagers().map(PlaceBet::from).collect()
    }

    /// Writes `layout` as the spin's bets, staking `stake`. Empty: nothing on the felt.
    pub fn lay(&mut self, layout: &[PlaceBet], stake: u64) {
        self.stake = stake;
        self.count = layout.len().min(MAX_BETS) as u8;
        self.bets = [Bet::zeroed(); MAX_BETS];
        for (slot, bet) in self.bets.iter_mut().zip(layout) {
            *slot = bet.into();
        }
    }

    /// The spin at `account`: this program's, at the one size a spin has, and written as one.
    pub fn load<'a>(account: &AccountInfo) -> Result<&'a Self, ProgramError> {
        Self::sized(account)?;
        let data = account.try_borrow()?;
        let s = bytemuck::try_from_bytes::<Self>(&data[..Self::SIZE])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &*(r as *const Self) })?;
        s.written()?;
        Ok(s)
    }

    /// As [`Spin::load`], to write.
    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        let s = Self::overwrite(account)?;
        s.written()?;
        Ok(s)
    }

    /// The version written on the account, whatever layout wrote it.
    pub fn version(account: &AccountInfo) -> Option<u64> {
        let data = account.try_borrow().ok()?;
        Some(u64::from_le_bytes(data.get(8..16)?.try_into().ok()?))
    }

    /// Writes the account as `user`'s spin with nothing on it: no bet, no result, unlinked.
    pub fn renew(account: &AccountInfo, user: &Pubkey) -> ProgramResult {
        account.try_borrow_mut_data()?.fill(0);
        {
            let s = Self::overwrite(account)?;
            s.discriminator = DISCRIMINATOR;
            s.version = VERSION;
            s.user = user.to_bytes();
            s.status = SpinStatus::Collected as u64;
            s.number = NO_NUMBER;
        }
        Self::write_referral(account, &Referral::unlinked())
    }

    /// The account as a spin, whatever it holds: for the settle that writes every field of a spin
    /// just created.
    pub fn overwrite<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        Self::sized(account)?;
        let mut data = account.try_borrow_mut_data()?;
        bytemuck::try_from_bytes_mut::<Self>(&mut data[..Self::SIZE])
            .map_err(|_| ProgramError::InvalidAccountData)
            .map(|r| unsafe { &mut *(r as *mut Self) })
    }

    fn sized(account: &AccountInfo) -> ProgramResult {
        if !account.owned_by(&crate::ID) {
            return Err(ProgramError::IllegalOwner);
        }
        if account.data_len() != Self::ACCOUNT_SIZE {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(())
    }

    fn written(&self) -> ProgramResult {
        if self.discriminator != DISCRIMINATOR || self.version != VERSION {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(())
    }

    /// The terms of the round this spin rides.
    pub fn terms(account: &AccountInfo) -> Result<TableConfig, ProgramError> {
        Self::sized(account)?;
        Ok(bytemuck::pod_read_unaligned(&account.try_borrow()?[Self::SIZE..Self::WITH_TERMS]))
    }

    pub fn write_terms(account: &AccountInfo, terms: &TableConfig) -> ProgramResult {
        Self::sized(account)?;
        account.try_borrow_mut_data()?[Self::SIZE..Self::WITH_TERMS].copy_from_slice(bytemuck::bytes_of(terms));
        Ok(())
    }

    /// The version of the layout `SetLayout` last wrote for this bet's round. It lives in the
    /// spin's copy of the terms, in their `_pad`, which the shelf writes as zero — so a new bet
    /// starts at 0.
    pub fn layout_version(account: &AccountInfo) -> Result<u32, ProgramError> {
        Ok(Self::terms(account)?._pad)
    }

    pub fn set_layout_version(account: &AccountInfo, version: u32) -> ProgramResult {
        Self::sized(account)?;
        let at = Self::SIZE + core::mem::offset_of!(TableConfig, _pad);
        account.try_borrow_mut_data()?[at..at + 4].copy_from_slice(&version.to_le_bytes());
        Ok(())
    }

    /// The floor's view of this spin.
    pub fn observable(account: &AccountInfo) -> Option<Observable> {
        Self::sized(account).ok()?;
        Observable::read_account(account)
    }

    /// Moves the trailer to `status` with what the spin `paid`, keeping its observer, its stake,
    /// its bets and its last result.
    pub fn observe(account: &AccountInfo, status: u8, paid: u64) -> ProgramResult {
        match Self::observable(account) {
            Some(trailer) => Observable { status, paid, ..trailer }.write(account),
            None => Ok(()),
        }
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
}

impl Play for Spin {
    type Game = Roulette;
    const SEED: &'static [u8] = b"spin";

    /// The player, and the casino floor that plays on the player's behalf.
    fn members(human: &Pubkey) -> Vec<Pubkey> {
        casino_core::permission::ephemeral_members(&[*human, PRIVATE_CASINO])
    }

    fn owner(account: &AccountInfo) -> Result<[u8; 32], ProgramError> {
        Ok(Self::load(account)?.user)
    }
}

impl Quested for Spin {
    const NOT_PLAYED: u32 = GameError::NotPlayed as u32;

    /// Nothing played, on a spin just created.
    fn quests(account: &AccountInfo) -> Option<Quests> {
        Self::sized(account).ok()?;
        Quests::read(&account.try_borrow().ok()?, Self::QUESTS_AT)
    }
}

impl Referred for Spin {
    const LINK_MARK: usize = Self::PAY_MARK + marker::SIZE;
    const CREDIT_MARK: usize = Self::LINK_MARK + marker::SIZE;
    const LINK: u64 = crate::RouletteInstruction::LINK_REFERRAL;
    const CREDIT: u64 = crate::RouletteInstruction::CREDIT_REFERRAL;
    const PAY: u64 = crate::RouletteInstruction::PAY_REFERRAL;

    /// A spin has one size, so every spin is at the current layout.
    fn current(account: &AccountInfo) -> bool {
        Self::load(account).is_ok()
    }

    fn exists(account: &AccountInfo) -> bool {
        Self::current(account)
    }

    fn referral(account: &AccountInfo) -> Option<Referral> {
        Self::sized(account).ok()?;
        Referral::read(&account.try_borrow().ok()?, Self::REFERRAL_AT)
    }

    fn write_referral(account: &AccountInfo, section: &Referral) -> ProgramResult {
        Self::sized(account)?;
        section.write(&mut account.try_borrow_mut_data()?, Self::REFERRAL_AT)
    }

    fn counters<'a>(analytics: &AccountInfo) -> Option<&'a mut referral::Counters> {
        Analytics::referrals(analytics)
    }
}
