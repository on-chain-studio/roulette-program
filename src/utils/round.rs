//! A table's round: opened when the wheel starts (the first player to sit down, or a bet at a
//! still wheel) and then by the last round's own task while anyone is seated, closed by its task at
//! the deadline, landed by one VRF callback for every spin in it. What every step names is here, so
//! the task, the request the task makes and the callback the oracle sends agree on one list.

use casino_core::chain::*;
use casino_core::ids::{VAULT_PROGRAM, VRF_PROGRAM};
use casino_core::magicblock::{create_ephemeral_account, resize_ephemeral_account, MAGIC_CONTEXT_ID, MAGIC_PROGRAM_ID, MEMBER_READ};
use casino_core::{marker, observe, pda, permission, task, vault, vrf, CoreError};

use crate::constants::{
    list_members, ANALYTICS, HOUSE, HOUSE_LEDGER, HOUSE_SEEDS, IDENTITY, ORACLE_QUEUE, SLOT_HASHES, SYSTEM_PROGRAM,
};
use crate::state::config::{Config, TableConfig};
use crate::state::spin::Spin;
use crate::state::table::{Bettors, Phase, RoundTerms, Seated, Table};
use crate::RouletteInstruction as ix;

// ── the round's task ───────────────────────────────────────────────────────────────────────────

/// A task's interval and fires for one fire landing `secs` from now. The scheduler fires a new
/// task once at once, ignoring its interval, then every interval: so a deadline still ahead is two
/// fires `secs` apart — the first, at once, finds its time not come and does nothing; the second
/// lands on the deadline. One already due is a single fire, at once. Never a repeating clock: nothing fires but at a deadline.
///
/// The second fire is aimed [`LATE_SECS`] past the deadline: a fire that reads a clock short of
/// its time does nothing and is the task's last, and the scheduler counts slots, not seconds.
pub fn at(secs: i64) -> (u64, u64) {
    if secs <= 0 { (1, 1) } else { ((secs + LATE_SECS) as u64 * 1_000, 2) }
}

/// How far past its deadline a timed fire is aimed.
pub const LATE_SECS: i64 = 1;

/// The task a round runs under: one per table and round. It lands on the betting's close, then —
/// scheduled again under the same id from that fire — on the result's end.
pub fn tick_id(table: &Pubkey, round: u64) -> u64 {
    task::id(&[crate::ID.as_ref(), b"tick", table.as_ref(), &round.to_le_bytes()])
}

/// `["seated", id]`.
pub fn seated_key(table_id: u64) -> Pubkey {
    Pubkey::find_program_address(&[b"seated", &Table::seeds(table_id)], &crate::ID).0
}

/// The `Tick` the round's task fires, naming the deadline it lands on. Every key is fixed: the
/// table's own, and the program's and the rollup's constants. Nobody signs it: the bettors' list
/// holds its marker.
/// Accounts: [table (w), bettors (w), house (w), magic_context (w), magic_program, identity,
///            oracle_queue (w), slot_hashes, system_program, vrf_program, seated]
pub fn tick_instruction(table: &Pubkey, bettors: &Pubkey, seated: &Pubkey, round: u64, deadline: i64) -> Instruction {
    let mut data = ix::TICK.to_le_bytes().to_vec();
    data.extend_from_slice(&round.to_le_bytes());
    data.extend_from_slice(&deadline.to_le_bytes());
    Instruction {
        program_id: crate::ID,
        accounts: vec![
            AccountMeta::new(*table, false),
            AccountMeta::new(*bettors, false),
            AccountMeta::new(HOUSE, false),
            AccountMeta::new(MAGIC_CONTEXT_ID, false),
            AccountMeta::new_readonly(MAGIC_PROGRAM_ID, false),
            AccountMeta::new_readonly(IDENTITY, false),
            AccountMeta::new(ORACLE_QUEUE, false),
            AccountMeta::new_readonly(SLOT_HASHES, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM, false),
            AccountMeta::new_readonly(VRF_PROGRAM, false),
            // Read only: a table nobody has sat at has no list yet, and the rollup refuses a
            // transaction that would write an account that does not exist.
            AccountMeta::new_readonly(*seated, false),
        ],
        data,
    }
}

/// Schedules `round`'s `Tick` to land on `deadline` (see [`at`]), under its one id, replacing
/// whatever it was to land on before, and writes its marker on the list.
#[allow(clippy::too_many_arguments)]
pub fn schedule_tick(
    b: &mut Bettors,
    house: &AccountInfo,
    magic_context: &AccountInfo,
    magic_program: &AccountInfo,
    table: &Pubkey,
    bettors: &Pubkey,
    seated: &Pubkey,
    round: u64,
    deadline: i64,
    now: i64,
) -> ProgramResult {
    let (interval, fires) = at(deadline - now);
    b.mark = task::schedule_marked(
        house, HOUSE_SEEDS, magic_context, magic_program,
        &tick_instruction(table, bettors, seated, round, deadline), tick_id(table, round), interval, fires,
    )?;
    Ok(())
}

/// Opens the table's next round, `BETTING_SECS` long from `now`, and schedules the task that runs
/// it. Returns the round.
#[allow(clippy::too_many_arguments)]
pub fn open(
    t: &mut Table,
    b: &mut Bettors,
    house: &AccountInfo,
    magic_context: &AccountInfo,
    magic_program: &AccountInfo,
    table: &Pubkey,
    bettors: &Pubkey,
    seated: &Pubkey,
    now: i64,
) -> Result<u64, ProgramError> {
    let round = t.open(b, now)?;
    schedule_tick(b, house, magic_context, magic_program, table, bettors, seated, round, t.deadline, now)?;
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
    crate::migrations::markers::grow_list(list, size, house, ephemeral_vault, magic_program, HOUSE_SEEDS)?;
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
/// table, then the house, the Magic context and the Magic program (so the callback can schedule
/// each spin's payout and the floor's publish of each watched spin), then every spin in the round,
/// then the bettors' list, where a late answer writes the marker of the round's task as it moves it.
pub fn callback_metas(table: &Pubkey, spins: &[[u8; 32]], bettors: &Pubkey) -> Vec<vrf::SerializableAccountMeta> {
    let writable = |pubkey| vrf::SerializableAccountMeta { pubkey, is_signer: false, is_writable: true };
    let mut metas = Vec::with_capacity(5 + spins.len());
    metas.push(writable(*table));
    metas.extend(observe::callback_metas(&HOUSE));
    metas.extend(spins.iter().map(|k| writable(Pubkey::new_from_array(*k))));
    metas.push(writable(*bettors));
    metas
}

// ── the round's payouts ────────────────────────────────────────────────────────────────────────

/// The task that pays `spin` once its ball has rolled: one per spin and round.
pub fn pay_id(spin: &Pubkey, round: u64) -> u64 {
    task::id(&[crate::ID.as_ref(), b"pay", spin.as_ref(), &round.to_le_bytes()])
}

/// The `PaySpin` a landed spin's task fires, paying `player_ledger` no sooner than `after`. Nobody
/// signs it: the spin holds its marker.
/// Accounts: [house (w), house_ledger (w), spin (w), player_ledger (w), vault_program,
///            analytics (w), magic_context (w), magic_program]
pub fn pay_instruction(spin: &Pubkey, player_ledger: &Pubkey, after: i64) -> Instruction {
    let mut data = ix::PAY_SPIN.to_le_bytes().to_vec();
    data.extend_from_slice(&after.to_le_bytes());
    Instruction {
        program_id: crate::ID,
        accounts: vec![
            AccountMeta::new(HOUSE, false),
            AccountMeta::new(HOUSE_LEDGER, false),
            AccountMeta::new(*spin, false),
            AccountMeta::new(*player_ledger, false),
            AccountMeta::new_readonly(VAULT_PROGRAM, false),
            AccountMeta::new(ANALYTICS, false),
            // For the referrer's credit the payout schedules on a referred spin.
            AccountMeta::new(MAGIC_CONTEXT_ID, false),
            AccountMeta::new_readonly(MAGIC_PROGRAM_ID, false),
        ],
        data,
    }
}

/// Schedules the task that pays `user`'s landed spin: one paying fire, `secs` from `now`, when the
/// ball has rolled its time (see [`at`]), and writes its marker on the spin. What it cannot pay
/// stays uncollected, for the player's own collect; it never fires again.
#[allow(clippy::too_many_arguments)]
pub fn schedule_pay(
    house: &AccountInfo,
    magic_context: &AccountInfo,
    magic_program: &AccountInfo,
    spin: &AccountInfo,
    user: &Pubkey,
    round: u64,
    secs: i64,
    now: i64,
) -> ProgramResult {
    let (interval, fires) = at(secs);
    let mark = task::schedule_marked(
        house, HOUSE_SEEDS, magic_context, magic_program,
        &pay_instruction(spin.address(), &vault::ledger(user), now + secs.max(0)), pay_id(spin.address(), round), interval, fires,
    )?;
    marker::write(spin, Spin::PAY_MARK, &mark)
}
