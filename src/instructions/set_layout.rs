use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::referral::Referrer;
use casino_core::chain::*;
use casino_core::{pda, receipt, vault, CoreError};

use crate::error::GameError;
use crate::instructions::request_bet::PlaceBet;
use crate::instructions::resolve_bet::{place, Felt, Placer, Placing};
use crate::state::spin::{Spin, SpinStatus};
use crate::state::table::Table;
use crate::utils::layout;

/// "My layout for this round is `bets`": the player's whole layout, not a change to it. One
/// receipt moves the difference from what is down this round — player → house when the layout
/// stakes more, house → player when less, nothing when the same (its callback still runs) — and
/// its settle, `ResolveSetLayout`, writes the layout. An empty layout takes the bet off the round
/// whole, its stake back. `version` orders a player's layouts within a round: the settle refuses
/// one no newer than the spin's (`StaleLayout`), so a request settling late never overwrites a
/// later one, and the vault unwinds it, moving nothing.
///
/// Reads the spin (it may not exist) for what is down: this table's open round's bet, `Bought`;
/// anything else is nothing down — a collected spin starts a new bet — or, a bet still waiting for
/// an earlier round's ball, refused. Signed by the player's wallet or session key; a layout that
/// moves nothing from the player is the player's, or the key that placed the bet, to make.
/// Accounts: [wallet (signer, consents), user, config, house, receipt, ephemeral_vault,
///            magic_program, vault_program, house_ledger, magic_context, spin, table]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct SetLayout {
    pub table_id: u64,
    pub version:  u64,
    pub bets:     Vec<PlaceBet>,
    /// A referral code: read only while the player's spin is not linked yet. Optional, last.
    pub referrer: Referrer,
}

/// What `resolve_set_layout` is called back with after the `human` the vault puts first.
pub fn callback_args(table_id: u64, consenter: &Pubkey, version: u64, down: u64, bets: &[PlaceBet], referrer: &Referrer) -> Result<Vec<u8>, ProgramError> {
    let mut args = Vec::with_capacity(8 + 32 + 8 + 8 + 4 + bets.len() * 11 + 32);
    args.extend_from_slice(&table_id.to_le_bytes());
    args.extend_from_slice(consenter.as_ref());
    args.extend_from_slice(&version.to_le_bytes());
    args.extend_from_slice(&down.to_le_bytes());
    bets.serialize(&mut args).map_err(|_| ProgramError::InvalidInstructionData)?;
    args.extend_from_slice(referrer.bytes());
    Ok(args)
}

impl SetLayout {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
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
        spin_account: &AccountInfo,
        table_account: &AccountInfo,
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
        pda::validate(program_id, spin_account, &[b"spin", user.address().as_ref()])?;

        pda::validate(program_id, table_account, &[b"table", &Table::seeds(self.table_id)])?;
        // Priced by the round's terms, as its settle will be.
        let terms = crate::utils::round::bet_terms(config_account, table_account, self.table_id)?;
        let stake = if self.bets.is_empty() { 0 } else { layout::check(&terms, &layout::merge(&[], &self.bets)?)? };

        // What is down this round.
        let mut down = 0;
        if spin_account.data_len() > 0 {
            if !spin_account.owned_by(program_id) {
                return Err(ProgramError::IllegalOwner);
            }
            let head = Spin::head(spin_account)?;
            if head.user != user.address().to_bytes() {
                return Err(CoreError::Unauthorized.into());
            }
            if head.status == SpinStatus::Bought as u64 && Spin::is_observed(spin_account) {
                let s = Spin::load(spin_account)?;
                let open = s.table_id == self.table_id
                    && s.round != 0
                    && table_account.data_len() > 0
                    && Table::read(table_account)?.round == s.round as u64;
                if !open {
                    return Err(CoreError::AlreadyInitialized.into());
                }
                if self.version <= Spin::layout_version(spin_account)? as u64 {
                    return Err(GameError::StaleLayout.into());
                }
                let key = wallet.address().to_bytes();
                if stake <= s.stake && key != s.user && key != s.consenter {
                    return Err(CoreError::Unauthorized.into());
                }
                down = s.stake;
            } else if head.status != SpinStatus::Collected as u64 {
                return Err(CoreError::AlreadyInitialized.into());
            }
        }
        if stake == 0 && down == 0 {
            return Err(GameError::InvalidBet.into());
        }

        let mint = Pubkey::new_from_array(terms.mint);
        let movements: Vec<receipt::Movement> = match stake.cmp(&down) {
            core::cmp::Ordering::Greater => vec![receipt::Movement { mint, amount: stake - down, from: 0, to: 1 }],
            core::cmp::Ordering::Less => vec![receipt::Movement { mint, amount: down - stake, from: 1, to: 0 }],
            core::cmp::Ordering::Equal => vec![],
        };
        let args = callback_args(self.table_id, wallet.address(), self.version, down, &self.bets, &self.referrer)?;
        receipt::create(
            vault_program, house, house_ledger, wallet, receipt_account, ephemeral_vault,
            magic_program, magic_context,
            program_id,
            &[b"house", &[house_bump]],
            &[*user.address(), *house.address()],
            crate::RouletteInstruction::RESOLVE_SET_LAYOUT,
            &args,
            &movements,
        )
    }
}

/// The vault's settle callback for a `SetLayout`: the difference has moved, so the spin's layout
/// for the round is the one named — written whole, as `ResolveBet` writes a bet, merged per spot,
/// within the table's limits and 16 spots — and its version with it. Refused, so the vault
/// unwinds the settle and nothing moves, when the window has shut (`BettingClosed`), when the
/// layout is no newer than the spin's (`StaleLayout`), or when the spin's bet changed since the
/// request (`LayoutMoved`). An empty layout takes the bet off the round, as a full pull-back does.
/// Accounts: as `ResolveBet`'s — [receipt, vault_authority (signer), config, house, spin,
///            ephemeral_vault, magic_program, analytics, spin_permission, permission_program,
///            table, bettors, bettors_permission, magic_context, station?, seated? (w)]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ResolveSetLayout {
    pub human:     Pubkey,
    pub table_id:  u64,
    /// The key that signed the request; the vault proved it may act for `human` if the player paid.
    pub consenter: Pubkey,
    pub version:   u64,
    /// The stake the request saw down this round, which the receipt's difference is from.
    pub down:      u64,
    pub bets:      Vec<PlaceBet>,
    /// The referral code the layout named, if any: read only while the spin is not linked.
    pub referrer:  Referrer,
}

impl ResolveSetLayout {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process<'a>(
        &self,
        _receipt_account: &AccountInfo,
        vault_authority: &AccountInfo,
        config_account: &AccountInfo,
        house: &AccountInfo,
        spin_account: &AccountInfo,
        ephemeral_vault: &AccountInfo,
        magic_program: &AccountInfo,
        analytics_account: &AccountInfo,
        spin_permission: &AccountInfo,
        permission_program: &AccountInfo,
        table_account: &AccountInfo,
        bettors_account: &AccountInfo,
        bettors_permission: &AccountInfo,
        magic_context: &AccountInfo,
        rest: &[AccountInfo],
    ) -> ProgramResult {
        place(
            &Placer { human: self.human, table_id: self.table_id, consenter: self.consenter, referrer: self.referrer.0 },
            Placing::Set { bets: &self.bets, version: self.version, down: self.down },
            &Felt {
                vault_authority, config_account, house, spin_account, ephemeral_vault, magic_program, analytics_account,
                spin_permission, permission_program, table_account, bettors_account, bettors_permission, magic_context, rest,
            },
        )
    }
}
