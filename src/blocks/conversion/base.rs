use super::types::ConversionType;
use crate::blocks::common::{BlockHeader, BlockParse, slice_at};
use crate::error::MdfError;
use byteorder::{ByteOrder, LittleEndian};

/// Serialize a reference-index map with its keys in ascending order, so an
/// index's JSON is byte-for-byte reproducible (a `HashMap` iterates in a
/// random order per process).
fn serialize_sorted<V: serde::Serialize, S: serde::Serializer>(
    map: &Option<std::collections::HashMap<usize, V>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match map {
        Some(map) => {
            let sorted: std::collections::BTreeMap<&usize, &V> = map.iter().collect();
            serializer.serialize_some(&sorted)
        }
        None => serializer.serialize_none(),
    }
}

/// How stored values become physical ones (`##CC`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConversionBlock {
    /// Id, length and number of links.
    pub header: BlockHeader,

    // Link section
    /// Address of the name.
    pub cc_tx_name: Option<u64>,
    /// Address of the unit of the converted value.
    pub cc_md_unit: Option<u64>,
    /// Address of the comment.
    pub cc_md_comment: Option<u64>,
    /// Address of the inverse conversion.
    pub cc_cc_inverse: Option<u64>,
    /// Addresses of the texts and conversions it refers to.
    pub cc_ref: Vec<u64>,

    // Data
    /// How the value is converted.
    pub cc_type: ConversionType,
    /// Decimal places to show, if the flag for it is set.
    pub cc_precision: u8,
    /// Bit 0: precision valid, bit 1: range valid, bit 2: status text.
    pub cc_flags: u16,
    /// Number of references.
    pub cc_ref_count: u16,
    /// Number of parameters.
    pub cc_val_count: u16,
    /// Smallest converted value.
    #[serde(default, with = "f64_lossless::opt")]
    pub cc_phy_range_min: Option<f64>,
    /// Largest converted value.
    #[serde(default, with = "f64_lossless::opt")]
    pub cc_phy_range_max: Option<f64>,
    /// The parameters; their meaning depends on `cc_type`.
    #[serde(default, with = "f64_lossless::vec")]
    pub cc_val: Vec<f64>,

    /// Text of an algebraic conversion.
    pub formula: Option<String>,

    // Resolved data for self-contained conversions (populated during index creation)
    /// Pre-resolved text strings for text-based conversions (ValueToText, RangeToText, etc.)
    /// Maps cc_ref indices to their resolved text content
    #[serde(serialize_with = "serialize_sorted")]
    pub resolved_texts: Option<std::collections::HashMap<usize, String>>,

    /// Pre-resolved nested conversion blocks for chained conversions
    /// Maps cc_ref indices to their resolved ConversionBlock content
    #[serde(serialize_with = "serialize_sorted")]
    pub resolved_conversions: Option<std::collections::HashMap<usize, Box<ConversionBlock>>>,

    /// Default conversion for fallback cases (similar to asammdf's "default_addr")
    /// This is typically the last reference in cc_ref for some conversion types
    pub default_conversion: Option<Box<ConversionBlock>>,
}

impl BlockParse<'_> for ConversionBlock {
    const ID: &'static str = "##CC";
    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {
        let header = Self::parse_header(bytes)?;
        let bytes = slice_at(bytes, 0, header.block_len)?;

        // The links and the fixed 8-byte data prefix (type, precision, flags,
        // counts) must be present before anything is read or allocated: a
        // short buffer or a forged link count must be an error, not a panic.
        let fixed_len = usize::try_from(header.links_nr)
            .ok()
            .filter(|&links| links >= 4)
            .and_then(|links| links.checked_mul(8))
            .and_then(|l| l.checked_add(24 + 8));
        match fixed_len {
            Some(len) if bytes.len() >= len => {}
            Some(len) => {
                return Err(MdfError::TooShortBuffer {
                    actual: bytes.len(),
                    expected: len,
                    file: file!(),
                    line: line!(),
                });
            }
            None => {
                return Err(MdfError::InvalidFile(format!(
                    "##CC block declares {} links (at least 4 are required)",
                    header.links_nr
                )));
            }
        }

        let mut offset = 24;

        // Fixed links
        let cc_tx_name = read_link(bytes, &mut offset);
        let cc_md_unit = read_link(bytes, &mut offset);
        let cc_md_comment = read_link(bytes, &mut offset);
        let cc_cc_inverse = read_link(bytes, &mut offset);

        let fixed_links = 4;
        let additional_links = header.links_nr.saturating_sub(fixed_links);
        let mut cc_ref = Vec::with_capacity(additional_links as usize);
        for _ in 0..additional_links {
            cc_ref.push(read_u64(bytes, &mut offset)?);
        }

        // Basic fields
        let cc_type = ConversionType::from_u8(bytes[offset]);
        offset += 1;
        let cc_precision = bytes[offset];
        offset += 1;
        let cc_flags = LittleEndian::read_u16(&bytes[offset..offset + 2]);
        offset += 2;
        let cc_ref_count = LittleEndian::read_u16(&bytes[offset..offset + 2]);
        offset += 2;
        let cc_val_count = LittleEndian::read_u16(&bytes[offset..offset + 2]);
        offset += 2;

        // The spec always places the physical range fields before cc_val
        // (whether or not cc_flags bit 1 marks them valid), but mf4-rs before
        // this fix wrote linear conversions without them. Detect which layout
        // the block uses from its length so both read correctly.
        let size_without_range = 24 + (header.links_nr as usize * 8) + 8 + (cc_val_count as usize * 8);
        let size_with_range = size_without_range + 16;
        let has_range_data = header.block_len as usize >= size_with_range;

        let cc_phy_range_min = if has_range_data {
            let val = f64::from_bits(read_u64(bytes, &mut offset)?);
            Some(val)
        } else {
            None
        };

        let cc_phy_range_max = if has_range_data {
            let val = f64::from_bits(read_u64(bytes, &mut offset)?);
            Some(val)
        } else {
            None
        };

        let mut cc_val = Vec::with_capacity(cc_val_count as usize);
        for _ in 0..cc_val_count {
            let val = f64::from_bits(read_u64(bytes, &mut offset)?);
            cc_val.push(val);
        }

        Ok(Self {
            header,
            cc_tx_name,
            cc_md_unit,
            cc_md_comment,
            cc_cc_inverse,
            cc_ref,
            cc_type,
            cc_precision,
            cc_flags,
            cc_ref_count,
            cc_val_count,
            cc_phy_range_min,
            cc_phy_range_max,
            cc_val,
            formula: None,
            resolved_texts: None,
            resolved_conversions: None,
            default_conversion: None,
        })
    }
}

/// Lossless (de)serialization helpers for `f64` fields that may hold
/// non-finite values (±inf, or NaN bit patterns used as bitfield masks).
///
/// Plain serde would let `serde_json` write non-finite floats as `null`,
/// which then fails to deserialize back into `f64` — making saved indexes
/// unloadable. These helpers serialize finite values as plain JSON numbers
/// (backward compatible with indexes written by older versions) and
/// non-finite values as strings: `"inf"`, `"-inf"`, or a `"0x…"` u64 bit
/// pattern (preserving NaN payload bits exactly). On input they accept
/// numbers, those strings, and `null` (mapped to NaN for vector elements).
pub(crate) mod f64_lossless {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    pub(crate) enum F64Repr {
        Num(f64),
        Str(String),
        Null(Option<()>),
    }

    pub(crate) fn to_repr(v: f64) -> F64Repr {
        if v.is_finite() {
            F64Repr::Num(v)
        } else if v == f64::INFINITY {
            F64Repr::Str("inf".to_string())
        } else if v == f64::NEG_INFINITY {
            F64Repr::Str("-inf".to_string())
        } else {
            // NaN: keep the exact bit pattern (payload bits are meaningful,
            // e.g. BitfieldText masks stored via f64::from_bits).
            F64Repr::Str(format!("0x{:016X}", v.to_bits()))
        }
    }

    pub(crate) fn from_repr(r: F64Repr) -> f64 {
        match r {
            F64Repr::Num(n) => n,
            F64Repr::Str(s) => parse_f64_str(&s),
            // Older versions serialized non-finite values as `null`
            // (serde_json's default); map those to NaN.
            F64Repr::Null(_) => f64::NAN,
        }
    }

    fn parse_f64_str(s: &str) -> f64 {
        let t = s.trim();
        if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"))
            && let Ok(bits) = u64::from_str_radix(hex, 16)
        {
            return f64::from_bits(bits);
        }
        match t.to_ascii_lowercase().as_str() {
            "inf" | "+inf" | "infinity" | "+infinity" => f64::INFINITY,
            "-inf" | "-infinity" => f64::NEG_INFINITY,
            "nan" => f64::NAN,
            _ => t.parse::<f64>().unwrap_or(f64::NAN),
        }
    }

    pub(crate) mod vec {
        use super::*;

        pub fn serialize<S: Serializer>(v: &[f64], s: S) -> Result<S::Ok, S::Error> {
            let reprs: Vec<F64Repr> = v.iter().map(|&x| to_repr(x)).collect();
            reprs.serialize(s)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<f64>, D::Error> {
            let reprs = Vec::<F64Repr>::deserialize(d)?;
            Ok(reprs.into_iter().map(from_repr).collect())
        }
    }

    pub(crate) mod opt {
        use super::*;

        pub fn serialize<S: Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
            v.map(to_repr).serialize(s)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
            // `null` maps to `None` here (matching the old plain-Option
            // encoding for absent range fields).
            let repr = Option::<F64Repr>::deserialize(d)?;
            Ok(repr.map(from_repr))
        }
    }
}

fn read_link(bytes: &[u8], offset: &mut usize) -> Option<u64> {
    let link = LittleEndian::read_u64(&bytes[*offset..*offset + 8]);
    *offset += 8;
    if link == 0 { None } else { Some(link) }
}

fn read_u64(bytes: &[u8], offset: &mut usize) -> Result<u64, MdfError> {
    if bytes.len() < *offset + 8 {
        return Err(MdfError::TooShortBuffer {
            actual: bytes.len(),
            expected: *offset + 8,
            file: file!(),
            line: line!(),
        });
    }
    let val = LittleEndian::read_u64(&bytes[*offset..*offset + 8]);
    *offset += 8;
    Ok(val)
}

impl ConversionBlock {
    /// Approximate memory the block takes itself, without resolved references.
    pub(crate) fn own_size(&self) -> u64 {
        let formula = self.formula.as_ref().map_or(0, |f| f.len() as u64);
        8 * (self.cc_ref.len() + self.cc_val.len()) as u64 + formula
    }

    /// Get a resolved text string for a given cc_ref index.
    /// Returns the text if it was resolved during dependency resolution.
    pub fn get_resolved_text(&self, ref_index: usize) -> Option<&String> {
        self.resolved_texts.as_ref()?.get(&ref_index)
    }

    /// Get a resolved nested conversion for a given cc_ref index.
    /// Returns the conversion block if it was resolved during dependency resolution.
    pub fn get_resolved_conversion(&self, ref_index: usize) -> Option<&ConversionBlock> {
        self.resolved_conversions
            .as_ref()?
            .get(&ref_index)
            .map(|boxed| boxed.as_ref())
    }

    /// Get the default conversion for fallback cases.
    /// Returns the default conversion if it was resolved during dependency resolution.
    pub fn get_default_conversion(&self) -> Option<&ConversionBlock> {
        self.default_conversion.as_ref().map(|boxed| boxed.as_ref())
    }

    /// Serialize this conversion block back to bytes.
    ///
    /// # Returns
    /// A byte vector containing the encoded block or an [`MdfError`] if
    /// serialization fails.
    pub fn to_bytes(&self) -> Result<Vec<u8>, MdfError> {
        let links = 4 + self.cc_ref.len();

        let mut header = self.header.clone();
        header.links_nr = links as u64;

        // MDF 4.1 §6.17: the data section always holds cc_phy_range_min and
        // cc_phy_range_max (16 bytes) before cc_val, whether or not flag bit 1
        // marks them as valid. Leaving them out makes spec readers (asammdf)
        // take the first two values as the range and lose the conversion.
        let mut size = 24 + links * 8 + 1 + 1 + 2 + 2 + 2 + 16;
        size += self.cc_val.len() * 8;
        header.block_len = size as u64;

        let mut buf = Vec::with_capacity(size);
        buf.extend_from_slice(&header.to_bytes()?);
        for link in [self.cc_tx_name, self.cc_md_unit, self.cc_md_comment, self.cc_cc_inverse] {
            buf.extend_from_slice(&link.unwrap_or(0).to_le_bytes());
        }
        for l in &self.cc_ref {
            buf.extend_from_slice(&l.to_le_bytes());
        }
        buf.push(self.cc_type.to_u8());
        buf.push(self.cc_precision);
        buf.extend_from_slice(&self.cc_flags.to_le_bytes());
        buf.extend_from_slice(&(self.cc_ref_count).to_le_bytes());
        buf.extend_from_slice(&(self.cc_val_count).to_le_bytes());
        buf.extend_from_slice(&self.cc_phy_range_min.unwrap_or(0.0).to_le_bytes());
        buf.extend_from_slice(&self.cc_phy_range_max.unwrap_or(0.0).to_le_bytes());
        for v in &self.cc_val {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        if buf.len() != size {
            return Err(MdfError::BlockSerializationError(format!(
                "ConversionBlock expected size {size} but wrote {}",
                buf.len()
            )));
        }
        Ok(buf)
    }
}
