use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::referral::Referrer;

use crate::constants::CONFIG;
use crate::state::Config;
use crate::utils::layout::{self, PlaceBet};
use casino_core::request::{self, Request};
use casino_core::guard;

/// Places chips on the player's spin: a receipt for exactly those chips, player → house. Its
/// settle, `ResolveBet`, writes them onto `["spin", user]` — a new layout, or, while the round's
/// betting is open and the spin already holds this round's bet, added to that layout. The table's
/// limits are judged there, on the layout the chips make; a layout they break is refused and the
/// vault unwinds the settle. So a spin carries a layout if and only if it is paid for.
/// Accounts: [wallet (signer, consents), user, config, house, receipt, ephemeral_vault,
///            magic_program, vault_program, house_ledger, magic_context]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct RequestBet {
    pub table_id: u64,
    pub bets:     Vec<PlaceBet>,
    /// A referral code: read only while the player's spin is not linked yet. Optional, last.
    pub referrer: Referrer,
}

/// What `ResolveBet` is called back with after the `human` the vault puts first, laid out as its
/// remaining fields. They ride the receipt so the settle can write them.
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
    pub fn process(&self, request: &Request, config_account: &AccountInfo) -> ProgramResult {
        request.check::<crate::Roulette>()?;
        guard::require(config_account, &CONFIG)?;

        let table = Config::item(config_account, self.table_id)?;
        let stake = layout::chips(table, &self.bets)?;

        let args = callback_args(self.table_id, request.wallet.address(), &self.bets, &self.referrer)?;
        request.open::<crate::Roulette>(crate::RouletteInstruction::RESOLVE_BET, &args, &[request::to_house(&table.mint, stake)])
    }
}
