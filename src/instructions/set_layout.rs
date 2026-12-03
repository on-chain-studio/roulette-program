use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::referral::Referrer;
use casino_core::{pda, CoreError};

use crate::constants::{CONFIG, HOUSE_SEEDS};
use crate::error::GameError;
use crate::instructions::resolve_bet::{place, Felt, Placer, Placing};
use crate::state::spin::{Spin, SpinStatus};
use crate::state::table::Table;
use crate::utils::layout::{self, PlaceBet};
use casino_core::request::{self, Request};
use casino_core::guard;
use crate::utils::round;

/// "My layout for this round is `bets`": the player's whole layout, not a change to it. One
/// receipt moves the difference from what is down this round — player → house when the layout
/// stakes more, house → player when less, nothing when the same (its callback still runs) — and
/// its settle, `ResolveSetLayout`, writes the layout. An empty layout takes the bet off the round
/// whole, its stake back. `version` orders a player's layouts within a round: the settle refuses
/// one no newer than the spin's (`StaleLayout`), so a request settling late never overwrites a
/// later one, and the vault unwinds it, moving nothing.
///
/// Reads the spin (it may not exist; one of an earlier version is brought to today's first) for what is down: this table's open round's bet. A collected
/// spin, or none, is nothing down; a bet still waiting for another round's ball is refused. Signed
/// by the player's wallet or a session key. A layout that takes from the player has the vault
/// prove the signer may act for them; one that moves nothing from the player has no such proof,
/// so the signer is checked here against the wallet's session store.
/// Accounts: [wallet (signer, consents), user, config, house, receipt, ephemeral_vault,
///            magic_program, vault_program, house_ledger, magic_context, spin, table,
///            session_store]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct SetLayout {
    pub table_id: u64,
    pub version:  u64,
    pub bets:     Vec<PlaceBet>,
    /// A referral code: read only while the player's spin is not linked yet. Optional, last.
    pub referrer: Referrer,
}

/// What `ResolveSetLayout` is called back with after the `human` the vault puts first.
pub fn callback_args(table_id: u64, version: u64, down: u64, consenter: &Pubkey, bets: &[PlaceBet], referrer: &Referrer) -> Result<Vec<u8>, ProgramError> {
    let mut args = Vec::with_capacity(8 + 8 + 8 + 32 + 4 + bets.len() * 11 + 32);
    args.extend_from_slice(&table_id.to_le_bytes());
    args.extend_from_slice(&version.to_le_bytes());
    args.extend_from_slice(&down.to_le_bytes());
    args.extend_from_slice(consenter.as_ref());
    bets.serialize(&mut args).map_err(|_| ProgramError::InvalidInstructionData)?;
    args.extend_from_slice(referrer.bytes());
    Ok(args)
}

impl SetLayout {
    #[inline(always)]
    pub fn process(
        &self,
        request: &Request,
        config_account: &AccountInfo,
        spin_account: &AccountInfo,
        table_account: &AccountInfo,
        session_store: &AccountInfo,
    ) -> ProgramResult {
        let program_id = &crate::ID;
        let user = request.user.address();
        request.check::<crate::Roulette>()?;
        guard::require(config_account, &CONFIG)?;
        pda::validate(program_id, spin_account, &[b"spin", user.as_ref()])?;
        pda::validate(program_id, table_account, &[b"table", &Table::seeds(self.table_id)])?;

        // Priced by the round's terms, as its settle will be.
        let terms = round::bet_terms(config_account, table_account, self.table_id)?;
        let stake = if self.bets.is_empty() { 0 } else { layout::check(&terms, &layout::merge(&[], &self.bets)?)? };

        let mut down = 0;
        crate::migrations::markers::migrate_spin(spin_account, request.house, request.ephemeral_vault, request.magic_program, HOUSE_SEEDS)?;
        if spin_account.data_len() > 0 {
            let s = Spin::load(spin_account)?;
            if s.user != user.to_bytes() {
                return Err(CoreError::Unauthorized.into());
            }
            if s.status == SpinStatus::Bought as u64 {
                let open = s.table_id == self.table_id
                    && table_account.data_len() > 0
                    && Table::read(table_account)?.round == s.round as u64;
                if !open {
                    return Err(CoreError::AlreadyInitialized.into());
                }
                if self.version <= Spin::layout_version(spin_account)? as u64 {
                    return Err(GameError::StaleLayout.into());
                }
                // Less on the felt, or the same rearranged, moves nothing from the player, so the
                // vault proves no consent: the signer must be one who may act for the wallet. The
                // settle writes the key that passes onto the spin, with the layout.
                if stake <= s.stake {
                    let mut written = s.consenter;
                    guard::acts_for::<crate::Roulette>(request.wallet, &s.user, &mut written, Some(session_store))?;
                }
                down = s.stake;
            } else if s.status != SpinStatus::Collected as u64 {
                return Err(CoreError::AlreadyInitialized.into());
            }
        }
        if stake == 0 && down == 0 {
            return Err(GameError::InvalidBet.into());
        }

        let movements = match stake.cmp(&down) {
            core::cmp::Ordering::Greater => vec![request::to_house(&terms.mint, stake - down)],
            core::cmp::Ordering::Less => vec![request::to_player(&terms.mint, down - stake)],
            core::cmp::Ordering::Equal => vec![],
        };
        let args = callback_args(self.table_id, self.version, down, request.wallet.address(), &self.bets, &self.referrer)?;
        request.open::<crate::Roulette>(crate::RouletteInstruction::RESOLVE_SET_LAYOUT, &args, &movements)
    }
}

/// The vault's settle callback for a `SetLayout`: the difference has moved, so the spin's layout
/// for the round is the one named — written whole, merged per spot, within the table's limits and
/// 16 spots — and its version with it. Refused, so the vault unwinds the settle and nothing moves,
/// when the window has shut (`BettingClosed`), when the layout is no newer than the spin's
/// (`StaleLayout`), or when the spin's bet changed since the request (`LayoutMoved`). An empty
/// layout takes the bet off the round.
/// Accounts: [`Felt`]'s.
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ResolveSetLayout {
    pub human:     Pubkey,
    pub table_id:  u64,
    pub version:   u64,
    /// The stake the request saw down this round, which the receipt's difference is from.
    pub down:      u64,
    /// The key that signed the request: proved by the vault where the layout takes more from
    /// the player, by the request where it does not.
    pub consenter: Pubkey,
    pub bets:      Vec<PlaceBet>,
    /// The referral code the layout named, if any: read only while the spin is not linked.
    pub referrer:  Referrer,
}

impl ResolveSetLayout {
    #[inline(always)]
    pub fn process(&self, felt: &Felt) -> ProgramResult {
        place(
            &Placer { human: self.human, table_id: self.table_id, consenter: self.consenter, referrer: self.referrer.0 },
            Placing::Set { bets: &self.bets, version: self.version, down: self.down },
            felt,
        )
    }
}
