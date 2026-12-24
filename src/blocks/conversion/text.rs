use super::linear::extract_numeric;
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
/// resolved, reading it from `file_data`: a text, a nested conversion, or —
/// when it is neither or lies outside the file — `block`'s default conversion
/// (else the value unchanged).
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
    match block.get_default_conversion() {
        Some(default_conversion) => default_conversion.apply_decoded(value, &[]),
        None => Ok(value),
    }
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
    let link = *block.cc_ref.get(idx).unwrap_or(&0);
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
    let link = *block.cc_ref.get(idx).unwrap_or(&0);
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

pub fn apply_text_to_value(
    block: &ConversionBlock,
    value: DecodedValue,
    file_data: &[u8],
) -> Result<DecodedValue, MdfError> {
    let input = match value {
        DecodedValue::String(s) => s,
        other => return Ok(other),
    };
    let n = block.cc_ref.len();

    // First try to use resolved data if available.
    // Iterate in cc_ref index order (0..n) so the FIRST matching reference
    // wins deterministically (the HashMap has arbitrary iteration order).
    if let Some(resolved_texts) = &block.resolved_texts {
        for i in 0..n {
            if let Some(resolved_text) = resolved_texts.get(&i)
                && input == *resolved_text
            {
                if i < block.cc_val.len() {
                    return Ok(DecodedValue::Float(block.cc_val[i]));
                } else {
                    return Ok(DecodedValue::Unknown);
                }
            }
        }
        // If we have resolved texts but no match found, return default or unknown
        if block.cc_val.len() > n {
            return Ok(DecodedValue::Float(block.cc_val[n]));
        } else {
            return Ok(DecodedValue::Unknown);
        }
    }

    // Fallback to legacy behavior if no resolved data (for backward compatibility)
    for i in 0..n {
        let link = block.cc_ref[i];
        if link == 0 {
            continue;
        }
        if let Some(key_str) = read_string_block(file_data, link)?
            && input == key_str
        {
            if i < block.cc_val.len() {
                return Ok(DecodedValue::Float(block.cc_val[i]));
            } else {
                return Ok(DecodedValue::Unknown);
            }
        }
    }
    if block.cc_val.len() > n {
        Ok(DecodedValue::Float(block.cc_val[n]))
    } else {
        Ok(DecodedValue::Unknown)
    }
}

pub fn apply_text_to_text(
    block: &ConversionBlock,
    value: DecodedValue,
    file_data: &[u8],
) -> Result<DecodedValue, MdfError> {
    let input = match value {
        DecodedValue::String(s) => s,
        other => return Ok(other),
    };
    let pairs = block.cc_ref.len().saturating_sub(1) / 2;

    // First try to use resolved data if available
    if let Some(resolved_texts) = &block.resolved_texts {
        for i in 0..pairs {
            let key_idx = 2 * i;
            let output_idx = 2 * i + 1;

            if let Some(key_str) = resolved_texts.get(&key_idx)
                && *key_str == input
            {
                return if let Some(output_str) = resolved_texts.get(&output_idx) {
                    Ok(DecodedValue::String(output_str.clone()))
                } else {
                    Ok(DecodedValue::String(input))
                };
            }
        }
        // Default case with resolved texts
        let default_idx = 2 * pairs;
        if let Some(default_str) = resolved_texts.get(&default_idx) {
            return Ok(DecodedValue::String(default_str.clone()));
        } else {
            return Ok(DecodedValue::String(input));
        }
    }

    // Fallback to legacy behavior if no resolved data (for backward compatibility)
    for i in 0..pairs {
        let key_link = block.cc_ref[2 * i];
        let output_link = block.cc_ref[2 * i + 1];
        if let Some(key_str) = read_string_block(file_data, key_link)?
            && key_str == input
        {
            return if output_link == 0 {
                Ok(DecodedValue::String(input))
            } else {
                Ok(read_string_block(file_data, output_link)?
                    .map(DecodedValue::String)
                    .unwrap_or(DecodedValue::String(input)))
            };
        }
    }
    let default_link = *block.cc_ref.get(2 * pairs).unwrap_or(&0);
    if default_link == 0 {
        Ok(DecodedValue::String(input))
    } else {
        Ok(read_string_block(file_data, default_link)?
            .map(DecodedValue::String)
            .unwrap_or(DecodedValue::String(input)))
    }
}
