//! `roulette-ops`: Roulette, operated. Every instruction of the game is built by the client
//! Solarium generates from the program's `#[program]` block, and every account is read by casting
//! its bytes into the program's own state types. What every game's tooling shares is `casino-ops`.
//!
//! ```text
//! roulette-ops setup           initialize, open + float the house ledger, delegate
//! roulette-ops initialize      re-run initialize alone (grows an analytics account left short)
//! roulette-ops publish         write scripts/tables.json onto the shelf
//! roulette-ops verify          read every table back: must match the sheet exactly
//! roulette-ops play [table]    one real spin end to end on devnet, in the table's round
//! roulette-ops status | shelf | analytics | spin [player] | table [id]
//! roulette-ops tick [id]       crank a table's round by hand (permissionless)
//! roulette-ops referral [wallet]        a player's referral: who referred them, what they are owed
//! roulette-ops claim-referral <wallet>   the house pays what the wallet is owed as a referrer
//! roulette-ops add-caller <key> --treasury house | --seed analytics
//! roulette-ops seated-permission [id]   a table's seated list's permission up to the program's members
//! roulette-ops sync-analytics-permission   the analytics permission back to the program's list
//! roulette-ops upgrade-permissions [player] a spin's permission up to the program's members
//! ```
//!
//! Devnet unless `--mainnet`; the TEE unless `--public`; the admin key is `--keypair`,
//! `$CASINO_ADMIN_KEYPAIR` or the Solana CLI's.

mod play;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use casino_core::ids::PERMISSION_PROGRAM;
use casino_core::permission;
use casino_ops::magicblock::{EPHEMERAL_VAULT, MAGIC_CONTEXT, MAGIC_PROGRAM};
use casino_ops::ops::Setup;
use casino_ops::vault::SYSTEM_PROGRAM;
use casino_ops::{keys, lamports, short, sol, AdminCommand, Chain, Game, Instruction, Net, Ops, Pubkey, Signer};
use casino_core::referral::{self, Counters, Referral};
use casino_ops::Player;
use clap::{Parser, Subcommand};
use roulette::instructions::close_spin::CloseSpin;
use roulette::instructions::initialize::Initialize;
use roulette::instructions::join_table::JoinTable;
use roulette::instructions::leave_table::LeaveTable;
use roulette::instructions::set_table::SetTable;
use roulette::state::analytics::{self as analytics_state, Analytics, Intake};
use roulette::state::config::{TableConfig, SHOWN_IN_ARCADE, SHOWN_IN_CASINO};
use roulette::instructions::tick::Tick;
use roulette::state::spin::{self, Spin, NO_NUMBER};
use roulette::state::table::{self as table_state, Phase, Table as RoundTable};
use serde::Deserialize;

mod generated {
    solarium_client::generate_client!("roulette");
}

pub use generated::Roulette;

casino_ops::admin_instructions!(Roulette, grow_config, add_caller);

impl Game for Roulette {
    type Program = roulette::Roulette;
    const NAME: &'static str = "roulette";
    /// The house pays inside the rollup — each spin's rent and its VRF request — and the analytics
    /// are written by the settle callbacks there.
    const ON_ROLLUP: &'static [&'static [u8]] = &[b"house", b"analytics"];
    const SHELF_ITEM: Option<usize> = Some(size_of::<TableConfig>());
    const LOCAL_BUILD: Option<&'static str> = Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/deploy/roulette.so"));
}

fn pda(seeds: &[&[u8]]) -> Pubkey {
    Pubkey::find_program_address(seeds, &roulette::ID).0
}
pub fn config() -> Pubkey {
    pda(&[b"config"])
}
pub fn house() -> Pubkey {
    pda(&[b"house"])
}
pub fn analytics() -> Pubkey {
    pda(&[b"analytics"])
}
pub fn identity() -> Pubkey {
    pda(&[b"identity"])
}
pub fn spin_of(user: &Pubkey) -> Pubkey {
    pda(&[b"spin", user.as_ref()])
}
/// The wheel at table `id`: public.
pub fn table_of(id: u64) -> Pubkey {
    pda(&[b"table", &id.to_le_bytes()])
}
/// The spins in table `id`'s round: private.
pub fn bettors_of(id: u64) -> Pubkey {
    pda(&[b"bettors", &id.to_le_bytes()])
}
/// Who is seated at table `id`: private.
pub fn seated_of(id: u64) -> Pubkey {
    pda(&[b"seated", &id.to_le_bytes()])
}

/// The table's wheel as the rollup has it; `None` before its first bet.
pub async fn wheel(at: &casino_ops::Endpoint, id: u64) -> Result<Option<RoundTable>> {
    let Some(account) = at.account(&table_of(id)).await? else { return Ok(None) };
    Ok(casino_ops::decode::<RoundTable>(&account.data).filter(|t| t.discriminator == table_state::DISCRIMINATOR))
}

/// Table `id`'s `Tick` for `round`, on the accounts its task names but its executor, and naming no
/// deadline: a hand crank, which acts only once the clock is past the table's deadline.
pub fn tick_instruction(id: u64, round: u64) -> Instruction {
    built(generated::Roulette::tick_instruction(
        table_of(id), bettors_of(id), house(), MAGIC_CONTEXT, MAGIC_PROGRAM, identity(), roulette::constants::ORACLE_QUEUE,
        roulette::constants::SLOT_HASHES, SYSTEM_PROGRAM, casino_core::ids::VRF_PROGRAM,
        vec![casino_ops::AccountMeta::new_readonly(seated_of(id), false)], Tick { round, deadline: None },
    ))
    .expect("the tick's accounts are all given")
}

/// One table as the sheet writes it.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
struct Table {
    name: String,
    mint: String,
    step: u64,
    min_bet: u64,
    max_bet: u64,
    max_payout: u64,
    #[serde(default)]
    shown_in: Vec<String>,
}

#[derive(Deserialize, Debug)]
struct Sheet {
    tables: Vec<Table>,
}

impl Table {
    fn set_table(&self, index: u8) -> Result<SetTable> {
        let mint: Pubkey = self.mint.parse().map_err(|e| anyhow::anyhow!("{}: the mint {} is not a key: {e:?}", self.name, self.mint))?;
        let mut shown_in = 0;
        for place in &self.shown_in {
            shown_in |= match place.as_str() {
                "arcade" => SHOWN_IN_ARCADE,
                "casino" => SHOWN_IN_CASINO,
                other => bail!("{}: shown in an unknown front end, {other}", self.name),
            };
        }
        Ok(SetTable {
            index,
            step: self.step,
            min_bet: self.min_bet,
            max_bet: self.max_bet,
            max_payout: self.max_payout,
            // The System Program's key in the sheet is the all-zero mint: native SOL.
            mint: mint.to_bytes(),
            shown_in,
        })
    }

    /// The bytes the program writes for this table — the program's own builder, checked by the
    /// program's own rules first.
    fn built(&self, index: u8) -> Result<TableConfig> {
        let set = self.set_table(index)?;
        set.validate().map_err(|e| anyhow::anyhow!("{}: the program would refuse it ({e:?})", self.name))?;
        Ok(set.build_for_test())
    }
}

fn sheet_path() -> &'static str {
    concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/tables.json")
}

fn load(path: &Path) -> Result<Vec<Table>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(serde_json::from_str::<Sheet>(&text).with_context(|| format!("{} is not a table sheet", path.display()))?.tables)
}

/// Every field of a table on chain that differs from the one wanted.
fn differences(chain: &TableConfig, want: &TableConfig) -> Vec<String> {
    let mut out = Vec::new();
    let mut check = |name: &str, got: String, wanted: String| {
        if got != wanted {
            out.push(format!("{name}: chain {got}, sheet {wanted}"));
        }
    };
    check("chip", sol(chain.step), sol(want.step));
    check("minimum", sol(chain.min_bet), sol(want.min_bet));
    check("maximum", sol(chain.max_bet), sol(want.max_bet));
    check("max payout", sol(chain.max_payout), sol(want.max_payout));
    check("shown in", chain.shown_in.to_string(), want.shown_in.to_string());
    check("mint", short(Pubkey::new_from_array(chain.mint)), short(Pubkey::new_from_array(want.mint)));
    if out.is_empty() && bytemuck::bytes_of(chain) != bytemuck::bytes_of(want) {
        out.push("bytes differ outside the named fields".into());
    }
    out
}

#[derive(Parser)]
#[command(name = "roulette-ops", about = "Operates Roulette through its generated client")]
struct Cli {
    #[command(flatten)]
    net: Net,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Stands the program up: initialize, open and float the house ledger, fund the house PDA,
    /// delegate the house, the analytics and the house ledger. Idempotent.
    Setup {
        /// SOL of payout float on the house ledger. The sheet's largest `maxPayout` is what one
        /// unlucky spin can cost.
        #[arg(long, default_value_t = 2.0)]
        float: f64,
        /// SOL on the house PDA, its payer inside the rollup: spin rent and a VRF request per spin.
        #[arg(long, default_value_t = 0.1)]
        house_fund: f64,
        #[arg(long, default_value_t = 8)]
        slots: u16,
    },
    /// Admin: re-runs initialize on basenet, whatever `setup` finds. Idempotent — the shelf is
    /// never shrunk — and how an analytics account from before the per-mint stakes is grown to
    /// hold them, once it is home (`undelegate-pda analytics` first, `delegate-pda analytics`
    /// after).
    Initialize,
    /// Publishes the shelf from the table sheet, one table per transaction. A table already on
    /// chain byte for byte is left alone.
    Publish {
        #[arg(long)]
        sheet: Option<PathBuf>,
        #[arg(long)]
        force: bool,
    },
    /// Reads every table off the chain and compares it, byte for byte, with the sheet.
    Verify {
        #[arg(long)]
        sheet: Option<PathBuf>,
    },
    /// The shelf as published.
    Shelf,
    /// The lifetime counters, live off the rollup (the admins may read them there).
    Analytics,
    /// A player's spin on the rollup; the admin's by default. Private: only that player — or the
    /// admin playing as them — can read it there.
    Spin { player: Option<String> },
    /// A table's wheel on the rollup: its round, whether it takes bets and until when, its ball
    /// and the numbers before it. Public.
    Table {
        #[arg(default_value_t = 0)]
        id: u64,
    },
    /// Cranks a table's round by hand, for a round whose own task has run out: closes the betting
    /// past its deadline, or asks for a ball that has not landed. Permissionless; does nothing
    /// to a round that does not need it. Rollup.
    Tick {
        #[arg(default_value_t = 0)]
        id: u64,
    },
    /// Admin: drops a stranded spin and returns its rent to the house. A spin whose player is
    /// owed referral earnings is refused: those are claimed instead, and it closes once paid. Rollup.
    CloseSpin { player: String },
    /// A player's referral section: who referred them, and what they are owed and have earned as
    /// a referrer. Read as the player — a spin is private to them on the TEE — the admin by default.
    Referral { wallet: Option<PathBuf> },
    /// Asks the house to pay what this wallet is owed as a referrer into its ledger; the wallet signs.
    ClaimReferral { wallet: PathBuf },
    /// Admin: rewrites the analytics permission to exactly the members the program names — the
    /// program, the vault, the analytics readers and the casino floor — dropping anyone else.
    /// Sent wherever the permission lives; a no-op once it already matches.
    SyncAnalyticsPermission,
    /// Brings a player's spin permission up to the members the program names, keeping the ones
    /// it has. Permissionless; rollup. The admin's spin by default.
    UpgradePermissions { player: Option<String> },
    /// Brings table `id`'s seated list's permission up to the members the program names — the
    /// vault and the casino floor, which a list made before the floor seated players lacks, so the
    /// rollup refuses the floor's `SeatPlayer` over it. `add-caller --seed` takes one seed and
    /// updates a basenet permission; this list's is ephemeral and keyed by `["seated", id]`. So the
    /// admin sits down and gets up in one transaction: `JoinTable` upgrades the permission in
    /// place, `LeaveTable` takes the admin off again. A still wheel starts a round by it, which
    /// stops again after its ball with nobody seated. Rollup; a permission already up to date is
    /// left as it is.
    SeatedPermission {
        #[arg(default_value_t = 0)]
        id: u64,
    },
    /// Plays one real spin end to end at the shelf's table at this index: a small layout across
    /// red, a dozen and a straight-up, in the table's round (opening one if none is open), the
    /// table's ball, and the collect.
    Play {
        #[arg(default_value_t = 0)]
        table: u64,
        /// Bring the ledger home and withdraw it to the wallet afterwards.
        #[arg(long)]
        close: bool,
        /// Play as this keypair rather than the admin.
        #[arg(long)]
        wallet: Option<PathBuf>,
        /// Bet as the browser does: sit, then `SetLayout` with the seated list on its settle.
        #[arg(long)]
        set_layout: bool,
        /// A referral code: the referrer's player account in any game, as `referral` prints it.
        /// Read only while the player's spin is not linked yet.
        #[arg(long)]
        referrer: Option<Pubkey>,
    },
    #[command(flatten)]
    Admin(AdminCommand),
}

fn key(text: &str) -> Result<Pubkey> {
    text.parse().map_err(|e| anyhow::anyhow!("{text} is not a key: {e:?}"))
}

fn built(result: solarium_client::result::Result<Instruction>) -> Result<Instruction> {
    result.map_err(|e| anyhow::anyhow!("{e}"))
}

/// The shelf's published count and every slot it has room for.
async fn shelf(chain: &Chain) -> Result<(u64, Vec<TableConfig>)> {
    let account = chain.account(&config()).await?.context("no config on chain — run `setup`")?;
    let (header, items) = casino_ops::shelf::<TableConfig>(&account.data).context("the config is not a shelf")?;
    Ok((header.count, items))
}

/// Every table the shelf publishes, read off basenet (the config is never delegated).
pub async fn tables_on_chain(chain: &Chain) -> Result<Vec<TableConfig>> {
    let (count, items) = shelf(chain).await?;
    Ok(items.into_iter().take(count as usize).collect())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let chain = Chain::new(&cli.net)?;
    let admin = chain.admin.pubkey();
    match cli.command {
        Command::Setup { float, house_fund, slots } => {
            let initialize = built(generated::Roulette::initialize_instruction(
                admin, config(), house(), analytics(), permission::address(&analytics()), PERMISSION_PROGRAM, SYSTEM_PROGRAM,
                // A fresh shelf: tables come from `publish`.
                Initialize { table_count: 0 },
            ))?;
            let plan = Setup { initialize, slots: vec![slots], public: vec![], house_fund: lamports(house_fund), float: lamports(float) };
            Ops::<Roulette>::new(&chain).setup(plan).await
        }
        Command::Initialize => {
            let ix = built(generated::Roulette::initialize_instruction(
                admin, config(), house(), analytics(), permission::address(&analytics()), PERMISSION_PROGRAM, SYSTEM_PROGRAM,
                Initialize { table_count: 0 },
            ))?;
            let signature = chain.base.send(&[ix], &[&chain.admin]).await?;
            let size = chain.base.account(&analytics()).await?.map_or(0, |a| a.data.len());
            println!("✅ initialized: {}  (analytics is {size} bytes; {} holds the per-mint stakes)", short(signature), Analytics::WITH_INTAKE);
            Ok(())
        }
        Command::Publish { sheet, force } => {
            let tables = load(&sheet.unwrap_or_else(|| sheet_path().into()))?;
            let (_, slots) = shelf(&chain).await?;
            if tables.len() > slots.len() {
                bail!("the shelf has room for {} tables and the sheet has {}: `grow-shelf {}` first", slots.len(), tables.len(), tables.len() - slots.len());
            }
            for (index, table) in tables.iter().enumerate() {
                let want = table.built(index as u8)?;
                if !force && bytemuck::bytes_of(&slots[index]) == bytemuck::bytes_of(&want) {
                    println!("  ⏭  {index} {:<10} already published", table.name);
                    continue;
                }
                let ix = built(generated::Roulette::set_table_instruction(admin, config(), table.set_table(index as u8)?))?;
                let signature = chain.base.send(&[ix], &[&chain.admin]).await?;
                println!(
                    "  ✅ {index} {:<10} chip {} SOL, {}–{} SOL a spot, pays at most {} SOL  {}",
                    table.name, sol(table.step), sol(table.min_bet), sol(table.max_bet), sol(table.max_payout), short(signature)
                );
            }
            println!("shelf: {} tables published", shelf(&chain).await?.0);
            Ok(())
        }
        Command::Verify { sheet } => {
            let tables = load(&sheet.unwrap_or_else(|| sheet_path().into()))?;
            let (count, slots) = shelf(&chain).await?;
            let mut bad = 0;
            for index in 0..tables.len().max(count as usize) {
                match tables.get(index) {
                    None => {
                        bad += 1;
                        println!("  ❌ table {index} is on chain but not in the sheet");
                    }
                    Some(table) if index as u64 >= count => {
                        bad += 1;
                        println!("  ❌ {} is in the sheet but not published", table.name);
                    }
                    Some(table) => {
                        let out = differences(&slots[index], &table.built(index as u8)?);
                        println!("table {index} — {}{}", table.name, if out.is_empty() { "" } else { "  DIFFERS" });
                        for line in &out {
                            println!("  ❌ {line}");
                        }
                        bad += out.len();
                    }
                }
            }
            if bad > 0 {
                bail!("{bad} mismatch(es) — republish with `roulette-ops publish`");
            }
            println!("\n✅ the chain matches the sheet exactly");
            Ok(())
        }
        Command::Shelf => {
            let (count, slots) = shelf(&chain).await?;
            for (index, t) in slots.iter().take(count as usize).enumerate() {
                println!(
                    "{index}  chip {} SOL  {}–{} SOL a spot  pays at most {} SOL",
                    sol(t.step), sol(t.min_bet), sol(t.max_bet), sol(t.max_payout)
                );
            }
            println!("({count} published, room for {})", slots.len());
            Ok(())
        }
        Command::Analytics => {
            let live = chain.live(&analytics(), &chain.admin).await?;
            let a = live
                .account
                .as_ref()
                .and_then(|a| casino_ops::decode::<Analytics>(&a.data))
                .filter(|a| a.discriminator == analytics_state::DISCRIMINATOR)
                .context("no analytics — run `setup`")?;
            println!("analytics {}  —  {}{}\n", analytics(), chain.describe(&live.place), if live.stale { " (basenet's copy)" } else { "" });
            println!("  taken in    {} SOL", sol(a.lamports_in));
            // The per-mint stakes, on an account made (or grown) since they existed.
            let intake = live.account.as_ref().and_then(|account| account.data.get(Analytics::SIZE..)).and_then(casino_ops::decode::<Intake>);
            match intake {
                Some(intake) => {
                    for row in intake.stakes.iter().filter(|row| row.amount > 0 && row.mint != [0; 32]) {
                        println!("  taken in    {} {}", short(Pubkey::new_from_array(row.mint)), row.amount);
                    }
                }
                None => println!("  (no per-mint stakes on this account yet: see the README to grow it)"),
            }
            let per = |counts: &[u64]| {
                let lines: Vec<String> = counts.iter().enumerate().filter(|(_, n)| **n > 0).map(|(i, n)| format!("#{i}×{n}")).collect();
                if lines.is_empty() { "none".to_string() } else { lines.join("  ") }
            };
            println!("  spins       {}", per(&a.spins_placed));
            println!("  collected   {}", per(&a.spins_collected));
            for row in a.payouts.iter().filter(|row| row.amount > 0) {
                let name = if row.mint == [0; 32] { "SOL".to_string() } else { short(Pubkey::new_from_array(row.mint)) };
                println!("  paid out    {name} {}", if row.mint == [0; 32] { sol(row.amount) } else { row.amount.to_string() });
            }
            let mut data = live.account.as_ref().map(|account| account.data.clone()).unwrap_or_default();
            match referral::counters(&mut data, Analytics::WITH_INTAKE) {
                Some(c) => print_counters(c),
                None => println!("  referrals   not counted yet — `undelegate-pda analytics`, `initialize`, `delegate-pda analytics`"),
            }
            Ok(())
        }
        Command::Spin { player } => {
            let user = player.map(|p| key(&p)).transpose()?.unwrap_or(admin);
            let rollup = chain.rollup().await?;
            let Some(account) = rollup.account(&spin_of(&user)).await? else {
                println!("no spin for {user} (or not one this key may read)");
                return Ok(());
            };
            let s = casino_ops::decode::<Spin>(&account.data).filter(|s| s.discriminator == spin::DISCRIMINATOR).context("not a spin")?;
            let status = ["bought", "requested", "rolled", "collected"].get(s.status as usize).copied().unwrap_or("?");
            let number = if s.number == NO_NUMBER { "–".to_string() } else { s.number.to_string() };
            let round = if s.round == 0 { "its own ball (before rounds)".to_string() } else { format!("round {}", s.round) };
            println!("spin {}  of {}", spin_of(&user), Pubkey::new_from_array(s.user));
            println!("  table {}  {round}  status {status}  bet {}  stake {} SOL  {} bets  ball {number}", s.table_id, s.generation, sol(s.stake), s.count);
            // The casino floor's view, on a spin bet on since the trailer.
            match casino_core::observe::Observable::read(&account.data) {
                Some(t) => {
                    let shown = ["idle", "pending", "result", "settled"].get(t.status as usize).copied().unwrap_or("?");
                    let observer = if t.observer == [0; 32] { "nobody".to_string() } else { Pubkey::new_from_array(t.observer).to_string() };
                    println!("  floor {shown}  bet {}  table {}  watched by {observer}", t.generation, t.config_id);
                    let ball = if t.result[32] == NO_NUMBER { "–".to_string() } else { t.result[32].to_string() };
                    println!("        staked {} SOL in {} bets  ball {ball}  paid {} SOL", sol(t.stake), t.bet[0], sol(t.paid));
                }
                None => println!("  floor –  (no trailer at this layout yet: the next bet adds it)"),
            }
            Ok(())
        }
        Command::Table { id } => {
            let rollup = chain.rollup().await?;
            let Some(t) = wheel(&rollup, id).await? else {
                println!("no wheel at table {id} yet: its first bet makes it");
                return Ok(());
            };
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() as i64;
            let phase = match t.phase() {
                Phase::Landed if t.round == 0 => "no round yet".to_string(),
                Phase::Landed => format!("round {} landed {}s ago; the next bet opens round {}", t.round, now - t.landed_at, t.round + 1),
                Phase::Betting => format!("round {} taking bets for {}s more", t.round, t.deadline - now),
                Phase::Spinning => format!("round {}: the ball is in the air, {}s since the betting closed", t.round, now - t.closed_at as i64),
            };
            println!("table {id}  {}", table_of(id));
            println!("  {phase}, {} players in it", t.bettors);
            if t.number != NO_NUMBER {
                println!("  ball {}  by seed {}", t.number, t.seed.iter().map(|b| format!("{b:02x}")).collect::<String>());
            }
            let history: Vec<String> = t.history[..t.history_len as usize].iter().map(u8::to_string).collect();
            println!("  last numbers: {}", if history.is_empty() { "–".to_string() } else { history.join(" ") });
            Ok(())
        }
        Command::Tick { id } => {
            let rollup = chain.rollup().await?;
            let Some(t) = wheel(&rollup, id).await? else { bail!("no wheel at table {id} yet") };
            let signature = rollup.send(&[tick_instruction(id, t.round)], &[&chain.admin]).await?;
            let after = wheel(&rollup, id).await?.context("the wheel is gone")?;
            println!("✅ ticked round {} at table {id}: phase {:?} → {:?}  {}", t.round, t.phase(), after.phase(), short(signature));
            Ok(())
        }
        Command::CloseSpin { player } => {
            let user = key(&player)?;
            // A spin is private to its player on the TEE, so the admin cannot see one to check for
            // it: this sends, and the program refuses a spin that is not there.
            let rollup = chain.rollup().await?;
            let ix = built(generated::Roulette::close_spin_instruction(admin, house(), spin_of(&user), EPHEMERAL_VAULT, MAGIC_PROGRAM, analytics(), CloseSpin { user }))?;
            match rollup.send(&[ix], &[&chain.admin]).await {
                Ok(_) => println!("✅ the spin of {user} is closed, its rent back with the house"),
                // What a referrer is owed lives on their spin: it is paid out first, then closed.
                Err(e) if format!("{e:#}").contains(STILL_OWED) => {
                    let claim = built(generated::Roulette::claim_referral_instruction(admin, user, house(), spin_of(&user), MAGIC_CONTEXT, MAGIC_PROGRAM))?;
                    rollup.send(&[claim], &[&chain.admin]).await?;
                    println!("⏸  {user} is owed referral earnings: claimed — the house's task pays them; run close-spin again once it has");
                }
                Err(e) => return Err(e),
            }
            Ok(())
        }
        Command::Referral { wallet } => {
            let wallet = match wallet { Some(path) => keys::read(&path)?, None => chain.admin.insecure_clone() };
            let user = wallet.pubkey();
            let player = Player::new(&chain, &wallet, roulette::ID);
            let rollup = player.rollup().await?;
            let Some(account) = rollup.account(&spin_of(&user)).await? else {
                println!("no spin for {user}");
                return Ok(());
            };
            match (account.data.len() == Spin::OBSERVED_SIZE).then(|| Referral::read(&account.data, Spin::REFERRAL_AT)).flatten() {
                Some(r) => print_referral(&user, &spin_of(&user), &r),
                None => println!("the spin of {user} is from before referrals: its next bet adds the section"),
            }
            Ok(())
        }
        Command::ClaimReferral { wallet } => {
            let wallet = keys::read(&wallet)?;
            let player = Player::new(&chain, &wallet, roulette::ID);
            let user = wallet.pubkey();
            let at = player.rollup().await?;
            let ix = built(generated::Roulette::claim_referral_instruction(user, user, house(), spin_of(&user), MAGIC_CONTEXT, MAGIC_PROGRAM))?;
            at.send(&[ix], &[&wallet]).await?;
            println!("✅ claimed: the house's task pays {user} what it is owed");
            Ok(())
        }
        Command::SyncAnalyticsPermission => {
            let permission = permission::address(&analytics());
            let wanted: Vec<Pubkey> = roulette::constants::analytics_members();
            let ix = built(generated::Roulette::sync_analytics_permission_instruction(admin, analytics(), permission, PERMISSION_PROGRAM))?;
            let signature = match chain.holding(&permission, &chain.admin).await? {
                Some((_, there)) => there.send(&[ix], &[&chain.admin]).await?,
                None => chain.base.send(&[ix], &[&chain.admin]).await?,
            };
            println!("✅ the analytics permission names {}: {}", wanted.iter().map(|k| short(*k)).collect::<Vec<_>>().join(", "), short(signature));
            Ok(())
        }
        Command::UpgradePermissions { player } => {
            let user = player.map(|p| key(&p)).transpose()?.unwrap_or(admin);
            let spin = spin_of(&user);
            let ix = built(generated::Roulette::upgrade_permissions_instruction(
                user, spin, permission::address(&spin), house(), EPHEMERAL_VAULT, MAGIC_PROGRAM, PERMISSION_PROGRAM,
            ))?;
            let signature = chain.rollup().await?.send(&[ix], &[&chain.admin]).await?;
            println!("✅ the spin permission of {user} is up to date: {}", short(signature));
            Ok(())
        }
        Command::SeatedPermission { id } => {
            let join = built(generated::Roulette::join_table_instruction(
                admin, config(), house(), table_of(id), bettors_of(id), permission::address(&bettors_of(id)), seated_of(id),
                permission::address(&seated_of(id)), EPHEMERAL_VAULT, MAGIC_PROGRAM, PERMISSION_PROGRAM, MAGIC_CONTEXT,
                JoinTable { table_id: id },
            ))?;
            let leave = built(generated::Roulette::leave_table_instruction(admin, seated_of(id), LeaveTable { table_id: id }))?;
            let signature = chain.rollup().await?.send(&[join, leave], &[&chain.admin]).await?;
            let members: Vec<Pubkey> = roulette::utils::round::seated_members();
            println!("✅ table {id}'s seated permission names the program, {}: {}", members.iter().map(|k| short(*k)).collect::<Vec<_>>().join(", "), short(signature));
            Ok(())
        }
        Command::Play { table, close, wallet, set_layout, referrer } => {
            let wallet = match wallet {
                Some(path) => keys::read(&path)?,
                None => chain.admin.insecure_clone(),
            };
            play::play(&chain, &wallet, table, close, set_layout, referrer).await
        }
        Command::Admin(command) => command.run::<Roulette>(&chain).await,
    }
}

/// `StillOwed`: the spin's player has referral earnings to be paid before it may close.
const STILL_OWED: &str = "Custom(20)";

fn print_counters(c: &Counters) {
    println!("  referred    {} players  ·  unreferred {}", c.players_referred, c.players_unreferred);
    println!("  referrers   owed {} lamports  ·  earned {} lamports", c.owed, c.earned);
}

fn print_referral(user: &Pubkey, code: &Pubkey, r: &Referral) {
    match r.referrer() {
        Some(by) => println!("{user}  linked to the spin {by} since {}", r.since),
        None => println!("{user}  not referred"),
    }
    println!("  referral code: {code}");
    println!("  as a referrer: owed {} lamports, earned {} lamports", r.owed, r.earned);
}

#[cfg(test)]
mod tests {
    use super::*;
    use casino_ops::admin as shared;
    use casino_ops::Treasury;

    fn number(ix: &Instruction) -> u64 {
        u64::from_le_bytes(ix.data[..8].try_into().unwrap())
    }

    #[test]
    fn the_shared_instructions_carry_roulette_s_numbers() {
        let admin = Pubkey::new_from_array([1; 32]);
        let house = Treasury::house::<Roulette>();
        let validator = casino_ops::TEE_VALIDATOR;
        assert_eq!(number(&shared::delegate::<Roulette>(&admin, b"house", &validator).unwrap()), 2);
        assert_eq!(number(&shared::request_undelegation::<Roulette>(&admin, &house.address).unwrap()), 4);
        assert_eq!(number(&shared::grow_config::<Roulette>(&admin, 1).unwrap()), 6);
        assert_eq!(number(&shared::open_ledger::<Roulette>(&admin, &house, 8).unwrap()), 8);
        assert_eq!(number(&shared::delegate_treasury::<Roulette>(&admin, &house, &validator).unwrap()), 9);
        assert_eq!(number(&shared::undelegate_treasury::<Roulette>(&admin, &house).unwrap()), 10);
        assert_eq!(number(&shared::close_ledger::<Roulette>(&admin, &house, &[]).unwrap()), 11);
        assert_eq!(number(&shared::authorize_treasury::<Roulette>(&admin, &house).unwrap()), 12);
        assert_eq!(number(&shared::set_privacy::<Roulette>(&admin, &house, true).unwrap()), 13);
        assert_eq!(number(&shared::withdraw_house::<Roulette>(&admin, &Pubkey::default(), 1).unwrap()[0]), 14);
        let floor = roulette::constants::PRIVATE_CASINO;
        let add = <Roulette as casino_ops::admin::AdminInstructions>::add_caller(
            admin, house.address, house.ledger, permission::address(&house.ledger), PERMISSION_PROGRAM, casino_core::ids::VAULT_PROGRAM,
            casino_core::admin::AddCaller { caller: floor, treasury: Some(0), seeds: vec![] },
        )
        .unwrap();
        assert_eq!(number(&add), 22);
    }

    /// The instructions this game adds after the shared ones, by the numbers the program pins.
    #[test]
    fn roulette_s_own_repairs_carry_their_numbers() {
        let user = Pubkey::new_from_array([2; 32]);
        let upgrade = generated::Roulette::upgrade_permissions_instruction(
            user, spin_of(&user), permission::address(&spin_of(&user)), house(), EPHEMERAL_VAULT, MAGIC_PROGRAM, PERMISSION_PROGRAM,
        )
        .unwrap();
        assert_eq!(number(&upgrade), 23);
        assert_eq!(upgrade.accounts.len(), 7);
        let sync = generated::Roulette::sync_analytics_permission_instruction(user, analytics(), permission::address(&analytics()), PERMISSION_PROGRAM).unwrap();
        assert_eq!(number(&sync), 24);
        assert_eq!(sync.data.len(), 8, "no arguments: the members are the program's");
        assert!(sync.accounts[0].is_signer);
    }

    /// A round's tick, built here, is the instruction the program's own task fires.
    #[test]
    fn a_hand_cranked_tick_is_the_round_s_own() {
        let ix = tick_instruction(1, 9);
        let task = roulette::utils::round::tick_instruction(&table_of(1), &bettors_of(1), &seated_of(1), 9, 1_000);
        assert_eq!(number(&ix), 25);
        assert_eq!(ix.data[..], task.data[..16], "the round; no deadline: a hand crank waits for the clock");
        let here: Vec<_> = ix.accounts.iter().map(|m| (m.pubkey, m.is_signer, m.is_writable)).collect();
        let there: Vec<_> = task.accounts.iter().map(|m| (m.pubkey, m.is_signer, m.is_writable)).collect();
        assert_eq!(here[..], there[..there.len() - 1], "the task's accounts but its executor");
    }

    /// A bet's settle names the table's accounts after the spin's, and a station after them.
    #[test]
    fn a_bet_s_settle_names_the_table_s_wheel() {
        let user = Pubkey::new_from_array([3; 32]);
        let resolve = generated::Roulette::resolve_bet_instruction(
            Pubkey::new_from_array([4; 32]), Pubkey::new_from_array([5; 32]), config(), house(), spin_of(&user), EPHEMERAL_VAULT,
            MAGIC_PROGRAM, analytics(), permission::address(&spin_of(&user)), PERMISSION_PROGRAM, table_of(1), bettors_of(1),
            permission::address(&bettors_of(1)), MAGIC_CONTEXT, [],
            roulette::instructions::resolve_bet::ResolveBet { human: user, table_id: 1, consenter: user, bets: vec![], referrer: casino_core::referral::Referrer(None) },
        )
        .unwrap();
        assert_eq!(number(&resolve), 17);
        let keys: Vec<Pubkey> = resolve.accounts[10..].iter().map(|m| m.pubkey).collect();
        assert_eq!(keys, vec![table_of(1), bettors_of(1), permission::address(&bettors_of(1)), MAGIC_CONTEXT]);
        assert!(resolve.accounts[10..].iter().all(|m| m.is_writable && !m.is_signer));
    }

    /// The sheet is one the program takes, and goes on the wire as its borsh.
    #[test]
    fn the_sheet_publishes() {
        let tables = load(Path::new(sheet_path())).unwrap();
        assert!(!tables.is_empty());
        for (index, t) in tables.iter().enumerate() {
            let built = t.built(index as u8).unwrap();
            assert_eq!(built.mint, [0; 32]);
            assert_eq!(built.shown_in, SHOWN_IN_CASINO);
            let ix = generated::Roulette::set_table_instruction(Pubkey::new_from_array([1; 32]), config(), t.set_table(index as u8).unwrap()).unwrap();
            let mut want = 5u64.to_le_bytes().to_vec();
            want.push(index as u8);
            for n in [t.step, t.min_bet, t.max_bet, t.max_payout] {
                want.extend_from_slice(&n.to_le_bytes());
            }
            want.extend_from_slice(&[0; 32]);
            want.extend_from_slice(&SHOWN_IN_CASINO.to_le_bytes());
            assert_eq!(ix.data, want);
            assert_eq!(ix.accounts.len(), 2);
        }
    }

    /// The layout `play` bets is one every table on the sheet takes.
    #[test]
    fn the_play_layout_fits_every_table() {
        for (index, t) in load(Path::new(sheet_path())).unwrap().iter().enumerate() {
            let terms = t.built(index as u8).unwrap();
            assert!(roulette::utils::layout::check(&terms, &play::layout(&terms)).is_ok(), "{}", t.name);
        }
    }
}
