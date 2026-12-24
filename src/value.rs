//! The value of one decoded sample.

/// An enum representing the decoded value of a channel sample.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedValue {
    /// An unsigned integer of up to 64 bits.
    UnsignedInteger(u64),
    /// A signed integer of up to 64 bits.
    SignedInteger(i64),
    /// A floating-point number.
    Float(f64),
    /// A text.
    String(String),
    /// Bytes without a known meaning.
    ByteArray(Vec<u8>),
    /// A sample of a MIME type the channel names.
    MimeSample(Vec<u8>),
    /// A part of a stream of a MIME type the channel names.
    MimeStream(Vec<u8>),
    /// A value this crate cannot decode.
    Unknown,
}
