use bytemuck::{Pod, Zeroable};
use casino_core::shelf::Shelf;

pub const DISCRIMINATOR: u64 = 1;
pub const VERSION:       u64 = 1;

/// Starting shelf size, not a ceiling — `GrowConfig` buys more room.
pub const INITIAL_TABLES: usize = 4;

/// `TableConfig::shown_in` bits: which front ends list the table.
pub const SHOWN_IN_ARCADE: u32 = 1 << 0;
pub const SHOWN_IN_CASINO: u32 = 1 << 1;

/// One table on the shelf: what it accepts and the most it pays. The wheel and the pays are the
/// engine's and the same at every table; what differs is the money.
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy, PartialEq, Debug)]
pub struct TableConfig {
    /// The chip: every bet is a whole number of these.
    pub step:       u64,
    /// The least one spot may carry.
    pub min_bet:    u64,
    /// The most one spot may carry, counting every chip the layout puts on it.
    pub max_bet:    u64,
    /// The most one spin may return on its worst pocket, the stake included. What sizes the
    /// house's exposure — straight-ups on every number are each within `max_bet` and still
    /// cannot all win.
    pub max_payout: u64,
    /// `SHOWN_IN_*` bits: which front ends list the table. Not read by the program.
    pub shown_in:   u32,
    /// Zero on the shelf. In a spin's copy of the terms: the version of the layout `SetLayout`
    /// last wrote for the round (`Spin::layout_version`).
    pub _pad:       u32,
    /// What this table bets and pays in. All-zero is native SOL.
    pub mint:       [u8; 32],
}

/// `["config"]` — the shelf: a `casino_core::shelf::Header`, then the TableConfigs it publishes
/// packed end to end, cast by offset.
pub type Config = Shelf<TableConfig, VERSION>;

pub const TABLE_SIZE: usize = size_of::<TableConfig>();

// The stride must stay a multiple of 8, or bytemuck rejects the misaligned slice at runtime.
const _: () = assert!(TABLE_SIZE % 8 == 0);
const _: () = assert!(TABLE_SIZE == 72);
