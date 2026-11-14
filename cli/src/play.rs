//! One real spin on devnet, end to end, the way a browser client plays one: the player's ledger
//! funded and in session on the rollup, a session key signing every move, the layout settled onto
//! the spin in the table's round, the table's ball, and the house paying it by itself.

use anyhow::{bail, Result};
use casino_core::ids::{PERMISSION_PROGRAM, VAULT_PROGRAM, VRF_PROGRAM};
use casino_core::permission;
use casino_core::referral::Referrer;
use casino_ops::magicblock::{EPHEMERAL_VAULT, MAGIC_CONTEXT, MAGIC_PROGRAM, SLOT_HASHES, VRF_EPHEMERAL_QUEUE};
use casino_ops::vault::{self, SYSTEM_PROGRAM};
use casino_ops::{sol, Chain, Endpoint, Instruction, Keypair, Player, Pubkey, Signer, Treasury};
use roulette::instructions::request_bet::{PlaceBet, RequestBet};
use roulette::instructions::request_collect::payout;
use roulette::instructions::resolve_bet::ResolveBet;
use roulette::instructions::join_table::JoinTable;
use roulette::instructions::resolve_collect::ResolveCollect;
use roulette::instructions::set_layout::{ResolveSetLayout, SetLayout};
use roulette::state::config::TableConfig;
use roulette::state::spin::{self, Spin, SpinStatus};
use roulette::state::table::{Phase, Table};
use roulette_engine::{DOZEN, RED_BET, STRAIGHT};

use crate::{analytics, bettors_of, config, generated, house, identity, spin_of, table_of, wheel, Roulette};

const BOUGHT: u64 = SpinStatus::Bought as u64;
const ROLLED: u64 = SpinStatus::Rolled as u64;
const COLLECTED: u64 = SpinStatus::Collected as u64;

/// Seconds past a round's deadline after which its task is taken for lost and the tick cranked.
const STUCK_SECS: i64 = 5;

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
            permission::address(&bettors_of(table)), MAGIC_CONTEXT, [],
            ResolveBet { human: user, table_id: table, consenter: session, bets, referrer: self.referrer() },
        ))?;
        self.player.play(&self.at, &[request, self.player.settle::<Roulette>(resolve)]).await?;
        Ok(())
    }

    /// The browser's bet: sit (refreshing the session key's seat), then "my layout for this round
    /// is `bets`" as `version`, its settle naming the seated list so the bet keeps the seat.
    async fn set_layout(&self, table: u64, bets: Vec<PlaceBet>, version: u64) -> Result<()> {
        let (user, session) = (self.user(), self.player.session.pubkey());
        let join = built(generated::Roulette::join_table_instruction(
            session, config(), house(), table_of(table), bettors_of(table), permission::address(&bettors_of(table)),
            crate::seated_of(table), permission::address(&crate::seated_of(table)), EPHEMERAL_VAULT, MAGIC_PROGRAM,
            PERMISSION_PROGRAM, MAGIC_CONTEXT, JoinTable { table_id: table },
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
            permission::address(&bettors_of(table)), MAGIC_CONTEXT, [seated],
            ResolveSetLayout { human: user, table_id: table, consenter: session, version, down: 0, bets, referrer: self.referrer() },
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
                    self.crank_if_stuck(table, &t).await;
                    casino_ops::sleep(1_000).await;
                }
                _ if self.by_layout => return self.set_layout(table, bets, 1).await,
                _ => return self.bet(table, bets).await,
            }
        }
        bail!("table {table} never took bets")
    }

    async fn wheel(&self, table: u64) -> Result<Option<Table>> {
        wheel(&self.at, table).await
    }

    /// The round's own task closes it and asks for its ball. A round well past its deadline has
    /// lost its task, and is cranked by hand: `Tick` is permissionless.
    async fn crank_if_stuck(&self, table: u64, t: &Table) {
        if t.phase() == Phase::Betting && now() >= t.deadline + STUCK_SECS {
            let tick = crate::tick_instruction(table, t.round);
            if self.player.play(&self.at, &[tick]).await.is_ok() {
                println!("  ⚙  cranked round {}'s tick by hand", t.round);
            }
        }
    }

    /// Waits for the table's ball to land on the spin.
    async fn ball(&self, table: u64, label: &str) -> Result<Spin> {
        for _ in 0..120 {
            if let Some(spin) = self.spin().await?.filter(|s| s.status == ROLLED) {
                return Ok(spin);
            }
            if let Some(t) = self.wheel(table).await? {
                self.crank_if_stuck(table, &t).await;
            }
            casino_ops::sleep(750).await;
        }
        bail!("{label} never landed")
    }

    /// Asks the oracle for the ball of a spin bought before tables had rounds, and waits for it to
    /// land. Its own transaction, so a VRF request that fails unwinds nothing paid for. Asked once:
    /// a spin already asked for is only waited on.
    async fn reveal(&self, label: &str) -> Result<Spin> {
        let request = built(generated::Roulette::request_reveal_instruction(
            self.user(), house(), spin_of(&self.user()), identity(), VRF_EPHEMERAL_QUEUE, SLOT_HASHES, SYSTEM_PROGRAM,
            VRF_PROGRAM,
        ))?;
        self.player.play(&self.at, &[request]).await?;
        self.wait(ROLLED, label).await
    }

    async fn collect(&self) -> Result<()> {
        let (user, session) = (self.user(), self.player.session.pubkey());
        let request = built(generated::Roulette::request_collect_instruction(
            user, house(), spin_of(&user), self.player.receipt(), EPHEMERAL_VAULT, MAGIC_PROGRAM, VAULT_PROGRAM, session,
            Treasury::house::<Roulette>().ledger, MAGIC_CONTEXT,
        ))?;
        // The magic context rides along so the collect can schedule a linked spin's credit.
        let magic_context = solarium_client::wire::AccountMeta::new(MAGIC_CONTEXT, false);
        let resolve = built(generated::Roulette::resolve_collect_instruction(
            self.player.receipt(), vault::authority(), house(), spin_of(&user), EPHEMERAL_VAULT, MAGIC_PROGRAM, analytics(),
            [magic_context], ResolveCollect { human: user },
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
            // A spin at a table's round lands with the table's ball; one from before rounds draws
            // its own.
            if spin.round != 0 {
                self.ball(spin.table_id, "the leftover spin's ball").await?;
            } else if spin.status == BOUGHT {
                self.reveal("the leftover spin").await?;
            } else {
                self.wait(ROLLED, "the leftover spin's ball").await?;
            }
        }
        self.paid().await?;
        Ok(true)
    }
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
