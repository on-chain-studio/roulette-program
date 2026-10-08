//! What a table accepts. `layout::check` is the one gate between a player's chips and a receipt —
//! `request_bet` prices the stake from it and `resolve_bet` writes the layout it passed — so these
//! pin what it lets through, what it refuses, and what a published table may say.

use casino_core::chain::ProgramError;
use roulette::error::GameError;
use roulette::instructions::request_bet::PlaceBet;
use roulette::instructions::set_table::SetTable;
use roulette::state::config::TableConfig;
use roulette::utils::layout;
use roulette_engine::*;

const SOL: u64 = 1_000_000_000;

fn table() -> SetTable {
    SetTable {
        index: 0,
        step: SOL / 100,
        min_bet: SOL / 100,
        max_bet: SOL / 2,
        max_payout: 20 * SOL,
        mint: [0; 32],
        shown_in: 0,
    }
}

fn terms() -> TableConfig {
    table().build_for_test()
}

fn bet(kind: u8, a: u8, b: u8, amount: u64) -> PlaceBet {
    PlaceBet { kind, a, b, amount }
}

fn refused(bets: &[PlaceBet], error: GameError) {
    assert_eq!(layout::check(&terms(), bets), Err(ProgramError::Custom(error as u32)), "{bets:?}");
}

#[test]
fn a_layout_stakes_the_sum_of_its_bets() {
    let bets = [bet(RED_BET, 0, 0, SOL / 10), bet(STRAIGHT, 17, 0, SOL / 50), bet(SPLIT, 0, 3, SOL / 100)];
    assert_eq!(layout::check(&terms(), &bets), Ok(SOL / 10 + SOL / 50 + SOL / 100));
}

#[test]
fn spots_off_the_layout_are_refused() {
    refused(&[bet(STRAIGHT, 37, 0, SOL / 100)], GameError::InvalidBet);
    refused(&[bet(SPLIT, 3, 4, SOL / 100)], GameError::InvalidBet);
    refused(&[bet(99, 0, 0, SOL / 100)], GameError::InvalidBet);
}

#[test]
fn an_empty_or_oversized_layout_is_refused() {
    refused(&[], GameError::InvalidBet);
    let many: Vec<_> = (0..=MAX_BETS as u8).map(|n| bet(STRAIGHT, n, 0, SOL / 100)).collect();
    refused(&many, GameError::InvalidBet);
    let most: Vec<_> = (0..MAX_BETS as u8).map(|n| bet(STRAIGHT, n, 0, SOL / 100)).collect();
    assert!(layout::check(&terms(), &most).is_ok());
}

#[test]
fn bets_must_be_whole_chips_within_the_limits() {
    refused(&[bet(RED_BET, 0, 0, SOL / 100 + 1)], GameError::BetOutOfLimits);
    refused(&[bet(RED_BET, 0, 0, 0)], GameError::BetOutOfLimits);
    refused(&[bet(RED_BET, 0, 0, SOL)], GameError::BetOutOfLimits);
}

#[test]
fn the_limits_count_every_chip_on_a_spot() {
    // Two half-maximum stacks on red are one maximum bet; a third chip takes it over.
    let at_max = [bet(RED_BET, 0, 0, SOL / 4), bet(BLACK_BET, 0, 0, SOL / 100), bet(RED_BET, 0, 0, SOL / 4)];
    assert!(layout::check(&terms(), &at_max).is_ok());
    let over = [bet(RED_BET, 0, 0, SOL / 4), bet(RED_BET, 0, 0, SOL / 4), bet(RED_BET, 0, 0, SOL / 100)];
    refused(&over, GameError::BetOutOfLimits);
}

#[test]
fn a_layout_whose_worst_pocket_pays_too_much_is_refused() {
    // A maximum straight-up returns 18 SOL: under the 20 SOL cap alone, and with red beside it
    // (19 SOL on 32), but not with a split that also wins on 32 (18 + 9).
    assert!(layout::check(&terms(), &[bet(STRAIGHT, 32, 0, SOL / 2)]).is_ok());
    assert!(layout::check(&terms(), &[bet(STRAIGHT, 32, 0, SOL / 2), bet(RED_BET, 0, 0, SOL / 2)]).is_ok());
    refused(&[bet(STRAIGHT, 32, 0, SOL / 2), bet(SPLIT, 32, 35, SOL / 2)], GameError::PayoutTooLarge);
    // Bets that never win together are judged pocket by pocket, not summed.
    assert!(layout::check(&terms(), &[bet(STRAIGHT, 32, 0, SOL / 2), bet(STRAIGHT, 15, 0, SOL / 2)]).is_ok());
}

#[test]
fn a_zeroed_table_takes_nothing() {
    // What an unwritten slot holds. `set_table` never publishes one; were one live anyway, a bet
    // is refused as no table at all instead of dividing by a zero chip.
    let zeroed = TableConfig { step: 0, min_bet: 0, max_bet: 0, max_payout: 0, ..terms() };
    assert_eq!(layout::check(&zeroed, &[bet(RED_BET, 0, 0, SOL / 100)]), Err(ProgramError::Custom(GameError::InvalidTable as u32)));
    assert_eq!(layout::check(&zeroed, &[bet(RED_BET, 0, 0, 0)]), Err(ProgramError::Custom(GameError::InvalidTable as u32)));
}

#[test]
fn a_table_must_be_able_to_take_and_pay_its_own_bets() {
    assert!(table().validate().is_ok());
    let bad = [
        SetTable { step: 0, ..table() },
        SetTable { min_bet: SOL / 100 + 1, ..table() },
        SetTable { max_bet: SOL / 200, ..table() },
        // Below a straight-up at the minimum: the table could not take its smallest bet.
        SetTable { max_payout: 36 * SOL / 100 - 1, ..table() },
        // Above every bet at the maximum winning at once: a typo, not a table.
        SetTable { max_payout: 36 * (SOL / 2) * MAX_BETS as u64 + 1, ..table() },
    ];
    for t in bad {
        assert!(t.validate().is_err());
    }
}
