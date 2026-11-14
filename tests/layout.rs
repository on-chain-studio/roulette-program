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
    let bets = [bet(RED_BET, 0, 0, SOL / 10), bet(STRAIGHT, 17, 0, SOL / 50), bet(SPLIT, 0, 2, SOL / 100)];
    assert_eq!(layout::check(&terms(), &bets), Ok(SOL / 10 + SOL / 50 + SOL / 100));
}

#[test]
fn spots_off_the_layout_are_refused() {
    refused(&[bet(STRAIGHT, 38, 0, SOL / 100)], GameError::InvalidBet);
    refused(&[bet(SPLIT, 0, 3, SOL / 100)], GameError::InvalidBet);
    refused(&[bet(TRIO, 2, 0, SOL / 100)], GameError::InvalidBet);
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

#[test]
fn a_spin_ends_in_the_floor_s_trailer() {
    // `[Spin][terms][referral][trailer]`. The floor reads the last 344 bytes of any game's play
    // account, so the trailer is always last; a spin from before it (480 bytes), at its first
    // layout (616, `OBSERVE1`, never read by a floor) or from before referrals (824) is brought to
    // 888 by its next bet, and every reader of the body and the terms takes any of them.
    use roulette::state::spin::{Spin, NO_NUMBER};
    assert_eq!((Spin::SIZE, Spin::WITH_TERMS, Spin::FIRST_OBSERVED_SIZE, Spin::PRE_REFERRAL_SIZE, Spin::OBSERVED_SIZE), (408, 480, 616, 824, 888));
    assert_eq!(Spin::OBSERVED_SIZE - Spin::REFERRAL_AT, casino_core::referral::SIZE + casino_core::observe::SIZE);
    assert_eq!(casino_core::observe::MAGIC, *b"OBSERVE2");
    // Roulette's result, as the floor shows it: the seed, then the pocket.
    let shown = Spin::shown(&[3; 32], 17);
    assert_eq!((&shown[..32], shown[32]), (&[3u8; 32][..], 17));
    assert!(shown[33..].iter().all(|b| *b == 0));
    assert_eq!(Spin::shown(&[0; 32], NO_NUMBER)[32], 255, "no ball yet");
}

#[test]
fn the_floor_sees_every_chip_where_it_was_placed() {
    use bytemuck::Zeroable;
    use roulette::state::spin::{Bet, Spin};
    // The count, then each bet in the order it was placed: kind, a, b, the amount little-endian.
    let mut s = Spin::zeroed();
    s.count = 2;
    s.bets[0] = Bet { amount: SOL / 10, kind: RED_BET, a: 0, b: 0, _pad: [0; 5] };
    s.bets[1] = Bet { amount: 0x0102_0304_0506_0708, kind: SPLIT, a: 0, b: 2, _pad: [0; 5] };
    s.bets[2] = Bet { amount: 9, kind: STRAIGHT, a: 9, b: 0, _pad: [0; 5] };
    let placed = s.placed();
    assert_eq!(placed[0], 2);
    assert_eq!(placed[1..12], [[RED_BET, 0, 0].as_slice(), &(SOL / 10).to_le_bytes()].concat()[..]);
    assert_eq!(placed[12..23], [SPLIT, 0, 2, 8, 7, 6, 5, 4, 3, 2, 1]);
    assert!(placed[23..].iter().all(|b| *b == 0), "nothing past the layout");
    assert_eq!(casino_core::observe::BET_SIZE, 11);

    // The widest layout fits, its last bet ending inside the floor's 192 bytes.
    s.count = MAX_BETS as u8;
    for (i, slot) in s.bets.iter_mut().enumerate() {
        *slot = Bet { amount: SOL / 100, kind: STRAIGHT, a: i as u8, b: 0, _pad: [0; 5] };
    }
    let placed = s.placed();
    assert_eq!(placed[0], 16);
    assert_eq!(placed[1 + 15 * 11..1 + 16 * 11], [[STRAIGHT, 15, 0].as_slice(), &(SOL / 100).to_le_bytes()].concat()[..]);
    assert!(placed[177..].iter().all(|b| *b == 0));
    assert_eq!(read_layout(&placed).map(|(w, n)| w[..n].to_vec()), Some(s.wagers().collect()), "the engine's own layout bytes");
}

#[test]
fn a_spin_pays_what_the_engine_says_on_every_pocket() {
    // The payout the receipt names, the books record and the floor is shown, against the engine's.
    use bytemuck::Zeroable;
    use roulette::instructions::request_collect::payout;
    use roulette::state::spin::{Bet, Spin};
    let mut s = Spin::zeroed();
    let layout = [(RED_BET, 0, 0, SOL / 10), (STRAIGHT, 17, 0, SOL / 100), (SPLIT, 0, 2, SOL / 50), (DOZEN, 2, 0, SOL / 20)];
    s.count = layout.len() as u8;
    for (slot, (kind, a, b, amount)) in s.bets.iter_mut().zip(layout) {
        *slot = Bet { amount, kind, a, b, _pad: [0; 5] };
    }
    let wagers: Vec<Wager> = s.wagers().collect();
    for n in 0..POCKETS {
        s.number = n;
        assert_eq!(payout(&s).ok(), roulette_engine::payout(&wagers, n), "{n}");
    }
}

#[test]
fn the_wire_discriminators_never_move() {
    // The little-endian u64 an instruction starts with. These are the numbers every client is
    // built against, and the settle and VRF callbacks are registered with — `request_bet` and
    // `request_collect` hand the vault 17 and 21, `request_reveal` hands the oracle 19, and a
    // receipt or a request made before a renumbering would call the wrong instruction back. If
    // this test needs editing, old clients are already broken.
    use roulette::RouletteInstruction as ix;
    assert_eq!(ix::INITIALIZE, 1);
    assert_eq!(ix::DELEGATE, 2);
    assert_eq!(ix::UNDELEGATE, 3);
    assert_eq!(ix::REQUEST_UNDELEGATION, 4);
    assert_eq!(ix::SET_TABLE, 5);
    assert_eq!(ix::GROW_CONFIG, 6);
    assert_eq!(ix::CLOSE_SPIN, 7);
    assert_eq!(ix::OPEN_LEDGER, 8);
    assert_eq!(ix::DELEGATE_TREASURY, 9);
    assert_eq!(ix::UNDELEGATE_TREASURY, 10);
    assert_eq!(ix::CLOSE_LEDGER, 11);
    assert_eq!(ix::AUTHORIZE_TREASURY, 12);
    assert_eq!(ix::SET_PRIVACY, 13);
    assert_eq!(ix::WITHDRAW_HOUSE, 14);
    assert_eq!(ix::REQUEST_BET, 16);
    assert_eq!(ix::RESOLVE_BET, 17);
    assert_eq!(ix::REQUEST_REVEAL, 18);
    assert_eq!(ix::CALLBACK_REVEAL, 19);
    assert_eq!(ix::REQUEST_COLLECT, 20);
    assert_eq!(ix::RESOLVE_COLLECT, 21);
    assert_eq!(ix::ADD_CALLER, 22);
    assert_eq!(ix::UPGRADE_PERMISSIONS, 23);
    assert_eq!(ix::SYNC_ANALYTICS_PERMISSION, 24);
    // A table's round: the task's crank, and the VRF callback the crank's request names.
    assert_eq!(ix::TICK, 25);
    assert_eq!(ix::CALLBACK_ROUND, 26);
    assert_eq!(ix::JOIN_TABLE, 27);
    assert_eq!(ix::LEAVE_TABLE, 28);
    assert_eq!(ix::REQUEST_PULL_BACK, 29);
    assert_eq!(ix::RESOLVE_PULL_BACK, 30);
    // The house's payout task, named by the ball's callback.
    assert_eq!(ix::PAY_SPIN, 31);
    // The casino floor seats and unseats players by these.
    assert_eq!(ix::SEAT_PLAYER, 32);
    assert_eq!(ix::UNSEAT_PLAYER, 33);
    assert_eq!(ix::REFRESH_PLAYER, 34);
    // "My layout for this round is X", and its settle.
    assert_eq!(ix::SET_LAYOUT, 35);
    assert_eq!(ix::RESOLVE_SET_LAYOUT, 36);
}

#[test]
fn the_table_is_read_by_offset() {
    // `["table", id]` is public, and every client at the wheel reads it by these offsets.
    use core::mem::offset_of;
    use roulette::state::table::{Bettors, Phase, Table, HISTORY, MAX_BETTORS};
    assert_eq!(Table::SIZE, 120);
    assert_eq!(
        [
            offset_of!(Table, discriminator), offset_of!(Table, version), offset_of!(Table, id), offset_of!(Table, round),
            offset_of!(Table, deadline), offset_of!(Table, landed_at), offset_of!(Table, phase), offset_of!(Table, number),
            offset_of!(Table, bettors), offset_of!(Table, history_len), offset_of!(Table, closed_at), offset_of!(Table, seed),
            offset_of!(Table, history),
        ],
        [0, 8, 16, 24, 32, 40, 48, 49, 50, 51, 52, 56, 88]
    );
    assert_eq!((HISTORY, MAX_BETTORS), (32, 12));
    assert_eq!((Phase::Landed as u8, Phase::Betting as u8, Phase::Spinning as u8), (0, 1, 2));
    assert_eq!((roulette::state::table::DISCRIMINATOR, roulette::state::table::VERSION), (5, 1));
    assert_eq!(Bettors::SIZE, 40 + 32 * 12);
    // The spin's round sits where every spin before it wrote zeros.
    assert_eq!(offset_of!(roulette::state::spin::Spin, round), 116);
}

#[test]
fn the_floor_reads_the_wheel_and_who_bet_in_a_round_by_offset() {
    // The casino floor boots a seated player who lets a betting window go by without a bet, and
    // does it without linking this crate: it reads the table and the player's spin by these.
    use casino_core::observe::{self, Observable};
    use core::mem::offset_of;
    use roulette::state::spin::Spin;
    use roulette::state::table::{Phase, Table};

    // The table: `round` u64 at 24, `deadline` i64 at 32 (while Betting, when the window shuts),
    // `phase` u8 at 48 (0 Landed, 1 Betting, 2 Spinning), `closed_at` u32 at 52.
    let mut t = Table::new(3);
    t.round = 0x0102_0304_0506_0708;
    t.deadline = -2;
    t.phase = Phase::Betting as u8;
    t.closed_at = 0x0A0B_0C0D;
    let bytes = bytemuck::bytes_of(&t);
    assert_eq!(bytes[24..32], t.round.to_le_bytes());
    assert_eq!(bytes[32..40], (-2i64).to_le_bytes());
    assert_eq!(bytes[48], 1);
    assert_eq!(bytes[52..56], 0x0A0B_0C0Du32.to_le_bytes());
    assert_eq!((Phase::Landed as u8, Phase::Betting as u8, Phase::Spinning as u8), (0, 1, 2));

    // The spin, `["spin", wallet]`: its last 344 bytes are the trailer, at 544 of 888. A bet in
    // round N says `round` N (u64 at 24 of the trailer) with a `status` (u8 at 9) other than
    // IDLE: PENDING from its settle, RESULT once the ball lands, SETTLED once paid. A layout taken
    // back whole says IDLE, still at round N; `config_id` (u64 at 32) is the table.
    assert_eq!((offset_of!(Observable, kind), offset_of!(Observable, status)), (8, 9));
    assert_eq!((offset_of!(Observable, round), offset_of!(Observable, config_id), offset_of!(Observable, stake)), (24, 32, 40));
    assert_eq!(Spin::OBSERVED_SIZE - observe::SIZE, 544);
    assert_eq!((observe::IDLE, observe::PENDING, observe::RESULT, observe::SETTLED, observe::KIND_ROULETTE), (0, 1, 2, 3, 2));
    let trailer = Observable { status: observe::PENDING, round: 9, config_id: 1, ..Observable::new(observe::KIND_ROULETTE) };
    let mut data = vec![0u8; Spin::OBSERVED_SIZE];
    data[544..].copy_from_slice(bytemuck::bytes_of(&trailer));
    assert_eq!((data[544 + 9], &data[544 + 24..544 + 32], &data[544 + 32..544 + 40]), (1, &9u64.to_le_bytes()[..], &1u64.to_le_bytes()[..]));
}

mod wire {
    use roulette::instructions::request_bet::{callback_args, PlaceBet};
    use roulette::{Roulette, RouletteInstruction};
    use roulette_engine::{RED_BET, SPLIT, STRAIGHT};

    fn input(discriminator: u64, arguments: &[u8]) -> Vec<u8> {
        [&discriminator.to_le_bytes()[..], arguments].concat()
    }

    #[test]
    fn the_reserved_and_unused_numbers_reach_nothing() {
        for unused in [15, 37, 255] {
            assert!(Roulette::instruction(&input(unused, &[])).is_err(), "{unused} was answered");
        }
        assert!(Roulette::instruction(&[17, 0, 0, 0]).is_err(), "a short tag was answered");
    }

    /// A house withdrawal's receipt calls 0 back, and it must take any accounts and do nothing.
    #[test]
    fn zero_is_the_no_op_a_withdrawal_calls_back() {
        assert!(Roulette::instruction(&input(0, &[])).is_ok(), "0 was not answered");
    }

    #[test]
    fn the_delegation_program_reaches_undelegate_by_its_own_tag() {
        // `sha256("global:process_undelegation")[..8]`, fixed by the delegation program.
        let tag = u64::from_le_bytes([196, 28, 41, 206, 48, 37, 51, 167]);
        let seeds = borsh::to_vec(&vec![b"house".to_vec()]).unwrap();
        for discriminator in [3, tag] {
            let RouletteInstruction::Undelegate(args) = Roulette::instruction(&input(discriminator, &seeds)).unwrap() else {
                panic!("{discriminator} did not reach undelegate");
            };
            assert_eq!(args.args.pda_seeds, vec![b"house".to_vec()]);
        }
    }

    #[test]
    fn the_stake_s_settle_calls_resolve_bet_back_with_what_request_bet_priced() {
        // The vault calls 17 with the `human` first, then the bytes `request_bet` handed it — and
        // may append bytes of its own, which are left unread.
        let human = [7u8; 32];
        let consenter = casino_core::chain::Pubkey::new_from_array([9; 32]);
        let bets = vec![
            PlaceBet { kind: RED_BET, a: 0, b: 0, amount: 10_000_000 },
            PlaceBet { kind: SPLIT, a: 0, b: 3, amount: 20_000_000 },
            PlaceBet { kind: STRAIGHT, a: 36, b: 0, amount: 30_000_000 },
        ];
        let arguments = [&human[..], &callback_args(2, &consenter, &bets, &casino_core::referral::Referrer(None)).unwrap(), &[0xAA; 16]].concat();
        let RouletteInstruction::ResolveBet(bet) = Roulette::instruction(&input(17, &arguments)).unwrap() else {
            panic!("17 did not reach resolve_bet");
        };
        assert_eq!(bet.args.human.to_bytes(), human);
        assert_eq!(bet.args.table_id, 2);
        assert_eq!(bet.args.consenter, consenter);
        assert_eq!(bet.args.bets, bets);
    }

    #[test]
    fn the_payout_s_settle_calls_resolve_collect_back_with_the_player() {
        // `request_collect` hands the vault no arguments of its own: the human is all there is.
        let human = [5u8; 32];
        let arguments = [&human[..], &[0xBB; 8]].concat();
        let RouletteInstruction::ResolveCollect(collect) = Roulette::instruction(&input(21, &arguments)).unwrap() else {
            panic!("21 did not reach resolve_collect");
        };
        assert_eq!(collect.args.human.to_bytes(), human);
    }

    #[test]
    fn the_round_s_answer_and_its_tick_carry_the_round() {
        // The oracle calls 26 with its 32 bytes, then the round the tick asked for, little-endian;
        // the task calls 25 with the round.
        let arguments = [&[6u8; 32][..], &12u64.to_le_bytes(), &[0xDD; 8]].concat();
        let RouletteInstruction::CallbackRound(answer) = Roulette::instruction(&input(26, &arguments)).unwrap() else {
            panic!("26 did not reach callback_round");
        };
        assert_eq!((answer.args.randomness, answer.args.round), ([6; 32], 12));
        let RouletteInstruction::Tick(tick) = Roulette::instruction(&input(25, &13u64.to_le_bytes())).unwrap() else {
            panic!("25 did not reach tick");
        };
        assert_eq!(tick.args.round, 13);
    }

    #[test]
    fn the_oracle_s_answer_binds_the_seed_to_the_bet_generation() {
        // The oracle calls 19 with its 32 bytes, then the args `request_reveal` handed it: the
        // generation, little-endian.
        let arguments = [&[5u8; 32][..], &4u64.to_le_bytes(), &[0xCC; 8]].concat();
        let RouletteInstruction::CallbackReveal(reveal) = Roulette::instruction(&input(19, &arguments)).unwrap() else {
            panic!("19 did not reach callback_reveal");
        };
        assert_eq!((reveal.args.randomness, reveal.args.generation), ([5; 32], 4));
    }
}
