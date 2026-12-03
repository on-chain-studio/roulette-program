# roulette-program

On-chain program for **Roulette**, sibling to `../slots-program` and in its shape: a native
(non-Anchor) program on Pinocchio, through Solarium's `#[program]` dispatch (`src/lib.rs` is the
whole wire interface), and bytemuck state. Everything below the game is `../casino-core`: the vault
and its receipts, MagicBlock's delegation, ephemeral accounts, TEE permissions, tasks and VRF, the
config shelf, referrals, and the admin instructions 2–4, 6, 8–14 and `add_caller`.

Program id: `roULPZup65qGoWNTNz3zinCeGei2mFg9Mvs3txXtPGn` — **live on devnet**, upgrade authority
`devkDCABaxVfBw2MVzhU4FtnZeG48p7n2HadUeEKAr5`. Its keypair, and the upgrade authority's, live
outside the repository (`~/keys`). The admins are the ops keys alone (`casino_core::ids::OPS_ONLY`: devnet's `devk…`, mainnet's
`casino_admin`);
the dev key (`casino_core::ids::DEV_KEY`) is no admin, reads nothing and signs nothing. The analytics
are read by the two ops keys and the casino floor.

## The game

Double-zero (American) roulette at a shared wheel: one wheel per table, one ball per round, and
every layout bet at the table in that round is paid on it, as at a real table. A player's whole
layout — up to 16 spots — rides one spin account; the round's one VRF seed lands the ball for
everyone in it.

The layout is an American felt's: straight-up (0, 00 and 1–36), split, street, corner, six-line,
column, dozen, red, black, odd, even, 1–18 and 19–36, and where the zeros meet the first row, the
splits 0/1, 0/2, 0/00, 00/2, 00/3 and the trios 0/1/2, 0/00/2, 00/2/3. There is no five-number bet
and no 0/1/2/3. 00 is pocket 37. A winning bet returns its stake × 36 / numbers covered, so every
bet returns exactly 36 stakes across the 38 pockets: **the house edge is the two zeros, 2/38
(5.26%), on every bet**, and no bet is shaded beyond it. The second zero is what pays the
referrers their 1%. The wheel is the American order, 00 opposite 0.

`engine/` (`roulette-engine`) is the whole rule set — what a bet covers, the pocket a seed lands on,
what a layout returns — shared by the program and every client, integer arithmetic throughout.
`engine/vectors.json` is the parity file a client pins itself to: seeds and their pockets, every
pocket among them, and eight layouts across every bet type with their payout on every pocket —
written by `cargo run --example vectors` and held to the engine by `engine/tests/vectors.rs`.

## The shelf

A table publishes money, not rules: its chip, the least and most one spot may carry (every chip a
layout stacks on a spot counts together), and the most one spin may return on its worst pocket.
The program takes a layout only if that worst case is within the table's cap, which is what bounds
the house's exposure per player. A table is written over a published one or next to them, never
past the end. `scripts/tables.json`:

| id | table | chip | per spot | pays at most |
| --- | --- | --- | --- | --- |
| 0 | Lounge | 0.005 | 0.005–0.1 | 2 SOL |
| 1 | Salon | 0.05 | 0.05–0.5 | 10 SOL |

**A round's terms.** The round's first bet copies the table's terms from the shelf onto the table,
and every bet in that round is priced and stamped by the copy. Re-tuning a table on the shelf so
changes nothing about a bet already down; the next round takes the new terms.

## Accounts

| | |
| --- | --- |
| `["config"]` | The shelf of tables — public. Grows, never shrinks. |
| `["house"]` | Payer inside the rollup (account rent, VRF, tasks); owns the house ledger (the payout float). Delegated. |
| `["analytics"]` | Lifetime counters, 1592 bytes: SOL taken in, spins placed and collected per table, payouts per mint, stakes per mint, the referral counters. Delegated; its TEE permission names the program, the vault, the analytics readers and the casino floor. |
| `["table", id]` | The wheel at table `id`: its round, phase and deadline, the last ball (number and seed), the 32 numbers before it, then the terms of its round. 200 bytes, **public**, ephemeral, made by the table's first bet or sit-down and kept. Never who bet. |
| `["bettors", id]` | The spins in the table's round, at most 6 (the list has room for 12). **Private.** |
| `["seated", id]` | Who is sitting at the table, at most 6 (the list has room for 8), and when each was last seen. **Private.** |
| `["spin", user]` | The player's spin, ephemeral and reused from bet to bet: `[Spin 408][terms 72][referral 64][quests 16][markers 104][trailer 344]`, 1008 bytes; the markers are the payout's, the referral link's, and the referral credit's with its pending amount. **Private**: its permission names the player, the vault and the casino floor. |
| `["identity"]` | The program's VRF identity. |

The fixed accounts (config, analytics, the house and its ledger, the identity) are constants in `src/constants.rs`, compared rather than searched for; a unit test
holds each to its derivation.

## The flow

```text
RequestBet / SetLayout ─ settle ─▶ layout on the spin (Bought), in the table's round
                                   (a bet at a still wheel opens the round and schedules its Tick)
Tick at the deadline ──▶ betting closed (Spinning) ── VRF ──▶ CallbackRound:
                         the ball lands on the table and on every spin in the round (Rolled)
PaySpin, the house's task ──▶ paid, spin Collected                 (a loss moves nothing)
```

Every move of money is a vault receipt: a request prices it and opens the receipt, and the vault
settles it in the same transaction — moving the money, then calling the game back to write what
was paid for. A settle that fails unwinds the money with it.

**Betting.** Two requests place chips, and both settle through the same code (`resolve_bet.rs`,
`place`):

- `RequestBet` (16) adds chips: a receipt for exactly those chips. Its settle writes them as a new
  layout, or adds them to this round's layout if one is down.
- `SetLayout` (35) is "my layout for this round is X", whole: one receipt for the difference from
  what is down — either way, or nothing. A smaller layout returns the difference; an empty one
  takes the bet off the round, its stake back. `version` orders a player's layouts in a round. The
  app bets with this.

The settle refuses, and nothing moves: a window that has shut (`BettingClosed` 15); a round with
its six players (`TableFull` 16); a layout past the table's limits (`BetOutOfLimits` 13,
`PayoutTooLarge` 14, `InvalidBet` 12); a layout no newer than the spin's (`StaleLayout` 18); a bet
that changed between a `SetLayout`'s request and its settle (`LayoutMoved` 19 — the wallet's and
the session key's receipts can settle in one transaction); a `RequestBet` in a mint other than the
round's (`InvalidTable` 4).

**Who may act.** One rule, the same in every game (`casino_core::guard::acts_for`): the wallet;
the key written on the spin, which is the one that signed the round's bet or layout and stays good
for that round; or a key the wallet's session store (`["session", wallet]` at the vault) allows
this program now, which then takes its place on the spin. A request that takes from the player
has the vault prove the signer against the store. A smaller or rearranged layout takes nothing,
so the request checks the signer by that rule, or `Unauthorized` 2. Sitting and leaving name no
spin, so they carry no key: the signer is the wallet or a key the store allows now.

A spin is reused: the bet before must be collected, or be this round's bet. Its generation counts
one per round bet in.

**Paying.** When the ball lands, the house schedules a `PaySpin` (31) for every spin in the round,
landing when the ball has rolled its time: a settle from the house's ledger to the player's,
signed by the house, and the spin collected. Nobody signs the task: the house writes the marker
of the one payout it scheduled on the spin, and a payout that is not that one does nothing. A
spin its payout missed is
collected by `RequestCollect` (20), which anyone may send; the payout goes to the spin's player.

## The wheel

A table's round runs itself, while anyone is seated:

1. **Landed** (0). The last ball is on show. At `deadline` the next round opens if anyone is
   seated; if nobody is, the wheel stops (`deadline` 0) and the next player to sit or bet starts
   it again.
2. **Betting** (1), 19 seconds. Every bet at the table joins the round.
3. **Spinning** (2). At the deadline the round's task closes the betting and the house asks the
   VRF once for the round's ball. Bets are refused until it lands.
4. `CallbackRound` (26), the oracle's answer, lands the ball: on the table, and on every spin in
   the round, each priced as its payout will be. The ball rolls 6 seconds from the close and is on
   show 5.

`Tick` (25) is the round's task and nobody else's. Nobody signs it: the house writes the marker of
the one tick it scheduled on the bettors' list, and a tick that is not that one does nothing,
whoever sends it. A fire acts for the deadline its data names and clears the marker; one sent
before its deadline (the scheduler's at-once first fire is one) does nothing. The
VRF request is signed by the house, so its accounts are pinned: MagicBlock's VRF program, the
rollup's oracle queue, the slot hashes and the system program, or `IncorrectProgramId`. The Magic
context is pinned the same way wherever an instruction is handed one.

**Sitting.** `JoinTable` (27) seats the wallet it names, or refreshes it; `LeaveTable` (28) takes
it off. Both: `[signer, user, session_store, …]`. A player who neither sits again nor bets for 240 seconds is taken to have left. A bet whose
settle names the seated list refreshes its player's seat.

## Referrals

As on the other games (casino-core's `docs/referrals.md`): a bet may name a code — any game's
player account — and the house's tasks link the spin to it. A linked spin's referrer is credited
**1% of the stake that rode the ball** — the layout's final total, once — as the spin is paid out,
by the house's payout or by a collect that names the Magic context. SOL tables only. The referrer
claims what they are owed (`ClaimReferral` 39) and the house's task pays it into their ledger
(`PayReferral` 40); a spin still owed cannot be closed (`StillOwed` 20).

## Quests

For MagicBlock Quests (casino-core's `quests`): a spin counts the bets that rode a ball — as the
spin is paid out, so a bet taken off the felt counts for nothing — and the days of the running
week, Monday to Sunday UTC, with one. `PlayedEnough` (41) answers whether a wallet has played at
least so many times, on at least so many days of this week: to the quest verifier key alone, by
simulation, as success or `NotPlayed` (21).

A `SetLayout` carries a code only with 14 spots or fewer: the vault takes 255 bytes of callback
arguments, and the code's 32 beside 15 spots is past that. The client leaves it off a wider
layout; the next one brings it.

## The casino floor

The game knows nothing of the floor: it names no station, schedules nothing there and has no
instruction only the floor may send. The floor (`private-casino-program`) wraps the game. It reads
the table's first 120 bytes (round at 24, deadline at 32, phase at 48, close time at 52) and the
spin's trailer, `casino_core::observe::Observable`: status, round, table, stake, what it paid,
where the chips sit, and the ball. A floor player sits, bets and leaves with the game's own
instructions.

## The wire

Little-endian u64 discriminators, append-only and never reused; `tests/layout.rs` pins every one.

| | |
| --- | --- |
| 0 | no-op — a house withdrawal's receipt calls it back |
| 1 | `initialize` |
| 2–4, 6, 8–14 | casino-core's shared admin instructions, the same numbers on every game |
| 5 | `set_table` |
| 7 | `close_spin` — admin, checked before the spin is read; refuses a spin still owed referral earnings |
| 16, 17 | `request_bet`, `resolve_bet` |
| 20, 21 | `request_collect`, `resolve_collect` |
| 22 | `add_caller` — admin; casino-core's |
| 23 | `upgrade_permissions` — anyone; a spin's permission up to the program's members |
| 24 | `sync_analytics_permission` — admin; the analytics permission to exactly the program's members |
| 25 | `tick` `{ round, deadline }` — the house's task only |
| 26 | `callback_round` `{ randomness, round }` — the VRF's answer |
| 27, 28 | `join_table`, `leave_table` |
| 31 | `pay_spin` — the house's task only |
| 32, 33, 34 | retired (the floor's seating); never reuse |
| 35, 36 | `set_layout`, `resolve_set_layout` |
| 37, 38, 40 | `credit_referral`, `link_referral`, `pay_referral` — the house's tasks only |
| 39 | `claim_referral` — anyone; pays the spin's own player |
| 41 | `played_enough` — the quest verifier only, simulated |

15, 18, 19, 29 and 30 answer nothing.

## Build, test, operate

Builds are reproducible only with the lockfiles: casino-core is pinned by `Cargo.lock`, not by the
manifests (see `Cargo.toml` for why).

```sh
cargo build-sbf --tools-version v1.58 --arch v3 -- --locked && cargo test -- --include-ignored    # layout and wire pins; the built program under Mollusk
cargo test --manifest-path engine/Cargo.toml          # the rules, the fixed pockets, the parity vectors
cd cli && cargo test                                  # the sheet publishes; every instruction's number
```

`cargo build-sbf` prints `Error: … Stack offset` lines without failing; a build that has one
aborts on chain. Check for them before a deploy.

Compute, under Mollusk (its CPI stand-ins charge 150 CU each and the vault's own work is not
included, so real figures are higher). Measured 2026-12-03 on the six-player build, sBPF v3;
`cargo test -- --include-ignored --nocapture` prints them all:

| | CU |
| --- | --- |
| `callback_round`, 6 spins of 16 bets | 73,838 |
| `callback_round`, one spin, a late answer moving the result | 24,043 |
| `tick`, closing a round of 6 | 20,772 |
| `tick`, rolling on | 16,494 |
| `resolve_bet`, the table's first bet | 47,022 |
| `resolve_bet`, opening a round | 35,222 |
| `resolve_bet`, reusing the spin, 16 bets | 33,179 |
| `resolve_set_layout`, 16 spots | 39,932 |
| `set_layout`, 16 bets | 27,129 |
| `join_table`, a new table | 40,706 |
| `pay_spin`, a win, a referrer credited | 15,661 |
| `request_collect` | 15,313 |
| `credit_referral` | 13,546 |
| `pay_referral` | 8,488 |

### Deploying

```sh
cargo build-sbf --tools-version v1.58 --arch v3 -- --locked   # devnet refuses sBPF v0-v2
B=~/.local/share/solana-4.0.0/solana-release/bin              # the 3.x cli cannot read a v3 file
$B/solana program deploy target/deploy/roulette.so --program-id roULPZup65qGoWNTNz3zinCeGei2mFg9Mvs3txXtPGn \
  --upgrade-authority ~/keys/devkDCABaxVfBw2MVzhU4FtnZeG48p7n2HadUeEKAr5.json -u devnet
$B/solana program dump roULPZup65qGoWNTNz3zinCeGei2mFg9Mvs3txXtPGn /tmp/live.so -u devnet   # then cmp: equal up to the build's length
```

`roulette-ops where` compares the build with what basenet, the TEE and the public rollup report.
The TEE's reported hash can lag the code it runs after an upgrade: a real bet is the proof.

### roulette-ops

`cli/` is `roulette-ops`, on `casino-ops` like every game's tooling, through the client Solarium
generates from the program. A workspace of its own: `cargo build-sbf` and `cargo test` here never
build it.

```sh
cargo run -- setup                       # initialize, open + float the house ledger, delegate (admin)
cargo run -- publish | verify | shelf    # the sheet onto the shelf, and back
cargo run -- play [table] [--wallet k] [--close] [--set-layout] [--referrer code] [--spots n] [--at unix]   # one real spin end to end on devnet
cargo run -- referral [wallet] | claim-referral <wallet>   # a player's referral section; claim what a referrer is owed
cargo run -- analytics | spin [player] | status | table [id] | where
cargo run -- close-spin <player>         # admin: drops a spin, its rent back to the house
cargo run -- add-caller <key> --treasury house | --seed <pda seed>        # admin
cargo run -- sync-analytics-permission   # admin: analytics permission back to the program's list
cargo run -- upgrade-permissions [player]                                 # anyone
```

Devnet unless `--mainnet`; the TEE unless `--public`; the admin key is `--keypair`,
`$CASINO_ADMIN_KEYPAIR` or the cluster's own in the keys folder (`$KEYS_DIR`, else `~/keys`): devnet's `devk…`, mainnet's `casino_admin`.
`play` plays as the test player (`casino_test_player.json` in the keys folder, one wallet for every
game, sent what a run is short of by the admin on devnet) unless `--wallet` names another keypair;
`--close` closes its ledger, and `reclaim` sends its SOL back to the admin. `--spots n` bets n
straight-ups at the minimum (16 fills a spin); `--at` bets at that unix second without looking at
the wheel, so several wallets can be timed into one round (six processes started together do not
get ready together).

A spin from before the version told its layout (version 1) is brought to today's by its player's
next bet, layout or collect, with everything on it: the bet, the result, the referral section and
the quests (`src/migrations/markers.rs`). What the house had scheduled under an older marker no
longer lands; the player collects by asking. A spin of a size no build wrote, or of an unknown
version, is refused until `close-spin` drops it; the player's next bet makes a new one.

## Keys and hooks

No key belongs in this repository. `.githooks/pre-commit` refuses a staged file that holds a
Solana secret key (a JSON array of 64 bytes), and `.gitignore` keeps `keys/`, `*keypair*.json`,
`id.json` and `*.key` out. Enable the hook once per clone:

```sh
git config core.hooksPath .githooks
```

`AUDIT.md` is the hunt for ways money leaves the house or a player against the rules, and what
came of it.
