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
//! RequestBet / SetLayout ─ settle ─▶ layout on the spin (Bought), in the table's round
//!                                    (a bet at a still wheel opens the round and schedules its Tick)
//! Tick at the deadline ──▶ betting closed (Spinning) ── VRF ──▶ CallbackRound:
//!                          the ball lands on the table and on every spin in the round (Rolled)
//! PaySpin, the house's task ──▶ paid, spin Collected                 (a loss moves nothing)
//! ```
//!
//! The whole layout is committed and paid for before the betting closes and the ball is asked
//! for, and the ball is a single seed nobody has a say in, so there is nothing to choose once it
//! lands: the house pays every spin by itself, and a spin its payout missed is collected by
//! `RequestCollect`, which anyone may send.

use solarium::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use solarium_program::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use solarium_program::{Account, Remaining, Signer};

// Public, so a client generated from the block below finds its argument types where it names them.
pub use casino_core::admin::*;
pub use casino_core::play::{ClaimReferral, CreditReferral, LinkReferral, PayReferral, PlayedEnough, UpgradePermissions};
pub use crate::instructions::*;

use crate::instructions::join_table::Wheel;
use crate::instructions::resolve_bet::Felt;
use casino_core::request::Request;

pub mod constants;
pub mod migrations {
    pub mod markers;
}
pub mod error;

pub mod instructions {
    pub mod initialize;
    pub mod set_table;
    pub mod close_spin;

    pub mod request_bet;
    pub mod resolve_bet;
    pub mod request_collect;
    pub mod resolve_collect;


    pub mod tick;
    pub mod callback_round;
    pub mod join_table;
    pub mod leave_table;
    pub mod set_layout;
    pub mod pay_spin;
}

pub mod state;

pub mod utils {
    pub mod accounts;
    pub mod layout;
    pub mod payout;
    pub mod referral;
    pub mod round;
}

// Each discriminator is the little-endian u64 an instruction starts with: append-only and never
// reused — renumbering would silently repoint a client. 0 is a no-op (a house withdrawal's receipt
// calls it back); 15, 18, 19, 29 and 30 are answered by nothing. The settle and VRF callbacks are
// called back by these numbers, so they can no more move than the rest.
//
// 1–14 are the same numbers, for the same instructions, as the other games on the shelf: they are
// all `casino-core`'s, and one set of operator tools (`casino-ops`) drives them all. Accounts are
// taken in the order listed; any past the last are ignored.
//
// `Signer` stands only where the handler's first check was that very signature, so a refusal
// still reads MissingRequiredSignature. The callbacks' authorities stay plain accounts: they are
// checked against a known key, and refused with the game's own error.
/// The accounts an instruction is handed past its named ones.
#[cfg(not(target_arch = "wasm32"))]
fn views(rest: &Remaining) -> Vec<casino_core::chain::AccountInfo> {
    rest.iter().map(|account| *account.as_view()).collect()
}

#[program(
    id = "roULPZup65qGoWNTNz3zinCeGei2mFg9Mvs3txXtPGn",
    include(
        "casino-core/instructions/admin.rs",
        delegate = 2, undelegate = 3, request_undelegation = 4, open_ledger = 8,
        delegate_treasury = 9, undelegate_treasury = 10, close_ledger = 11, authorize_treasury = 12,
        set_privacy = 13, withdraw_house = 14, add_caller = 22, sync_analytics_permission = 24,
    ),
    include(
        "casino-core/instructions/play.rs",
        upgrade_permissions = 23, played_enough = 41, credit_referral = 37, link_referral = 38,
        claim_referral = 39, pay_referral = 40,
    ),
)]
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







    /// Answered with nothing, whatever the accounts: the callback of a house withdrawal's
    /// receipt, which has nothing left to do once the vault has moved the value.
    #[instruction(discriminator = 0)]
    pub fn noop(&self) -> Result<()> {
        Ok(())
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
            &Request {
                wallet: wallet.info.as_view(), user: user.info.as_view(), house: house.info.as_view(),
                receipt: receipt.info.as_view(), ephemeral_vault: ephemeral_vault.info.as_view(),
                magic_program: magic_program.info.as_view(), vault_program: vault_program.info.as_view(),
                house_ledger: house_ledger.info.as_view(), magic_context: magic_context.info.as_view(),
            },
            config.info.as_view(),
        )?)
    }

    /// The vault's settle callback for a stake: the layout joins the table's round. A player seated
    /// at the table names its seated list after the named accounts, which the bet refreshes them
    /// on; `rest` is that, or nothing.
    #[instruction(discriminator = 17)]
    pub fn resolve_bet<'a>(
        &self,
        _receipt: &Account<'a>,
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
        Ok(args.process(&Felt {
            vault_authority: vault_authority.info.as_view(), config_account: config.info.as_view(), house: house.info.as_view(),
            spin_account: spin.info.as_view(), ephemeral_vault: ephemeral_vault.info.as_view(),
            magic_program: magic_program.info.as_view(), analytics_account: analytics.info.as_view(),
            spin_permission: spin_permission.info.as_view(), permission_program: permission_program.info.as_view(),
            table_account: table.info.as_view(), bettors_account: bettors.info.as_view(),
            bettors_permission: bettors_permission.info.as_view(), magic_context: magic_context.info.as_view(),
            rest: &views(rest),
        })?)
    }

    /// Asks the vault to pay a landed spin the house's own payout has not collected.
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
            &Request {
                wallet: wallet.info.as_view(), user: user.info.as_view(), house: house.info.as_view(),
                receipt: receipt.info.as_view(), ephemeral_vault: ephemeral_vault.info.as_view(),
                magic_program: magic_program.info.as_view(), vault_program: vault_program.info.as_view(),
                house_ledger: house_ledger.info.as_view(), magic_context: magic_context.info.as_view(),
            },
            spin.info.as_view(),
        )?)
    }

    /// The vault's settle callback for a payout. `rest` is the Magic context, which a referred
    /// spin's credit is scheduled with.
    #[instruction(discriminator = 21)]
    pub fn resolve_collect<'a>(
        &self,
        _receipt: &Account<'a>,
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
            vault_authority.info.as_view(), house.info.as_view(), spin.info.as_view(), ephemeral_vault.info.as_view(),
            magic_program.info.as_view(), analytics.info.as_view(), &views(rest),
        )?)
    }




    /// The round's own task, known by the marker on the bettors' list: at the betting deadline it
    /// closes the betting, asks the VRF for the ball, once, and schedules the result's end; at the
    /// result's end it opens the next round if anyone is seated and stops the wheel if nobody is.
    #[instruction(discriminator = 25)]
    #[allow(clippy::too_many_arguments)]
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
        seated: &Account<'a>,
        args: tick::Tick,
    ) -> Result<()> {
        Ok(args.process(
            table.info.as_view(), bettors.info.as_view(), house.info.as_view(), magic_context.info.as_view(),
            magic_program.info.as_view(), identity.info.as_view(), oracle_queue.info.as_view(), slot_hashes.info.as_view(),
            system_program.info.as_view(), vrf_program.info.as_view(), seated.info.as_view(),
        )?)
    }

    /// The VRF oracle's callback for a table's round: the ball lands on the table and on every
    /// spin in the round. `rest` is the house, the Magic context and the Magic program, then the
    /// round's spins, then the table's list of them.
    #[instruction(discriminator = 26)]
    pub fn callback_round<'a>(
        &self,
        vrf_identity: &Signer<'a>,
        table: &mut Account<'a>,
        rest: &Remaining<'a>,
        args: callback_round::CallbackRound,
    ) -> Result<()> {
        Ok(args.process(vrf_identity.info.as_view(), table.info.as_view(), &views(rest))?)
    }

    /// A player sits down at a table, or says they are still there: the wheel rolls while anyone
    /// is seated, and the first to sit at a still wheel starts it. Seats the wallet `user`; the
    /// signer is the wallet, or a key its session store allows here.
    #[instruction(discriminator = 27)]
    #[allow(clippy::too_many_arguments)]
    pub fn join_table<'a>(
        &self,
        signer: &Signer<'a>,
        user: &Account<'a>,
        session_store: &Account<'a>,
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
            signer.info.as_view(), user.info.as_view(), session_store.info.as_view(),
            &Wheel {
                config_account: config.info.as_view(), house: house.info.as_view(), table_account: table.info.as_view(),
                bettors_account: bettors.info.as_view(), bettors_permission: bettors_permission.info.as_view(),
                seated_account: seated.info.as_view(), seated_permission: seated_permission.info.as_view(),
                ephemeral_vault: ephemeral_vault.info.as_view(), magic_program: magic_program.info.as_view(),
                permission_program: permission_program.info.as_view(), magic_context: magic_context.info.as_view(),
            },
        )?)
    }

    /// A player gets up from a table; once nobody is left, the wheel stops after the ball in play.
    #[instruction(discriminator = 28)]
    pub fn leave_table<'a>(
        &self,
        signer: &Signer<'a>,
        user: &Account<'a>,
        session_store: &Account<'a>,
        seated: &mut Account<'a>,
        args: leave_table::LeaveTable,
    ) -> Result<()> {
        Ok(args.process(signer.info.as_view(), user.info.as_view(), session_store.info.as_view(), seated.info.as_view())?)
    }

    /// The house paying a landed spin by itself, fired by the task the ball's callback schedules.
    #[instruction(discriminator = 31)]
    #[allow(clippy::too_many_arguments)]
    pub fn pay_spin<'a>(
        &self,
        house: &mut Account<'a>,
        house_ledger: &mut Account<'a>,
        spin: &mut Account<'a>,
        player_ledger: &mut Account<'a>,
        vault_program: &Account<'a>,
        analytics: &mut Account<'a>,
        magic_context: &mut Account<'a>,
        magic_program: &Account<'a>,
        args: pay_spin::PaySpin,
    ) -> Result<()> {
        Ok(args.process(
            house.info.as_view(), house_ledger.info.as_view(), spin.info.as_view(), player_ledger.info.as_view(),
            vault_program.info.as_view(), analytics.info.as_view(), magic_context.info.as_view(),
            magic_program.info.as_view(),
        )?)
    }

    /// "My layout for this round is `bets`": one receipt for the difference from what is down
    /// (either way, or none), settled by `resolve_set_layout`. `version` orders a player's layouts
    /// in a round. Accounts: `request_bet`'s, then the spin and the table (read), then the player's
    /// session store at the vault.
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
        spin: &mut Account<'a>,
        table: &Account<'a>,
        session_store: &Account<'a>,
        args: set_layout::SetLayout,
    ) -> Result<()> {
        Ok(args.process(
            &Request {
                wallet: wallet.info.as_view(), user: user.info.as_view(), house: house.info.as_view(),
                receipt: receipt.info.as_view(), ephemeral_vault: ephemeral_vault.info.as_view(),
                magic_program: magic_program.info.as_view(), vault_program: vault_program.info.as_view(),
                house_ledger: house_ledger.info.as_view(), magic_context: magic_context.info.as_view(),
            },
            config.info.as_view(), spin.info.as_view(), table.info.as_view(), session_store.info.as_view(),
        )?)
    }

    /// The vault's settle callback for a `set_layout`: on `resolve_bet`'s accounts, `rest` as there.
    #[instruction(discriminator = 36)]
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_set_layout<'a>(
        &self,
        _receipt: &Account<'a>,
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
        Ok(args.process(&Felt {
            vault_authority: vault_authority.info.as_view(), config_account: config.info.as_view(), house: house.info.as_view(),
            spin_account: spin.info.as_view(), ephemeral_vault: ephemeral_vault.info.as_view(),
            magic_program: magic_program.info.as_view(), analytics_account: analytics.info.as_view(),
            spin_permission: spin_permission.info.as_view(), permission_program: permission_program.info.as_view(),
            table_account: table.info.as_view(), bettors_account: bettors.info.as_view(),
            bettors_permission: bettors_permission.info.as_view(), magic_context: magic_context.info.as_view(),
            rest: &views(rest),
        })?)
    }





}
