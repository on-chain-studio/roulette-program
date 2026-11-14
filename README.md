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
analytics and signs nothing. The dev key is `devXX…` (`constants::DEV_KEY`): casino-core's
`DEV_KEY` is still the compromised `691a…`, which no longer reads the books.

> devnet runs a build from before `39d5209` (the test admin `GqJs…` still an admin, the floor
> not a caller) and before the instructions 22–24. Until it is redeployed, the deployed bytes
> are not a build of this branch; **Devnet, today** below has the steps.

## The game

Double-zero (American) roulette at a shared wheel: one wheel per table, one ball per round, and every
layout bet at the table in that round is paid on it, as at a real table. A player's whole layout —
up to 16 bets — is staked in one receipt; the round's one VRF seed lands the ball for everyone in
it. Every bet type a table has is on the layout:
straight-up, split, street, corner, six-line, the three zero trios (0-1-2, 0-00-2, 00-2-3), first
four (0-1-2-3), column, dozen, red, black, odd, even, 1–18 and 19–36. 00 is pocket 37, a straight-up
of its own, and splits with 0, 2 and 3 (0-3 is not on the felt). A winning bet returns its stake ×
36 / numbers covered, so every bet returns exactly 36 stakes across the 38 pockets: **the house edge
is the two zeros, 2/38 (5.26%), on every bet**, and no bet type is shaded beyond it. The second
zero is what pays the referrers their 1% (see *Referrals*); the wheel is the American order, 00
opposite 0.

## Referrals

As on the other games (casino-core's `docs/referrals.md`): a bet may name a code — any game's
player account — and the house's tasks link the spin to it. A linked spin's referrer is credited
**1% of the stake that rode the ball** — the layout's final total, once — as the spin is paid out,
by the house's own payout or by a collect, never per bet piece. SOL tables only. The referrer
claims what they are owed (`claim_referral`, 39), the house's task pays it (`pay_referral`, 40);
a spin still owed cannot be closed.

`engine/` (`roulette-engine`) is the whole rule set — what a bet covers, the pocket a seed lands on,
what a layout returns — shared by the program and every client, integer arithmetic throughout. On
wasm32 it exports a buffer and two calls over it (`spin_buffer`, `layout_buffer`; `no-abi` leaves
them out for a binary linking several engines). `engine/vectors.json` is the parity file a client
pins itself to — 64 seeds and their pockets, then one more seed for each pocket they miss, so every
pocket (00 among them) is pinned; eight layouts across every bet type (one all on the double zero) with their payout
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
| `["table", id]` | The wheel at table `id` (the shelf index): its round, whether it takes bets and until when, the last ball (number and seed) and the 32 numbers before it, then the terms of its round (`RoundTerms`: the round, the shelf's `TableConfig` as the round's first bet copied it), 200 bytes. **Public**, ephemeral, made by the table's first bet and kept, the house sponsoring it; a table from before the copy (120 bytes) is grown in place by its next bet or sit-down. Never who bet. |
| `["bettors", id]` | The spins in the table's round, at most 12, which the round's VRF callback lands the ball on. **Private** (ephemeral, its permission names the vault and the casino floor), since a spin's address is derived from its player's wallet. Reset by each round's first bet. |
| `["spin", user]` | The player's spin, **ephemeral** and reused: created by the first stake's settle callback, marked collected by the payout's. Carries its layout, the terms of the round it rides (the table's copy), a generation, the table's round it joined (a `u32` at byte 116, where every spin before rounds wrote zeros: 0 is a spin from before), the seed and the pocket, its referral section, and ends in the casino floor's trailer: `[Spin 408][terms 72][referral 64][trailer 344]`, 888 bytes. **Private**: its TEE permission names the player, the vault and the casino floor. Its head (up to `generation`) never moves; a spin left at another size — 480 bytes from before the trailer, 616 from the trailer's first layout, 824 from before referrals (its trailer kept) — is resized in place by the next bet, the house sponsoring the difference. |

## The flow

```
RequestBet ─ settle ─▶ layout on the spin (Bought), in the table's round
                       (a table with no round open: this bet opens one and schedules its Tick)
RequestBet ─ settle ─▶ more chips on it, while the window is open (placing a chip is the bet)
Tick, at the deadline ──▶ betting closed (Spinning) ── one VRF request ──▶ CallbackRound:
                          the ball on the table and on every spin in the round (Rolled)
RequestCollect ─ settle ─▶ paid, spin Collected            (a loss is an empty receipt)
```

The layout is paid for before the betting closes and the ball is asked for, and the round rides
the VRF request and its callback, so a late answer meant for an earlier round can never land on
this one. With the ball down there is nothing left to decide, so collecting is permissionless: an
abandoned spin can be paid out by anyone, to its player. A collected spin bets into whatever round
is open next.

**`SetLayout` (35): "my layout for this round is X".** The browser's one betting instruction.
Data (borsh, after the u64 discriminator): `table_id u64, version u64, bets Vec<PlaceBet>` (a u32
count, then `kind u8, a u8, b u8, amount u64` each; may be empty). Accounts: `[wallet (signer:
the player's wallet or session key), user, config, house (w), receipt (w), ephemeral_vault (w),
magic_program, vault_program, house_ledger (w), magic_context (w), spin, table]` — the spin and the
table read only; the spin may not exist yet. It reads what is down this round (the spin `Bought`
at this table's open round; otherwise 0, a collected spin starting a new bet) and makes one
receipt for the difference: player → house if X stakes more, house → player if less, no
movement if the same (the callback still runs). X is checked whole (spots merged, the table's
limits, 16 spots). Its settle, `ResolveSetLayout` (36), on `ResolveBet`'s accounts (the station
and seated list trailing as there) with args `human, table_id, consenter, version, down, bets`,
writes X — the spin's layout, stake, version, trailer and the floor's view, listing the spin in
the round if new to it, refreshing the seat as a bet does — and refuses, so the vault unwinds and
nothing moves: the window shut (`BettingClosed` 15); `version` not above the one the spin holds
for this round (`StaleLayout` 18 — the version lives in the spin's copy of the terms, `_pad`,
which a new bet starts at 0); the bet changed since the request (`LayoutMoved` 19). An empty X
takes the bet off the round whole, its stake back, as a full pull-back did. A layout taking
nothing from the player is the player's or the bet's own key's to set. `RequestBet` and
`RequestPullBack` still work for older clients.

**Placing a chip is the bet.** While the round's betting is open, a `RequestBet` on a spin that
already holds this round's bet (Bought, same table and round) adds its chips to that layout: the
receipt charges only the new chips, player → house, and the settle merges them — a chip on a spot
already bet adds to it, one on a new spot is a new bet at the end — keeping the bet's generation
and round. The merged layout must still be within the table's limits (per spot, the payout cap)
and `MAX_BETS` (16) spots, or it is refused (`BetOutOfLimits`, `PayoutTooLarge`, `InvalidBet`) and
the vault unwinds the settle. The spin is listed in the round once; its trailer (stake, `bet`)
and so the floor's view show the merged layout. Once the window shuts, `BettingClosed` as before;
a bet from an earlier round still waiting for its ball takes no chips (`AlreadyInitialized`); a
collected spin starts a new bet, as before. `request_bet` prices only the chips (`layout::chips`:
spots, whole chips, at most 16); the table's limits are judged in `resolve_bet` on the layout the
chips make.

**A round's terms.** The round's first bet copies the table's terms from the shelf onto the table
(`RoundTerms`), and every bet in the round is priced and stamped by that copy — `SetLayout`'s
request and every settle. An admin re-tuning the table on the shelf mid-round so changes nothing
about a bet already down; the next round's first bet takes the new terms. `RequestBet` has no
table account and moves its chips in the shelf's mint, so a settle whose round is kept to another
mint is refused (`InvalidTable` 4).

**Pulling back** is priced on the spin as its request saw it, and its settle refuses once the
stake has moved since (`LayoutMoved` 19): the wallet's and the session key's receipts can settle
in one transaction, and a refund recomputed on a layout another settle had just changed would pay
what its receipt never priced.

## The wheel

A table's round runs itself:

1. **Landed** (phase 0). No round open; the last ball is on show (none, while `round` is 0). The
   next bet at the table opens round `round + 1`: phase Betting, `deadline = now + 19 s`
   (`BETTING_SECS`), the private list reset, and the house schedules the round's task — `Tick`
   (25), under a task id per table and round (`round::tick_id`), landing on the deadline.
   Nothing fires on a clock: every task is scheduled to land on a deadline (`round::at`). The
   scheduler fires a new task once at once, ignoring its interval, so a task for a deadline `s`
   seconds ahead is two fires `s` apart — the first only arms (the deadline is ahead: nothing
   happens), the second lands on it; a deadline already due is one fire, at once.
2. **Betting** (1). Every bet whose settle lands before `deadline` joins the round (`bettors` counts
   them). From the deadline on a bet is refused, `BettingClosed` (15): the vault unwinds the settle
   with it and nothing is charged — the player bets on the next round once the ball lands. A
   thirteenth player is refused, `TableFull` (16), and plays the next round.
3. **Spinning** (2). The first tick at or past the deadline closes the betting and has the house
   ask the VRF once for the round, the callback named with the table, the house's three accounts
   and every spin in the round; `deadline` becomes 0. Nothing asks again: an answer that never
   comes leaves the round waiting in the air. Bets are refused. The same fire schedules the
   round's task again, under the same id, to land on the result's end, `SPIN_SECS + RESULT_SECS`
   from the close.
   The task's fire is its deadline: its data names the deadline it was armed for, and it is
   signed by the house's crank executor (`constants::EXECUTOR`), so it acts for that deadline
   whatever the rollup's clock reads. The scheduler's at-once arming fire is only noted
   (`Bettors::arming`), and a fire for a deadline the table has moved past does nothing. Nobody
   else ticks: a `Tick` the executor did not sign is refused (`Unauthorized`). `PaySpin` is the
   same (`Spin::arming`; its task signs as the executor).
4. The oracle's answer, `CallbackRound` (26), lands the ball: `number`, `seed`, `landed_at`, the
   number on top of `history`, phase Landed. Each spin still waiting in this round at this table
   is `Rolled` on it, its trailer showing the ball and what its layout pays there; for each spin a
   floor station watches, the house schedules the floor's `Publish`. A spin that left the round
   (closed by the admin) is passed over; a second or late answer is refused whole. Each spin's
   `PaySpin` is scheduled to land once, when the ball has rolled `SPIN_SECS` from the close. An
   answer after that pushes the result's end to `RESULT_SECS` from now, and the callback moves the
   round's task to it (the payout, already due, fires at once).
5. At the result's end the tick opens the next round, with its task landing on its betting
   deadline, if anyone is seated, or stops the wheel (`deadline` 0). That fire is its task's last:
   nothing is cancelled. A task from before deadlines (a fire every second) is cancelled by its
   next fire once the table has moved on.

`Tick` is the round's task and nobody else's: a fire that is repeated or for a round long gone
does nothing (or cancels its own task), and a wheel whose task ran out stands still until the next
player sits or bets, which starts it again (`Table::stopped`). The VRF request it makes is signed
by the house, so its accounts are pinned (`round::require_vrf`): MagicBlock's VRF program, the
rollup's oracle queue, the slot hashes and the system program, or `IncorrectProgramId` — any
other program named there would have acted with the house's signature (proven against slots on
devnet, 2026-11-14). `RequestReveal` pins them the same way.

The wheel is one per table on the shelf: two floor stations configured with the same table share
it. A second wheel with the same terms is a second table on the shelf.

**What a client renders.** The wheel from `["table", id]` (public, everyone reads it): the
countdown to `deadline` while Betting, the ball in the air while Spinning, and when `round`'s phase
turns Landed, the ball to `number` (`roulette_engine::spin(seed) == number`) and `history`. Every
seat's chips come from the floor's station seats (`stake`, `bet`, and the result and `paid` when
the floor publishes). The player's own spin says which round it is in (`round`) and, once Rolled,
what it won; a client does not ask for the ball (`RequestReveal` refuses a spin at a round,
`TableSpin` (17)) and does not bet while the table is Spinning or past its deadline.

The table, by offset (little-endian; 120 bytes, then the round's terms — the round u64 at 120,
the `TableConfig` at 128 — to 200):

| Offset | Field | |
| --- | --- | --- |
| 0 | `discriminator` u64 | 5 |
| 8 | `version` u64 | 1 |
| 16 | `id` u64 | the table's index on the shelf |
| 24 | `round` u64 | the round open, or the last landed; 0 before the first |
| 32 | `deadline` i64 | unix s. Betting: bets close; Spinning: 0; Landed: the next round opens, 0 once stopped |
| 40 | `landed_at` i64 | unix s the last ball landed; 0 before the first |
| 48 | `phase` u8 | 0 Landed, 1 Betting, 2 Spinning |
| 49 | `number` u8 | the last ball; 255 before the first |
| 50 | `bettors` u8 | spins in the round open, or in the last landed |
| 51 | `history_len` u8 | how many of `history` are numbers |
| 52 | `_pad` [u8; 4] | |
| 56 | `seed` [u8; 32] | the last ball's randomness |
| 88 | `history` [u8; 32] | the last numbers, most recent first |

**Spins from before rounds.** A spin's `round` is 0 if it was bought before this build: it was
never in a round, so if it was left Bought or Requested it still draws its own ball with
`RequestReveal` (18) and `CallbackReveal` (19), which are kept for nothing else, and collects as
always. Its next bet joins a round like any other.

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
| `generation`, `round`, `config_id` | the spin's generation (private: the floor never copies it out), the table's round it joined (0 on a spin from before rounds), the table |
| `stake` | the layout's total, in the table's units (lamports on a SOL table) |
| `paid` | 0 until the ball lands; then what the layout returns on that pocket, stake included, priced by the same `request_collect::payout` the collect uses; at `SETTLED`, what the collect paid — the same number |
| `observer` | the station watching this bet, or zero |
| `result` | `[0..32]` the seed, `[32]` the pocket (255 before the first ball); the last ball stays on show until the next lands |
| `bet` | `[0]` the number of bets, then each in the order placed as `observe::BET_SIZE` (11) bytes: kind, `a`, `b`, the amount as a little-endian u64 — the engine's `read_layout` bytes; at most 16, 177 bytes |

The observer is per bet, never sticky. A seated player's client names the station as one extra
account after the vault settle's own (the vault forwards a settle's trailing accounts to
`resolve_bet`); `resolve_bet` keeps it if the floor program owns it and it holds data, and any bet
without one clears it. The round's VRF callback always carries the house, the Magic context and
the Magic program, and `callback_round`, after landing the ball on a watched spin, has the house
schedule one floor `Publish` (27) for it — fired once, at once, under a task id per spin, so a
newer result replaces a publish still waiting. Every seat at a station watching the table so gets
the same ball. (A spin from before rounds still revealing on its own does the same through
`request_reveal` and `callback_reveal`, which add those accounts only when a station watches.) A
spin from before the trailer has none until its next bet, and nothing is published for it.

The floor needs no change for rounds: a roulette station's `config_id` is the table id, the bet a
station places is `RequestBet` (16) as before, and the Publish it is sent is the same. The bet's
settle names four more accounts before the station (below), which the client builds; and the
bet's transaction no longer carries a `RequestReveal`.

## The wire

Little-endian u64 discriminators, append-only; `tests/layout.rs` pins every one.

| | |
| --- | --- |
| 1 | `initialize` |
| 2–4, 6, 8–14 | casino-core's shared admin instructions, the same numbers on every game |
| 5 | `set_table` |
| 7 | `close_spin` — admin; takes the analytics after the Magic program, refuses a spin still owed referral earnings (`StillOwed`, 20) |
| 16, 17 | `request_bet`, `resolve_bet` (the vault's settle callback; joins the table's round; a floor station may follow its accounts) |
| 18, 19 | `request_reveal`, `callback_reveal` — only for a spin from before rounds (`round` 0), the VRF accounts pinned as `tick`'s; a spin at a round is refused (the VRF oracle's callback; the house, the Magic context and program follow the spin when a station watches) |
| 20, 21 | `request_collect`, `resolve_collect` (the vault's settle callback; the Magic context after its accounts lets it schedule a linked spin's referral credit) |
| 22 | `add_caller` — admin; casino-core's, adds a caller to a ledger's or a PDA's permission |
| 23 | `upgrade_permissions` — permissionless; a spin's permission up to the program's members |
| 24 | `sync_analytics_permission` — admin; the analytics permission to exactly the program's members |
| 25 | `tick` `{ round: u64, deadline: i64 }` — the round's task only, signed by the house's crank executor; anyone else `Unauthorized`. The VRF program, queue, slot hashes and system program pinned. Accounts: table (w), bettors, house (w), Magic context (w), Magic program, identity `["identity"]`, oracle queue (w), slot hashes, system program, VRF program |
| 26 | `callback_round` `{ randomness: [u8; 32], round: u64 }` — the VRF oracle's callback for a round. Accounts: VRF identity (s), table (w), house (w), Magic context (w), Magic program, then the round's spins (w) |

| 37 | `credit_referral` — the house's task: credits a referrer their cut |
| 38 | `link_referral` — the house's task: links a spin to the code its bet named |
| 39 | `claim_referral` — the referrer (or an admin for them) asks for what they are owed |
| 40 | `pay_referral` — the house's task: pays a claim into the referrer's ledger |

0 and 15 answer nothing.

`resolve_bet` (17) takes, after `permission_program`: the table `["table", id]` (w), the bettors
`["bettors", id]` (w), the bettors' permission (the ACL program's PDA for it, w) and the Magic
context (w) — then the floor station, if any. Its arguments, and `request_bet`'s, end in the referral code (`Option<[u8; 32]>`), as do `set_layout`'s and its settle's.

## Build, test, operate

Builds are reproducible only with the lockfiles: casino-core is pinned by `Cargo.lock` (e936b61),
not by the manifests (see `Cargo.toml` for why). Inside `~/dev/on-chain-studio` the workspace's
`.cargo/config.toml` swaps every on-chain-studio dependency for the checkout next door and rewrites
the lockfiles — fine for testing, never for a deploy and never to commit.

```sh
cargo build-sbf && cargo test -- --include-ignored    # layout and wire pins; the built program under Mollusk
cargo test --manifest-path engine/Cargo.toml          # the rules, the fixed pockets, the parity vectors
cd cli && cargo test                                  # the sheet publishes; every instruction's number
```

`tests/program.rs` runs dispatch and refusals; `tests/callbacks.rs` runs the settle callbacks, a
table's round (two players on one ball, the window shutting, the tick, a round's callback with a
spin that left it, a full round's compute), the old reveal and its callback, the floor's trailer
and publish, and the permission repairs, with
stand-ins for the Magic, ACL, vault and VRF programs, and prints compute (`--nocapture`). Measured
on a fixed player:

| instruction | CU |
| --- | --- |
| `request_bet`, 3 bets / 16 bets | 21,282 / 26,986 (the vault's own work not included) |
| `resolve_bet`, joining the round open, reusing the spin, 3 / 16 bets | 24,484 / 28,267 |
| `resolve_bet`, joining, 3 bets, a station named | 24,617 |
| `resolve_bet`, opening a round (scheduling its tick) | 33,330 (2026-10-11) |
| `resolve_bet`, joining, creating the spin, 3 bets | 28,990 |
| `resolve_bet`, the table's first bet (the table, the list and its permission made, a round opened, the spin made) | 42,282 |
| `tick`, the window open / closing a round of 12 (the VRF request and the result's task) / rolling on | 8,582 / 17,285 / 12,941 (2026-10-11) |
| `callback_round`, two spins, one watched | 33,057 (2026-10-11) |
| `callback_round`, one spin, a late answer moving the result's task | 27,936 (2026-10-11) |
| `callback_round`, 12 spins of 16 bets, unwatched / each watched | 110,571 / 255,027 (2026-10-11: over 200k, see AUDIT) |
| `callback_reveal` (a spin from before rounds), unwatched, 2 / 16 bets | 6,042 / 7,039 |
| `callback_reveal`, watched, scheduling the publish, 2 bets | 17,216 |
| `resolve_collect`, 2 bets | 10,392–10,517 |
| `sync_analytics_permission` | 6,464 |

A bet pays about 6,700 CU for its round: the table's and the list's PDA searches, the list's
permission address, and the clock. A round's callback is 4 accounts and at most 12 spins, sixteen
in all — as many as a one-player blackjack deal names. Unwatched, twelve spins of sixteen bets take
about 114,000 CU; each watched spin adds the floor's publish task (about 12,000), so eight or more
watched spins pass the 200,000 CU limit. The per-spin publish is to become one publish per round,
on the floor's side (AUDIT).

Most of a publish (about 12,000 CU per watched spin) is casino-core's: it derives the floor executor and the player's floor link by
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
cargo run -- play [table] [--wallet k] [--close] [--set-layout] [--referrer code]   # one real spin end to end on devnet, in the table's round
cargo run -- referral [wallet] | claim-referral <wallet>   # a player's referral section; claim what a referrer is owed
cargo run -- analytics | spin [player] | status | table [id]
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
2. **The analytics permission.** It names the program, the vault, the compromised dev key `691a…`,
   the ops key and the old test admin `GqJs…`, and not the floor: `roulette-ops sync-analytics-permission`
   (instruction 24; basenet, where the permission is). Run `analytics` after to read it back.
3. **Per-mint stakes (optional, any time).** The analytics account predates them and keeps counting
   SOL in `lamports_in` without them. To grow it: `roulette-ops undelegate-pda analytics`, then
   `roulette-ops initialize`, then `roulette-ops delegate-pda analytics`. Bets fail while the
   account is home, so do it when nobody is playing.

Tables need nothing: each table's first bet after the deploy makes its wheel and its list, the
house sponsoring them (rent for 120 + 424 bytes and a permission, once per table), and every round
costs the house one VRF request and four tick fires (two tasks, each arming and landing). Keep the
house's rollup balance up (`setup --house-fund`).

Spins need nothing: their permissions already name the floor, and the next bet (or
`upgrade-permissions`) adds any member the program names later. Each spin is grown to 824 bytes by
its next bet — from 480, or from 616 if it was bet on under the trailer's first layout — the house
paying the rent on the difference. A spin left at 480 or 616 still reveals and collects; the floor
sees nothing of it until then.

The lockfiles pin casino-core `e55d20d` (the trailer's second layout, `OBSERVE2`, and publishes
scheduled at 1 ms), which is everything rounds use. The build is 264,144 bytes, within the 330,000
the program account holds.

## Keys and hooks

No key belongs in this repository. `.githooks/pre-commit` refuses a staged file that holds a
Solana secret key (a JSON array of 64 bytes), and `.gitignore` keeps `keys/`, `*keypair*.json`,
`id.json` and `*.key` out. Enable the hook once per clone:

```sh
git config core.hooksPath .githooks
```

`AUDIT.md` is the hunt for ways money leaves the house or a player against the rules, and what
holds each invariant.
