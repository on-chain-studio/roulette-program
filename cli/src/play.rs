//! One real spin on devnet, end to end, the way a browser client plays one: the player's ledger
//! funded and in session on the rollup, a session key signing every move, the layout settled onto
//! the spin, the ball revealed, and the collect that pays it.

use anyhow::{bail, Result};
use casino_core::ids::{PERMISSION_PROGRAM, VAULT_PROGRAM, VRF_PROGRAM};
use casino_core::permission;
use casino_ops::magicblock::{EPHEMERAL_VAULT, MAGIC_CONTEXT, MAGIC_PROGRAM, SLOT_HASHES, VRF_EPHEMERAL_QUEUE};
use casino_ops::vault::{self, SYSTEM_PROGRAM};
use casino_ops::{sol, Chain, Endpoint, Instruction, Keypair, Player, Pubkey, Signer, Treasury};
use roulette::instructions::request_bet::{PlaceBet, RequestBet};
use roulette::instructions::request_collect::payout;
use roulette::instructions::resolve_bet::ResolveBet;
use roulette::instructions::resolve_collect::ResolveCollect;
use roulette::state::config::TableConfig;
use roulette::state::spin::{self, Spin, SpinStatus};
use roulette_engine::{DOZEN, RED_BET, STRAIGHT};

use crate::{analytics, config, generated, house, identity, spin_of, Roulette};

const BOUGHT: u64 = SpinStatus::Bought as u64;
const ROLLED: u64 = SpinStatus::Rolled as u64;
const COLLECTED: u64 = SpinStatus::Collected as u64;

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
}

impl Round<'_, '_> {
    fn user(&self) -> Pubkey {
        self.player.key()
    }

    async fn spin(&self) -> Result<Option<Spin>> {
        let account = self.at.account(&spin_of(&self.user())).await?;
        Ok(account.and_then(|a| casino_ops::decode::<Spin>(&a.data)).filter(|s| s.discriminator == spin::DISCRIMINATOR))
    }

    async fn wait(&self, status: u64, label: &str) -> Result<Spin> {
        self.player.until(label, async || Ok(self.spin().await?.filter(|s| s.status == status))).await
    }

    async fn bet(&self, table: u64, bets: Vec<PlaceBet>) -> Result<()> {
        let (user, session) = (self.user(), self.player.session.pubkey());
        let request = built(generated::Roulette::request_bet_instruction(
            session, user, config(), house(), self.player.receipt(), EPHEMERAL_VAULT, MAGIC_PROGRAM, VAULT_PROGRAM,
            Treasury::house::<Roulette>().ledger, MAGIC_CONTEXT, RequestBet { table_id: table, bets: bets.clone() },
        ))?;
        // The spin's permission rides along: the settle callback makes the spin private to the
        // wallet the moment it carries a layout. No floor station follows it: this player is not
        // seated, so the bet clears any observer an earlier one left.
        let resolve = built(generated::Roulette::resolve_bet_instruction(
            self.player.receipt(), vault::authority(), config(), house(), spin_of(&user), EPHEMERAL_VAULT, MAGIC_PROGRAM,
            analytics(), permission::address(&spin_of(&user)), PERMISSION_PROGRAM, [],
            ResolveBet { human: user, table_id: table, consenter: session, bets },
        ))?;
        self.player.play(&self.at, &[request, self.player.settle::<Roulette>(resolve)]).await?;
        Ok(())
    }

    /// Asks the oracle for the ball and waits for it to land. Permissionless and retryable, and its
    /// own transaction, so a VRF request that fails unwinds nothing paid for.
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
        let resolve = built(generated::Roulette::resolve_collect_instruction(
            self.player.receipt(), vault::authority(), house(), spin_of(&user), EPHEMERAL_VAULT, MAGIC_PROGRAM, analytics(),
            ResolveCollect { human: user },
        ))?;
        self.player.play(&self.at, &[request, self.player.settle::<Roulette>(resolve)]).await?;
        self.wait(COLLECTED, "the spin collected").await.map(|_| ())
    }

    /// Finishes a spin an earlier run left behind; collecting it is the only way to bet again.
    /// Nothing is left to decide on a roulette spin, so any key may play it out.
    async fn finish_leftover(&self) -> Result<bool> {
        let Some(spin) = self.spin().await? else { return Ok(false) };
        if spin.status == COLLECTED {
            return Ok(false);
        }
        if spin.status != ROLLED {
            self.reveal("the leftover spin").await?;
        }
        self.collect().await?;
        Ok(true)
    }
}

pub async fn play(chain: &Chain, wallet: &Keypair, table: u64, close: bool) -> Result<()> {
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
    let round = Round { player: &player, at: player.rollup().await? };

    println!("2. bet");
    if round.finish_leftover().await? {
        println!("  ✅ collected a leftover spin from an earlier run");
    }
    let before = player.ledger_at(&round.at).await?.map(|l| l.sol).unwrap_or(0);
    round.bet(table, bets).await?;
    let spin = round.wait(BOUGHT, "the stake settling").await?;
    println!("  ✅ {} SOL on red, the second dozen and 17 (bet {} on this spin)", sol(spin.stake), spin.generation);

    println!("3. the ball");
    let spin = round.reveal("the ball").await?;
    let owed = payout(&spin).map_err(|e| anyhow::anyhow!("pricing the spin: {e:?}"))?;
    println!("  ✅ {} — the layout returns {} SOL", spin.number, sol(owed));
    if spin.number != roulette_engine::spin(&spin.seed) {
        bail!("the chain landed {} but the engine derives {} from the same seed", spin.number, roulette_engine::spin(&spin.seed));
    }

    println!("4. collect");
    round.collect().await?;
    let after = player.ledger_at(&round.at).await?.map(|l| l.sol).unwrap_or(0);
    let delta = after as i128 - before as i128;
    println!("  ✅ collected. ledger {}{} SOL this spin", if delta >= 0 { "+" } else { "-" }, sol(delta.unsigned_abs() as u64));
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
