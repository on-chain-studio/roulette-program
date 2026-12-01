use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::crank::Maker;
use casino_core::magicblock::{create_ephemeral_account, MEMBER_READ};
use casino_core::observe::{self, Observable};
use casino_core::referral::{self, Referral, Referrer};
use casino_core::{pda, permission, CoreError};

use crate::constants::{spin_members, ANALYTICS, CONFIG, HOUSE, HOUSE_SEEDS, SPIN_SECS};
use crate::error::GameError;
use crate::state::analytics::Analytics;
use crate::state::config::TableConfig;
use crate::state::spin::{self, Spin, SpinStatus, NO_NUMBER};
use crate::state::table::{Bettors, Phase, Seated, Table};
use crate::state::Config;
use crate::utils::accounts::{require, require_magic_context};
use crate::utils::layout::{self, PlaceBet};
use crate::utils::{receipt, round};

/// The vault's settle callback for a `RequestBet`: the chips are paid for, so they are on the
/// player's spin, in the table's round, waiting for the table's ball ([`place`]).
/// Accounts: [`Felt`]'s.
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ResolveBet {
    pub human:     Pubkey,
    pub table_id:  u64,
    /// The key that consented to the receipt. The vault checked it against the user's session
    /// store before settling, which is the only authorisation this program could not do itself.
    pub consenter: Pubkey,
    pub bets:      Vec<PlaceBet>,
    /// The referral code the bet named, if any: read only while the spin is not linked.
    pub referrer:  Referrer,
}

impl ResolveBet {
    #[inline(always)]
    pub fn process(&self, felt: &Felt) -> ProgramResult {
        place(
            &Placer { human: self.human, table_id: self.table_id, consenter: self.consenter, referrer: self.referrer.0 },
            Placing::Add(&self.bets),
            felt,
        )
    }
}

/// Who places, at which table, by which key.
pub(crate) struct Placer {
    pub human:     Pubkey,
    pub table_id:  u64,
    pub consenter: Pubkey,
    /// A referral code, 32 bytes, as the bet named it.
    pub referrer:  Option<[u8; 32]>,
}

/// What a settle does to the spin's layout for the round.
pub(crate) enum Placing<'b> {
    /// `RequestBet`: these chips, added to this round's bet if one is down, or a new bet.
    Add(&'b [PlaceBet]),
    /// `SetLayout`: the round's layout is `bets` (nothing: none). `down` is what the request saw
    /// down this round, `version` the layout's, which must be newer than the one the spin holds.
    Set { bets: &'b [PlaceBet], version: u64, down: u64 },
}

/// The accounts a bet's settle is called back over.
///
/// A player seated at a casino floor station names it after these (the vault forwards a settle's
/// trailing accounts): it becomes the spin's observer for this bet alone, so the ball's callback
/// can tell the floor where it landed. A player seated at the table names its seated list after
/// the station, if any, writable: the bet refreshes their seat, by their wallet. A player who is
/// not seated is not seated by betting.
/// Accounts: [receipt, vault_authority (signer), config, house, spin, ephemeral_vault,
///            magic_program, analytics, spin_permission, permission_program, table, bettors,
///            bettors_permission, magic_context, station?, seated? (w)]
pub struct Felt<'x> {
    pub vault_authority:    &'x AccountInfo,
    pub config_account:     &'x AccountInfo,
    pub house:              &'x AccountInfo,
    pub spin_account:       &'x AccountInfo,
    pub ephemeral_vault:    &'x AccountInfo,
    pub magic_program:      &'x AccountInfo,
    pub analytics_account:  &'x AccountInfo,
    pub spin_permission:    &'x AccountInfo,
    pub permission_program: &'x AccountInfo,
    pub table_account:      &'x AccountInfo,
    pub bettors_account:    &'x AccountInfo,
    pub bettors_permission: &'x AccountInfo,
    pub magic_context:      &'x AccountInfo,
    pub rest:               &'x [AccountInfo],
}

/// This round's bet as it stands on the spin, before the settle writes over it.
#[derive(Clone, Copy)]
struct Down {
    round:      u64,
    stake:      u64,
    version:    u32,
    consenter:  [u8; 32],
}

/// A settled stake (or refund) made the spin's layout for the table's round. The table's first
/// bet makes the table and its list of bettors; a bet at a still wheel starts it; any other joins
/// the round open, until its deadline. A bet once the window has shut is refused — and the vault
/// unwinds the settle with it, so the player is charged nothing and bets on the next round.
#[inline(always)]
pub(crate) fn place(who: &Placer, placing: Placing, f: &Felt) -> ProgramResult {
    let program_id = &crate::ID;
    let spin_account = f.spin_account;

    receipt::settled(f.vault_authority, f.house, f.ephemeral_vault)?;
    require(f.config_account, &CONFIG)?;
    require(f.analytics_account, &ANALYTICS)?;
    require_magic_context(f.magic_context)?;
    let spin_bump = pda::validate(program_id, spin_account, &[b"spin", who.human.as_ref()])?;
    let spin_seeds: &[&[u8]] = &[b"spin", who.human.as_ref(), &[spin_bump]];

    // The spin is reused, so the bet before must be done with: collected — or this round's bet,
    // still open, which more chips join or a new layout replaces. A stake settling over any
    // other live bet fails here, and the vault unwinds the settle.
    let mut down: Option<Down> = None;
    let (generation, number, seed) = if spin_account.data_len() == 0 {
        (1, NO_NUMBER, [0; 32])
    } else {
        let s = Spin::load(spin_account)?;
        if s.user != who.human.to_bytes() {
            return Err(CoreError::Unauthorized.into());
        }
        if s.status == SpinStatus::Bought as u64 && s.table_id == who.table_id {
            down = Some(Down {
                round: s.round as u64,
                stake: s.stake,
                version: Spin::layout_version(spin_account)?,
                consenter: s.consenter,
            });
            (s.generation, s.number, s.seed)
        } else if s.status == SpinStatus::Collected as u64 {
            // The last result stays readable until this bet's ball lands over it.
            (s.generation.checked_add(1).ok_or(ProgramError::ArithmeticOverflow)?, s.number, s.seed)
        } else {
            return Err(CoreError::AlreadyInitialized.into());
        }
    };
    let down_stake = down.map_or(0, |d| d.stake);

    // The round this bet rides — refused here if the table is not taking bets — and the terms it
    // is priced and stamped by: the round's own copy, so a table re-tuned on the shelf mid-round
    // changes no bet already down. A bet from another round waits for its own ball.
    let (round, terms) = join(who, f)?;
    if down.is_some_and(|d| d.round != round) {
        return Err(CoreError::AlreadyInitialized.into());
    }

    // The layout for the round, and what the receipt moved for it.
    let (layout, version) = match placing {
        Placing::Add(chips) => {
            // `RequestBet` moved its chips in the shelf's mint; a round kept to another takes none.
            if Config::item(f.config_account, who.table_id)?.mint != terms.mint {
                return Err(GameError::InvalidTable.into());
            }
            // What the receipt charged: these chips alone.
            layout::chips(&terms, chips)?;
            let layout = match down {
                Some(_) => layout::merge(&Spin::load(spin_account)?.layout(), chips)?,
                None => chips.to_vec(),
            };
            (layout, down.map_or(0, |d| d.version))
        }
        Placing::Set { bets, version, down: seen } => {
            let version = u32::try_from(version).map_err(|_| GameError::StaleLayout)?;
            if down.is_some_and(|d| version <= d.version) || version == 0 {
                return Err(GameError::StaleLayout.into());
            }
            // The receipt was priced from the spin as the request saw it; if it has moved since,
            // the difference it moved is not this layout's.
            if seen != down_stake {
                return Err(GameError::LayoutMoved.into());
            }
            let merged = layout::merge(&[], bets)?;
            if let Some(d) = down {
                // Less on the felt, or the same rearranged, moves nothing from the player, so the
                // vault proved no consent: only the player, or the key that placed this bet.
                let total = merged.iter().fold(0u64, |sum, bet| sum.saturating_add(bet.amount));
                let key = who.consenter.to_bytes();
                if total <= d.stake && key != who.human.to_bytes() && key != d.consenter {
                    return Err(CoreError::Unauthorized.into());
                }
            }
            (merged, version)
        }
    };

    if layout.is_empty() {
        // Nothing on the felt: the round's bet comes off whole, its stake back. With nothing
        // down there is nothing to take off.
        if down.is_none() {
            return Err(GameError::InvalidBet.into());
        }
        take_off(f, who.table_id, down_stake, version, &terms)?;
        // The bet is off, and so is its payout: the spin's crank goes with it.
        let pay = round::pay_maker(f.house, f.ephemeral_vault, f.magic_program, spin_account.address(), f.rest)
            .ok_or(ProgramError::NotEnoughAccountKeys)?;
        return round::close_pay(&pay);
    }
    let stake = layout::check(&terms, &layout)?;

    if spin_account.data_len() == 0 {
        create_ephemeral_account(
            f.house, spin_account, f.ephemeral_vault, f.magic_program, Spin::ACCOUNT_SIZE as u32, &[HOUSE_SEEDS, spin_seeds],
        )?;
    }
    let placed = {
        let s = Spin::overwrite(spin_account)?;
        s.discriminator = spin::DISCRIMINATOR;
        s.version = spin::VERSION;
        s.user = who.human.to_bytes();
        s.consenter = who.consenter.to_bytes();
        s.table_id = who.table_id;
        s.status = SpinStatus::Bought as u64;
        s.generation = generation;
        s.number = number;
        s.seed = seed;
        s.arming = 0;
        s._pad = [0; 1];
        s.round = u32::try_from(round).map_err(|_| ProgramError::ArithmeticOverflow)?;
        s.lay(&layout, stake);
        s.placed()
    };
    Spin::write_terms(spin_account, &terms)?;
    Spin::set_layout_version(spin_account, version)?;

    // A new spin starts unlinked; only a credit links it. A code is read only while the spin is
    // unlinked: its link task finds the code's owner and links this spin to theirs. It carries no
    // cut: a referrer is paid on the stake that rode the ball, when the spin is paid out.
    let section = match Spin::referral(spin_account) {
        Some(section) => section,
        None => {
            referral::count_player(Analytics::referrals(f.analytics_account));
            Referral::unlinked()
        }
    };
    Spin::write_referral(spin_account, &section)?;
    // The spin's payout crank, made by the round's first bet on it to fire when the ball has
    // rolled its time; more chips, or another layout, ride the same crank. Its fire credits the
    // referrer of a spin that is linked, or that this bet may link.
    if down.is_none() {
        let pay = round::pay_maker(f.house, f.ephemeral_vault, f.magic_program, spin_account.address(), f.rest)
            .ok_or(ProgramError::NotEnoughAccountKeys)?;
        let rolls_in = Table::read(f.table_account)?.deadline + SPIN_SECS - unix_timestamp()?;
        let referred = section.referrer().is_some() || who.referrer.is_some();
        pay.schedule(
            &round::pay_instruction(spin_account.address(), &who.human, referred),
            round::pay_seed(spin_account.address()), casino_core::crank::after(rolls_in)?, 1,
        )?;
    }

    // The spin's referral crank finds the code's owner. It is made whenever the settle names it,
    // a code or not — the rollup refuses a transaction naming a crank it does not make — and a
    // settle that does not name it links nobody: the player's next bet may.
    let refer = referral::refer_crank(program_id, &HOUSE, spin_account.address());
    if let Some(crank) = f.rest.iter().find(|account| *account.address() == refer) {
        let code = match (section.referrer(), who.referrer) {
            (None, Some(code)) => Pubkey::new_from_array(code),
            _ => Pubkey::default(),
        };
        let maker = Maker { sponsor: f.house, sponsor_seeds: HOUSE_SEEDS, crank, vault: f.ephemeral_vault, magic_program: f.magic_program };
        referral::schedule_link(program_id, &maker, &code, spin_account.address(), crate::RouletteInstruction::LINK_REFERRAL, 0)?;
    }

    // The chips are down, and nothing is paid yet. What the floor was last shown of the ball
    // stays on show until this bet's lands over it.
    Observable {
        status: observe::PENDING,
        generation,
        round,
        config_id: who.table_id,
        stake,
        paid: 0,
        observer: observe::observer_from(f.rest),
        result: Spin::shown(&seed, number),
        bet: placed,
        ..Observable::new(observe::KIND_ROULETTE)
    }
    .write(spin_account)?;

    permission::upgrade_ephemeral(
        program_id, f.permission_program, spin_account, spin_seeds, f.spin_permission,
        f.house, HOUSE_SEEDS, f.ephemeral_vault, f.magic_program, spin_members(&who.human), MEMBER_READ,
    )?;

    // A settle only runs on money that moved, so the books count settled money.
    Analytics::book_stake(f.analytics_account, &terms.mint, down_stake, stake)?;
    if down.is_none() {
        Analytics::count_placed(f.analytics_account, who.table_id)?;
    }

    // The station is the floor's; the one trailing account this program owns is a seated list.
    // Only `make_wheel` makes an account with its discriminator, with the table's id written in,
    // so the id is all that tells one table's list from another's — no address search.
    if let Some(list) = f.rest.iter().find(|account| account.owned_by(program_id)) {
        let s = Seated::load_mut(list)?;
        if s.id != who.table_id {
            return Err(CoreError::InvalidPDA.into());
        }
        s.refresh(&who.human.to_bytes(), unix_timestamp()?);
    }
    Ok(())
}

/// The round's bet taken off the felt whole: off the table's list, the spin collected and free for
/// the next bet, the floor shown the chips gone, the stake (`down`) back in the books.
fn take_off(f: &Felt, table_id: u64, down: u64, version: u32, terms: &TableConfig) -> ProgramResult {
    let spin_account = f.spin_account;
    let placed = {
        let s = Spin::load_mut(spin_account)?;
        s.status = SpinStatus::Collected as u64;
        s.lay(&[], 0);
        s.placed()
    };
    Spin::set_layout_version(spin_account, version)?;
    let b = Bettors::load_mut(f.bettors_account)?;
    b.unlist(spin_account.address());
    Table::load_mut(f.table_account)?.bettors = b.count as u8;
    if let Some(trailer) = Spin::observable(spin_account) {
        Observable { status: observe::IDLE, stake: 0, bet: placed, ..trailer }.write(spin_account)?;
    }
    Analytics::book_stake(f.analytics_account, &terms.mint, down, 0)?;
    Analytics::uncount_placed(f.analytics_account, table_id)
}

/// Puts the spin in the table's round: the round open, or a new one at a still wheel. Makes the
/// table and its bettors' list on the table's first bet. Returns the round and its terms, copied
/// from the shelf by the round's first bet.
#[inline(always)]
fn join(who: &Placer, f: &Felt) -> Result<(u64, TableConfig), ProgramError> {
    round::make_wheel(
        who.table_id, f.table_account, f.bettors_account, f.bettors_permission, None, f.house, f.ephemeral_vault,
        f.magic_program, f.permission_program,
    )?;

    let t = Table::load_mut(f.table_account)?;
    let b = Bettors::load_mut(f.bettors_account)?;
    let now = unix_timestamp()?;
    match t.phase() {
        // A still wheel — nobody seated, or its task ran out — starts with this bet.
        Phase::Landed if t.stopped(now) => {
            let clock = round::Clock::among(f.house, f.ephemeral_vault, f.magic_program, f.table_account.address(), f.rest)
                .ok_or(ProgramError::NotEnoughAccountKeys)?;
            round::open(
                t, b, &clock, f.table_account.address(), f.bettors_account.address(), &round::seated_key(who.table_id), now,
            )?;
        }
        Phase::Betting if now < t.deadline => {}
        // The ball is in the air, or on show before the next round: that round takes the bet.
        _ => return Err(GameError::BettingClosed.into()),
    }
    if b.round != t.round {
        return Err(ProgramError::InvalidAccountData);
    }
    b.list(f.spin_account.address())?;
    t.bettors = b.count as u8;
    let round = t.round;
    Ok((round, round::round_terms(f.config_account, f.table_account, who.table_id, round)?))
}
