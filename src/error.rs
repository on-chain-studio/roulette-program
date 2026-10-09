//! This game's half of the shared `Custom(n)` space. `casino_core::CoreError` owns 1–3, 5–7 and
//! 9–11; 4 and 8 are left to each game to name, and 12 up are its own.

use casino_core::chain::*;

#[derive(Debug)]
#[repr(u32)]
pub enum GameError {
    /// No such table on the shelf.
    InvalidTable       = 4,
    /// The ball has not landed yet.
    NotRolled          = 8,
    /// A bet names a spot that is not on the layout, or the layout holds too many or none.
    InvalidBet         = 12,
    /// A bet below the table's minimum, above its maximum, or not a whole number of chips.
    BetOutOfLimits     = 13,
    /// Some pocket would return more than the table lets one spin pay.
    PayoutTooLarge     = 14,
    /// The table is not taking bets: its ball is in the air, or the round's window has shut and
    /// the ball is about to be thrown. The next round opens once it lands.
    BettingClosed      = 15,
    /// The round has as many players as one ball may be thrown for.
    TableFull          = 16,
    /// A spin at a table's round is paid on the table's ball; it cannot draw one of its own.
    TableSpin          = 17,
}

impl From<GameError> for ProgramError {
    fn from(e: GameError) -> Self {
        ProgramError::Custom(e as u32)
    }
}
