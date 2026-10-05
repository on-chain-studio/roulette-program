use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::{pda, receipt, vault, CoreError};
use roulette_engine::Wager;

use crate::state::Config;
use crate::utils::layout;

/// One bet as the wire carries it: the spot, by the engine's kind and numbers, and its stake.
#[derive(BorshDeserialize, BorshSerialize, Clone, Copy, PartialEq, Debug)]
pub struct PlaceBet {
    pub kind:   u8,
    pub a:      u8,
    pub b:      u8,
    pub amount: u64,
}

impl PlaceBet {
    pub fn wager(&self) -> Wager {
        Wager { kind: self.kind, a: self.a, b: self.b, amount: self.amount }
    }
}

/// Bets a whole layout on one spin: a receipt for its total stake, player → house. The settle
/// callback writes the layout onto the player's `["spin", user]` with the table's terms copied
/// beside it — so a spin carries a layout if and only if it is paid for, and a dropped settle
/// costs nothing and changes nothing.
///
/// Nothing is drawn here. The ball comes from the VRF seed that `RequestReveal` asks for next, so
/// a failed request cannot unwind a bet that is already settled.
/// Accounts: [wallet (signer, consents), user, config, house, receipt, ephemeral_vault,
///            magic_program, vault_program, house_ledger, magic_context]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct RequestBet {
    pub table_id: u64,
    pub bets:     Vec<PlaceBet>,
}

impl RequestBet {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process<'a>(
        &self,
        wallet: &AccountInfo,
        user: &AccountInfo,
        config_account: &AccountInfo,
        house: &AccountInfo,
        receipt_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        vault_program: &AccountInfo,
        house_ledger: &AccountInfo,
        magic_context: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;

        if !wallet.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        pda::validate(program_id, config_account, &[b"config"])?;
        let house_bump = pda::validate(program_id, house, &[b"house"])?;
        if *house_ledger.address() != vault::ledger(house.address()) {
            return Err(CoreError::InvalidPDA.into());
        }
        if *receipt_account.address() != receipt::address(program_id, wallet.address()) {
            return Err(CoreError::InvalidPDA.into());
        }

        let table = Config::item(config_account, self.table_id)?;
        let stake = layout::check(table, &self.bets)?;

        let movements = vec![receipt::Movement { mint: Pubkey::new_from_array(table.mint), amount: stake, from: 0, to: 1 }];

        // The table, the consenter and the layout ride the args so the callback can write them:
        // the vault is about to prove this key may act for the user. Laid out as `ResolveBet`
        // after the `human` the vault puts first.
        let mut args = Vec::with_capacity(8 + 32 + 4 + self.bets.len() * 11);
        args.extend_from_slice(&self.table_id.to_le_bytes());
        args.extend_from_slice(wallet.address().as_ref());
        self.bets.serialize(&mut args).map_err(|_| ProgramError::InvalidInstructionData)?;

        receipt::create(
            vault_program, house, house_ledger, wallet, receipt_account, ephemeral_vault,
            magic_program, magic_context,
            program_id,
            &[b"house", &[house_bump]],
            &[*user.address(), *house.address()],
            crate::RouletteInstruction::RESOLVE_BET,
            &args,
            &movements,
        )
    }
}
