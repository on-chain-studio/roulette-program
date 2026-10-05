# roulette-program

On-chain program for **Roulette**, sibling to `../slots-program` and in its shape: a native
(non-Anchor) program on Pinocchio, through Solarium's `#[program]` dispatch (`src/lib.rs` is the
whole wire interface), and bytemuck state. Everything below the game is `../casino-core`: the vault
and its receipts, MagicBlock's delegation, ephemeral accounts, TEE permissions and VRF, the config
shelf, and the admin instructions 2–4, 6 and 8–14.

Program id: `RoULz5BQKB9A9f2jjoUteTxmBoMwdN5dcbzWr638DvS` (`keys/program-keypair.json`, not in
Git). Not deployed yet.

## The game

Single-zero roulette, one player per spin. The whole layout — up to 16 bets — is staked in one
receipt, then one VRF seed lands the ball. Every bet type a table has is on the layout:
straight-up, split, street, corner, six-line, the two zero trios, first four, column, dozen, red,
black, odd, even, 1–18 and 19–36. A winning bet returns its stake × 36 / numbers covered, so every
bet returns exactly 36 stakes across the 37 pockets: **the house edge is the zero, 1/37 (2.7%), on
every bet**, and no bet type is shaded beyond it.

`engine/` (`roulette-engine`) is the whole rule set — what a bet covers, the pocket a seed lands on,
what a layout returns — shared by the program and every client, integer arithmetic throughout.

## The shelf

A table publishes money, not rules: its chip, the least and most one spot may carry (every chip a
layout stacks on a spot counts together), and the most one spin may return on its worst pocket.
The program takes a layout only if that worst case is within the table's cap, which is what bounds
the house's exposure. `scripts/tables.json`:

| id | table | chip | per spot | pays at most |
| --- | --- | --- | --- | --- |
| 0 | Lounge | 0.005 | 0.005–0.1 | 2 SOL |
| 1 | Salon | 0.05 | 0.05–0.5 | 10 SOL |

## Accounts

| PDA | What |
| --- | --- |
| `["config"]` | The shelf of tables — public. Grows, never shrinks. |
| `["house"]` | Payer inside the rollup (spin rent + VRF); owns the house ledger (the payout float). Delegated. |
| `["analytics"]` | Lifetime counters, written only by settle callbacks. Delegated; TEE reads restricted to the admins. |
| `["spin", user]` | The player's spin, **ephemeral** and reused: created by the first stake's settle callback, marked collected by the payout's. Carries its layout, its table's terms copied at purchase, the seed and the pocket. **Private**: its TEE permission names the player (and the vault and the casino floor), so nobody else can read a layout or a result. |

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

## Build, test, operate

```sh
cargo test --manifest-path engine/Cargo.toml          # the rules
cargo build-sbf && cargo test -- --include-ignored    # the layout gate, and the built program under mollusk
cd cli && cargo test                                  # the sheet publishes; the shared instructions' numbers
```

`cli/` is `roulette-ops`, on `casino-ops` like every game's tooling:

```sh
solana program deploy target/deploy/roulette.so --program-id keys/program-keypair.json --max-len 330000 -u devnet
cargo run -- setup          # initialize, open + float the house ledger, delegate (admin key)
cargo run -- publish        # write scripts/tables.json onto the shelf (admin key)
cargo run -- verify
cargo run -- play 0         # one real spin end to end on devnet
```

Devnet unless `--mainnet`; the TEE unless `--public`; the admin key is `--keypair`,
`$CASINO_ADMIN_KEYPAIR` or the Solana CLI's — `setup` and `publish` need the dev or ops key.
