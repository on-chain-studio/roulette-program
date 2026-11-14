use borsh::{BorshDeserialize, BorshSerialize};
use casino_core::chain::*;
use casino_core::magicblock::{create_ephemeral_account, resize_ephemeral_account, EPHEMERAL_VAULT_ID, MEMBER_READ};
use casino_core::ids::SOL_MINT;
use casino_core::observe::{self, Observable};
use casino_core::permission;
use casino_core::referral::{self, Referral, Referrer};
use casino_core::{pda, receipt, CoreError};
use roulette_engine::MAX_BETS;

use crate::constants::PRIVATE_CASINO;
use crate::error::GameError;
use crate::instructions::request_bet::PlaceBet;
use crate::state::analytics::Analytics;
use crate::state::spin::{self, Bet, Spin, SpinStatus, NO_NUMBER};
use crate::state::table::{Bettors, Phase, Seated, Table, MAX_BETTORS};
use crate::state::config::TableConfig;
use crate::state::Config;
use crate::utils::{layout, round};

/// Turns a settled stake into a spin in the table's round, waiting for the table's ball. The
/// table's first bet makes the table (public) and its list of bettors (private); a bet at a still
/// wheel starts it, opening a round `BETTING_SECS` long and scheduling the task that runs it; any
/// other bet joins the round open, until its deadline. A bet once the window has shut, while the
/// ball is in the air or while the last one is on show before the next round, is refused — and the vault unwinds the settle with it, so the player is
/// charged nothing and bets on the next round. The ball comes from the round's own VRF request, so
/// a failed request cannot unwind a bet that is already paid for.
///
/// A player seated at a casino floor station names it as one more account after these (the vault
/// forwards a settle's trailing accounts); it becomes the spin's observer for this bet alone, so
/// the ball's callback can tell the floor where it landed. A bet without one clears it.
///
/// A player seated at the table names its seated list after the station, if any, writable: the
/// bet refreshes their seat, by their wallet — whoever signed for them — so a player who keeps
/// betting stays seated. A player who is not seated is not seated by betting, and a bet without
/// the list refreshes nobody.
/// Accounts: [receipt, vault_authority (signer), config, house, spin, ephemeral_vault,
///            magic_program, analytics, spin_permission, permission_program, table, bettors,
///            bettors_permission, magic_context, station?, seated? (w)]
#[derive(BorshDeserialize, BorshSerialize)]
pub struct ResolveBet {
    pub human:     Pubkey,
    pub table_id:  u64,
    /// The session key that consented to the receipt. The vault checked it against the user's
    /// session store before settling, which is the only authorisation this program could not do
    /// itself.
    pub consenter: Pubkey,
    pub bets:      Vec<PlaceBet>,
    /// The referral code the bet named, if any: read only while the spin is not linked.
    pub referrer:  Referrer,
}

impl ResolveBet {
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
            Placing::Add(&self.bets),
            &Felt {
                vault_authority, config_account, house, spin_account, ephemeral_vault, magic_program, analytics_account,
                spin_permission, permission_program, table_account, bettors_account, bettors_permission, magic_context, rest,
            },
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

/// The accounts `ResolveBet` and `ResolveSetLayout` settle over, in that order.
/// Accounts: [receipt, vault_authority (signer), config, house, spin, ephemeral_vault,
///            magic_program, analytics, spin_permission, permission_program, table, bettors,
///            bettors_permission, magic_context, station?, seated? (w)]
pub(crate) struct Felt<'x, 'a> {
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
    pub rest:               &'a [AccountInfo],
}

/// A settled stake (or refund) made the spin's layout for the table's round.
#[inline(always)]
pub(crate) fn place(who: &Placer, placing: Placing, f: &Felt) -> ProgramResult {
    let program_id = &crate::ID;
    let spin_account = f.spin_account;

    if *f.ephemeral_vault.address() != EPHEMERAL_VAULT_ID {
        return Err(CoreError::InvalidPDA.into());
    }
    pda::validate(program_id, f.config_account, &[b"config"])?;
    let house_bump = pda::validate(program_id, f.house, &[b"house"])?;

    receipt::require_callback(f.vault_authority)?;

    let spin_bump = pda::validate(program_id, spin_account, &[b"spin", who.human.as_ref()])?;

    // The spin is reused: the previous bet on it must be paid out first — unless it is this
    // round's bet, still open, which more chips join or a new layout replaces (checked once
    // `join` knows the round). A second stake settling over any other live bet fails here — and
    // having failed, the vault's post-CPI assertion unwinds the whole settle, so the player is not
    // charged for it. The previous spin is read by its head alone, so one left at an older layout
    // still carries its generation on.
    // `down`: this round's bet as it stands — its generation, round, stake, layout version and
    // consenter.
    let mut down: Option<(u64, u32, u64, u32, [u8; 32])> = None;
    let (generation, number, seed) = if spin_account.data_len() == 0 {
        (1, NO_NUMBER, [0; 32])
    } else {
        if !spin_account.owned_by(program_id) {
            return Err(ProgramError::IllegalOwner);
        }
        let previous = Spin::head(spin_account)?;
        if previous.user != who.human.to_bytes() || previous.discriminator != spin::DISCRIMINATOR {
            return Err(CoreError::Unauthorized.into());
        }
        if previous.status == SpinStatus::Bought as u64 && Spin::is_observed(spin_account) {
            let s = Spin::load(spin_account)?;
            if s.table_id != who.table_id || s.round == 0 {
                return Err(CoreError::AlreadyInitialized.into());
            }
            down = Some((s.generation, s.round, s.stake, Spin::layout_version(spin_account)?, s.consenter));
        } else if previous.status != SpinStatus::Collected as u64 {
            return Err(CoreError::AlreadyInitialized.into());
        }
        // The last result carries over from a spin with this body and terms, whatever trailer
        // follows them, if any; any other starts blank.
        let (number, seed) = match Spin::load(spin_account) {
            Ok(s) if matches!(
                spin_account.data_len(),
                Spin::WITH_TERMS | Spin::FIRST_OBSERVED_SIZE | Spin::PRE_REFERRAL_SIZE | Spin::OBSERVED_SIZE
            ) => (s.number, s.seed),
            _ => (NO_NUMBER, [0; 32]),
        };
        match down {
            Some((generation, ..)) => (generation, number, seed),
            None => (previous.generation.checked_add(1).ok_or(ProgramError::ArithmeticOverflow)?, number, seed),
        }
    };
    let down_stake = down.map_or(0, |(_, _, stake, _, _)| stake);

    // The round this bet rides — refused here if the table is not taking bets, before the spin is
    // touched — and the terms it is priced and stamped by: the round's own copy, so a table
    // re-tuned on the shelf mid-round changes no bet already down.
    let house_seeds: &[&[u8]] = &[b"house", &[house_bump]];
    let (round, terms) = join(who, program_id, f, house_seeds)?;
    // `RequestBet` moved its chips in the shelf's mint; a round kept to another mint takes none.
    if matches!(placing, Placing::Add(_)) && Config::item(f.config_account, who.table_id)?.mint != terms.mint {
        return Err(GameError::InvalidTable.into());
    }
    // The layout for the round, and what the receipt moved for it.
    let (layout, version) = match placing {
        Placing::Add(chips) => {
            // What the receipt charged: these chips alone.
            layout::chips(&terms, chips)?;
            let layout = match down {
                Some(_) => {
                    let s = Spin::load(spin_account)?;
                    let on: Vec<PlaceBet> = s.wagers().map(|w| PlaceBet { kind: w.kind, a: w.a, b: w.b, amount: w.amount }).collect();
                    layout::merge(&on, chips)?
                }
                None => chips.to_vec(),
            };
            (layout, down.map_or(0, |(_, _, _, version, _)| version))
        }
        Placing::Set { bets, version, down: seen } => {
            let version = u32::try_from(version).map_err(|_| GameError::StaleLayout)?;
            if down.is_some_and(|(_, _, _, stored, _)| version <= stored) {
                return Err(GameError::StaleLayout.into());
            }
            // The receipt was priced from the spin as the request saw it; if it has moved since,
            // the difference it moved is not this layout's.
            if seen != down_stake {
                return Err(GameError::LayoutMoved.into());
            }
            if let Some((_, _, _, _, consenter)) = down {
                // Less on the felt, or the same rearranged, moves nothing from the player, so the
                // vault proved no consent: only the player, or the key that placed this bet.
                let total = layout::chips(&terms, bets).unwrap_or(0);
                let key = who.consenter.to_bytes();
                if total <= down_stake && key != who.human.to_bytes() && key != consenter {
                    return Err(CoreError::Unauthorized.into());
                }
            } else if version == 0 {
                return Err(GameError::StaleLayout.into());
            }
            (layout::merge(&[], bets)?, version)
        }
    };

    // Only this round's bet takes more chips or a new layout; one from a round gone by waits for
    // its ball.
    if down.is_some_and(|(_, at, ..)| at as u64 != round) {
        return Err(CoreError::AlreadyInitialized.into());
    }

    if layout.is_empty() {
        // Nothing on the felt: the round's bet comes off whole, its stake back, as a full
        // pull-back does. With nothing down there is nothing to take off.
        if down.is_none() {
            return Err(GameError::InvalidBet.into());
        }
        return take_off(program_id, f, who.table_id, down_stake, version, &terms);
    }
    let stake = layout::check(&terms, &layout)?;

    // The player's link, kept through a resize; a spin of an older layout has none yet.
    let kept = Spin::referral(spin_account);
    if spin_account.data_len() == 0 {
        create_ephemeral_account(
            f.house, spin_account, f.ephemeral_vault, f.magic_program,
            Spin::OBSERVED_SIZE as u32,
            &[&[b"house", &[house_bump]], &[b"spin", who.human.as_ref(), &[spin_bump]]],
        )?;
    } else if spin_account.data_len() != Spin::OBSERVED_SIZE {
        // Left at another layout — before the trailer, or at its first: brought to this one
        // in place, so its address, and the permission keyed to it, stay. The house sponsors
        // the difference, as it did the rent.
        resize_ephemeral_account(
            f.house, spin_account, f.ephemeral_vault, f.magic_program,
            Spin::OBSERVED_SIZE as u32,
            &[&[b"house", &[house_bump]]],
        )?;
        // Whatever followed the terms — a trailer from before referrals — is rewritten below.
        spin_account.try_borrow_mut_data()?[Spin::REFERRAL_AT..].fill(0);
    }
    // The trailer is written over the last bytes, whatever they are: never over a body.
    if spin_account.data_len() != Spin::OBSERVED_SIZE {
        return Err(ProgramError::InvalidAccountData);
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
        s.stake = stake;
        // The last result stays readable until this bet's ball lands over it.
        s.number = number;
        s.seed = seed;
        s.count = layout.len() as u8;
        s.arming = 0;
        s._pad = [0; 1];
        s.round = u32::try_from(round).map_err(|_| ProgramError::ArithmeticOverflow)?;
        s.bets = [Bet { amount: 0, kind: 0, a: 0, b: 0, _pad: [0; 5] }; MAX_BETS];
        for (slot, bet) in s.bets.iter_mut().zip(&layout) {
            *slot = Bet { amount: bet.amount, kind: bet.kind, a: bet.a, b: bet.b, _pad: [0; 5] };
        }
        s.placed()
    };
    Spin::write_terms(spin_account, &terms)?;
    Spin::set_layout_version(spin_account, version)?;
    // A spin starts unlinked, whether new or grown from before referrals; only a credit links it.
    let section = kept.unwrap_or_else(Referral::unlinked);
    Spin::write_referral(spin_account, &section)?;
    if kept.is_none() {
        referral::count_player(Analytics::referrals(f.analytics_account));
    }
    // A code is read only while the spin is unlinked: its link task finds the code's owner and
    // links this spin to their spin here. It carries no cut: a referrer is paid on the stake that
    // rode the ball, when the spin is paid out, never on chips as they go down.
    if let (None, Some(code)) = (section.referrer(), who.referrer) {
        referral::schedule_link(
            program_id, f.house, house_seeds, f.magic_context, f.magic_program,
            &Pubkey::new_from_array(code), spin_account.address(), generation,
            crate::RouletteInstruction::LINK_REFERRAL, 0,
        )?;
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
        program_id, f.permission_program, spin_account, &[b"spin", who.human.as_ref(), &[spin_bump]],
        f.spin_permission, f.house, &[b"house", &[house_bump]], f.ephemeral_vault, f.magic_program,
        spin_members(&who.human), MEMBER_READ,
    )?;

    // This callback only fires on a settled stake, so the count is settled money: what the
    // layout moved, either way. Each mint is counted as itself.
    pda::validate(program_id, f.analytics_account, &[b"analytics"])?;
    book(f.analytics_account, &terms, down_stake, stake, down.is_none().then_some(who.table_id), None)?;

    // The station is the floor's; the one trailing account this program owns is a seated list.
    // Only `make_wheel` makes an account with its discriminator, at `["seated", id]` with `id`
    // written in, so the id is all that tells one table's list from another's — no PDA search.
    if let Some(list) = f.rest.iter().find(|account| account.owned_by(program_id)) {
        let s = Seated::load_mut(list)?;
        if s.id != who.table_id {
            return Err(CoreError::InvalidPDA.into());
        }
        s.refresh(&who.human.to_bytes(), unix_timestamp()?);
    }

    Ok(())
}

/// The books for a layout going from `before` to `after` staked: the intake moves by the
/// difference. `placed` counts a new spin at that table; `withdrawn` uncounts one.
fn book(analytics_account: &AccountInfo, terms: &TableConfig, before: u64, after: u64, placed: Option<u64>, withdrawn: Option<u64>) -> ProgramResult {
    let a = Analytics::load_mut(analytics_account)?;
    let (up, back) = (after.saturating_sub(before), before.saturating_sub(after));
    if terms.mint == SOL_MINT {
        a.lamports_in = a.lamports_in.saturating_add(up).saturating_sub(back);
    }
    if let Some(slot) = placed.and_then(|id| a.spins_placed.get_mut(id as usize)) {
        casino_core::analytics::count(slot);
    }
    if let Some(slot) = withdrawn.and_then(|id| a.spins_placed.get_mut(id as usize)) {
        *slot = slot.saturating_sub(1);
    }
    if let Some(intake) = Analytics::intake_mut(analytics_account)? {
        if up > 0 {
            casino_core::analytics::record_payout(&mut intake.stakes, &terms.mint, up);
        }
        if let Some(row) = intake.stakes.iter_mut().find(|row| row.mint == terms.mint) {
            row.amount = row.amount.saturating_sub(back);
        }
    }
    Ok(())
}

/// The round's bet taken off the felt whole: off the table's list, the spin collected and free for
/// the next bet, the floor shown the chips gone, the stake (`down`) back in the books.
fn take_off(program_id: &Pubkey, f: &Felt, table_id: u64, down: u64, version: u32, terms: &TableConfig) -> ProgramResult {
    let spin_account = f.spin_account;
    {
        let s = Spin::load_mut(spin_account)?;
        s.status = SpinStatus::Collected as u64;
        s.stake = 0;
        s.count = 0;
        s.bets = [Bet { amount: 0, kind: 0, a: 0, b: 0, _pad: [0; 5] }; MAX_BETS];
    }
    Spin::set_layout_version(spin_account, version)?;
    let b = Bettors::load_mut(f.bettors_account)?;
    let key = spin_account.address().to_bytes();
    let len = b.listed().len();
    if let Some(at) = b.listed().iter().position(|k| *k == key) {
        b.spins.copy_within(at + 1..len, at);
        b.spins[len - 1] = [0; 32];
        b.count -= 1;
    }
    Table::load_mut(f.table_account)?.bettors = b.count as u8;
    let placed = Spin::load(spin_account)?.placed();
    if let Some(trailer) = Spin::observable(spin_account) {
        Observable { status: observe::IDLE, stake: 0, bet: placed, ..trailer }.write(spin_account)?;
    }
    pda::validate(program_id, f.analytics_account, &[b"analytics"])?;
    book(f.analytics_account, terms, down, 0, None, Some(table_id))
}

/// Puts the spin in the table's round: the round open, or a new one if none is. Makes the
/// table and its bettors' list on the table's first bet. Returns the round and its terms, copied
/// from the shelf by the round's first bet.
#[inline(always)]
fn join(who: &Placer, program_id: &Pubkey, f: &Felt, house_seeds: &[&[u8]]) -> Result<(u64, TableConfig), ProgramError> {
    let (table_account, bettors_account, bettors_permission, house, ephemeral_vault, magic_program, magic_context, permission_program, spin_account) = (
        f.table_account, f.bettors_account, f.bettors_permission, f.house, f.ephemeral_vault, f.magic_program, f.magic_context,
        f.permission_program, f.spin_account,
    );
    // Made once per table and kept. The table has no permission — everyone at the wheel reads
    // it — and the list has one from birth.
    round::make_wheel(
        program_id, who.table_id, table_account, bettors_account, bettors_permission, None, house, house_seeds,
        ephemeral_vault, magic_program, permission_program,
    )?;

    let t = Table::load_mut(table_account)?;
    let b = Bettors::load_mut(bettors_account)?;
    let now = unix_timestamp()?;
    match t.phase() {
        // A still wheel — nobody seated, or its task ran out — starts with this bet: a new
        // round, and the task that runs it.
        Phase::Landed if t.stopped(now) => {
            let round = t.open(b, now)?;
            b.arming = round::arms(t.deadline - now);
            round::schedule_tick(
                house, house_seeds, magic_context, magic_program, table_account.address(), bettors_account.address(),
                &round::seated_key(who.table_id), round, t.deadline, now,
            )?;
        }
        Phase::Betting if now < t.deadline => {}
        // The ball is in the air, or on show before the next round: that round takes the bet.
        _ => return Err(GameError::BettingClosed.into()),
    }
    if b.round != t.round {
        return Err(ProgramError::InvalidAccountData);
    }

    // A spin closed by the admin and bought again inside one round is listed once.
    let key = spin_account.address().to_bytes();
    if !b.listed().contains(&key) {
        let at = b.count as usize;
        if at >= MAX_BETTORS {
            return Err(GameError::TableFull.into());
        }
        b.spins[at] = key;
        b.count += 1;
    }
    t.bettors = b.count as u8;
    let round = t.round;
    Ok((round, round::round_terms(f.config_account, table_account, who.table_id, round)?))
}

/// Who may read a table's bettors on the rollup besides the program: the vault, over whose settle
/// a bet lists its spin, and the casino floor, which places bets for its players.
pub fn bettors_members() -> Vec<Pubkey> {
    permission::ephemeral_members(&[PRIVATE_CASINO])
}

/// Who may read a spin on the rollup: the vault, called back over it, the player, and the casino
/// floor that plays on the player's behalf.
pub fn spin_members(human: &Pubkey) -> Vec<Pubkey> {
    permission::ephemeral_members(&[*human, PRIVATE_CASINO])
}
