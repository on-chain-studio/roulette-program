//! Roulette. The `#[program]` block below is the whole wire interface: every instruction, its
//! number, its accounts in order and its arguments. What each one does lives in `instructions`.
//!
//! Everything below the game — the chain, the vault, MagicBlock, the VRF, the treasury
//! instructions — is `casino-core`, shared with the other games on the shelf. What is here is
//! roulette: the shelf of tables, the wheel at each, and the player's spin.
//!
//! ## The flow
//!
//! One wheel per table, one ball per round, and every layout bet at the table in that round is
//! paid on it:
//!
//! ```text
//! RequestBet ─ settle ─▶ layout on the spin (Bought), in the table's round
//!                        (the first bet opens the round and schedules its Tick)
//! Tick at the deadline ──▶ betting closed (Spinning) ── VRF ──▶ CallbackRound:
//!                          the ball lands on the table and on every spin in the round (Rolled)
//! RequestCollect ─ settle ─▶ paid, spin Collected                    (a loss is an empty receipt)
//! ```
//!
//! The whole layout is committed and paid for before the betting closes and the ball is asked
//! for, and the ball is a single seed nobody has a say in, so there is nothing to choose once it
//! lands: collecting is the only move left, and anyone may make it. A spin bought before tables
//! had rounds still draws its own ball (`RequestReveal`, `CallbackReveal`).

use solarium::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use solarium_program::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use solarium_program::{Account, Remaining, Signer};

// Public, so a client generated from the block below finds its argument types where it names them.
pub use casino_core::admin::*;
pub use crate::instructions::*;

pub mod constants;
pub mod error;

pub mod instructions {
    pub mod initialize;
    pub mod set_table;
    pub mod close_spin;

    pub mod request_bet;
    pub mod resolve_bet;
    pub mod request_reveal;
    pub mod callback_reveal;
    pub mod request_collect;
    pub mod resolve_collect;

    pub mod upgrade_permissions;
    pub mod sync_analytics_permission;

    pub mod tick;
    pub mod callback_round;
    pub mod join_table;
    pub mod leave_table;
    pub mod request_pull_back;
    pub mod resolve_pull_back;
    pub mod set_layout;
    pub mod pay_spin;
    pub mod seat_player;
    pub mod unseat_player;
    pub mod refresh_player;
    pub mod credit_referral;
    pub mod link_referral;
    pub mod claim_referral;
    pub mod pay_referral;
}

pub mod state;

pub mod utils {
    pub mod layout;
    pub mod round;
}

// Each discriminator is the little-endian u64 an instruction starts with: dense, append-only,
// never reused — renumbering would silently repoint old clients. 0 is a no-op (a house
// withdrawal's receipt calls it back) and 15 is answered by nothing,
// and the settle and VRF callbacks are called back by these
// numbers, so they can no more move than the rest.
//
// 1–14 are the same numbers, for the same instructions, as the other games on the shelf: they are
// all `casino-core`'s, and one set of operator tools (`casino-ops`) drives them all. Accounts are
// taken in the order listed; any past the last are ignored.
//
// `Signer` stands only where the handler's first check was that very signature, so a refusal
// still reads MissingRequiredSignature. The callbacks' authorities stay plain accounts: they are
// checked against a known key, and refused with the game's own error.
#[program(id = "RoULz5BQKB9A9f2jjoUteTxmBoMwdN5dcbzWr638DvS")]
impl Roulette {
    #[instruction(discriminator = 1)]
    pub fn initialize<'a>(
        &self,
        initializer: &Signer<'a>,
        config: &mut Account<'a>,
        house: &mut Account<'a>,
        analytics: &mut Account<'a>,
        permission: &mut Account<'a>,
        permission_program: &Account<'a>,
        system_program: &Account<'a>,
        args: initialize::Initialize,
    ) -> Result<()> {
        Ok(args.process(
            initializer.info.as_view(), config.info.as_view(), house.info.as_view(), analytics.info.as_view(), permission.info.as_view(),
            permission_program.info.as_view(), system_program.info.as_view(),
        )?)
    }

    #[instruction(discriminator = 2)]
    pub fn delegate<'a>(
        &self,
        payer: &Signer<'a>,
        pda: &mut Account<'a>,
        owner_program: &Account<'a>,
        buffer: &mut Account<'a>,
        delegation_record: &mut Account<'a>,
        delegation_metadata: &mut Account<'a>,
        delegation_program: &Account<'a>,
        system_program: &Account<'a>,
        args: delegation::Delegate,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(
            payer.info.as_view(), pda.info.as_view(), owner_program.info.as_view(), buffer.info.as_view(), delegation_record.info.as_view(),
            delegation_metadata.info.as_view(), delegation_program.info.as_view(), system_program.info.as_view(),
        )?)
    }

    /// Called by the delegation program with its own fixed tag; 3 is kept as it always was.
    #[instruction(discriminator = 3, alias = "global:process_undelegation")]
    pub fn undelegate<'a>(
        &self,
        delegated_pda: &mut Account<'a>,
        buffer: &mut Account<'a>,
        payer: &mut Account<'a>,
        system_program: &Account<'a>,
        args: delegation::Undelegate,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(delegated_pda.info.as_view(), buffer.info.as_view(), payer.info.as_view(), system_program.info.as_view())?)
    }

    #[instruction(discriminator = 4)]
    pub fn request_undelegation<'a>(
        &self,
        payer: &Signer<'a>,
        pda: &mut Account<'a>,
        magic_context: &mut Account<'a>,
        magic_program: &Account<'a>,
        fees_vault: &mut Account<'a>,
    ) -> Result<()> {
        Ok(delegation::RequestUndelegation.process::<Roulette>(
            payer.info.as_view(), pda.info.as_view(), magic_context.info.as_view(), magic_program.info.as_view(), fees_vault.info.as_view(),
        )?)
    }

    #[instruction(discriminator = 5)]
    pub fn set_table<'a>(
        &self,
        admin: &Signer<'a>,
        config: &mut Account<'a>,
        args: set_table::SetTable,
    ) -> Result<()> {
        Ok(args.process(admin.info.as_view(), config.info.as_view())?)
    }

    #[instruction(discriminator = 6)]
    pub fn grow_config<'a>(
        &self,
        admin: &Signer<'a>,
        config: &mut Account<'a>,
        system_program: &Account<'a>,
        args: GrowConfig,
    ) -> Result<()> {
        Ok(args.process::<Roulette, state::config::TableConfig, { state::config::VERSION }>(
            admin.info.as_view(), config.info.as_view(), system_program.info.as_view(),
        )?)
    }

    #[instruction(discriminator = 7)]
    pub fn close_spin<'a>(
        &self,
        admin: &Signer<'a>,
        house: &mut Account<'a>,
        spin: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        analytics: &mut Account<'a>,
        args: close_spin::CloseSpin,
    ) -> Result<()> {
        Ok(args.process(
            admin.info.as_view(), house.info.as_view(), spin.info.as_view(), ephemeral_vault.info.as_view(), magic_program.info.as_view(),
            analytics.info.as_view(),
        )?)
    }

    #[instruction(discriminator = 8)]
    pub fn open_ledger<'a>(
        &self,
        admin: &Signer<'a>,
        treasury: &mut Account<'a>,
        ledger: &mut Account<'a>,
        permission: &mut Account<'a>,
        permission_program: &Account<'a>,
        vault_program: &Account<'a>,
        system_program: &Account<'a>,
        args: open_ledger::OpenLedger,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(
            admin.info.as_view(), treasury.info.as_view(), ledger.info.as_view(), permission.info.as_view(), permission_program.info.as_view(),
            vault_program.info.as_view(), system_program.info.as_view(),
        )?)
    }

    #[instruction(discriminator = 9)]
    pub fn delegate_treasury<'a>(
        &self,
        admin: &Signer<'a>,
        treasury: &mut Account<'a>,
        buffer: &mut Account<'a>,
        delegation_record: &mut Account<'a>,
        delegation_metadata: &mut Account<'a>,
        ledger: &mut Account<'a>,
        vault_program: &Account<'a>,
        delegation_program: &Account<'a>,
        system_program: &Account<'a>,
        args: delegate_treasury::DelegateTreasury,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(
            admin.info.as_view(), treasury.info.as_view(), buffer.info.as_view(), delegation_record.info.as_view(),
            delegation_metadata.info.as_view(), ledger.info.as_view(), vault_program.info.as_view(), delegation_program.info.as_view(),
            system_program.info.as_view(),
        )?)
    }

    #[instruction(discriminator = 10)]
    pub fn undelegate_treasury<'a>(
        &self,
        admin: &Signer<'a>,
        treasury: &mut Account<'a>,
        ledger: &mut Account<'a>,
        vault_program: &Account<'a>,
        magic_program: &Account<'a>,
        magic_context: &mut Account<'a>,
        fees_vault: &mut Account<'a>,
        args: undelegate_treasury::UndelegateTreasury,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(
            admin.info.as_view(), treasury.info.as_view(), ledger.info.as_view(), vault_program.info.as_view(), magic_program.info.as_view(),
            magic_context.info.as_view(), fees_vault.info.as_view(),
        )?)
    }

    /// Takes a (reserve token, treasury token) pair per non-zero mint after the named accounts.
    #[instruction(discriminator = 11)]
    pub fn close_ledger<'a>(
        &self,
        admin: &Signer<'a>,
        treasury: &mut Account<'a>,
        ledger: &mut Account<'a>,
        reserve: &mut Account<'a>,
        permission: &mut Account<'a>,
        permission_program: &Account<'a>,
        vault_program: &Account<'a>,
        token_program: &Account<'a>,
        system_program: &Account<'a>,
        token_accounts: &Remaining<'a>,
        args: close_ledger::CloseLedger,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(
            admin.info.as_view(), treasury.info.as_view(), ledger.info.as_view(), reserve.info.as_view(), permission.info.as_view(),
            permission_program.info.as_view(), vault_program.info.as_view(), token_program.info.as_view(), system_program.info.as_view(),
            &token_accounts.iter().map(|account| *account.as_view()).collect::<Vec<_>>(),
        )?)
    }

    #[instruction(discriminator = 12)]
    pub fn authorize_treasury<'a>(
        &self,
        admin: &Signer<'a>,
        treasury: &mut Account<'a>,
        ledger: &mut Account<'a>,
        vault_program: &Account<'a>,
        args: authorize_treasury::AuthorizeTreasury,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(admin.info.as_view(), treasury.info.as_view(), ledger.info.as_view(), vault_program.info.as_view())?)
    }

    #[instruction(discriminator = 13)]
    pub fn set_privacy<'a>(
        &self,
        admin: &Signer<'a>,
        treasury: &mut Account<'a>,
        ledger: &mut Account<'a>,
        permission: &mut Account<'a>,
        permission_program: &Account<'a>,
        vault_program: &Account<'a>,
        system_program: &Account<'a>,
        args: set_privacy::SetPrivacy,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(
            admin.info.as_view(), treasury.info.as_view(), ledger.info.as_view(), permission.info.as_view(), permission_program.info.as_view(),
            vault_program.info.as_view(), system_program.info.as_view(),
        )?)
    }

    /// Answered with nothing, whatever the accounts: the callback of a house withdrawal's
    /// receipt, which has nothing left to do once the vault has moved the value.
    #[instruction(discriminator = 0)]
    pub fn noop(&self) -> Result<()> {
        Ok(())
    }

    #[instruction(discriminator = 14)]
    #[allow(clippy::too_many_arguments)]
    pub fn withdraw_house<'a>(
        &self,
        admin: &Signer<'a>,
        house: &mut Account<'a>,
        house_ledger: &mut Account<'a>,
        receipt: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        vault_program: &Account<'a>,
        magic_context: &mut Account<'a>,
        args: withdraw_house::WithdrawHouse,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(
            admin.info.as_view(), house.info.as_view(), house_ledger.info.as_view(), receipt.info.as_view(),
            ephemeral_vault.info.as_view(), magic_program.info.as_view(), vault_program.info.as_view(), magic_context.info.as_view(),
        )?)
    }

    #[instruction(discriminator = 16)]
    pub fn request_bet<'a>(
        &self,
        wallet: &Signer<'a>,
        user: &Account<'a>,
        config: &Account<'a>,
        house: &mut Account<'a>,
        receipt: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        vault_program: &Account<'a>,
        house_ledger: &mut Account<'a>,
        magic_context: &mut Account<'a>,
        args: request_bet::RequestBet,
    ) -> Result<()> {
        Ok(args.process(
            wallet.info.as_view(), user.info.as_view(), config.info.as_view(), house.info.as_view(), receipt.info.as_view(), ephemeral_vault.info.as_view(),
            magic_program.info.as_view(), vault_program.info.as_view(), house_ledger.info.as_view(), magic_context.info.as_view(),
        )?)
    }

    /// The vault's settle callback for a stake: the layout joins the table's round. A player at a
    /// casino floor station names the station after the named accounts, and a player seated at the
    /// table names its seated list after that, which the bet refreshes them on; `rest` is those, or
    /// either, or nothing.
    #[instruction(discriminator = 17)]
    pub fn resolve_bet<'a>(
        &self,
        receipt: &Account<'a>,
        vault_authority: &Account<'a>,
        config: &Account<'a>,
        house: &mut Account<'a>,
        spin: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        analytics: &mut Account<'a>,
        spin_permission: &mut Account<'a>,
        permission_program: &Account<'a>,
        table: &mut Account<'a>,
        bettors: &mut Account<'a>,
        bettors_permission: &mut Account<'a>,
        magic_context: &mut Account<'a>,
        rest: &Remaining<'a>,
        args: resolve_bet::ResolveBet,
    ) -> Result<()> {
        Ok(args.process(
            receipt.info.as_view(), vault_authority.info.as_view(), config.info.as_view(), house.info.as_view(), spin.info.as_view(),
            ephemeral_vault.info.as_view(), magic_program.info.as_view(), analytics.info.as_view(),
            spin_permission.info.as_view(), permission_program.info.as_view(),
            table.info.as_view(), bettors.info.as_view(), bettors_permission.info.as_view(), magic_context.info.as_view(),
            &rest.iter().map(|account| *account.as_view()).collect::<Vec<_>>(),
        )?)
    }

    /// Draws the ball for a spin bought before tables had rounds; a spin at a round is refused.
    #[instruction(discriminator = 18)]
    pub fn request_reveal<'a>(
        &self,
        user: &Account<'a>,
        house: &mut Account<'a>,
        spin: &mut Account<'a>,
        identity: &Account<'a>,
        oracle_queue: &mut Account<'a>,
        slot_hashes: &Account<'a>,
        system_program: &Account<'a>,
        vrf_program: &Account<'a>,
    ) -> Result<()> {
        Ok(request_reveal::RequestReveal.process(
            user.info.as_view(), house.info.as_view(), spin.info.as_view(), identity.info.as_view(), oracle_queue.info.as_view(), slot_hashes.info.as_view(),
            system_program.info.as_view(), vrf_program.info.as_view(),
        )?)
    }

    /// The VRF oracle's callback for `request_reveal`. `rest` is the house, the Magic context and
    /// the Magic program when a station watches the spin, so the house can schedule the floor's
    /// publish.
    #[instruction(discriminator = 19)]
    pub fn callback_reveal<'a>(
        &self,
        vrf_identity: &Signer<'a>,
        spin: &mut Account<'a>,
        rest: &Remaining<'a>,
        args: callback_reveal::CallbackReveal,
    ) -> Result<()> {
        Ok(args.process(
            vrf_identity.info.as_view(), spin.info.as_view(),
            &rest.iter().map(|account| *account.as_view()).collect::<Vec<_>>(),
        )?)
    }

    #[instruction(discriminator = 20)]
    pub fn request_collect<'a>(
        &self,
        user: &Account<'a>,
        house: &mut Account<'a>,
        spin: &mut Account<'a>,
        receipt: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        vault_program: &Account<'a>,
        wallet: &Signer<'a>,
        house_ledger: &mut Account<'a>,
        magic_context: &mut Account<'a>,
    ) -> Result<()> {
        Ok(request_collect::RequestCollect.process(
            user.info.as_view(), house.info.as_view(), spin.info.as_view(), receipt.info.as_view(), ephemeral_vault.info.as_view(),
            magic_program.info.as_view(), vault_program.info.as_view(), wallet.info.as_view(), house_ledger.info.as_view(),
            magic_context.info.as_view(),
        )?)
    }

    /// The vault's settle callback for a payout.
    #[instruction(discriminator = 21)]
    pub fn resolve_collect<'a>(
        &self,
        receipt: &Account<'a>,
        vault_authority: &Account<'a>,
        house: &mut Account<'a>,
        spin: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        analytics: &mut Account<'a>,
        rest: &Remaining<'a>,
        args: resolve_collect::ResolveCollect,
    ) -> Result<()> {
        Ok(args.process(
            receipt.info.as_view(), vault_authority.info.as_view(), house.info.as_view(), spin.info.as_view(), ephemeral_vault.info.as_view(),
            magic_program.info.as_view(), analytics.info.as_view(),
            &rest.iter().map(|account| *account.as_view()).collect::<Vec<_>>(),
        )?)
    }

    /// Admin: adds a caller to a treasury ledger's permission, or to the permission of one of this
    /// program's own PDAs, keeping every member it has. `casino-core`'s, as on the other games.
    #[instruction(discriminator = 22)]
    pub fn add_caller<'a>(
        &self,
        admin: &Signer<'a>,
        owner: &Account<'a>,
        account: &Account<'a>,
        permission: &mut Account<'a>,
        permission_program: &Account<'a>,
        vault_program: &Account<'a>,
        args: AddCaller,
    ) -> Result<()> {
        Ok(args.process::<Roulette>(
            admin.info.as_view(), owner.info.as_view(), account.info.as_view(), permission.info.as_view(),
            permission_program.info.as_view(), vault_program.info.as_view(),
        )?)
    }

    /// Permissionless: brings a spin's permission up to the members the program names today.
    #[instruction(discriminator = 23)]
    pub fn upgrade_permissions<'a>(
        &self,
        user: &Account<'a>,
        spin: &Account<'a>,
        spin_permission: &mut Account<'a>,
        house: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        permission_program: &Account<'a>,
    ) -> Result<()> {
        Ok(upgrade_permissions::UpgradePermissions.process(
            user.info.as_view(), spin.info.as_view(), spin_permission.info.as_view(), house.info.as_view(),
            ephemeral_vault.info.as_view(), magic_program.info.as_view(), permission_program.info.as_view(),
        )?)
    }

    /// Admin: rewrites the analytics permission to exactly the members the program names today.
    #[instruction(discriminator = 24)]
    pub fn sync_analytics_permission<'a>(
        &self,
        admin: &Signer<'a>,
        analytics: &Account<'a>,
        permission: &mut Account<'a>,
        permission_program: &Account<'a>,
    ) -> Result<()> {
        Ok(sync_analytics_permission::SyncAnalyticsPermission.process(
            admin.info.as_view(), analytics.info.as_view(), permission.info.as_view(), permission_program.info.as_view(),
        )?)
    }

    /// The table's round running itself, fired by its tasks at its deadlines only: at the betting
    /// deadline it closes the betting, asks the VRF for the ball, once, and schedules the result's
    /// end; at the result's end it opens the next round if anyone is seated and stops the wheel if
    /// nobody is. Permissionless, so anyone may crank a round whose task was lost. `rest` is the
    /// table's seated list.
    #[instruction(discriminator = 25)]
    pub fn tick<'a>(
        &self,
        table: &mut Account<'a>,
        bettors: &mut Account<'a>,
        house: &mut Account<'a>,
        magic_context: &mut Account<'a>,
        magic_program: &Account<'a>,
        identity: &Account<'a>,
        oracle_queue: &mut Account<'a>,
        slot_hashes: &Account<'a>,
        system_program: &Account<'a>,
        vrf_program: &Account<'a>,
        rest: &Remaining<'a>,
        args: tick::Tick,
    ) -> Result<()> {
        let mut rest = rest.iter().map(|account| *account.as_view());
        let seated = rest.next();
        let executor = rest.next();
        Ok(args.process(
            table.info.as_view(), bettors.info.as_view(), house.info.as_view(), magic_context.info.as_view(),
            magic_program.info.as_view(), identity.info.as_view(), oracle_queue.info.as_view(), slot_hashes.info.as_view(),
            system_program.info.as_view(), vrf_program.info.as_view(), seated.as_ref(), executor.as_ref(),
        )?)
    }

    /// The VRF oracle's callback for a table's round: the ball lands on the table and on every
    /// spin in the round. `rest` is the house, the Magic context and the Magic program, then the
    /// round's spins.
    #[instruction(discriminator = 26)]
    pub fn callback_round<'a>(
        &self,
        vrf_identity: &Signer<'a>,
        table: &mut Account<'a>,
        rest: &Remaining<'a>,
        args: callback_round::CallbackRound,
    ) -> Result<()> {
        Ok(args.process(
            vrf_identity.info.as_view(), table.info.as_view(),
            &rest.iter().map(|account| *account.as_view()).collect::<Vec<_>>(),
        )?)
    }

    /// A player sits down at a table, or says they are still there: the wheel rolls while anyone
    /// is seated, and the first to sit at a still wheel starts it.
    #[instruction(discriminator = 27)]
    pub fn join_table<'a>(
        &self,
        player: &Signer<'a>,
        config: &Account<'a>,
        house: &mut Account<'a>,
        table: &mut Account<'a>,
        bettors: &mut Account<'a>,
        bettors_permission: &mut Account<'a>,
        seated: &mut Account<'a>,
        seated_permission: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        permission_program: &Account<'a>,
        magic_context: &mut Account<'a>,
        args: join_table::JoinTable,
    ) -> Result<()> {
        Ok(args.process(
            player.info.as_view(), config.info.as_view(), house.info.as_view(), table.info.as_view(), bettors.info.as_view(),
            bettors_permission.info.as_view(), seated.info.as_view(), seated_permission.info.as_view(),
            ephemeral_vault.info.as_view(), magic_program.info.as_view(), permission_program.info.as_view(),
            magic_context.info.as_view(),
        )?)
    }

    /// A player gets up from a table; once nobody is left, the wheel stops after the ball in play.
    #[instruction(discriminator = 28)]
    pub fn leave_table<'a>(
        &self,
        player: &Signer<'a>,
        seated: &mut Account<'a>,
        args: leave_table::LeaveTable,
    ) -> Result<()> {
        Ok(args.process(player.info.as_view(), seated.info.as_view())?)
    }

    /// Takes chips back off the felt while the round still takes bets: a receipt for the
    /// difference, house → player, settled at once.
    #[instruction(discriminator = 29)]
    pub fn request_pull_back<'a>(
        &self,
        wallet: &Signer<'a>,
        user: &Account<'a>,
        house: &mut Account<'a>,
        spin: &Account<'a>,
        table: &Account<'a>,
        receipt: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        vault_program: &Account<'a>,
        house_ledger: &mut Account<'a>,
        magic_context: &mut Account<'a>,
        args: request_pull_back::RequestPullBack,
    ) -> Result<()> {
        Ok(args.process(
            wallet.info.as_view(), user.info.as_view(), house.info.as_view(), spin.info.as_view(), table.info.as_view(),
            receipt.info.as_view(), ephemeral_vault.info.as_view(), magic_program.info.as_view(), vault_program.info.as_view(),
            house_ledger.info.as_view(), magic_context.info.as_view(),
        )?)
    }

    /// The vault's settle callback for chips taken back.
    #[instruction(discriminator = 30)]
    pub fn resolve_pull_back<'a>(
        &self,
        receipt: &Account<'a>,
        vault_authority: &Account<'a>,
        house: &mut Account<'a>,
        spin: &mut Account<'a>,
        table: &mut Account<'a>,
        bettors: &mut Account<'a>,
        analytics: &mut Account<'a>,
        ephemeral_vault: &Account<'a>,
        args: resolve_pull_back::ResolvePullBack,
    ) -> Result<()> {
        Ok(args.process(
            receipt.info.as_view(), vault_authority.info.as_view(), house.info.as_view(), spin.info.as_view(),
            table.info.as_view(), bettors.info.as_view(), analytics.info.as_view(), ephemeral_vault.info.as_view(),
        )?)
    }

    /// The house paying a landed spin by itself, fired by the task the ball's callback schedules.
    #[instruction(discriminator = 31)]
    pub fn pay_spin<'a>(
        &self,
        house: &mut Account<'a>,
        house_ledger: &mut Account<'a>,
        spin: &mut Account<'a>,
        player_ledger: &mut Account<'a>,
        table: &Account<'a>,
        vault_program: &Account<'a>,
        analytics: &mut Account<'a>,
        rest: &Remaining<'a>,
    ) -> Result<()> {
        let rest: Vec<_> = rest.iter().map(|account| *account.as_view()).collect();
        Ok(pay_spin::PaySpin.process(
            house.info.as_view(), house_ledger.info.as_view(), spin.info.as_view(), player_ledger.info.as_view(),
            table.info.as_view(), vault_program.info.as_view(), analytics.info.as_view(), rest.first(),
            casino_core::referral::magic_accounts(&rest),
        )?)
    }

    /// The casino floor seats a player's wallet at a table, signing with its house: `join_table`
    /// for the wallet it names. The first to sit at a still wheel starts it.
    #[instruction(discriminator = 32)]
    pub fn seat_player<'a>(
        &self,
        floor_house: &Signer<'a>,
        config: &Account<'a>,
        house: &mut Account<'a>,
        table: &mut Account<'a>,
        bettors: &mut Account<'a>,
        bettors_permission: &mut Account<'a>,
        seated: &mut Account<'a>,
        seated_permission: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        permission_program: &Account<'a>,
        magic_context: &mut Account<'a>,
        args: seat_player::SeatPlayer,
    ) -> Result<()> {
        Ok(args.process(
            floor_house.info.as_view(), config.info.as_view(), house.info.as_view(), table.info.as_view(), bettors.info.as_view(),
            bettors_permission.info.as_view(), seated.info.as_view(), seated_permission.info.as_view(),
            ephemeral_vault.info.as_view(), magic_program.info.as_view(), permission_program.info.as_view(),
            magic_context.info.as_view(),
        )?)
    }

    /// The casino floor takes a player's wallet off a table, when they leave the station or are
    /// booted from it, signing with its house. Not seated is nothing to do.
    #[instruction(discriminator = 33)]
    pub fn unseat_player<'a>(
        &self,
        floor_house: &Signer<'a>,
        seated: &mut Account<'a>,
        args: unseat_player::UnseatPlayer,
    ) -> Result<()> {
        Ok(args.process(floor_house.info.as_view(), seated.info.as_view())?)
    }

    /// The casino floor keeps a seated player's wallet from going idle, each window they bet in,
    /// signing with its house. Not seated is nothing to do; it seats nobody.
    #[instruction(discriminator = 34)]
    pub fn refresh_player<'a>(
        &self,
        floor_house: &Signer<'a>,
        seated: &mut Account<'a>,
        args: refresh_player::RefreshPlayer,
    ) -> Result<()> {
        Ok(args.process(floor_house.info.as_view(), seated.info.as_view())?)
    }

    /// "My layout for this round is `bets`": one receipt for the difference from what is down
    /// (either way, or none), settled by `resolve_set_layout`. `version` orders a player's layouts
    /// in a round. Accounts: the player's wallet or session key, then as `request_bet`, then the
    /// spin and the table (read).
    #[instruction(discriminator = 35)]
    #[allow(clippy::too_many_arguments)]
    pub fn set_layout<'a>(
        &self,
        wallet: &Signer<'a>,
        user: &Account<'a>,
        config: &Account<'a>,
        house: &mut Account<'a>,
        receipt: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        vault_program: &Account<'a>,
        house_ledger: &mut Account<'a>,
        magic_context: &mut Account<'a>,
        spin: &Account<'a>,
        table: &Account<'a>,
        args: set_layout::SetLayout,
    ) -> Result<()> {
        Ok(args.process(
            wallet.info.as_view(), user.info.as_view(), config.info.as_view(), house.info.as_view(), receipt.info.as_view(),
            ephemeral_vault.info.as_view(), magic_program.info.as_view(), vault_program.info.as_view(),
            house_ledger.info.as_view(), magic_context.info.as_view(), spin.info.as_view(), table.info.as_view(),
        )?)
    }

    /// The vault's settle callback for a `set_layout`: on `resolve_bet`'s accounts, `rest` as there.
    #[instruction(discriminator = 36)]
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_set_layout<'a>(
        &self,
        receipt: &Account<'a>,
        vault_authority: &Account<'a>,
        config: &Account<'a>,
        house: &mut Account<'a>,
        spin: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        analytics: &mut Account<'a>,
        spin_permission: &mut Account<'a>,
        permission_program: &Account<'a>,
        table: &mut Account<'a>,
        bettors: &mut Account<'a>,
        bettors_permission: &mut Account<'a>,
        magic_context: &mut Account<'a>,
        rest: &Remaining<'a>,
        args: set_layout::ResolveSetLayout,
    ) -> Result<()> {
        Ok(args.process(
            receipt.info.as_view(), vault_authority.info.as_view(), config.info.as_view(), house.info.as_view(), spin.info.as_view(),
            ephemeral_vault.info.as_view(), magic_program.info.as_view(), analytics.info.as_view(),
            spin_permission.info.as_view(), permission_program.info.as_view(),
            table.info.as_view(), bettors.info.as_view(), bettors_permission.info.as_view(), magic_context.info.as_view(),
            &rest.iter().map(|account| *account.as_view()).collect::<Vec<_>>(),
        )?)
    }

    /// The house's task crediting a referrer their cut of a paid-out spin's stake, linking the
    /// player first when it carries their spin.
    #[instruction(discriminator = 37)]
    #[allow(clippy::too_many_arguments)]
    pub fn credit_referral<'a>(
        &self,
        executor: &Account<'a>,
        house: &mut Account<'a>,
        spin: &mut Account<'a>,
        analytics: &mut Account<'a>,
        ephemeral_vault: &mut Account<'a>,
        magic_program: &Account<'a>,
        rest: &Remaining<'a>,
        args: credit_referral::CreditReferral,
    ) -> Result<()> {
        Ok(args.process(
            executor.info.as_view(), house.info.as_view(), spin.info.as_view(), analytics.info.as_view(),
            ephemeral_vault.info.as_view(), magic_program.info.as_view(),
            &rest.iter().map(|account| *account.as_view()).collect::<Vec<_>>(),
        )?)
    }

    /// The house's task finding the referrer behind a code an unlinked player's bet named.
    #[instruction(discriminator = 38)]
    #[allow(clippy::too_many_arguments)]
    pub fn link_referral<'a>(
        &self,
        executor: &Account<'a>,
        house: &mut Account<'a>,
        code: &Account<'a>,
        spin: &Account<'a>,
        magic_context: &mut Account<'a>,
        magic_program: &Account<'a>,
        args: link_referral::LinkReferral,
    ) -> Result<()> {
        Ok(args.process(
            executor.info.as_view(), house.info.as_view(), code.info.as_view(), spin.info.as_view(),
            magic_context.info.as_view(), magic_program.info.as_view(),
        )?)
    }

    /// Asks the house to pay a referrer what they are owed. Anyone may send it.
    #[instruction(discriminator = 39)]
    pub fn claim_referral<'a>(
        &self,
        claimer: &Signer<'a>,
        user: &Account<'a>,
        house: &mut Account<'a>,
        spin: &Account<'a>,
        magic_context: &mut Account<'a>,
        magic_program: &Account<'a>,
    ) -> Result<()> {
        Ok(claim_referral::ClaimReferral.process(
            claimer.info.as_view(), user.info.as_view(), house.info.as_view(), spin.info.as_view(),
            magic_context.info.as_view(), magic_program.info.as_view(),
        )?)
    }

    /// The house's task paying a referrer what they are owed, into their own ledger.
    #[instruction(discriminator = 40)]
    #[allow(clippy::too_many_arguments)]
    pub fn pay_referral<'a>(
        &self,
        executor: &Account<'a>,
        house: &mut Account<'a>,
        house_ledger: &mut Account<'a>,
        spin: &mut Account<'a>,
        player_ledger: &mut Account<'a>,
        vault_program: &Account<'a>,
        analytics: &mut Account<'a>,
    ) -> Result<()> {
        Ok(pay_referral::PayReferral.process(
            executor.info.as_view(), house.info.as_view(), house_ledger.info.as_view(), spin.info.as_view(),
            player_ledger.info.as_view(), vault_program.info.as_view(), analytics.info.as_view(),
        )?)
    }
}
