//! Turns records into the values of one channel: the one decoder behind
//! `Mdf`, `MdfIndex` and the time axis of a cut.

use std::borrow::Cow;
use std::sync::Arc;

use crate::blocks::channel_block::ChannelBlock;
use crate::blocks::common::DataType;
use crate::blocks::conversion::{ConversionBlock, ConversionType, Prepared};
use crate::error::MdfError;
use crate::parsing::decoder::{
    CN_FLAG_ALL_INVALID, CN_FLAG_INVAL_BIT_VALID, check_value_validity, decode_channel_value, decode_f64_from_record,
    vlsd_offset,
};
use crate::value::DecodedValue;

/// Bytes of the parts of a record: record id, data bytes, invalidation bytes.
#[derive(Clone, Copy)]
pub(crate) struct RecordParts {
    pub(crate) id: usize,
    pub(crate) data: u32,
    pub(crate) invalidation: usize,
}

impl RecordParts {
    fn size(self) -> usize {
        self.id
            .saturating_add(self.data as usize)
            .saturating_add(self.invalidation)
    }
}

/// A sample as a read returns it: `Option<DecodedValue>` (`None`: invalid)
/// or `f64` (`NaN`: invalid or no number).
pub(crate) trait Sample: Sized + Clone {
    fn from_value(value: Option<DecodedValue>) -> Self;
    /// Append the samples of the records in `run`, all stored as `field`.
    fn decode_field(field: &Field, run: &[u8], linear: Option<(f64, f64)>, out: &mut Vec<Self>);
    /// The sample of one record, for fields without a [`Field`].
    fn decode_one(decoder: &RecordDecoder<'_>, record: &[u8]) -> Result<Self, MdfError>;
}

/// A little-endian number of 1, 2, 4 or 8 whole bytes that every record
/// contains: the case worth a loop of its own.
#[derive(Clone, Copy)]
pub(crate) struct Field {
    number: Number,
    at: usize,
    record_size: usize,
}

#[derive(Clone, Copy)]
enum Number {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
}

impl Field {
    fn of(block: &ChannelBlock, layout: RecordParts) -> Option<Self> {
        let vlsd = block.channel_type == 1 && block.data != 0;
        if vlsd || block.bit_offset != 0 {
            return None;
        }
        let number = match (&block.data_type, block.bit_count) {
            (DataType::UnsignedIntegerLE, 8) => Number::U8,
            (DataType::UnsignedIntegerLE, 16) => Number::U16,
            (DataType::UnsignedIntegerLE, 32) => Number::U32,
            (DataType::UnsignedIntegerLE, 64) => Number::U64,
            (DataType::SignedIntegerLE, 8) => Number::I8,
            (DataType::SignedIntegerLE, 16) => Number::I16,
            (DataType::SignedIntegerLE, 32) => Number::I32,
            (DataType::SignedIntegerLE, 64) => Number::I64,
            (DataType::FloatLE, 32) => Number::F32,
            (DataType::FloatLE, 64) => Number::F64,
            _ => return None,
        };
        let at = layout.id.checked_add(block.byte_offset as usize)?;
        let end = at.checked_add(block.bit_count as usize / 8)?;
        (end <= layout.size()).then(|| Field {
            number,
            at,
            record_size: layout.size(),
        })
    }

    #[inline(always)]
    fn each<'r, const N: usize>(&self, run: &'r [u8]) -> impl ExactSizeIterator<Item = [u8; N]> + 'r {
        let at = self.at;
        run.chunks_exact(self.record_size)
            .map(move |record| *record[at..].first_chunk().expect("checked by `Field::of`"))
    }
}

/// `$decode!(type, bytes)` for the type of `$field`.
macro_rules! for_number {
    ($number:expr, $decode:ident) => {
        match $number {
            Number::U8 => $decode!(u8, 1),
            Number::U16 => $decode!(u16, 2),
            Number::U32 => $decode!(u32, 4),
            Number::U64 => $decode!(u64, 8),
            Number::I8 => $decode!(i8, 1),
            Number::I16 => $decode!(i16, 2),
            Number::I32 => $decode!(i32, 4),
            Number::I64 => $decode!(i64, 8),
            Number::F32 => $decode!(f32, 4),
            Number::F64 => $decode!(f64, 8),
        }
    };
}

/// The [`DecodedValue`] of a stored number.
trait Stored {
    fn value(self) -> DecodedValue;
}

macro_rules! stored {
    ($variant:ident: $($t:ty),*) => {
        $(impl Stored for $t {
            #[inline(always)]
            fn value(self) -> DecodedValue {
                DecodedValue::$variant(self.into())
            }
        })*
    };
}

stored!(UnsignedInteger: u8, u16, u32, u64);
stored!(SignedInteger: i8, i16, i32, i64);
stored!(Float: f32, f64);

impl Sample for f64 {
    fn from_value(value: Option<DecodedValue>) -> Self {
        match value {
            Some(DecodedValue::Float(v)) => v,
            Some(DecodedValue::UnsignedInteger(v)) => v as f64,
            Some(DecodedValue::SignedInteger(v)) => v as f64,
            _ => f64::NAN,
        }
    }

    fn decode_field(field: &Field, run: &[u8], linear: Option<(f64, f64)>, out: &mut Vec<Self>) {
        macro_rules! decode {
            ($t:ty, $n:literal) => {{
                let values = field
                    .each::<$n>(run)
                    .map(|bytes| <$t>::from_le_bytes(bytes) as f64);
                match linear {
                    Some((a, b)) => out.extend(values.map(|v| a + b * v)),
                    None => out.extend(values),
                }
            }};
        }
        for_number!(field.number, decode)
    }

    fn decode_one(decoder: &RecordDecoder<'_>, record: &[u8]) -> Result<Self, MdfError> {
        let (id, block) = (decoder.layout.id, &*decoder.block);
        Ok(match (decoder.linear, &decoder.conversion) {
            (Some((a, b)), _) => a + b * decode_f64_from_record(record, id, block),
            (None, None) => decode_f64_from_record(record, id, block),
            (None, Some(_)) => Self::from_value(decoder.physical(decode_channel_value(record, id, block))?),
        })
    }
}

impl Sample for Option<DecodedValue> {
    fn from_value(value: Option<DecodedValue>) -> Self {
        value
    }

    fn decode_field(field: &Field, run: &[u8], linear: Option<(f64, f64)>, out: &mut Vec<Self>) {
        macro_rules! decode {
            ($t:ty, $n:literal) => {{
                let values = field.each::<$n>(run).map(<$t>::from_le_bytes);
                match linear {
                    Some((a, b)) => out.extend(values.map(|v| Some(DecodedValue::Float(a + b * v as f64)))),
                    None => out.extend(values.map(|v| Some(v.value()))),
                }
            }};
        }
        for_number!(field.number, decode)
    }

    fn decode_one(decoder: &RecordDecoder<'_>, record: &[u8]) -> Result<Self, MdfError> {
        decoder.physical(decode_channel_value(record, decoder.layout.id, &decoder.block))
    }
}

/// Everything needed to turn records of one group into the values of one
/// channel, worked out once: where the field is, which records are invalid
/// and the conversion.
pub(crate) struct RecordDecoder<'a> {
    block: Cow<'a, ChannelBlock>,
    layout: RecordParts,
    all_invalid: bool,
    /// The invalidation bit of each record must be looked at.
    check_bit: bool,
    /// `None` also for one that changes nothing.
    conversion: Option<Cow<'a, ConversionBlock>>,
    /// How `conversion` is applied.
    prepared: Arc<Prepared>,
    /// Offset and factor of a linear conversion.
    linear: Option<(f64, f64)>,
    field: Option<Field>,
}

impl<'a> RecordDecoder<'a> {
    /// `conversion` must be resolved, and `None` for a raw read.
    pub(crate) fn new(
        block: Cow<'a, ChannelBlock>,
        layout: RecordParts,
        conversion: Option<Cow<'a, ConversionBlock>>,
    ) -> Self {
        let conversion = conversion.filter(|c| c.cc_type != ConversionType::Identity);
        let linear = conversion.as_deref().and_then(|c| match (&c.cc_type, &c.cc_val[..]) {
            (ConversionType::Linear, &[a, b, ..]) => Some((a, b)),
            _ => None,
        });
        // A conversion that is not linear is applied value by value.
        let field = match conversion.is_none() || linear.is_some() {
            true => Field::of(&block, layout),
            false => None,
        };
        RecordDecoder {
            prepared: Arc::new(conversion.as_deref().map_or(Prepared::Direct, Prepared::new)),
            all_invalid: block.flags & CN_FLAG_ALL_INVALID != 0,
            check_bit: layout.invalidation > 0 && block.flags & CN_FLAG_INVAL_BIT_VALID != 0,
            block,
            layout,
            conversion,
            linear,
            field,
        }
    }

    /// [`ignoring_validity`](Self::ignoring_validity) of a decoder still needed.
    pub(crate) fn for_times(&self) -> RecordDecoder<'_> {
        RecordDecoder {
            block: Cow::Borrowed(&self.block),
            conversion: self.conversion.as_deref().map(Cow::Borrowed),
            prepared: self.prepared.clone(),
            ..*self
        }
        .ignoring_validity()
    }

    /// The decoder for the times of records: whether a time is flagged as
    /// invalid does not matter.
    pub(crate) fn ignoring_validity(mut self) -> Self {
        self.all_invalid = false;
        self.check_bit = false;
        self
    }

    #[inline(always)]
    fn is_valid(&self, record: &[u8]) -> bool {
        !self.check_bit || check_value_validity(record, self.layout.id, self.layout.data, &self.block)
    }

    fn physical(&self, value: Option<DecodedValue>) -> Result<Option<DecodedValue>, MdfError> {
        match (value, &self.conversion) {
            (Some(value), Some(conversion)) => self.prepared.apply(conversion, value).map(Some),
            (value, _) => Ok(value),
        }
    }

    /// Append the sample of every record in `run`, a number of whole records.
    pub(crate) fn decode_run<T: Sample>(&self, run: &[u8], out: &mut Vec<T>) -> Result<(), MdfError> {
        let size = self.layout.size();
        if size == 0 || !run.len().is_multiple_of(size) {
            return Err(MdfError::InvalidFile(format!(
                "internal error: {} bytes are not a whole number of {size}-byte records",
                run.len()
            )));
        }
        if self.all_invalid {
            out.extend((0..run.len() / size).map(|_| T::from_value(None)));
            return Ok(());
        }
        let records = run.chunks_exact(size);
        if let Some(field) = &self.field {
            let first = out.len();
            T::decode_field(field, run, self.linear, out);
            if self.check_bit {
                for (sample, record) in out[first..].iter_mut().zip(records) {
                    if !self.is_valid(record) {
                        *sample = T::from_value(None);
                    }
                }
            }
            return Ok(());
        }
        for record in records {
            out.push(match self.is_valid(record) {
                true => T::decode_one(self, record)?,
                false => T::from_value(None),
            });
        }
        Ok(())
    }

    /// The samples of records that are not looked at: a virtual channel stores
    /// nothing, and the value of a record is its position. Of any other
    /// channel, these are records without bytes.
    pub(crate) fn decode_positions<T: Sample>(
        &self,
        records: std::ops::Range<u64>,
        out: &mut Vec<T>,
    ) -> Result<(), MdfError> {
        let block = &*self.block;
        if !matches!(block.channel_type, 3 | 6) {
            if records.is_empty() {
                return Ok(());
            }
            let sample = if self.all_invalid {
                T::from_value(None)
            } else if block.channel_type == 1 && block.data != 0 {
                // Fails: there is no room for the offset of an entry.
                vlsd_offset(block, &[], self.layout.id)?;
                T::from_value(None)
            } else {
                T::decode_one(self, &[])?
            };
            out.extend(std::iter::repeat_n(sample, (records.end - records.start) as usize));
            return Ok(());
        }
        for record in records {
            let value = Some(DecodedValue::UnsignedInteger(record));
            out.push(T::from_value(self.physical(value)?));
        }
        Ok(())
    }

    /// Where the entry of a VLSD channel's `record` starts in its signal data,
    /// `None` when the sample is invalid.
    pub(crate) fn entry_offset(&self, record: &[u8]) -> Result<Option<u64>, MdfError> {
        if self.all_invalid || !self.is_valid(record) {
            return Ok(None);
        }
        vlsd_offset(&self.block, record, self.layout.id).map(Some)
    }

    /// The sample stored in the `payload` of a VLSD entry.
    pub(crate) fn decode_entry<T: Sample>(&self, payload: &[u8]) -> Result<T, MdfError> {
        self.physical(decode_channel_value(payload, 0, &self.block))
            .map(T::from_value)
    }
}
