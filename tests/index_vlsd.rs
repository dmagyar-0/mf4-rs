//! VLSD channel reads through the core index reader (`src/index.rs`).
//!
//! Covers the single-fragment round trip across the three read entry points
//! (bound reader, lazy source, explicit `FileRangeReader`), the multi-fragment
//! offset→fragment resolution with uneven `##SD` fragments, JSON persistence of
//! the captured fragment list, old-index compatibility (missing
//! `vlsd_data_blocks`), and Signal timestamp alignment.

use mf4_rs::blocks::common::DataType;
use mf4_rs::error::MdfError;
use mf4_rs::index::{FileRangeReader, MdfIndex};
use mf4_rs::parsing::decoder::DecodedValue;
use mf4_rs::writer::MdfWriter;

fn tmp_path(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(name);
    if p.exists() {
        let _ = std::fs::remove_file(&p);
    }
    p
}

const RECORD_LEN: usize = 16; // 8 bytes time + 8 bytes VLSD offset slot

/// Write a file with a UTF-8 VLSD "Msg" channel next to a float "Time" channel.
fn write_vlsd_file(path: &str, payloads: &[&[u8]]) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path)?;
    w.init_mdf_file()?;
    let cg = w.add_channel_group_with(None, |_| {})?;
    let t = w.add_channel_with(&cg, None, |c| {
        c.data_type = DataType::FloatLE;
        c.bit_count = 64;
        c.name = Some("Time".into());
    })?;
    w.set_time_channel(&t)?;
    let vlsd = w.add_channel_with(&cg, Some(&t), |c| {
        c.data_type = DataType::StringUtf8;
        c.bit_count = 64;
        c.channel_type = 1;
        c.data = 1;
        c.name = Some("Msg".into());
    })?;
    w.start_data_block_for_cg_raw(&cg, 0, RECORD_LEN as u32, 0)?;
    w.start_signal_data_block(&vlsd)?;

    let mut running: u64 = 0;
    for (i, p) in payloads.iter().enumerate() {
        let mut record = Vec::with_capacity(RECORD_LEN);
        record.extend_from_slice(&(i as f64 * 0.1).to_le_bytes());
        record.extend_from_slice(&running.to_le_bytes());
        w.write_raw_record(&cg, &record)?;
        w.write_signal_data(&vlsd, p)?;
        running += 4 + p.len() as u64;
    }
    w.finish_signal_data_block(&vlsd)?;
    w.finish_data_block(&cg)?;
    w.finalize()?;
    Ok(())
}

/// Write a file whose VLSD "Image" channel spans multiple uneven ##SD
/// fragments (forcing a ##DL). Mirrors tests/vlsd_multi_fragment_offset_read.rs.
fn write_vlsd_uneven(path: &str) -> Result<Vec<Vec<u8>>, MdfError> {
    let payloads: Vec<Vec<u8>> = vec![
        vec![0xAA; 1024 * 1024],     // 1 MB
        vec![0xBB; 5 * 1024 * 1024], // 5 MB (alone in its fragment)
        vec![0xCC; 256 * 1024],      // 256 KB
    ];

    let mut w = MdfWriter::new(path)?;
    w.init_mdf_file()?;
    let cg = w.add_channel_group_with(None, |_| {})?;
    let t = w.add_channel_with(&cg, None, |c| {
        c.data_type = DataType::FloatLE;
        c.bit_count = 64;
        c.name = Some("Time".into());
    })?;
    w.set_time_channel(&t)?;
    let vlsd = w.add_channel_with(&cg, Some(&t), |c| {
        c.data_type = DataType::ByteArray;
        c.bit_count = 64;
        c.channel_type = 1;
        c.name = Some("Image".into());
    })?;
    w.start_data_block_for_cg_raw(&cg, 0, RECORD_LEN as u32, 0)?;
    w.start_signal_data_block(&vlsd)?;

    let mut running: u64 = 0;
    for (i, p) in payloads.iter().enumerate() {
        let mut record = Vec::with_capacity(RECORD_LEN);
        record.extend_from_slice(&(i as f64 * 0.1).to_le_bytes());
        record.extend_from_slice(&running.to_le_bytes());
        w.write_raw_record(&cg, &record)?;
        w.write_signal_data(&vlsd, p)?;
        running = running.checked_add(4 + p.len() as u64).unwrap();
    }
    w.finish_signal_data_block(&vlsd)?;
    w.finish_data_block(&cg)?;
    w.finalize()?;
    Ok(payloads)
}

fn assert_string(v: &Option<DecodedValue>, want: &str) {
    match v {
        Some(DecodedValue::String(s)) => assert_eq!(s, want),
        other => panic!("expected string {:?}, got {:?}", want, other),
    }
}

/// (a) Single-fragment round trip across all three read entry points.
#[test]
fn vlsd_roundtrip_all_entry_points() -> Result<(), MdfError> {
    let path = tmp_path("index_vlsd_roundtrip.mf4");
    let path_str = path.to_str().unwrap();
    let payloads: [&[u8]; 3] = [b"alpha", b"bravo!", b"charlie"];
    let expected = ["alpha", "bravo!", "charlie"];
    write_vlsd_file(path_str, &payloads)?;

    let mut index = MdfIndex::from_file(path_str)?;

    // (1) bound reader via open_file (mmap)
    {
        let mut reader = index.open_file(path_str)?;
        let vals = reader.decoded_values("Msg", None)?;
        assert_eq!(vals.len(), 3);
        for (v, w) in vals.iter().zip(expected.iter()) {
            assert_string(v, w);
        }
    }

    // (2) lazy index.read via attached source
    {
        let sig = index.read("Msg", None)?;
        assert_eq!(sig.values.len(), 3);
        for (v, w) in sig.values.iter().zip(expected.iter()) {
            assert_string(v, w);
        }
    }

    // (3) explicit FileRangeReader through open(...) -> read_channel_values
    {
        let mut reader = index.open(FileRangeReader::new(path_str)?);
        let vals = reader.decoded_values("Msg", None)?;
        assert_eq!(vals.len(), 3);
        for (v, w) in vals.iter().zip(expected.iter()) {
            assert_string(v, w);
        }
    }

    // Ensure set_file / source path also works after a manual re-attach.
    index.set_source(path_str);
    assert_eq!(index.read("Msg", None)?.values.len(), 3);

    std::fs::remove_file(&path)?;
    Ok(())
}

/// (b) Multi-fragment: uneven ##SD fragments; exercise offset→fragment search.
#[test]
fn vlsd_multi_fragment_exact_bytes() -> Result<(), MdfError> {
    let path = tmp_path("index_vlsd_uneven.mf4");
    let path_str = path.to_str().unwrap();
    let payloads = write_vlsd_uneven(path_str)?;

    let index = MdfIndex::from_file(path_str)?;
    let mut reader = index.open_file(path_str)?;
    let vals = reader.decoded_values("Image", None)?;
    assert_eq!(vals.len(), payloads.len());
    for (i, v) in vals.iter().enumerate() {
        match v {
            Some(DecodedValue::ByteArray(b)) => {
                assert_eq!(b.len(), payloads[i].len(), "entry {} wrong length", i);
                assert_eq!(b, &payloads[i], "entry {} wrong bytes", i);
            }
            other => panic!("expected ByteArray at {}, got {:?}", i, other),
        }
    }

    std::fs::remove_file(&path)?;
    Ok(())
}

/// (c) JSON persistence: save -> load -> set_file -> read works, proving
/// vlsd_data_blocks serializes.
#[test]
fn vlsd_json_persistence() -> Result<(), MdfError> {
    let path = tmp_path("index_vlsd_persist.mf4");
    let path_str = path.to_str().unwrap();
    let json_path = tmp_path("index_vlsd_persist.idx.json");
    let json_str = json_path.to_str().unwrap();
    let payloads: [&[u8]; 3] = [b"one", b"two", b"three"];
    write_vlsd_file(path_str, &payloads)?;

    MdfIndex::from_file(path_str)?.save(json_str)?;

    let mut index = MdfIndex::load(json_str)?;
    index.set_source(path_str);
    let sig = index.read("Msg", None)?;
    assert_eq!(sig.values.len(), 3);
    assert_string(&sig.values[0], "one");
    assert_string(&sig.values[2], "three");

    std::fs::remove_file(&path)?;
    std::fs::remove_file(&json_path)?;
    Ok(())
}

/// (d) Old-index compat: a JSON index without `vlsd_data_blocks` must load
/// (serde default) and error with a clear rebuild message on VLSD reads, while
/// fixed-size channels still read fine.
#[test]
fn vlsd_missing_fragments_errors_with_rebuild_message() -> Result<(), MdfError> {
    let path = tmp_path("index_vlsd_oldindex.mf4");
    let path_str = path.to_str().unwrap();
    let payloads: [&[u8]; 3] = [b"aa", b"bb", b"cc"];
    write_vlsd_file(path_str, &payloads)?;

    let index = MdfIndex::from_file(path_str)?;
    let json = index.to_json()?;

    // Strip vlsd_data_blocks from every channel to emulate an older index.
    let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
    for group in v["channel_groups"].as_array_mut().unwrap() {
        for ch in group["channels"].as_array_mut().unwrap() {
            ch.as_object_mut().unwrap().remove("vlsd_data_blocks");
        }
    }
    let mut stripped = MdfIndex::from_json(&v.to_string())?;
    stripped.set_source(path_str);

    let err = stripped.read("Msg", None).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("rebuild the index"), "expected a rebuild hint, got: {msg}");

    // The fixed-size Time channel still reads fine.
    let times = stripped.read("Time", None)?;
    assert_eq!(times.values.len(), 3);

    std::fs::remove_file(&path)?;
    Ok(())
}

/// (e) Signal alignment: read() timestamps length == values length == records.
#[test]
fn vlsd_signal_alignment() -> Result<(), MdfError> {
    let path = tmp_path("index_vlsd_align.mf4");
    let path_str = path.to_str().unwrap();
    let payloads: [&[u8]; 4] = [b"w", b"x", b"y", b"z"];
    write_vlsd_file(path_str, &payloads)?;

    let index = MdfIndex::from_file(path_str)?;
    let sig = index.read("Msg", None)?;
    assert_eq!(sig.values.len(), payloads.len());
    assert_eq!(sig.timestamps.len(), payloads.len());
    assert_eq!(sig.timestamps.len(), sig.values.len());

    std::fs::remove_file(&path)?;
    Ok(())
}

/// Counts the bytes read through it.
struct CountingReader {
    inner: FileRangeReader,
    bytes: std::rc::Rc<std::cell::Cell<u64>>,
}

impl mf4_rs::index::ByteRangeReader for CountingReader {
    type Error = MdfError;
    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        self.bytes.set(self.bytes.get() + length);
        self.inner.read_range(offset, length)
    }
}

/// A record or time window of a VLSD channel fetches only the records in
/// the window and the slice of the signal-data stream they point into — not
/// the whole stream — and decodes the same values as a full read. Covers a
/// window inside one fragment and one spanning uneven `##SD` fragments.
#[test]
fn vlsd_window_reads_only_the_needed_stream_bytes() -> Result<(), MdfError> {
    use mf4_rs::ReadOptions;

    let path = tmp_path("index_vlsd_window.mf4");
    let path_str = path.to_str().unwrap();
    let texts: Vec<String> = (0..5000)
        .map(|i| format!("message number {i} {}", "x".repeat(i % 50)))
        .collect();
    let payloads: Vec<&[u8]> = texts.iter().map(|s| s.as_bytes()).collect();
    write_vlsd_file(path_str, &payloads)?;
    let stream: u64 = payloads.iter().map(|p| 4 + p.len() as u64).sum();

    let index = MdfIndex::from_file(path_str)?;
    let full = index.open_file(path_str)?.decoded_values("Msg", None)?;
    let bytes = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut reader = index.open(CountingReader {
        inner: FileRangeReader::new(path_str)?,
        bytes: bytes.clone(),
    });
    for opts in [
        ReadOptions::new().records(2000, 25),
        ReadOptions::new().time(Some(100.0), Some(102.0)),
        ReadOptions::new().records(4990, 10),
    ] {
        bytes.set(0);
        let sig = reader.read("Msg", &opts)?;
        let start = (sig.timestamps[0] / 0.1).round() as usize;
        assert_eq!(sig.values, full[start..start + sig.values.len()], "{opts:?}");
        assert!(
            bytes.get() < stream / 20,
            "{opts:?} read {} of a {stream}-byte stream",
            bytes.get()
        );
    }
    std::fs::remove_file(&path)?;

    // A window spanning uneven fragments (1 MB, 5 MB, 256 KB entries).
    let path = tmp_path("index_vlsd_window_uneven.mf4");
    let path_str = path.to_str().unwrap();
    let payloads = write_vlsd_uneven(path_str)?;
    let index = MdfIndex::from_file(path_str)?;
    let mut reader = index.open_file(path_str)?;
    for (start, count) in [(0u64, 3u64), (1, 2), (2, 1), (0, 1)] {
        let sig = reader.read("Image", &ReadOptions::new().records(start, count))?;
        for (k, v) in sig.values.iter().enumerate() {
            assert_eq!(
                v,
                &Some(DecodedValue::ByteArray(payloads[start as usize + k].clone())),
                "{start}+{k}"
            );
        }
    }
    std::fs::remove_file(&path)?;
    Ok(())
}

/// A custom reader that returns fewer bytes than asked (clamped at some
/// point) makes a VLSD window read fail with an error, not panic.
#[test]
fn vlsd_window_short_reader_errors_instead_of_panicking() -> Result<(), MdfError> {
    struct ShortReader(FileRangeReader);
    impl mf4_rs::index::ByteRangeReader for ShortReader {
        type Error = MdfError;
        fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
            let mut bytes = self.0.read_range(offset, length)?;
            // Truncate only the ##SD slice reads: block headers (24 bytes)
            // and the window's 16-byte records are served whole, so the read
            // reaches the signal-data fetch.
            if length != 24 && !length.is_multiple_of(16) {
                bytes.truncate(bytes.len() / 2);
            }
            Ok(bytes)
        }
    }
    let path = tmp_path("index_vlsd_short_reader.mf4");
    let path_str = path.to_str().unwrap();
    let texts: Vec<String> = (0..200).map(|i| format!("entry {i} {}", "y".repeat(i % 30))).collect();
    let payloads: Vec<&[u8]> = texts.iter().map(|s| s.as_bytes()).collect();
    write_vlsd_file(path_str, &payloads)?;
    let index = MdfIndex::from_file(path_str)?;
    let mut reader = index.open(ShortReader(FileRangeReader::new(path_str)?));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        reader
            .read("Msg", &mf4_rs::ReadOptions::new().records(50, 20))
            .map(|_| ())
    }));
    match result {
        Ok(Err(MdfError::TooShortBuffer { actual, expected, .. })) => {
            assert!(
                expected == 2 * actual || expected == 2 * actual + 1,
                "{actual} of {expected}"
            )
        }
        other => panic!("expected the VLSD short-read error, got {other:?}"),
    }
    std::fs::remove_file(&path)?;
    Ok(())
}

/// A VLSD entry that continues from one ##SD fragment into the next (as
/// asammdf writes them: it splits the signal data at fixed sizes) is
/// reassembled by full reads, window reads and `Mdf` alike.
#[test]
fn vlsd_entry_spanning_fragments_is_reassembled() -> Result<(), MdfError> {
    use mf4_rs::ReadOptions;
    let path = tmp_path("index_vlsd_spanning.mf4");
    let path_str = path.to_str().unwrap();
    // Entry 0 fills the first fragment on its own (as in write_vlsd_uneven);
    // its payload ends with a fake entry header declaring 16 bytes, and an
    // extra record points at it, so that entry crosses into fragment 1.
    let mut first = vec![0xAAu8; 1024 * 1024];
    let n = first.len();
    first[n - 8..n - 4].copy_from_slice(&16u32.to_le_bytes());
    let payloads: Vec<Vec<u8>> = vec![first, vec![0xBB; 5 * 1024 * 1024]];

    let mut w = MdfWriter::new(path_str)?;
    w.init_mdf_file()?;
    let cg = w.add_channel_group_with(None, |_| {})?;
    let t = w.add_channel_with(&cg, None, |c| {
        c.data_type = DataType::FloatLE;
        c.bit_count = 64;
        c.name = Some("Time".into());
    })?;
    w.set_time_channel(&t)?;
    let vlsd = w.add_channel_with(&cg, Some(&t), |c| {
        c.data_type = DataType::ByteArray;
        c.bit_count = 64;
        c.channel_type = 1;
        c.name = Some("Image".into());
    })?;
    w.start_data_block_for_cg_raw(&cg, 0, RECORD_LEN as u32, 0)?;
    w.start_signal_data_block(&vlsd)?;
    let mut offsets = Vec::new();
    let mut running: u64 = 0;
    for p in &payloads {
        offsets.push(running);
        w.write_signal_data(&vlsd, p)?;
        running += 4 + p.len() as u64;
    }
    let spanning = 4 + n as u64 - 8;
    offsets.push(spanning);
    for (i, off) in offsets.iter().enumerate() {
        let mut record = Vec::with_capacity(RECORD_LEN);
        record.extend_from_slice(&(i as f64 * 0.1).to_le_bytes());
        record.extend_from_slice(&off.to_le_bytes());
        w.write_raw_record(&cg, &record)?;
    }
    w.finish_signal_data_block(&vlsd)?;
    w.finish_data_block(&cg)?;
    w.finalize()?;

    let index = MdfIndex::from_file(path_str)?;
    let blocks = &index.channel_groups[0].channels[1].vlsd_data_blocks;
    assert!(blocks.len() >= 2, "fixture must span ##SD fragments");
    assert_eq!(blocks[0].size, 24 + 4 + n as u64, "entry 0 must fill fragment 0");

    // The spanning entry: the last 4 bytes of fragment 0, then the start of
    // fragment 1 (entry 1's length prefix and payload).
    let mut spanning_payload = vec![0xAAu8; 4];
    spanning_payload.extend_from_slice(&(5u32 * 1024 * 1024).to_le_bytes());
    spanning_payload.extend_from_slice(&[0xBB; 8]);
    let expected = Some(mf4_rs::DecodedValue::ByteArray(spanning_payload));

    let mut reader = index.open_file(path_str)?;
    assert_eq!(reader.read("Image", &ReadOptions::new().records(1, 1))?.values.len(), 1);
    assert_eq!(
        reader.read("Image", &ReadOptions::new().records(2, 1))?.values[0],
        expected
    );
    assert_eq!(reader.read("Image", &ReadOptions::new())?.values[2], expected);
    let mdf = mf4_rs::Mdf::from_file(path_str)?;
    assert_eq!(mdf.read("Image", None)?.values[2], expected);
    assert_eq!(
        mdf.read("Image", &ReadOptions::new().records(2, 1))?.values[0],
        expected
    );
    std::fs::remove_file(&path)?;
    Ok(())
}
