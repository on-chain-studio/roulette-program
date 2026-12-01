//! A table's round: opened when the wheel starts (the first player to sit down, or a bet at a
//! still wheel) and then by the last round's own task while anyone is seated, closed by its task at
//! the deadline, landed by one VRF callback for every spin in it. What every step names is here, so
//! the task, the request the task makes and the callback the oracle sends agree on one list.

use casino_core::chain::*;
use casino_core::ids::{VAULT_PROGRAM, VRF_PROGRAM};
use casino_core::magicblock::{create_ephemeral_account, resize_ephemeral_account, EPHEMERAL_VAULT_ID, MEMBER_READ};
use casino_core::{crank, observe, pda, permission, vrf, CoreError};

use crate::constants::{
    list_members, ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS, IDENTITY, ORACLE_QUEUE, SLOT_HASHES, SYSTEM_PROGRAM,
};
use crate::state::config::{Config, TableConfig};
use crate::state::table::{Bettors, Phase, RoundTerms, Seated, Table};
use crate::RouletteInstruction as ix;

// ── the round's task ───────────────────────────────────────────────────────────────────────────

/// The seed of a table's clock: one crank per table, the house's own, holding the round's next
/// `Tick`. One per table rather than per round, so the crank a fire is handed is always its own:
/// the rollup refuses a transaction that names, writable, an account that is not there.
pub fn tick_seed(table: &Pubkey) -> [u8; 32] {
    crank::seed(&[crate::ID.as_ref(), b"tick", table.as_ref()])
}

/// Where a table's clock lives. It is there while the wheel turns, and made by whoever starts a
/// still wheel.
pub fn tick_crank(table: &Pubkey) -> Pubkey {
    crank::address(&HOUSE, &tick_seed(table))
}

/// `["seated", id]`.
pub fn seated_key(table_id: u64) -> Pubkey {
    Pubkey::find_program_address(&[b"seated", &Table::seeds(table_id)], &crate::ID).0
}

/// What setting a table's clock takes: the house, which sponsors the crank, the crank and the
/// rollup's vault and Magic program.
pub struct Clock<'a> {
    pub house:           &'a AccountInfo,
    pub crank:           &'a AccountInfo,
    pub ephemeral_vault: &'a AccountInfo,
    pub magic_program:   &'a AccountInfo,
}

impl<'a> Clock<'a> {
    /// The clock of `table`, its crank found among `rest` by its address.
    pub fn among(
        house: &'a AccountInfo, ephemeral_vault: &'a AccountInfo, magic_program: &'a AccountInfo, table: &Pubkey, rest: &'a [AccountInfo],
    ) -> Option<Self> {
        let key = tick_crank(table);
        let crank = rest.iter().find(|account| *account.address() == key)?;
        Some(Self { house, crank, ephemeral_vault, magic_program })
    }
}

/// The `Tick` the table's clock fires, naming the deadline it lands on. Every key is fixed: the
/// table's own, and the program's and the rollup's constants.
/// Accounts: [table (w), bettors (w), house (w), identity, oracle_queue (w), slot_hashes,
///            system_program, vrf_program, seated, then the fire's own (`crank::tail`)]
pub fn tick_instruction(table: &Pubkey, bettors: &Pubkey, seated: &Pubkey, round: u64, deadline: i64) -> Instruction {
    let mut data = ix::TICK.to_le_bytes().to_vec();
    data.extend_from_slice(&round.to_le_bytes());
    data.extend_from_slice(&deadline.to_le_bytes());
    let mut accounts = vec![
        AccountMeta::new(*table, false),
        AccountMeta::new(*bettors, false),
        AccountMeta::new(HOUSE, false),
        AccountMeta::new_readonly(IDENTITY, false),
        AccountMeta::new(ORACLE_QUEUE, false),
        AccountMeta::new_readonly(SLOT_HASHES, false),
        AccountMeta::new_readonly(SYSTEM_PROGRAM, false),
        AccountMeta::new_readonly(VRF_PROGRAM, false),
        // Read only: a table nobody has sat at has no list yet, and the rollup refuses a
        // transaction that would write an account that does not exist.
        AccountMeta::new_readonly(*seated, false),
    ];
    accounts.extend(crank::tail(&HOUSE, &tick_seed(table)));
    Instruction { program_id: crate::ID, accounts, data }
}

/// Sets the table's clock to fire `round`'s `Tick` at `deadline`, in place of whatever it was to
/// fire before.
#[allow(clippy::too_many_arguments)]
pub fn schedule_tick(
    clock: &Clock,
    table: &Pubkey,
    bettors: &Pubkey,
    seated: &Pubkey,
    round: u64,
    deadline: i64,
    now: i64,
) -> ProgramResult {
    if *clock.crank.address() != tick_crank(table) {
        return Err(CoreError::InvalidPDA.into());
    }
    crank::schedule(
        clock.house, HOUSE_SEEDS, clock.crank, clock.ephemeral_vault, clock.magic_program,
        &tick_instruction(table, bettors, seated, round, deadline), tick_seed(table), crank::after(deadline - now)?,
    )
}

/// Opens the table's next round, `BETTING_SECS` long from `now`, and sets the clock that runs
/// it. Returns the round.
#[allow(clippy::too_many_arguments)]
pub fn open(
    t: &mut Table,
    b: &mut Bettors,
    clock: &Clock,
    table: &Pubkey,
    bettors: &Pubkey,
    seated: &Pubkey,
    now: i64,
) -> Result<u64, ProgramError> {
    let round = t.open(b, now)?;
    schedule_tick(clock, table, bettors, seated, round, t.deadline, now)?;
    Ok(round)
}

// ── the table's accounts ───────────────────────────────────────────────────────────────────────

/// A table's accounts, made the first time the table is played and kept: the table (public), its
/// bettors' list and, when `seated` is given, its seated list (both private from birth). The house
/// sponsors them all, as it does the spins.
#[allow(clippy::too_many_arguments)]
pub fn make_wheel(
    table_id: u64,
    table: &AccountInfo,
    bettors: &AccountInfo,
    bettors_permission: &AccountInfo,
    seated: Option<(&AccountInfo, &AccountInfo)>,
    house: &AccountInfo,
    ephemeral_vault: &AccountInfo,
    magic_program: &AccountInfo,
    permission_program: &AccountInfo,
) -> ProgramResult {
    let program_id = &crate::ID;
    let id = Table::seeds(table_id);
    let table_bump = pda::validate(program_id, table, &[b"table", &id])?;
    if table.data_len() == 0 {
        create_ephemeral_account(house, table, ephemeral_vault, magic_program, Table::WITH_TERMS as u32, &[HOUSE_SEEDS, &[b"table", &id, &[table_bump]]])?;
        table.try_borrow_mut_data()?[..Table::SIZE].copy_from_slice(bytemuck::bytes_of(&Table::new(table_id)));
    } else if table.data_len() < Table::WITH_TERMS {
        // A table made without room for its round's terms cannot be closed and made again: it is
        // grown in place, the house sponsoring the difference. The room reads as no round's terms.
        resize_ephemeral_account(house, table, ephemeral_vault, magic_program, Table::WITH_TERMS as u32, &[HOUSE_SEEDS])?;
        table.try_borrow_mut_data()?[Table::SIZE..].fill(0);
    }
    make_list(b"bettors", &id, bettors, bettors_permission, Bettors::SIZE, bytemuck::bytes_of(&Bettors::new(table_id)), house, ephemeral_vault, magic_program, permission_program)?;
    let Some((seated, seated_permission)) = seated else { return Ok(()) };
    make_list(b"seated", &id, seated, seated_permission, Seated::SIZE, bytemuck::bytes_of(&Seated::new(table_id)), house, ephemeral_vault, magic_program, permission_program)
}

/// One of a table's private lists at `[seed, id]`: made once, with `fresh` in it and a permission
/// naming [`list_members`].
#[allow(clippy::too_many_arguments)]
fn make_list(
    seed: &[u8],
    id: &[u8; 8],
    list: &AccountInfo,
    list_permission: &AccountInfo,
    size: usize,
    fresh: &[u8],
    house: &AccountInfo,
    ephemeral_vault: &AccountInfo,
    magic_program: &AccountInfo,
    permission_program: &AccountInfo,
) -> ProgramResult {
    let bump = pda::validate(&crate::ID, list, &[seed, id])?;
    if *list_permission.address() != permission::address(list.address()) {
        return Err(CoreError::InvalidPDA.into());
    }
    let seeds: &[&[u8]] = &[seed, id, &[bump]];
    if list.data_len() == 0 {
        create_ephemeral_account(house, list, ephemeral_vault, magic_program, size as u32, &[HOUSE_SEEDS, seeds])?;
        list.try_borrow_mut_data()?[..size].copy_from_slice(fresh);
    }
    if list_permission.data_len() == 0 {
        permission::create_ephemeral(
            permission_program, list, seeds, list_permission, house, HOUSE_SEEDS, ephemeral_vault, magic_program,
            list_members(), MEMBER_READ,
        )?;
    }
    Ok(())
}

// ── the round's terms ──────────────────────────────────────────────────────────────────────────

/// The terms a bet placed now is priced by: the copy the round open took at its first bet, or the
/// shelf's, for a bet that opens the round or is its first — which [`round_terms`] then copies.
pub fn bet_terms(config: &AccountInfo, table: &AccountInfo, table_id: u64) -> Result<TableConfig, ProgramError> {
    if table.data_len() >= Table::SIZE {
        let t = Table::read(table)?;
        let open = t.phase() == Phase::Betting && unix_timestamp()? < t.deadline;
        if let Some(kept) = Table::round_terms(table)?.filter(|kept| open && kept.round == t.round) {
            return Ok(kept.terms);
        }
    }
    Ok(*Config::item(config, table_id)?)
}

/// The round's terms, copied from the shelf by the round's first bet and read back by every bet
/// after it.
pub fn round_terms(config: &AccountInfo, table: &AccountInfo, table_id: u64, round: u64) -> Result<TableConfig, ProgramError> {
    if let Some(kept) = Table::round_terms(table)?.filter(|kept| kept.round == round) {
        return Ok(kept.terms);
    }
    let terms = *Config::item(config, table_id)?;
    Table::write_round_terms(table, &RoundTerms { round, terms })?;
    Ok(terms)
}

// ── the round's ball ───────────────────────────────────────────────────────────────────────────

/// A VRF request is signed by the house and the program's identity, so it may only go to
/// MagicBlock's VRF program, on the oracle queue every round names, with the real sysvar and
/// system program: any other program named there would act with the house's signature.
pub fn require_vrf(oracle_queue: &AccountInfo, slot_hashes: &AccountInfo, system_program: &AccountInfo, vrf_program: &AccountInfo) -> ProgramResult {
    if *vrf_program.address() != VRF_PROGRAM
        || *oracle_queue.address() != ORACLE_QUEUE
        || *slot_hashes.address() != SLOT_HASHES
        || *system_program.address() != SYSTEM_PROGRAM
    {
        return Err(ProgramError::IncorrectProgramId);
    }
    Ok(())
}

/// The input a round's request is made with: the table's address with the round folded in, so no
/// two rounds ask with the same one.
pub fn caller_seed(table: &Pubkey, round: u64) -> [u8; 32] {
    let mut seed = table.to_bytes();
    for (i, b) in round.to_le_bytes().iter().enumerate() {
        seed[i] ^= b;
    }
    seed
}

/// The accounts the round's VRF callback is called with, after the identity that signs it: the
/// table, then the house, the Magic context and the Magic program (for the floor's publish of
/// each watched spin), then the table's clock, the rollup's vault and Hydra (a late answer moves
/// the clock), the bettors' list, every spin in the round and, when there is one, the crank that
/// will pay them.
pub fn callback_metas(table: &Pubkey, round: u64, spins: &[[u8; 32]], bettors: &Pubkey) -> Vec<vrf::SerializableAccountMeta> {
    let meta = |pubkey, is_writable| vrf::SerializableAccountMeta { pubkey, is_signer: false, is_writable };
    let mut metas = Vec::with_capacity(9 + spins.len());
    metas.push(meta(*table, true));
    metas.extend(observe::callback_metas(&HOUSE));
    metas.push(meta(tick_crank(table), true));
    metas.push(meta(EPHEMERAL_VAULT_ID, true));
    metas.push(meta(crank::HYDRA, false));
    metas.push(meta(*bettors, true));
    metas.extend(spins.iter().map(|k| meta(Pubkey::new_from_array(*k), true)));
    if !spins.is_empty() {
        metas.push(meta(pay_crank(table, round), true));
    }
    metas
}

// ── the round's payouts ────────────────────────────────────────────────────────────────────────

/// The seed of the crank that pays a round's spins: one per table and round.
pub fn pay_seed(table: &Pubkey, round: u64) -> [u8; 32] {
    crank::seed(&[crate::ID.as_ref(), b"pay", table.as_ref(), &round.to_le_bytes()])
}

pub fn pay_crank(table: &Pubkey, round: u64) -> Pubkey {
    crank::address(&HOUSE, &pay_seed(table, round))
}

/// The `PayRound` a round's crank fires, once for each of `spins`: each fire pays the next spin
/// still waiting, into its player's ledger.
/// Accounts: [house (w), house_ledger (w), vault_program, analytics (w), then a spin (w) and its
///            player's ledger (w) for each, then the fire's own (`crank::tail`)]
pub fn pay_instruction(table: &Pubkey, round: u64, spins: &[(Pubkey, Pubkey)]) -> Instruction {
    let mut data = ix::PAY_ROUND.to_le_bytes().to_vec();
    data.extend_from_slice(table.as_ref());
    data.extend_from_slice(&round.to_le_bytes());
    let mut accounts = vec![
        AccountMeta::new(HOUSE, false),
        AccountMeta::new(HOUSE_LEDGER, false),
        AccountMeta::new_readonly(VAULT_PROGRAM, false),
        AccountMeta::new(ANALYTICS, false),
    ];
    for (spin, ledger) in spins {
        accounts.push(AccountMeta::new(*spin, false));
        accounts.push(AccountMeta::new(*ledger, false));
    }
    accounts.extend(crank::tail(&HOUSE, &pay_seed(table, round)));
    Instruction { program_id: crate::ID, accounts, data }
}

/// Makes the crank that pays `spins`, a fire for each a slot apart, the first `secs` from now,
/// when the ball has rolled its time. A round none of whose spins landed still gets its crank,
/// which closes itself: the callback was handed the account, and the rollup refuses a transaction
/// that names one it does not make.
#[allow(clippy::too_many_arguments)]
pub fn schedule_pay(
    house: &AccountInfo,
    crank_account: &AccountInfo,
    ephemeral_vault: &AccountInfo,
    magic_program: &AccountInfo,
    table: &Pubkey,
    round: u64,
    spins: &[(Pubkey, Pubkey)],
    secs: i64,
) -> ProgramResult {
    if *crank_account.address() != pay_crank(table, round) {
        return Err(CoreError::InvalidPDA.into());
    }
    crank::create(
        house, HOUSE_SEEDS, crank_account, ephemeral_vault, magic_program,
        &pay_instruction(table, round, spins), pay_seed(table, round), crank::after(secs)?, 1, spins.len().max(1) as u64,
    )
}
