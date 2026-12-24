pub mod base;
pub mod bitfield;
mod formula;
pub mod linear;
pub mod logic;
mod prepared;
mod resolve;
pub mod table_lookup;
pub mod text;
pub mod types;

pub use base::ConversionBlock;
pub use bitfield::*;
pub use linear::*;
pub(crate) use prepared::Prepared;
pub use table_lookup::*;
pub use text::*;
pub use types::ConversionType;

#[cfg(test)]
mod test_deep_chains;

#[cfg(test)]
mod simple_test;
