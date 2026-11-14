//! The built program, run. `layout.rs` pins what a table accepts; these check that the artifact
//! that will be deployed dispatches, lands the ball and refuses the way the source says it does.
//! They load `target/deploy/roulette.so`, so they need `cargo build-sbf` first, and are ignored
//! otherwise:
//!
//!     cargo build-sbf && cargo test --test program -- --ignored
//!
//! The test that matters most is `the_pocket_the_chain_lands_is_the_pocket_the_client_derives`.
//! The table renders a spin by running `roulette-engine` over the same seed; if the compiled
//! program and the host crate ever disagreed, a player would watch the ball land in one pocket and
//! be paid for another.

use bytemuck::Zeroable;
use casino_core::shelf::Header;
use mollusk_svm::Mollusk;
use solana_account::Account;
use solana_instruction::{error::InstructionError, AccountMeta, Instruction};
use solana_pubkey::Pubkey;

use roulette::error::GameError;
use roulette::instructions::request_bet::{PlaceBet, RequestBet};
use roulette::instructions::set_table::SetTable;
use roulette::state::config::{self, Config, TableConfig, INITIAL_TABLES};
use roulette::state::spin::{self, Bet, Spin, SpinStatus, NO_NUMBER};
use roulette_engine::{RED_BET, STRAIGHT};

const SOL: u64 = 1_000_000_000;
const VRF_PROGRAM: &str = "Vrf1RNUjXmQGjmQrQLvJHs9SNkvDJEsRVFPkfSQUwGz";

fn key(bytes: [u8; 32]) -> Pubkey {
    Pubkey::new_from_array(bytes)
}

fn program() -> Pubkey {
    key(roulette::ID.to_bytes())
}

fn pda(seeds: &[&[u8]]) -> Pubkey {
    Pubkey::find_program_address(seeds, &program()).0
}

/// The oracle signs a scoped request's callback as `["identity", program]` at the VRF program.
fn vrf_identity() -> Pubkey {
    Pubkey::find_program_address(&[b"identity", program().as_ref()], &VRF_PROGRAM.parse().unwrap()).0
}

fn mollusk() -> Mollusk {
    Mollusk::new(&program(), "roulette")
}

fn wallet() -> Account {
    Account::new(1_000_000_000, 0, &Pubkey::default())
}

fn owned(data: Vec<u8>) -> Account {
    Account { lamports: 1_000_000_000, data, owner: program(), executable: false, rent_epoch: 0 }
}

fn table() -> SetTable {
    SetTable { index: 0, step: SOL / 100, min_bet: SOL / 100, max_bet: SOL / 2, max_payout: 20 * SOL, mint: [0; 32], shown_in: 0 }
}

/// The shelf with `published` tables on it and room for the starting four.
fn shelf(published: &[TableConfig]) -> Account {
    let mut header = Header::zeroed();
    header.discriminator = config::DISCRIMINATOR;
    header.version = config::VERSION;
    header.count = published.len() as u64;
    let mut data = bytemuck::bytes_of(&header).to_vec();
    data.resize(Config::size_for(INITIAL_TABLES), 0);
    for (i, t) in published.iter().enumerate() {
        let at = Config::HEADER + i * Config::ITEM;
        data[at..at + Config::ITEM].copy_from_slice(bytemuck::bytes_of(t));
    }
    owned(data)
}

fn instruction(number: u64, args: impl borsh::BorshSerialize, accounts: Vec<AccountMeta>) -> Instruction {
    let mut data = number.to_le_bytes().to_vec();
    data.extend(borsh::to_vec(&args).unwrap());
    Instruction::new_with_bytes(program(), &data, accounts)
}

fn custom(code: u32) -> Result<(), InstructionError> {
    Err(InstructionError::Custom(code))
}

fn core(error: casino_core::CoreError) -> Result<(), InstructionError> {
    custom(error as u32)
}

fn game(error: GameError) -> Result<(), InstructionError> {
    custom(error as u32)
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

    /// A spin carrying a red bet and a straight-up on 17, at `status` for bet `generation`, at the
    /// size from before the floor's trailer — a reveal must still land on one. `callbacks.rs`
    /// runs the trailer.
    fn spin_account(&self, status: SpinStatus, generation: u64) -> Account {
        let mut s = Spin::zeroed();
        s.discriminator = spin::DISCRIMINATOR;
        s.version = spin::VERSION;
        s.user = self.user.to_bytes();
        s.consenter = self.session.to_bytes();
        s.status = status as u64;
        s.generation = generation;
        s.number = NO_NUMBER;
        s.count = 2;
        s.bets[0] = Bet { amount: SOL / 10, kind: RED_BET, a: 0, b: 0, _pad: [0; 5] };
        s.bets[1] = Bet { amount: SOL / 100, kind: STRAIGHT, a: 17, b: 0, _pad: [0; 5] };
        s.stake = SOL / 10 + SOL / 100;
        let mut data = bytemuck::bytes_of(&s).to_vec();
        data.extend_from_slice(bytemuck::bytes_of(&table().build_for_test()));
        owned(data)
    }

    fn spin_after(&self, accounts: &[(Pubkey, Account)]) -> Spin {
        let (_, account) = accounts.iter().find(|(k, _)| *k == self.spin).unwrap();
        *bytemuck::from_bytes::<Spin>(&account.data[..Spin::SIZE])
    }
}

fn reveal(identity: Pubkey, signed: bool, spin: Pubkey, randomness: [u8; 32], generation: u64) -> Instruction {
    let mut data = 19u64.to_le_bytes().to_vec();
    data.extend_from_slice(&randomness);
    data.extend_from_slice(&generation.to_le_bytes());
    Instruction::new_with_bytes(
        program(),
        &data,
        vec![AccountMeta { pubkey: identity, is_signer: signed, is_writable: false }, AccountMeta::new(spin, false)],
    )
}

// ── the one that matters ───────────────────────────────────────────────────────────────────

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_pocket_the_chain_lands_is_the_pocket_the_client_derives() {
    let player = Player::new();
    for byte in [0x00u8, 0x5a, 0xa5, 0xff] {
        let randomness = [byte; 32];
        let result = mollusk().process_instruction(
            &reveal(vrf_identity(), true, player.spin, randomness, 3),
            &[(vrf_identity(), wallet()), (player.spin, player.spin_account(SpinStatus::Requested, 3))],
        );
        assert_eq!(result.raw_result, Ok(()));
        let after = player.spin_after(&result.resulting_accounts);
        assert_eq!(after.number, roulette_engine::spin(&randomness), "the chain landed a different pocket");
        assert_eq!(after.status, SpinStatus::Rolled as u64);
        assert_eq!(after.seed, randomness, "the seed is kept so the pocket can be re-derived");
        assert_eq!(after.count, 2, "the layout is untouched");
    }
}

// ── what the callback refuses ──────────────────────────────────────────────────────────────

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_late_answer_for_an_earlier_bet_is_refused() {
    let player = Player::new();
    let result = mollusk().process_instruction(
        &reveal(vrf_identity(), true, player.spin, [1; 32], 2),
        &[(vrf_identity(), wallet()), (player.spin, player.spin_account(SpinStatus::Requested, 3))],
    );
    assert_eq!(result.raw_result, core(casino_core::CoreError::WrongStatus));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_second_callback_for_the_same_bet_is_refused() {
    let player = Player::new();
    let result = mollusk().process_instruction(
        &reveal(vrf_identity(), true, player.spin, [1; 32], 3),
        &[(vrf_identity(), wallet()), (player.spin, player.spin_account(SpinStatus::Rolled, 3))],
    );
    assert_eq!(result.raw_result, core(casino_core::CoreError::WrongStatus));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn only_the_vrf_identity_may_answer() {
    let player = Player::new();
    let stranger = Pubkey::new_unique();
    let result = mollusk().process_instruction(
        &reveal(stranger, true, player.spin, [1; 32], 3),
        &[(stranger, wallet()), (player.spin, player.spin_account(SpinStatus::Requested, 3))],
    );
    assert_eq!(result.raw_result, Err(InstructionError::MissingRequiredSignature));

    let result = mollusk().process_instruction(
        &reveal(vrf_identity(), false, player.spin, [1; 32], 3),
        &[(vrf_identity(), wallet()), (player.spin, player.spin_account(SpinStatus::Requested, 3))],
    );
    assert_eq!(result.raw_result, Err(InstructionError::MissingRequiredSignature));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_callback_aimed_at_a_stranger_s_spin_is_refused() {
    // The VRF identity signs whatever request named it, so the callback binds itself to the PDA
    // of the user the spin says it belongs to.
    let player = Player::new();
    let elsewhere = Pubkey::new_unique();
    let result = mollusk().process_instruction(
        &reveal(vrf_identity(), true, elsewhere, [1; 32], 3),
        &[(vrf_identity(), wallet()), (elsewhere, player.spin_account(SpinStatus::Requested, 3))],
    );
    assert_eq!(result.raw_result, core(casino_core::CoreError::InvalidPDA));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn only_a_spin_at_this_layout_is_ever_written() {
    // A zeroed account, another discriminator, another version: none is a spin the reveal may
    // move along, whatever its status field happens to say.
    let player = Player::new();
    let mut zeroed = player.spin_account(SpinStatus::Requested, 3);
    zeroed.data.iter_mut().for_each(|b| *b = 0);
    let mut stranger = player.spin_account(SpinStatus::Requested, 3);
    stranger.data[..8].copy_from_slice(&99u64.to_le_bytes());
    let mut newer = player.spin_account(SpinStatus::Requested, 3);
    newer.data[8..16].copy_from_slice(&(spin::VERSION + 1).to_le_bytes());
    for account in [zeroed, stranger, newer] {
        let result = mollusk().process_instruction(
            &reveal(vrf_identity(), true, player.spin, [1; 32], 3),
            &[(vrf_identity(), wallet()), (player.spin, account)],
        );
        assert_eq!(result.raw_result, Err(InstructionError::InvalidAccountData));
    }
}

// ── the shelf ──────────────────────────────────────────────────────────────────────────────

#[test]
#[ignore = "needs cargo build-sbf"]
fn an_admin_publishes_a_table_and_a_stranger_cannot() {
    let config = pda(&[b"config"]);
    let set = |admin: Pubkey| instruction(5, table(), vec![AccountMeta::new_readonly(admin, true), AccountMeta::new(config, false)]);

    let admin = key(casino_core::ids::OPS_KEY.to_bytes());
    let result = mollusk().process_instruction(&set(admin), &[(admin, wallet()), (config, shelf(&[]))]);
    assert_eq!(result.raw_result, Ok(()));
    let (_, after) = result.resulting_accounts.iter().find(|(k, _)| *k == config).unwrap();
    let header = *bytemuck::from_bytes::<Header>(&after.data[..Config::HEADER]);
    assert_eq!(header.count, 1);
    let published = *bytemuck::from_bytes::<TableConfig>(&after.data[Config::HEADER..Config::HEADER + Config::ITEM]);
    assert_eq!(published, table().build_for_test());

    // The dev key is a hot wallet: it reads the books but signs nothing here.
    for stranger in [Pubkey::new_unique(), key(casino_core::ids::DEV_KEY.to_bytes())] {
        let result = mollusk().process_instruction(&set(stranger), &[(stranger, wallet()), (config, shelf(&[]))]);
        assert_eq!(result.raw_result, Err(InstructionError::MissingRequiredSignature));
    }
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_table_is_written_over_a_published_one_or_next_to_them_never_past() {
    // Writing past the end would publish every zeroed slot in between as a live table.
    let config = pda(&[b"config"]);
    let admin = key(casino_core::ids::OPS_KEY.to_bytes());
    let set = |index: u8| {
        instruction(5, SetTable { index, ..table() }, vec![AccountMeta::new_readonly(admin, true), AccountMeta::new(config, false)])
    };
    let one = [table().build_for_test()];
    for (index, expected) in [(0u8, Ok(())), (1, Ok(())), (2, game(GameError::InvalidTable)), (3, game(GameError::InvalidTable))] {
        let result = mollusk().process_instruction(&set(index), &[(admin, wallet()), (config, shelf(&one))]);
        assert_eq!(result.raw_result, expected, "index {index}");
    }
}

// ── what a bet is refused for, before any money moves ──────────────────────────────────────

fn bet_on(player: &Player, bets: Vec<PlaceBet>) -> Result<(), InstructionError> {
    let config = pda(&[b"config"]);
    let house = pda(&[b"house"]);
    let house_ledger = key(casino_core::vault::ledger(&casino_core::chain::Pubkey::new_from_array(house.to_bytes())).to_bytes());
    let receipt = key(casino_core::receipt::address(&roulette::ID, &casino_core::chain::Pubkey::new_from_array(player.session.to_bytes())).to_bytes());
    let fixed = |k: casino_core::chain::Pubkey| key(k.to_bytes());
    let (ephemeral_vault, magic_program, magic_context, vault_program) = (
        fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID),
        fixed(casino_core::magicblock::MAGIC_PROGRAM_ID),
        fixed(casino_core::magicblock::MAGIC_CONTEXT_ID),
        fixed(casino_core::ids::VAULT_PROGRAM),
    );
    let ix = instruction(
        16,
        RequestBet { table_id: 0, bets, referrer: casino_core::referral::Referrer(None) },
        vec![
            AccountMeta::new_readonly(player.session, true),
            AccountMeta::new_readonly(player.user, false),
            AccountMeta::new_readonly(config, false),
            AccountMeta::new(house, false),
            AccountMeta::new(receipt, false),
            AccountMeta::new(ephemeral_vault, false),
            AccountMeta::new_readonly(magic_program, false),
            AccountMeta::new_readonly(vault_program, false),
            AccountMeta::new(house_ledger, false),
            AccountMeta::new(magic_context, false),
        ],
    );
    let accounts = [
        (player.session, wallet()),
        (player.user, wallet()),
        (config, shelf(&[table().build_for_test()])),
        (house, owned(vec![])),
        (receipt, wallet()),
        (ephemeral_vault, wallet()),
        (magic_program, wallet()),
        (vault_program, wallet()),
        (house_ledger, wallet()),
        (magic_context, wallet()),
    ];
    mollusk().process_instruction(&ix, &accounts).raw_result
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn chips_off_the_layout_are_refused_before_any_money_moves() {
    let player = Player::new();
    let bet = |kind, a, amount| PlaceBet { kind, a, b: 0, amount };
    assert_eq!(bet_on(&player, vec![bet(STRAIGHT, 38, SOL / 100)]), game(GameError::InvalidBet));
    assert_eq!(bet_on(&player, vec![]), game(GameError::InvalidBet));
    assert_eq!(bet_on(&player, vec![bet(RED_BET, 0, SOL / 100 + 1)]), game(GameError::BetOutOfLimits), "not whole chips");
    // The table's limits are judged on the layout the chips make, which may already hold a bet:
    // in the settle (`resolve_bet`), where a layout breaking them is refused and the vault unwinds
    // the settle. Here such chips reach the vault.
    assert_eq!(bet_on(&player, vec![bet(RED_BET, 0, SOL)]), Err(InstructionError::UnsupportedProgramId));
    let split = PlaceBet { kind: roulette_engine::SPLIT, a: 32, b: 35, amount: SOL / 2 };
    assert_eq!(bet_on(&player, vec![bet(STRAIGHT, 32, SOL / 2), split]), Err(InstructionError::UnsupportedProgramId));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_cannot_be_collected_before_the_ball_lands() {
    let player = Player::new();
    let house = pda(&[b"house"]);
    let fixed = |k: casino_core::chain::Pubkey| key(k.to_bytes());
    let house_ledger = fixed(casino_core::vault::ledger(&casino_core::chain::Pubkey::new_from_array(house.to_bytes())));
    let receipt = fixed(casino_core::receipt::address(&roulette::ID, &casino_core::chain::Pubkey::new_from_array(player.session.to_bytes())));
    let (ephemeral_vault, magic_program, magic_context, vault_program) = (
        fixed(casino_core::magicblock::EPHEMERAL_VAULT_ID),
        fixed(casino_core::magicblock::MAGIC_PROGRAM_ID),
        fixed(casino_core::magicblock::MAGIC_CONTEXT_ID),
        fixed(casino_core::ids::VAULT_PROGRAM),
    );
    let ix = Instruction::new_with_bytes(
        program(),
        &20u64.to_le_bytes(),
        vec![
            AccountMeta::new_readonly(player.user, false),
            AccountMeta::new(house, false),
            AccountMeta::new(player.spin, false),
            AccountMeta::new(receipt, false),
            AccountMeta::new(ephemeral_vault, false),
            AccountMeta::new_readonly(magic_program, false),
            AccountMeta::new_readonly(vault_program, false),
            AccountMeta::new_readonly(player.session, true),
            AccountMeta::new(house_ledger, false),
            AccountMeta::new(magic_context, false),
        ],
    );
    for status in [SpinStatus::Bought, SpinStatus::Requested, SpinStatus::Collected] {
        let result = mollusk().process_instruction(
            &ix,
            &[
                (player.user, wallet()),
                (house, owned(vec![])),
                (player.spin, player.spin_account(status, 3)),
                (receipt, wallet()),
                (ephemeral_vault, wallet()),
                (magic_program, wallet()),
                (vault_program, wallet()),
                (player.session, wallet()),
                (house_ledger, wallet()),
                (magic_context, wallet()),
            ],
        );
        assert_eq!(result.raw_result, game(GameError::NotRolled), "{status:?}");
    }
}

// ── the permission fixes ───────────────────────────────────────────────────────────────────

fn acl() -> Pubkey {
    key(casino_core::ids::PERMISSION_PROGRAM.to_bytes())
}

/// A basenet permission as the ACL program stores one: a count, then each member's flags and key.
fn basenet_permission(account: &Pubkey, members: &[Pubkey]) -> Account {
    let mut data = vec![0u8, 255];
    data.extend_from_slice(account.as_ref());
    data.push(1);
    data.extend_from_slice(&(members.len() as u32).to_le_bytes());
    for member in members {
        data.push(0);
        data.extend_from_slice(member.as_ref());
    }
    Account { lamports: 1_000_000_000, data, owner: acl(), executable: false, rent_epoch: 0 }
}

fn sync_analytics(admin: Pubkey, permission: Pubkey) -> Instruction {
    Instruction::new_with_bytes(
        program(),
        &24u64.to_le_bytes(),
        vec![
            AccountMeta::new_readonly(admin, true),
            AccountMeta::new_readonly(pda(&[b"analytics"]), false),
            AccountMeta::new(permission, false),
            AccountMeta::new_readonly(acl(), false),
        ],
    )
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_analytics_permission_is_synced_by_the_admin_alone_and_only_its_own() {
    let analytics = pda(&[b"analytics"]);
    let permission = key(casino_core::permission::address(&casino_core::chain::Pubkey::new_from_array(analytics.to_bytes())).to_bytes());
    let members: Vec<Pubkey> = roulette::constants::analytics_members().iter().map(|k| key(k.to_bytes())).collect();
    let admin = key(casino_core::ids::OPS_KEY.to_bytes());
    let accounts = |permission_key: Pubkey, held: Account| {
        vec![(admin, wallet()), (analytics, owned(vec![0; 8])), (permission_key, held), (acl(), wallet())]
    };

    // Already naming exactly the program's members: nothing to do, and no call to make.
    let result = mollusk().process_instruction(&sync_analytics(admin, permission), &accounts(permission, basenet_permission(&analytics, &members)));
    assert_eq!(result.raw_result, Ok(()));

    // The dev key reads the books; it does not decide who else may.
    let dev = key(roulette::constants::DEV_KEY.to_bytes());
    let result = mollusk().process_instruction(
        &sync_analytics(dev, permission),
        &[(dev, wallet()), (analytics, owned(vec![0; 8])), (permission, basenet_permission(&analytics, &members)), (acl(), wallet())],
    );
    assert_eq!(result.raw_result, Err(InstructionError::MissingRequiredSignature));

    // Another account's permission, or one the ACL program does not own, is not touched.
    let elsewhere = Pubkey::new_unique();
    let result = mollusk().process_instruction(&sync_analytics(admin, elsewhere), &accounts(elsewhere, basenet_permission(&analytics, &members)));
    assert_eq!(result.raw_result, Err(InstructionError::InvalidSeeds));
    let mut forged = basenet_permission(&analytics, &members);
    forged.owner = program();
    let result = mollusk().process_instruction(&sync_analytics(admin, permission), &accounts(permission, forged));
    assert_eq!(result.raw_result, Err(InstructionError::IncorrectProgramId));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn a_spin_permission_upgrade_leaves_a_missing_permission_alone_and_refuses_a_foreign_one() {
    let player = Player::new();
    let house = pda(&[b"house"]);
    let permission = Pubkey::new_unique();
    let (vault, magic) = (Pubkey::new_unique(), Pubkey::new_unique());
    let ix = Instruction::new_with_bytes(
        program(),
        &23u64.to_le_bytes(),
        vec![
            AccountMeta::new_readonly(player.user, false),
            AccountMeta::new_readonly(player.spin, false),
            AccountMeta::new(permission, false),
            AccountMeta::new(house, false),
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(magic, false),
            AccountMeta::new_readonly(acl(), false),
        ],
    );
    let mut accounts = vec![
        (player.user, wallet()),
        (player.spin, player.spin_account(SpinStatus::Collected, 3)),
        (permission, Account::default()),
        (house, wallet()),
        (vault, wallet()),
        (magic, wallet()),
        (acl(), wallet()),
    ];
    assert_eq!(mollusk().process_instruction(&ix, &accounts).raw_result, Ok(()), "the first bet makes it, not this");
    accounts[2].1 = Account { data: vec![0; 134], owner: acl(), ..wallet() };
    assert_eq!(mollusk().process_instruction(&ix, &accounts).raw_result, Err(InstructionError::InvalidSeeds));
}

#[test]
#[ignore = "needs cargo build-sbf"]
fn only_the_admin_adds_a_caller() {
    let house = pda(&[b"house"]);
    let ledger = key(casino_core::vault::ledger(&casino_core::chain::Pubkey::new_from_array(house.to_bytes())).to_bytes());
    let args = casino_core::admin::AddCaller { caller: roulette::constants::PRIVATE_CASINO, treasury: Some(0), seeds: vec![] };
    for stranger in [Pubkey::new_unique(), key(casino_core::ids::DEV_KEY.to_bytes())] {
        let ix = instruction(
            22,
            &args,
            vec![
                AccountMeta::new_readonly(stranger, true),
                AccountMeta::new_readonly(house, false),
                AccountMeta::new_readonly(ledger, false),
                AccountMeta::new(Pubkey::new_unique(), false),
                AccountMeta::new_readonly(acl(), false),
                AccountMeta::new_readonly(key(casino_core::ids::VAULT_PROGRAM.to_bytes()), false),
            ],
        );
        let accounts: Vec<_> = ix.accounts.iter().map(|m| (m.pubkey, wallet())).collect();
        assert_eq!(mollusk().process_instruction(&ix, &accounts).raw_result, Err(InstructionError::MissingRequiredSignature));
    }
}

// ── dispatch ───────────────────────────────────────────────────────────────────────────────

#[test]
#[ignore = "needs cargo build-sbf"]
fn the_reserved_and_unknown_numbers_are_refused() {
    for number in [15u64, 99] {
        let result = mollusk().process_instruction(&Instruction::new_with_bytes(program(), &number.to_le_bytes(), vec![]), &[]);
        assert!(result.raw_result.is_err(), "instruction {number} answered something");
    }
}

/// A house withdrawal's receipt calls 0 back with the receipt and the vault's authority: it takes
/// them and does nothing.
#[test]
#[ignore = "needs cargo build-sbf"]
fn zero_takes_any_accounts_and_does_nothing() {
    let a = Pubkey::new_unique();
    let ix = Instruction::new_with_bytes(program(), &0u64.to_le_bytes(), vec![AccountMeta::new(a, false)]);
    let result = mollusk().process_instruction(&ix, &[(a, Account::default())]);
    assert!(result.raw_result.is_ok(), "0 refused: {:?}", result.raw_result);
}
