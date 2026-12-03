use bytemuck::{Pod, Zeroable};
use casino_core::chain::*;
use casino_core::pda;

use crate::constants::{RESULT_SECS, SEATED_IDLE_SECS, SPIN_SECS};
use crate::error::GameError;
use crate::state::config::TableConfig;
use crate::state::spin::NO_NUMBER;

pub const DISCRIMINATOR: u64 = 5;
pub const VERSION:       u64 = 1;

/// The bettors' list, private.
pub const BETTORS_DISCRIMINATOR: u64 = 6;
/// The list's layout number: 2 since it ends with the round's tick marker. A list that says
/// `markers::UNVERSIONED_LIST` is from before that was kept (`markers::migrate_list`).
pub const BETTORS_VERSION:       u64 = 2;
/// Who is seated at the table, private.
pub const SEATED_DISCRIMINATOR: u64 = 7;
pub const SEATED_VERSION:       u64 = 1;
/// The most players seated at one table.
pub const MAX_SEATED: usize = 6;
/// The room a seated list has. More than [`MAX_SEATED`]: the list was laid out for eight, and
/// keeps its size, so nothing about the account changes with the limit.
pub const SEATS: usize = 8;

/// The most players one round takes. Every one of their spins rides the round's VRF callback, so
/// this bounds the callback's accounts (four of the table's, then the spins) and its compute (each
/// spin is priced and has its payout scheduled there). A bet past it is refused before any money
/// moves, and plays the next round.
pub const MAX_BETTORS: usize = 6;
/// The room a bettors' list has. More than [`MAX_BETTORS`]: the list was laid out for twelve, and
/// keeps its size, so nothing about the account changes with the limit.
pub const BETTOR_SLOTS: usize = 12;

/// The table shows this many of its last numbers, most recent first.
pub const HISTORY: usize = 32;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// No round open: the last ball is on show (none, while `round` is 0). While anyone is seated,
    /// the next round opens at `deadline`; once nobody is, the wheel stops (`deadline` 0) and the
    /// next player to sit or bet starts it again.
    Landed   = 0,
    /// The round is open until `deadline`: every bet at the table joins it.
    Betting  = 1,
    /// The betting has closed and the ball is in the air: the VRF has been asked, once, and the
    /// round waits for its answer. Bets are refused until it lands.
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
    /// Unix seconds. Betting: when the window shuts. Spinning: 0, the round waits for the oracle.
    /// Landed: when the next round opens, or 0 once the wheel has stopped.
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
    /// Unix seconds at which the betting of the round on show shut, so the ball is drawn rolling
    /// from then; 0 before the first. Four bytes, which hold a unix time until 2106.
    pub closed_at:     u32,
    /// The randomness the last ball landed by: `roulette_engine::spin(seed) == number`.
    pub seed:          [u8; 32],
    /// The last numbers, most recent first: `history[0] == number` once a ball has landed.
    pub history:       [u8; HISTORY],
}

/// The terms a table's round is played under, kept after the [`Table`]: the round's first bet
/// copies the shelf's terms here, and every bet in that round is priced and stamped by this copy.
/// A table re-tuned on the shelf mid-round so changes nothing about a bet already down — its
/// chip, limits and mint hold until the round lands; the next round takes the new terms.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy, PartialEq, Debug)]
pub struct RoundTerms {
    /// The round these terms are for; 0 before the table's first copy.
    pub round: u64,
    pub terms: TableConfig,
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
    pub count:         u32,
    pub _pad:          u32,
    pub spins:         [[u8; 32]; BETTOR_SLOTS],
    /// The marker of the `Tick` the house has scheduled for the round, cleared as that tick acts.
    /// Last, so a list from before it is grown to it in place (`markers::migrate_list`).
    pub mark:          [u8; 32],
}

// Wire format: clients read the table by offset.
const _: () = assert!(size_of::<Table>() == 120);
const _: () = assert!(core::mem::offset_of!(Table, round) == 24);
const _: () = assert!(core::mem::offset_of!(Table, deadline) == 32);
const _: () = assert!(core::mem::offset_of!(Table, phase) == 48);
const _: () = assert!(core::mem::offset_of!(Table, closed_at) == 52);
const _: () = assert!(core::mem::offset_of!(Table, seed) == 56);
const _: () = assert!(core::mem::offset_of!(Table, history) == 88);
const _: () = assert!(size_of::<Bettors>() == 40 + 32 * BETTOR_SLOTS + 32);
const _: () = assert!(size_of::<RoundTerms>() == 80);

impl Table {
    pub const SIZE: usize = size_of::<Self>();
    /// The table and its round's terms after it: the size a table is made at, and grown to in
    /// place if it is ever found shorter (`round::make_wheel`).
    pub const WITH_TERMS: usize = Self::SIZE + size_of::<RoundTerms>();

    /// The round's terms, on a table that has room for them.
    pub fn round_terms(account: &AccountInfo) -> Result<Option<RoundTerms>, ProgramError> {
        if !account.owned_by(&crate::ID) {
            return Err(ProgramError::IllegalOwner);
        }
        if account.data_len() < Self::WITH_TERMS {
            return Ok(None);
        }
        let data = account.try_borrow()?;
        Ok(Some(bytemuck::pod_read_unaligned(&data[Self::SIZE..Self::WITH_TERMS])))
    }

    pub fn write_round_terms(account: &AccountInfo, terms: &RoundTerms) -> ProgramResult {
        if account.data_len() < Self::WITH_TERMS {
            return Err(ProgramError::InvalidAccountData);
        }
        account.try_borrow_mut_data()?[Self::SIZE..Self::WITH_TERMS].copy_from_slice(bytemuck::bytes_of(terms));
        Ok(())
    }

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
        // The next round, if anyone is still seated: once the ball has rolled its time from the
        // betting's close and been on show its own, and never before it has been on show.
        self.deadline = (self.closed_at as i64 + SPIN_SECS + RESULT_SECS).max(now + RESULT_SECS);
        self.landed_at = now;
        number
    }

    /// Whether the wheel stands still, so a player sitting down or a bet starts a round at once:
    /// it has stopped, or the round it was to open next is overdue (its task ran out).
    pub fn stopped(&self, now: i64) -> bool {
        self.phase() == Phase::Landed && (self.deadline == 0 || now >= self.deadline)
    }

    /// Opens the next round, `BETTING_SECS` long, with an empty list of bettors.
    pub fn open(&mut self, bettors: &mut Bettors, now: i64) -> Result<u64, ProgramError> {
        self.round = self.round.checked_add(1).ok_or(ProgramError::ArithmeticOverflow)?;
        self.phase = Phase::Betting as u8;
        self.deadline = now + crate::constants::BETTING_SECS;
        self.bettors = 0;
        bettors.round = self.round;
        bettors.count = 0;
        Ok(self.round)
    }

    /// Shuts the betting at `now` and puts the ball in the air, to wait for the oracle.
    pub fn close(&mut self, now: i64) {
        self.phase = Phase::Spinning as u8;
        self.closed_at = u32::try_from(now).unwrap_or(u32::MAX);
        self.deadline = 0;
    }

    /// The table, if the account holds one of this program's.
    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        cast_mut(account, DISCRIMINATOR, VERSION)
    }

    /// A copy, for an instruction that only reads the table.
    pub fn read(account: &AccountInfo) -> Result<Self, ProgramError> {
        read(account, DISCRIMINATOR, VERSION)
    }
}

impl Bettors {
    pub const SIZE: usize = size_of::<Self>();

    pub fn new(id: u64) -> Self {
        Self { discriminator: BETTORS_DISCRIMINATOR, version: BETTORS_VERSION, id, ..Self::zeroed() }
    }

    /// The spins listed for the round, as keys.
    pub fn listed(&self) -> &[[u8; 32]] {
        &self.spins[..(self.count as usize).min(BETTOR_SLOTS)]
    }

    /// Lists `spin` for the round, once. Refused when the round has all the players one ball is
    /// thrown for.
    pub fn list(&mut self, spin: &Pubkey) -> ProgramResult {
        let key = spin.to_bytes();
        if self.listed().contains(&key) {
            return Ok(());
        }
        let at = self.count as usize;
        if at >= MAX_BETTORS {
            return Err(GameError::TableFull.into());
        }
        self.spins[at] = key;
        self.count += 1;
        Ok(())
    }

    /// Takes `spin` off the round's list, if it is on it, keeping the rest in order.
    pub fn unlist(&mut self, spin: &Pubkey) {
        let key = spin.to_bytes();
        let len = self.listed().len();
        if let Some(at) = self.listed().iter().position(|k| *k == key) {
            self.spins.copy_within(at + 1..len, at);
            self.spins[len - 1] = [0; 32];
            self.count -= 1;
        }
    }

    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        cast_mut(account, BETTORS_DISCRIMINATOR, BETTORS_VERSION)
            .or_else(|_| cast_mut(account, BETTORS_DISCRIMINATOR, crate::migrations::markers::UNVERSIONED_LIST))
    }
}

/// `["seated", id]` — who is at the table, private like the bettors' list since each key is a
/// player's. The wheel rolls while anyone is listed: `JoinTable` lists a player, or refreshes
/// them, and so does a bet whose settle names the list; `LeaveTable` takes them off, and a player
/// who has done none of these for [`SEATED_IDLE_SECS`] is not counted. Made by the table's first
/// `JoinTable`, and kept.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy, PartialEq, Debug)]
pub struct Seated {
    pub discriminator: u64,
    pub version:       u64,
    pub id:            u64,
    pub count:         u64,
    /// The wallets that joined. Never a session key: whoever signs `JoinTable` is checked against
    /// the wallet's session store, and the wallet is what is listed.
    pub players:       [[u8; 32]; SEATS],
    /// Unix seconds each last joined or refreshed.
    pub seen:          [i64; SEATS],
}

const _: () = assert!(size_of::<Seated>() == 32 + 40 * SEATS);

impl Seated {
    pub const SIZE: usize = size_of::<Self>();

    pub fn new(id: u64) -> Self {
        Self { discriminator: SEATED_DISCRIMINATOR, version: SEATED_VERSION, id, ..Self::zeroed() }
    }

    pub fn load_mut<'a>(account: &AccountInfo) -> Result<&'a mut Self, ProgramError> {
        cast_mut(account, SEATED_DISCRIMINATOR, SEATED_VERSION)
    }

    /// A copy, for the tick, which only reads who is seated.
    pub fn read(account: &AccountInfo) -> Result<Self, ProgramError> {
        read(account, SEATED_DISCRIMINATOR, SEATED_VERSION)
    }

    /// Table `table_id`'s list at `account`, to write; nothing for a table nobody has sat at,
    /// which has none yet.
    pub fn at<'a>(account: &AccountInfo, table_id: u64) -> Result<Option<&'a mut Self>, ProgramError> {
        pda::validate(&crate::ID, account, &[b"seated", &Table::seeds(table_id)])?;
        if account.data_len() == 0 {
            return Ok(None);
        }
        Self::load_mut(account).map(Some)
    }

    fn len(&self) -> usize {
        (self.count as usize).min(SEATS)
    }

    /// Drops everyone who has not joined again for [`SEATED_IDLE_SECS`], keeping the rest in order.
    pub fn prune(&mut self, now: i64) {
        let mut kept = 0;
        for i in 0..self.len() {
            if now - self.seen[i] < SEATED_IDLE_SECS {
                self.players[kept] = self.players[i];
                self.seen[kept] = self.seen[i];
                kept += 1;
            }
        }
        for i in kept..SEATS {
            self.players[i] = [0; 32];
            self.seen[i] = 0;
        }
        self.count = kept as u64;
    }

    /// Seats `player`, or refreshes them if they are seated already. Refused when the table is
    /// full of players who have not gone idle.
    pub fn sit(&mut self, player: &[u8; 32], now: i64) -> Result<(), ProgramError> {
        self.prune(now);
        let len = self.len();
        if let Some(i) = self.players[..len].iter().position(|p| p == player) {
            self.seen[i] = now;
            return Ok(());
        }
        if len >= MAX_SEATED {
            return Err(GameError::TableFull.into());
        }
        self.players[len] = *player;
        self.seen[len] = now;
        self.count += 1;
        Ok(())
    }

    /// Refreshes `player` if they are seated and have not gone idle. Seats nobody.
    pub fn refresh(&mut self, player: &[u8; 32], now: i64) {
        self.prune(now);
        let len = self.len();
        if let Some(i) = self.players[..len].iter().position(|p| p == player) {
            self.seen[i] = now;
        }
    }

    /// Takes `player` off the table, if they are on it.
    pub fn leave(&mut self, player: &[u8; 32]) {
        let len = self.len();
        if let Some(i) = self.players[..len].iter().position(|p| p == player) {
            self.players.copy_within(i + 1..len, i);
            self.seen.copy_within(i + 1..len, i);
            self.players[len - 1] = [0; 32];
            self.seen[len - 1] = 0;
            self.count -= 1;
        }
    }

    /// Whether anyone is seated who has not gone idle by `now`.
    pub fn anyone(&self, now: i64) -> bool {
        self.seen[..self.len()].iter().any(|seen| now - seen < SEATED_IDLE_SECS)
    }
}

/// The account's leading bytes as `T`, if this program owns it and it says it is one.
/// A copy of the `T` at `account`: this program's, and written as one.
fn read<T: Pod>(account: &AccountInfo, discriminator: u64, version: u64) -> Result<T, ProgramError> {
    if !account.owned_by(&crate::ID) {
        return Err(ProgramError::IllegalOwner);
    }
    let data = account.try_borrow()?;
    let bytes = data.get(..size_of::<T>()).ok_or(ProgramError::InvalidAccountData)?;
    if bytes[..8] != discriminator.to_le_bytes() || bytes[8..16] != version.to_le_bytes() {
        return Err(ProgramError::InvalidAccountData);
    }
    bytemuck::try_pod_read_unaligned::<T>(bytes).map_err(|_| ProgramError::InvalidAccountData)
}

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

    #[test]
    fn the_next_round_waits_for_the_ball_to_roll_and_show() {
        let mut t = Table::new(1);
        t.close(1_000);
        assert_eq!((t.phase(), t.closed_at, t.deadline), (Phase::Spinning, 1_000, 0));
        t.land(&[1; 32], 1_002);
        assert_eq!(t.deadline, 1_000 + SPIN_SECS + RESULT_SECS, "a quick answer: the roll, then the result");
        t.close(2_000);
        t.land(&[1; 32], 2_009);
        assert_eq!(t.deadline, 2_009 + RESULT_SECS, "a slow answer is still on show for the full time");
        assert!(!t.stopped(2_009) && t.stopped(2_009 + RESULT_SECS), "overdue counts as stopped");
        t.deadline = 0;
        assert!(t.stopped(2_009));
    }

    #[test]
    fn players_are_seated_refreshed_dropped_when_idle_and_capped() {
        let mut s = Seated::new(0);
        assert!(!s.anyone(0));
        s.sit(&[1; 32], 100).unwrap();
        s.sit(&[2; 32], 150).unwrap();
        s.sit(&[1; 32], 200).unwrap();
        assert_eq!(s.count, 2, "joining again refreshes");
        assert!(s.anyone(150 + SEATED_IDLE_SECS - 1));
        s.prune(200 + SEATED_IDLE_SECS - 1);
        assert_eq!((s.count, s.players[0]), (1, [1; 32]), "the one who went idle is dropped");
        assert!(!s.anyone(200 + SEATED_IDLE_SECS));
        s.leave(&[1; 32]);
        s.leave(&[9; 32]);
        assert_eq!(s.count, 0);
        for i in 0..MAX_SEATED as u8 {
            s.sit(&[i + 10; 32], 1_000).unwrap();
        }
        assert!(s.sit(&[99; 32], 1_000).is_err(), "full");
        assert!(s.sit(&[99; 32], 1_000 + SEATED_IDLE_SECS).is_ok(), "a seat freed by going idle");
        s.leave(&[99; 32]);
        assert_eq!(s.count, 0);
    }

    #[test]
    fn six_play_a_round_and_six_sit_on_lists_with_room_for_more() {
        assert_eq!((MAX_BETTORS, BETTOR_SLOTS, MAX_SEATED, SEATS), (6, 12, 6, 8));
        let key = |i: u8| Pubkey::new_from_array([i; 32]);
        let mut b = Bettors::new(0);
        for i in 1..=MAX_BETTORS as u8 {
            b.list(&key(i)).unwrap();
        }
        b.list(&key(1)).unwrap();
        assert_eq!(b.count as usize, MAX_BETTORS, "listed once");
        assert_eq!(b.list(&key(99)), Err(GameError::TableFull.into()), "the seventh");
        b.unlist(&key(2));
        assert_eq!((b.count as usize, b.listed()[1]), (MAX_BETTORS - 1, [3; 32]), "the rest keep their order");
        b.list(&key(99)).unwrap();

        // A round an earlier build filled past six is still read whole, so every spin in it gets
        // its ball; it only takes nobody new.
        let mut old = Bettors::new(0);
        old.count = BETTOR_SLOTS as u32;
        assert_eq!(old.listed().len(), BETTOR_SLOTS);
        assert_eq!(old.list(&key(99)), Err(GameError::TableFull.into()));

        let mut s = Seated::new(0);
        s.count = SEATS as u64;
        s.seen = [1_000; SEATS];
        assert!(s.anyone(1_000), "eight seated by an earlier build still count");
        assert!(s.sit(&[99; 32], 1_000).is_err());
    }
}
