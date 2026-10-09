//! A table's round: opened by its first bet, closed by its own task at the deadline, landed by one
//! VRF callback for every spin in it. What every step names is here, so the task the first bet
//! schedules, the request the task makes and the callback the oracle sends agree on one list.

use casino_core::chain::*;
use casino_core::ids::VRF_PROGRAM;
use casino_core::magicblock::{MAGIC_CONTEXT_ID, MAGIC_PROGRAM_ID};
use casino_core::{observe, task, vrf};

use crate::constants::{HOUSE, IDENTITY, ORACLE_QUEUE, SLOT_HASHES, TICK_ITERATIONS, TICK_MS};
use crate::RouletteInstruction as ix;

/// The task a round runs under: one per table and round, so a later round's never replaces it.
pub fn tick_id(table: &Pubkey, round: u64) -> u64 {
    task::id(&[crate::ID.as_ref(), b"tick", table.as_ref(), &round.to_le_bytes()])
}

/// The `Tick` the round's task fires, on the accounts it is scheduled with. Every key is fixed:
/// the table's own, and the program's and the rollup's constants.
/// Accounts: [table (w), bettors, house (w), magic_context (w), magic_program, identity,
///            oracle_queue (w), slot_hashes, system_program, vrf_program]
pub fn tick_instruction(table: &Pubkey, bettors: &Pubkey, round: u64) -> Instruction {
    let mut data = ix::TICK.to_le_bytes().to_vec();
    data.extend_from_slice(&round.to_le_bytes());
    Instruction {
        program_id: crate::ID,
        accounts: vec![
            AccountMeta::new(*table, false),
            AccountMeta::new_readonly(*bettors, false),
            AccountMeta::new(HOUSE, false),
            AccountMeta::new(MAGIC_CONTEXT_ID, false),
            AccountMeta::new_readonly(MAGIC_PROGRAM_ID, false),
            AccountMeta::new_readonly(IDENTITY, false),
            AccountMeta::new(ORACLE_QUEUE, false),
            AccountMeta::new_readonly(SLOT_HASHES, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM, false),
            AccountMeta::new_readonly(VRF_PROGRAM, false),
        ],
        data,
    }
}

/// Schedules the round's task. Its first fire comes at once and finds the window open; the fire
/// after the deadline closes it.
pub fn schedule_tick(
    house: &AccountInfo,
    house_seeds: &[&[u8]],
    magic_context: &AccountInfo,
    magic_program: &AccountInfo,
    table: &Pubkey,
    bettors: &Pubkey,
    round: u64,
) -> ProgramResult {
    task::schedule(
        house, house_seeds, magic_context, magic_program,
        &tick_instruction(table, bettors, round), tick_id(table, round), TICK_MS, TICK_ITERATIONS,
    )
}

/// The accounts the round's VRF callback is called with, after the identity that signs it: the
/// table, then the house, the Magic context and the Magic program (so the callback can schedule
/// the floor's publish of each watched spin), then every spin in the round.
pub fn callback_metas(table: &Pubkey, spins: &[[u8; 32]]) -> Vec<vrf::SerializableAccountMeta> {
    let mut metas = Vec::with_capacity(4 + spins.len());
    metas.push(vrf::SerializableAccountMeta { pubkey: *table, is_signer: false, is_writable: true });
    metas.extend(observe::callback_metas(&HOUSE));
    metas.extend(spins.iter().map(|k| vrf::SerializableAccountMeta { pubkey: Pubkey::new_from_array(*k), is_signer: false, is_writable: true }));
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
