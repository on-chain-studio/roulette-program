# roulette-program — folder map

On-chain program for Roulette (crate `roulette`, id `roULPZup…`): a Pinocchio program written with
Solarium's `#[program]`, on top of `casino-core`. One wheel per table, one ball per round.

## Where things live
- `src/lib.rs` — the whole wire interface and the flow description; the `include(...)` lists for casino-core's admin and play instructions.
- `src/instructions/` — one file per instruction: `join_table`, `leave_table`, `set_layout`, `request_bet`, `resolve_bet`, `tick`, `callback_round`, `request_collect`, `resolve_collect`, `pay_spin`, `set_table`, `close_spin`, `initialize`.
- `src/state/` — `config.rs` (shelf of tables), `table.rs`, `spin.rs` (per player), `analytics.rs`.
- `src/utils/` — `round.rs`, `payout.rs`, `layout.rs`, `accounts.rs`, `referral.rs`.
- `src/migrations/markers.rs` — `migrate_spin` (a spin that says version 1 is brought to today's layout with its bet, result, referral and quests kept; the version decides, and for version 1 alone the size tells which layout it was, back to the 824 bytes from before referrals; anything else is refused, never written over) and `migrate_list` (a table's list that still says version 1 is grown by size, then stamped; the only size reading of a list); `src/constants.rs`; `src/error.rs`.
- `engine/` — `roulette-engine`, its own crate: the rules and pockets, shared with the client. `engine/vectors.json` are parity vectors written by `cargo run --example vectors`.
- `cli/` — `roulette-ops`, its own workspace, on `casino-ops` and the Solarium-generated client. `cli/src/play.rs` is the smoke play.
- `tests/` — `layout.rs` (sizes, offsets, wire numbers; no build needed), `program.rs` (admin gates and refusals on the built program) and `callbacks.rs` (the money paths under Mollusk with stand-ins for the vault, Magic, ACL and VRF programs: bets, layouts, the round, markers, payouts, the player's collect, referrals, migrations). Unit tests sit beside the code in `src/constants.rs`, `src/state/table.rs` and `src/migrations/markers.rs`.
- `scripts/tables.json` — the published sheet.
- `AUDIT.md` — the money audit. `README.md` — game, wire, deploy, cli.

## Entry points
- Program: the `#[program]` block in `src/lib.rs`.
- Build: `cargo build-sbf --tools-version v1.58 --arch v3 -- --locked` → `target/deploy/roulette.so` (devnet refuses sBPF v0-v2). Deploy with the Solana 4 cli in `~/.local/share/solana-4.0.0`; the 3.x cli cannot read a v3 file. No devnet feature flag exists.
- Cli: `cd cli && cargo run -- <command>` (`setup`, `publish`, `verify`, `play [table]`, `status`, `table [id]`, `where`). Devnet unless `--mainnet`; TEE unless `--public`.
- Tests: `cargo build-sbf --tools-version v1.58 --arch v3 -- --locked && cargo test -- --include-ignored` (add `--nocapture` for the compute figures the README keeps); `cargo test --manifest-path engine/Cargo.toml`; `cd cli && cargo test`.

## Invariants
- Instruction numbers never move; callbacks are called back by number.
- 200k compute units is the hard limit. Never raise it. `callback_round` is the heavy one (README has the Mollusk figures).
- After `cargo build-sbf`, grep the output for `Stack offset`: it prints an error and still exits 0, and that build aborts on chain.
- Direct lamport writes come after the last CPI. Never take a CPI program id from a caller account unpinned.
- `casino-core` carries no rev in any manifest: a rev would load it twice beside `casino-ops`. `Cargo.lock` pins it; `cargo update -p casino-core` moves the pin.
- Admins are the ops keys alone (`casino_core::ids::OPS_ONLY`); the dev key is no admin and reads nothing.
- `cli play` signs as the persistent test player, never as the admin.
- Keys live in `~/keys` (`$KEYS_DIR`), never in the repo. `.githooks/pre-commit` refuses key arrays.
- Verify a deploy with `solana program dump` and `cmp`; then prove it with a real bet (the TEE's hash can lag).
- `main` is the development line; released builds are tags (`devnet-<date>`).

## Never read
- `Cargo.lock`, `cli/Cargo.lock`, `engine/Cargo.lock`
- `target/`
- `engine/vectors.json`, `scripts/tables.json` (generated data)
