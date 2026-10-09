use bytemuck::{Pod, Zeroable};
use casino_core::chain::*;

use crate::state::spin::NO_NUMBER;

pub const DISCRIMINATOR: u64 = 5;
pub const VERSION:       u64 = 1;

/// The bettors' list, private.
pub const BETTORS_DISCRIMINATOR: u64 = 6;
pub const BETTORS_VERSION:       u64 = 1;

/// The most players one round takes. Every one of their spins rides the round's VRF callback, so
/// this bounds the callback's accounts (four of the table's, then the spins: sixteen, as many as a
/// one-player blackjack deal) and its compute (a watched spin's publish is most of it). A bet past
/// it is refused before any money moves, and plays the next round.
pub const MAX_BETTORS: usize = 12;

/// The table shows this many of its last numbers, most recent first.
pub const HISTORY: usize = 32;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// No round open: the last ball is on show (none, while `round` is 0). The next bet opens one.
    Landed   = 0,
    /// The round is open until `deadline`: every bet at the table joins it.
    Betting  = 1,
    /// The betting has closed and the ball is in the air: the VRF has been asked, and is asked
    /// again at `deadline` if it has not answered. Bets are refused until it lands.
    Spinning = 2,
}

/// `["table", id]` — one wheel per table on the shelf, `id` being the table's index there: one
/// ball per round, and every bet placed at the table in that round is paid on it. Public and
/// ephemeral, made by the table's first bet and kept, the house sponsoring it. It holds what the
/// people standing round a real wheel see — the round, whether bets are open and until when, the
/// ball and the numbers before it — and never who bet: the round's spins are listed in
/// [`Bettors`], which is private.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy, PartialEq, Debug)]
pub struct Table {
    pub discriminator: u64,
    pub version:       u64,
    /// The table's index on the shelf, which is also its terms.
    pub id:            u64,
    /// The round open, or the last one landed; 0 before the first. Counts from 1.
    pub round:         u64,
    /// Unix seconds. Betting: when the window shuts. Spinning: when the oracle is asked again.
    /// Landed: 0.
    pub deadline:      i64,
    /// Unix seconds at which the last ball landed; 0 before the first.
    pub landed_at:     i64,
    /// A [`Phase`].
    pub phase:         u8,
    /// Where the last ball landed, `NO_NUMBER` before the first.
    pub number:        u8,
    /// Spins in the round open, or in the last one landed.
    pub bettors:       u8,
    /// How many of `history` are numbers.
    pub history_len:   u8,
    pub _pad:          [u8; 4],
    /// The randomness the last ball landed by: `roulette_engine::spin(seed) == number`.
    pub seed:          [u8; 32],
    /// The last numbers, most recent first: `history[0] == number` once a ball has landed.
    pub history:       [u8; HISTORY],
}

/// `["bettors", id]` — the spins in the table's round, which its VRF callback lands the ball on.
/// Private, with a permission naming the vault and the casino floor, since each spin's address is
/// derived from its player's wallet. Reset by the first bet of each round.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy, PartialEq, Debug)]
pub struct Bettors {
    pub discriminator: u64,
    pub version:       u64,
    pub id:            u64,
    /// The round these spins joined.
    pub round:         u64,
    pub count:         u64,
    pub spins:         [[u8; 32]; MAX_BETTORS],
}

// Wire format: clients read the table by offset.
const _: () = assert!(size_of::<Table>() == 120);
const _: () = assert!(core::mem::offset_of!(Table, round) == 24);
const _: () = assert!(core::mem::offset_of!(Table, deadline) == 32);
const _: () = assert!(core::mem::offset_of!(Table, phase) == 48);
const _: () = assert!(core::mem::offset_of!(Table, seed) == 56);
const _: () = assert!(core::mem::offset_of!(Table, history) == 88);
const _: () = assert!(size_of::<Bettors>() == 40 + 32 * MAX_BETTORS);

impl Table {
    pub const SIZE: usize = size_of::<Self>();

    pub fn seeds(id: u64) -> [u8; 8] {
        id.to_le_bytes()
    }

    /// A table just made: no round yet, no ball.
    pub fn new(id: u64) -> Self {
        Self { discriminator: DISCRIMINATOR, version: VERSION, id, number: NO_NUMBER, ..Self::zeroed() }
    }

    pub fn phase(&self) -> Phase {
        match self.phase {
            1 => Phase::Betting,
            2 => Phase::Spinning,
            _ => Phase::Landed,
        }
    }

    /// Lands the round's ball: the seed, the pocket, the number on top of the history.
    pub fn land(&mut self, seed: &[u8; 32], now: i64) -> u8 {
        let number = roulette_engine::spin(seed);
        self.seed = *seed;
        self.number = number;
        self.history.copy_within(..HISTORY - 1, 1);
        self.history[0] = number;
        self.history_len = (self.history_len as usize + 1).min(HISTORY) as u8;
        self.phase = Phase::Landed as u8;
        self.deadline = 0;
        self.landed_at = now;
        number
    }

    /// The table, if the account holds one of this program's.
    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        cast_mut(account, DISCRIMINATOR, VERSION)
    }
}

impl Bettors {
    pub const SIZE: usize = size_of::<Self>();

    pub fn new(id: u64) -> Self {
        Self { discriminator: BETTORS_DISCRIMINATOR, version: BETTORS_VERSION, id, ..Self::zeroed() }
    }

    /// The spins listed for the round, as keys.
    pub fn listed(&self) -> &[[u8; 32]] {
        &self.spins[..(self.count as usize).min(MAX_BETTORS)]
    }

    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        cast_mut(account, BETTORS_DISCRIMINATOR, BETTORS_VERSION)
    }

    /// A copy, for the tick, which only reads the list.
    pub fn read(account: &AccountInfo) -> Result<Self, ProgramError> {
        if !account.owned_by(&crate::ID) {
            return Err(ProgramError::IllegalOwner);
        }
        let data = account.try_borrow()?;
        let bytes = data.get(..Self::SIZE).ok_or(ProgramError::InvalidAccountData)?;
        let b = bytemuck::try_pod_read_unaligned::<Self>(bytes).map_err(|_| ProgramError::InvalidAccountData)?;
        if b.discriminator != BETTORS_DISCRIMINATOR || b.version != BETTORS_VERSION {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(b)
    }
}

/// The account's leading bytes as `T`, if this program owns it and it says it is one.
fn cast_mut<'a, T: Pod>(account: &AccountInfo, discriminator: u64, version: u64) -> Result<&'a mut T, ProgramError> {
    if !account.owned_by(&crate::ID) {
        return Err(ProgramError::IllegalOwner);
    }
    let mut data = account.try_borrow_mut_data()?;
    let bytes = data.get_mut(..size_of::<T>()).ok_or(ProgramError::InvalidAccountData)?;
    if bytes[..8] != discriminator.to_le_bytes() || bytes[8..16] != version.to_le_bytes() {
        return Err(ProgramError::InvalidAccountData);
    }
    bytemuck::try_from_bytes_mut::<T>(bytes)
        .map_err(|_| ProgramError::InvalidAccountData)
        .map(|r| unsafe { &mut *(r as *mut T) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_landed_ball_goes_on_top_of_the_history() {
        let mut t = Table::new(1);
        assert_eq!((t.number, t.history_len, t.round), (NO_NUMBER, 0, 0));
        let mut pockets = vec![];
        for i in 0..HISTORY as u8 + 3 {
            let n = t.land(&[i; 32], 100 + i as i64);
            pockets.insert(0, n);
            assert_eq!(n, roulette_engine::spin(&[i; 32]));
            assert_eq!((t.number, t.seed, t.phase(), t.landed_at), (n, [i; 32], Phase::Landed, 100 + i as i64));
        }
        assert_eq!(t.history_len as usize, HISTORY, "full, and no further");
        assert_eq!(t.history[..], pockets[..HISTORY]);
    }
}
