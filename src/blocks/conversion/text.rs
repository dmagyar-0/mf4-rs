use std::borrow::Cow;

use super::linear::extract_numeric;
use super::logic::RAW_WORKS;
use crate::blocks::common::{BlockHeader, BlockParse, bytes_from, read_string_block, slice_at};
use crate::blocks::conversion::base::ConversionBlock;
use crate::error::MdfError;
use crate::value::DecodedValue;

/// Given `cc_val = [min0, max0, min1, max1, …]`, return the first index where
/// `raw` falls into `[min_i, max_i]`.
/// If no range matches, returns `n` (the default index).
pub fn find_range_to_text_index(cc_val: &[f64], raw: f64, inclusive_upper: bool) -> usize {
    let len = cc_val.len();
    if len < 2 || !len.is_multiple_of(2) {
        return 0;
    }
    let n = len / 2;
    for i in 0..n {
        let min = cc_val[2 * i];
        let max = cc_val[2 * i + 1];
        if inclusive_upper {
            if raw >= min && raw <= max {
                return i;
            }
        } else {
            if raw >= min && raw < max {
                return i;
            }
        }
    }
    n
}

/// Apply the reference at `link` of a conversion whose dependencies were not
/// resolved, reading it from `file_data`: a text or a nested conversion. It is
/// an error when it is neither or lies outside the file.
fn apply_unresolved_reference(
    block: &ConversionBlock,
    link: u64,
    value: DecodedValue,
    file_data: &[u8],
) -> Result<DecodedValue, MdfError> {
    if let Ok(header) = slice_at(file_data, link, 24) {
        match BlockHeader::from_bytes(header)?.id.as_str() {
            "##TX" => {
                if let Some(text) = read_string_block(file_data, link)? {
                    return Ok(DecodedValue::String(text));
                }
            }
            "##CC" => return nested_at(file_data, link)?.apply_decoded(value, &[]),
            _ => {}
        }
    }
    Err(block.broken_reference(link))
}

/// The conversion at `link` with all its dependencies resolved. Resolving
/// detects cycles, which applying unresolved blocks one inside the other would
/// follow until the stack overflows.
pub(super) fn nested_at(file_data: &[u8], link: u64) -> Result<ConversionBlock, MdfError> {
    let mut nested = ConversionBlock::from_bytes(bytes_from(file_data, link, 24)?)?;
    nested.resolve_all_dependencies_with_address(file_data, link)?;
    Ok(nested)
}

pub fn apply_value_to_text(
    block: &ConversionBlock,
    value: DecodedValue,
    file_data: &[u8],
) -> Result<DecodedValue, MdfError> {
    let raw = match extract_numeric(&value) {
        Some(x) => x,
        None => return Ok(value),
    };
    let matched = block.cc_val.iter().position(|&k| k == raw);
    value_to_text_at(block, value, matched, file_data)
}

/// The numeric `value`, whose key is at `matched` in the table of `block`.
pub(super) fn value_to_text_at(
    block: &ConversionBlock,
    value: DecodedValue,
    matched: Option<usize>,
    file_data: &[u8],
) -> Result<DecodedValue, MdfError> {
    let is_match = matched.is_some();
    // On no match, fall through to the default entry (index cc_val.len()).
    let idx = matched.unwrap_or(block.cc_val.len());

    // First try to use resolved data if available
    if let Some(resolved_text) = block.get_resolved_text(idx) {
        return Ok(DecodedValue::String(resolved_text.clone()));
    }

    if let Some(resolved_conversion) = block.get_resolved_conversion(idx) {
        return resolved_conversion.apply_decoded(value, &[]); // Use empty file_data for resolved conversions
    }

    // If no match found and we have a default conversion, use it
    if !is_match && let Some(default_conversion) = block.get_default_conversion() {
        return default_conversion.apply_decoded(value, &[]);
    }

    // Fallback to legacy behavior if no resolved data (for backward compatibility)
    let link = match block.cc_ref.get(idx) {
        Some(&link) => link,
        None if is_match => return Err(block.incomplete()),
        None => 0,
    };
    if link == 0 {
        return if is_match {
            // A matched key whose text link is NIL yields an empty string
            // (asammdf yields empty bytes).
            Ok(DecodedValue::String(String::new()))
        } else if let Some(default_conversion) = block.get_default_conversion() {
            default_conversion.apply_decoded(value, &[])
        } else {
            // No match and NIL/missing default: pass the raw value through
            // unchanged (matches asammdf and CANape).
            Ok(value)
        };
    }

    apply_unresolved_reference(block, link, value, file_data)
}

pub fn apply_range_to_text(
    block: &ConversionBlock,
    value: DecodedValue,
    file_data: &[u8],
) -> Result<DecodedValue, MdfError> {
    let raw = match extract_numeric(&value) {
        Some(x) => x,
        None => return Ok(value),
    };
    if !block.cc_val.len().is_multiple_of(2) {
        return Err(block.incomplete());
    }
    let inclusive_upper = matches!(value, DecodedValue::UnsignedInteger(_) | DecodedValue::SignedInteger(_));
    let idx = find_range_to_text_index(&block.cc_val, raw, inclusive_upper);
    let n_ranges = block.cc_val.len() / 2;
    let is_match = idx < n_ranges;

    // First try to use resolved data if available
    if let Some(resolved_text) = block.get_resolved_text(idx) {
        return Ok(DecodedValue::String(resolved_text.clone()));
    }

    if let Some(resolved_conversion) = block.get_resolved_conversion(idx) {
        return resolved_conversion.apply_decoded(value, &[]); // Use empty file_data for resolved conversions
    }

    // If no range matched (idx == n_ranges) and we have a default conversion, use it
    if !is_match && let Some(default_conversion) = block.get_default_conversion() {
        return default_conversion.apply_decoded(value, &[]);
    }

    // Fallback to legacy behavior if no resolved data (for backward compatibility)
    let link = match block.cc_ref.get(idx) {
        Some(&link) => link,
        None if is_match => return Err(block.incomplete()),
        None => 0,
    };
    if link == 0 {
        return if is_match {
            // A matched range whose text link is NIL yields an empty string
            // (asammdf yields empty bytes).
            Ok(DecodedValue::String(String::new()))
        } else if let Some(default_conversion) = block.get_default_conversion() {
            default_conversion.apply_decoded(value, &[])
        } else {
            // No match and NIL/missing default: pass the raw value through
            // unchanged (matches asammdf and CANape).
            Ok(value)
        };
    }

    apply_unresolved_reference(block, link, value, file_data)
}

/// The text at reference `i` of `block`, `None` when there is no reference.
/// One that leads to no text is an error.
fn text_at<'a>(block: &'a ConversionBlock, i: usize, file_data: &[u8]) -> Result<Option<Cow<'a, str>>, MdfError> {
    if let Some(text) = block.get_resolved_text(i) {
        return Ok(Some(Cow::Borrowed(text)));
    }
    let link = block.cc_ref.get(i).copied().unwrap_or(0);
    if link == 0 {
        return Ok(None);
    }
    let is_text = slice_at(file_data, link, 24).is_ok_and(|header| header.starts_with(b"##TX"));
    let text = if is_text {
        read_string_block(file_data, link)?
    } else {
        None
    };
    match text {
        Some(text) => Ok(Some(Cow::Owned(text))),
        None => Err(block.broken_reference(link)),
    }
}

/// The text that `block`, a conversion of texts, applies to. `Err` holds the
/// result for any other value.
fn text_input(block: &ConversionBlock, value: DecodedValue) -> Result<String, Result<DecodedValue, MdfError>> {
    match value {
        DecodedValue::String(text) => Ok(text),
        value if extract_numeric(&value).is_some() => Err(Err(MdfError::Unsupported(format!(
            "the {:?} conversion of a number ({RAW_WORKS})",
            block.cc_type
        )))),
        other => Err(Ok(other)),
    }
}

pub fn apply_text_to_value(
    block: &ConversionBlock,
    value: DecodedValue,
    file_data: &[u8],
) -> Result<DecodedValue, MdfError> {
    let input = match text_input(block, value) {
        Ok(input) => input,
        Err(result) => return result,
    };
    let n = block.cc_ref.len();
    // The first matching reference wins.
    for i in 0..n {
        if text_at(block, i, file_data)?.is_some_and(|key| key == input) {
            let value = block.cc_val.get(i).ok_or_else(|| block.incomplete())?;
            return Ok(DecodedValue::Float(*value));
        }
    }
    Ok(block
        .cc_val
        .get(n)
        .map_or(DecodedValue::Unknown, |v| DecodedValue::Float(*v)))
}

pub fn apply_text_to_text(
    block: &ConversionBlock,
    value: DecodedValue,
    file_data: &[u8],
) -> Result<DecodedValue, MdfError> {
    let input = match text_input(block, value) {
        Ok(input) => input,
        Err(result) => return result,
    };
    let pairs = block.cc_ref.len().saturating_sub(1) / 2;
    let mut output = 2 * pairs; // the default
    for i in 0..pairs {
        if text_at(block, 2 * i, file_data)?.is_some_and(|key| key == input) {
            output = 2 * i + 1;
            break;
        }
    }
    // Without an output the text stays as it is.
    let text = text_at(block, output, file_data)?.map(Cow::into_owned);
    Ok(DecodedValue::String(text.unwrap_or(input)))
}
