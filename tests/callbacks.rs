//! The money callbacks, run. `resolve_bet` and `resolve_collect` are what the vault calls back
//! once a receipt has settled — the stake taken, the payout paid — so what they write is what the
//! player owns and what the books say. With them, the two instructions that repair a permission
//! in place, since they call the same programs. They load `target/deploy/roulette.so`, so they need
//! `cargo build-sbf` first, and are ignored otherwise:
//!
//!     cargo build-sbf && cargo test --test callbacks -- --ignored
//!
//! The MagicBlock programs a callback calls into are not here, so three stand-ins take their
//! addresses: a Magic program that creates an ephemeral account the way the rollup does (sized,
//! and handed to the calling program), an ACL program that writes the member list it is given, and
//! a vault that takes any receipt. Each records what it was asked, so a test can say which call a
//! callback made and with what. A resize is recorded but not performed: only the real Magic
//! program may change the size of an account another program owns.
//!
//! Compute is printed with `--nocapture`; the README keeps the numbers.

use std::cell::RefCell;

use bytemuck::Zeroable;
use casino_core::analytics::PayoutRow;
use casino_core::shelf::Header;
use mollusk_svm::program::{create_keyed_account_for_builtin_program, Builtin};
use mollusk_svm::Mollusk;
use solana_account::Account;
use solana_instruction::{error::InstructionError, AccountMeta, Instruction};
use solana_program_runtime::declare_process_instruction;
use solana_program_runtime::invoke_context::BuiltinFunctionRegisterer;
use solana_program_runtime::solana_sbpf::program::BuiltinFunctionDefinition;
use solana_pubkey::Pubkey;

use roulette::constants::PRIVATE_CASINO;
use roulette::instructions::request_bet::{PlaceBet, RequestBet};
use roulette::instructions::resolve_bet::ResolveBet;
use roulette::instructions::resolve_collect::ResolveCollect;
use roulette::instructions::set_table::SetTable;
use roulette::state::analytics::{self, Analytics, Intake};
use roulette::state::config::{self, Config, TableConfig, INITIAL_TABLES};
use roulette::state::spin::{self, Bet, Spin, SpinStatus, NO_NUMBER};
use roulette_engine::{MAX_BETS, RED_BET, STRAIGHT};

const SOL: u64 = 1_000_000_000;

fn key(bytes: [u8; 32]) -> Pubkey {
    Pubkey::new_from_array(bytes)
}

fn fixed(k: casino_core::chain::Pubkey) -> Pubkey {
    key(k.to_bytes())
}

fn core_key(k: &Pubkey) -> casino_core::chain::Pubkey {
    casino_core::chain::Pubkey::new_from_array(k.to_bytes())
}

fn program() -> Pubkey {
    fixed(roulette::ID)
}

fn pda(seeds: &[&[u8]]) -> Pubkey {
    Pubkey::find_program_address(seeds, &program()).0
}

fn magic() -> Pubkey {
    fixed(casino_core::magicblock::MAGIC_PROGRAM_ID)
}

fn acl() -> Pubkey {
    fixed(casino_core::ids::PERMISSION_PROGRAM)
}

fn vault() -> Pubkey {
    fixed(casino_core::ids::VAULT_PROGRAM)
}

// ── the stand-ins ──────────────────────────────────────────────────────────────────────────

/// What each stand-in charges: a builtin must consume something. The system program's figure; the
/// compute numbers below are the program's own, plus this per call.
const STAND_IN_CU: u64 = 150;

thread_local! {
    /// Every call a stand-in took: the program it stood in for, and the instruction data.
    static CALLS: RefCell<Vec<(Pubkey, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
}

fn calls_to(target: Pubkey) -> Vec<Vec<u8>> {
    CALLS.with(|c| c.borrow().iter().filter(|(p, _)| *p == target).map(|(_, d)| d.clone()).collect())
}

fn forget_calls() {
    CALLS.with(|c| c.borrow_mut().clear());
}

fn record(target: Pubkey, data: &[u8]) {
    CALLS.with(|c| c.borrow_mut().push((target, data.to_vec())));
}

// The Magic program's ephemeral-account calls: a u32 tag, then the size. Create sizes the account
// and hands it to the program that asked, which the test seats as the stand-in's own so it may.
declare_process_instruction!(FakeMagic, STAND_IN_CU, |invoke_context| {
    let context = invoke_context.transaction_context.get_current_instruction_context()?;
    let data = context.get_instruction_data().to_vec();
    record(magic(), &data);
    if data.len() >= 8 && u32::from_le_bytes(data[..4].try_into().unwrap()) == 12 {
        let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        let mut ephemeral = context.try_borrow_instruction_account(1)?;
        ephemeral.set_data_length(size)?;
        ephemeral.set_owner(program().as_ref())?;
    }
    Ok(())
});

// The ACL program: writes the members it is handed, in the layout the real one stores — an
// ephemeral permission (6 create, 7 update) as casino-core's `listed` reads it, with the owning
// program seated first on create; a basenet one (1 update) as `Permission::try_from_slice` does.
declare_process_instruction!(FakeAcl, STAND_IN_CU, |invoke_context| {
    let context = invoke_context.transaction_context.get_current_instruction_context()?;
    let data = context.get_instruction_data().to_vec();
    record(acl(), &data);
    let tag = u64::from_le_bytes(data[..8].try_into().unwrap());
    let (account_at, permission_at) = match tag {
        6 => (1, 2),
        7 => (2, 3),
        1 => (1, 2),
        _ => return Ok(()),
    };
    let account = *context.get_key_of_instruction_account(account_at)?;
    // The permissioned account authorises every change, by its seeds.
    if !context.is_instruction_account_signer(account_at)? {
        return Err(InstructionError::MissingRequiredSignature);
    }
    let mut out = vec![0u8, 255];
    out.extend_from_slice(account.as_ref());
    out.push(1);
    if tag == 1 {
        out.extend_from_slice(&data[9..]);
    } else {
        if tag == 6 {
            out.push(0);
            out.extend_from_slice(program().as_ref());
        }
        out.extend_from_slice(&data[9..]);
    }
    context.try_borrow_instruction_account(permission_at)?.set_data_from_slice(&out)?;
    Ok(())
});

// The vault: any receipt is taken.
declare_process_instruction!(FakeVault, STAND_IN_CU, |invoke_context| {
    let context = invoke_context.transaction_context.get_current_instruction_context()?;
    record(vault(), context.get_instruction_data());
    Ok(())
});

fn mollusk() -> Mollusk {
    forget_calls();
    let mut m = Mollusk::new(&program(), "roulette");
    let fakes: [(Pubkey, &'static str, BuiltinFunctionRegisterer); 3] = [
        (magic(), "fake_magic", FakeMagic::register),
        (acl(), "fake_acl", FakeAcl::register),
        (vault(), "fake_vault", FakeVault::register),
    ];
    for (program_id, name, register_fn) in fakes {
        m.program_cache.add_builtin(Builtin { program_id, name, register_fn });
    }
    m
}

fn builtin(id: Pubkey, name: &str) -> Account {
    create_keyed_account_for_builtin_program(&id, name).1
}

// ── accounts ───────────────────────────────────────────────────────────────────────────────

fn wallet() -> Account {
    Account::new(SOL, 0, &Pubkey::default())
}

fn owned(data: Vec<u8>) -> Account {
    Account { lamports: SOL, data, owner: program(), executable: false, rent_epoch: 0 }
}

fn table() -> SetTable {
    SetTable { index: 0, step: SOL / 100, min_bet: SOL / 100, max_bet: SOL / 2, max_payout: 20 * SOL, mint: [0; 32], shown_in: 0 }
}

/// The shelf with the test table at 0 and a second, tighter one at 1.
fn shelf() -> Account {
    let tables = [table().build_for_test(), SetTable { index: 1, max_bet: SOL / 10, max_payout: 4 * SOL, ..table() }.build_for_test()];
    let mut header = Header::zeroed();
    header.discriminator = config::DISCRIMINATOR;
    header.version = config::VERSION;
    header.count = tables.len() as u64;
    let mut data = bytemuck::bytes_of(&header).to_vec();
    data.resize(Config::size_for(INITIAL_TABLES), 0);
    for (i, t) in tables.iter().enumerate() {
        let at = Config::HEADER + i * Config::ITEM;
        data[at..at + Config::ITEM].copy_from_slice(bytemuck::bytes_of(t));
    }
    owned(data)
}

/// Fresh counters, with the per-mint stakes after them unless `short` (an account from before).
fn books(short: bool) -> Account {
    let mut a = Analytics::zeroed();
    a.discriminator = analytics::DISCRIMINATOR;
    a.version = analytics::VERSION;
    let mut data = bytemuck::bytes_of(&a).to_vec();
    if !short {
        data.extend_from_slice(bytemuck::bytes_of(&Intake::zeroed()));
    }
    owned(data)
}

fn books_after(accounts: &[(Pubkey, Account)]) -> (Analytics, Option<Intake>) {
    let (_, account) = accounts.iter().find(|(k, _)| *k == pda(&[b"analytics"])).unwrap();
    let a = *bytemuck::from_bytes::<Analytics>(&account.data[..Analytics::SIZE]);
    let intake = account.data.get(Analytics::SIZE..Analytics::WITH_INTAKE).map(|b| *bytemuck::from_bytes::<Intake>(b));
    (a, intake)
}

fn row(rows: &[PayoutRow], mint: [u8; 32]) -> u64 {
    rows.iter().find(|r| r.mint == mint && r.amount > 0).map_or(0, |r| r.amount)
}

/// An ephemeral permission as the ACL program leaves one, naming `members` with `flags`.
fn permission(account: &Pubkey, members: &[(u8, Pubkey)]) -> Account {
    let mut data = vec![0u8, 255];
    data.extend_from_slice(account.as_ref());
    data.push(1);
    for (flags, member) in members {
        data.push(*flags);
        data.extend_from_slice(member.as_ref());
    }
    Account { lamports: SOL, data, owner: acl(), executable: false, rent_epoch: 0 }
}

/// What a permission names, in order, with each member's flags.
fn members_of(data: &[u8]) -> Vec<(u8, Pubkey)> {
    data[35..].chunks_exact(33).map(|m| (m[0], key(m[1..].try_into().unwrap()))).collect()
}

struct Player {
    user: Pubkey,
    session: Pubkey,
    spin: Pubkey,
}

impl Player {
    fn new() -> Self {
        let user = Pubkey::new_unique();
        Self { user, session: Pubkey::new_unique(), spin: pda(&[b"spin", user.as_ref()]) }
    }

    /// The same player every run, for the tests that print compute: the PDA searches the program
    /// makes (the spin's, the receipt's) cost about 1,500 CU per bump they try, so a fresh key
    /// would move the numbers.
    fn fixed() -> Self {
        let user = key([1; 32]);
        Self { user, session: key([2; 32]), spin: pda(&[b"spin", user.as_ref()]) }
    }

    fn spin_permission(&self) -> Pubkey {
        fixed(casino_core::permission::address(&core_key(&self.spin)))
    }

    /// The members `resolve_bet` asks for, as the stand-in ACL writes them after a create.
    fn full_permission(&self) -> Account {
        let read = casino_core::magicblock::MEMBER_READ;
        permission(&self.spin, &[(0, program()), (read, vault()), (read, self.user), (read, fixed(PRIVATE_CASINO))])
    }

    /// A spin at `status` for bet `generation`, last landed on 17 by `[4; 32]`, at table 1's terms.
    fn spin_account(&self, status: SpinStatus, generation: u64) -> Account {
        let mut s = Spin::zeroed();
        s.discriminator = spin::DISCRIMINATOR;
        s.version = spin::VERSION;
        s.user = self.user.to_bytes();
        s.consenter = self.session.to_bytes();
        s.table_id = 1;
        s.status = status as u64;
        s.generation = generation;
        s.number = 17;
        s.seed = [4; 32];
        s.count = 2;
        s.bets[0] = Bet { amount: SOL / 10, kind: RED_BET, a: 0, b: 0, _pad: [0; 5] };
        s.bets[1] = Bet { amount: SOL / 100, kind: STRAIGHT, a: 17, b: 0, _pad: [0; 5] };
        s.stake = SOL / 10 + SOL / 100;
        let mut data = bytemuck::bytes_of(&s).to_vec();
        data.extend_from_slice(bytemuck::bytes_of(&SetTable { index: 1, max_bet: SOL / 10, max_payout: 4 * SOL, ..table() }.build_for_test()));
        owned(data)
    }

    /// No spin yet: the address as the rollup leaves it for the Magic program to create.
    fn no_spin() -> Account {
        Account { lamports: SOL, data: vec![], owner: magic(), executable: false, rent_epoch: 0 }
    }

    fn spin_after(&self, accounts: &[(Pubkey, Account)]) -> (Spin, TableConfig, usize) {
        let (_, account) = accounts.iter().find(|(k, _)| *k == self.spin).unwrap();
        let s = *bytemuck::from_bytes::<Spin>(&account.data[..Spin::SIZE]);
        let terms = *bytemuck::from_bytes::<TableConfig>(&account.data[Spin::SIZE..Spin::WITH_TERMS]);
        (s, terms, account.data.len())
    }

    fn permission_after(&self, accounts: &[(Pubkey, Account)]) -> Vec<(u8, Pubkey)> {
        let (_, account) = accounts.iter().find(|(k, _)| *k == self.spin_permission()).unwrap();
        members_of(&account.data)
    }
}

fn vault_authority() -> Pubkey {
    fixed(casino_core::ids::VAULT_AUTHORITY)
}

fn layout() -> Vec<PlaceBet> {
    vec![
        PlaceBet { kind: RED_BET, a: 0, b: 0, amount: SOL / 10 },
        PlaceBet { kind: STRAIGHT, a: 32, b: 0, amount: SOL / 50 },
        PlaceBet { kind: roulette_engine::SPLIT, a: 0, b: 3, amount: SOL / 100 },
    ]
}

/// The widest layout a table takes: sixteen spots, each a distinct straight-up.
fn widest() -> Vec<PlaceBet> {
    (0..MAX_BETS as u8).map(|n| PlaceBet { kind: STRAIGHT, a: n, b: 0, amount: SOL / 100 }).collect()
}

fn resolve_bet(player: &Player, table_id: u64, bets: Vec<PlaceBet>, signed: bool) -> Instruction {
    let mut data = 17u64.to_le_bytes().to_vec();
    let args = ResolveBet { human: core_key(&player.user), table_id, consenter: core_key(&player.session), bets };
    data.extend(borsh::to_vec(&args).unwrap());
    Instruction::new_with_bytes(
        program(),
        &data,
        vec![
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta { pubkey: vault_authority(), is_signer: signed, is_writable: false },
            AccountMeta::new_readonly(pda(&[b"config"]), false),
            AccountMeta::new(pda(&[b"house"]), false),
            AccountMeta::new(player.spin, false),
            AccountMeta::new(fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID), false),
            AccountMeta::new_readonly(magic(), false),
            AccountMeta::new(pda(&[b"analytics"]), false),
            AccountMeta::new(player.spin_permission(), false),
            AccountMeta::new_readonly(acl(), false),
        ],
    )
}

fn bet_accounts(instruction: &Instruction, spin: Account, permission: Account, books: Account) -> Vec<(Pubkey, Account)> {
    let k = |i: usize| instruction.accounts[i].pubkey;
    vec![
        (k(0), wallet()),
        (k(1), wallet()),
        (k(2), shelf()),
        (k(3), owned(vec![])),
        (k(4), spin),
        (k(5), wallet()),
        (k(6), builtin(magic(), "fake_magic")),
        (k(7), books),
        (k(8), permission),
        (k(9), builtin(acl(), "fake_acl")),
    ]
}

fn no_permission() -> Account {
    Account { lamports: SOL, data: vec![], owner: acl(), executable: false, rent_epoch: 0 }
}

fn custom(code: u32) -> Result<(), InstructionError> {
    Err(InstructionError::Custom(code))
}

fn core(error: casino_core::CoreError) -> Result<(), InstructionError> {
    custom(error as u32)
}

// ── resolve_bet ────────────────────────────────────────────────────────────────────────────

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_first_settled_stake_creates_a_private_spin_carrying_the_layout_and_its_terms() {
    let player = Player::fixed();
    let ix = resolve_bet(&player, 0, layout(), true);
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, Player::no_spin(), no_permission(), books(false)));
    assert_eq!(result.raw_result, Ok(()));

    let created = calls_to(magic());
    assert_eq!(created.len(), 1, "one create, nothing else");
    assert_eq!(created[0][..4], 12u32.to_le_bytes());
    assert_eq!(created[0][4..8], (Spin::WITH_TERMS as u32).to_le_bytes(), "created at the full size, terms included");

    let (s, terms, size) = player.spin_after(&result.resulting_accounts);
    assert_eq!(size, Spin::WITH_TERMS);
    assert_eq!((s.discriminator, s.version), (spin::DISCRIMINATOR, spin::VERSION));
    assert_eq!(s.user, player.user.to_bytes());
    assert_eq!(s.consenter, player.session.to_bytes());
    assert_eq!(s.status, SpinStatus::Bought as u64);
    assert_eq!(s.generation, 1, "the first bet an account carries");
    assert_eq!((s.number, s.seed), (NO_NUMBER, [0; 32]), "no ball has landed on it yet");
    assert_eq!(s.count, 3);
    assert_eq!(s.stake, SOL / 10 + SOL / 50 + SOL / 100);
    let stored: Vec<_> = s.wagers().collect();
    assert_eq!(stored, layout().iter().map(PlaceBet::wager).collect::<Vec<_>>());
    assert!(s.bets[3..].iter().all(|b| *b == Bet::zeroed()), "nothing past the layout");
    assert_eq!(terms, table().build_for_test(), "the table's terms, stamped at purchase");

    // Private from birth: the player, the vault and the floor read it; nobody else.
    let read = casino_core::magicblock::MEMBER_READ;
    assert_eq!(
        player.permission_after(&result.resulting_accounts),
        vec![(0, program()), (read, vault()), (read, player.user), (read, fixed(PRIVATE_CASINO))]
    );

    let (a, intake) = books_after(&result.resulting_accounts);
    assert_eq!(a.lamports_in, s.stake);
    assert_eq!(a.spins_placed[0], 1);
    assert_eq!(row(&intake.unwrap().stakes, [0; 32]), s.stake, "SOL's stake, on SOL's row");
    println!("resolve_bet, creating the spin, 3 bets: {} CU", result.compute_units_consumed);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_live_spin_is_never_reused() {
    // A second stake settling over a bet that is not paid out yet fails — and the vault unwinds
    // the whole settle with it, so the player is not charged.
    let player = Player::new();
    for status in [SpinStatus::Bought, SpinStatus::Requested, SpinStatus::Rolled] {
        let ix = resolve_bet(&player, 0, layout(), true);
        let result = mollusk().process_instruction(
            &ix,
            &bet_accounts(&ix, player.spin_account(status, 3), player.full_permission(), books(false)),
        );
        assert_eq!(result.raw_result, core(casino_core::CoreError::AlreadyInitialized), "{status:?}");
    }
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_collected_spin_takes_the_next_bet_one_generation_on() {
    let player = Player::fixed();
    let ix = resolve_bet(&player, 0, layout(), true);
    let result = mollusk().process_instruction(
        &ix,
        &bet_accounts(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books(false)),
    );
    assert_eq!(result.raw_result, Ok(()));
    assert!(calls_to(magic()).is_empty(), "the account is reused, not created or resized");
    assert!(calls_to(acl()).is_empty(), "a permission that already names everyone is left alone");

    let (s, terms, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!(s.generation, 4, "a late VRF answer for bet 3 can no longer land");
    assert_eq!(s.status, SpinStatus::Bought as u64);
    assert_eq!(s.table_id, 0);
    assert_eq!((s.number, s.seed), (17, [4; 32]), "the last result stays readable until this ball lands");
    assert_eq!(s.count, 3);
    assert_eq!(terms, table().build_for_test(), "table 0's terms replace table 1's");
    println!("resolve_bet, reusing the spin, 3 bets: {} CU", result.compute_units_consumed);

    let ix = resolve_bet(&player, 0, widest(), true);
    let result = mollusk().process_instruction(
        &ix,
        &bet_accounts(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books(false)),
    );
    assert_eq!(result.raw_result, Ok(()));
    println!("resolve_bet, reusing the spin, 16 bets: {} CU", result.compute_units_consumed);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_next_bet_adds_whoever_the_program_names_now_to_the_spin_s_permission() {
    // A spin whose permission predates the floor: the bet brings it up to date, keeping every
    // member and every member's flags as they were.
    let player = Player::new();
    let old = permission(&player.spin, &[(0, program()), (7, vault()), (9, player.user)]);
    let ix = resolve_bet(&player, 0, layout(), true);
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, player.spin_account(SpinStatus::Collected, 3), old, books(false)));
    assert_eq!(result.raw_result, Ok(()));
    let updates = calls_to(acl());
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0][..8], 7u64.to_le_bytes(), "an update in place, never a close and create");
    assert_eq!(
        player.permission_after(&result.resulting_accounts),
        vec![(0, program()), (7, vault()), (9, player.user), (casino_core::magicblock::MEMBER_READ, fixed(PRIVATE_CASINO))]
    );
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_left_at_another_layout_is_resized_in_place() {
    // What a future layout change relies on: the head carries the generation over, and the
    // account is brought to this layout's size through the Magic program, not closed.
    let player = Player::new();
    let mut longer = player.spin_account(SpinStatus::Collected, 8);
    longer.data.extend_from_slice(&[0xEE; 16]);
    let ix = resolve_bet(&player, 0, layout(), true);
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, longer, player.full_permission(), books(false)));
    assert_eq!(result.raw_result, Ok(()));
    let resized = calls_to(magic());
    assert_eq!(resized.len(), 1);
    assert_eq!(resized[0][..4], 13u32.to_le_bytes());
    assert_eq!(resized[0][4..8], (Spin::WITH_TERMS as u32).to_le_bytes());
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!(s.generation, 9);
    assert_eq!((s.number, s.seed), (NO_NUMBER, [0; 32]), "an older layout's result is not carried over");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_from_another_version_or_of_another_player_is_refused() {
    let player = Player::new();
    let ix = resolve_bet(&player, 0, layout(), true);

    let stranger = Player { user: Pubkey::new_unique(), session: player.session, spin: player.spin };
    let result = mollusk().process_instruction(
        &ix,
        &bet_accounts(&ix, stranger.spin_account(SpinStatus::Collected, 3), player.full_permission(), books(false)),
    );
    assert_eq!(result.raw_result, core(casino_core::CoreError::Unauthorized));

    let mut not_a_spin = player.spin_account(SpinStatus::Collected, 3);
    not_a_spin.data[..8].copy_from_slice(&99u64.to_le_bytes());
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, not_a_spin, player.full_permission(), books(false)));
    assert_eq!(result.raw_result, core(casino_core::CoreError::Unauthorized));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn only_the_vault_s_authority_settles_a_stake() {
    let player = Player::new();
    let ix = resolve_bet(&player, 0, layout(), false);
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, Player::no_spin(), no_permission(), books(false)));
    assert_eq!(result.raw_result, core(casino_core::CoreError::NotPaid));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_layout_the_table_no_longer_takes_is_refused_at_settle() {
    // Table 1 caps a spot at 0.1 SOL. The stake was priced at request time; the settle judges the
    // layout again against the terms it is about to stamp, so a re-tuned table cannot take it.
    let player = Player::new();
    let over = vec![PlaceBet { kind: RED_BET, a: 0, b: 0, amount: SOL / 5 }];
    let ix = resolve_bet(&player, 1, over, true);
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, Player::no_spin(), no_permission(), books(false)));
    assert_eq!(result.raw_result, custom(roulette::error::GameError::BetOutOfLimits as u32));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn books_from_before_the_per_mint_stakes_still_count_sol() {
    let player = Player::new();
    let ix = resolve_bet(&player, 0, layout(), true);
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, Player::no_spin(), no_permission(), books(true)));
    assert_eq!(result.raw_result, Ok(()));
    let (a, intake) = books_after(&result.resulting_accounts);
    assert_eq!(a.lamports_in, SOL / 10 + SOL / 50 + SOL / 100);
    assert!(intake.is_none());
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_token_table_s_stake_is_never_counted_as_lamports() {
    let player = Player::new();
    let mint = [7u8; 32];
    let mut shelf_with_token = shelf();
    let token = SetTable { mint, ..table() }.build_for_test();
    shelf_with_token.data[Config::HEADER..Config::HEADER + Config::ITEM].copy_from_slice(bytemuck::bytes_of(&token));
    let ix = resolve_bet(&player, 0, layout(), true);
    let mut accounts = bet_accounts(&ix, Player::no_spin(), no_permission(), books(false));
    accounts[2].1 = shelf_with_token;
    let result = mollusk().process_instruction(&ix, &accounts);
    assert_eq!(result.raw_result, Ok(()));
    let (a, intake) = books_after(&result.resulting_accounts);
    assert_eq!(a.lamports_in, 0);
    assert_eq!(a.spins_placed[0], 1);
    let intake = intake.unwrap();
    assert_eq!(row(&intake.stakes, mint), SOL / 10 + SOL / 50 + SOL / 100);
    assert_eq!(row(&intake.stakes, [0; 32]), 0);
}

// ── resolve_collect ────────────────────────────────────────────────────────────────────────

fn resolve_collect(player: &Player) -> Instruction {
    let mut data = 21u64.to_le_bytes().to_vec();
    data.extend(borsh::to_vec(&ResolveCollect { human: core_key(&player.user) }).unwrap());
    Instruction::new_with_bytes(
        program(),
        &data,
        vec![
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta::new_readonly(vault_authority(), true),
            AccountMeta::new(pda(&[b"house"]), false),
            AccountMeta::new(player.spin, false),
            AccountMeta::new(fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID), false),
            AccountMeta::new_readonly(magic(), false),
            AccountMeta::new(pda(&[b"analytics"]), false),
        ],
    )
}

fn collect_accounts(instruction: &Instruction, spin: Account, books: Account) -> Vec<(Pubkey, Account)> {
    let k = |i: usize| instruction.accounts[i].pubkey;
    vec![
        (k(0), wallet()),
        (k(1), wallet()),
        (k(2), owned(vec![])),
        (k(3), spin),
        (k(4), wallet()),
        (k(5), builtin(magic(), "fake_magic")),
        (k(6), books),
    ]
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_settled_payout_marks_the_spin_collected_and_books_what_it_paid() {
    // The spin's layout is 0.1 on red and 0.01 straight-up on 17. 17 is black: the straight-up
    // pays 0.36, red loses. 32 is red: red pays 0.2.
    let player = Player::fixed();
    for (number, paid) in [(17u8, 36 * SOL / 100), (32, 2 * SOL / 10), (0, 0)] {
        let mut spin = player.spin_account(SpinStatus::Rolled, 3);
        spin.data[std::mem::offset_of!(Spin, number)] = number;
        let ix = resolve_collect(&player);
        let result = mollusk().process_instruction(&ix, &collect_accounts(&ix, spin, books(false)));
        assert_eq!(result.raw_result, Ok(()), "{number}");
        let (s, _, _) = player.spin_after(&result.resulting_accounts);
        assert_eq!(s.status, SpinStatus::Collected as u64);
        assert_eq!(s.number, number, "the result stays on the spin");
        let (a, _) = books_after(&result.resulting_accounts);
        assert_eq!(row(&a.payouts, [0; 32]), paid, "{number}");
        assert_eq!(a.spins_collected[1], 1, "counted at the table the spin was bought at");
        assert_eq!(a.lamports_in, 0, "a payout is not intake");
        println!("resolve_collect on {number}: {} CU", result.compute_units_consumed);
    }
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_pays_once() {
    // A second settle for the same spin — the same slot, or a replay — finds it collected and dies
    // before the books or the spin move; the vault unwinds its payout with it.
    let player = Player::new();
    let ix = resolve_collect(&player);
    for status in [SpinStatus::Collected, SpinStatus::Bought, SpinStatus::Requested] {
        let result = mollusk().process_instruction(&ix, &collect_accounts(&ix, player.spin_account(status, 3), books(false)));
        assert_eq!(result.raw_result, core(casino_core::CoreError::WrongStatus), "{status:?}");
    }

    let first = mollusk().process_instruction(&ix, &collect_accounts(&ix, player.spin_account(SpinStatus::Rolled, 3), books(false)));
    assert_eq!(first.raw_result, Ok(()));
    let again = mollusk().process_instruction(&ix, &first.resulting_accounts);
    assert_eq!(again.raw_result, core(casino_core::CoreError::WrongStatus));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_payout_settles_only_for_the_spin_s_own_player_and_only_from_the_vault() {
    let player = Player::new();
    let stranger = Player { user: Pubkey::new_unique(), session: player.session, spin: player.spin };
    let ix = resolve_collect(&player);
    let result = mollusk().process_instruction(&ix, &collect_accounts(&ix, stranger.spin_account(SpinStatus::Rolled, 3), books(false)));
    assert_eq!(result.raw_result, core(casino_core::CoreError::Unauthorized));

    let mut unsigned = resolve_collect(&player);
    unsigned.accounts[1].is_signer = false;
    let result = mollusk().process_instruction(&unsigned, &collect_accounts(&unsigned, player.spin_account(SpinStatus::Rolled, 3), books(false)));
    assert_eq!(result.raw_result, core(casino_core::CoreError::NotPaid));
}

// ── the permission fixes ───────────────────────────────────────────────────────────────────

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_analytics_permission_is_rewritten_to_exactly_the_program_s_members() {
    // devnet's copy, as initialize made it before the readers changed: the old test admin is in
    // it, and the floor is not.
    let analytics = pda(&[b"analytics"]);
    let permission = fixed(casino_core::permission::address(&core_key(&analytics)));
    let test_admin: Pubkey = "GqJs9BAtFcxYGB6z1fsSsnnAsMfY7g971pRNKwVsSLuP".parse().unwrap();
    let (dev, ops) = (fixed(casino_core::ids::DEV_KEY), fixed(casino_core::ids::OPS_KEY));
    let mut data = vec![0u8, 255];
    data.extend_from_slice(analytics.as_ref());
    data.push(1);
    data.extend_from_slice(&5u32.to_le_bytes());
    for member in [program(), vault(), dev, ops, test_admin] {
        data.push(0);
        data.extend_from_slice(member.as_ref());
    }
    let deployed = Account { lamports: SOL, data, owner: acl(), executable: false, rent_epoch: 0 };
    let ix = Instruction::new_with_bytes(
        program(),
        &24u64.to_le_bytes(),
        vec![
            AccountMeta::new_readonly(ops, true),
            AccountMeta::new_readonly(analytics, false),
            AccountMeta::new(permission, false),
            AccountMeta::new_readonly(acl(), false),
        ],
    );
    let accounts = vec![(ops, wallet()), (analytics, books(true)), (permission, deployed), (acl(), builtin(acl(), "fake_acl"))];
    let result = mollusk().process_instruction(&ix, &accounts);
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(calls_to(acl()).len(), 1);
    let (_, after) = result.resulting_accounts.iter().find(|(k, _)| *k == permission).unwrap();
    assert_eq!(after.data[39..].len(), 5 * 33);
    let listed: Vec<(u8, Pubkey)> = after.data[39..].chunks_exact(33).map(|m| (m[0], key(m[1..].try_into().unwrap()))).collect();
    assert_eq!(listed, vec![(0, program()), (0, vault()), (0, dev), (0, ops), (0, fixed(PRIVATE_CASINO))]);
    println!("sync_analytics_permission: {} CU", result.compute_units_consumed);

    // Run again, it finds nothing to change and calls nobody.
    let again = mollusk().process_instruction(&ix, &result.resulting_accounts);
    assert_eq!(again.raw_result, Ok(()));
    assert!(calls_to(acl()).is_empty());
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_s_permission_is_upgraded_without_waiting_for_a_bet() {
    let player = Player::new();
    let house = pda(&[b"house"]);
    let ephemeral_vault = fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID);
    let ix = Instruction::new_with_bytes(
        program(),
        &23u64.to_le_bytes(),
        vec![
            AccountMeta::new_readonly(player.user, false),
            AccountMeta::new_readonly(player.spin, false),
            AccountMeta::new(player.spin_permission(), false),
            AccountMeta::new(house, false),
            AccountMeta::new(ephemeral_vault, false),
            AccountMeta::new_readonly(magic(), false),
            AccountMeta::new_readonly(acl(), false),
        ],
    );
    let read = casino_core::magicblock::MEMBER_READ;
    let accounts = vec![
        (player.user, wallet()),
        (player.spin, player.spin_account(SpinStatus::Rolled, 3)),
        (player.spin_permission(), permission(&player.spin, &[(0, program()), (read, vault()), (read, player.user)])),
        (house, owned(vec![])),
        (ephemeral_vault, wallet()),
        (magic(), builtin(magic(), "fake_magic")),
        (acl(), builtin(acl(), "fake_acl")),
    ];
    let result = mollusk().process_instruction(&ix, &accounts);
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(
        player.permission_after(&result.resulting_accounts),
        vec![(0, program()), (read, vault()), (read, player.user), (read, fixed(PRIVATE_CASINO))]
    );
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!(s.status, SpinStatus::Rolled as u64, "the spin itself is not touched");
}

// ── compute, for the README ────────────────────────────────────────────────────────────────

fn request_bet(player: &Player, bets: Vec<PlaceBet>) -> (Instruction, Vec<(Pubkey, Account)>) {
    let house = pda(&[b"house"]);
    let house_ledger = fixed(casino_core::vault::ledger(&core_key(&house)));
    let receipt = fixed(casino_core::receipt::address(&roulette::ID, &core_key(&player.session)));
    let (ephemeral_vault, magic_context) =
        (fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID), fixed(casino_core::magicblock::MAGIC_CONTEXT_ID));
    let mut data = 16u64.to_le_bytes().to_vec();
    data.extend(borsh::to_vec(&RequestBet { table_id: 0, bets }).unwrap());
    let ix = Instruction::new_with_bytes(
        program(),
        &data,
        vec![
            AccountMeta::new_readonly(player.session, true),
            AccountMeta::new_readonly(player.user, false),
            AccountMeta::new_readonly(pda(&[b"config"]), false),
            AccountMeta::new(house, false),
            AccountMeta::new(receipt, false),
            AccountMeta::new(ephemeral_vault, false),
            AccountMeta::new_readonly(magic(), false),
            AccountMeta::new_readonly(vault(), false),
            AccountMeta::new(house_ledger, false),
            AccountMeta::new(magic_context, false),
        ],
    );
    let accounts = vec![
        (player.session, wallet()),
        (player.user, wallet()),
        (pda(&[b"config"]), shelf()),
        (house, owned(vec![])),
        (receipt, wallet()),
        (ephemeral_vault, wallet()),
        (magic(), builtin(magic(), "fake_magic")),
        (vault(), builtin(vault(), "fake_vault")),
        (house_ledger, wallet()),
        (magic_context, wallet()),
    ];
    (ix, accounts)
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn request_bet_prices_the_layout_and_asks_the_vault_for_exactly_that() {
    let player = Player::fixed();
    for (name, bets) in [("3 bets", layout()), ("16 bets", widest())] {
        let stake: u64 = bets.iter().map(|b| b.amount).sum();
        let (ix, accounts) = request_bet(&player, bets);
        let result = mollusk().process_instruction(&ix, &accounts);
        assert_eq!(result.raw_result, Ok(()));
        let receipts = calls_to(vault());
        assert_eq!(receipts.len(), 1);
        // One movement, player (0) to house (1), of the whole stake in SOL.
        let receipt = &receipts[0];
        assert_eq!(receipt[8..12], 1u32.to_le_bytes());
        assert_eq!(receipt[12..44], [0; 32]);
        assert_eq!(receipt[44..52], stake.to_le_bytes());
        assert_eq!(receipt[52..54], [0, 1]);
        println!("request_bet, {name}: {} CU (the vault's own work not included)", result.compute_units_consumed);
    }
}
