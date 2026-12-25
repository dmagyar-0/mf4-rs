//! The plain data types of the cross-language API contract.
//!
//! Every binding (Rust, Python, TypeScript) exposes these with the same
//! fields — only the casing differs (`record_count` / `recordCount`). See
//! `docs/API.md` for the contract and `docs/api-contract.json` for the
//! machine-readable list the parity tests check.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::blocks::conversion::ConversionBlock;
use crate::blocks::limits::CopyBudget;
use crate::error::MdfError;

/// `cc_flags` bit 1: `cc_phy_range_min` / `cc_phy_range_max` hold a valid range.
const CC_FLAG_PHYSICAL_RANGE_VALID: u16 = 1 << 1;

/// Metadata of one channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ChannelInfo {
    /// Channel name.
    pub name: Option<String>,
    /// Physical unit.
    pub unit: Option<String>,
    /// Channel comment (`##TX` text, or the raw `##MD` XML).
    pub comment: Option<String>,
    /// Canonical data-type name, e.g. `"FloatLE"` (see
    /// [`DataType::name`](crate::blocks::common::DataType::name)).
    pub data_type: String,
    /// Width of the stored value in bits.
    pub bit_count: u32,
    /// The channel is its group's master (time) channel.
    pub is_master: bool,
    /// Variable-length (VLSD) channel, e.g. strings.
    pub is_vlsd: bool,
    /// The channel carries a conversion (applied by `read` / `values`).
    pub has_conversion: bool,
    /// The channel's signal source (`##SI` block linked from `cn_si_source`),
    /// or `None` when it has none (or it cannot be read).
    pub source: Option<SourceInfo>,
}

/// A signal or acquisition source (`##SI` block, MDF 4.1 §6.6): the ECU, bus,
/// I/O device, tool or user that produced a channel or channel group.
///
/// `name` and `path` identify the source (e.g. the ECU name and the
/// tool-specific path / namespace); the other fields describe it further.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SourceInfo {
    /// Source name (`si_tx_name`), e.g. the ECU name.
    pub name: Option<String>,
    /// Tool-specific source path (`si_tx_path`), e.g. the ECU or bus namespace.
    pub path: Option<String>,
    /// Source comment (`##TX` text, or the raw `##MD` XML).
    pub comment: Option<String>,
    /// Source type (`si_type`): `"OTHER"`, `"ECU"`, `"BUS"`, `"IO"`, `"TOOL"`,
    /// `"USER"`, or `"UNKNOWN"` for a value the specification does not define.
    pub source_type: String,
    /// Bus type (`si_bus_type`): `"NONE"`, `"OTHER"`, `"CAN"`, `"LIN"`,
    /// `"MOST"`, `"FLEXRAY"`, `"K_LINE"`, `"ETHERNET"`, `"USB"`, or
    /// `"UNKNOWN"` for a value the specification does not define.
    pub bus_type: String,
    /// The source is simulated (`si_flags` bit 0).
    pub simulated: bool,
}

impl SourceInfo {
    pub(crate) fn charge(&self, budget: &mut CopyBudget) -> Result<(), MdfError> {
        budget.texts([&self.name, &self.path, &self.comment])
    }

    /// Name of an `si_type` value.
    pub(crate) fn source_type_name(value: u8) -> &'static str {
        match value {
            0 => "OTHER",
            1 => "ECU",
            2 => "BUS",
            3 => "IO",
            4 => "TOOL",
            5 => "USER",
            _ => "UNKNOWN",
        }
    }

    /// Name of an `si_bus_type` value.
    pub(crate) fn bus_type_name(value: u8) -> &'static str {
        match value {
            0 => "NONE",
            1 => "OTHER",
            2 => "CAN",
            3 => "LIN",
            4 => "MOST",
            5 => "FLEXRAY",
            6 => "K_LINE",
            7 => "ETHERNET",
            8 => "USB",
            _ => "UNKNOWN",
        }
    }
}

/// Metadata of one file attachment (`##AT` block, MDF 4.1 §6.11).
///
/// Attachments are listed in file order; `attachment_data(index)` returns the
/// bytes of the attachment at that position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AttachmentInfo {
    /// File name (path) of the attached file.
    pub file_name: Option<String>,
    /// MIME content type, e.g. `"text/plain"`.
    pub mime_type: Option<String>,
    /// Attachment comment (`##TX` text, or the raw `##MD` XML).
    pub comment: Option<String>,
    /// The data is stored inside the MDF file (otherwise `file_name` refers to
    /// an external file and there is no data to read).
    pub embedded: bool,
    /// The embedded data is zlib-compressed (decompressed by `attachment_data`).
    pub compressed: bool,
    /// Size of the original (uncompressed) data in bytes.
    pub original_size: u64,
    /// Number of bytes stored in the file (0 for an external attachment).
    pub embedded_size: u64,
    /// MD5 checksum of the original data (lowercase hex), when the file has one.
    pub md5: Option<String>,
}

/// Metadata of one channel group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct GroupInfo {
    /// Group (acquisition) name.
    pub name: Option<String>,
    /// Group comment.
    pub comment: Option<String>,
    /// Number of records (samples per channel).
    pub record_count: u64,
    /// Names of the group's named channels, in file order.
    pub channel_names: Vec<String>,
    /// Name of the group's master (time) channel — local, or the remote master
    /// of an MDF 4.2 column-oriented group.
    pub master_channel: Option<String>,
    /// The group's channels, in file order.
    pub channels: Vec<ChannelInfo>,
    /// The group's acquisition source (`##SI` block linked from
    /// `cg_si_acq_source`), or `None` when it has none (or it cannot be read).
    pub source: Option<SourceInfo>,
}

impl GroupInfo {
    /// Find one of this group's channels by name.
    pub fn channel(&self, name: &str) -> Option<&ChannelInfo> {
        self.channels.iter().find(|c| c.name.as_deref() == Some(name))
    }
}

/// Physical groups that make up the logical group `first` — shared by `Mdf`
/// and `MdfIndex` so both answer `group(name)` and group-filtered lookups
/// alike.
///
/// `names[i]` is the name of physical group `i`; `time_groups[i]` the group
/// holding its time axis (itself for a local master, the referenced group for
/// an MDF 4.2 remote master, `None` when untimed).
///
/// A column-oriented file splits one source group into one physical group per
/// signal, all carrying the source group's name and pointing at a shared time
/// group — which may carry *another* source group's name when identical time
/// axes were merged. The logical group is then: that time group (if it has a
/// different name) followed by every group with `first`'s name that shares
/// its time axis. An untimed source group becomes untimed one-channel groups
/// of the same name, which are merged too (`channel_counts[i]` is the number
/// of channels of group `i`). A row-oriented group (local master, or untimed
/// with several channels) is just itself.
pub(crate) fn logical_group_members<S: PartialEq>(
    names: &[S],
    time_groups: &[Option<usize>],
    channel_counts: &[usize],
    first: usize,
) -> Vec<usize> {
    let Some(time_group) = time_groups[first] else {
        if channel_counts[first] != 1 {
            return vec![first];
        }
        return (0..names.len())
            .filter(|&h| names[h] == names[first] && time_groups[h].is_none() && channel_counts[h] == 1)
            .collect();
    };
    let mut members = Vec::new();
    if names[time_group] != names[first] {
        members.push(time_group);
    }
    members.extend((0..names.len()).filter(|&h| names[h] == names[first] && time_groups[h] == Some(time_group)));
    members
}

/// Merge the [`GroupInfo`] of `first` with those of the other `members` of
/// its logical group (see [`logical_group_members`]): the channels of all
/// members, in member order; every other field is `first`'s.
pub(crate) fn merge_group_infos(first: GroupInfo, members: impl IntoIterator<Item = GroupInfo>) -> GroupInfo {
    let mut merged = GroupInfo {
        channel_names: Vec::new(),
        channels: Vec::new(),
        ..first
    };
    for info in members {
        merged.channel_names.extend(info.channel_names);
        merged.channels.extend(info.channels);
    }
    merged
}

/// Which group(s) a channel lookup searches — the `group` argument of
/// [`Mdf::channel`](crate::Mdf::channel), [`ReadOptions::group`] and the
/// other contract methods.
///
/// Converts from a group name (`&str`, `String`, `Option<&str>`) or a
/// position in `groups()` (`usize`); `None` means every group.
///
/// A name selects every group carrying it, but several groups can share a
/// name (or have none) and carry the same channel names: a position then
/// selects exactly one of them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum GroupRef {
    /// Every group, in file order: the first match wins.
    #[default]
    Any,
    /// The group(s) with this name, then the time groups they reference
    /// under another name.
    Name(String),
    /// The group at this position in `groups()` (file order, 0-based), then
    /// the time group it references (MDF 4.2 remote master).
    Index(usize),
}

impl GroupRef {
    /// The *channel not found* error of a lookup in this group (a position is
    /// reported as `#<position>`).
    pub(crate) fn channel_not_found(&self, name: &str) -> MdfError {
        let group = match self {
            GroupRef::Any => None,
            GroupRef::Name(name) => Some(name.clone()),
            GroupRef::Index(i) => Some(format!("#{i}")),
        };
        MdfError::ChannelNotFound {
            name: name.to_string(),
            group,
        }
    }
}

impl From<&str> for GroupRef {
    fn from(name: &str) -> Self {
        GroupRef::Name(name.to_string())
    }
}

impl From<String> for GroupRef {
    fn from(name: String) -> Self {
        GroupRef::Name(name)
    }
}

impl From<&String> for GroupRef {
    fn from(name: &String) -> Self {
        GroupRef::Name(name.clone())
    }
}

impl From<std::borrow::Cow<'_, str>> for GroupRef {
    fn from(name: std::borrow::Cow<'_, str>) -> Self {
        GroupRef::Name(name.into_owned())
    }
}

impl From<Box<str>> for GroupRef {
    fn from(name: Box<str>) -> Self {
        GroupRef::Name(name.into())
    }
}

impl From<usize> for GroupRef {
    fn from(index: usize) -> Self {
        GroupRef::Index(index)
    }
}

impl From<Option<&str>> for GroupRef {
    fn from(name: Option<&str>) -> Self {
        name.map_or(GroupRef::Any, GroupRef::from)
    }
}

impl From<&GroupRef> for GroupRef {
    fn from(group: &GroupRef) -> Self {
        group.clone()
    }
}

/// First and last master (time) value of a channel's group.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TimeRange {
    /// Time of the first record.
    pub start: f64,
    /// Time of the last record.
    pub end: f64,
}

/// A channel's conversion (raw → physical value), fully resolved.
///
/// `type` is one of `Identity`, `Linear`, `Rational`, `Algebraic`,
/// `TableLookupInterp`, `TableLookupNoInterp`, `RangeLookup`, `ValueToText`,
/// `RangeToText`, `TextToValue`, `TextToText`, `BitfieldText`. `values` holds
/// the block's parameters (`cc_val`): `[offset, factor]` for `Linear`
/// (`phys = values[0] + values[1] * raw`), the six rational coefficients, or
/// the table keys. `texts` / `refs` are keyed by the position in the block's
/// reference list; how they pair with `values` depends on `type` (MDF 4.1
/// §6.17) — for `ValueToText`, `values[i]` maps to `texts[i]` (or the nested
/// `refs[i]`) and index `values.len()` is the default.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ConversionInfo {
    /// Conversion type name.
    #[serde(rename = "type")]
    pub conversion_type: String,
    /// The block's numeric parameters (`cc_val`).
    pub values: Vec<f64>,
    /// Decimal places to display.
    pub precision: u8,
    /// Raw `cc_flags`.
    pub flags: u16,
    /// `[min, max]` physical range, when the block declares one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical_range: Option<[f64; 2]>,
    /// Formula of an `Algebraic` conversion (variable `X`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    /// Text references, keyed by reference index.
    #[serde(skip_serializing_if = "BTreeMap::is_empty", serialize_with = "string_keys")]
    pub texts: BTreeMap<usize, String>,
    /// Nested conversions, keyed by reference index.
    #[serde(skip_serializing_if = "BTreeMap::is_empty", serialize_with = "string_keys")]
    pub refs: BTreeMap<usize, ConversionInfo>,
    /// Default (fallback) conversion, when it is itself a conversion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Box<ConversionInfo>>,
}

/// Serialize reference-index maps with string keys, so the JSON / JS object
/// form is `{ "0": ..., "1": ... }`.
fn string_keys<V: Serialize, S: serde::Serializer>(map: &BTreeMap<usize, V>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_map(map.iter().map(|(k, v)| (k.to_string(), v)))
}

impl From<&ConversionBlock> for ConversionInfo {
    fn from(cc: &ConversionBlock) -> Self {
        ConversionInfo {
            conversion_type: format!("{:?}", cc.cc_type),
            values: cc.cc_val.clone(),
            precision: cc.cc_precision,
            flags: cc.cc_flags,
            // Only a range that cc_flags bit 1 marks as valid; otherwise the
            // fields are placeholders (the spec always stores them).
            physical_range: (cc.cc_flags & CC_FLAG_PHYSICAL_RANGE_VALID != 0)
                .then(|| cc.cc_phy_range_min.zip(cc.cc_phy_range_max).map(|(a, b)| [a, b]))
                .flatten(),
            formula: cc.formula.clone(),
            texts: cc
                .resolved_texts
                .iter()
                .flatten()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            refs: cc
                .resolved_conversions
                .iter()
                .flatten()
                .map(|(k, v)| (*k, ConversionInfo::from(v.as_ref())))
                .collect(),
            default: cc.default_conversion.as_deref().map(|d| Box::new(d.into())),
        }
    }
}

/// Options for `read` / `values`: which group to look in, and which part of
/// the channel to read.
///
/// Select **either** a time window (`start_time` / `end_time`, inclusive, in
/// the master channel's unit — seconds relative to the measurement start for
/// a time master) **or** a record window (`start_record` / `record_count`).
/// Omitted bounds are open.
///
/// ```
/// use mf4_rs::ReadOptions;
/// let opts = ReadOptions::new().group("Engine").time(Some(1.0), Some(2.5));
/// let page = ReadOptions::new().records(1_000, 500);
/// let stored = ReadOptions::new().raw(true); // skip the conversion
/// ```
///
/// `raw` returns the values as stored in the file, without the channel's
/// conversion (a linear channel gives its stored numbers, a value-to-text
/// channel its keys instead of the texts). Only the requested channel is
/// affected: `timestamps` and time windows still use the physical (converted)
/// time axis. `unit` is the channel's (physical) unit, unchanged.
#[must_use]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadOptions {
    /// The group(s) to search: a name, or a position in `groups()`, to
    /// disambiguate a channel name used by several groups.
    pub group: GroupRef,
    /// Inclusive lower time bound.
    pub start_time: Option<f64>,
    /// Inclusive upper time bound.
    pub end_time: Option<f64>,
    /// First record of a record window (0-based).
    pub start_record: Option<u64>,
    /// Number of records in a record window.
    pub record_count: Option<u64>,
    /// Return the stored values, without applying the channel's conversion.
    pub raw: bool,
}

/// A validated [`ReadOptions`] window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Window {
    /// The whole channel.
    All,
    /// Samples whose master value lies in `[start, end]`.
    Time(Option<f64>, Option<f64>),
    /// Records `[start, start + count)`; `None` count = to the end.
    Records(u64, Option<u64>),
}

impl ReadOptions {
    /// Options selecting the whole channel, first match across all groups.
    pub fn new() -> Self {
        Self::default()
    }

    /// Restrict the lookup to the group(s) with this name, or to the group
    /// at this position in `groups()` (pass a `usize`).
    pub fn group(mut self, group: impl Into<GroupRef>) -> Self {
        self.group = group.into();
        self
    }

    /// Select samples whose master (time) value lies in `[start, end]`.
    pub fn time(mut self, start: Option<f64>, end: Option<f64>) -> Self {
        self.start_time = start;
        self.end_time = end;
        self
    }

    /// Select records `[start, start + count)`.
    pub fn records(mut self, start: u64, count: u64) -> Self {
        self.start_record = Some(start);
        self.record_count = Some(count);
        self
    }

    /// Return the values as stored, without the channel's conversion.
    pub fn raw(mut self, raw: bool) -> Self {
        self.raw = raw;
        self
    }

    /// Build options from the flat optional arguments the bindings take.
    pub fn from_parts(
        group: impl Into<GroupRef>,
        start_time: Option<f64>,
        end_time: Option<f64>,
        start_record: Option<u64>,
        record_count: Option<u64>,
    ) -> Self {
        ReadOptions {
            group: group.into(),
            start_time,
            end_time,
            start_record,
            record_count,
            raw: false,
        }
    }

    /// The group filter.
    pub(crate) fn group_ref(&self) -> &GroupRef {
        &self.group
    }

    /// Validate and classify the requested window.
    pub(crate) fn window(&self) -> Result<Window, MdfError> {
        let by_time = self.start_time.is_some() || self.end_time.is_some();
        let by_record = self.start_record.is_some() || self.record_count.is_some();
        if by_time && by_record {
            return Err(MdfError::InvalidArgument(
                "select either a time window (start_time/end_time) or a record window \
                 (start_record/record_count), not both"
                    .to_string(),
            ));
        }
        if by_time {
            for (label, v) in [("start_time", self.start_time), ("end_time", self.end_time)] {
                if v.is_some_and(f64::is_nan) {
                    return Err(MdfError::InvalidArgument(format!("{label} must not be NaN")));
                }
            }
            return Ok(Window::Time(self.start_time, self.end_time));
        }
        if by_record {
            return Ok(Window::Records(self.start_record.unwrap_or(0), self.record_count));
        }
        Ok(Window::All)
    }
}

/// Resolve a record window against `total` records, returning
/// `(start, count)`. Errors when the window reaches past the last record.
pub(crate) fn resolve_records(start: u64, count: Option<u64>, total: u64) -> Result<(u64, u64), MdfError> {
    let count = count.unwrap_or_else(|| total.saturating_sub(start));
    match start.checked_add(count) {
        Some(end) if end <= total => Ok((start, count)),
        _ => Err(MdfError::InvalidArgument(format!(
            "record window starting at {start} for {count} records exceeds the group's {total} records"
        ))),
    }
}

/// Records probed per round of [`search_time_window`].
const TIME_SEARCH_FANOUT: u64 = 16;

/// Record window `(start, count)` of a time axis of `n` records whose values
/// lie in `[t_start, t_end]` (either bound optional), reading values only
/// through `probe(record)`.
///
/// The axis must be non-decreasing, as MDF requires of a time master. It is
/// searched, not scanned: each round probes up to [`TIME_SEARCH_FANOUT`]
/// records per bound, so a window costs about `log16(n)` rounds. Every probed
/// value is checked against the others; a pair out of order (a time axis that
/// resets or jumps backwards) is refused with [`MdfError::InvalidArgument`]
/// rather than silently selecting an arbitrary part of the data. So is a probed
/// `NaN`, which says nothing about the records behind it. `probe` ignores
/// invalidation bits, which do not change a record's place in time.
///
/// Both bounds' probes of a round are attempted before the first error is
/// returned, so a probing reader (the batched / wasm fragment drivers)
/// records every gap of a round in one pass. `Mdf` (probes decoded from memory) and
/// `MdfIndex` (probes fetched from the source) share this function, so they
/// select identical records.
pub(crate) fn search_time_window(
    n: u64,
    t_start: Option<f64>,
    t_end: Option<f64>,
    mut probe: impl FnMut(u64) -> Result<f64, MdfError>,
) -> Result<(u64, u64), MdfError> {
    // first record with t >= t_start; first record with t > t_end
    let mut lo = Bound::new(n);
    let mut hi = Bound::new(n);
    if t_start.is_none() {
        lo.done_at(0);
    }
    if t_end.is_none() {
        hi.done_at(n);
    }
    let mut seen: Vec<(u64, f64)> = Vec::new();
    while !(lo.done() && hi.done()) {
        let mut first_err = None;
        for (bound, below) in [
            (
                &mut lo,
                &(|v: f64| t_start.is_some_and(|t| v < t)) as &dyn Fn(f64) -> bool,
            ),
            (&mut hi, &|v: f64| t_end.is_some_and(|t| v <= t)),
        ] {
            if bound.done() {
                continue;
            }
            let probes = bound.probes();
            let mut below_flags = Vec::with_capacity(probes.len());
            for &p in &probes {
                // The bounds often probe the same records.
                let known = seen.iter().find(|&&(at, _)| at == p).map(|&(_, v)| v);
                match known.map_or_else(|| probe(p), Ok) {
                    Ok(v) => {
                        if known.is_none() {
                            seen.push((p, v));
                        }
                        below_flags.push(below(v));
                    }
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
            if below_flags.len() == probes.len() {
                bound.narrow(&probes, &below_flags);
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        check_non_decreasing(&mut seen)?;
    }
    let (start, end) = (lo.lo, hi.lo.max(lo.lo));
    Ok((start, end - start))
}

/// Refuse a time axis whose probed values are out of order or `NaN`.
fn check_non_decreasing(seen: &mut Vec<(u64, f64)>) -> Result<(), MdfError> {
    seen.sort_by_key(|&(i, _)| i);
    seen.dedup_by_key(|&mut (i, _)| i);
    let mut prev: Option<(u64, f64)> = None;
    for &(i, v) in seen.iter() {
        if v.is_nan() {
            return Err(MdfError::InvalidArgument(format!(
                "the time axis has no usable value at record {i} (it is NaN); \
                 a time window needs a non-decreasing master channel — select a record \
                 window (start_record / record_count) instead"
            )));
        }
        if let Some((pi, pv)) = prev
            && v < pv
        {
            return Err(MdfError::InvalidArgument(format!(
                "the time axis is not monotonic (record {pi} is {pv}, record {i} is {v}); \
                 a time window needs a non-decreasing master channel — select a record \
                 window (start_record / record_count) instead"
            )));
        }
        prev = Some((i, v));
    }
    Ok(())
}

/// State of one partition-point search over `[lo, hi)`: the answer is the
/// first record for which the predicate ("still below the bound") is false.
struct Bound {
    lo: u64,
    hi: u64,
}

impl Bound {
    fn new(n: u64) -> Self {
        Bound { lo: 0, hi: n }
    }

    fn done(&self) -> bool {
        self.lo >= self.hi
    }

    fn done_at(&mut self, at: u64) {
        self.lo = at;
        self.hi = at;
    }

    /// Up to [`TIME_SEARCH_FANOUT`] distinct, increasing records in `[lo, hi)`.
    fn probes(&self) -> Vec<u64> {
        let span = self.hi - self.lo;
        if span <= TIME_SEARCH_FANOUT {
            return (self.lo..self.hi).collect();
        }
        (0..TIME_SEARCH_FANOUT)
            .map(|i| self.lo + (i as u128 * span as u128 / TIME_SEARCH_FANOUT as u128) as u64)
            .collect()
    }

    /// Narrow to the gap between the last probe below the bound and the first
    /// one not below it (values are non-decreasing).
    fn narrow(&mut self, probes: &[u64], below: &[bool]) {
        match below.iter().position(|b| !b) {
            Some(0) => self.hi = probes[0],
            Some(j) => {
                self.lo = probes[j - 1] + 1;
                self.hi = probes[j];
            }
            None => self.lo = probes[probes.len() - 1] + 1,
        }
    }
}
