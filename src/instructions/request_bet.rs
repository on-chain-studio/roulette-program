use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::referral::Referrer;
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

/// Places chips on one spin: a receipt for exactly those chips, player → house. The settle
/// callback writes them onto the player's `["spin", user]` with the table's terms copied beside
/// it — a new layout, or, while the round's betting is open and the spin already holds this
/// round's bet, added to that layout (placing a chip is the bet). The table's limits are judged
/// there, on the layout the chips make; a layout they break is refused and the vault unwinds the
/// settle. So a spin carries a layout if and only if it is paid for, and a dropped settle costs
/// nothing and changes nothing.
///
/// Nothing is drawn here. The ball comes from the VRF seed that `RequestReveal` asks for next, so
/// a failed request cannot unwind a bet that is already settled.
/// Accounts: [wallet (signer, consents), user, config, house, receipt, ephemeral_vault,
///            magic_program, vault_program, house_ledger, magic_context]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct RequestBet {
    pub table_id: u64,
    pub bets:     Vec<PlaceBet>,
    /// A referral code: read only while the player's spin is not linked yet. Optional, last.
    pub referrer: Referrer,
}

/// What `resolve_bet` is called back with after the `human` the vault puts first: the table, the
/// consenter and the layout, laid out as `ResolveBet`'s remaining fields. They ride the receipt
/// so the callback can write them — the vault is about to prove this key may act for the user.
pub fn callback_args(table_id: u64, consenter: &Pubkey, bets: &[PlaceBet], referrer: &Referrer) -> Result<Vec<u8>, ProgramError> {
    let mut args = Vec::with_capacity(8 + 32 + 4 + bets.len() * 11 + 32);
    args.extend_from_slice(&table_id.to_le_bytes());
    args.extend_from_slice(consenter.as_ref());
    bets.serialize(&mut args).map_err(|_| ProgramError::InvalidInstructionData)?;
    args.extend_from_slice(referrer.bytes());
    Ok(args)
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
        let stake = layout::chips(table, &self.bets)?;

        let movements = vec![receipt::Movement { mint: Pubkey::new_from_array(table.mint), amount: stake, from: 0, to: 1 }];

        let args = callback_args(self.table_id, wallet.address(), &self.bets, &self.referrer)?;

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
