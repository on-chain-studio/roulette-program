# roulette-program

On-chain program for **Roulette**, sibling to `../slots-program` and in its shape: a native
(non-Anchor) program on Pinocchio, through Solarium's `#[program]` dispatch (`src/lib.rs` is the
whole wire interface), and bytemuck state. Everything below the game is `../casino-core`: the vault
and its receipts, MagicBlock's delegation, ephemeral accounts, TEE permissions and VRF, the config
shelf, and the admin instructions 2–4, 6, 8–14 and `add_caller`.

Program id: `RoULz5BQKB9A9f2jjoUteTxmBoMwdN5dcbzWr638DvS` — **live on devnet**, upgrade authority
`devkDCABaxVfBw2MVzhU4FtnZeG48p7n2HadUeEKAr5`. Its keypair, and the upgrade authority's, live
outside the repository (`~/keys`, `~/.config/solana`); the program keypair only ever signed the
first deploy. The admin is the ops key alone (`casino_core::ids::OPS_ONLY`); the dev key reads the
analytics and signs nothing.

> devnet runs a build from before `39d5209` (the test admin `GqJs…` still an admin, the floor
> not a caller) and before the instructions 22–24. Until it is redeployed, the deployed bytes
> are not a build of this branch; **Devnet, today** below has the steps.

## The game

Single-zero roulette, one player per spin. The whole layout — up to 16 bets — is staked in one
receipt, then one VRF seed lands the ball. Every bet type a table has is on the layout:
straight-up, split, street, corner, six-line, the two zero trios, first four, column, dozen, red,
black, odd, even, 1–18 and 19–36. A winning bet returns its stake × 36 / numbers covered, so every
bet returns exactly 36 stakes across the 37 pockets: **the house edge is the zero, 1/37 (2.7%), on
every bet**, and no bet type is shaded beyond it.

`engine/` (`roulette-engine`) is the whole rule set — what a bet covers, the pocket a seed lands on,
what a layout returns — shared by the program and every client, integer arithmetic throughout. On
wasm32 it exports a buffer and two calls over it (`spin_buffer`, `layout_buffer`; `no-abi` leaves
them out for a binary linking several engines). `engine/vectors.json` is the parity file a client
pins itself to — 64 seeds and their pockets, seven layouts across every bet type with their payout
on every pocket — written by `cargo run --example vectors` and held to the engine by
`engine/tests/vectors.rs`.

## The shelf

A table publishes money, not rules: its chip, the least and most one spot may carry (every chip a
layout stacks on a spot counts together), and the most one spin may return on its worst pocket.
The program takes a layout only if that worst case is within the table's cap, which is what bounds
the house's exposure. A table is written over a published one or next to them, never past the
end, and a table with no chip is refused. `scripts/tables.json`:

| id | table | chip | per spot | pays at most |
| --- | --- | --- | --- | --- |
| 0 | Lounge | 0.005 | 0.005–0.1 | 2 SOL |
| 1 | Salon | 0.05 | 0.05–0.5 | 10 SOL |

## Accounts

| PDA | What |
| --- | --- |
| `["config"]` | The shelf of tables — public. Grows, never shrinks. |
| `["house"]` | Payer inside the rollup (spin rent + VRF); owns the house ledger (the payout float). Delegated. |
| `["analytics"]` | Lifetime counters, written only by settle callbacks: SOL taken in, spins placed and collected per table, payouts per mint, and (after them, on an account made or grown since) stakes per mint. Delegated; its TEE permission names the program, the vault, the analytics readers (dev and ops keys) and the casino floor. |
| `["spin", user]` | The player's spin, **ephemeral** and reused: created by the first stake's settle callback, marked collected by the payout's. Carries its layout, its table's terms copied at purchase, a generation, the seed and the pocket, and ends in the casino floor's trailer: `[Spin 408][terms 72][trailer 344]`, 824 bytes. **Private**: its TEE permission names the player, the vault and the casino floor. Its head (up to `generation`) never moves; a spin left at another size — 480 bytes from before the trailer, 616 from the trailer's first layout — is resized in place by the next bet, the house sponsoring the difference. |

## The flow

```
RequestBet ─ settle ─▶ layout on the spin (Bought)
RequestReveal ──▶ Requested ── VRF callback ──▶ Rolled     (permissionless, retryable)
RequestCollect ─ settle ─▶ paid, spin Collected            (a loss is an empty receipt)
```

The layout is paid for before the ball can be asked for, and a generation counter rides each VRF
request and its callback, so a late answer meant for an earlier bet can never land on this one.
With the ball down there is nothing left to decide, so collecting is permissionless: an abandoned
spin can be paid out by anyone, to its player.

## The floor's view

The casino floor seats players at any game without linking the game's crate: every game's play
account ends in the same 344-byte `casino_core::observe::Observable` trailer (layout 2, magic
`OBSERVE2`), and the floor reads it off the game-owned account, so what it shows is what the game
wrote. It holds what an onlooker at the table would see: the chips, the ball, the payout. Roulette's
is the last 344 bytes of the spin:

| field | roulette |
| --- | --- |
| `kind` | `KIND_ROULETTE` (2) |
| `status` | `PENDING` from the stake's settle, `RESULT` when the ball lands, `SETTLED` when paid |
| `generation`, `round`, `config_id` | the spin's generation (private: the floor never copies it out), always 0, the table |
| `stake` | the layout's total, in the table's units (lamports on a SOL table) |
| `paid` | 0 until the ball lands; then what the layout returns on that pocket, stake included, priced by the same `request_collect::payout` the collect uses; at `SETTLED`, what the collect paid — the same number |
| `observer` | the station watching this bet, or zero |
| `result` | `[0..32]` the seed, `[32]` the pocket (255 before the first ball); the last ball stays on show until the next lands |
| `bet` | `[0]` the number of bets, then each in the order placed as `observe::BET_SIZE` (11) bytes: kind, `a`, `b`, the amount as a little-endian u64 — the engine's `read_layout` bytes; at most 16, 177 bytes |

The observer is per bet, never sticky. A seated player's client names the station as one extra
account after the vault settle's own (the vault forwards a settle's trailing accounts to
`resolve_bet`); `resolve_bet` keeps it if the floor program owns it and it holds data, and any bet
without one clears it. When a station watches, `request_reveal` adds the house, the Magic context
and the Magic program to the VRF callback's accounts, and `callback_reveal`, after landing the
ball, has the house schedule one floor `Publish` (27) for the spin — fired once, at once, under a
task id per spin, so a newer result replaces a publish still waiting. A callback requested without
those accounts (unwatched, or before this build) lands the ball and publishes nothing; one that
names any other house publishes nothing either. A spin from before the trailer has none until its
next bet, and nothing is published for it.

## The wire

Little-endian u64 discriminators, append-only; `tests/layout.rs` pins every one.

| | |
| --- | --- |
| 1 | `initialize` |
| 2–4, 6, 8–14 | casino-core's shared admin instructions, the same numbers on every game |
| 5 | `set_table` |
| 7 | `close_spin` |
| 16, 17 | `request_bet`, `resolve_bet` (the vault's settle callback; a floor station may follow its accounts) |
| 18, 19 | `request_reveal`, `callback_reveal` (the VRF oracle's callback; the house, the Magic context and program follow the spin when a station watches) |
| 20, 21 | `request_collect`, `resolve_collect` (the vault's settle callback) |
| 22 | `add_caller` — admin; casino-core's, adds a caller to a ledger's or a PDA's permission |
| 23 | `upgrade_permissions` — permissionless; a spin's permission up to the program's members |
| 24 | `sync_analytics_permission` — admin; the analytics permission to exactly the program's members |

0 and 15 answer nothing.

## Build, test, operate

Builds are reproducible only with the lockfiles: casino-core is pinned by `Cargo.lock` (c71eff8),
not by the manifests (see `Cargo.toml` for why). Inside `~/dev/on-chain-studio` the workspace's
`.cargo/config.toml` swaps every on-chain-studio dependency for the checkout next door and rewrites
the lockfiles — fine for testing, never for a deploy and never to commit.

```sh
cargo build-sbf && cargo test -- --include-ignored    # layout and wire pins; the built program under Mollusk
cargo test --manifest-path engine/Cargo.toml          # the rules, the fixed pockets, the parity vectors
cd cli && cargo test                                  # the sheet publishes; every instruction's number
```

`tests/program.rs` runs dispatch and refusals; `tests/callbacks.rs` runs the settle callbacks, the
reveal and its callback with the floor's trailer and publish, and the permission repairs, with
stand-ins for the Magic, ACL, vault and VRF programs, and prints compute (`--nocapture`). Measured
on a fixed player:

| instruction | CU |
| --- | --- |
| `request_bet`, 3 bets / 16 bets | 21,287 / 26,991 (the vault's own work not included) |
| `resolve_bet`, reusing the spin, 3 / 16 bets | 17,811 / 21,620 |
| `resolve_bet`, reusing the spin, 3 bets, a station named | 17,947 |
| `resolve_bet`, creating the spin, 3 bets | 22,317 |
| `callback_reveal`, unwatched, 2 / 16 bets | 6,048 / 7,045 |
| `callback_reveal`, watched without the publish accounts, 2 bets | 6,051 |
| `callback_reveal`, watched, scheduling the publish, 2 bets | 17,222 |
| `resolve_collect`, 2 bets | 10,401–10,526 |
| `sync_analytics_permission` | 6,468 |

Most of a publish is casino-core's: it derives the floor executor and the player's floor link by
PDA search on every call. The house is checked against `constants::HOUSE` rather than searched for.
Pricing the payout for the floor is what layout 2 adds to the callback: about 270 CU for two bets
and 70 for each bet more. `payout` folds the engine's returns over the spin's bets where they lie,
with no copy and no allocation, and only a spin with a trailer runs it there.

Each PDA search costs about 1,500 CU per bump it tries, so another player's numbers move by
multiples of that.

### Deploying

From a clean copy outside the workspace, so the lockfile is what builds:

```sh
git archive HEAD | tar -x -C /tmp/roulette && cd /tmp/roulette
export CARGO_NET_GIT_FETCH_WITH_CLI=true GIT_CONFIG_COUNT=1 \
  GIT_CONFIG_KEY_0=url.https://github.com/on-chain-studio/.insteadOf \
  GIT_CONFIG_VALUE_0=ssh://git@github.com/on-chain-studio/
cargo build-sbf -- --locked
solana program deploy target/deploy/roulette.so --program-id RoULz5BQKB9A9f2jjoUteTxmBoMwdN5dcbzWr638DvS \
  --upgrade-authority ~/.config/solana/devkDCABaxVfBw2MVzhU4FtnZeG48p7n2HadUeEKAr5.json -u devnet
solana program dump RoULz5BQKB9A9f2jjoUteTxmBoMwdN5dcbzWr638DvS /tmp/live.so -u devnet   # then cmp: equal up to the build's length
```

### roulette-ops

`cli/` is `roulette-ops`, on `casino-ops` like every game's tooling, through the client Solarium
generates from the program. A workspace of its own: `cargo build-sbf` and `cargo test` here never
build it.

```sh
cargo run -- setup                       # initialize, open + float the house ledger, delegate (admin)
cargo run -- publish | verify | shelf    # the sheet onto the shelf, and back
cargo run -- play [table] [--wallet k] [--close]   # one real spin end to end on devnet
cargo run -- analytics | spin [player] | status
cargo run -- add-caller <key> --treasury house | --seed <pda seed>        # admin
cargo run -- sync-analytics-permission   # admin: analytics permission back to the program's list
cargo run -- upgrade-permissions [player]                                 # anyone
cargo run -- initialize                  # admin: re-run initialize (grows a short analytics account)
```

Devnet unless `--mainnet`; the TEE unless `--public`; the admin key is `--keypair`,
`$CASINO_ADMIN_KEYPAIR` or the Solana CLI's — every admin command needs the ops key.

### Devnet, today

What the deployed accounts need once this branch is deployed, each signed by the ops key
(`2wpqngzM…`), the fee paid by it:

1. **The floor on the house ledger.** The ledger was opened before `CALLERS` named the casino
   floor: `roulette-ops add-caller EzQPZpLj8DccG7M7VCyr9kEm4wFLZi6pDGfxrAsLNz6z --treasury house`
   (instruction 22; sent where the ledger's permission lives).
2. **The analytics permission.** It names the program, the vault, the dev key, the ops key and the
   old test admin `GqJs…`, and not the floor: `roulette-ops sync-analytics-permission`
   (instruction 24; basenet, where the permission is). Run `analytics` after to read it back.
3. **Per-mint stakes (optional, any time).** The analytics account predates them and keeps counting
   SOL in `lamports_in` without them. To grow it: `roulette-ops undelegate-pda analytics`, then
   `roulette-ops initialize`, then `roulette-ops delegate-pda analytics`. Bets fail while the
   account is home, so do it when nobody is playing.

Spins need nothing: their permissions already name the floor, and the next bet (or
`upgrade-permissions`) adds any member the program names later. Each spin is grown to 824 bytes by
its next bet — from 480, or from 616 if it was bet on under the trailer's first layout — the house
paying the rent on the difference. A spin left at 480 or 616 still reveals and collects; the floor
sees nothing of it until then.

The trailer's second layout needs casino-core `948453d` (`OBSERVE2`): the lockfiles are at
`b0b6b5c`, which has the first, and must be moved to `948453d` before the deploy. The build is
246,432 bytes, within the 330,000 the program account holds.

## Keys and hooks

No key belongs in this repository. `.githooks/pre-commit` refuses a staged file that holds a
Solana secret key (a JSON array of 64 bytes), and `.gitignore` keeps `keys/`, `*keypair*.json`,
`id.json` and `*.key` out. Enable the hook once per clone:

```sh
git config core.hooksPath .githooks
```

`AUDIT.md` is the hunt for ways money leaves the house or a player against the rules, and what
holds each invariant.
