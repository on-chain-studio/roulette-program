//! A table's round: opened when the wheel starts (the first player to sit down, or a bet at a
//! still wheel) and then by the last round's own task while anyone is seated, closed by its task at
//! the deadline, landed by one VRF callback for every spin in it. What every step names is here, so
//! the task, the request the task makes and the callback the oracle sends agree on one list.

use casino_core::chain::*;
use casino_core::ids::VRF_PROGRAM;
use casino_core::magicblock::{MAGIC_CONTEXT_ID, MAGIC_PROGRAM_ID};
use casino_core::magicblock::{create_ephemeral_account, resize_ephemeral_account};
use casino_core::{observe, pda, permission, task, vrf, CoreError};

use crate::constants::{EXECUTOR, HOUSE, IDENTITY, ORACLE_QUEUE, PRIVATE_CASINO, SLOT_HASHES, SYSTEM_PROGRAM};
use crate::state::config::{Config, TableConfig};
use crate::state::table::{Bettors, Phase, RoundTerms, Seated, Table};
use crate::RouletteInstruction as ix;

/// `["seated", id]`.
pub fn seated_key(table_id: u64) -> Pubkey {
    Pubkey::find_program_address(&[b"seated", &Table::seeds(table_id)], &crate::ID).0
}

/// The task a round runs under: one per table and round, so a later round's never replaces it. It
/// lands on the betting's close, then — scheduled again under the same id from that fire — on the
/// result's end.
pub fn tick_id(table: &Pubkey, round: u64) -> u64 {
    task::id(&[crate::ID.as_ref(), b"tick", table.as_ref(), &round.to_le_bytes()])
}

/// A task's interval and fires for one fire landing `secs` from now. The scheduler fires a new
/// task once at once, ignoring its interval, then every interval: so a deadline still ahead is two
/// fires `secs` apart — the first, at once, finds the deadline ahead and does nothing (it only
/// arms); the second lands on the deadline. One already due is a single fire, at once. Never a
/// repeating clock: nothing fires but at a deadline.
pub fn at(secs: i64) -> (u64, u64) {
    if secs <= 0 { (1, 1) } else { (secs as u64 * 1_000, 2) }
}

/// Whether a task scheduled to land `secs` from now has an at-once fire still to come (1) or not
/// (0), as a timer's `arming` notes it.
pub fn arms(secs: i64) -> u32 {
    (secs > 0) as u32
}

/// The `Tick` the round's task fires, on the accounts it is scheduled with, naming the deadline it
/// lands on, and signed by the house's crank executor — which the scheduler signs as, so the fire
/// is known for the task's own. Every key is fixed: the table's own, and the program's and the
/// rollup's constants.
/// Accounts: [table (w), bettors (w), house (w), magic_context (w), magic_program, identity,
///            oracle_queue (w), slot_hashes, system_program, vrf_program, seated, executor (s)]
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
            AccountMeta::new_readonly(EXECUTOR, true),
        ],
        data,
    }
}

/// Schedules `round`'s `Tick` to land on `deadline` (see [`at`]), under its one id, replacing
/// whatever it was to land on before: the betting's close, then the result's end, which opens the
/// next round or stops the wheel. The caller notes the arming fire (`Bettors::arming`).
#[allow(clippy::too_many_arguments)]
pub fn schedule_tick(
    house: &AccountInfo,
    house_seeds: &[&[u8]],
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
    task::schedule(
        house, house_seeds, magic_context, magic_program,
        &tick_instruction(table, bettors, seated, round, deadline), tick_id(table, round), interval, fires,
    )
}

/// `["bettors", id]`.
pub fn bettors_key(table_id: u64) -> Pubkey {
    Pubkey::find_program_address(&[b"bettors", &Table::seeds(table_id)], &crate::ID).0
}

/// A table's accounts, made the first time the table is played and kept: the table (public), its
/// bettors' list and, when `seated` is given, its seated list (both private from birth). The house
/// sponsors them all, as it does the spins. Returns nothing it made; the accounts hold them.
#[allow(clippy::too_many_arguments)]
pub fn make_wheel(
    program_id: &Pubkey,
    table_id: u64,
    table: &AccountInfo,
    bettors: &AccountInfo,
    bettors_permission: &AccountInfo,
    seated: Option<(&AccountInfo, &AccountInfo)>,
    house: &AccountInfo,
    house_seeds: &[&[u8]],
    ephemeral_vault: &AccountInfo,
    magic_program: &AccountInfo,
    permission_program: &AccountInfo,
) -> ProgramResult {
    let id = Table::seeds(table_id);
    let table_bump = pda::validate(program_id, table, &[b"table", &id])?;
    let bettors_bump = pda::validate(program_id, bettors, &[b"bettors", &id])?;
    if *bettors_permission.address() != permission::address(bettors.address()) {
        return Err(CoreError::InvalidPDA.into());
    }
    if table.data_len() == 0 {
        create_ephemeral_account(house, table, ephemeral_vault, magic_program, Table::WITH_TERMS as u32, &[house_seeds, &[b"table", &id, &[table_bump]]])?;
        table.try_borrow_mut_data()?[..Table::SIZE].copy_from_slice(bytemuck::bytes_of(&Table::new(table_id)));
    } else if table.data_len() < Table::WITH_TERMS {
        // A table from before the round's terms were kept on it: grown in place, the house
        // sponsoring the difference. The room after it reads as no round's terms yet.
        resize_ephemeral_account(house, table, ephemeral_vault, magic_program, Table::WITH_TERMS as u32, &[house_seeds])?;
        table.try_borrow_mut_data()?[Table::SIZE..].fill(0);
    }
    let bettors_seeds: &[&[u8]] = &[b"bettors", &id, &[bettors_bump]];
    if bettors.data_len() == 0 {
        create_ephemeral_account(house, bettors, ephemeral_vault, magic_program, Bettors::SIZE as u32, &[house_seeds, bettors_seeds])?;
        bettors.try_borrow_mut_data()?[..Bettors::SIZE].copy_from_slice(bytemuck::bytes_of(&Bettors::new(table_id)));
    }
    if bettors_permission.data_len() == 0 {
        permission::create_ephemeral(
            permission_program, bettors, bettors_seeds, bettors_permission,
            house, house_seeds, ephemeral_vault, magic_program, crate::instructions::resolve_bet::bettors_members(),
            casino_core::magicblock::MEMBER_READ,
        )?;
    }
    let Some((seated, seated_permission)) = seated else { return Ok(()) };
    let seated_bump = pda::validate(program_id, seated, &[b"seated", &id])?;
    if *seated_permission.address() != permission::address(seated.address()) {
        return Err(CoreError::InvalidPDA.into());
    }
    let seated_seeds: &[&[u8]] = &[b"seated", &id, &[seated_bump]];
    if seated.data_len() == 0 {
        create_ephemeral_account(house, seated, ephemeral_vault, magic_program, Seated::SIZE as u32, &[house_seeds, seated_seeds])?;
        seated.try_borrow_mut_data()?[..Seated::SIZE].copy_from_slice(bytemuck::bytes_of(&Seated::new(table_id)));
    }
    // Made with its members, or brought up to them: a list made before the floor seated players
    // names the program alone, and the next player to sit down adds the rest.
    permission::upgrade_ephemeral(
        program_id, permission_program, seated, seated_seeds, seated_permission,
        house, house_seeds, ephemeral_vault, magic_program, seated_members(), casino_core::magicblock::MEMBER_READ,
    )
}

/// Who the seated list's permission names besides the program. The rollup takes a transaction
/// over a private account only from a top-level program its permission names, and two others
/// write the list: the vault, over whose settle a bet refreshes its player, and the casino floor,
/// whose `SeatPlayer` and `UnseatPlayer` seat and unseat them — the bettors' list names the same.
/// No player is named: who sits where stays hidden from everyone at the wheel.
pub fn seated_members() -> Vec<Pubkey> {
    permission::ephemeral_members(&[PRIVATE_CASINO])
}

/// The task that pays `spin` once its ball has rolled: one per spin and round.
pub fn pay_id(spin: &Pubkey, round: u64) -> u64 {
    task::id(&[crate::ID.as_ref(), b"pay", spin.as_ref(), &round.to_le_bytes()])
}

/// The keys every payout of a round names: the house's ledger and the analytics, searched for once
/// per ball rather than once per spin.
pub struct Payer {
    pub house_ledger: Pubkey,
    pub analytics: Pubkey,
}

impl Payer {
    pub fn new() -> Self {
        Self {
            house_ledger: casino_core::vault::ledger(&HOUSE),
            analytics: Pubkey::find_program_address(&[b"analytics"], &crate::ID).0,
        }
    }

    /// The `PaySpin` a landed spin's task fires, paying `player_ledger`, signed by the house's
    /// crank executor so the fire is known for the task's own.
    /// Accounts: [house (w), house_ledger (w), spin (w), player_ledger (w), table, vault_program,
    ///            analytics (w), executor (s), magic_context (w), magic_program]
    pub fn instruction(&self, spin: &Pubkey, player_ledger: &Pubkey, table: &Pubkey) -> Instruction {
        Instruction {
            program_id: crate::ID,
            accounts: vec![
                AccountMeta::new(HOUSE, false),
                AccountMeta::new(self.house_ledger, false),
                AccountMeta::new(*spin, false),
                AccountMeta::new(*player_ledger, false),
                AccountMeta::new_readonly(*table, false),
                AccountMeta::new_readonly(casino_core::ids::VAULT_PROGRAM, false),
                AccountMeta::new(self.analytics, false),
                AccountMeta::new_readonly(EXECUTOR, true),
                // For the referrer's credit the payout schedules on a referred spin.
                AccountMeta::new(MAGIC_CONTEXT_ID, false),
                AccountMeta::new_readonly(MAGIC_PROGRAM_ID, false),
            ],
            data: ix::PAY_SPIN.to_le_bytes().to_vec(),
        }
    }

    /// Schedules the task that pays a landed spin: one paying fire, `secs` from now, when the ball
    /// has rolled its time (see [`at`]). What it cannot pay stays uncollected; it never fires again.
    #[allow(clippy::too_many_arguments)]
    pub fn schedule(
        &self,
        house: &AccountInfo,
        house_seeds: &[&[u8]],
        magic_context: &AccountInfo,
        magic_program: &AccountInfo,
        spin: &Pubkey,
        user: &Pubkey,
        table: &Pubkey,
        round: u64,
        secs: i64,
    ) -> ProgramResult {
        let pay = self.instruction(spin, &casino_core::vault::ledger(user), table);
        let (interval, fires) = at(secs);
        task::schedule(house, house_seeds, magic_context, magic_program, &pay, pay_id(spin, round), interval, fires)
    }
}

/// The accounts the round's VRF callback is called with, after the identity that signs it: the
/// table, then the house, the Magic context and the Magic program (so the callback can schedule
/// the floor's publish of each watched spin), then every spin in the round, then the bettors'
/// list, whose `arming` a late answer notes when it moves the round's task.
pub fn callback_metas(table: &Pubkey, spins: &[[u8; 32]], bettors: &Pubkey) -> Vec<vrf::SerializableAccountMeta> {
    let mut metas = Vec::with_capacity(5 + spins.len());
    metas.push(vrf::SerializableAccountMeta { pubkey: *table, is_signer: false, is_writable: true });
    metas.extend(observe::callback_metas(&HOUSE));
    metas.extend(spins.iter().map(|k| vrf::SerializableAccountMeta { pubkey: Pubkey::new_from_array(*k), is_signer: false, is_writable: true }));
    metas.push(vrf::SerializableAccountMeta { pubkey: *bettors, is_signer: false, is_writable: true });
    metas
}

/// The input a round's request is made with: the table's address with the round folded in, so no
/// two rounds ask with the same one. Asking again for the same round asks with the same input.
pub fn caller_seed(table: &Pubkey, round: u64) -> [u8; 32] {
    let mut seed = table.to_bytes();
    for (i, b) in round.to_le_bytes().iter().enumerate() {
        seed[i] ^= b;
    }
    seed
}

/// The terms a bet placed now is priced by: the copy the round open took at its first bet, or the
/// shelf's, for a bet that opens the round or is its first — which `round_terms` then copies.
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
/// after it. The table must have room for them (`make_wheel` sees to it).
pub fn round_terms(config: &AccountInfo, table: &AccountInfo, table_id: u64, round: u64) -> Result<TableConfig, ProgramError> {
    if let Some(kept) = Table::round_terms(table)?.filter(|kept| kept.round == round) {
        return Ok(kept.terms);
    }
    let terms = *Config::item(config, table_id)?;
    Table::write_round_terms(table, &RoundTerms { round, terms })?;
    Ok(terms)
}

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
