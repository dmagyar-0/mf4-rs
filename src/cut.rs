use crate::copy::{self, SourceFile, TimeWindow};
use crate::error::MdfError;
use crate::output_file::replace_file;
use crate::parsing::mdf_file::MdfFile;
use crate::writer::MdfWriter;

/// Cut a segment of an MDF file using **absolute** UNIX-epoch timestamps.
///
/// Unlike [`cut_mdf_by_time`], which interprets its bounds as seconds
/// relative to the master channel's zero, this entry point takes nanosecond
/// timestamps since the UNIX epoch and converts them to relative seconds
/// using the source file's `HD` block start time. This is convenient when
/// the caller already has wall-clock timestamps (e.g. parsed from an ISO
/// 8601 string or a `datetime` object).
///
/// Returns an error if the source file does not record an absolute start
/// time (its `HD.abs_time` is `0`).
///
/// # Arguments
/// * `input_path` - Path to the source MF4 file
/// * `output_path` - Destination path for the trimmed file
/// * `start_ns` - Start of the window in UNIX-epoch nanoseconds (inclusive)
/// * `end_ns` - End of the window in UNIX-epoch nanoseconds (inclusive)
pub fn cut_mdf_by_utc(input_path: &str, output_path: &str, start_ns: i64, end_ns: i64) -> Result<(), MdfError> {
    // Peek at the source file just to read its absolute start time. This
    // mirrors the parse the main cut routine performs immediately after, but
    // we keep the two parses separate so the time math is self-contained.
    let mdf_for_anchor = MdfFile::parse_from_file(input_path)?;
    let file_start_ns: u64 = mdf_for_anchor.header.abs_time;
    if file_start_ns == 0 {
        return Err(MdfError::InvalidArgument(
            "source file has no absolute start time (HD.abs_time = 0); \
             cannot cut by UTC timestamps"
                .into(),
        ));
    }
    drop(mdf_for_anchor);

    let anchor = file_start_ns as i128;
    let start_rel_s = (start_ns as i128 - anchor) as f64 / 1.0e9;
    let end_rel_s = (end_ns as i128 - anchor) as f64 / 1.0e9;

    let window = TimeWindow {
        start: start_rel_s,
        end: end_rel_s,
        only_time: true,
    };
    cut(input_path, output_path, window)
}

/// Cut a segment of an MDF file based on time stamps.
///
/// The input file is scanned for a master channel (channel type `2` or `3`; the
/// bounds are in its own unit). Records whose time value lies in the inclusive range
/// `[start_time, end_time]` are copied byte-for-byte to the output file,
/// preserving:
///
/// * fixed-length numeric, string, and byte-array channels,
/// * per-record invalidation bytes,
/// * VLSD ("signal-based") channels — fresh `##SD` blocks are written in the
///   output, one entry per kept record, and the channel's `data` link is
///   patched to point at them,
/// * per-channel `##CC` conversion, `##SI` source, and `##TX`/`##MD`
///   unit / comment blocks (recursively, including nested conversion
///   chains and source name/path/comment text), as well as the
///   channel-group acquisition name, source, and comment blocks.
///
/// # Arguments
/// * `input_path` - Path to the source MF4 file
/// * `output_path` - Destination path for the trimmed file
/// * `start_time` - Start time of the segment in seconds (inclusive)
/// * `end_time` - End time of the segment in seconds (inclusive)
///
/// The output is written to a temporary file in its directory and renamed when
/// it is complete, so `output_path` may be the input itself, and a failed cut
/// leaves an existing output file as it was.
///
/// # Returns
/// `Ok(())` on success or an [`MdfError`] if reading or writing fails.
pub fn cut_mdf_by_time(input_path: &str, output_path: &str, start_time: f64, end_time: f64) -> Result<(), MdfError> {
    for (label, bound) in [("start_time", start_time), ("end_time", end_time)] {
        if bound.is_nan() {
            return Err(MdfError::InvalidArgument(format!("{label} must not be NaN")));
        }
    }
    let window = TimeWindow {
        start: start_time,
        end: end_time,
        only_time: false,
    };
    cut(input_path, output_path, window)
}

fn cut(input_path: &str, output_path: &str, window: TimeWindow) -> Result<(), MdfError> {
    replace_file(output_path.as_ref(), &[input_path.as_ref()], |file| {
        cut_to_file(input_path, file, window)
    })
}

fn cut_to_file(input_path: &str, output: std::fs::File, window: TimeWindow) -> Result<(), MdfError> {
    let TimeWindow { start, end, .. } = window;
    let mdf = MdfFile::parse_from_file(input_path)?;
    mdf.reject_remote_masters("cut")?;
    let mut writer = MdfWriter::from_file(output);
    writer.init_mdf_file_with_history(&format!("cut to the time window [{start}, {end}] s"))?;
    let mut file = SourceFile::new(&mdf);
    // Keeps the wall-clock meaning of the records' times.
    file.copy_header(&mut writer)?;
    file.copy_history(&mut writer)?;
    // Attachments are not time-based: all are kept.
    file.copy_attachments(&mut writer, &mut Vec::new())?;
    let mut files = [file];
    for group in copy::groups(&mdf, 0, "cut")? {
        copy::copy_group(&mut writer, &mut files, &[group], Some(window))?;
    }
    writer.finalize()
}
