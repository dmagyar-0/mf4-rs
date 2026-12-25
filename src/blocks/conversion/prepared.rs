//! What a read works out once about its conversion, instead of once per value.

use std::collections::HashMap;

use super::formula::Formula;
use super::linear::extract_numeric;
use super::text::value_to_text_at;
use super::{ConversionBlock, ConversionType};
use crate::error::MdfError;
use crate::value::DecodedValue;

/// Applies a resolved conversion, with the result of
/// [`ConversionBlock::apply_decoded`].
pub(crate) enum Prepared {
    Formula(Formula),
    /// Position of each key of a value-to-text table, by its bits. A zero is
    /// stored as `0.0`, and `NaN` equals no value.
    Keys(HashMap<u64, usize>),
    /// Nothing to work out.
    /// (or an error, which each value gives).
    Direct,
}

/// Fewest keys worth a map.
const MIN_KEYS: usize = 16;

fn key(value: f64) -> Option<u64> {
    (!value.is_nan()).then(|| if value == 0.0 { 0 } else { value.to_bits() })
}

impl Prepared {
    pub(crate) fn new(block: &ConversionBlock) -> Self {
        match (&block.cc_type, &block.formula) {
            (ConversionType::Algebraic, Some(formula)) => {
                Formula::parse(formula).map_or(Prepared::Direct, Prepared::Formula)
            }
            (ConversionType::ValueToText, _) if block.cc_val.len() >= MIN_KEYS => {
                let mut keys = HashMap::with_capacity(block.cc_val.len());
                for (i, &value) in block.cc_val.iter().enumerate() {
                    if let Some(key) = key(value) {
                        keys.entry(key).or_insert(i); // the first one counts
                    }
                }
                Prepared::Keys(keys)
            }
            _ => Prepared::Direct,
        }
    }

    pub(crate) fn apply(&self, block: &ConversionBlock, value: DecodedValue) -> Result<DecodedValue, MdfError> {
        match (self, extract_numeric(&value)) {
            (Prepared::Formula(formula), Some(raw)) => Ok(DecodedValue::Float(formula.eval(raw))),
            (Prepared::Keys(keys), Some(raw)) => {
                let matched = key(raw).and_then(|key| keys.get(&key).copied());
                value_to_text_at(block, value, matched, &[])
            }
            _ => block.apply_decoded(value, &[]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::common::BlockParse;

    #[test]
    fn a_prepared_conversion_gives_the_same_values() {
        // `##CC` with 4 links, one reference per text.
        let conversion = |kind: u8, refs: u16, values: &[f64]| {
            let length = 24 + 8 * (4 + refs as usize) + 24 + 8 * values.len();
            let mut bytes = b"##CC\0\0\0\0".to_vec();
            bytes.extend((length as u64).to_le_bytes());
            bytes.extend((4 + refs as u64).to_le_bytes());
            bytes.resize(24 + 8 * (4 + refs as usize), 0);
            bytes.extend([kind, 0, 0, 0]);
            bytes.extend(refs.to_le_bytes());
            bytes.extend((values.len() as u16).to_le_bytes());
            bytes.extend([0; 16]);
            values.iter().for_each(|v| bytes.extend(v.to_le_bytes()));
            ConversionBlock::from_bytes(&bytes).unwrap()
        };
        let mut keys: Vec<f64> = (0..40).map(|i| (i % 30) as f64 - 5.0).collect();
        keys[7] = f64::NAN;
        keys[8] = -0.0;
        keys[9] = f64::INFINITY;
        let mut table = conversion(7, 41, &keys);
        table.resolved_texts = Some((0..=40).map(|i| (i, format!("text {i}"))).collect());
        assert!(matches!(Prepared::new(&table), Prepared::Keys(_)));
        let mut formula = conversion(3, 1, &[]);
        formula.formula = Some("2 * X + sin(X)".into());
        assert!(matches!(Prepared::new(&formula), Prepared::Formula(_)));
        let mut broken = conversion(3, 1, &[]);
        broken.formula = Some("2 * (".into());
        let mut values: Vec<_> = (-10..40).map(DecodedValue::SignedInteger).collect();
        values.extend([0.0, -0.0, 0.5, f64::NAN, f64::INFINITY].map(DecodedValue::Float));
        values.extend([
            DecodedValue::UnsignedInteger(u64::MAX),
            DecodedValue::String("x".into()),
        ]);
        for block in [table, formula, broken] {
            let prepared = Prepared::new(&block);
            for value in &values {
                assert_eq!(
                    format!("{:?}", prepared.apply(&block, value.clone())),
                    format!("{:?}", block.apply_decoded(value.clone(), &[])),
                    "{value:?}"
                );
            }
        }
    }
}
