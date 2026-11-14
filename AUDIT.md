# Audit — roulette-program

Read against `dev` from `f04c431` (the program as first deployed to devnet) through this change,
2026-10-08, following a review of the game against slots-program's shape; and again for shared
tables (one wheel per table, one ball per round), 2026-10-09. Not an independent
audit: a hunt, by the people who wrote the game, for ways money can leave the house or a player
against the rules, and for what the deployed accounts got wrong. Nothing was found that moves
money against the rules; what was found and fixed is below, and the rest of the hunt is recorded
so it isn't re-run.

> Covers the program's own code and the casino-core paths it calls (receipts, permissions,
> ephemeral accounts, the VRF request, tasks) as they stand at casino-core `e55d20d`. Does not cover the
> vault beyond its receipt/settle contract, the VRF oracle, the ACL and delegation programs, or the
> enclave — trusted as documented. casino-core's own hunt is slots-program's `AUDIT.md` (the
> pinned-CPI finding there applies here unchanged: every program roulette calls is a constant).

> devnet (`RoULz5…DvS`, authority `devkDCAB…`) runs a build that predates this branch. Each fix
> below says whether it needs the redeploy, and the README's **Devnet, today** lists the operator
> steps for the accounts.

---

## 2026-11-14: double zero, referrals and everything since October

Five independent reads of `feature/american` (engine and pricing; money paths and the spin's
states; referrals; rounds, VRF, tasks and seating; accounts, signers, privacy and admin), every
finding then checked against the code. The note above — "every program roulette calls is a
constant" — was wrong: the VRF program was not.

### 🔴 The house signed into whatever program a caller named as the VRF

- [x] Code: `round::require_vrf` in `tick` and `request_reveal`; `tick` crank-only (below)
- [x] Proven on devnet first, against slots: a throwaway program named as `vrf_program` in
      `request_reveal` ran on the TEE with the house as a writable signer
- [x] Mainnet slots and scratch hotfixed the same day (their `mainnet-2026-11-14` tags)

`casino_core::vrf::request_randomness` sends the request to the `vrf_program` account it is handed,
signed with the identity's seeds and the payer's — the house. Nothing checked it. With the house's
signature a program could schedule tasks as the house, which fire as `EXECUTOR`, the signer
`credit_referral`, `pay_referral` and `pay_spin` trust: a credit of any amount, then a claim, drains
the house ledger. Or it could swallow the request, leaving the table in the air for good. Now the
VRF program, the oracle queue, the slot hashes and the system program must be MagicBlock's, or
`IncorrectProgramId` before anything is read. casino-core itself should pin them too, so no game
can forget; every other invoke the house signs already names a constant.

### 🔴 Two pull-backs in one transaction refunded more than the stake

- [x] Code: `RequestPullBack` sends the stake it priced on; `ResolvePullBack` refuses when the spin
      no longer holds it (`LayoutMoved`)

Receipts are one per signing key (`["receipt", program, consenter]`) and settle in any order
within a slot, so the wallet and the session key can each hold one in a transaction. The settle
recomputed the refund from the spin as it stood: with 0.2 down, the wallet pulling back everything
and the session key keeping 0.01, settled session-first, paid 0.39 for 0.2. `ResolveSetLayout`
already refused this way (`down`); the add-chips and collect settles move what they priced and
cannot drift.

### 🟠 Anyone could tick: a round could be closed onto a request nobody answers

- [x] Code: `tick` refuses unless the house's crank executor signs (`Unauthorized`)

A hand-cranked tick at the deadline closed betting and asked for the ball with accounts of the
caller's choosing (see above), and a hand crank leaving out the seated list stopped a wheel people
sat at. Only the round's task ticks now. A wheel whose task ran out stands still until the next
player sits or bets (`Table::stopped`). `roulette-ops tick` and `play`'s crank are gone. With the
request always reaching the oracle, an answer always comes; nothing re-asks.

### 🟡 A table re-tuned mid-round re-priced, and re-minted, the bets already down

- [x] Code: `RoundTerms` on the table, copied from the shelf by the round's first bet

`resolve_bet` and `SetLayout` priced with the shelf's current terms and wrote them over the spin's,
so an admin changing a table's mint during a round moved a bet already down into the new currency
(the player picking whichever way paid). Every bet in a round is priced and stamped by the round's
copy now; `RequestBet`, which moves chips in the shelf's mint, is refused when the round is kept to
another (`InvalidTable`). Tables grow from 120 to 200 bytes in place.

### 🟢 The compromised dev key read the books

- [x] Code: `constants::DEV_KEY` is `devXX…`; casino-core's `DEV_KEY` is still `691a…`
- [ ] devnet: `roulette-ops sync-analytics-permission` after the deploy

### 🟢 No parity seed landed on 00

- [x] `engine/vectors.json` adds a seed for every pocket the first 64 miss (24, 26, 32, 34, 00)

### Found and kept, by decision

- **Watched spins cost the round's callback a publish each** (about 12,000 CU), so eight or more
  watched spins pass 200,000. It belongs to the floor: one publish per round, not per spin.
- **A collect without the Magic context credits no referrer.** A client that leaves it out earns
  its player nothing and costs the referrer a credit, as a closed or missing code does elsewhere.
  Forced only if the other games force it.
- **Bettors and seats can be filled for free** (twelve wallets betting and pulling back, eight keys
  re-joining): rollup transactions cost nothing and the program cannot tell a player from a sybil.
- **Spin addresses are public** in the VRF request and the tasks. They read nothing and name no
  wallet.
- **The admin powers** (an unbounded `withdraw_house`, `close_spin` forfeiting a live spin,
  `add_caller` on any PDA) are the ops key's, as documented.

Sound: the engine (each bet one encoding, payouts exact, the pocket draw uniform, the worst case
exact including 00), callback authentication, the betting window, one payout per spin, one credit
per spin and generation, self-referral, and every other invoke's program id.

---

## Findings, fixed

### 🟠 The analytics permission named the old test admin and left out the floor

- [x] Code: `39d5209` (readers + floor), `9859938` (`sync_analytics_permission`, 24)
- [ ] devnet: redeploy, then `roulette-ops sync-analytics-permission` (ops key)

`initialize` built the analytics permission from the admin list, which on devnet held the test
admin `GqJs…`; the deployed permission reads `[program, vault, dev, ops, GqJs…]`. So a key that is
no longer an admin can read the house's books on the TEE, and the casino floor — top-level over
the bets it places for a player — is not a member of an account those bets write, so the TEE
refuses them. The code now builds the list from `ANALYTICS_READERS` plus the floor
(`analytics_members()`), but `initialize` never rewrites a permission that exists, and
`add_caller` only ever adds. Instruction 24 rewrites it to exactly `analytics_members()`, signed by
the analytics PDA's seeds (delegated or not), admin-only, and a no-op once it matches.

### 🟠 The house ledger does not admit the floor

- [x] Code: `39d5209` (`CALLERS = [PRIVATE_CASINO]`), `9859938` (`add_caller`, 22)
- [ ] devnet: redeploy, then `roulette-ops add-caller EzQPZ… --treasury house` (ops key)

The house ledger was opened before the program named any callers, so its permission lacks the
floor. A new ledger takes `CALLERS` from `open_ledger`; the existing one needs casino-core's
`add_caller`, which roulette now carries as 22, the other games' own numbers being taken.

### 🟡 A table could be published past the shelf's end, and a zeroed table aborted bets

- [x] Fixed `09a64e9`; needs the redeploy. No account to repair: devnet's shelf is dense.

`set_table` wrote any slot the account had room for and published everything up to it, so a
table written at index 3 of a one-table shelf put two zeroed tables live; a bet there divided by a
zero chip and aborted. Admin-only, and no money moved — a layout had to be priced before anything
was taken — but the slots audit flagged the same footgun and it is cheap. `set_table` now takes a
published index or the next one, and `layout::check` refuses a zero chip as `InvalidTable`.

### 🟡 Spin reads trusted the version alone

- [x] Fixed `aff058e`; needs the redeploy.

`Spin::load` checked the version but not the discriminator, and `load_mut` let a version-0
account through on the claim that no writer acts on a zeroed spin's status — but a zeroed spin
reads as `Bought`, which `request_reveal` acts on. Not reachable: a spin is a program-owned PDA
that `resolve_bet` creates and fills in one instruction, so a zeroed one never outlives it, and the
reveal re-checks the user. Both reads are strict now, and `resolve_bet` alone fills a spin from
scratch, through `Spin::overwrite`.

### 🟡 A clean build took whatever casino-core's default branch held

- [x] Fixed `a0d95cf`.

The lockfiles had been written under the workspace's local patches: casino-core had no `source`,
so any build outside the workspace re-resolved it from its default branch. They are now resolved
against GitHub and pin casino-core `c71eff8`; a deploy builds with `--locked` from a clean copy
(README). The manifests do not pin a rev — with casino-ops following the default branch, a rev
pin loads casino-core twice and roulette-ops does not build (tried; slots dropped its rev pin for
the same reason, `99972dd`).

### 🟢 The callback numbers were not pinned

- [x] Fixed `94ac73b`.

Only the shared 2–14 were pinned, in roulette-ops. A receipt created before a renumbering calls
`resolve_bet` (17) or `resolve_collect` (21) back by number, as the oracle does `callback_reveal`
(19); every number is now pinned in `tests/layout.rs`, with the callback arguments parsed back
through the program's own dispatcher.

### 🟢 Intake folded every mint into `lamports_in`

- [x] Fixed `a07e012`; needs the redeploy, and devnet's analytics account grows only when someone
  brings it home (README, step 3).

Analytics only — no payment read it. `lamports_in` now counts SOL tables alone (on devnet's
all-SOL shelf, the number it always held) and each mint's stakes have their own row, appended
after the counters so no reader's offsets move.

---

## Considered and kept

### Shared tables — added, and what they may cost

Every bet at a table now joins the table's round and is paid on the round's one ball (README,
**The wheel**). What was weighed:

- **Nobody bets knowing the ball.** A bet joins only while `now < deadline`; the tick asks for
  the ball only at `now >= deadline`, and the two run in order on the rollup, so every bet in a
  round settled before its seed was asked for. A bet from the deadline on, or while the ball is in
  the air, is refused (`BettingClosed`), which unwinds the vault's settle: nothing is charged.
  (The seed is the VRF's and unpredictable anyway; the window rule is what makes it one ball for
  everyone rather than a ball some bets could follow.)
- **One ball per round.** The callback lands only on a table Spinning in the round it names
  (`round` rides the request), so a second or late answer finds the round landed and is refused
  whole; a spin lands only if it is a spin of this
  program, at this table, Bought, in this round (`Spin::round`). The list names each spin once.
- **One spin cannot keep the ball off the others.** Anything in the callback's list that is not a
  spin waiting in this round — closed by the admin since it was listed, bought again into a later
  round, or not a spin at all — is passed over, and the round lands for the rest
  (`a_spin_that_left_the_round_is_passed_over`). A pricing overflow, which the table's limits make
  unreachable, leaves that one spin Bought for the admin. What cannot be caught is a failing CPI: a
  watched spin's publish schedule failing (the house unable to pay on the rollup) fails the round's
  callback, and the round waits in the air — nothing asks again (see **Pending re-audit**).
- **Who makes the house pay.** A round runs on two tasks, each two fires (one arming, one on its
  deadline: the betting's close, the result's end), and costs one VRF request, asked once; each round is opened by a settled stake. `Tick` is permissionless but gated by the phase and the clock: it can ask the VRF only at
  a deadline the program set, so cranking it costs the house nothing a round would not. The
  table's first bet makes the table, its list and the list's permission (once per table, kept).
- **The task's accounts are the program's, not the bettor's.** The round's task is scheduled from
  the first bet's settle, so every key it names is fixed — the table and list (PDAs checked), the
  house and the identity (constants, unit-tested against their derivations), the oracle queue
  (`ORACLE_QUEUE`, a constant), the slot hashes, system and VRF programs — and the tick checks the
  house and identity again. A hand-cranked tick may name another oracle queue; the VRF program
  judges it.
- **A table filled to keep others out.** Twelve players fill a round (`TableFull`): the cap keeps
  the oracle's callback transaction to sixteen accounts, as many as a one-player blackjack deal.
  Holding every place costs twelve real stakes a round at the table's edge, and the refused player
  bets on the next round; kept.
- **Privacy.** The table names no one. The round's spins (addresses derived from wallets) are in
  the private list, as blackjack keeps its players in its private deck; they are also in the
  round's VRF request and callback transaction, as blackjack's seats are, and as every spin is in
  its own reveal's.
- **The spin's layout.** `round` takes four of the six padding bytes after `count`, which every
  spin wrote as zero: no spin changes size, a spin from before reads round 0, and those still draw
  their own ball (`RequestReveal`), which refuses any spin with a round (`TableSpin`) — so a table
  spin can never be landed twice, once by its table and once alone. A `u32` round, each at
  least fifteen seconds long, outlasts the program; past it a bet is refused, not wrapped.
- **Not run against the real programs.** The round's task, its cancel, the bettors' permission
  and the tick's VRF request inside a task were run against the stand-ins only. Whether the TEE
  admits a task's transaction touching the private list (the deck in blackjack is the precedent)
  needs a devnet round.

### The floor's trailer and publish — added, and what it may cost

The spin now ends in casino-core's `observe::Observable` trailer (layout 2, 344 bytes; 824 in
all), which the casino floor reads to seat players at roulette without linking it, and the ball's
callback may have the house schedule the floor's `Publish` (README, **The floor's view**). No
payment reads the trailer, and the floor trusts it only because the game owns the account it sits
in. What was weighed:

- **Who may make the house schedule a publish.** Any player, by naming a floor-owned account
  after their settle: one one-shot task per bet, each bet a settled stake. The floor's `Publish`
  does nothing unless that player sits at that station (its link), so a stranger's station shows
  nothing. Kept: bounded by bets, and the task is the house's cheapest call.
- **What the house signs for.** Only a schedule whose one instruction is the floor's `Publish`
  for this spin, built by casino-core from the spin's own trailer and user; the callback signs for
  the house only when its trailing accounts are exactly `constants::HOUSE` (pinned to its
  derivation by a unit test), the Magic context and the Magic program, and otherwise lands the
  ball and schedules nothing (`a_ball_is_published_only_when_watched_and_handed_the_house`).
- **A publish that cannot be scheduled.** A CPI failure cannot be caught, so if the Magic program
  refused the schedule, a watched spin's callback would fail with it and the ball would not land
  until it could. It fails only where the reveal's own VRF request would (the house unable to pay
  on the rollup); the floor not knowing `Publish` yet fails the task when it fires, not the
  callback. Kept, noted: an operator watching the house's rollup balance covers both.
- **The trailer over the body.** `resolve_bet` writes the trailer only once the account is exactly
  824 bytes, after any resize, and refuses otherwise; every other writer goes through
  `Spin::observable`, which finds no trailer at any other size. A 480-byte spin from before the
  trailer, or a 616-byte one under its first layout (`OBSERVE1`, which no floor read), still
  reveals and collects, leaves those bytes as they are, and gets the second layout with its next
  bet, its last ball carried over (`a_spin_at_the_trailer_s_first_layout_gets_the_second_with_its_next_bet`).
- **What the floor is shown.** The stake, the bets as placed and what they pay — the outcome, which
  the owner decided is public — but not the generation, which the floor compares and never copies
  out. The `paid` the callback shows is `request_collect::payout`, the one computation the receipt,
  the vault's transfer and the books also use, so the floor cannot be shown a payout the collect
  will not make; nothing that moves money reads the trailer. Pricing it cannot fail the ball: the
  table bounded the layout's worst pocket when it was placed, with the same arithmetic.
- **Privacy.** The trailer sits in the private spin, so it is read directly only by the player,
  the vault and the floor; what the floor copies onto a public station is its business, and the
  station address the trailer names is public anyway.

### The layout is checked twice per bet — changed (see **Pending re-audit**)

Before chips could be added: `request_bet` priced the receipt from `layout::check`; `resolve_bet`
ran it again against the table it is about to stamp on the spin. Now `request_bet` prices the
chips alone (`layout::chips`) and only `resolve_bet` judges the table's limits, on the merged
layout. The vault echoes `request_bet`'s own arguments into the
callback and a receipt is created and consumed in one transaction, so the second check can only
disagree if an admin re-tunes the table inside that very transaction. It stays as cheap defence:
after `dde26d0` (constant covers, set-bit worst case, one sort instead of a scan per bet) a
16-bet layout costs 26,962 CU in `request_bet` and 20,809 CU in `resolve_bet`, down from 34,624
and 28,471, most of what is left being PDA searches and the CPIs.

### `request_reveal` is permissionless and asked once — kept

Anyone may ask for the ball on a `Bought` spin from before rounds; the house pays the request. The
ask moves it to `Requested`, and a second ask is refused (`WrongStatus`), so nobody can spend the
house's lamports re-asking. Answers are bound to the generation: a late answer to an earlier bet is
refused. An answer that never comes leaves the spin `Requested` (see **Pending re-audit**).

### Permissionless collect — kept

`request_collect` names the spin's own player as the receipt's owner and the payout is priced from
the spin alone (`request_collect::payout`, also what `resolve_collect` books), so whoever sends it,
the player is paid exactly what the layout won, once.

---

## Pending re-audit (2026-10-11)

Owner decision: every action happens once; a failure stays visible, in its state, and is never
retried.

**What changed.**
- `Tick` asks the VRF for a round's ball once, at the betting's close, and never again: the
  Spinning arm does nothing, `SPIN_TIMEOUT_SECS` is gone, and `Table::close` sets `deadline` to 0.
  A hand-cranked tick in Spinning does nothing either.
- `RequestReveal` asks only from `Bought`; from `Requested` it is refused (`WrongStatus`).
- `roulette-ops` cranks a stuck round only while it is Betting, and waits on a leftover spin
  already `Requested` instead of asking again.

- The tick fires only at deadlines (owner decision, same day): the round's task lands on the
  betting deadline; the closing fire schedules the same task again, under the same id (proven on
  devnet by the floor's idle kick), to land on the result's end (`SPIN_SECS + RESULT_SECS`); that
  fire opens the next round with its own task, or stops the wheel. The fire that lands on a
  deadline is its task's last, so nothing is cancelled any more except a pre-upgrade every-second
  task (by its next fire). A late answer moves the task from the callback (`bettors`/`seated`
  keys searched there: ~28k CU for one spin). `PaySpin` is one paying fire at `closed_at +
  SPIN_SECS`, or one fire at once if already due.
- The task's own fire is its deadline (owner decision, same day). `Tick`'s data names the
  deadline the task was armed for, and the task signs as the house's crank executor
  (`constants::EXECUTOR`, pinned to `observe::executor(HOUSE)` by a unit test); `PaySpin`'s task
  signs the same way. Such a fire acts for its deadline whatever the rollup's clock reads (the
  tick takes the deadline as now), except the scheduler's at-once arming fire — noted in
  `Bettors::arming` (the top half of the old `u64` count) or `Spin::arming` (a padding byte) —
  and a tick for a deadline the table has moved past, which do nothing. Anyone else needs the
  clock past the deadline: a stranger signing with another key, or the executor's key unsigned,
  is a hand crank. The round's VRF callback now carries the bettors' list last (17 accounts with
  12 spins), so a late answer notes its re-armed task's arming fire; a request from before it
  re-arms nothing, and the overdue table restarts with the next player. A task from before this
  build signs as nobody and keeps the clock gates.

- Placing a chip is the bet (owner decision, same day). `ResolveBet` on a spin still `Bought` for
  this table's round, while the betting is open, merges the new chips into its layout
  (`layout::merge`: same spot adds, new spot appended, past 16 spots `InvalidBet`) and checks the
  merged layout with `layout::check`; the generation and round stay, the stake becomes the
  merged total, and the books count only the new chips (`lamports_in`, intake) and no new spin.
  The receipt charges exactly the chips (`layout::chips`), so the house never takes more than was
  placed, and a merged layout breaking a limit fails the settle, which the vault unwinds. To
  check: that a Bought spin of another table or round, or Rolled/Requested, still refuses
  (`AlreadyInitialized`), and that no path merges after the window shuts (`join` refuses first).
  Measured: adding the 16th spot to 15, 30,184 CU; adding 2 chips to 3 bets, 28,788.

- `SetLayout` (35) / `ResolveSetLayout` (36) (owner decision, same day): the player names the
  round's whole layout; one receipt moves the difference either way, or nothing. The settle is
  `resolve_bet`'s, generalised (`resolve_bet::place`): it refuses a version no newer than the
  spin's (`StaleLayout` 18, stored in the spin's terms copy `_pad`, zero for every new bet), a spin
  whose stake moved since the request (`LayoutMoved` 19, the request's `down` rides the receipt),
  a shut window, and anything off the table's limits — each unwinding the settle. To check: that
  a refund (house → player) cannot be asked by anyone but the player or the bet's consenter (the
  vault proves consent only for a debit — both the request and the settle check the key when the
  layout stakes no more); that the empty layout's take-off matches a full pull-back; that the
  books move by the signed difference. Measured: request 16 spots 35.6k CU, empty 22.5k; settle
  16 spots 30.4k, empty 19.2k.

**Parked.** An unanswered request leaves the round waiting in the air (bets refused, the wheel
held) and a pre-round spin `Requested`, until a separate fix decides what a stuck round needs.

**To check.** That no path asks the oracle twice for one round or one spin; that a round left
Spinning holds no player's stake beyond what the collect paths already cover. That only the
scheduler can sign as the house's crank executor, so no one else's call skips the clock. On a real rollup: that a task's arming fire really comes at once, as casino-core's
`task.rs` documents.

**Over budget, found, not fixed.** `callback_round` with 12 watched spins of 16 bets measures
255,027 CU (254,861 before this change), over the 200k rule; the unwatched worst is 110,571. A
late answer adds two PDA searches and a schedule to it.

---

## Invariants (each with the line that holds it)

| Claim | Where |
|---|---|
| A layout is on a spin if and only if its stake settled. | `request_bet.rs`, `resolve_bet.rs` (written only in the settle callback) |
| A bet joins a round only before its deadline, and the ball is asked for only from the deadline on. | `resolve_bet.rs` (`join`), `tick.rs`; `bets_join_the_open_round_and_are_refused_once_it_shuts` |
| Every spin in a round is paid on the round's one ball. | `callback_round.rs`; `two_players_at_one_table_are_paid_on_one_ball` |
| A round lands once, and only with the answer to its own request. | `callback_round.rs` (phase, `round`); `a_round_lands_only_for_its_own_answer` |
| A spin lands only in the round it joined, at its table, while it waits. | `callback_round.rs` (`Spin::round`, `table_id`, `Bought`); `a_spin_that_left_the_round_is_passed_over` |
| A spin at a table never draws a ball of its own. | `request_reveal.rs` (`TableSpin`); `a_spin_at_a_table_draws_no_ball_of_its_own` |
| The table is public and names no player; the round's spins are private. | `state/table.rs`, `resolve_bet.rs` (`bettors_members`) |
| Both sides of a bet accept exactly the same layouts, priced the same. | `utils/layout.rs` (`check`), used by both |
| One spin can never cost the house more than its table's `max_payout`. | `layout.rs` + `roulette_engine::worst_case` |
| The edge is the zero, 1/37 on every bet, no more. | `engine` — `every_bet_returns_thirty_six_units_across_the_wheel` |
| A live spin is never overwritten; the next bet needs it collected. | `resolve_bet.rs` (`AlreadyInitialized`); `tests/callbacks.rs` |
| A spin pays once. | `resolve_collect.rs` (`Rolled` → `Collected`, else `WrongStatus`); `a_spin_pays_once` |
| The terms a bet was bought under are the ones it is paid under. | `resolve_bet.rs` stamps them, `request_collect.rs` reads them off the spin |
| A late VRF answer for an earlier bet cannot land. | `request_reveal.rs` (generation in the args), `callback_reveal.rs`; for a round, `tick.rs` (round in the args) |
| Only the program's scoped VRF identity lands the ball, and only on the spin of the user it names. | `callback_reveal.rs` |
| The settle callbacks answer only to the vault's authority. | `receipt::require_callback`, in both callbacks |
| A spin is readable on the TEE only by its player, the vault and the floor. | `resolve_bet.rs` (`spin_members`), `upgrade_permissions.rs` |
| Only the ops key signs an admin instruction. | `constants.rs` (`OPS_ONLY`) |
| A spin's head never moves, so any older spin still refuses a live bet and carries its generation. | `state/spin.rs` (`Head`, offset asserts) |
| The wire numbers never move. | `tests/layout.rs` |
| The floor's trailer is always the spin's last 344 bytes, and never written over its body or terms. | `resolve_bet.rs` (size check after the resize), `Spin::observable` |
| A bet is watched only by the floor station its own settle named, and only for that bet. | `resolve_bet.rs` (`observe::observer_from`); `a_bet_is_watched_only_by_the_floor_station_its_settle_names` |
| The house signs only for the floor's publish of the spin whose ball just landed. | `callback_reveal.rs` (`HOUSE`, `observe::can_publish`), casino-core `observe::schedule_publish` |
| Every program roulette calls is a constant. | casino-core `vault.rs`, `vrf.rs`, `magicblock.rs`, `receipt.rs`, `permission.rs` |

---

## Not covered, deliberately

The vault beyond its receipt/settle contract, the VRF oracle's unpredictability and its
identity-to-callback binding, the ACL and delegation programs, and the enclave — all trusted as
documented. The Magic program's ephemeral create and resize and the ACL program's updates are run
in `tests/callbacks.rs` against stand-ins that do to the accounts what the real ones do; the
resize itself (every deployed spin needs one, from 480 or 616 to 824 bytes), the publish's task
schedule, and the analytics permission rewrite against a delegated account have not run against
the real programs. The floor's side of a publish is casino-program's.
