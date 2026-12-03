# Audit — roulette-program

Three passes. Two on 2026-11-14, each by five independent readers (the engine and pricing; the money
paths and the spin's states; referrals; rounds, VRF, tasks and seating; accounts, signers, privacy,
admin and the casino floor's surface), every finding then checked against the code. The first
read the program as double zero and referrals were added; the second read it after the cleanup
(`e9250c4`), looking above all for what the refactor changed by accident. Not an independent
audit: a hunt, by the people who wrote the game, for ways money can leave the house or a player
against the rules. The third, on 2026-12-03, is below under its own heading.

> Covers the program's own code and the casino-core paths it calls (receipts, permissions,
> ephemeral accounts, the VRF request, tasks, referrals). Does not cover the vault beyond its
> receipt and settle contract, the VRF oracle, the ACL and delegation programs, the scheduler or
> the enclave — trusted as documented.

## Found and fixed

### 🔴 The house signed into whatever program a caller named as the VRF

`casino_core::vrf::request_randomness` sends the request to the `vrf_program` account it is handed,
signed with the identity's seeds and the payer's — the house. Nothing checked it. A program named
there acts with the house's signature: it could schedule tasks as the house, which at the time
fired signed by the house's crank executor, the signer the referral credit and the payouts
trusted. (Nothing signs a task since 2026-12-02; see the third pass.)

Proven on devnet against slots: a throwaway program named as `vrf_program` in `request_reveal` ran
on the TEE with the house as a writable signer. Mainnet slots and scratch were hotfixed the same
day (their `mainnet-2026-11-14` tags).

Here: `round::require_vrf` pins the VRF program, the oracle queue, the slot hashes and the system
program, and `tick`, the only instruction that asks, is the house's task alone. casino-core pins
them itself since (`vrf::request_randomness`), so no game can forget.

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
caller's choosing. `Tick` and `PaySpin` became the house's tasks only, then signed by its crank
executor; today each is known by the marker the house wrote for it (third pass).

### 🟡 A table re-tuned mid-round re-priced, and re-minted, the bets already down

The bet's settle priced with the shelf's current terms and wrote them over the spin's. Every bet in
a round is priced and stamped by the round's own copy of the terms, taken by its first bet.

### 🟢 Smaller

- The compromised dev key read the books: devnet's permission was rewritten
  (`sync_analytics_permission`). Since 2026-12-03 no dev key reads them at all: the permission
  names the two ops keys and the floor.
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

The game has no floor surface since 2026-12-02: no station on a settle, no publish scheduled, no
floor-only seating (`SeatPlayer`, `UnseatPlayer`, `RefreshPlayer` retired), and no session key
kept on a seat (the spin carries the key that signed its round's bet, since 2026-12-03). The floor reads the table and the spin's trailer, and its players use the
game's own instructions.

## The third pass: markers, the shared half, six players (2026-12-03)

One reader, over the program at `ea3921a` and casino-core `9b3a94f`: every money path again, after
the tasks lost their signer (markers), the shared instructions moved to casino-core, the floor's
surface went, and the lists took six. Roulette is not on mainnet; nothing below has cost anyone.

Held: a settle writes what its receipt moved (a bet's chips, a layout's difference against the
stake its request saw, a collect on a spin that cannot change while it is landed); the house's
payout and the player's collect pay a spin once between them; a marker is of one instruction and
is cleared as it is used; no bet, layout or take-off lands once the betting has closed; every
program the house signs into from the game's own code is a constant or compared with one.

### 🟠 The house's signature could reach a program a caller named, through the permission program

`permission::create_ephemeral` and `upgrade_ephemeral` (casino-core) pin the permission program
and hand it the `magic_program` and `ephemeral_vault` accounts as the caller gave them, the house
signing as payer. MagicBlock's permission program (`magicblock-labs/permission-program`, `main`
`5dc3748`) calls whatever program that account is, forwarding the payer's signature; it compares
neither account with anything. `UpgradePermissions` (23) is open to anyone and signs nothing.

It is reached only when a play account's permission is missing or lacks a member the program
names today, since otherwise casino-core returns before the call, and every other path runs a
pinned Magic call first. So it is dormant until a deploy adds a member to `Spin::members`: from
then every spin made before is one, until its player's next bet. A program named there holds the
house's signature and can settle the house's ledger to its own. Not tried on chain, and the
deployed permission program was not compared with its source.

Shown under Mollusk on the build before: an upgrade naming another program as the Magic program
went through to the permission program. Fixed in casino-core `525247f` and `ddf8dd4`, which this
program is locked to: every account that never changes is compared wherever it is passed
(`magicblock::require_magic*`, `guard::program`, `guard::require`), in every ephemeral-account,
permission, task, commit, receipt, vault and admin call, down to a treasury's ledger, that
ledger's permission and delegation accounts, and the vault's reserve. Each instruction's accounts
were then gone through one by one (34 instructions, 235 accounts): nothing fixed is left
uncompared in this program. What stays uncompared differs per player, table, mint or validator
(the Magic fee vault), or is a slot nothing reads (`_receipt` in the three settles).

### 🟢 Open, devnet's old spins only

- A referrer whose spin still says version 1 is credited nothing until they play again:
  `CreditReferral` takes such a spin for no account, and the house keeps the cut.
  `Referred::bring_up` is the hook for it; roulette does not use it.
- A version-1 spin with a bet in the air is passed over by its ball's callback. Brought to
  today's layout later, it is a bet of a round long gone, refused until `close-spin`.
- `close_spin` reads what a spin is owed at today's size only: a version-1 spin of another size
  closes without the `StillOwed` check.

### Fixed in this pass

- A spin of an earlier version was written anew by its player's next bet, layout or collect,
  whatever it held: an unpaid win, a bet, what its player had earned as a referrer. It is carried
  over whole (`migrations/markers.rs`).
- `close_spin` told a stranger whether a spin was owed before it refused them.

## Known and kept

- **A round has no way out of a lost ball.** The ball is asked for once. If the round's closing
  fire or the oracle's answer never comes, the table stays as it is, and the stakes in that round
  with it, until the admin closes each spin. There is no evidence it happens; a round in the air
  is not re-asked, and nobody ticks by hand.
- **A collect that names no Magic context credits no referrer**, and anyone may send a collect. The
  app names it; a client that does not gains nothing by it.
- **Bettors and seats can be filled for free.** Six wallets betting and taking their bets off,
  or six keys sitting: rollup transactions cost nothing, and the program cannot tell a player
  from a sybil.
- **Spin addresses are public** in the VRF request and the tasks. They read nothing and name no
  wallet.
- **A referral code is whatever account the bet names**: any account with a wallet at the owner's
  place links to that wallet's spin, if it has one. The worst case is the known 1%.
- **The admin's powers**: an unbounded `withdraw_house`, `close_spin` forfeiting a live spin,
  `add_caller` on any PDA. The ops key's alone.

## Not tested by the suite

`initialize` and the delegation instructions have no test under Mollusk. Since 2026-12-03 the
suite covers the referral path (link, credit, carry and forfeit, claim, payout), `close_spin`, the
markers, the house's payout against the player's collect, and the migrations. A grow or shrink of
a spin by the Magic program is not run by the suite (its stand-in records a resize without doing
it), and nothing here has run on mainnet's validator: roulette is not deployed there.
