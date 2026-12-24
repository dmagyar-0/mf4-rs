//! MDF 4.1-compliant writer module for mf4-rs
//!
//! This module provides a safe, extensible API for writing MDF blocks to disk,
//! guaranteeing little-endian encoding, 8-byte alignment, and zero-padding.

/// The block structs the closures of the `add_*_with` methods edit.
pub use crate::blocks::{channel_block::ChannelBlock, channel_group_block::ChannelGroupBlock};
pub mod mdf_writer;
pub use mdf_writer::MdfWriter;
pub use mdf_writer::data::ColumnData;
