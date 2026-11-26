# roulette-program

On-chain program for **Roulette**, sibling to `../slots-program` and in its shape: a native
(non-Anchor) program on Pinocchio, through Solarium's `#[program]` dispatch (`src/lib.rs` is the
whole wire interface), and bytemuck state. Everything below the game is `../casino-core`: the vault
and its receipts, MagicBlock's delegation, ephemeral accounts, TEE permissions, tasks and VRF, the
config shelf, referrals, and the admin instructions 2–4, 6, 8–14 and `add_caller`.

Program id: `roULPZup65qGoWNTNz3zinCeGei2mFg9Mvs3txXtPGn` — **live on devnet**, upgrade authority
`devkDCABaxVfBw2MVzhU4FtnZeG48p7n2HadUeEKAr5`. Its keypair, and the upgrade authority's, live
outside the repository (`~/keys`). The admin is the ops key alone (`casino_core::ids::OPS_ONLY`);
the dev key (`constants::DEV_KEY`) reads the analytics and signs nothing.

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
| `["bettors", id]` | The spins in the table's round, at most 12. **Private.** |
| `["seated", id]` | Who is sitting at the table, at most 8, and when each was last seen. **Private.** |
| `["spin", user]` | The player's spin, ephemeral and reused from bet to bet: `[Spin 408][terms 72][referral 64][quests 16][trailer 344]`, 904 bytes. **Private**: its permission names the player, the vault and the casino floor. |
| `["identity"]` | The program's VRF identity. |

The fixed accounts (config, analytics, the house and its ledger, the identity, the house's crank
executor) are constants in `src/constants.rs`, compared rather than searched for; a unit test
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
  layout, or adds them to this round's layout if one is down. The casino floor bets with this.
- `SetLayout` (35) is "my layout for this round is X", whole: one receipt for the difference from
  what is down — either way, or nothing. A smaller layout returns the difference; an empty one
  takes the bet off the round, its stake back. `version` orders a player's layouts in a round. The
  app bets with this.

The settle refuses, and nothing moves: a window that has shut (`BettingClosed` 15); a round with
its twelve players (`TableFull` 16); a layout past the table's limits (`BetOutOfLimits` 13,
`PayoutTooLarge` 14, `InvalidBet` 12); a layout no newer than the spin's (`StaleLayout` 18); a bet
that changed between a `SetLayout`'s request and its settle (`LayoutMoved` 19 — the wallet's and
the session key's receipts can settle in one transaction); a `RequestBet` in a mint other than the
round's (`InvalidTable` 4). A layout that takes nothing from the player is the player's, or the
key that placed the bet, to make.

A spin is reused: the bet before must be collected, or be this round's bet. Its generation counts
one per round bet in.

**Paying.** When the ball lands, the house schedules a `PaySpin` (31) for every spin in the round,
landing when the ball has rolled its time: a settle from the house's ledger to the player's,
signed by the house, and the spin collected. Only that task runs it. A spin its payout missed is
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

`Tick` (25) is the round's task and nobody else's: the scheduler fires it, signed by the house's
crank executor, and anyone else is refused. Each fire names the deadline it was armed for and acts
for it whatever the rollup's clock reads; the scheduler's at-once first fire is only noted. The
VRF request is signed by the house, so its accounts are pinned: MagicBlock's VRF program, the
rollup's oracle queue, the slot hashes and the system program, or `IncorrectProgramId`. The Magic
context is pinned the same way wherever an instruction is handed one.

**Sitting.** `JoinTable` (27) seats whoever signs, or refreshes them; `LeaveTable` (28) takes them
off. A player who neither sits again nor bets for 240 seconds is taken to have left. A bet whose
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

The floor (`private-casino-program`) plays roulette for a seated player and shows what happens:

- It bets with `RequestBet`. The settle names the player's station after its accounts, which
  becomes the spin's observer for that bet.
- It seats, unseats and refreshes the player's wallet with `SeatPlayer`, `UnseatPlayer` and
  `RefreshPlayer` (32–34), signed by its house.
- It reads the table's first 120 bytes (round at 24, deadline at 32, phase at 48, close time at
  52) and the spin's trailer, `casino_core::observe::Observable`: status, round, table, stake,
  what it paid, where the chips sit, and the ball.
- When the ball lands on a watched spin, the house schedules the floor's publish.

## The wire

Little-endian u64 discriminators, append-only and never reused; `tests/layout.rs` pins every one.

| | |
| --- | --- |
| 0 | no-op — a house withdrawal's receipt calls it back |
| 1 | `initialize` |
| 2–4, 6, 8–14 | casino-core's shared admin instructions, the same numbers on every game |
| 5 | `set_table` |
| 7 | `close_spin` — admin; refuses a spin still owed referral earnings |
| 16, 17 | `request_bet`, `resolve_bet` |
| 20, 21 | `request_collect`, `resolve_collect` |
| 22 | `add_caller` — admin; casino-core's |
| 23 | `upgrade_permissions` — anyone; a spin's permission up to the program's members |
| 24 | `sync_analytics_permission` — admin; the analytics permission to exactly the program's members |
| 25 | `tick` `{ round, deadline }` — the house's task only |
| 26 | `callback_round` `{ randomness, round }` — the VRF's answer |
| 27, 28 | `join_table`, `leave_table` |
| 31 | `pay_spin` — the house's task only |
| 32, 33, 34 | `seat_player`, `unseat_player`, `refresh_player` — the casino floor's house |
| 35, 36 | `set_layout`, `resolve_set_layout` |
| 37, 38, 40 | `credit_referral`, `link_referral`, `pay_referral` — the house's tasks only |
| 39 | `claim_referral` — anyone; pays the spin's own player |
| 41 | `played_enough` — the quest verifier only, simulated |

15, 18, 19, 29 and 30 answer nothing.

## Build, test, operate

Builds are reproducible only with the lockfiles: casino-core is pinned by `Cargo.lock`, not by the
manifests (see `Cargo.toml` for why).

```sh
cargo build-sbf && cargo test -- --include-ignored    # layout and wire pins; the built program under Mollusk
cargo test --manifest-path engine/Cargo.toml          # the rules, the fixed pockets, the parity vectors
cd cli && cargo test                                  # the sheet publishes; every instruction's number
```

`cargo build-sbf` prints `Error: … Stack offset` lines without failing; a build that has one
aborts on chain. Check for them before a deploy.

Compute, under Mollusk (its CPI stand-ins charge 150 CU each, so real figures are higher):

| | CU |
| --- | --- |
| `callback_round`, 12 spins of 16 bets, unwatched | 106,762 |
| `callback_round`, 12 spins of 16 bets, each watched | 251,194 |
| `callback_round`, one spin, watched | 22,978 |
| `tick`, closing a round of 12 | 17,601 |
| `tick`, rolling on | 13,217 |
| `seat_player`, a rolling wheel | 21,415 |
| `join_table`, a new table | 33,665 |

A watched spin costs the round's callback about 12,000 CU for the floor's publish, so nine or more
watched spins pass 200,000. The publish is to become one per round, on the floor's side.

### Deploying

```sh
cargo build-sbf -- --locked
solana program deploy target/deploy/roulette.so --program-id roULPZup65qGoWNTNz3zinCeGei2mFg9Mvs3txXtPGn \
  --upgrade-authority ~/keys/devkDCABaxVfBw2MVzhU4FtnZeG48p7n2HadUeEKAr5.json -u devnet
solana program dump roULPZup65qGoWNTNz3zinCeGei2mFg9Mvs3txXtPGn /tmp/live.so -u devnet   # then cmp: equal up to the build's length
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
cargo run -- play [table] [--wallet k] [--close] [--set-layout] [--referrer code]   # one real spin end to end on devnet
cargo run -- referral [wallet] | claim-referral <wallet>   # a player's referral section; claim what a referrer is owed
cargo run -- analytics | spin [player] | status | table [id] | where
cargo run -- close-spin <player>         # admin: drops a spin, its rent back to the house
cargo run -- add-caller <key> --treasury house | --seed <pda seed>        # admin
cargo run -- sync-analytics-permission   # admin: analytics permission back to the program's list
cargo run -- upgrade-permissions [player]                                 # anyone
```

Devnet unless `--mainnet`; the TEE unless `--public`; the admin key is `--keypair`,
`$CASINO_ADMIN_KEYPAIR` or the Solana CLI's — every admin command needs the ops key.

A spin account that is not 904 bytes is refused by every instruction until `close-spin` drops it;
the player's next bet makes a new one.

## Keys and hooks

No key belongs in this repository. `.githooks/pre-commit` refuses a staged file that holds a
Solana secret key (a JSON array of 64 bytes), and `.gitignore` keeps `keys/`, `*keypair*.json`,
`id.json` and `*.key` out. Enable the hook once per clone:

```sh
git config core.hooksPath .githooks
```

`AUDIT.md` is the hunt for ways money leaves the house or a player against the rules, and what
came of it.
