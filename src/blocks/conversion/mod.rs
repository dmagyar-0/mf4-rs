pub mod base;
pub mod types;
mod formula;
mod resolve;
pub mod logic;
pub mod linear;
pub mod table_lookup;
pub mod text;
pub mod bitfield;

pub use base::ConversionBlock;
pub use types::ConversionType;
pub use linear::*;
pub use table_lookup::*;
pub use text::*;
pub use bitfield::*;

#[cfg(test)]
mod test_deep_chains;

#[cfg(test)]
mod simple_test;
