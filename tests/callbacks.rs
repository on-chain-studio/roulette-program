//! The money callbacks, run. `resolve_bet` and `resolve_collect` are what the vault calls back
//! once a receipt has settled — the stake taken, the payout paid — so what they write is what the
//! player owns and what the books say. With them, the two instructions that repair a permission
//! in place, since they call the same programs, the casino floor's view of a spin — the trailer
//! every callback moves along, and the publish the ball's callback schedules — and the table's
//! round: the bet that opens or joins it, the tick that closes it and asks for its ball, and the one
//! callback that lands the ball on every spin in it. They load `target/deploy/roulette.so`, so they
//! need `cargo build-sbf` first, and are ignored otherwise:
//!
//!     cargo build-sbf && cargo test --test callbacks -- --ignored
//!
//! The MagicBlock programs a callback calls into are not here, so four stand-ins take their
//! addresses: a Magic program that creates an ephemeral account the way the rollup does (sized,
//! and handed to the calling program), an ACL program that writes the member list it is given, a
//! vault that takes any receipt, and a VRF program that takes any request. Each records what it was asked, so a test can say which call a
//! callback made and with what. A resize is recorded but not performed: only the real Magic
//! program may change the size of an account another program owns. A task scheduled with the
//! Magic program is recorded, not run: a test fires the round's tick itself, and answers the VRF
//! request the tick made with the accounts it named. The clock reads `NOW`.
//!
//! Compute is printed with `--nocapture`; the README keeps the numbers.

use std::cell::RefCell;

use bytemuck::Zeroable;
use casino_core::analytics::PayoutRow;
use casino_core::observe::{self, Observable};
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
use roulette::instructions::request_bet::RequestBet;
use roulette::instructions::resolve_bet::ResolveBet;
use roulette::instructions::resolve_collect::ResolveCollect;
use roulette::instructions::set_table::SetTable;
use roulette::state::analytics::{self, Analytics, Intake};
use roulette::state::config::{self, Config, TableConfig, INITIAL_TABLES};
use roulette::state::spin::{self, Bet, Spin, SpinStatus, NO_NUMBER};
use roulette::state::table::{self as wheel, Bettors, Phase, Seated, Table, MAX_BETTORS, MAX_SEATED};
use roulette::utils::layout::PlaceBet;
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

fn vrf() -> Pubkey {
    fixed(casino_core::ids::VRF_PROGRAM)
}

fn floor() -> Pubkey {
    fixed(casino_core::ids::FLOOR)
}

fn magic_context() -> Pubkey {
    fixed(casino_core::magicblock::MAGIC_CONTEXT_ID)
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

// The VRF program: any request is taken; the oracle's answer is a separate instruction.
declare_process_instruction!(FakeVrf, STAND_IN_CU, |invoke_context| {
    let context = invoke_context.transaction_context.get_current_instruction_context()?;
    record(vrf(), context.get_instruction_data());
    Ok(())
});

/// The rollup's clock in every test, in unix seconds.
const NOW: i64 = 1_800_000_000;

fn mollusk() -> Mollusk {
    forget_calls();
    let mut m = Mollusk::new(&program(), "roulette");
    m.sysvars.clock.unix_timestamp = NOW;
    let fakes: [(Pubkey, &'static str, BuiltinFunctionRegisterer); 4] = [
        (magic(), "fake_magic", FakeMagic::register),
        (acl(), "fake_acl", FakeAcl::register),
        (vault(), "fake_vault", FakeVault::register),
        (vrf(), "fake_vrf", FakeVrf::register),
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

/// Fresh books: the counters, the per-mint stakes after them, then the referral counters.
fn books() -> Account {
    let mut a = Analytics::zeroed();
    a.discriminator = analytics::DISCRIMINATOR;
    a.version = analytics::VERSION;
    let mut data = bytemuck::bytes_of(&a).to_vec();
    data.resize(Analytics::ACCOUNT_SIZE, 0);
    owned(data)
}

/// The counters, and the per-mint stakes read from the bytes after them.
fn books_after(accounts: &[(Pubkey, Account)]) -> (Analytics, Intake) {
    let (_, account) = accounts.iter().find(|(k, _)| *k == pda(&[b"analytics"])).unwrap();
    let a = *bytemuck::from_bytes::<Analytics>(&account.data[..Analytics::SIZE]);
    let intake = *bytemuck::from_bytes::<Intake>(&account.data[Analytics::SIZE..Analytics::WITH_INTAKE]);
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

    /// A spin at `status` for bet `generation`, last landed on 17 by `[4; 32]`, at table 1's terms,
    /// with the floor's trailer saying the same — its stake and bets, and once the ball is down the
    /// 0.36 the straight-up on 17 pays — and watched by nobody.
    fn spin_account(&self, status: SpinStatus, generation: u64) -> Account {
        self.watched_spin(status, generation, [0; 32])
    }

    /// The same, watched by `observer`.
    fn watched_spin(&self, status: SpinStatus, generation: u64, observer: [u8; 32]) -> Account {
        let mut account = self.body_and_terms(status, generation);
        let body = *bytemuck::from_bytes::<Spin>(&account.data[..Spin::SIZE]);
        let (shown, paid) = match status {
            SpinStatus::Bought => (observe::PENDING, 0),
            SpinStatus::Rolled => (observe::RESULT, 36 * SOL / 100),
            SpinStatus::Collected => (observe::SETTLED, 36 * SOL / 100),
        };
        let trailer = Observable {
            status: shown,
            generation,
            config_id: 1,
            stake: body.stake,
            paid,
            observer,
            result: Spin::shown(&[4; 32], 17),
            bet: body.placed(),
            ..Observable::new(observe::KIND_ROULETTE)
        };
        // The referral section, unlinked, and the quests section, nothing played, between the
        // terms and the trailer.
        let mut section = vec![0u8; casino_core::referral::SIZE + casino_core::quests::SIZE];
        casino_core::referral::Referral::unlinked().write(&mut section, 0).unwrap();
        account.data.extend_from_slice(&section);
        // The markers: nothing scheduled.
        account.data.resize(Spin::ACCOUNT_SIZE - observe::SIZE, 0);
        account.data.extend_from_slice(bytemuck::bytes_of(&trailer));
        account
    }

    /// The spin's first two parts, the body and the terms it was bought at.
    fn body_and_terms(&self, status: SpinStatus, generation: u64) -> Account {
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

    fn trailer_after(&self, accounts: &[(Pubkey, Account)]) -> Option<Observable> {
        let (_, account) = accounts.iter().find(|(k, _)| *k == self.spin).unwrap();
        Observable::read(&account.data)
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
        PlaceBet { kind: roulette_engine::SPLIT, a: 0, b: 2, amount: SOL / 100 },
    ]
}

/// The widest layout a table takes: sixteen spots, each a distinct straight-up.
fn widest() -> Vec<PlaceBet> {
    (0..MAX_BETS as u8).map(|n| PlaceBet { kind: STRAIGHT, a: n, b: 0, amount: SOL / 100 }).collect()
}

// ── the wheel ──────────────────────────────────────────────────────────────────────────────

fn table_key(id: u64) -> Pubkey {
    pda(&[b"table", &id.to_le_bytes()])
}

fn bettors_key(id: u64) -> Pubkey {
    pda(&[b"bettors", &id.to_le_bytes()])
}

fn seated_key(id: u64) -> Pubkey {
    pda(&[b"seated", &id.to_le_bytes()])
}

fn seated_permission(id: u64) -> Pubkey {
    fixed(casino_core::permission::address(&core_key(&seated_key(id))))
}

fn bettors_permission(id: u64) -> Pubkey {
    fixed(casino_core::permission::address(&core_key(&bettors_key(id))))
}

/// A table's two accounts as a test sets them up: the public table and its private list.
#[derive(Clone)]
struct Wheel {
    table: Table,
    bettors: Bettors,
    /// Whether the list's marker is written as it stands. Otherwise the list goes in holding the
    /// marker of the tick the house would have scheduled for the table as it is.
    as_is: bool,
}

impl Wheel {
    /// Round `round` taking bets until `deadline`, with `spins` in it.
    fn betting(id: u64, round: u64, deadline: i64, spins: &[Pubkey]) -> Self {
        let mut w = Self::landed(id, round - 1);
        w.table.round = round;
        w.table.phase = Phase::Betting as u8;
        w.table.deadline = deadline;
        w.table.bettors = spins.len() as u8;
        w.bettors.round = round;
        w.bettors.count = spins.len() as u32;
        for (slot, k) in w.bettors.spins.iter_mut().zip(spins) {
            *slot = k.to_bytes();
        }
        w
    }

    /// Round `round` open at table `id` for another five seconds, nobody in it yet: where every
    /// bet in the tests that are not about the round lands.
    fn open(id: u64) -> Self {
        Self::betting(id, 7, NOW + 5, &[])
    }

    /// The ball of round `round` in the air since now, `deadline` on the table.
    fn spinning(id: u64, round: u64, deadline: i64, spins: &[Pubkey]) -> Self {
        let mut w = Self::betting(id, round, NOW - 1, spins);
        w.table.phase = Phase::Spinning as u8;
        w.table.deadline = deadline;
        w.table.closed_at = NOW as u32;
        w
    }

    /// Round `round` landed by `[4; 32]`, its list still holding a spin of it; nothing open.
    fn landed(id: u64, round: u64) -> Self {
        let mut table = Table::new(id);
        table.round = round;
        let mut bettors = Bettors::new(id);
        bettors.round = round;
        if round > 0 {
            table.land(&[4; 32], NOW - 60);
            table.bettors = 1;
            bettors.count = 1;
            bettors.spins[0] = [0xAB; 32];
        }
        Self { table, bettors, as_is: false }
    }

    fn accounts(&self) -> [(Pubkey, Account); 3] {
        let id = self.table.id;
        let read = casino_core::magicblock::MEMBER_READ;
        [
            (table_key(id), owned({
                let mut data = bytemuck::bytes_of(&self.table).to_vec();
                data.resize(Table::WITH_TERMS, 0);
                data
            })),
            (bettors_key(id), owned({
                let mut bettors = self.bettors;
                if !self.as_is {
                    bettors.mark = tick_mark(id, self.table.round, self.scheduled_for());
                }
                bytemuck::bytes_of(&bettors).to_vec()
            })),
            (bettors_permission(id), permission(&bettors_key(id), &[(0, program()), (read, vault()), (read, fixed(PRIVATE_CASINO))])),
        ]
    }

    /// The deadline the round's task is scheduled for: the table's own, or, with the ball in the
    /// air, the result's end as the close set it.
    fn scheduled_for(&self) -> i64 {
        match self.table.phase() {
            Phase::Spinning => self.table.closed_at as i64 + roulette::constants::SPIN_SECS + roulette::constants::RESULT_SECS,
            _ => self.table.deadline,
        }
    }

    /// The list with no marker on it: nothing scheduled.
    fn unmarked(mut self) -> Self {
        self.bettors.mark = [0; 32];
        self.as_is = true;
        self
    }

    /// A table nobody has bet at yet: no accounts, the addresses as the rollup leaves them.
    fn none(id: u64) -> [(Pubkey, Account); 3] {
        [(table_key(id), Player::no_spin()), (bettors_key(id), Player::no_spin()), (bettors_permission(id), no_permission())]
    }

    fn after(id: u64, accounts: &[(Pubkey, Account)]) -> Self {
        let find = |k: Pubkey| &accounts.iter().find(|(key, _)| *key == k).unwrap().1.data;
        Self {
            table: *bytemuck::from_bytes::<Table>(&find(table_key(id))[..Table::SIZE]),
            bettors: *bytemuck::from_bytes::<Bettors>(&find(bettors_key(id))[..Bettors::SIZE]),
            as_is: true,
        }
    }
}

fn resolve_bet(player: &Player, table_id: u64, bets: Vec<PlaceBet>, signed: bool) -> Instruction {
    let mut data = 17u64.to_le_bytes().to_vec();
    let args = ResolveBet { human: core_key(&player.user), table_id, consenter: core_key(&player.session), bets, referrer: casino_core::referral::Referrer(None) };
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
            AccountMeta::new(table_key(table_id), false),
            AccountMeta::new(bettors_key(table_id), false),
            AccountMeta::new(bettors_permission(table_id), false),
            AccountMeta::new(magic_context(), false),
        ],
    )
}

/// The table a `resolve_bet` names, read off its arguments: after the discriminator and the human.
fn table_of(instruction: &Instruction) -> u64 {
    u64::from_le_bytes(instruction.data[40..48].try_into().unwrap())
}

/// The bet's accounts, at a table whose round is open ([`Wheel::open`]).
fn bet_accounts(instruction: &Instruction, spin: Account, permission: Account, books: Account) -> Vec<(Pubkey, Account)> {
    at_wheel(instruction, spin, permission, books, Wheel::open(table_of(instruction)).accounts())
}

fn at_wheel(instruction: &Instruction, spin: Account, permission: Account, books: Account, wheel: [(Pubkey, Account); 3]) -> Vec<(Pubkey, Account)> {
    let k = |i: usize| instruction.accounts[i].pubkey;
    let mut accounts = vec![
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
    ];
    accounts.extend(wheel);
    accounts.push((k(13), wallet()));
    accounts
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
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, Player::no_spin(), no_permission(), books()));
    assert_eq!(result.raw_result, Ok(()));

    let created = calls_to(magic());
    assert_eq!(created.len(), 1, "one create, nothing else");
    assert_eq!(created[0][..4], 12u32.to_le_bytes());
    assert_eq!(created[0][4..8], (Spin::ACCOUNT_SIZE as u32).to_le_bytes(), "created at the full size, terms and trailer included");

    let (s, terms, size) = player.spin_after(&result.resulting_accounts);
    assert_eq!(size, Spin::ACCOUNT_SIZE);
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
    assert_eq!(
        player.trailer_after(&result.resulting_accounts),
        Some(Observable {
            status: observe::PENDING,
            generation: 1,
            round: 7,
            config_id: 0,
            stake: SOL / 10 + SOL / 50 + SOL / 100,
            paid: 0,
            result: Spin::shown(&[0; 32], NO_NUMBER),
            bet: s.placed(),
            ..Observable::new(observe::KIND_ROULETTE)
        }),
        "staked, no ball, nothing paid, and nobody watching"
    );
    // Where the chips sit, byte for byte, in the order they were placed.
    let bet = player.trailer_after(&result.resulting_accounts).unwrap().bet;
    let mut placed = vec![3u8];
    for b in layout() {
        placed.extend_from_slice(&[b.kind, b.a, b.b]);
        placed.extend_from_slice(&b.amount.to_le_bytes());
    }
    assert_eq!(bet[..34], placed[..]);
    assert!(bet[34..].iter().all(|b| *b == 0));

    // Private from birth: the player, the vault and the floor read it; nobody else.
    let read = casino_core::magicblock::MEMBER_READ;
    assert_eq!(
        player.permission_after(&result.resulting_accounts),
        vec![(0, program()), (read, vault()), (read, player.user), (read, fixed(PRIVATE_CASINO))]
    );

    let (a, intake) = books_after(&result.resulting_accounts);
    assert_eq!(a.lamports_in, s.stake);
    assert_eq!(a.spins_placed[0], 1);
    assert_eq!(row(&intake.stakes, [0; 32]), s.stake, "SOL's stake, on SOL's row");
    println!("resolve_bet, creating the spin, 3 bets: {} CU", result.compute_units_consumed);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_live_spin_is_never_reused() {
    // A second stake settling over a bet that is not paid out yet fails — and the vault unwinds
    // the whole settle with it, so the player is not charged.
    let player = Player::new();
    for status in [SpinStatus::Bought, SpinStatus::Rolled] {
        let ix = resolve_bet(&player, 0, layout(), true);
        let result = mollusk().process_instruction(
            &ix,
            &bet_accounts(&ix, player.spin_account(status, 3), player.full_permission(), books()),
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
        &bet_accounts(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books()),
    );
    assert_eq!(result.raw_result, Ok(()));
    assert!(calls_to(magic()).is_empty(), "the account is reused, not created or resized");
    assert!(calls_to(acl()).is_empty(), "a permission that already names everyone is left alone");

    let (s, terms, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!(s.generation, 4, "the next bet the account carries");
    assert_eq!(s.status, SpinStatus::Bought as u64);
    assert_eq!(s.table_id, 0);
    assert_eq!((s.number, s.seed), (17, [4; 32]), "the last result stays readable until this ball lands");
    assert_eq!(s.count, 3);
    assert_eq!(terms, table().build_for_test(), "table 0's terms replace table 1's");
    let trailer = player.trailer_after(&result.resulting_accounts).unwrap();
    assert_eq!((trailer.kind, trailer.status), (observe::KIND_ROULETTE, observe::PENDING));
    assert_eq!((trailer.generation, trailer.round, trailer.config_id), (4, 7, 0), "the table's round");
    assert_eq!(s.round, 7, "in the round open at the table");
    assert_eq!(trailer.result, Spin::shown(&[4; 32], 17), "the floor keeps showing the last ball too");
    assert_eq!((trailer.stake, trailer.paid), (s.stake, 0), "this bet's chips, and the last bet's payout gone");
    assert_eq!(trailer.bet, s.placed(), "this bet's layout over the last");
    assert_eq!(trailer.bet[0], 3);
    println!("resolve_bet, reusing the spin, 3 bets: {} CU", result.compute_units_consumed);

    let ix = resolve_bet(&player, 0, widest(), true);
    let result = mollusk().process_instruction(
        &ix,
        &bet_accounts(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books()),
    );
    assert_eq!(result.raw_result, Ok(()));
    let trailer = player.trailer_after(&result.resulting_accounts).unwrap();
    assert_eq!((trailer.stake, trailer.bet[0]), (16 * SOL / 100, 16));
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
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, player.spin_account(SpinStatus::Collected, 3), old, books()));
    assert_eq!(result.raw_result, Ok(()));
    let updates = calls_to(acl());
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0][..8], 7u64.to_le_bytes(), "an update in place, never a close and create");
    assert_eq!(
        player.permission_after(&result.resulting_accounts),
        vec![(0, program()), (7, vault()), (9, player.user), (casino_core::magicblock::MEMBER_READ, fixed(PRIVATE_CASINO))]
    );
}

// ── the floor's view ───────────────────────────────────────────────────────────────────────

/// A casino floor station, as the floor owns one.
fn station() -> Account {
    Account { lamports: SOL, data: vec![6; 112], owner: floor(), executable: false, rent_epoch: 0 }
}

/// `instruction` with `extra` named after its own accounts, as a settle forwards a station.
fn naming(mut instruction: Instruction, extra: &[(Pubkey, bool)]) -> Instruction {
    instruction.accounts.extend(extra.iter().map(|(k, writable)| AccountMeta { pubkey: *k, is_signer: false, is_writable: *writable }));
    instruction
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_bet_names_no_station_to_watch_it() {
    // The floor reads a spin's trailer itself; a bet no longer registers a station to be told.
    // An account named after the settle's own is ignored unless it is the table's seated list.
    let player = Player::fixed();
    let place = |spin: Account, extra: Option<(Pubkey, Account)>| {
        let ix = resolve_bet(&player, 0, layout(), true);
        let ix = naming(ix, &extra.iter().map(|(k, _)| (*k, false)).collect::<Vec<_>>());
        let mut accounts = bet_accounts(&ix, spin, player.full_permission(), books());
        accounts.extend(extra);
        let result = mollusk().process_instruction(&ix, &accounts);
        assert_eq!(result.raw_result, Ok(()));
        assert!(magic_calls(6).is_empty(), "nothing scheduled for the floor");
        player.trailer_after(&result.resulting_accounts).unwrap().observer
    };
    let not_the_floor = Account { owner: Pubkey::new_unique(), ..station() };
    for (what, account) in [("a floor station", station()), ("another program's account", not_the_floor), ("a wallet", wallet())] {
        assert_eq!(place(player.spin_account(SpinStatus::Collected, 3), Some((Pubkey::new_unique(), account))), [0; 32], "{what}");
    }
    // A spin that still names a station from an earlier build stops naming it with its next bet.
    assert_eq!(place(player.watched_spin(SpinStatus::Collected, 3, [9; 32]), None), [0; 32]);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_vrf_request_goes_only_to_magicblock_s_vrf_on_its_queue() {
    // The house signs the request: any other program named as the VRF would act with its
    // signature (proven against slots on devnet, 2026-11-14). The queue, the slot hashes and the
    // system program are pinned with it. Refused before anything is read.
    let wrong = custom_program_id();
    let w = Wheel::betting(0, 9, NOW, &[Pubkey::new_unique()]);
    for at in [6usize, 7, 8, 9] {
        let mut ix = own_tick(0, 9, NOW);
        ix.accounts[at].pubkey = Pubkey::new_unique();
        let result = mollusk().process_instruction(&ix, &named(&ix, &w.accounts()));
        assert_eq!(result.raw_result, wrong, "tick, account {at}");
        assert!(calls_to(vrf()).is_empty());
    }
}

/// The open round's wheel at table 0 (round 7), its terms copied as `terms`.
fn wheel_with_terms(round: u64, terms: TableConfig) -> [(Pubkey, Account); 3] {
    let mut w = Wheel::open(0).accounts();
    let kept = wheel::RoundTerms { round, terms };
    w[0].1.data[Table::SIZE..Table::WITH_TERMS].copy_from_slice(bytemuck::bytes_of(&kept));
    w
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_round_is_played_under_the_terms_its_first_bet_copied() {
    let player = Player::fixed();
    let bet = |w: [(Pubkey, Account); 3]| {
        let ix = resolve_bet(&player, 0, layout(), true);
        mollusk().process_instruction(&ix, &at_wheel(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books(), w))
    };
    let shelf_terms = table().build_for_test();

    // The round's first bet copies the shelf's terms onto the table, and is stamped with them.
    let result = bet(Wheel::open(0).accounts());
    assert_eq!(result.raw_result, Ok(()));
    let (_, account) = result.resulting_accounts.iter().find(|(k, _)| *k == table_key(0)).unwrap();
    let kept: wheel::RoundTerms = bytemuck::pod_read_unaligned(&account.data[Table::SIZE..Table::WITH_TERMS]);
    assert_eq!((kept.round, kept.terms), (7, shelf_terms));
    assert_eq!(player.spin_after(&result.resulting_accounts).1, shelf_terms);

    // Re-tuned on the shelf mid-round: the round keeps its copy. A tighter copy refuses what the
    // shelf would now take, and a bet is stamped with the copy, not the shelf.
    let tighter = TableConfig { max_bet: SOL / 20, ..shelf_terms };
    assert_eq!(bet(wheel_with_terms(7, tighter)).raw_result, custom(roulette::error::GameError::BetOutOfLimits as u32));
    let looser = TableConfig { max_payout: 15 * SOL, ..shelf_terms };
    let result = bet(wheel_with_terms(7, looser));
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(player.spin_after(&result.resulting_accounts).1, looser, "stamped with the round's terms");

    // A copy from an earlier round is replaced by the shelf's.
    let result = bet(wheel_with_terms(6, tighter));
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(player.spin_after(&result.resulting_accounts).1, shelf_terms);

    // A round kept to another mint takes no chips `RequestBet` moved in the shelf's.
    let token = TableConfig { mint: [7; 32], ..shelf_terms };
    assert_eq!(bet(wheel_with_terms(7, token)).raw_result, custom(roulette::error::GameError::InvalidTable as u32));
}

fn custom_program_id() -> Result<(), InstructionError> {
    Err(InstructionError::IncorrectProgramId)
}

/// The accounts a VRF request asks its callback to be called with: (key, signer, writable).
fn callback_accounts_of(request: &[u8]) -> Vec<(Pubkey, bool, bool)> {
    // discriminator 8, caller seed 32, program 32, callback discriminator 4 + 8, then the metas.
    let count = u32::from_le_bytes(request[84..88].try_into().unwrap()) as usize;
    request[88..88 + count * 34].chunks_exact(34).map(|m| (key(m[..32].try_into().unwrap()), m[32] == 1, m[33] == 1)).collect()
}

/// A task the Magic program was asked to schedule: id, interval, iterations, and its one
/// instruction's program, accounts (key, signer, writable) and data.
struct Task {
    id: u64,
    interval: u64,
    iterations: u64,
    program: Pubkey,
    accounts: Vec<(Pubkey, bool, bool)>,
    data: Vec<u8>,
}

/// The house's payouts scheduled since the last reset, leaving out the round's own ticks.
fn pays() -> Vec<Task> {
    magic_calls(6).iter().map(|c| scheduled(c)).filter(|t| t.program == program() && t.data[..8] == 31u64.to_le_bytes()).collect()
}

/// The round's own ticks scheduled: (task id, interval, fires, round).
fn ticks_scheduled() -> Vec<(u64, u64, u64, u64)> {
    magic_calls(6)
        .iter()
        .map(|c| scheduled(c))
        .filter(|t| t.program == program() && t.data[..8] == 25u64.to_le_bytes())
        .map(|t| (t.id, t.interval, t.iterations, u64::from_le_bytes(t.data[8..16].try_into().unwrap())))
        .collect()
}

fn scheduled(call: &[u8]) -> Task {
    let u64_at = |at: usize| u64::from_le_bytes(call[at..at + 8].try_into().unwrap());
    assert_eq!(call[..4], 6u32.to_le_bytes(), "a schedule");
    assert_eq!(u64_at(28), 1, "one instruction");
    let program = key(call[36..68].try_into().unwrap());
    let count = u64_at(68) as usize;
    let accounts = call[76..76 + count * 34].chunks_exact(34).map(|m| (key(m[..32].try_into().unwrap()), m[32] == 1, m[33] == 1)).collect();
    let data_at = 76 + count * 34;
    let len = u64_at(data_at) as usize;
    Task { id: u64_at(4), interval: u64_at(12), iterations: u64_at(20), program, accounts, data: call[data_at + 8..data_at + 8 + len].to_vec() }
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_watched_ball_lands_on_the_trailer_and_schedules_its_payout_alone() {
    let player = Player::fixed();
    let seat = Pubkey::new_unique();
    let randomness = [0x5a; 32];
    let result = landed_alone(&player, waiting(&player, 0, 9, seat.to_bytes()), randomness);
    assert_eq!(result.raw_result, Ok(()));

    let number = roulette_engine::spin(&randomness);
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!((s.number, s.status), (number, SpinStatus::Rolled as u64));
    let trailer = player.trailer_after(&result.resulting_accounts).unwrap();
    assert_eq!((trailer.status, trailer.round, trailer.generation), (observe::RESULT, 9, 3));
    assert_eq!(trailer.result, Spin::shown(&randomness, number), "the seed, then the pocket");
    let wagers: Vec<_> = s.wagers().collect();
    assert_eq!(trailer.paid, roulette_engine::payout(&wagers, number).unwrap(), "what the layout pays there");
    assert_eq!((trailer.stake, trailer.bet), (s.stake, s.placed()), "the chips stay where they were");
    assert_eq!(trailer.observer, seat.to_bytes(), "still watched, until the next bet says otherwise");

    assert_eq!(magic_calls(6).len(), 1, "one task: the spin's payout. The floor reads the trailer itself");
    assert_eq!(pays().len(), 1);
    println!("callback_round, one spin, watched: {} CU", result.compute_units_consumed);
}

/// The answer `randomness` for round 9 of table 0, landing on `spin`: `player`'s, and the one spin
/// in the round.
fn landed_alone(player: &Player, spin: Account, randomness: [u8; 32]) -> mollusk_svm::result::InstructionResult {
    let ix = callback_round(0, 9, randomness, &[player.spin]);
    let mut accounts = Wheel::spinning(0, 9, NOW + 5, &[player.spin]).accounts().to_vec();
    accounts.push((player.spin, spin));
    mollusk().process_instruction(&ix, &named(&ix, &accounts))
}

/// A seed the ball lands on `pocket` by.
fn landing_on(pocket: u8) -> [u8; 32] {
    (0..=u16::MAX).map(|i| {
        let mut seed = [0; 32];
        seed[..2].copy_from_slice(&i.to_le_bytes());
        seed
    })
    .find(|seed| roulette_engine::spin(seed) == pocket)
    .unwrap()
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_ball_s_callback_shows_what_the_layout_pays_where_it_landed() {
    // The spin's layout is 0.1 on red and 0.01 straight-up on 17. 17 is black: the straight-up
    // pays 0.36, red loses. 32 is red: red pays 0.2. Zero pays nothing.
    let player = Player::fixed();
    for (pocket, paid) in [(17u8, 36 * SOL / 100), (32, 2 * SOL / 10), (0, 0)] {
        let result = landed_alone(&player, waiting(&player, 0, 9, [0; 32]), landing_on(pocket));
        assert_eq!(result.raw_result, Ok(()));
        let trailer = player.trailer_after(&result.resulting_accounts).unwrap();
        assert_eq!((trailer.status, trailer.result[32], trailer.paid), (observe::RESULT, pocket, paid), "{pocket}");
        assert_eq!(trailer.stake, SOL / 10 + SOL / 100);
    }

    // The widest layout, for the cost: sixteen straight-ups, each priced where the ball lands.
    let mut spin = waiting(&player, 0, 9, [0; 32]);
    {
        let s = bytemuck::from_bytes_mut::<Spin>(&mut spin.data[..Spin::SIZE]);
        s.count = MAX_BETS as u8;
        for (n, slot) in s.bets.iter_mut().enumerate() {
            *slot = Bet { amount: SOL / 100, kind: STRAIGHT, a: n as u8, b: 0, _pad: [0; 5] };
        }
    }
    let result = landed_alone(&player, spin, landing_on(5));
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(player.trailer_after(&result.resulting_accounts).unwrap().paid, 36 * SOL / 100);
    println!("callback_round, one spin of 16 bets, unwatched: {} CU", result.compute_units_consumed);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_from_another_version_or_of_another_player_is_refused() {
    let player = Player::new();
    let ix = resolve_bet(&player, 0, layout(), true);

    let stranger = Player { user: Pubkey::new_unique(), session: player.session, spin: player.spin };
    let result = mollusk().process_instruction(
        &ix,
        &bet_accounts(&ix, stranger.spin_account(SpinStatus::Collected, 3), player.full_permission(), books()),
    );
    assert_eq!(result.raw_result, core(casino_core::CoreError::Unauthorized));

    // Today's version at another size, or another discriminator, is not a spin as this program
    // writes one: never bet on, and never resized — the version decides, not the size.
    let mut not_a_spin = player.spin_account(SpinStatus::Collected, 3);
    not_a_spin.data[..8].copy_from_slice(&99u64.to_le_bytes());
    let mut longer = player.spin_account(SpinStatus::Collected, 3);
    longer.data.extend_from_slice(&[0; 16]);
    let mut shorter = player.spin_account(SpinStatus::Collected, 3);
    shorter.data.truncate(Spin::WITH_TERMS);
    for (what, account) in [("another discriminator", not_a_spin), ("longer", longer), ("shorter", shorter)] {
        let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, account, player.full_permission(), books()));
        assert_eq!(result.raw_result, Err(InstructionError::InvalidAccountData), "{what}");
        assert!(calls_to(magic()).is_empty(), "{what}: never resized");
    }
}

/// The Magic program's tag for resizing an ephemeral account (12 creates one).
const RESIZE: u32 = 13;

/// The Magic program's resizes asked for since the last reset: the sizes.
fn resizes() -> Vec<u32> {
    magic_calls(RESIZE).iter().map(|c| u32::from_le_bytes(c[4..8].try_into().unwrap())).collect()
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_of_an_earlier_version_is_carried_over_with_everything_on_it() {
    use roulette::migrations::markers::UNVERSIONED_SPIN;
    let player = Player::new();
    let ix = resolve_bet(&player, 0, layout(), true);
    let older = |account: &mut Account| account.data[8..16].copy_from_slice(&UNVERSIONED_SPIN.to_le_bytes());
    let bet = |spin: Account| {
        let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, spin, player.full_permission(), books()));
        let data = result.resulting_accounts.iter().find(|(k, _)| *k == player.spin).map(|(_, a)| a.data.clone()).unwrap();
        (result.raw_result.clone(), data)
    };
    assert_ne!(spin::VERSION, UNVERSIONED_SPIN);

    // Today's size already: nothing to grow, only the version to write. Whatever state the spin
    // was in — paid, waiting for its ball, landed and unpaid — and whatever its player is owed
    // as a referrer, the bet meets exactly what it would on the same spin of today's version.
    for status in [SpinStatus::Collected, SpinStatus::Bought, SpinStatus::Rolled] {
        let today = referred(player.spin_account(status, 3), None, CUT, 3 * CUT);
        let mut old = today.clone();
        older(&mut old);
        let (expected, carried) = (bet(today), bet(old.clone()));
        assert!(resizes().is_empty());
        assert_eq!(carried.0, expected.0, "{status:?}");
        if carried.0.is_err() {
            // Refused as today's would be: the transaction fails and the old spin stands.
            assert_eq!(carried.1, old.data, "{status:?}");
            continue;
        }
        assert_eq!(status, SpinStatus::Collected, "only a paid spin takes a new bet");
        assert_eq!(carried.1, expected.1, "{status:?}");
        let section = bytemuck::pod_read_unaligned::<casino_core::referral::Referral>(&carried.1[Spin::REFERRAL_AT..Spin::QUESTS_AT]);
        assert_eq!((section.owed, section.earned), (CUT, 3 * CUT), "what its player is owed stays");
    }

    // A size from before the markers: the house is asked to bring it to today's first. (The
    // stand-in records a resize without doing it, so the bet cannot go on from here.)
    let mut shorter = player.spin_account(SpinStatus::Collected, 3);
    older(&mut shorter);
    shorter.data.drain(Spin::MARKERS_AT..Spin::ACCOUNT_SIZE - observe::SIZE);
    assert_eq!(shorter.data.len(), 904);
    let _ = bet(shorter);
    assert_eq!(resizes(), vec![Spin::ACCOUNT_SIZE as u32]);
    forget_calls();

    // The oldest, from before referrals: body and terms, then the trailer. It is carried over too.
    let mut oldest = player.spin_account(SpinStatus::Rolled, 3);
    older(&mut oldest);
    oldest.data.drain(Spin::REFERRAL_AT..Spin::ACCOUNT_SIZE - observe::SIZE);
    assert_eq!(oldest.data.len(), 824);
    let _ = bet(oldest);
    assert_eq!(resizes(), vec![Spin::ACCOUNT_SIZE as u32]);
    forget_calls();

    // A spin that cannot be told is refused and left as it is: a size no build wrote, or a
    // version that is neither today's nor the one from before.
    let mut odd = player.spin_account(SpinStatus::Rolled, 3);
    older(&mut odd);
    odd.data.truncate(Spin::WITH_TERMS + 1);
    let (result, data) = bet(odd.clone());
    assert_eq!((result, data), (Err(InstructionError::InvalidAccountData), odd.data));
    let mut unknown = player.spin_account(SpinStatus::Rolled, 3);
    unknown.data[8..16].copy_from_slice(&(spin::VERSION + 1).to_le_bytes());
    let (result, data) = bet(unknown.clone());
    assert_eq!((result, data), (Err(InstructionError::InvalidAccountData), unknown.data));
    assert!(resizes().is_empty());
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_list_from_before_its_layouts_were_numbered_is_stamped_and_grown_only_then() {
    use roulette::migrations::markers::UNVERSIONED_LIST;
    let player = Player::new();
    let ix = resolve_bet(&player, 0, layout(), true);
    let bet_at = |list: Account| {
        let mut wheel = Wheel::open(0).accounts();
        wheel[1].1 = list;
        let result = mollusk().process_instruction(&ix, &at_wheel(&ix, Player::no_spin(), no_permission(), books(), wheel));
        (result.raw_result.clone(), result.resulting_accounts.iter().find(|(k, _)| *k == bettors_key(0)).map(|(_, a)| a.data.clone()).unwrap())
    };
    let full = Wheel::open(0).accounts()[1].1.clone();
    assert_ne!(wheel::BETTORS_VERSION, UNVERSIONED_LIST);

    // Unnumbered and already today's size: stamped, nothing grown, and the bet joins the round.
    let mut unnumbered = full.clone();
    unnumbered.data[8..16].copy_from_slice(&UNVERSIONED_LIST.to_le_bytes());
    let (result, data) = bet_at(unnumbered.clone());
    assert_eq!(result, Ok(()));
    assert!(resizes().is_empty());
    let b = bytemuck::from_bytes::<Bettors>(&data[..Bettors::SIZE]);
    assert_eq!((b.version, b.count), (wheel::BETTORS_VERSION, 1));

    // Unnumbered and short of the tick's marker: the house is asked to grow it to today's size.
    let mut short = unnumbered;
    short.data.truncate(Bettors::SIZE - 32);
    let _ = bet_at(short);
    assert_eq!(resizes(), vec![Bettors::SIZE as u32]);

    // A list that says today's version is left alone whatever its size: never grown by guess.
    let mut odd = full;
    odd.data.truncate(Bettors::SIZE - 32);
    let (result, _) = bet_at(odd);
    assert!(result.is_err());
    assert!(resizes().is_empty());
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn only_the_vault_s_authority_settles_a_stake() {
    let player = Player::new();
    let ix = resolve_bet(&player, 0, layout(), false);
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, Player::no_spin(), no_permission(), books()));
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
    let result = mollusk().process_instruction(&ix, &bet_accounts(&ix, Player::no_spin(), no_permission(), books()));
    assert_eq!(result.raw_result, custom(roulette::error::GameError::BetOutOfLimits as u32));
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
    let mut accounts = bet_accounts(&ix, Player::no_spin(), no_permission(), books());
    accounts[2].1 = shelf_with_token;
    let result = mollusk().process_instruction(&ix, &accounts);
    assert_eq!(result.raw_result, Ok(()));
    let (a, intake) = books_after(&result.resulting_accounts);
    assert_eq!(a.lamports_in, 0);
    assert_eq!(a.spins_placed[0], 1);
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
        let mut spin = player.watched_spin(SpinStatus::Rolled, 3, [9; 32]);
        spin.data[std::mem::offset_of!(Spin, number)] = number;
        let ix = resolve_collect(&player);
        let result = mollusk().process_instruction(&ix, &collect_accounts(&ix, spin, books()));
        assert_eq!(result.raw_result, Ok(()), "{number}");
        let (s, _, _) = player.spin_after(&result.resulting_accounts);
        assert_eq!(s.status, SpinStatus::Collected as u64);
        assert_eq!(s.number, number, "the result stays on the spin");
        let trailer = player.trailer_after(&result.resulting_accounts).unwrap();
        assert_eq!((trailer.status, trailer.paid), (observe::SETTLED, paid), "{number}: what the vault was asked to pay");
        assert_eq!(trailer.stake, SOL / 10 + SOL / 100);
        assert_eq!(trailer.observer, [9; 32], "the station keeps showing it until the next bet");
        assert_eq!(trailer.result, Spin::shown(&[4; 32], 17), "the result stays on show");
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
    for status in [SpinStatus::Collected, SpinStatus::Bought] {
        let result = mollusk().process_instruction(&ix, &collect_accounts(&ix, player.spin_account(status, 3), books()));
        assert_eq!(result.raw_result, core(casino_core::CoreError::WrongStatus), "{status:?}");
    }

    let first = mollusk().process_instruction(&ix, &collect_accounts(&ix, player.spin_account(SpinStatus::Rolled, 3), books()));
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
    let result = mollusk().process_instruction(&ix, &collect_accounts(&ix, stranger.spin_account(SpinStatus::Rolled, 3), books()));
    assert_eq!(result.raw_result, core(casino_core::CoreError::Unauthorized));

    let mut unsigned = resolve_collect(&player);
    unsigned.accounts[1].is_signer = false;
    let result = mollusk().process_instruction(&unsigned, &collect_accounts(&unsigned, player.spin_account(SpinStatus::Rolled, 3), books()));
    assert_eq!(result.raw_result, core(casino_core::CoreError::NotPaid));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_paid_spin_counts_for_the_player_s_quests_and_only_the_verifier_is_answered() {
    use casino_core::quests::Quests;
    let player = Player::new();
    let verifier = Pubkey::new_from_array(casino_core::ids::QUEST_VERIFIER.to_bytes());
    let ask = |signer: Pubkey, times: u64, days: u8, spin: &Account| {
        let mut data = roulette::RouletteInstruction::PLAYED_ENOUGH.to_le_bytes().to_vec();
        data.extend_from_slice(player.user.as_ref());
        data.extend_from_slice(&times.to_le_bytes());
        data.push(days);
        let ix = Instruction::new_with_bytes(program(), &data, vec![AccountMeta::new_readonly(signer, true), AccountMeta::new_readonly(player.spin, false)]);
        mollusk().process_instruction(&ix, &[(signer, wallet()), (player.spin, spin.clone())]).raw_result
    };
    let no = custom(roulette::error::GameError::NotPlayed as u32);

    // A bet down, its ball landed, is nothing played until it is paid.
    let rolled = player.spin_account(SpinStatus::Rolled, 3);
    assert_eq!(ask(verifier, 1, 0, &rolled), no);
    let ix = resolve_collect(&player);
    let paid = mollusk().process_instruction(&ix, &collect_accounts(&ix, rolled, books()));
    assert_eq!(paid.raw_result, Ok(()));
    let spin = &paid.resulting_accounts.iter().find(|(k, _)| *k == player.spin).unwrap().1;
    let quests = Quests::read(&spin.data, Spin::QUESTS_AT).unwrap();
    assert_eq!((quests.plays, quests.days.count_ones()), (1, 1));

    assert_eq!(ask(verifier, 1, 1, spin), Ok(()));
    assert_eq!(ask(verifier, 2, 0, spin), no);
    assert_eq!(ask(verifier, 0, 2, spin), no);
    assert_eq!(ask(Pubkey::new_unique(), 0, 0, spin), core(casino_core::CoreError::Unauthorized));
    assert_eq!(ask(verifier, 0, 0, &Account::default()), no, "no spin, nothing played");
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
    // An earlier copy named the dev key and a test admin as readers; the rewrite names the two
    // ops keys and the floor, and nobody else.
    let (old_dev, ops, casino_admin) = (fixed(casino_core::ids::DEV_KEY), fixed(casino_core::ids::OPS_KEY), fixed(casino_core::ids::CASINO_ADMIN));
    let mut data = vec![0u8, 255];
    data.extend_from_slice(analytics.as_ref());
    data.push(1);
    data.extend_from_slice(&5u32.to_le_bytes());
    for member in [program(), vault(), old_dev, ops, test_admin] {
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
    let accounts = vec![(ops, wallet()), (analytics, books()), (permission, deployed), (acl(), builtin(acl(), "fake_acl"))];
    let result = mollusk().process_instruction(&ix, &accounts);
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(calls_to(acl()).len(), 1);
    let (_, after) = result.resulting_accounts.iter().find(|(k, _)| *k == permission).unwrap();
    assert_eq!(after.data[39..].len(), 5 * 33);
    let listed: Vec<(u8, Pubkey)> = after.data[39..].chunks_exact(33).map(|m| (m[0], key(m[1..].try_into().unwrap()))).collect();
    assert_eq!(listed, vec![(0, program()), (0, vault()), (0, ops), (0, casino_admin), (0, fixed(PRIVATE_CASINO))]);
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

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_house_signs_for_a_permission_only_into_the_magic_program_and_its_vault() {
    // The permission program invokes whatever Magic program it is handed, with the payer's
    // signature — the house's. So a permission that has something to add is the one moment a
    // caller could name another program there: it is refused before the permission program runs.
    let player = Player::new();
    let house = pda(&[b"house"]);
    let real_vault = fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID);
    let read = casino_core::magicblock::MEMBER_READ;
    let upgrade = |ephemeral_vault: Pubkey, magic_program: Pubkey, held: Account| {
        let ix = Instruction::new_with_bytes(
            program(),
            &23u64.to_le_bytes(),
            vec![
                AccountMeta::new_readonly(player.user, false),
                AccountMeta::new_readonly(player.spin, false),
                AccountMeta::new(player.spin_permission(), false),
                AccountMeta::new(house, false),
                AccountMeta::new(ephemeral_vault, false),
                AccountMeta::new_readonly(magic_program, false),
                AccountMeta::new_readonly(acl(), false),
            ],
        );
        let accounts = vec![
            (player.user, wallet()),
            (player.spin, player.spin_account(SpinStatus::Rolled, 3)),
            (player.spin_permission(), held),
            (house, owned(vec![])),
            (ephemeral_vault, wallet()),
            (magic_program, builtin(magic(), "fake_magic")),
            (acl(), builtin(acl(), "fake_acl")),
        ];
        forget_calls();
        mollusk().process_instruction(&ix, &accounts).raw_result
    };
    // Both ways the permission program is reached: one member short, and no permission at all.
    let short = || permission(&player.spin, &[(0, program()), (read, vault()), (read, player.user)]);
    for held in [short(), no_permission()] {
        assert_eq!(upgrade(real_vault, Pubkey::new_unique(), held.clone()), Err(InstructionError::IncorrectProgramId));
        assert!(calls_to(acl()).is_empty());
        assert_eq!(upgrade(Pubkey::new_unique(), magic(), held.clone()), Err(InstructionError::InvalidArgument));
        assert!(calls_to(acl()).is_empty());
        assert_eq!(upgrade(real_vault, magic(), held), Ok(()));
        assert_eq!(calls_to(acl()).len(), 1);
    }

    // The same in a bet's settle, which brings the spin's permission up as it goes.
    let ix = resolve_bet(&player, 0, layout(), true);
    let mut accounts = bet_accounts(&ix, player.spin_account(SpinStatus::Collected, 3), short(), books());
    let other = Pubkey::new_unique();
    let mut ix = ix;
    for meta in ix.accounts.iter_mut().filter(|meta| meta.pubkey == magic()) {
        meta.pubkey = other;
    }
    for (key, _) in accounts.iter_mut().filter(|(key, _)| *key == magic()) {
        *key = other;
    }
    forget_calls();
    assert_eq!(mollusk().process_instruction(&ix, &accounts).raw_result, Err(InstructionError::IncorrectProgramId));
    assert!(calls_to(acl()).is_empty());
}

// ── compute, for the README ────────────────────────────────────────────────────────────────

fn request_bet(player: &Player, bets: Vec<PlaceBet>) -> (Instruction, Vec<(Pubkey, Account)>) {
    let house = pda(&[b"house"]);
    let house_ledger = fixed(casino_core::vault::ledger(&core_key(&house)));
    let receipt = fixed(casino_core::receipt::address(&roulette::ID, &core_key(&player.session)));
    let (ephemeral_vault, magic_context) =
        (fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID), fixed(casino_core::magicblock::MAGIC_CONTEXT_ID));
    let mut data = 16u64.to_le_bytes().to_vec();
    data.extend(borsh::to_vec(&RequestBet { table_id: 0, bets, referrer: casino_core::referral::Referrer(None) }).unwrap());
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

// ── the table's round ──────────────────────────────────────────────────────────────────────

/// What the stand-in Magic program was asked, by its tag: 12 create, 13 resize, 6 schedule a
/// task.
fn magic_calls(tag: u32) -> Vec<Vec<u8>> {
    calls_to(magic()).into_iter().filter(|c| c[..4] == tag.to_le_bytes()).collect()
}

fn instruction_of(ix: casino_core::chain::Instruction) -> Instruction {
    Instruction::new_with_bytes(
        fixed(ix.program_id),
        &ix.data,
        ix.accounts.iter().map(|m| AccountMeta { pubkey: fixed(m.pubkey), is_signer: m.is_signer, is_writable: m.is_writable }).collect(),
    )
}

/// The round's `Tick` as its own task fires it: landing on `deadline`. Nobody signs it.
fn own_tick(id: u64, round: u64, deadline: i64) -> Instruction {
    instruction_of(roulette::utils::round::tick_instruction(&core_key(&table_key(id)), &core_key(&bettors_key(id)), &core_key(&seated_key(id)), round, deadline))
}

/// The marker the house writes on the list for that tick.
fn tick_mark(id: u64, round: u64, deadline: i64) -> [u8; 32] {
    casino_core::marker::of_instruction(&roulette::utils::round::tick_instruction(&core_key(&table_key(id)), &core_key(&bettors_key(id)), &core_key(&seated_key(id)), round, deadline))
}

/// An instruction's accounts as a scheduled task or a request lists them: (key, signer, writable).
fn metas_of(ix: &Instruction) -> Vec<(Pubkey, bool, bool)> {
    ix.accounts.iter().map(|m| (m.pubkey, m.is_signer, m.is_writable)).collect()
}

/// A VRF request as the stand-in recorded it: the input, the callback's number, its accounts
/// (key, signer, writable) and the arguments it echoes.
struct Request {
    caller_seed: [u8; 32],
    program: Pubkey,
    callback: u64,
    accounts: Vec<(Pubkey, bool, bool)>,
    args: Vec<u8>,
}

fn requested(data: &[u8]) -> Request {
    let accounts = callback_accounts_of(data);
    let args_at = 88 + accounts.len() * 34;
    let len = u32::from_le_bytes(data[args_at..args_at + 4].try_into().unwrap()) as usize;
    assert_eq!(data[72..76], 8u32.to_le_bytes());
    Request {
        caller_seed: data[8..40].try_into().unwrap(),
        program: key(data[40..72].try_into().unwrap()),
        callback: u64::from_le_bytes(data[76..84].try_into().unwrap()),
        accounts,
        args: data[args_at + 4..args_at + 4 + len].to_vec(),
    }
}

/// The oracle's answer to `request`, as the VRF program calls it back: signed by the program's
/// scoped identity, on the accounts the request named.
fn answer(request: &Request, randomness: [u8; 32]) -> Instruction {
    let mut data = request.callback.to_le_bytes().to_vec();
    data.extend_from_slice(&randomness);
    data.extend_from_slice(&request.args);
    let identity = fixed(casino_core::vrf::scoped_identity(&roulette::ID));
    let mut accounts = vec![AccountMeta::new_readonly(identity, true)];
    accounts.extend(request.accounts.iter().map(|(k, s, w)| AccountMeta { pubkey: *k, is_signer: *s, is_writable: *w }));
    Instruction::new_with_bytes(program(), &data, accounts)
}

/// `callback_round` for round `round` of table `id`, on `spins`, the house's three accounts first.
fn callback_round(id: u64, round: u64, randomness: [u8; 32], spins: &[Pubkey]) -> Instruction {
    let keys: Vec<[u8; 32]> = spins.iter().map(|k| k.to_bytes()).collect();
    let metas = roulette::utils::round::callback_metas(&core_key(&table_key(id)), &keys, &core_key(&bettors_key(id)));
    let request = Request {
        caller_seed: [0; 32],
        program: program(),
        callback: 26,
        accounts: metas.iter().map(|m| (fixed(m.pubkey), m.is_signer, m.is_writable)).collect(),
        args: round.to_le_bytes().to_vec(),
    };
    answer(&request, randomness)
}

/// Every account an instruction names, from `known` or as a plain wallet, the programs it calls
/// as their stand-ins.
fn named(ix: &Instruction, known: &[(Pubkey, Account)]) -> Vec<(Pubkey, Account)> {
    ix.accounts
        .iter()
        .map(|m| {
            let account = match known.iter().find(|(k, _)| *k == m.pubkey) {
                Some((_, a)) => a.clone(),
                None if m.pubkey == magic() => builtin(magic(), "fake_magic"),
                None if m.pubkey == vrf() => builtin(vrf(), "fake_vrf"),
                None if m.pubkey == acl() => builtin(acl(), "fake_acl"),
                None if m.pubkey == pda(&[b"house"]) => owned(vec![]),
                None => wallet(),
            };
            (m.pubkey, account)
        })
        .collect()
}

/// A spin waiting in round `round` of table `table`, watched by `observer`.
fn waiting(player: &Player, table: u64, round: u32, observer: [u8; 32]) -> Account {
    let mut account = player.watched_spin(SpinStatus::Bought, 3, observer);
    let s = bytemuck::from_bytes_mut::<Spin>(&mut account.data[..Spin::SIZE]);
    s.table_id = table;
    s.round = round;
    account
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_first_bet_at_a_table_makes_its_wheel_and_opens_round_one() {
    let player = Player::fixed();
    let ix = resolve_bet(&player, 1, layout_at_one(), true);
    let result = mollusk().process_instruction(&ix, &at_wheel(&ix, Player::no_spin(), no_permission(), books(), Wheel::none(1)));
    assert_eq!(result.raw_result, Ok(()));

    let created = magic_calls(12);
    let sizes: Vec<u32> = created.iter().map(|c| u32::from_le_bytes(c[4..8].try_into().unwrap())).collect();
    assert_eq!(sizes, vec![Table::WITH_TERMS as u32, Bettors::SIZE as u32, Spin::ACCOUNT_SIZE as u32], "the table, its list, the spin");
    let w = Wheel::after(1, &result.resulting_accounts);
    assert_eq!((w.table.discriminator, w.table.version, w.table.id), (wheel::DISCRIMINATOR, wheel::VERSION, 1));
    assert_eq!((w.table.round, w.table.phase(), w.table.deadline), (1, Phase::Betting, NOW + roulette::constants::BETTING_SECS));
    assert_eq!((w.table.number, w.table.history_len, w.table.bettors), (NO_NUMBER, 0, 1), "no ball yet, one player");
    assert_eq!((w.bettors.round, w.bettors.listed()), (1, &[player.spin.to_bytes()][..]));

    // The list is private from birth: the vault and the floor besides the program.
    let read = casino_core::magicblock::MEMBER_READ;
    let (_, list_permission) = result.resulting_accounts.iter().find(|(k, _)| *k == bettors_permission(1)).unwrap();
    assert_eq!(members_of(&list_permission.data), vec![(0, program()), (read, vault()), (read, fixed(PRIVATE_CASINO))]);
    assert_eq!(calls_to(acl()).len(), 2, "the list's permission and the spin's");

    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!((s.round, s.table_id, s.status), (1, 1, SpinStatus::Bought as u64));
    assert_eq!(player.trailer_after(&result.resulting_accounts).unwrap().round, 1);
    assert_eq!(magic_calls(6).len(), 1, "the round's tick");
    println!("resolve_bet, the table's first bet: {} CU", result.compute_units_consumed);
}

/// A layout table 1 takes (its spots stop at 0.1).
fn layout_at_one() -> Vec<PlaceBet> {
    vec![PlaceBet { kind: RED_BET, a: 0, b: 0, amount: SOL / 10 }, PlaceBet { kind: STRAIGHT, a: 17, b: 0, amount: SOL / 100 }]
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_bet_at_a_landed_table_opens_the_next_round_and_schedules_its_tick() {
    let player = Player::fixed();
    let ix = resolve_bet(&player, 0, layout(), true);
    let landed = Wheel::landed(0, 41);
    let result = mollusk().process_instruction(
        &ix,
        &at_wheel(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books(), landed.accounts()),
    );
    assert_eq!(result.raw_result, Ok(()));
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.round, w.table.phase(), w.table.deadline, w.table.bettors), (42, Phase::Betting, NOW + roulette::constants::BETTING_SECS, 1));
    assert_eq!((w.table.number, w.table.seed, w.table.history), (landed.table.number, [4; 32], landed.table.history), "the last ball stays on show");
    assert_eq!((w.bettors.round, w.bettors.listed()), (42, &[player.spin.to_bytes()][..]), "last round's list is gone");
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!(s.round, 42);

    let schedules = magic_calls(6);
    assert_eq!(schedules.len(), 1);
    let task = scheduled(&schedules[0]);
    let table = core_key(&table_key(0));
    assert_eq!(task.id, roulette::utils::round::tick_id(&table, 42), "one task per table and round");
    assert_eq!((task.interval, task.iterations), ((roulette::constants::BETTING_SECS + roulette::utils::round::LATE_SECS) as u64 * 1_000, 2), "a fire at once that finds its time not come, then one just past the betting deadline");
    assert_eq!(task.program, program());
    let mut data = 25u64.to_le_bytes().to_vec();
    data.extend_from_slice(&42u64.to_le_bytes());
    data.extend_from_slice(&(NOW + roulette::constants::BETTING_SECS).to_le_bytes());
    assert_eq!(task.data, data, "the round, and the deadline it lands on");
    let tick = own_tick(0, 42, NOW + roulette::constants::BETTING_SECS);
    assert_eq!(task.accounts, metas_of(&tick), "the tick's own accounts");
    assert!(task.accounts.iter().all(|(_, signer, _)| !signer), "nobody signs it");
    assert_eq!(task.accounts[10], (seated_key(0), false, false), "who is seated is only read");
    assert_eq!(Wheel::after(0, &result.resulting_accounts).bettors.mark, tick_mark(0, 42, NOW + roulette::constants::BETTING_SECS), "and the list holds its marker");
    println!("resolve_bet, opening a round: {} CU", result.compute_units_consumed);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn bets_join_the_open_round_and_are_refused_once_it_shuts() {
    let player = Player::fixed();
    let others: Vec<Pubkey> = (0..3).map(|_| Pubkey::new_unique()).collect();
    let bet_at = |w: Wheel| {
        let ix = resolve_bet(&player, 0, layout(), true);
        mollusk().process_instruction(&ix, &at_wheel(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books(), w.accounts()))
    };

    // Three players in, before the deadline: the fourth joins them, with no new task.
    let result = bet_at(Wheel::betting(0, 9, NOW + 1, &others));
    assert_eq!(result.raw_result, Ok(()));
    assert!(magic_calls(6).is_empty(), "the round's tick is already scheduled");
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.round, w.table.bettors, w.table.deadline), (9, 4, NOW + 1));
    assert_eq!(w.bettors.listed(), &[others[0].to_bytes(), others[1].to_bytes(), others[2].to_bytes(), player.spin.to_bytes()][..]);
    println!("resolve_bet, joining a round of three: {} CU", result.compute_units_consumed);

    // Listed already (the admin closed the spin and it was bought again within the round): once.
    let result = bet_at(Wheel::betting(0, 9, NOW + 1, &[others[0], player.spin]));
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(Wheel::after(0, &result.resulting_accounts).bettors.count, 2);

    // At the deadline, while the ball is in the air, or with the round full: refused, and the
    // vault unwinds the settle, so nothing is charged.
    let closed = custom(roulette::error::GameError::BettingClosed as u32);
    assert_eq!(bet_at(Wheel::betting(0, 9, NOW, &others)).raw_result, closed, "the deadline is the first second it is shut");
    assert_eq!(bet_at(Wheel::spinning(0, 9, NOW + 10, &others)).raw_result, closed);
    let full: Vec<Pubkey> = (0..MAX_BETTORS).map(|_| Pubkey::new_unique()).collect();
    assert_eq!(bet_at(Wheel::betting(0, 9, NOW + 1, &full)).raw_result, custom(roulette::error::GameError::TableFull as u32));

    // Another table's wheel is not this one's.
    let ix = resolve_bet(&player, 0, layout(), true);
    let mut accounts = at_wheel(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books(), Wheel::open(0).accounts());
    accounts[10].1 = Wheel::open(1).accounts()[0].1.clone();
    accounts[10].0 = table_key(1);
    let mut wrong = ix.clone();
    wrong.accounts[10].pubkey = table_key(1);
    assert_eq!(mollusk().process_instruction(&wrong, &accounts).raw_result, core(casino_core::CoreError::InvalidPDA));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_tick_waits_for_the_deadline_then_asks_for_one_ball_for_the_round() {
    let spins: Vec<Pubkey> = (0..MAX_BETTORS).map(|_| Pubkey::new_unique()).collect();
    let ix = own_tick(0, 9, NOW);

    // The task's own at-once fire finds its time not come: nothing, and the marker stays for the
    // fire that lands.
    let early = Wheel::betting(0, 9, NOW + 2, &spins);
    let at_once = own_tick(0, 9, NOW + 2);
    let result = mollusk().process_instruction(&at_once, &named(&at_once, &early.accounts()));
    assert_eq!(result.raw_result, Ok(()));
    assert!(calls_to(vrf()).is_empty() && calls_to(magic()).is_empty(), "the window is open: nothing");
    let after = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((after.table, after.bettors.mark), (early.table, tick_mark(0, 9, NOW + 2)), "the marker is kept");
    println!("tick, the window open: {} CU", result.compute_units_consumed);

    let due = Wheel::betting(0, 9, NOW, &spins);
    let result = mollusk().process_instruction(&ix, &named(&ix, &due.accounts()));
    assert_eq!(result.raw_result, Ok(()));
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.phase(), w.table.deadline, w.table.round), (Phase::Spinning, 0, 9), "the round waits for its one answer");
    assert_eq!(w.bettors.mark, tick_mark(0, 9, NOW + roulette::constants::SPIN_SECS + roulette::constants::RESULT_SECS), "the marker of the result's end replaces the one just used");
    let requests = calls_to(vrf());
    assert_eq!(requests.len(), 1, "one ball for the round");
    let request = requested(&requests[0]);
    assert_eq!(request.program, program());
    assert_eq!(request.callback, 26, "callback_round");
    assert_eq!(request.args, 9u64.to_le_bytes(), "the round rides the answer");
    assert_eq!(request.caller_seed, roulette::utils::round::caller_seed(&core_key(&table_key(0)), 9));
    let mut want = vec![(table_key(0), false, true), (pda(&[b"house"]), false, true), (magic_context(), false, true), (magic(), false, false)];
    want.extend(spins.iter().map(|k| (*k, false, true)));
    want.push((bettors_key(0), false, true));
    assert_eq!(request.accounts, want, "the table, the house's three, every spin in the round, then the list");
    assert_eq!(request.accounts.len(), 5 + MAX_BETTORS);
    let spun = (roulette::constants::SPIN_SECS + roulette::constants::RESULT_SECS) as u64;
    assert_eq!(
        ticks_scheduled(),
        vec![(roulette::utils::round::tick_id(&core_key(&table_key(0)), 9), (spun + roulette::utils::round::LATE_SECS as u64) * 1_000, 2, 9)],
        "the result's end: a fire at once, then one just past the ball having rolled and been on show"
    );
    println!("tick, closing a round of {MAX_BETTORS}: {} CU", result.compute_units_consumed);
    assert!(result.compute_units_consumed < 200_000);

    // A list left from another round is never asked for; the round still gets its ball, for the
    // people at the table to watch.
    let mut stale = Wheel::betting(0, 9, NOW, &spins);
    stale.bettors.round = 8;
    let result = mollusk().process_instruction(&ix, &named(&ix, &stale.accounts()));
    assert_eq!(result.raw_result, Ok(()));
    let requests = calls_to(vrf());
    assert_eq!(requests.len(), 1, "a ball, with nobody in the round");
    assert_eq!(requested(&requests[0]).accounts, vec![(table_key(0), false, true), (pda(&[b"house"]), false, true), (magic_context(), false, true), (magic(), false, false), (bettors_key(0), false, true)]);
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.phase(), w.table.closed_at), (Phase::Spinning, NOW as u32));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_task_s_own_fire_is_its_deadline_whatever_the_clock_reads() {
    // The rollup's clock a second behind the scheduler's: the task's own fire, naming the
    // deadline it was scheduled for, acts for that deadline.
    let table = core_key(&table_key(0));
    let spins = [Pubkey::new_unique()];
    let betting = Wheel::betting(0, 9, NOW + 1, &spins);
    let fire = |ix: &Instruction, w: &Wheel| mollusk().process_instruction(ix, &named(ix, &w.accounts()));

    let result = fire(&own_tick(0, 9, NOW + 1), &betting);
    assert_eq!(result.raw_result, Ok(()));
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.phase(), w.table.closed_at), (Phase::Spinning, (NOW + 1) as u32), "closed for its deadline, a second before the clock got there");
    assert_eq!(calls_to(vrf()).len(), 1, "the ball, asked once");
    let end = NOW + 1 + roulette::constants::SPIN_SECS + roulette::constants::RESULT_SECS;
    // Scheduled from the moment it stands for, as the scheduler's own clock does.
    assert_eq!(ticks_scheduled(), vec![(roulette::utils::round::tick_id(&table, 9), (end - NOW - 1 + roulette::utils::round::LATE_SECS) as u64 * 1_000, 2, 9)], "the same task, on to the result's end");
    assert_eq!(w.bettors.mark, tick_mark(0, 9, end), "marked for that end");
    println!("tick, the task's own fire a second early, closing: {} CU", result.compute_units_consumed);

    // Only the tick the house wrote down acts. With no marker on the list, with the marker of
    // another deadline, or sent again once it has acted: nothing, whoever carries it.
    let unmarked = betting.clone().unmarked();
    let mut other = betting.clone().unmarked();
    other.bettors.mark = tick_mark(0, 9, NOW + 5);
    for (what, w) in [("no marker", &unmarked), ("another tick's marker", &other), ("used already", &Wheel::after(0, &result.resulting_accounts))] {
        let again = fire(&own_tick(0, 9, NOW + 1), w);
        assert_eq!(again.raw_result, Ok(()), "{what}");
        assert_eq!((Wheel::after(0, &again.resulting_accounts).table, calls_to(vrf()).len(), calls_to(magic()).len()), (w.table, 0, 0), "{what}");
    }
    // Nor one for another round, even holding a marker made for it.
    for round in [8, 10] {
        let mut w = betting.clone().unmarked();
        w.bettors.mark = tick_mark(0, round, NOW + 1);
        let again = fire(&own_tick(0, round, NOW + 1), &w);
        assert_eq!((again.raw_result, calls_to(vrf()).len()), (Ok(()), 0), "round {round}");
        assert_eq!(Wheel::after(0, &again.resulting_accounts).bettors.mark, w.bettors.mark, "left as it was");
    }

    // A fire for a deadline the table has moved past: nothing.
    let result = fire(&own_tick(0, 9, NOW - 30), &betting);
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!((Wheel::after(0, &result.resulting_accounts).table, calls_to(vrf()).len(), calls_to(magic()).len()), (betting.table, 0, 0), "stale");

    // The result's end, a second early: the wheel rolls on for it.
    let mut shown = Wheel::landed(0, 9);
    shown.table.deadline = NOW + 1;
    let mut known = shown.accounts().to_vec();
    known.extend(seated(0, &[(Pubkey::new_unique(), NOW)]));
    let ix = own_tick(0, 9, NOW + 1);
    let result = mollusk().process_instruction(&ix, &named(&ix, &known));
    assert_eq!(result.raw_result, Ok(()));
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.round, w.table.phase(), w.table.deadline), (10, Phase::Betting, NOW + 1 + roulette::constants::BETTING_SECS), "the next round, from the deadline");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_ball_in_the_air_is_never_asked_for_again() {
    let spins = [Pubkey::new_unique()];
    // However long the oracle is silent, and with a deadline an older build left behind.
    for deadline in [0, NOW - 60, NOW + 1] {
        let ix = own_tick(0, 9, deadline);
        let w = Wheel::spinning(0, 9, deadline, &spins);
        let result = mollusk().process_instruction(&ix, &named(&ix, &w.accounts()));
        assert_eq!(result.raw_result, Ok(()));
        assert!(calls_to(vrf()).is_empty() && calls_to(magic()).is_empty(), "asked once, when the betting closed");
        assert_eq!(Wheel::after(0, &result.resulting_accounts).table, w.table, "the round waits");
    }
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_round_that_has_landed_stops_its_tick() {
    let fire = |w: &Wheel, round: u64, now: i64| {
        let ix = own_tick(0, round, w.table.deadline);
        let mut m = mollusk();
        m.sysvars.clock.unix_timestamp = now;
        let result = m.process_instruction(&ix, &named(&ix, &w.accounts()));
        assert_eq!(result.raw_result, Ok(()));
        assert!(calls_to(vrf()).is_empty() && calls_to(magic()).is_empty(), "nothing asked, nothing scheduled");
        Wheel::after(0, &result.resulting_accounts).table
    };
    let mut showing = Wheel::landed(0, 9);
    showing.table.deadline = NOW + 1;
    let t = fire(&showing, 9, NOW + 1);
    assert_eq!((t.round, t.phase(), t.deadline), (9, Phase::Landed, 0), "nobody seated: the wheel stops, on its task's last fire");
    // A fire for any round but the table's own does nothing.
    let moved = Wheel::betting(0, 10, NOW - 1, &[Pubkey::new_unique()]);
    assert_eq!(fire(&moved, 9, NOW), moved.table, "the table moved on");
    assert_eq!(fire(&moved, 11, NOW), moved.table, "a round still to come");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_tick_runs_only_on_the_table_s_own_accounts() {
    let w = Wheel::betting(0, 9, NOW, &[Pubkey::new_unique()]);
    let invalid = core(casino_core::CoreError::InvalidPDA);
    for at in [1usize, 2, 5] {
        let mut ix = own_tick(0, 9, NOW);
        let stranger = Pubkey::new_unique();
        ix.accounts[at].pubkey = stranger;
        let mut accounts = named(&ix, &w.accounts());
        if at == 1 {
            accounts[1].1 = w.accounts()[1].1.clone();
        }
        assert_eq!(mollusk().process_instruction(&ix, &accounts).raw_result, invalid, "account {at}");
    }
    // Another table's list.
    let mut ix = own_tick(0, 9, NOW);
    ix.accounts[1].pubkey = bettors_key(1);
    let mut accounts = named(&ix, &w.accounts());
    accounts[1].1 = Wheel::betting(1, 9, NOW, &[]).accounts()[1].1.clone();
    assert_eq!(mollusk().process_instruction(&ix, &accounts).raw_result, invalid);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn two_players_at_one_table_are_paid_on_one_ball() {
    // Ada sits at a floor station; Bo plays from anywhere. Ada's bet opens round 4 at the Lounge,
    // Bo's joins it, the tick closes it at the deadline and asks once, and the one answer lands
    // the ball on the table and on both spins.
    let (ada, bo) = (Player::new(), Player::new());
    let seat = Pubkey::new_unique();
    let mut world: Vec<(Pubkey, Account)> = vec![(pda(&[b"config"]), shelf()), (pda(&[b"analytics"]), books()), (seat, station())];
    world.extend(Wheel::landed(0, 3).accounts());
    world.push((ada.spin, ada.spin_account(SpinStatus::Collected, 3)));
    world.push((ada.spin_permission(), ada.full_permission()));
    world.push((bo.spin, Player::no_spin()));
    world.push((bo.spin_permission(), no_permission()));
    let mut m = mollusk();
    let run = |m: &mut Mollusk, world: &mut Vec<(Pubkey, Account)>, ix: &Instruction| {
        forget_calls();
        let result = m.process_instruction(ix, &named(ix, world));
        if result.raw_result.is_ok() {
            for (k, a) in result.resulting_accounts.iter() {
                match world.iter_mut().find(|(key, _)| key == k) {
                    Some(slot) => slot.1 = a.clone(),
                    None => world.push((*k, a.clone())),
                }
            }
        }
        result
    };

    let ada_layout = vec![PlaceBet { kind: RED_BET, a: 0, b: 0, amount: SOL / 10 }, PlaceBet { kind: STRAIGHT, a: 17, b: 0, amount: SOL / 50 }];
    let bo_layout = vec![PlaceBet { kind: roulette_engine::BLACK_BET, a: 0, b: 0, amount: SOL / 5 }, PlaceBet { kind: roulette_engine::DOZEN, a: 1, b: 0, amount: SOL / 20 }];
    let r = run(&mut m, &mut world, &naming(resolve_bet(&ada, 0, ada_layout.clone(), true), &[(seat, false)]));
    assert_eq!(r.raw_result, Ok(()));
    assert_eq!(magic_calls(6).len(), 1, "Ada's bet opened the round");
    m.sysvars.clock.unix_timestamp = NOW + 10;
    let r = run(&mut m, &mut world, &resolve_bet(&bo, 0, bo_layout.clone(), true));
    assert_eq!(r.raw_result, Ok(()));
    assert!(magic_calls(6).is_empty(), "Bo's joined it");
    let w = Wheel::after(0, &world);
    let betting = roulette::constants::BETTING_SECS;
    assert_eq!((w.table.round, w.table.phase(), w.table.bettors, w.table.deadline), (4, Phase::Betting, 2, NOW + betting));

    // The task's arming fire does nothing; its landing, at the deadline, asks for the ball.
    let close = own_tick(0, 4, NOW + betting);
    let r = run(&mut m, &mut world, &close);
    assert_eq!(r.raw_result, Ok(()));
    assert!(calls_to(vrf()).is_empty());
    m.sysvars.clock.unix_timestamp = NOW + betting;
    let r = run(&mut m, &mut world, &close);
    assert_eq!(r.raw_result, Ok(()));
    let requests = calls_to(vrf());
    assert_eq!(requests.len(), 1);
    let request = requested(&requests[0]);
    let spun = roulette::constants::SPIN_SECS + roulette::constants::RESULT_SECS;
    assert_eq!(
        ticks_scheduled(),
        vec![(roulette::utils::round::tick_id(&core_key(&table_key(0)), 4), (spun + roulette::utils::round::LATE_SECS) as u64 * 1_000, 2, 4)],
        "the closing fire schedules the result's end: the roll and the show from now"
    );

    // Too late for a third player, and for Bo again.
    let cy = Player::new();
    world.push((cy.spin, Player::no_spin()));
    world.push((cy.spin_permission(), no_permission()));
    let r = run(&mut m, &mut world, &resolve_bet(&cy, 0, layout(), true));
    assert_eq!(r.raw_result, custom(roulette::error::GameError::BettingClosed as u32));

    // One answer.
    let seed = landing_on(17);
    let landed_at = NOW + betting + 2;
    m.sysvars.clock.unix_timestamp = landed_at;
    let r = run(&mut m, &mut world, &answer(&request, seed));
    assert_eq!(r.raw_result, Ok(()));
    println!("callback_round, two spins, one watched: {} CU", r.compute_units_consumed);
    let w = Wheel::after(0, &world);
    assert_eq!((w.table.phase(), w.table.number, w.table.seed, w.table.landed_at), (Phase::Landed, 17, seed, landed_at));
    let next = NOW + betting + roulette::constants::SPIN_SECS + roulette::constants::RESULT_SECS;
    assert_eq!(w.table.deadline, next, "the next round, once the ball has rolled and been on show");
    assert_eq!((w.table.history[0], w.table.history[1], w.table.history_len), (17, roulette_engine::spin(&[4; 32]), 2));
    for (player, bets) in [(&ada, &ada_layout), (&bo, &bo_layout)] {
        let (s, _, _) = player.spin_after(&world);
        assert_eq!((s.status, s.number, s.seed, s.round), (SpinStatus::Rolled as u64, 17, seed, 4), "the same ball");
        let trailer = player.trailer_after(&world).unwrap();
        let wagers: Vec<_> = bets.iter().map(PlaceBet::wager).collect();
        assert_eq!((trailer.status, trailer.round, trailer.result), (observe::RESULT, 4, Spin::shown(&seed, 17)));
        assert_eq!(trailer.paid, roulette_engine::payout(&wagers, 17).unwrap(), "each layout priced on its own");
    }
    // 17 is black, in the second dozen: Ada's straight-up pays 0.72 and her red loses; Bo's black
    // pays 0.4 and his first dozen loses.
    assert_eq!((ada.trailer_after(&world).unwrap().paid, bo.trailer_after(&world).unwrap().paid), (36 * SOL / 50, 2 * SOL / 5));
    let pays = pays();
    assert_eq!(magic_calls(6).len(), 2, "the two payouts, and nothing for the floor");
    // Both are paid by the house, as the ball comes to rest.
    let ids: Vec<u64> = pays.iter().map(|t| t.id).collect();
    let pay_id = |p: &Player| roulette::utils::round::pay_id(&core_key(&p.spin), 4);
    assert_eq!(ids, vec![pay_id(&ada), pay_id(&bo)]);
    assert_eq!((pays[0].interval, pays[0].iterations), ((roulette::constants::SPIN_SECS - 2 + roulette::utils::round::LATE_SECS) as u64 * 1_000, 2), "one paying fire, just past the ball having rolled from the close");
    let after = i64::from_le_bytes(pays[0].data[8..16].try_into().unwrap());
    assert_eq!(after, NOW + betting + roulette::constants::SPIN_SECS, "no sooner than the ball has rolled from the close");
    let pay = instruction_of(roulette::utils::round::pay_instruction(&core_key(&ada.spin), &casino_core::vault::ledger(&core_key(&ada.user)), after));
    assert_eq!(pays[0].accounts, metas_of(&pay), "the house's accounts, the spin and its player's ledger");
    assert!(pays[0].accounts.iter().all(|(_, signer, _)| !signer), "nobody signs it: the spin holds its marker");
    let mark = &world.iter().find(|(k, _)| *k == ada.spin).unwrap().1.data[Spin::PAY_MARK..Spin::PAY_MARK + 32];
    assert_eq!(mark, casino_core::marker::of_instruction(&roulette::utils::round::pay_instruction(&core_key(&ada.spin), &casino_core::vault::ledger(&core_key(&ada.user)), after)));

    // A late second answer for the round is refused whole.
    let r = run(&mut m, &mut world, &answer(&request, [9; 32]));
    assert_eq!(r.raw_result, core(casino_core::CoreError::WrongStatus));
    // Nobody sat at the table (they bet from wherever they are): once the ball has been on show,
    // the tick stops the wheel.
    assert!(ticks_scheduled().is_empty(), "an answer in time leaves the result's end where it was");
    let end = own_tick(0, 4, next);
    let r = run(&mut m, &mut world, &end);
    assert_eq!(r.raw_result, Ok(()));
    assert!(calls_to(magic()).is_empty(), "still on show: the arming fire does nothing");
    m.sysvars.clock.unix_timestamp = next;
    let r = run(&mut m, &mut world, &end);
    assert_eq!(r.raw_result, Ok(()));
    assert!(calls_to(magic()).is_empty(), "the task's last fire: nothing to schedule");
    assert_eq!(Wheel::after(0, &world).table.deadline, 0, "stopped");

    // Each collects on their own; Ada's next bet opens round 5.
    for player in [&ada, &bo] {
        let r = run(&mut m, &mut world, &resolve_collect(player));
        assert_eq!(r.raw_result, Ok(()));
        assert_eq!(player.spin_after(&world).0.status, SpinStatus::Collected as u64);
    }
    let (a, _) = books_after(&world);
    assert_eq!(row(&a.payouts, [0; 32]), 36 * SOL / 50 + 2 * SOL / 5);
    let r = run(&mut m, &mut world, &resolve_bet(&ada, 0, ada_layout, true));
    assert_eq!(r.raw_result, Ok(()));
    let w = Wheel::after(0, &world);
    assert_eq!((w.table.round, w.table.phase(), w.table.bettors, w.bettors.listed()), (5, Phase::Betting, 1, &[ada.spin.to_bytes()][..]));
    assert_eq!(ada.spin_after(&world).0.round, 5);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_that_left_the_round_is_passed_over() {
    // The round lands for the spin still waiting in it, whatever else the list names.
    let players: Vec<Player> = (0..7).map(|_| Player::new()).collect();
    let seed = landing_on(5);
    let mut accounts = Wheel::spinning(0, 9, NOW + 5, &[]).accounts().to_vec();
    accounts.push((players[0].spin, waiting(&players[0], 0, 9, [0; 32])));
    accounts.push((players[1].spin, players[1].spin_account(SpinStatus::Collected, 3)));
    accounts.push((players[2].spin, waiting(&players[2], 1, 9, [0; 32])));
    accounts.push((players[3].spin, waiting(&players[3], 0, 8, [0; 32])));
    accounts.push((players[4].spin, Player::no_spin()));
    accounts.push((players[5].spin, Account { owner: Pubkey::new_unique(), ..waiting(&players[5], 0, 9, [0; 32]) }));
    accounts.push((players[6].spin, waiting(&players[6], 0, 9, [0; 32])));
    let mut spins: Vec<Pubkey> = players.iter().map(|p| p.spin).collect();
    spins.push(players[0].spin);
    let ix = callback_round(0, 9, seed, &spins);
    let result = mollusk().process_instruction(&ix, &named(&ix, &accounts));
    assert_eq!(result.raw_result, Ok(()));
    let landed: Vec<bool> = players
        .iter()
        .map(|p| {
            let (_, a) = result.resulting_accounts.iter().find(|(k, _)| *k == p.spin).unwrap();
            a.data.len() >= Spin::SIZE && bytemuck::from_bytes::<Spin>(&a.data[..Spin::SIZE]).status == SpinStatus::Rolled as u64
        })
        .collect();
    assert_eq!(landed, vec![true, false, false, false, false, false, true], "only the two still waiting in round 9 at table 0");
    let (s, _, _) = players[0].spin_after(&result.resulting_accounts);
    assert_eq!((s.number, s.seed), (5, seed));
    let (s, _, _) = players[1].spin_after(&result.resulting_accounts);
    assert_eq!(s.number, 17, "a collected spin keeps its last ball");
    assert_eq!(pays().len(), 2, "the two that landed are paid");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_late_answer_moves_the_result_s_end_and_its_task_with_it() {
    let (spin, result_secs) = (roulette::constants::SPIN_SECS, roulette::constants::RESULT_SECS);
    let answer_at = |now: i64| {
        let player = Player::new();
        let mut accounts = Wheel::spinning(0, 9, 0, &[]).accounts().to_vec();
        accounts.push((player.spin, waiting(&player, 0, 9, [0; 32])));
        let ix = callback_round(0, 9, landing_on(5), &[player.spin]);
        let mut m = mollusk();
        m.sysvars.clock.unix_timestamp = now;
        let result = m.process_instruction(&ix, &named(&ix, &accounts));
        assert_eq!(result.raw_result, Ok(()));
        let pays = pays();
        (bytemuck::from_bytes::<Table>(&result.resulting_accounts.iter().find(|(k, _)| *k == table_key(0)).unwrap().1.data[..Table::SIZE]).deadline, ticks_scheduled(), pays[0].interval, pays[0].iterations, result.compute_units_consumed)
    };
    // In time: the result's end the closing tick scheduled stands; the payout lands as the ball stops.
    let (deadline, ticks, interval, fires, _) = answer_at(NOW + 2);
    assert_eq!((deadline, ticks), (NOW + spin + result_secs, vec![]));
    assert_eq!((interval, fires), ((spin - 2 + roulette::utils::round::LATE_SECS) as u64 * 1_000, 2));
    // Late: the ball is on show its full time from now, and the result's task moves to that end;
    // the payout, already due, is one fire at once.
    let late = NOW + spin + 3;
    let (deadline, ticks, interval, fires, cu) = answer_at(late);
    assert_eq!(deadline, late + result_secs);
    assert_eq!(ticks, vec![(roulette::utils::round::tick_id(&core_key(&table_key(0)), 9), (result_secs + roulette::utils::round::LATE_SECS) as u64 * 1_000, 2, 9)]);
    assert_eq!((interval, fires), (1, 1), "due already: one fire, at once");
    println!("callback_round, one spin, a late answer moving the result: {cu} CU");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_round_lands_only_for_its_own_answer() {
    let player = Player::new();
    let spin = (player.spin, waiting(&player, 0, 9, [0; 32]));
    let land = |w: Wheel, ix: Instruction| {
        let mut accounts = w.accounts().to_vec();
        accounts.push(spin.clone());
        mollusk().process_instruction(&ix, &named(&ix, &accounts)).raw_result
    };
    let wrong = core(casino_core::CoreError::WrongStatus);
    assert_eq!(land(Wheel::spinning(0, 9, NOW, &[]), callback_round(0, 8, [1; 32], &[player.spin])), wrong, "an earlier round");
    assert_eq!(land(Wheel::landed(0, 9), callback_round(0, 9, [1; 32], &[player.spin])), wrong, "landed already");
    assert_eq!(land(Wheel::betting(0, 9, NOW + 1, &[]), callback_round(0, 9, [1; 32], &[player.spin])), wrong, "still taking bets");
    assert_eq!(land(Wheel::spinning(0, 9, NOW, &[]), callback_round(0, 9, [1; 32], &[player.spin])), Ok(()));

    // Only the program's VRF identity answers, and only with the house's accounts after the table.
    let mut unsigned = callback_round(0, 9, [1; 32], &[player.spin]);
    unsigned.accounts[0].is_signer = false;
    assert_eq!(land(Wheel::spinning(0, 9, NOW, &[]), unsigned), Err(InstructionError::MissingRequiredSignature));
    let mut stranger = callback_round(0, 9, [1; 32], &[player.spin]);
    stranger.accounts[2].pubkey = Pubkey::new_unique();
    assert_eq!(land(Wheel::spinning(0, 9, NOW, &[]), stranger), core(casino_core::CoreError::InvalidPDA));

    // The table's list of the round's spins comes last, and it has to be this table's.
    let mut bare = callback_round(0, 9, [1; 32], &[]);
    bare.accounts.pop();
    #[allow(deprecated)]
    let missing = Err(InstructionError::NotEnoughAccountKeys);
    assert_eq!(land(Wheel::spinning(0, 9, NOW, &[]), bare), missing, "no list");
    let mut elsewhere = callback_round(0, 9, [1; 32], &[player.spin]);
    elsewhere.accounts.last_mut().unwrap().pubkey = bettors_key(1);
    let mut accounts = Wheel::spinning(0, 9, NOW, &[]).accounts().to_vec();
    accounts.push(spin.clone());
    accounts.push(Wheel::spinning(1, 9, NOW, &[]).accounts()[1].clone());
    let result = mollusk().process_instruction(&elsewhere, &named(&elsewhere, &accounts));
    assert_eq!(result.raw_result, core(casino_core::CoreError::InvalidPDA), "another table's list");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_full_round_lands_within_the_callback_s_budget() {
    // A full table, each player with the widest layout and each at a floor station: the most a
    // round can ask of its callback, inside the 200,000 CU every transaction gets.
    for watched in [false, true] {
        let players: Vec<Player> = (0..MAX_BETTORS as u8).map(|i| {
            let user = key([i + 10; 32]);
            Player { user, session: key([i + 40; 32]), spin: pda(&[b"spin", user.as_ref()]) }
        }).collect();
        let mut accounts = Wheel::spinning(0, 9, NOW, &[]).accounts().to_vec();
        for (i, p) in players.iter().enumerate() {
            let mut spin = waiting(p, 0, 9, if watched { [i as u8 + 1; 32] } else { [0; 32] });
            let s = bytemuck::from_bytes_mut::<Spin>(&mut spin.data[..Spin::SIZE]);
            s.count = MAX_BETS as u8;
            for (n, slot) in s.bets.iter_mut().enumerate() {
                *slot = Bet { amount: SOL / 100, kind: STRAIGHT, a: n as u8, b: 0, _pad: [0; 5] };
            }
            accounts.push((p.spin, spin));
        }
        let ix = callback_round(0, 9, landing_on(5), &players.iter().map(|p| p.spin).collect::<Vec<_>>());
        let result = mollusk().process_instruction(&ix, &named(&ix, &accounts));
        assert_eq!(result.raw_result, Ok(()));
        assert!(players.iter().all(|p| p.spin_after(&result.resulting_accounts).0.status == SpinStatus::Rolled as u64));
        assert_eq!(magic_calls(6).len(), MAX_BETTORS, "a payout a spin, and nothing else");
        println!(
            "callback_round, {MAX_BETTORS} spins of 16 bets, {}: {} CU",
            if watched { "each watched" } else { "unwatched" },
            result.compute_units_consumed
        );
        assert!(result.compute_units_consumed < 200_000);
    }
}

// ── the rolling wheel ──────────────────────────────────────────────────────────────────────

/// The wallet's session store at the vault. Not there unless a test puts one: the wallet signs
/// for itself.
fn session_store(wallet: &Pubkey) -> Pubkey {
    fixed(casino_core::vault::session_store(&core_key(wallet)))
}

/// `wallet`'s session store as the vault writes one, letting `keys` act for it at this program.
fn store_allowing(wallet: &Pubkey, keys: &[Pubkey]) -> Account {
    let mut data = vec![243, 81, 72, 115, 214, 188, 72, 144];
    data.extend_from_slice(wallet.as_ref());
    data.extend_from_slice(&[0; 4]);
    data.extend_from_slice(&1u32.to_le_bytes());
    // One entry: the program, no temporary key, no expiry, then the ring of five.
    data.extend_from_slice(program().as_ref());
    data.extend_from_slice(&[0; 40]);
    for i in 0..5 {
        data.extend_from_slice(keys.get(i).map_or([0; 32], |k| k.to_bytes()).as_ref());
    }
    Account { lamports: SOL, data, owner: vault(), executable: false, rent_epoch: 0 }
}

/// `JoinTable`, the wallet `player` signing for itself.
fn join_table(player: &Pubkey, id: u64) -> Instruction {
    let mut data = 27u64.to_le_bytes().to_vec();
    data.extend_from_slice(&id.to_le_bytes());
    Instruction::new_with_bytes(
        program(),
        &data,
        vec![
            AccountMeta::new_readonly(*player, true),
            AccountMeta::new_readonly(*player, false),
            AccountMeta::new_readonly(session_store(player), false),
            AccountMeta::new_readonly(pda(&[b"config"]), false),
            AccountMeta::new(pda(&[b"house"]), false),
            AccountMeta::new(table_key(id), false),
            AccountMeta::new(bettors_key(id), false),
            AccountMeta::new(bettors_permission(id), false),
            AccountMeta::new(seated_key(id), false),
            AccountMeta::new(seated_permission(id), false),
            AccountMeta::new(fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID), false),
            AccountMeta::new_readonly(magic(), false),
            AccountMeta::new_readonly(acl(), false),
            AccountMeta::new(magic_context(), false),
        ],
    )
}

fn leave_table(player: &Pubkey, id: u64) -> Instruction {
    let mut data = 28u64.to_le_bytes().to_vec();
    data.extend_from_slice(&id.to_le_bytes());
    Instruction::new_with_bytes(
        program(),
        &data,
        vec![
            AccountMeta::new_readonly(*player, true),
            AccountMeta::new_readonly(*player, false),
            AccountMeta::new_readonly(session_store(player), false),
            AccountMeta::new(seated_key(id), false),
        ],
    )
}

/// Table `id`'s seated list holding `players`, each last seen when given, and its permission.
fn seated(id: u64, players: &[(Pubkey, i64)]) -> [(Pubkey, Account); 2] {
    let mut s = Seated::new(id);
    for (i, (p, seen)) in players.iter().enumerate() {
        s.players[i] = p.to_bytes();
        s.seen[i] = *seen;
    }
    s.count = players.len() as u64;
    [(seated_key(id), owned(bytemuck::bytes_of(&s).to_vec())), (seated_permission(id), permission(&seated_key(id), &seated_members()))]
}

/// What the seated list's permission names: the program, then the vault and the floor, which are
/// top-level over a bet's settle and over `SeatPlayer` and `UnseatPlayer`.
fn seated_members() -> Vec<(u8, Pubkey)> {
    let read = casino_core::magicblock::MEMBER_READ;
    vec![(0, program()), (read, vault()), (read, fixed(PRIVATE_CASINO))]
}

fn seated_after(id: u64, accounts: &[(Pubkey, Account)]) -> Seated {
    let (_, a) = accounts.iter().find(|(k, _)| *k == seated_key(id)).unwrap();
    *bytemuck::from_bytes::<Seated>(&a.data[..Seated::SIZE])
}

fn sit(ix: &Instruction, wheel: &[(Pubkey, Account)], list: &[(Pubkey, Account)]) -> mollusk_svm::result::InstructionResult {
    let mut known = vec![(pda(&[b"config"]), shelf())];
    known.extend_from_slice(wheel);
    known.extend_from_slice(list);
    mollusk().process_instruction(ix, &named(ix, &known))
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_first_player_to_sit_at_a_new_table_makes_it_and_starts_the_wheel() {
    let ada = Pubkey::new_unique();
    let ix = join_table(&ada, 1);
    let result = sit(&ix, &Wheel::none(1), &[(seated_key(1), Player::no_spin()), (seated_permission(1), no_permission())]);
    assert_eq!(result.raw_result, Ok(()));
    let sizes: Vec<u32> = magic_calls(12).iter().map(|c| u32::from_le_bytes(c[4..8].try_into().unwrap())).collect();
    assert_eq!(sizes, vec![Table::WITH_TERMS as u32, Bettors::SIZE as u32, Seated::SIZE as u32], "the table, its bettors, who is seated");
    let (_, list_permission) = result.resulting_accounts.iter().find(|(k, _)| *k == seated_permission(1)).unwrap();
    assert_eq!(members_of(&list_permission.data), seated_members(), "no player: who sits where is hidden from the wheel");
    let w = Wheel::after(1, &result.resulting_accounts);
    assert_eq!((w.table.round, w.table.phase(), w.table.deadline), (1, Phase::Betting, NOW + roulette::constants::BETTING_SECS));
    let s = seated_after(1, &result.resulting_accounts);
    assert_eq!((s.count, s.players[0], s.seen[0]), (1, ada.to_bytes(), NOW));
    let schedules = magic_calls(6);
    assert_eq!(schedules.len(), 1, "the round's task");
    let task = scheduled(&schedules[0]);
    assert_eq!(task.id, roulette::utils::round::tick_id(&core_key(&table_key(1)), 1));
    assert_eq!(task.accounts[10], (seated_key(1), false, false), "the task reads who is seated, and only reads it");
    assert!(task.accounts.iter().all(|(_, signer, _)| !signer), "nobody signs it");
    assert_eq!(w.bettors.mark, tick_mark(1, 1, w.table.deadline), "the list holds its marker");
    println!("join_table, a new table: {} CU", result.compute_units_consumed);

    // Not a table on the shelf, or not signed: refused.
    assert_eq!(sit(&join_table(&ada, 99), &Wheel::none(99), &[]).raw_result, custom(roulette::error::GameError::InvalidTable as u32));
    let mut unsigned = join_table(&ada, 1);
    unsigned.accounts[0].is_signer = false;
    assert_eq!(sit(&unsigned, &Wheel::none(1), &[]).raw_result, Err(InstructionError::MissingRequiredSignature));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn sitting_at_a_rolling_wheel_seats_the_player_and_starts_nothing() {
    let (ada, bo) = (Pubkey::new_unique(), Pubkey::new_unique());
    let mut showing = Wheel::landed(0, 9);
    showing.table.deadline = NOW + 3;
    for (wheel, what) in [(Wheel::open(0), "betting"), (Wheel::spinning(0, 7, NOW + 5, &[]), "the ball in the air"), (showing, "the ball on show")] {
        let result = sit(&join_table(&bo, 0), &wheel.accounts(), &seated(0, &[(ada, NOW - 10)]));
        assert_eq!(result.raw_result, Ok(()), "{what}");
        assert!(magic_calls(6).is_empty(), "{what}: the wheel is already rolling");
        assert_eq!(Wheel::after(0, &result.resulting_accounts).table, wheel.table, "{what}: the table is not touched");
        let s = seated_after(0, &result.resulting_accounts);
        assert_eq!((s.count, s.players[1]), (2, bo.to_bytes()));
    }
    // Sitting again refreshes; it does not seat twice.
    let result = sit(&join_table(&ada, 0), &Wheel::open(0).accounts(), &seated(0, &[(ada, NOW - 10)]));
    let s = seated_after(0, &result.resulting_accounts);
    assert_eq!((s.count, s.seen[0]), (1, NOW));
    println!("join_table, a rolling wheel: {} CU", result.compute_units_consumed);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_full_table_turns_the_next_player_away_until_a_seat_goes_idle() {
    let players: Vec<(Pubkey, i64)> = (0..MAX_SEATED).map(|_| (Pubkey::new_unique(), NOW - 10)).collect();
    let late = Pubkey::new_unique();
    let full = custom(roulette::error::GameError::TableFull as u32);
    assert_eq!(sit(&join_table(&late, 0), &Wheel::open(0).accounts(), &seated(0, &players)).raw_result, full);
    let mut idle = players.clone();
    idle[3].1 = NOW - roulette::constants::SEATED_IDLE_SECS;
    let result = sit(&join_table(&late, 0), &Wheel::open(0).accounts(), &seated(0, &idle));
    assert_eq!(result.raw_result, Ok(()));
    let s = seated_after(0, &result.resulting_accounts);
    assert_eq!(s.count as usize, MAX_SEATED);
    assert!(!s.players.contains(&players[3].0.to_bytes()) && s.players.contains(&late.to_bytes()), "the idle seat went to the new player");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn leaving_takes_only_the_signer_off_the_table() {
    let (ada, bo) = (Pubkey::new_unique(), Pubkey::new_unique());
    let ix = leave_table(&ada, 0);
    let result = mollusk().process_instruction(&ix, &named(&ix, &seated(0, &[(ada, NOW), (bo, NOW)])));
    assert_eq!(result.raw_result, Ok(()));
    let s = seated_after(0, &result.resulting_accounts);
    assert_eq!((s.count, s.players[0]), (1, bo.to_bytes()));
    // Not seated, or a table never sat at: nothing.
    let ix = leave_table(&Pubkey::new_unique(), 0);
    assert_eq!(mollusk().process_instruction(&ix, &named(&ix, &seated(0, &[(bo, NOW)]))).raw_result, Ok(()));
    let ix = leave_table(&ada, 1);
    assert_eq!(mollusk().process_instruction(&ix, &named(&ix, &[(seated_key(1), Player::no_spin())])).raw_result, Ok(()));
    let mut unsigned = leave_table(&bo, 0);
    unsigned.accounts[0].is_signer = false;
    assert_eq!(mollusk().process_instruction(&unsigned, &named(&unsigned, &seated(0, &[(bo, NOW)]))).raw_result, Err(InstructionError::MissingRequiredSignature));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_wheel_rolls_on_while_anyone_is_seated_and_stops_when_nobody_is() {
    let table = core_key(&table_key(0));
    let id = |round| roulette::utils::round::tick_id(&table, round);
    let ada = Pubkey::new_unique();
    let mut shown = Wheel::landed(0, 9);
    shown.table.deadline = NOW;
    let fire = |list: [(Pubkey, Account); 2]| {
        let ix = own_tick(0, 9, NOW);
        let mut known = shown.accounts().to_vec();
        known.extend(list);
        mollusk().process_instruction(&ix, &named(&ix, &known))
    };

    // Ada is seated: the next round opens, with its own task, and this one's stops.
    let result = fire(seated(0, &[(ada, NOW - 60)]));
    assert_eq!(result.raw_result, Ok(()));
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.round, w.table.phase(), w.table.deadline, w.table.bettors), (10, Phase::Betting, NOW + roulette::constants::BETTING_SECS, 0));
    assert_eq!((w.table.number, w.table.history), (shown.table.number, shown.table.history), "the last ball stays on show");
    assert_eq!((w.bettors.round, w.bettors.count), (10, 0), "a fresh list");
    let betting = roulette::constants::BETTING_SECS as u64;
    assert_eq!(ticks_scheduled(), vec![(id(10), (betting + roulette::utils::round::LATE_SECS as u64) * 1_000, 2, 10)], "the next round's task lands just past its betting deadline");
    println!("tick, rolling on: {} CU", result.compute_units_consumed);

    // Ada sat down and has gone quiet past the idle time: she no longer counts, and the wheel
    // stops. The list is only read; the next player to sit down clears her out.
    let result = fire(seated(0, &[(ada, NOW - roulette::constants::SEATED_IDLE_SECS)]));
    assert_eq!(result.raw_result, Ok(()));
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.round, w.table.phase(), w.table.deadline), (9, Phase::Landed, 0));
    assert_eq!(seated_after(0, &result.resulting_accounts).count, 1);

    // A table nobody has sat at has no list: the wheel stops after the bet that started it.
    let result = fire([(seated_key(0), Player::no_spin()), (seated_permission(0), no_permission())]);
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(Wheel::after(0, &result.resulting_accounts).table.deadline, 0);
    assert!(calls_to(magic()).is_empty());

    // Another table's list is refused.
    let mut ix = own_tick(0, 9, NOW);
    ix.accounts[10].pubkey = seated_key(1);
    let mut known = shown.accounts().to_vec();
    known.extend(seated(1, &[(ada, NOW)]));
    assert_eq!(mollusk().process_instruction(&ix, &named(&ix, &known)).raw_result, core(casino_core::CoreError::InvalidPDA));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_still_wheel_starts_with_a_bet_but_a_ball_on_show_holds_it_for_the_next_round() {
    let player = Player::fixed();
    let bet_at = |w: Wheel| {
        let ix = resolve_bet(&player, 0, layout(), true);
        mollusk().process_instruction(&ix, &at_wheel(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books(), w.accounts()))
    };
    let mut showing = Wheel::landed(0, 9);
    showing.table.deadline = NOW + 2;
    assert_eq!(bet_at(showing).raw_result, custom(roulette::error::GameError::BettingClosed as u32), "the next round takes it");
    let mut stopped = Wheel::landed(0, 9);
    stopped.table.deadline = 0;
    let result = bet_at(stopped);
    assert_eq!(result.raw_result, Ok(()));
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.table.round, w.table.phase()), (10, Phase::Betting));
    assert_eq!(magic_calls(6).len(), 1, "its task");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_round_nobody_bet_in_lands_its_ball_on_the_table() {
    let mut wheel = Wheel::spinning(0, 9, NOW + 5, &[]);
    wheel.table.closed_at = (NOW - 1) as u32;
    let ix = callback_round(0, 9, landing_on(23), &[]);
    let result = mollusk().process_instruction(&ix, &named(&ix, &wheel.accounts()));
    assert_eq!(result.raw_result, Ok(()));
    let (_, table) = result.resulting_accounts.iter().find(|(k, _)| *k == table_key(0)).unwrap();
    let t = *bytemuck::from_bytes::<Table>(&table.data[..Table::SIZE]);
    assert_eq!((t.phase(), t.number, t.history[0]), (Phase::Landed, 23, 23));
    assert_eq!(t.deadline, NOW - 1 + roulette::constants::SPIN_SECS + roulette::constants::RESULT_SECS);
    assert!(calls_to(magic()).is_empty(), "nobody to publish to");
}

// ── the house paying ───────────────────────────────────────────────────────────────────────

/// `PaySpin` for `player`'s spin, as the spin's task fires it: paying no sooner than `after`.
/// Nobody signs it.
fn pay_spin(player: &Player, after: i64) -> Instruction {
    instruction_of(roulette::utils::round::pay_instruction(&core_key(&player.spin), &casino_core::vault::ledger(&core_key(&player.user)), after))
}

fn pay_mark(player: &Player, after: i64) -> [u8; 32] {
    casino_core::marker::of_instruction(&roulette::utils::round::pay_instruction(&core_key(&player.spin), &casino_core::vault::ledger(&core_key(&player.user)), after))
}

fn pay_mark_of(account: &Account) -> [u8; 32] {
    account.data[Spin::PAY_MARK..Spin::PAY_MARK + 32].try_into().unwrap()
}

/// `player`'s fixture spin (red 0.1 and 17 at 0.01) of round 9 at table 0, at `status`, its ball
/// on `number`, holding the marker of a payout due at `marked_for` (none: nothing scheduled).
fn landed_spin(player: &Player, status: SpinStatus, number: u8, marked_for: Option<i64>) -> Account {
    let mut spin = waiting(player, 0, 9, [0; 32]);
    let s = bytemuck::from_bytes_mut::<Spin>(&mut spin.data[..Spin::SIZE]);
    s.status = status as u64;
    s.number = number;
    if let Some(after) = marked_for {
        spin.data[Spin::PAY_MARK..Spin::PAY_MARK + 32].copy_from_slice(&pay_mark(player, after));
    }
    spin
}

/// `ix`, a `PaySpin`, run over `player`'s `spin`.
fn pay(ix: &Instruction, player: &Player, spin: Account) -> mollusk_svm::result::InstructionResult {
    let known = [(player.spin, spin), (pda(&[b"analytics"]), books()), (vault(), builtin(vault(), "fake_vault"))];
    mollusk().process_instruction(ix, &named(ix, &known))
}

/// The house's task landing on `player`'s spin as [`landed_spin`] makes it, its payout due now.
fn paid(player: &Player, status: SpinStatus, number: u8) -> mollusk_svm::result::InstructionResult {
    pay(&pay_spin(player, NOW), player, landed_spin(player, status, number, Some(NOW)))
}

fn spin_account_of(player: &Player, result: &mollusk_svm::result::InstructionResult) -> Account {
    result.resulting_accounts.iter().find(|(k, _)| *k == player.spin).unwrap().1.clone()
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_house_pays_a_landed_spin_on_its_task_s_paying_fire() {
    let player = Player::new();
    // The task's at-once fire, the ball still rolling: nothing paid, and the marker stays for
    // the fire that lands.
    let result = pay(&pay_spin(&player, NOW + 2), &player, landed_spin(&player, SpinStatus::Rolled, 17, Some(NOW + 2)));
    assert_eq!(result.raw_result, Ok(()));
    assert!(calls_to(vault()).is_empty() && calls_to(magic()).is_empty());
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!((s.status, pay_mark_of(&spin_account_of(&player, &result))), (SpinStatus::Rolled as u64, pay_mark(&player, NOW + 2)));

    // The paying fire. On 17: the straight-up pays 0.36, the red loses.
    let result = paid(&player, SpinStatus::Rolled, 17);
    assert_eq!(result.raw_result, Ok(()));
    let settles = calls_to(vault());
    assert_eq!(settles.len(), 1);
    assert_eq!(settles[0][40..48], (36 * SOL / 100).to_le_bytes(), "what the layout returns on 17");
    assert!(calls_to(magic()).is_empty(), "no referrer to credit");
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!(s.status, SpinStatus::Collected as u64, "free for the next bet");
    assert_eq!(pay_mark_of(&spin_account_of(&player, &result)), [0; 32], "the marker is used");
    let trailer = player.trailer_after(&result.resulting_accounts).unwrap();
    assert_eq!((trailer.status, trailer.paid), (observe::SETTLED, 36 * SOL / 100));
    let (a, _) = books_after(&result.resulting_accounts);
    assert_eq!((row(&a.payouts, [0; 32]), a.spins_collected[0]), (36 * SOL / 100, 1));
    println!("pay_spin, a win: {} CU (the vault's own work not included)", result.compute_units_consumed);

    // A loss moves nothing and is collected all the same.
    let result = paid(&player, SpinStatus::Rolled, 2);
    assert_eq!(result.raw_result, Ok(()));
    assert!(calls_to(vault()).is_empty());
    assert_eq!(player.spin_after(&result.resulting_accounts).0.status, SpinStatus::Collected as u64);
    let (a, _) = books_after(&result.resulting_accounts);
    assert_eq!((row(&a.payouts, [0; 32]), a.spins_collected[0]), (0, 1));

    // Collected already (the player did it themselves), or still waiting for its ball: nothing.
    for status in [SpinStatus::Collected, SpinStatus::Bought] {
        let result = paid(&player, status, 17);
        assert_eq!(result.raw_result, Ok(()));
        assert!(calls_to(vault()).is_empty());
        assert_eq!(player.spin_after(&result.resulting_accounts).0.status, status as u64);
    }
    // Closed since: nothing.
    let result = pay(&pay_spin(&player, NOW), &player, Player::no_spin());
    assert_eq!(result.raw_result, Ok(()));
    assert!(calls_to(vault()).is_empty());
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn only_the_payout_the_house_wrote_down_pays_a_spin() {
    // Nobody signs a payout, so anyone may send one: it pays only if it is the one whose marker
    // the spin holds, and then only once.
    let player = Player::new();
    let nothing = |what: &str, ix: &Instruction, spin: Account| {
        let before = spin.clone();
        let result = pay(ix, &player, spin);
        assert_eq!(result.raw_result, Ok(()), "{what}");
        assert!(calls_to(vault()).is_empty(), "{what}");
        assert_eq!(spin_account_of(&player, &result).data, before.data, "{what}: the spin as it was, for the player's own collect");
    };
    nothing("no marker", &pay_spin(&player, NOW), landed_spin(&player, SpinStatus::Rolled, 17, None));
    nothing("a payout for another time", &pay_spin(&player, NOW - 1), landed_spin(&player, SpinStatus::Rolled, 17, Some(NOW)));

    // Paid once: the same payout sent again finds its marker gone, even on a spin put back to
    // landed.
    let result = paid(&player, SpinStatus::Rolled, 17);
    assert_eq!((result.raw_result.clone(), calls_to(vault()).len()), (Ok(()), 1));
    let mut again = spin_account_of(&player, &result);
    bytemuck::from_bytes_mut::<Spin>(&mut again.data[..Spin::SIZE]).status = SpinStatus::Rolled as u64;
    nothing("sent again", &pay_spin(&player, NOW), again);

    // The house's own accounts are pinned.
    for at in [0, 1, 5] {
        let mut ix = pay_spin(&player, NOW);
        ix.accounts[at].pubkey = Pubkey::new_unique();
        let result = pay(&ix, &player, landed_spin(&player, SpinStatus::Rolled, 17, Some(NOW)));
        assert!(result.raw_result.is_err(), "account {at}");
        assert!(calls_to(vault()).is_empty());
    }
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_house_pays_only_the_spin_s_own_player() {
    let player = Player::new();
    let mut ix = pay_spin(&player, NOW);
    ix.accounts[3].pubkey = fixed(casino_core::vault::ledger(&core_key(&Pubkey::new_unique())));
    let result = pay(&ix, &player, landed_spin(&player, SpinStatus::Rolled, 17, Some(NOW)));
    assert_eq!(result.raw_result, core(casino_core::CoreError::InvalidPDA));
    assert!(calls_to(vault()).is_empty());
}

// ── a bet keeps the seat ────────────────────────────────────────────────────────────────────

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_bet_keeps_its_player_s_wallet_seated() {
    let player = Player::fixed();
    let other = Pubkey::new_unique();
    let bet = |extra: &[(Pubkey, Account, bool)]| {
        let ix = resolve_bet(&player, 0, layout(), true);
        let ix = naming(ix, &extra.iter().map(|(k, _, w)| (*k, *w)).collect::<Vec<_>>());
        let mut accounts = bet_accounts(&ix, player.spin_account(SpinStatus::Collected, 3), player.full_permission(), books());
        accounts.extend(extra.iter().map(|(k, a, _)| (*k, a.clone())));
        mollusk().process_instruction(&ix, &accounts)
    };
    let list = |players: &[(Pubkey, i64)]| seated(0, players)[0].1.clone();

    // The station, then the list: the wallet's seat is refreshed, and nobody else's.
    let seat = Pubkey::new_unique();
    let result = bet(&[(seat, station(), false), (seated_key(0), list(&[(other, NOW - 50), (player.user, NOW - 100)]), true)]);
    assert_eq!(result.raw_result, Ok(()));
    let s = seated_after(0, &result.resulting_accounts);
    assert_eq!((s.count, s.seen[0], s.seen[1]), (2, NOW - 50, NOW));
    assert_eq!(player.trailer_after(&result.resulting_accounts).unwrap().observer, [0; 32], "a station is not registered");
    println!("resolve_bet, reusing the spin, 3 bets, refreshing the seat: {} CU", result.compute_units_consumed);

    // The list alone: refreshed, and no station.
    let result = bet(&[(seated_key(0), list(&[(player.user, NOW - 100)]), true)]);
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(seated_after(0, &result.resulting_accounts).seen[0], NOW);
    assert_eq!(player.trailer_after(&result.resulting_accounts).unwrap().observer, [0; 32]);

    // Seated by the session key, or not at all: a bet seats nobody. Gone idle: not brought back.
    for (players, what) in [
        (vec![(player.session, NOW - 100)], "the session key"),
        (vec![(other, NOW - 100)], "not seated"),
        (vec![(player.user, NOW - roulette::constants::SEATED_IDLE_SECS)], "idle"),
    ] {
        let result = bet(&[(seated_key(0), list(&players), true)]);
        assert_eq!(result.raw_result, Ok(()), "{what}");
        let s = seated_after(0, &result.resulting_accounts);
        assert!(!s.players[..s.count as usize].contains(&player.user.to_bytes()), "{what}");
        assert!(s.seen[..s.count as usize].iter().all(|seen| *seen != NOW), "{what}");
    }

    // Another table's list is refused, and the settle unwinds with it.
    let result = bet(&[(seated_key(1), seated(1, &[(player.user, NOW - 100)])[0].1.clone(), true)]);
    assert_eq!(result.raw_result, core(casino_core::CoreError::InvalidPDA));
}

// ── placing chips on a bet already down ────────────────────────────────────────────────────

/// `player`'s spin holding `bets` for round `round` of table 0, paid for, waiting for its ball.
fn down(player: &Player, round: u32, bets: &[PlaceBet]) -> Account {
    let mut account = waiting(player, 0, round, [0; 32]);
    let s = bytemuck::from_bytes_mut::<Spin>(&mut account.data[..Spin::SIZE]);
    s.count = bets.len() as u8;
    s.stake = bets.iter().map(|b| b.amount).sum();
    s.bets = [Bet { amount: 0, kind: 0, a: 0, b: 0, _pad: [0; 5] }; MAX_BETS];
    for (slot, b) in s.bets.iter_mut().zip(bets) {
        *slot = Bet { amount: b.amount, kind: b.kind, a: b.a, b: b.b, _pad: [0; 5] };
    }
    account
}

fn placed(spin: &Spin) -> Vec<PlaceBet> {
    spin.wagers().map(|w| PlaceBet { kind: w.kind, a: w.a, b: w.b, amount: w.amount }).collect()
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn chips_placed_in_the_window_add_to_the_round_s_bet() {
    let player = Player::new();
    let first = layout();
    let generation = bytemuck::from_bytes::<Spin>(&down(&player, 7, &first).data[..Spin::SIZE]).generation;
    // Red again (the same spot: the chips stack) and a new straight-up on 5.
    let more = vec![PlaceBet { kind: RED_BET, a: 0, b: 0, amount: SOL / 10 }, PlaceBet { kind: STRAIGHT, a: 5, b: 0, amount: SOL / 100 }];
    let ix = resolve_bet(&player, 0, more.clone(), true);
    let wheel = Wheel::betting(0, 7, NOW + 5, &[player.spin]);
    let result = mollusk().process_instruction(&ix, &at_wheel(&ix, down(&player, 7, &first), player.full_permission(), books(), wheel.accounts()));
    assert_eq!(result.raw_result, Ok(()));
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    let mut want = first.clone();
    want[0].amount += SOL / 10;
    want.push(more[1]);
    assert_eq!(placed(&s), want, "the red stacks; the 5 is a new bet at the end");
    let charged: u64 = more.iter().map(|b| b.amount).sum();
    let before: u64 = first.iter().map(|b| b.amount).sum();
    assert_eq!((s.status, s.generation, s.round, s.stake), (SpinStatus::Bought as u64, generation, 7, before + charged), "the same bet, grown");
    let t = player.trailer_after(&result.resulting_accounts).unwrap();
    assert_eq!((t.status, t.stake, t.round, t.generation), (observe::PENDING, before + charged, 7, generation));
    assert_eq!(t.bet, s.placed(), "the floor is shown the merged layout");
    let (a, intake) = books_after(&result.resulting_accounts);
    assert_eq!((a.lamports_in, a.spins_placed[0]), (charged, 0), "only the new chips were paid in; no new spin");
    assert_eq!(row(&intake.stakes, [0; 32]), charged);
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.bettors.count, w.table.bettors), (1, 1), "already listed: listed once");
    println!("resolve_bet, adding 2 chips to 3 bets: {} CU", result.compute_units_consumed);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_layout_takes_chips_to_its_sixteenth_spot_and_no_further() {
    let player = Player::new();
    let wheel = || Wheel::betting(0, 7, NOW + 5, &[player.spin]).accounts();
    let add = |down_bets: &[PlaceBet], chip: PlaceBet| {
        let ix = resolve_bet(&player, 0, vec![chip], true);
        mollusk().process_instruction(&ix, &at_wheel(&ix, down(&player, 7, down_bets), player.full_permission(), books(), wheel()))
    };
    let all = widest();
    // Fifteen down, the sixteenth placed: the widest layout, within the budget.
    let result = add(&all[..15], all[15]);
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(placed(&player.spin_after(&result.resulting_accounts).0), all);
    println!("resolve_bet, adding the 16th spot to 15: {} CU", result.compute_units_consumed);
    assert!(result.compute_units_consumed < 200_000);
    // Sixteen down: a seventeenth spot is refused; a chip on a spot already bet still stacks.
    let seventeenth = PlaceBet { kind: STRAIGHT, a: 20, b: 0, amount: SOL / 100 };
    assert_eq!(add(&all, seventeenth).raw_result, custom(roulette::error::GameError::InvalidBet as u32));
    assert_eq!(add(&all, all[3]).raw_result, Ok(()));
    // Past the table's limit on one spot: refused, as a layout placed whole would be.
    let mut heavy = all[0];
    heavy.amount = SOL;
    assert_eq!(add(&all, heavy).raw_result, custom(roulette::error::GameError::BetOutOfLimits as u32));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn chips_are_refused_once_the_window_shuts_and_a_new_round_starts_fresh() {
    let player = Player::new();
    let chip = PlaceBet { kind: STRAIGHT, a: 5, b: 0, amount: SOL / 100 };
    let ix = resolve_bet(&player, 0, vec![chip], true);
    // The window shut: refused, so the vault unwinds the settle.
    let shut = Wheel::betting(0, 7, NOW, &[player.spin]).accounts();
    let result = mollusk().process_instruction(&ix, &at_wheel(&ix, down(&player, 7, &layout()), player.full_permission(), books(), shut));
    assert_eq!(result.raw_result, custom(roulette::error::GameError::BettingClosed as u32));
    // A bet from a round gone by, still waiting for its ball, takes no chips for this one.
    let open = Wheel::betting(0, 7, NOW + 5, &[]).accounts();
    let result = mollusk().process_instruction(&ix, &at_wheel(&ix, down(&player, 6, &layout()), player.full_permission(), books(), open));
    assert_eq!(result.raw_result, core(casino_core::CoreError::AlreadyInitialized));
    // Collected: the chips are a new bet, one generation on, its layout theirs alone.
    let mut collected = down(&player, 6, &layout());
    let generation = {
        let s = bytemuck::from_bytes_mut::<Spin>(&mut collected.data[..Spin::SIZE]);
        s.status = SpinStatus::Collected as u64;
        s.generation
    };
    let open = Wheel::betting(0, 7, NOW + 5, &[]).accounts();
    let result = mollusk().process_instruction(&ix, &at_wheel(&ix, collected, player.full_permission(), books(), open));
    assert_eq!(result.raw_result, Ok(()));
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!((placed(&s), s.generation, s.round, s.stake), (vec![chip], generation + 1, 7, SOL / 100));
}

// ── SetLayout: the round's layout, whole ───────────────────────────────────────────────────

/// `ResolveSetLayout` (36) for `player` at table 0: layout `bets`, at `version`, the request having
/// seen `down` staked; signed for by `consenter`.
fn resolve_set(player: &Player, bets: Vec<PlaceBet>, version: u64, down: u64, consenter: Pubkey) -> Instruction {
    let mut ix = resolve_bet(player, 0, vec![], true);
    let args = roulette::instructions::set_layout::ResolveSetLayout {
        human: core_key(&player.user), table_id: 0, consenter: core_key(&consenter), version, down, bets,
        referrer: casino_core::referral::Referrer(None),
    };
    ix.data = [36u64.to_le_bytes().to_vec(), borsh::to_vec(&args).unwrap()].concat();
    ix
}

fn staked(bets: &[PlaceBet]) -> u64 {
    bets.iter().map(|b| b.amount).sum()
}

fn with_version(mut spin: Account, version: u32) -> Account {
    let at = Spin::SIZE + 36;
    spin.data[at..at + 4].copy_from_slice(&version.to_le_bytes());
    spin
}

fn version_of(account: &Account) -> u32 {
    let at = Spin::SIZE + 36;
    u32::from_le_bytes(account.data[at..at + 4].try_into().unwrap())
}

/// Settles `ix` over `player`'s `spin` at round 7 of table 0, open until `deadline`.
fn set_at(ix: &Instruction, player: &Player, spin: Account, deadline: i64, listed: bool) -> mollusk_svm::result::InstructionResult {
    let spins: Vec<Pubkey> = if listed { vec![player.spin] } else { vec![] };
    let wheel = Wheel::betting(0, 7, deadline, &spins).accounts();
    mollusk().process_instruction(ix, &at_wheel(ix, spin, player.full_permission(), books(), wheel))
}

fn spin_account_after(player: &Player, result: &mollusk_svm::result::InstructionResult) -> Account {
    result.resulting_accounts.iter().find(|(k, _)| *k == player.spin).unwrap().1.clone()
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_layout_set_whole_moves_only_the_difference_either_way() {
    let player = Player::new();
    let first = layout();
    let before = staked(&first);
    let five = PlaceBet { kind: STRAIGHT, a: 5, b: 0, amount: SOL / 100 };

    // Up: the layout and one more spot. The books take the difference.
    let mut more = first.clone();
    more.push(five);
    let ix = resolve_set(&player, more.clone(), 1, before, player.session);
    let result = set_at(&ix, &player, down(&player, 7, &first), NOW + 5, true);
    assert_eq!(result.raw_result, Ok(()));
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!((placed(&s), s.stake, s.round, s.status), (more.clone(), before + SOL / 100, 7, SpinStatus::Bought as u64));
    assert_eq!(version_of(&spin_account_after(&player, &result)), 1);
    assert_eq!(books_after(&result.resulting_accounts).0.lamports_in, SOL / 100, "the chip placed, and only it");
    let t = player.trailer_after(&result.resulting_accounts).unwrap();
    assert_eq!((t.stake, t.bet), (before + SOL / 100, s.placed()));
    assert_eq!(Wheel::after(0, &result.resulting_accounts).bettors.count, 1, "listed once");

    // Down: only the red is kept. Equal: the same stake laid out otherwise.
    let ix = resolve_set(&player, vec![first[0]], 2, before, player.session);
    let result = set_at(&ix, &player, with_version(down(&player, 7, &first), 1), NOW + 5, true);
    assert_eq!(result.raw_result, Ok(()));
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!((placed(&s), s.stake), (vec![first[0]], first[0].amount));
    let same = vec![PlaceBet { kind: RED_BET, a: 0, b: 0, amount: before }];
    let ix = resolve_set(&player, same.clone(), 2, before, player.session);
    let result = set_at(&ix, &player, with_version(down(&player, 7, &first), 1), NOW + 5, true);
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(placed(&player.spin_after(&result.resulting_accounts).0), same, "nothing moved; the layout rearranged");

    // Chips stacked on one spot merge: two reds are one red of both.
    let reds = vec![first[0], first[0]];
    let ix = resolve_set(&player, reds, 1, 0, player.session);
    let mut collected = down(&player, 6, &first);
    bytemuck::from_bytes_mut::<Spin>(&mut collected.data[..Spin::SIZE]).status = SpinStatus::Collected as u64;
    let result = set_at(&ix, &player, collected, NOW + 5, false);
    assert_eq!(result.raw_result, Ok(()));
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!(placed(&s), vec![PlaceBet { amount: 2 * first[0].amount, ..first[0] }]);
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn an_older_layout_settling_late_is_refused_and_moves_nothing() {
    let player = Player::new();
    let first = layout();
    let before = staked(&first);
    let v2 = vec![first[0]];
    // v2 lands first.
    let ix = resolve_set(&player, v2.clone(), 2, before, player.session);
    let result = set_at(&ix, &player, down(&player, 7, &first), NOW + 5, true);
    assert_eq!(result.raw_result, Ok(()));
    let after_v2 = spin_account_after(&player, &result);
    // v1, asked for first, settles after: refused — the vault unwinds it — and v2 stands.
    let ix = resolve_set(&player, first.clone(), 1, before, player.session);
    assert_eq!(set_at(&ix, &player, after_v2.clone(), NOW + 5, true).raw_result, custom(roulette::error::GameError::StaleLayout as u32));
    let ix = resolve_set(&player, first.clone(), 2, first[0].amount, player.session);
    assert_eq!(set_at(&ix, &player, after_v2.clone(), NOW + 5, true).raw_result, custom(roulette::error::GameError::StaleLayout as u32), "the same version again");
    assert_eq!(placed(bytemuck::from_bytes::<Spin>(&after_v2.data[..Spin::SIZE])), v2);
    // The spin moved since the request: what it saw down is not what is down.
    let ix = resolve_set(&player, first.clone(), 3, before, player.session);
    assert_eq!(set_at(&ix, &player, after_v2, NOW + 5, true).raw_result, custom(roulette::error::GameError::LayoutMoved as u32));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn an_empty_layout_takes_the_bet_off_the_round_and_a_shut_window_takes_nothing() {
    let player = Player::new();
    let first = layout();
    let before = staked(&first);
    let ix = resolve_set(&player, vec![], 1, before, player.session);
    let result = set_at(&ix, &player, down(&player, 7, &first), NOW + 5, true);
    assert_eq!(result.raw_result, Ok(()));
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!((s.status, s.stake, s.count), (SpinStatus::Collected as u64, 0, 0), "off the felt, free for the next bet");
    let w = Wheel::after(0, &result.resulting_accounts);
    assert_eq!((w.bettors.count, w.table.bettors), (0, 0), "out of the round");
    assert_eq!(player.trailer_after(&result.resulting_accounts).unwrap().status, observe::IDLE);
    println!("resolve_set_layout, an empty layout: {} CU", result.compute_units_consumed);
    assert!(result.compute_units_consumed < 200_000);
    // Nothing down and nothing named: nothing to do.
    let ix = resolve_set(&player, vec![], 1, 0, player.session);
    let mut collected = down(&player, 6, &first);
    bytemuck::from_bytes_mut::<Spin>(&mut collected.data[..Spin::SIZE]).status = SpinStatus::Collected as u64;
    assert_eq!(set_at(&ix, &player, collected, NOW + 5, false).raw_result, custom(roulette::error::GameError::InvalidBet as u32));

    // The window shut: every layout is refused.
    for bets in [vec![], first.clone(), vec![first[0]]] {
        let ix = resolve_set(&player, bets, 1, before, player.session);
        assert_eq!(set_at(&ix, &player, down(&player, 7, &first), NOW, true).raw_result, custom(roulette::error::GameError::BettingClosed as u32));
    }
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_set_layout_keeps_the_table_s_limits_and_starts_a_new_round_fresh() {
    let player = Player::new();
    let all = widest();
    let fresh = || {
        let mut s = down(&player, 6, &layout());
        bytemuck::from_bytes_mut::<Spin>(&mut s.data[..Spin::SIZE]).status = SpinStatus::Collected as u64;
        with_version(s, 9)
    };
    let generation = bytemuck::from_bytes::<Spin>(&fresh().data[..Spin::SIZE]).generation;
    // Sixteen spots on a collected spin: a new bet, one generation on, at this layout's version.
    let ix = resolve_set(&player, all.clone(), 1, 0, player.session);
    let result = set_at(&ix, &player, fresh(), NOW + 5, false);
    assert_eq!(result.raw_result, Ok(()));
    let (s, _, _) = player.spin_after(&result.resulting_accounts);
    assert_eq!((placed(&s), s.generation, s.round), (all.clone(), generation + 1, 7));
    assert_eq!(version_of(&spin_account_after(&player, &result)), 1, "a new round's versions start afresh");
    assert_eq!(Wheel::after(0, &result.resulting_accounts).bettors.count, 1, "joins the round");
    println!("resolve_set_layout, 16 spots: {} CU", result.compute_units_consumed);
    assert!(result.compute_units_consumed < 200_000);
    // Seventeen spots, or a spot past its limit: refused.
    let mut seventeen = all.clone();
    seventeen.push(PlaceBet { kind: STRAIGHT, a: 20, b: 0, amount: SOL / 100 });
    let ix = resolve_set(&player, seventeen, 1, 0, player.session);
    assert_eq!(set_at(&ix, &player, fresh(), NOW + 5, false).raw_result, custom(roulette::error::GameError::InvalidBet as u32));
    let ix = resolve_set(&player, vec![PlaceBet { kind: RED_BET, a: 0, b: 0, amount: SOL }], 1, 0, player.session);
    assert_eq!(set_at(&ix, &player, fresh(), NOW + 5, false).raw_result, custom(roulette::error::GameError::BetOutOfLimits as u32));
    // A bet waiting for an earlier round's ball takes no layout for this one.
    let ix = resolve_set(&player, all, 1, staked(&layout()), player.session);
    assert_eq!(set_at(&ix, &player, down(&player, 6, &layout()), NOW + 5, false).raw_result, core(casino_core::CoreError::AlreadyInitialized));
}

/// `SetLayout` (35) by `player`'s session key over `spin` at round 7 of table 0 (open until
/// `deadline`): the movements of the receipt it asked the vault for — (amount, from, to) — or why
/// it was refused.
fn set_request(player: &Player, bets: Vec<PlaceBet>, version: u64, spin: Account, deadline: i64) -> Result<Vec<(u64, u8, u8)>, InstructionError> {
    set_request_by(player, player.session, None, bets, version, spin, deadline)
}

/// The same, signed by `signer`, the wallet's session store as given: without one only the
/// wallet and the key the spin carries may act for the player.
fn set_request_by(player: &Player, signer: Pubkey, store: Option<Account>, bets: Vec<PlaceBet>, version: u64, spin: Account, deadline: i64) -> Result<Vec<(u64, u8, u8)>, InstructionError> {
    let args = roulette::instructions::set_layout::SetLayout { table_id: 0, version, bets, referrer: casino_core::referral::Referrer(None) };
    let ix = Instruction::new_with_bytes(
        program(),
        &[35u64.to_le_bytes().to_vec(), borsh::to_vec(&args).unwrap()].concat(),
        vec![
            AccountMeta::new_readonly(signer, true),
            AccountMeta::new_readonly(player.user, false),
            AccountMeta::new_readonly(pda(&[b"config"]), false),
            AccountMeta::new(pda(&[b"house"]), false),
            AccountMeta::new(fixed(casino_core::receipt::address(&roulette::ID, &core_key(&signer))), false),
            AccountMeta::new(fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID), false),
            AccountMeta::new_readonly(magic(), false),
            AccountMeta::new_readonly(vault(), false),
            AccountMeta::new(fixed(casino_core::vault::ledger(&core_key(&pda(&[b"house"])))), false),
            AccountMeta::new(magic_context(), false),
            AccountMeta::new_readonly(player.spin, false),
            AccountMeta::new_readonly(table_key(0), false),
            AccountMeta::new_readonly(session_store(&player.user), false),
        ],
    );
    let wheel = Wheel::betting(0, 7, deadline, &[player.spin]);
    let mut known = vec![(pda(&[b"config"]), shelf()), (player.spin, spin), (vault(), builtin(vault(), "fake_vault"))];
    known.extend(wheel.accounts());
    known.extend(store.map(|account| (session_store(&player.user), account)));
    let result = mollusk().process_instruction(&ix, &named(&ix, &known));
    result.raw_result?;
    println!("set_layout, {} bets: {} CU", args_len(&ix), result.compute_units_consumed);
    assert!(result.compute_units_consumed < 200_000);
    let calls = calls_to(vault());
    assert_eq!(calls.len(), 1, "one receipt");
    let d = &calls[0];
    let n = u32::from_le_bytes(d[8..12].try_into().unwrap()) as usize;
    Ok((0..n).map(|i| {
        let at = 12 + i * 42 + 32;
        (u64::from_le_bytes(d[at..at + 8].try_into().unwrap()), d[at + 8], d[at + 9])
    }).collect())
}

fn args_len(ix: &Instruction) -> u32 {
    u32::from_le_bytes(ix.data[24..28].try_into().unwrap())
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_set_layout_asks_for_one_receipt_for_the_difference() {
    let wide = Player::new();
    assert!(set_request(&wide, widest(), 1, down(&wide, 7, &widest()[..15]), NOW + 5).is_ok());
    let player = Player::new();
    let first = layout();
    let before = staked(&first);
    let five = PlaceBet { kind: STRAIGHT, a: 5, b: 0, amount: SOL / 100 };
    let mut more = first.clone();
    more.push(five);
    let none = || Account { lamports: 0, data: vec![], owner: magic(), executable: false, rent_epoch: 0 };
    // No spin yet: the whole layout, player → house.
    assert_eq!(set_request(&player, first.clone(), 1, none(), NOW + 5), Ok(vec![(before, 0, 1)]));
    // This round's bet down: up, down, or the same — nothing moves, the callback still runs.
    assert_eq!(set_request(&player, more, 1, down(&player, 7, &first), NOW + 5), Ok(vec![(SOL / 100, 0, 1)]));
    assert_eq!(set_request(&player, vec![first[0]], 1, down(&player, 7, &first), NOW + 5), Ok(vec![(before - first[0].amount, 1, 0)]));
    assert_eq!(set_request(&player, vec![], 1, down(&player, 7, &first), NOW + 5), Ok(vec![(before, 1, 0)]), "all of it back");
    let same = vec![PlaceBet { kind: RED_BET, a: 0, b: 0, amount: before }];
    assert_eq!(set_request(&player, same, 1, down(&player, 7, &first), NOW + 5), Ok(vec![]));
    // Refused before any receipt: an old version, nothing to do, a bet waiting for an earlier ball.
    assert_eq!(set_request(&player, first.clone(), 2, with_version(down(&player, 7, &first), 2), NOW + 5), custom(roulette::error::GameError::StaleLayout as u32).map(|_| vec![]));
    assert_eq!(set_request(&player, vec![], 1, none(), NOW + 5), custom(roulette::error::GameError::InvalidBet as u32).map(|_| vec![]));
    assert_eq!(set_request(&player, first.clone(), 1, down(&player, 6, &layout()), NOW + 5), core(casino_core::CoreError::AlreadyInitialized).map(|_| vec![]));

    // A layout that takes nothing from the player — less, the same, or all of it back — has no
    // vault consent behind it, so the request itself asks who signs: the wallet, or the key the
    // round's bet was made with. Anyone else is refused before any receipt.
    // Or a key the wallet's session store allows at this game now.
    let (stranger, allowed) = (Pubkey::new_unique(), Pubkey::new_unique());
    let store = || Some(store_allowing(&player.user, &[allowed]));
    let unauthorized = || core(casino_core::CoreError::Unauthorized).map(|_| vec![]);
    for (what, bets) in [("less", vec![first[0]]), ("the same", first.clone()), ("all back", vec![])] {
        assert_eq!(set_request_by(&player, stranger, store(), bets.clone(), 1, down(&player, 7, &first), NOW + 5), unauthorized(), "{what}");
        assert!(calls_to(vault()).is_empty(), "{what}");
        assert!(set_request_by(&player, stranger, None, bets.clone(), 1, down(&player, 7, &first), NOW + 5).is_err(), "{what}: no store at all");
        assert!(set_request_by(&player, player.user, None, bets.clone(), 1, down(&player, 7, &first), NOW + 5).is_ok(), "{what}: the wallet");
        assert!(set_request_by(&player, allowed, store(), bets, 1, down(&player, 7, &first), NOW + 5).is_ok(), "{what}: a key the store allows");
    }
    // A store that is another wallet's, or not the vault's, proves nothing.
    let others = store_allowing(&Pubkey::new_unique(), &[allowed]);
    let forged = Account { owner: Pubkey::new_unique(), ..store_allowing(&player.user, &[allowed]) };
    for account in [others, forged] {
        assert!(set_request_by(&player, allowed, Some(account), vec![first[0]], 1, down(&player, 7, &first), NOW + 5).is_err());
    }
    // More on the felt takes from the player, so the vault proves the signer: not asked here.
    let mut more = first.clone();
    more.push(five);
    assert!(set_request_by(&player, stranger, None, more, 1, down(&player, 7, &first), NOW + 5).is_ok());
}

// ── the player's own collect ───────────────────────────────────────────────────────────────

/// `RequestCollect` (20) for `player`'s spin, signed by `signer`: the one movement of the receipt
/// it asked the vault for — (mint, amount, from, to) — none for a loss, or why it was refused.
fn collect_request(player: &Player, signer: Pubkey, spin: Account) -> Result<Vec<([u8; 32], u64, u8, u8)>, InstructionError> {
    let ix = Instruction::new_with_bytes(
        program(),
        &20u64.to_le_bytes(),
        vec![
            AccountMeta::new_readonly(player.user, false),
            AccountMeta::new(pda(&[b"house"]), false),
            AccountMeta::new(player.spin, false),
            AccountMeta::new(fixed(casino_core::receipt::address(&roulette::ID, &core_key(&signer))), false),
            AccountMeta::new(fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID), false),
            AccountMeta::new_readonly(magic(), false),
            AccountMeta::new_readonly(vault(), false),
            AccountMeta::new_readonly(signer, true),
            AccountMeta::new(fixed(roulette::constants::HOUSE_LEDGER), false),
            AccountMeta::new(magic_context(), false),
        ],
    );
    let known = [(player.spin, spin), (vault(), builtin(vault(), "fake_vault"))];
    let result = mollusk().process_instruction(&ix, &named(&ix, &known));
    result.raw_result?;
    println!("request_collect: {} CU (the vault's own work not included)", result.compute_units_consumed);
    let calls = calls_to(vault());
    assert_eq!(calls.len(), 1, "one receipt");
    let d = &calls[0];
    let n = u32::from_le_bytes(d[8..12].try_into().unwrap()) as usize;
    Ok((0..n).map(|i| {
        let at = 12 + i * 42;
        (d[at..at + 32].try_into().unwrap(), u64::from_le_bytes(d[at + 32..at + 40].try_into().unwrap()), d[at + 40], d[at + 41])
    }).collect())
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_the_house_did_not_pay_is_collected_by_asking() {
    // The fallback when the house's own payout did not run: the ball is down, so there is nothing
    // left to decide, and whoever asks, the receipt pays the spin's player. The fixture spin is
    // 0.1 on red and 0.01 on 17, landed on 17, its payout's marker never used.
    let player = Player::new();
    let unpaid = || landed_spin(&player, SpinStatus::Rolled, 17, Some(NOW));
    let win = vec![([0; 32], 36 * SOL / 100, 1, 0)];
    assert_eq!(collect_request(&player, player.session, unpaid()), Ok(win.clone()), "house to player, what 17 pays");
    assert_eq!(collect_request(&player, Pubkey::new_unique(), unpaid()), Ok(win), "anyone may ask");
    // A loss is an empty receipt: its settle still calls back, and the spin is collected.
    assert_eq!(collect_request(&player, player.session, landed_spin(&player, SpinStatus::Rolled, 2, None)), Ok(vec![]));

    // Nothing to ask for: paid already — by the house or by an earlier collect — or no ball yet.
    for status in [SpinStatus::Collected, SpinStatus::Bought] {
        let refused = collect_request(&player, player.session, landed_spin(&player, status, 17, None));
        assert_eq!(refused, custom(roulette::error::GameError::NotRolled as u32).map(|_| vec![]), "{status:?}");
        assert!(calls_to(vault()).is_empty());
    }
    // The spin named must be the named player's own.
    let other = Player::new();
    let mismatched = Player { user: other.user, session: other.session, spin: player.spin };
    assert_eq!(collect_request(&mismatched, other.session, unpaid()), core(casino_core::CoreError::InvalidPDA).map(|_| vec![]));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_house_s_payout_and_the_player_s_collect_pay_a_spin_once_between_them() {
    let player = Player::new();
    // The house pays first: the collect's settle finds nothing landed.
    let paid_by_house = paid(&player, SpinStatus::Rolled, 17);
    assert_eq!(paid_by_house.raw_result, Ok(()));
    let ix = resolve_collect(&player);
    let late = mollusk().process_instruction(&ix, &collect_accounts(&ix, spin_account_of(&player, &paid_by_house), books()));
    assert_eq!(late.raw_result, core(casino_core::CoreError::WrongStatus), "so the vault unwinds the receipt");

    // The player collects first: the house's payout, marker and all, moves nothing.
    let collected = mollusk().process_instruction(&ix, &collect_accounts(&ix, landed_spin(&player, SpinStatus::Rolled, 17, Some(NOW)), books()));
    assert_eq!(collected.raw_result, Ok(()));
    let after = pay(&pay_spin(&player, NOW), &player, spin_account_of(&player, &collected));
    assert_eq!(after.raw_result, Ok(()));
    assert!(calls_to(vault()).is_empty(), "nothing paid twice");
}

// ── referrals ──────────────────────────────────────────────────────────────────────────────

use casino_core::play::Referred;
use casino_core::referral::{self, Counters, Referral};

const CREDIT_MARK: usize = <Spin as Referred>::CREDIT_MARK;

fn referral_of(account: &Account) -> Referral {
    Referral::read(&account.data, Spin::REFERRAL_AT).unwrap()
}

/// `spin` with its referral section saying it is linked to `referrer` (a spin's address; none:
/// unlinked) and owed `owed` of the `earned` it has earned as a referrer itself.
fn referred(mut spin: Account, referrer: Option<Pubkey>, owed: u64, earned: u64) -> Account {
    let section = Referral { referrer: referrer.map_or([0; 32], |k| k.to_bytes()), since: if referrer.is_some() { NOW - 100 } else { 0 }, owed, earned, ..Referral::unlinked() };
    section.write(&mut spin.data, Spin::REFERRAL_AT).unwrap();
    spin
}

/// The house's credit of `amount` to `referrer`'s spin for a stake of `player`'s, as scheduled.
fn credit(player: &Player, referrer: &Pubkey, amount: u64, link: bool) -> Instruction {
    instruction_of(referral::credit_instruction(
        &roulette::ID, &roulette::constants::HOUSE, &core_key(referrer), &roulette::constants::ANALYTICS, 37, amount, &core_key(&player.spin), link,
    ))
}

fn credit_mark(player: &Player, referrer: &Pubkey, amount: u64, link: bool) -> [u8; 32] {
    casino_core::marker::of_instruction(&referral::credit_instruction(
        &roulette::ID, &roulette::constants::HOUSE, &core_key(referrer), &roulette::constants::ANALYTICS, 37, amount, &core_key(&player.spin), link,
    ))
}

/// `spin` with a credit of `amount` to `referrer` waiting on it: its marker, and what is pending.
fn waiting_credit(mut spin: Account, player: &Player, referrer: &Pubkey, amount: u64, link: bool) -> Account {
    spin.data[CREDIT_MARK..CREDIT_MARK + 32].copy_from_slice(&credit_mark(player, referrer, amount, link));
    spin.data[CREDIT_MARK + 32..CREDIT_MARK + 40].copy_from_slice(&amount.to_le_bytes());
    spin
}

/// The credit slot of a spin: its marker and what is pending.
fn credit_slot(account: &Account) -> ([u8; 32], u64) {
    (account.data[CREDIT_MARK..CREDIT_MARK + 32].try_into().unwrap(), u64::from_le_bytes(account.data[CREDIT_MARK + 32..CREDIT_MARK + 40].try_into().unwrap()))
}

/// The credits scheduled since the last reset: (referrer's account, amount, links).
fn credits_scheduled() -> Vec<(Pubkey, u64, bool)> {
    magic_calls(6)
        .iter()
        .map(|c| scheduled(c))
        .filter(|t| t.program == program() && t.data[..8] == 37u64.to_le_bytes())
        .map(|t| (t.accounts[1].0, u64::from_le_bytes(t.data[8..16].try_into().unwrap()), t.data[16] == 1))
        .collect()
}

fn counters_after(accounts: &[(Pubkey, Account)]) -> Counters {
    let (_, account) = accounts.iter().find(|(k, _)| *k == pda(&[b"analytics"])).unwrap();
    bytemuck::pod_read_unaligned(&account.data[Analytics::WITH_INTAKE..Analytics::ACCOUNT_SIZE])
}

/// The fixture spin's stake is 0.11 SOL: its referrer's cut is 1% of it.
const CUT: u64 = 11 * SOL / 100 / 100;

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_paid_spin_schedules_its_referrer_s_cut_of_the_stake() {
    let player = Player::new();
    let referrer = Player::new();
    assert_eq!(referral::cut(11 * SOL / 100), CUT);

    // Paid by the house: one credit, to the referrer's spin, of the cut, linking nothing.
    let linked = referred(landed_spin(&player, SpinStatus::Rolled, 17, Some(NOW)), Some(referrer.spin), 0, 0);
    let result = pay(&pay_spin(&player, NOW), &player, linked.clone());
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(credits_scheduled(), vec![(referrer.spin, CUT, false)]);
    let task = scheduled(&magic_calls(6)[0]);
    assert_eq!(task.accounts, metas_of(&credit(&player, &referrer.spin, CUT, false)));
    assert!(task.accounts.iter().all(|(_, signer, _)| !signer), "nobody signs it");
    assert_eq!(credit_slot(&spin_account_of(&player, &result)), (credit_mark(&player, &referrer.spin, CUT, false), CUT), "the spin holds its marker and what is pending");
    println!("pay_spin, a win, a referrer credited: {} CU (the vault's own work not included)", result.compute_units_consumed);

    // A loss earns the same: the cut is of the stake, not of the payout.
    let lost = referred(landed_spin(&player, SpinStatus::Rolled, 2, Some(NOW)), Some(referrer.spin), 0, 0);
    assert_eq!(pay(&pay_spin(&player, NOW), &player, lost).raw_result, Ok(()));
    assert_eq!(credits_scheduled(), vec![(referrer.spin, CUT, false)]);

    // Collected by the player instead: the same credit, when the settle is given the Magic
    // context to schedule with, and none without it.
    let ix = naming(resolve_collect(&player), &[(magic_context(), true)]);
    let mut accounts = collect_accounts(&ix, linked.clone(), books());
    accounts.push((magic_context(), wallet()));
    assert_eq!(mollusk().process_instruction(&ix, &accounts).raw_result, Ok(()));
    assert_eq!(credits_scheduled(), vec![(referrer.spin, CUT, false)]);
    let ix = resolve_collect(&player);
    assert_eq!(mollusk().process_instruction(&ix, &collect_accounts(&ix, linked, books())).raw_result, Ok(()));
    assert!(credits_scheduled().is_empty());

    // A spin with no referrer schedules nothing.
    assert_eq!(paid(&player, SpinStatus::Rolled, 17).raw_result, Ok(()));
    assert!(magic_calls(6).is_empty());
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_credit_still_waiting_is_carried_for_the_same_referrer_and_forfeit_for_another() {
    let player = Player::new();
    let (referrer, earlier) = (Player::new(), Player::new());
    let landed = || referred(landed_spin(&player, SpinStatus::Rolled, 17, Some(NOW)), Some(referrer.spin), 0, 0);
    let waiting = 777;

    // The last stake's credit never landed, and it was for this referrer: the new one carries it.
    for link in [false, true] {
        let result = pay(&pay_spin(&player, NOW), &player, waiting_credit(landed(), &player, &referrer.spin, waiting, link));
        assert_eq!(result.raw_result, Ok(()));
        assert_eq!(credits_scheduled(), vec![(referrer.spin, waiting + CUT, false)], "link {link}");
        assert_eq!(credit_slot(&spin_account_of(&player, &result)).1, waiting + CUT);
    }

    // It was for someone else — a code named before this link landed: that cut stays with the
    // house, and this referrer gets this stake's alone.
    let result = pay(&pay_spin(&player, NOW), &player, waiting_credit(landed(), &player, &earlier.spin, waiting, true));
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(credits_scheduled(), vec![(referrer.spin, CUT, false)]);
    assert_eq!(credit_slot(&spin_account_of(&player, &result)), (credit_mark(&player, &referrer.spin, CUT, false), CUT));

    // The one that was waiting no longer matches the spin's marker: fired now, it credits nobody.
    let old = credit(&player, &earlier.spin, waiting, true);
    let known = [(player.spin, spin_account_of(&player, &result)), (earlier.spin, referred(earlier.spin_account(SpinStatus::Collected, 1), None, 0, 0)), (pda(&[b"analytics"]), books())];
    let fired = mollusk().process_instruction(&old, &named(&old, &known));
    assert_eq!(fired.raw_result, Ok(()));
    let (_, theirs) = fired.resulting_accounts.iter().find(|(k, _)| *k == earlier.spin).unwrap();
    assert_eq!((referral_of(theirs).owed, referral_of(theirs).earned), (0, 0));
}

/// The house's credit `ix` run over `player`'s spin and `referrer`'s.
fn credited(ix: &Instruction, player: &Player, spin: Account, referrer: &Player, theirs: Account) -> mollusk_svm::result::InstructionResult {
    let known = [(player.spin, spin), (referrer.spin, theirs), (pda(&[b"analytics"]), books())];
    mollusk().process_instruction(ix, &named(ix, &known))
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn only_the_credit_the_house_wrote_down_lands_and_it_lands_once() {
    let (player, referrer) = (Player::new(), Player::new());
    let theirs = || referred(referrer.spin_account(SpinStatus::Collected, 1), None, 50, 200);
    let mine = || waiting_credit(referred(player.spin_account(SpinStatus::Collected, 3), Some(referrer.spin), 0, 0), &player, &referrer.spin, CUT, false);
    let of = |result: &mollusk_svm::result::InstructionResult, who: &Player| referral_of(&spin_account_of(who, result));

    let ix = credit(&player, &referrer.spin, CUT, false);
    let result = credited(&ix, &player, mine(), &referrer, theirs());
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!((of(&result, &referrer).owed, of(&result, &referrer).earned), (50 + CUT, 200 + CUT));
    let c = counters_after(&result.resulting_accounts);
    assert_eq!((c.owed, c.earned), (CUT, CUT), "the house's books carry the liability");
    assert_eq!(credit_slot(&spin_account_of(&player, &result)), ([0; 32], 0), "the marker is used, nothing pending");
    println!("credit_referral: {} CU", result.compute_units_consumed);

    // Sent again, it finds its marker gone.
    let again = credited(&ix, &player, spin_account_of(&player, &result), &referrer, spin_account_of(&referrer, &result));
    assert_eq!(again.raw_result, Ok(()));
    assert_eq!(of(&again, &referrer).owed, 50 + CUT, "once");

    // Nobody signs a credit, so anyone may send one — for more, for another referrer, as a link,
    // or with no marker at all: none is the one the house wrote down, and none credits anybody.
    let thief = Player::new();
    for (what, ix, spin) in [
        ("a larger amount", credit(&player, &referrer.spin, CUT * 100, false), mine()),
        ("as a link", credit(&player, &referrer.spin, CUT, true), mine()),
        ("no marker", credit(&player, &referrer.spin, CUT, false), referred(player.spin_account(SpinStatus::Collected, 3), Some(referrer.spin), 0, 0)),
    ] {
        let result = credited(&ix, &player, spin.clone(), &referrer, theirs());
        assert_eq!(result.raw_result, Ok(()), "{what}");
        assert_eq!((of(&result, &referrer).owed, counters_after(&result.resulting_accounts).owed), (50, 0), "{what}");
        assert_eq!(credit_slot(&spin_account_of(&player, &result)), credit_slot(&spin), "{what}: the slot as it was");
    }
    let ix = credit(&player, &thief.spin, CUT, false);
    let result = credited(&ix, &player, mine(), &thief, referred(thief.spin_account(SpinStatus::Collected, 1), None, 0, 0));
    assert_eq!((result.raw_result.clone(), of(&result, &thief).owed), (Ok(()), 0), "another referrer");

    // A referrer who has no spin here is credited nothing; the house keeps that cut.
    let result = credited(&credit(&player, &referrer.spin, CUT, false), &player, mine(), &referrer, Player::no_spin());
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(counters_after(&result.resulting_accounts).owed, 0);
    assert_eq!(credit_slot(&spin_account_of(&player, &result)), ([0; 32], 0), "and the credit is spent");
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_linking_credit_links_the_player_once_and_never_to_themselves() {
    let (player, referrer) = (Player::new(), Player::new());
    let theirs = || referred(referrer.spin_account(SpinStatus::Collected, 1), None, 0, 0);
    let unlinked = |to: &Pubkey| waiting_credit(referred(player.spin_account(SpinStatus::Collected, 3), None, 0, 0), &player, to, 0, true);

    let result = credited(&credit(&player, &referrer.spin, 0, true), &player, unlinked(&referrer.spin), &referrer, theirs());
    assert_eq!(result.raw_result, Ok(()));
    let mine = referral_of(&spin_account_of(&player, &result));
    assert_eq!((mine.referrer, mine.since), (referrer.spin.to_bytes(), NOW));
    assert_eq!(counters_after(&result.resulting_accounts).players_referred, 1);

    // Linked to someone else since: left alone, and so is the cut.
    let other = Player::new();
    let taken = waiting_credit(referred(player.spin_account(SpinStatus::Collected, 3), Some(other.spin), 0, 0), &player, &referrer.spin, CUT, true);
    let result = credited(&credit(&player, &referrer.spin, CUT, true), &player, taken, &referrer, theirs());
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(referral_of(&spin_account_of(&player, &result)).referrer, other.spin.to_bytes());
    assert_eq!(referral_of(&spin_account_of(&referrer, &result)).owed, 0);

    // A referrer with no spin here cannot hold credits: no link is written to them.
    let result = credited(&credit(&player, &referrer.spin, 0, true), &player, unlinked(&referrer.spin), &referrer, Player::no_spin());
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(referral_of(&spin_account_of(&player, &result)).referrer, [0; 32]);

    // Their own spin as the code: nothing.
    let ix = credit(&player, &player.spin, 0, true);
    let known = [(player.spin, unlinked(&player.spin)), (pda(&[b"analytics"]), books())];
    let result = mollusk().process_instruction(&ix, &named(&ix, &known));
    assert_eq!(result.raw_result, Ok(()));
    assert_eq!(referral_of(&spin_account_of(&player, &result)).referrer, [0; 32]);
}

/// `ClaimReferral` (39) for `owner`'s spin, sent by `claimer`.
fn claim(claimer: &Pubkey, owner: &Player) -> Instruction {
    Instruction::new_with_bytes(
        program(),
        &39u64.to_le_bytes(),
        vec![
            AccountMeta::new_readonly(*claimer, true),
            AccountMeta::new_readonly(owner.user, false),
            AccountMeta::new(pda(&[b"house"]), false),
            AccountMeta::new_readonly(owner.spin, false),
            AccountMeta::new(magic_context(), false),
            AccountMeta::new_readonly(magic(), false),
        ],
    )
}

/// The house's `PayReferral` (40) for `owner`'s spin, as a claim schedules it.
fn pay_referral(owner: &Player) -> Instruction {
    instruction_of(referral::pay_instruction(&roulette::ID, &roulette::constants::HOUSE, &core_key(&owner.spin), &core_key(&owner.user), &roulette::constants::ANALYTICS, 40))
}

fn owed_books(owed: u64) -> Account {
    let mut account = books();
    let c = Counters { owed, earned: owed, ..Counters::default() };
    account.data[Analytics::WITH_INTAKE..Analytics::ACCOUNT_SIZE].copy_from_slice(bytemuck::bytes_of(&c));
    account
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_claim_has_the_house_pay_what_is_owed_to_the_spin_s_own_player_once() {
    let owner = Player::new();
    let owed = 5 * CUT;
    let earning = || referred(owner.spin_account(SpinStatus::Collected, 1), None, owed, 9 * CUT);

    // Anyone may ask: the claim names no ledger, only whose spin it is.
    for claimer in [owner.user, Pubkey::new_unique()] {
        let ix = claim(&claimer, &owner);
        let result = mollusk().process_instruction(&ix, &named(&ix, &[(owner.spin, earning())]));
        assert_eq!(result.raw_result, Ok(()));
        let tasks: Vec<Task> = magic_calls(6).iter().map(|c| scheduled(c)).collect();
        assert_eq!(tasks.len(), 1);
        assert_eq!((tasks[0].program, &tasks[0].data, &tasks[0].accounts), (program(), &40u64.to_le_bytes().to_vec(), &metas_of(&pay_referral(&owner))), "the payout, to the owner's own ledger");
    }
    // Nothing owed, or no spin: nothing scheduled, and no refusal to tell anyone which.
    for spin in [referred(owner.spin_account(SpinStatus::Collected, 1), None, 0, 9 * CUT), Player::no_spin()] {
        let ix = claim(&owner.user, &owner);
        let result = mollusk().process_instruction(&ix, &named(&ix, &[(owner.spin, spin)]));
        assert_eq!(result.raw_result, Ok(()));
        assert!(magic_calls(6).is_empty());
    }
    // A spin that is not the named wallet's.
    let other = Player::new();
    let ix = claim(&owner.user, &Player { user: other.user, session: other.session, spin: owner.spin });
    assert_eq!(mollusk().process_instruction(&ix, &named(&ix, &[(owner.spin, earning())])).raw_result, core(casino_core::CoreError::InvalidPDA));

    // The payout: everything owed, house to owner, and the spin says nothing is owed any more.
    let ix = pay_referral(&owner);
    let run = |ix: &Instruction, spin: Account| {
        let known = [(owner.spin, spin), (pda(&[b"analytics"]), owed_books(owed)), (vault(), builtin(vault(), "fake_vault"))];
        mollusk().process_instruction(ix, &named(ix, &known))
    };
    let result = run(&ix, earning());
    assert_eq!(result.raw_result, Ok(()));
    let settles = calls_to(vault());
    assert_eq!(settles.len(), 1);
    assert_eq!(settles[0][40..48], owed.to_le_bytes());
    let section = referral_of(&spin_account_of(&owner, &result));
    assert_eq!((section.owed, section.earned), (0, 9 * CUT), "what was earned stays on the record");
    assert_eq!(counters_after(&result.resulting_accounts).owed, 0);
    println!("pay_referral: {} CU (the vault's own work not included)", result.compute_units_consumed);

    // Fired again — a second claim's task, or anyone sending it: nothing left to pay.
    let again = run(&ix, spin_account_of(&owner, &result));
    assert_eq!(again.raw_result, Ok(()));
    assert!(calls_to(vault()).is_empty(), "once");

    // Never into another ledger, and only from the house's own.
    for at in [1, 3] {
        let mut wrong = pay_referral(&owner);
        wrong.accounts[at].pubkey = fixed(casino_core::vault::ledger(&core_key(&Pubkey::new_unique())));
        assert!(run(&wrong, earning()).raw_result.is_err(), "account {at}");
        assert!(calls_to(vault()).is_empty());
    }
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_is_not_closed_while_its_player_is_owed_referral_earnings() {
    let owner = Player::new();
    let admin = fixed(casino_core::ids::OPS_KEY);
    let close = |signer: Pubkey, spin: Account| {
        let mut data = 7u64.to_le_bytes().to_vec();
        data.extend_from_slice(owner.user.as_ref());
        let ix = Instruction::new_with_bytes(
            program(),
            &data,
            vec![
                AccountMeta::new_readonly(signer, true),
                AccountMeta::new(pda(&[b"house"]), false),
                AccountMeta::new(owner.spin, false),
                AccountMeta::new(fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID), false),
                AccountMeta::new_readonly(magic(), false),
                AccountMeta::new(pda(&[b"analytics"]), false),
            ],
        );
        let known = [(owner.spin, spin), (pda(&[b"analytics"]), books())];
        mollusk().process_instruction(&ix, &named(&ix, &known)).raw_result
    };
    let spin = |owed: u64| referred(owner.spin_account(SpinStatus::Collected, 1), None, owed, 3 * CUT);

    assert_eq!(close(admin, spin(CUT)), custom(roulette::error::GameError::StillOwed as u32), "what is owed lives on the spin");
    assert!(magic_calls(CLOSE).is_empty());
    assert_eq!(close(admin, spin(0)), Ok(()), "paid: it closes");
    assert_eq!(magic_calls(CLOSE).len(), 1);
    let refused = Err(InstructionError::MissingRequiredSignature);
    assert_eq!(close(Pubkey::new_unique(), spin(0)), refused, "and only for an admin");
    assert_eq!(close(Pubkey::new_unique(), spin(CUT)), refused, "who alone learns that a spin is owed");
    assert!(magic_calls(CLOSE).is_empty());
}

/// The Magic program's tag for closing an ephemeral account.
const CLOSE: u32 = 14;
