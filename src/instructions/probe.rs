//! A probe of Hydra cranks made by the program itself, on the rollup: temporary, and gone with
//! the release that moves the round's task onto them. It touches the house only as the sponsor of
//! a crank's rent, and its own `["probe"]` account; no table, spin or ledger is named.

use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::{close_ephemeral_account, create_ephemeral_account, EPHEMERAL_VAULT_ID, MAGIC_PROGRAM_ID};
use casino_core::{crank, pda, Casino};

use crate::constants::{HOUSE, HOUSE_SEEDS};
use crate::utils::accounts::require;
use crate::Roulette;
use crate::RouletteInstruction as ix;

/// What a fire leaves behind: how many landed, and the slot and id of the last.
pub const PROBE_SIZE: usize = 24;

/// A fire that only counts.
pub const COUNT: u8 = 0;
/// A fire that also closes its own crank.
pub const CLOSE: u8 = 1;
/// A fire that closes its own crank and makes the next under the same seed, as a round's clock
/// arms itself again.
pub const REARM: u8 = 2;

fn probe_seed(id: u64) -> [u8; 32] {
    crank::seed(&[crate::ID.as_ref(), b"probe", &id.to_le_bytes()])
}

fn probe_key() -> Pubkey {
    Pubkey::find_program_address(&[b"probe"], &crate::ID).0
}

/// The `ProbeFire` a crank holds. The crank is named, writable, only by a fire that closes it:
/// Hydra's trigger names it writable, and a fire must name it the same way or not at all.
fn fire_instruction(id: u64, mode: u8, next_delay: u64) -> Instruction {
    let mut data = ix::PROBE_FIRE.to_le_bytes().to_vec();
    data.extend_from_slice(&id.to_le_bytes());
    data.push(mode);
    data.extend_from_slice(&next_delay.to_le_bytes());
    let mut accounts = vec![AccountMeta::new(probe_key(), false), AccountMeta::new_readonly(crank::INSTRUCTIONS, false)];
    if mode != COUNT {
        accounts.extend([
            AccountMeta::new(HOUSE, false),
            AccountMeta::new(crank::address(&HOUSE, &probe_seed(id)), false),
            AccountMeta::new(EPHEMERAL_VAULT_ID, false),
            AccountMeta::new_readonly(MAGIC_PROGRAM_ID, false),
            AccountMeta::new_readonly(crank::HYDRA, false),
        ]);
    }
    Instruction { program_id: crate::ID, accounts, data }
}

/// Makes the house's crank for `id`: `fires` fires from `delay_slots` on, `interval_slots` apart.
/// The fire it holds is `fire_id`'s — the crank's own, unless the probe is of a crank holding
/// another's fire. Admin only.
/// Accounts: [admin (signer), house (w), probe (w), crank (w), ephemeral_vault (w), magic_program,
///            hydra_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ProbeSchedule {
    pub id:             u64,
    pub fire_id:        u64,
    pub delay_slots:    u64,
    pub interval_slots: u64,
    pub fires:          u64,
    pub mode:           u8,
    pub next_delay:     u64,
}

impl ProbeSchedule {
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &self,
        admin: &AccountInfo,
        house: &AccountInfo,
        probe: &AccountInfo,
        crank_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
    ) -> ProgramResult {
        Roulette::require_admin(admin)?;
        require(house, &HOUSE)?;
        let bump = pda::validate(&crate::ID, probe, &[b"probe"])?;
        if probe.data_len() == 0 {
            create_ephemeral_account(house, probe, ephemeral_vault, magic_program, PROBE_SIZE as u32, &[HOUSE_SEEDS, &[b"probe", &[bump]]])?;
        }
        crank::create(
            house, HOUSE_SEEDS, crank_account, ephemeral_vault, magic_program,
            &fire_instruction(self.fire_id, self.mode, self.next_delay), probe_seed(self.id),
            crank::slot()? + self.delay_slots, self.interval_slots, self.fires,
        )
    }
}

/// A probe crank's fire: refused unless it is the fire of the house's crank for `id`.
/// Accounts: [probe (w), instructions] and, for a fire that closes its crank,
///           [house (w), crank (w), ephemeral_vault (w), magic_program, hydra_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ProbeFire {
    pub id:         u64,
    pub mode:       u8,
    pub next_delay: u64,
}

impl ProbeFire {
    pub fn process(&self, probe: &AccountInfo, instructions: &AccountInfo, rest: &[AccountInfo]) -> ProgramResult {
        pda::validate(&crate::ID, probe, &[b"probe"])?;
        let seed = probe_seed(self.id);
        crank::require_fire(instructions, &HOUSE, &seed)?;
        let slot = crank::slot()?;
        {
            let mut data = probe.try_borrow_mut_data()?;
            let fires = u64::from_le_bytes(data[..8].try_into().unwrap()) + 1;
            data[..8].copy_from_slice(&fires.to_le_bytes());
            data[8..16].copy_from_slice(&slot.to_le_bytes());
            data[16..24].copy_from_slice(&self.id.to_le_bytes());
        }
        if self.mode == COUNT {
            return Ok(());
        }
        let [house, crank_account, ephemeral_vault, magic_program, ..] = rest else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require(house, &HOUSE)?;
        require(crank_account, &crank::address(&HOUSE, &seed))?;
        crank::cancel(house, HOUSE_SEEDS, crank_account, ephemeral_vault, magic_program)?;
        if self.mode != REARM {
            return Ok(());
        }
        crank::create(
            house, HOUSE_SEEDS, crank_account, ephemeral_vault, magic_program,
            &fire_instruction(self.id, CLOSE, 0), seed, slot + self.next_delay, 1, 1,
        )
    }
}

/// Closes the house's crank for `id`, and the probe's account with `drop_probe`. Admin only.
/// Accounts: [admin (signer), house (w), probe (w), crank (w), ephemeral_vault (w), magic_program,
///            hydra_program]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ProbeClose {
    pub id:         u64,
    pub drop_probe: bool,
}

impl ProbeClose {
    pub fn process(
        &self,
        admin: &AccountInfo,
        house: &AccountInfo,
        probe: &AccountInfo,
        crank_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
    ) -> ProgramResult {
        Roulette::require_admin(admin)?;
        require(house, &HOUSE)?;
        require(crank_account, &crank::address(&HOUSE, &probe_seed(self.id)))?;
        if crank_account.data_len() != 0 {
            crank::cancel(house, HOUSE_SEEDS, crank_account, ephemeral_vault, magic_program)?;
        }
        if !self.drop_probe || probe.data_len() == 0 {
            return Ok(());
        }
        pda::validate(&crate::ID, probe, &[b"probe"])?;
        close_ephemeral_account(magic_program, house, probe, ephemeral_vault, &[HOUSE_SEEDS])
    }
}
