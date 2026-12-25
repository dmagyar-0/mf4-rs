use super::{bitfield, linear, table_lookup, text};
use crate::blocks::conversion::base::ConversionBlock;
use crate::blocks::conversion::types::ConversionType;
use crate::error::MdfError;
use crate::value::DecodedValue;

impl ConversionBlock {
    /// Applies the conversion formula to a decoded channel value.
    ///
    /// Depending on the conversion type, this method either returns a numeric value
    /// (wrapped as DecodedValue::Float) or a character string (wrapped as DecodedValue::String).
    /// A conversion that cannot be applied (an unknown type, a formula that cannot be evaluated,
    /// missing coefficients, a broken reference) is an error: the raw value is never returned in place of the
    /// physical one.
    ///
    /// # Parameters
    /// * `value`: The already-decoded channel value (as DecodedValue).
    ///
    /// # Returns
    /// A DecodedValue where numeric conversion types yield a Float and string conversion types yield a String.
    pub fn apply_decoded(&self, value: DecodedValue, file_data: &[u8]) -> Result<DecodedValue, MdfError> {
        match self.cc_type {
            ConversionType::Identity => Ok(value),
            ConversionType::Linear => linear::apply_linear(self, value),
            ConversionType::Rational => linear::apply_rational(self, value),
            ConversionType::Algebraic => linear::apply_algebraic(self, value),
            ConversionType::TableLookupInterp => table_lookup::apply_table_lookup(self, value, true),
            ConversionType::TableLookupNoInterp => table_lookup::apply_table_lookup(self, value, false),
            ConversionType::RangeLookup => table_lookup::apply_range_lookup(self, value),
            ConversionType::ValueToText => text::apply_value_to_text(self, value, file_data),
            ConversionType::RangeToText => text::apply_range_to_text(self, value, file_data),
            ConversionType::TextToValue => text::apply_text_to_value(self, value, file_data),
            ConversionType::TextToText => text::apply_text_to_text(self, value, file_data),
            ConversionType::BitfieldText => bitfield::apply_bitfield_text(self, value, file_data),
            ConversionType::Unknown(kind) => Err(MdfError::Unsupported(format!(
                "conversion type {kind} (the raw values can still be read)"
            ))),
        }
    }

    /// The error for a reference at `link` that is no text or conversion.
    pub(super) fn broken_reference(&self, link: u64) -> MdfError {
        MdfError::InvalidFile(format!(
            "the {:?} conversion refers to {link:#x}, where there is no text or conversion (the raw values can still \
             be read)",
            self.cc_type
        ))
    }

    /// The error for a conversion that lacks what its type needs.
    pub(super) fn incomplete(&self) -> MdfError {
        MdfError::InvalidFile(format!(
            "the {:?} conversion has no usable parameters (the raw values can still be read)",
            self.cc_type
        ))
    }
}
