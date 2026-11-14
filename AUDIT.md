# Audit — roulette-program

Two passes on 2026-11-14, each by five independent readers (the engine and pricing; the money
paths and the spin's states; referrals; rounds, VRF, tasks and seating; accounts, signers, privacy,
admin and the casino floor's surface), every finding then checked against the code. The first
read the program as double zero and referrals were added; the second read it after the cleanup
(`e9250c4`), looking above all for what the refactor changed by accident. Not an independent
audit: a hunt, by the people who wrote the game, for ways money can leave the house or a player
against the rules.

> Covers the program's own code and the casino-core paths it calls (receipts, permissions,
> ephemeral accounts, the VRF request, tasks, referrals). Does not cover the vault beyond its
> receipt and settle contract, the VRF oracle, the ACL and delegation programs, the scheduler or
> the enclave — trusted as documented.

## Found and fixed

### 🔴 The house signed into whatever program a caller named as the VRF

`casino_core::vrf::request_randomness` sends the request to the `vrf_program` account it is handed,
signed with the identity's seeds and the payer's — the house. Nothing checked it. A program named
there acts with the house's signature: it can schedule tasks as the house, which fire as the
house's crank executor, the signer the referral credit and the payouts trust.

Proven on devnet against slots: a throwaway program named as `vrf_program` in `request_reveal` ran
on the TEE with the house as a writable signer. Mainnet slots and scratch were hotfixed the same
day (their `mainnet-2026-11-14` tags).

Here: `round::require_vrf` pins the VRF program, the oracle queue, the slot hashes and the system
program, and `tick`, the only instruction that asks, is the house's task alone. casino-core should
pin them too, so no game can forget.

### 🔴 Two pull-backs in one transaction refunded more than the stake

Receipts are one per signing key, so the wallet and the session key can each hold one in a
transaction and settle them in either order. The pull-back's settle recomputed the refund from the
spin as it stood: with 0.2 down, the wallet taking back everything and the session key keeping
0.01, settled session-first, paid 0.39 for 0.2.

Pull-back is gone; `SetLayout` takes chips back, and its settle refuses when the stake moved since
its request (`LayoutMoved`). Every remaining settle writes what its receipt moved: worked through
for each pair of requests, in each order.

### 🟠 Anyone could tick

A hand-cranked `Tick` at the deadline closed betting and asked for the ball with accounts of the
caller's choosing. `Tick` and `PaySpin` are the house's tasks only, signed by its crank executor.

### 🟡 A table re-tuned mid-round re-priced, and re-minted, the bets already down

The bet's settle priced with the shelf's current terms and wrote them over the spin's. Every bet in
a round is priced and stamped by the round's own copy of the terms, taken by its first bet.

### 🟢 Smaller

- The compromised dev key read the books: `constants::DEV_KEY` names today's, and devnet's
  permission was rewritten (`sync_analytics_permission`).
- No parity seed landed on 00: `engine/vectors.json` pins every pocket.
- 0-1-2-3 was a spot, which a double-zero felt does not have: removed with single zero's 0-2-3.
- A `SetLayout`'s consent rule totalled the layout as sent rather than merged, refusing a raise
  sent with duplicate entries by a key other than the bet's.
- The Magic context was pinned in two instructions and trusted in the rest: pinned everywhere.

## The second pass: what the cleanup changed

No signer, address, CPI-program or pricing regression. A differential run of three million layouts
against the code before found one difference: which error a refused layout reports first when its
amounts also overflow. What the cleanup removed is tolerance:

- A spin that is not this program's, 888 bytes, with the spin's discriminator and version is
  refused by every instruction until `close-spin` drops it. A later layout change needs its own
  migration.
- The analytics account must be its full 1592 bytes. `initialize` no longer grows a short one.
- A table's two lists get their permission when they are made and never again.

Each was checked on devnet at the deploy: the analytics account is full size, both tables' lists
name the vault and the floor, and a referred bet linked, credited and paid on the TEE.

The casino floor's surface was checked line by line and matches: `RequestBet` and its settle with
the station, `SeatPlayer`, `UnseatPlayer`, `RefreshPlayer`, the table's first 120 bytes, the
spin's trailer, the publish task, and the keys the floor copies.

## Known and kept

- **A round has no way out of a lost ball.** The ball is asked for once. If the round's closing
  fire or the oracle's answer never comes, the table stays as it is, and the stakes in that round
  with it, until the admin closes each spin. There is no evidence it happens; a round in the air
  is not re-asked, and nobody ticks by hand.
- **A watched spin costs the round's callback a publish** (about 12,000 CU), so nine or more
  watched spins pass 200,000 (251,194 at twelve, under Mollusk). A spin is watched when its bet's
  settle names a floor account. It is to become one publish per round, on the floor's side.
- **A collect that names no Magic context credits no referrer**, and anyone may send a collect. The
  app names it; a client that does not gains nothing by it.
- **Bettors and seats can be filled for free.** Twelve wallets betting and taking their bets off,
  or eight keys sitting: rollup transactions cost nothing, and the program cannot tell a player
  from a sybil.
- **Spin addresses are public** in the VRF request and the tasks. They read nothing and name no
  wallet.
- **A referral code is whatever account the bet names**: any account with a wallet at the owner's
  place links to that wallet's spin, if it has one. The worst case is the known 1%.
- **The admin's powers**: an unbounded `withdraw_house`, `close_spin` forfeiting a live spin,
  `add_caller` on any PDA. The ops key's alone.

## Not tested by the suite

`credit_referral`, `link_referral`, `claim_referral`, `pay_referral`, `close_spin` and `initialize`
have no test under Mollusk. The referral path is proven by a real bet on devnet's TEE after each
deploy that touches it: a code linked, 1% of the stake credited at the house's payout, claimed and
paid.
