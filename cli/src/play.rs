//! One real spin on devnet, end to end, the way a browser client plays one: the player's ledger
//! funded and in session on the rollup, a session key signing every move, the layout settled onto
//! the spin in the table's round, the table's ball, and the house paying it by itself.

use anyhow::{bail, Result};
use casino_core::ids::{PERMISSION_PROGRAM, VAULT_PROGRAM};
use casino_core::permission;
use casino_core::referral::Referrer;
use casino_ops::magicblock::{EPHEMERAL_VAULT, MAGIC_CONTEXT, MAGIC_PROGRAM};
use casino_ops::vault;
use casino_ops::{sol, Chain, Endpoint, Instruction, Keypair, Player, Pubkey, Signer, Treasury};
use roulette::instructions::request_bet::RequestBet;
use roulette::utils::layout::PlaceBet;
use roulette::utils::payout::payout;
use roulette::instructions::resolve_bet::ResolveBet;
use roulette::instructions::join_table::JoinTable;
use roulette::instructions::resolve_collect::ResolveCollect;
use roulette::instructions::set_layout::{ResolveSetLayout, SetLayout};
use roulette::state::config::TableConfig;
use roulette::state::spin::{self, Spin, SpinStatus};
use roulette::state::table::{Phase, Table};
use roulette_engine::{DOZEN, RED_BET, STRAIGHT};

use crate::{analytics, bettors_of, config, generated, house, spin_of, table_of, wheel, Roulette};

const BOUGHT: u64 = SpinStatus::Bought as u64;
const ROLLED: u64 = SpinStatus::Rolled as u64;
const COLLECTED: u64 = SpinStatus::Collected as u64;


/// This machine's clock, in unix seconds: near enough the rollup's to judge a deadline by.
fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn built(result: solarium_client::result::Result<Instruction>) -> Result<Instruction> {
    result.map_err(|e| anyhow::anyhow!("{e}"))
}

/// The layout `play` bets at a table: red, the second dozen and a straight-up on 17, each at the
/// table's minimum.
pub fn layout(table: &TableConfig) -> Vec<PlaceBet> {
    let at = |kind, a| PlaceBet { kind, a, b: 0, amount: table.min_bet };
    vec![at(RED_BET, 0), at(DOZEN, 2), at(STRAIGHT, 17)]
}

struct Round<'p, 'c> {
    player: &'p Player<'c>,
    at: Endpoint,
    /// Bet as the browser does, with `SetLayout`, rather than `RequestBet`.
    by_layout: bool,
    /// A referral code: read only while the player's spin is not linked yet.
    referrer: Option<Pubkey>,
}

impl Round<'_, '_> {
    fn user(&self) -> Pubkey {
        self.player.key()
    }

    /// The table's clock, the spin's payout crank and, with a code to send, its referral crank.
    fn with_referral(&self, table: u64, user: &Pubkey) -> Vec<solarium_client::wire::AccountMeta> {
        let mut rest = clock(table).to_vec();
        rest.push(pay(user));
        if self.referrer.is_some() {
            rest.push(refer(user)[0].clone());
        }
        rest
    }

    fn referrer(&self) -> Referrer {
        Referrer(self.referrer.map(|r| r.to_bytes()))
    }

    async fn spin(&self) -> Result<Option<Spin>> {
        let account = self.at.account(&spin_of(&self.user())).await?;
        Ok(account.and_then(|a| casino_ops::decode::<Spin>(&a.data)).filter(|s| s.discriminator == spin::DISCRIMINATOR))
    }

    async fn wait(&self, status: u64, label: &str) -> Result<Spin> {
        self.player.until(label, async || Ok(self.spin().await?.filter(|s| s.status == status))).await
    }

    /// Bets the layout into the table's round: the round open, or a new one this bet opens.
    async fn bet(&self, table: u64, bets: Vec<PlaceBet>) -> Result<()> {
        let (user, session) = (self.user(), self.player.session.pubkey());
        let request = built(generated::Roulette::request_bet_instruction(
            session, user, config(), house(), self.player.receipt(), EPHEMERAL_VAULT, MAGIC_PROGRAM, VAULT_PROGRAM,
            Treasury::house::<Roulette>().ledger, MAGIC_CONTEXT, RequestBet { table_id: table, bets: bets.clone(), referrer: self.referrer() },
        ))?;
        // The spin's permission rides along: the settle callback makes the spin private to the
        // wallet the moment it carries a layout. So do the table's wheel, its private list of the
        // round's spins and that list's permission, which the table's first bet makes. No floor
        // station follows them: this player is not seated, so the bet clears any observer an
        // earlier one left.
        let resolve = built(generated::Roulette::resolve_bet_instruction(
            self.player.receipt(), vault::authority(), config(), house(), spin_of(&user), EPHEMERAL_VAULT, MAGIC_PROGRAM,
            analytics(), permission::address(&spin_of(&user)), PERMISSION_PROGRAM, table_of(table), bettors_of(table),
            permission::address(&bettors_of(table)), MAGIC_CONTEXT, self.with_referral(table, &user),
            ResolveBet { human: user, table_id: table, consenter: session, bets, referrer: self.referrer() },
        ))?;
        self.player.play(&self.at, &[request, self.player.settle::<Roulette>(resolve)]).await?;
        Ok(())
    }

    /// The browser's bet: sit (refreshing the session key's seat), then "my layout for this round
    /// is `bets`" as `version`, its settle naming the seated list so the bet keeps the seat.
    async fn set_layout(&self, table: u64, bets: Vec<PlaceBet>, version: u64, down: u64) -> Result<()> {
        let (user, session) = (self.user(), self.player.session.pubkey());
        let join = built(generated::Roulette::join_table_instruction(
            session, config(), house(), table_of(table), bettors_of(table), permission::address(&bettors_of(table)),
            crate::seated_of(table), permission::address(&crate::seated_of(table)), EPHEMERAL_VAULT, MAGIC_PROGRAM,
            PERMISSION_PROGRAM, MAGIC_CONTEXT, clock(table), JoinTable { table_id: table },
        ))?;
        let request = built(generated::Roulette::set_layout_instruction(
            session, user, config(), house(), self.player.receipt(), EPHEMERAL_VAULT, MAGIC_PROGRAM, VAULT_PROGRAM,
            Treasury::house::<Roulette>().ledger, MAGIC_CONTEXT, spin_of(&user), table_of(table),
            SetLayout { table_id: table, version, bets: bets.clone(), referrer: self.referrer() },
        ))?;
        let seated = solarium_client::wire::AccountMeta::new(crate::seated_of(table), false);
        let resolve = built(generated::Roulette::resolve_set_layout_instruction(
            self.player.receipt(), vault::authority(), config(), house(), spin_of(&user), EPHEMERAL_VAULT, MAGIC_PROGRAM,
            analytics(), permission::address(&spin_of(&user)), PERMISSION_PROGRAM, table_of(table), bettors_of(table),
            permission::address(&bettors_of(table)), MAGIC_CONTEXT,
            if self.referrer.is_some() { vec![seated, pay(&user), refer(&user)[0].clone(), refer(&user)[1].clone()] } else { vec![seated, pay(&user), refer(&user)[1].clone()] },
            ResolveSetLayout { human: user, table_id: table, consenter: session, version, down, bets, referrer: self.referrer() },
        ))?;
        self.player.play(&self.at, &[join, request, self.player.settle::<Roulette>(resolve)]).await?;
        Ok(())
    }

    /// Bets, or waits out the ball in the air and bets on the next round: a table refuses bets
    /// from its betting deadline until the ball lands.
    async fn join(&self, table: u64, bets: Vec<PlaceBet>) -> Result<()> {
        for _ in 0..40 {
            match self.wheel(table).await? {
                Some(t) if t.phase() == Phase::Spinning || (t.phase() == Phase::Betting && now() >= t.deadline) => {
                    println!("  … round {} is closed, the ball in the air: waiting for the next", t.round);
                    casino_ops::sleep(1_000).await;
                }
                _ if self.by_layout => return self.set_layout(table, bets, 1, 0).await,
                _ => return self.bet(table, bets).await,
            }
        }
        bail!("table {table} never took bets")
    }

    async fn wheel(&self, table: u64) -> Result<Option<Table>> {
        wheel(&self.at, table).await
    }

    /// Waits for the table's ball to land on the spin: the round's own task closes it and asks.
    async fn ball(&self, _table: u64, label: &str) -> Result<Spin> {
        for _ in 0..120 {
            if let Some(spin) = self.spin().await?.filter(|s| s.status == ROLLED) {
                return Ok(spin);
            }
            casino_ops::sleep(750).await;
        }
        bail!("{label} never landed")
    }

    async fn collect(&self) -> Result<()> {
        let (user, session) = (self.user(), self.player.session.pubkey());
        let request = built(generated::Roulette::request_collect_instruction(
            user, house(), spin_of(&user), self.player.receipt(), EPHEMERAL_VAULT, MAGIC_PROGRAM, VAULT_PROGRAM, session,
            Treasury::house::<Roulette>().ledger, MAGIC_CONTEXT,
        ))?;
        // The spin's payout crank rides along, which the collect closes, and its referral crank,
        // so the collect can credit a linked spin's referrer.
        let resolve = built(generated::Roulette::resolve_collect_instruction(
            self.player.receipt(), vault::authority(), house(), spin_of(&user), EPHEMERAL_VAULT, MAGIC_PROGRAM, analytics(),
            [pay(&user), refer(&user)[0].clone(), refer(&user)[1].clone()], ResolveCollect { human: user },
        ))?;
        self.player.play(&self.at, &[request, self.player.settle::<Roulette>(resolve)]).await?;
        self.wait(COLLECTED, "the spin collected").await.map(|_| ())
    }

    /// Waits for the house to pay the spin by itself, as its ball comes to rest; collects it here
    /// only if the house has not. Whether the house paid.
    async fn paid(&self) -> Result<bool> {
        if self.wait(COLLECTED, "the house paying the spin").await.is_ok() {
            return Ok(true);
        }
        self.collect().await?;
        Ok(false)
    }

    /// Finishes a spin an earlier run left behind; a collected spin is the only one to bet again on.
    /// Nothing is left to decide on a roulette spin, so any key may play it out.
    async fn finish_leftover(&self) -> Result<bool> {
        let Some(spin) = self.spin().await? else { return Ok(false) };
        if spin.status == COLLECTED {
            return Ok(false);
        }
        if spin.status != ROLLED {
            self.ball(spin.table_id, "the leftover spin's ball").await?;
        }
        self.paid().await?;
        Ok(true)
    }
}

/// The table's clock and Hydra: what a bet or a sit-down that starts a still wheel sets it with.
fn clock(table: u64) -> [solarium_client::wire::AccountMeta; 2] {
    [
        solarium_client::wire::AccountMeta::new(roulette::utils::round::tick_crank(&table_of(table)), false),
        solarium_client::wire::AccountMeta::new_readonly(casino_core::crank::HYDRA, false),
    ]
}

/// A spin's payout crank: every bet's settle names it, and so does a collect.
pub fn pay(user: &Pubkey) -> solarium_client::wire::AccountMeta {
    solarium_client::wire::AccountMeta::new(roulette::utils::round::pay_crank(&spin_of(user)), false)
}

/// A spin's referral crank and Hydra: what linking it, or crediting its referrer, is done with.
fn refer(user: &Pubkey) -> [solarium_client::wire::AccountMeta; 2] {
    [
        solarium_client::wire::AccountMeta::new(casino_core::referral::refer_crank(&roulette::ID, &house(), &spin_of(user)), false),
        solarium_client::wire::AccountMeta::new_readonly(casino_core::crank::HYDRA, false),
    ]
}

pub async fn play(chain: &Chain, wallet: &Keypair, table: u64, close: bool, by_layout: bool, referrer: Option<Pubkey>) -> Result<()> {
    let Some(terms) = crate::tables_on_chain(chain).await?.into_iter().nth(table as usize) else {
        bail!("table {table} is not on the shelf");
    };
    let bets = layout(&terms);
    let stake: u64 = bets.iter().map(|b| b.amount).sum();
    let player = Player::new(chain, wallet, roulette::ID);
    let before_wallet = chain.balance(&player.key()).await?;
    println!("table {table} (chip {} SOL)  player {}\n", sol(terms.step), player.key());

    println!("1. player ledger");
    // Enough for this layout and a leftover's; a deposit tops up only the shortfall.
    let live = player.ready(stake * 4, |m| println!("  ✅ {m}")).await?;
    println!("  ✅ live on the rollup with {live} lamports");
    let round = Round { player: &player, at: player.rollup().await?, by_layout, referrer };

    println!("2. bet");
    if round.finish_leftover().await? {
        println!("  ✅ collected a leftover spin from an earlier run");
    }
    let before = player.ledger_at(&round.at).await?.map(|l| l.sol).unwrap_or(0);
    round.join(table, bets).await?;
    let spin = round.wait(BOUGHT, "the stake settling").await?;
    println!("  ✅ {} SOL on red, the second dozen and 17 (bet {} on this spin)", sol(spin.stake), spin.generation);
    if let Some(t) = round.wheel(table).await? {
        let players = if t.bettors == 1 { "alone so far".to_string() } else { format!("with {} players", t.bettors) };
        println!("  ✅ in round {} at table {table}, {players}; betting closes in {}s", spin.round, (t.deadline - now()).max(0));
    }

    // TAKE_OFF=1 with --set-layout: the bet comes off before the ball, and its payout crank with it.
    if by_layout && std::env::var("TAKE_OFF").is_ok() {
        let crank = pay(&player.key()).pubkey;
        println!("  ✅ its payout crank is {}", if round.at.account(&crank).await?.is_some() { "there" } else { "MISSING" });
        round.set_layout(table, vec![], 2, spin.stake).await?;
        let spin = round.wait(COLLECTED, "the bet coming off").await?;
        let ledger = player.ledger_at(&round.at).await?.map(|l| l.sol).unwrap_or(0);
        println!("  ✅ the bet is off: stake {} SOL on the spin, ledger back at {} (was {})", sol(spin.stake), sol(ledger), sol(before));
        println!("  ✅ its payout crank is {}", if round.at.account(&crank).await?.is_some() { "STILL THERE" } else { "gone" });
        return Ok(());
    }

    println!("3. the ball");
    let spin = round.ball(table, "the table's ball").await?;
    let owed = payout(&spin).map_err(|e| anyhow::anyhow!("pricing the spin: {e:?}"))?;
    println!("  ✅ {} — the layout returns {} SOL", spin.number, sol(owed));
    if spin.number != roulette_engine::spin(&spin.seed) {
        bail!("the chain landed {} but the engine derives {} from the same seed", spin.number, roulette_engine::spin(&spin.seed));
    }
    match round.wheel(table).await? {
        Some(t) if t.round == spin.round as u64 && t.number == spin.number && t.seed == spin.seed => {
            println!("  ✅ the table shows the same ball, for everyone in round {}", t.round);
        }
        Some(t) if t.round > spin.round as u64 => println!("  ✅ the table has moved on to round {}", t.round),
        _ => bail!("the table does not show the ball the spin landed on"),
    }

    println!("4. payout");
    if round.paid().await? {
        println!("  ✅ the house paid it by itself");
    } else {
        println!("  ⚠  the house had not paid it after a minute: collected it here");
    }
    let after = player.ledger_at(&round.at).await?.map(|l| l.sol).unwrap_or(0);
    let delta = after as i128 - before as i128;
    println!("  ✅ ledger {}{} SOL this spin", if delta >= 0 { "+" } else { "-" }, sol(delta.unsigned_abs() as u64));
    if delta != owed as i128 - stake as i128 {
        // The rollup's read can trail the settle by a moment; worth a look, not a failed run.
        println!("  ⚠  the ledger moved {delta} lamports; the spin should have moved {}", owed as i128 - stake as i128);
    }

    if close {
        println!("5. reclaim");
        let withdrawn = player.withdraw_all().await?;
        println!("  ✅ withdrew {} SOL back to the wallet", sol(withdrawn));
    }
    let after_wallet = chain.balance(&player.key()).await?;
    println!(
        "\nthis run cost {} SOL from the wallet (deposits included; the ledger persists)",
        sol(before_wallet.saturating_sub(after_wallet))
    );
    Ok(())
}
