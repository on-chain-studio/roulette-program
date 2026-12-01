//! Temporary: what a program sees of an account inside the rollup, and a crank whose fire
//! cannot succeed. Gone once the answers are in.

use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{crank, Casino};

use crate::constants::HOUSE_SEEDS;
use crate::Roulette;

fn probe_seed(id: u64) -> [u8; 32] {
    crank::seed(&[crate::ID.as_ref(), b"probe", &id.to_le_bytes()])
}

/// One temporary instruction, by `mode`.
/// 0: returns, for each account it is handed, its owner, its data's length and its first 40
///    bytes.
/// 1: makes the house's crank for `id`, due in `delay_slots`, holding one instruction to this
///    program: the number `data`, naming `ghost` writable unless it is all zeros. Admin only.
/// 2: closes the house's crank for `id`. Admin only.
/// Accounts for 1 and 2: [admin (signer), house (w), crank (w), ephemeral_vault (w),
///                        magic_program, hydra]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct Probe {
    pub mode:        u8,
    pub id:          u64,
    pub delay_slots: u64,
    pub ghost:       [u8; 32],
    pub data:        u64,
}

impl Probe {
    pub fn process(&self, rest: &[AccountInfo]) -> ProgramResult {
        if self.mode == 0 {
            let mut out = [0u8; 76 * 4];
            for (slot, account) in out.chunks_exact_mut(76).zip(rest) {
                slot[..32].copy_from_slice(account.owner().as_ref());
                slot[32..36].copy_from_slice(&(account.data_len() as u32).to_le_bytes());
                let data = account.try_borrow_data()?;
                let n = data.len().min(40);
                slot[36..36 + n].copy_from_slice(&data[..n]);
            }
            set_return_data(&out);
            return Ok(());
        }
        let [admin, house, crank_account, ephemeral_vault, magic_program, ..] = rest else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        Roulette::require_admin(admin)?;
        if self.mode == 2 {
            return crank::cancel(house, HOUSE_SEEDS, crank_account, ephemeral_vault, magic_program);
        }
        let accounts = if self.ghost == [0; 32] { vec![] } else { vec![AccountMeta::new(Pubkey::new_from_array(self.ghost), false)] };
        let inner = Instruction { program_id: crate::ID, accounts, data: self.data.to_le_bytes().to_vec() };
        crank::schedule(
            house, HOUSE_SEEDS, crank_account, ephemeral_vault, magic_program, &inner, probe_seed(self.id),
            crank::slot()? + self.delay_slots,
        )
    }
}
