//! Record- and time-window reads through the index, master self-timestamps,
//! virtual masters and channel comments.

use mf4_rs::api::mdf::Mdf;
use mf4_rs::blocks::common::DataType;
use mf4_rs::error::MdfError;
use mf4_rs::index::{ByteRangeReader, FileRangeReader, MdfIndex};
use mf4_rs::parsing::decoder::DecodedValue;
use mf4_rs::writer::MdfWriter;

/// Counts the bytes requested through it.
struct Counting<R> {
    inner: R,
    bytes: u64,
}

impl<R: ByteRangeReader<Error = MdfError>> ByteRangeReader for Counting<R> {
    type Error = MdfError;
    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        self.bytes += length;
        self.inner.read_range(offset, length)
    }
}

/// `n` records of `Time = i * 0.01` and `V = i`, split over several data
/// blocks (8-byte records, ~4 MB blocks) when `n` is large.
fn write_file(name: &str, n: u64) -> String {
    let path = std::env::temp_dir().join(name);
    let path = path.to_str().unwrap().to_string();
    let mut w = MdfWriter::new(&path).unwrap();
    w.init_mdf_file().unwrap();
    let cg = w.add_channel_group_with(None, |_| {}).unwrap();
    let t = w
        .add_channel_with(&cg, None, |ch| {
            ch.data_type = DataType::FloatLE;
            ch.name = Some("Time".into());
            ch.bit_count = 64;
        })
        .unwrap();
    w.set_time_channel(&t).unwrap();
    w.add_channel_with(&cg, Some(&t), |ch| {
        ch.data_type = DataType::UnsignedIntegerLE;
        ch.name = Some("V".into());
        ch.bit_count = 64;
    })
    .unwrap();
    w.start_data_block_for_cg(&cg, 0).unwrap();
    for i in 0..n {
        w.write_record(
            &cg,
            &[DecodedValue::Float(i as f64 * 0.01), DecodedValue::UnsignedInteger(i)],
        )
        .unwrap();
    }
    w.finish_data_block(&cg).unwrap();
    w.finalize().unwrap();
    path
}

fn uints(values: &[Option<DecodedValue>]) -> Vec<u64> {
    values
        .iter()
        .map(|v| match v {
            Some(DecodedValue::UnsignedInteger(u)) => *u,
            other => panic!("unexpected {:?}", other),
        })
        .collect()
}

#[test]
fn record_window_matches_full_read_across_blocks() {
    let n = 600_000; // 16-byte records -> several 4 MB ##DT blocks
    let path = write_file("index_window_records.mf4", n);
    let index = MdfIndex::from_file(&path).unwrap();
    assert!(index.channel_groups[0].data_blocks.len() > 1);
    let mut r = index.open(FileRangeReader::new(&path).unwrap());

    let start = 262_000; // straddles the first block boundary
    let sig = r.read("V", &mf4_rs::ReadOptions::new().records(start, 1000)).unwrap();
    assert_eq!(uints(&sig.values), (start..start + 1000).collect::<Vec<_>>());
    assert_eq!(sig.timestamps.len(), 1000);
    assert!((sig.timestamps[0] - start as f64 * 0.01).abs() < 1e-9);

    assert!(r.read("V", &mf4_rs::ReadOptions::new().records(n - 1, 2)).is_err());
    assert_eq!(
        r.read("V", &mf4_rs::ReadOptions::new().records(n, 0))
            .unwrap()
            .values
            .len(),
        0
    );
}

#[test]
fn time_window_reads_only_a_small_part() {
    let n = 600_000;
    let path = write_file("index_window_time.mf4", n);
    let index = MdfIndex::from_file(&path).unwrap();
    let mut r = index.open(Counting {
        inner: FileRangeReader::new(&path).unwrap(),
        bytes: 0,
    });

    let sig = r
        .read("V", &mf4_rs::ReadOptions::new().time(Some(100.0), Some(100.5)))
        .unwrap();
    // 0.01 s spacing: records 10000..=10050 (float rounding may shift an edge)
    let got = uints(&sig.values);
    assert!(got.first().unwrap().abs_diff(10_000) <= 1, "{:?}", got.first());
    assert!(got.last().unwrap().abs_diff(10_050) <= 1, "{:?}", got.last());
    for t in &sig.timestamps {
        assert!((100.0..=100.5).contains(t));
    }
    assert!(r.reader_mut().bytes < 64 * 1024, "read {} bytes", r.reader_mut().bytes);

    // Open-ended windows and an empty window.
    let tail = r
        .read("V", &mf4_rs::ReadOptions::new().time(Some(5999.9), None))
        .unwrap();
    assert_eq!(uints(&tail.values).last(), Some(&(n - 1)));
    let head = r
        .read("V", &mf4_rs::ReadOptions::new().time(None, Some(0.025)))
        .unwrap();
    assert_eq!(uints(&head.values), vec![0, 1, 2]);
    assert!(
        r.read("V", &mf4_rs::ReadOptions::new().time(Some(1e9), None))
            .unwrap()
            .values
            .is_empty()
    );
    assert!(
        r.read("V", &mf4_rs::ReadOptions::new().time(Some(5.0), Some(4.0)))
            .unwrap()
            .values
            .is_empty()
    );

    // Time window on the master itself (its values are the time axis).
    let m = r
        .read("Time", &mf4_rs::ReadOptions::new().time(Some(1.0), Some(1.02)))
        .unwrap();
    assert_eq!(m.values.len(), 3);
    assert!(m.timestamps.is_empty());
}

#[test]
fn virtual_master_reads_record_index() {
    // A virtual master (cn_type 3) occupies no record bytes: its raw value is
    // the record index.
    let path = std::env::temp_dir().join("index_window_virtual.mf4");
    let path = path.to_str().unwrap().to_string();
    let mut w = MdfWriter::new(&path).unwrap();
    w.init_mdf_file().unwrap();
    let cg = w.add_channel_group_with(None, |_| {}).unwrap();
    let v = w
        .add_channel_with(&cg, None, |ch| {
            ch.data_type = DataType::UnsignedIntegerLE;
            ch.name = Some("V".into());
            ch.bit_count = 32;
        })
        .unwrap();
    w.add_channel_with(&cg, Some(&v), |ch| {
        ch.data_type = DataType::UnsignedIntegerLE;
        ch.name = Some("t".into());
        // The writer still reserves record bytes for it; a virtual channel's
        // bytes are ignored by readers.
        ch.channel_type = 3;
        ch.sync_type = 1;
    })
    .unwrap();
    w.start_data_block_for_cg(&cg, 0).unwrap();
    for i in 0..4u64 {
        w.write_record(
            &cg,
            &[DecodedValue::UnsignedInteger(i * 10), DecodedValue::UnsignedInteger(0)],
        )
        .unwrap();
    }
    w.finish_data_block(&cg).unwrap();
    w.finalize().unwrap();

    let index = MdfIndex::from_file(&path).unwrap();
    assert!(index.channel_groups[0].channel("t").unwrap().is_master());
    let mut r = index.open(FileRangeReader::new(&path).unwrap());
    assert_eq!(r.values("t", None).unwrap(), vec![0.0, 1.0, 2.0, 3.0]);
    let sig = r.read("V", None).unwrap();
    assert_eq!(sig.timestamps, vec![0.0, 1.0, 2.0, 3.0]);
    assert_eq!(
        uints(
            &r.read("V", &mf4_rs::ReadOptions::new().time(Some(1.0), Some(2.0)))
                .unwrap()
                .values
        ),
        vec![10, 20]
    );

    let mdf = Mdf::from_file(&path).unwrap();
    assert_eq!(mdf.read("V", None).unwrap().timestamps, vec![0.0, 1.0, 2.0, 3.0]);
}

#[test]
fn channel_comment_is_indexed_locally_and_remotely() {
    use mf4_rs::blocks::text_block::TextBlock;
    let path = std::env::temp_dir().join("index_window_comment.mf4");
    let path = path.to_str().unwrap().to_string();
    let mut w = MdfWriter::new(&path).unwrap();
    w.init_mdf_file().unwrap();
    let cg = w.add_channel_group_with(None, |_| {}).unwrap();
    let t = w
        .add_channel_with(&cg, None, |ch| {
            ch.data_type = DataType::FloatLE;
            ch.name = Some("Time".into());
            ch.bit_count = 64;
        })
        .unwrap();
    w.set_time_channel(&t).unwrap();
    let tx = TextBlock::new("seconds since start").to_bytes().unwrap();
    w.write_block_with_id(&tx, "tx_time_comment").unwrap();
    w.update_block_link(&t, 80, "tx_time_comment").unwrap(); // cn_md_comment
    w.start_data_block_for_cg(&cg, 0).unwrap();
    w.write_record(&cg, &[DecodedValue::Float(0.0)]).unwrap();
    w.finish_data_block(&cg).unwrap();
    w.finalize().unwrap();

    let local = MdfIndex::from_file(&path).unwrap();
    assert_eq!(
        local.indexed_channel("Time", None).unwrap().comment.as_deref(),
        Some("seconds since start")
    );

    let size = std::fs::metadata(&path).unwrap().len();
    let mut reader = FileRangeReader::new(&path).unwrap();
    let remote = MdfIndex::from_range_reader(&mut reader, size).unwrap();
    assert_eq!(
        remote.indexed_channel("Time", None).unwrap().comment.as_deref(),
        Some("seconds since start")
    );

    // Old JSON without the field still loads.
    let mut v: serde_json::Value = serde_json::from_str(&local.to_json().unwrap()).unwrap();
    v["channel_groups"][0]["channels"][0]
        .as_object_mut()
        .unwrap()
        .remove("comment")
        .unwrap();
    let json = v.to_string();
    assert!(
        MdfIndex::from_json(&json)
            .unwrap()
            .indexed_channel("Time", None)
            .unwrap()
            .comment
            .is_none()
    );
}

#[test]
fn writer_linear_conversion_is_applied() {
    let path = std::env::temp_dir().join("index_window_linear.mf4");
    let path = path.to_str().unwrap().to_string();
    let mut w = MdfWriter::new(&path).unwrap();
    w.init_mdf_file().unwrap();
    let cg = w.add_channel_group_with(None, |_| {}).unwrap();
    let v = w
        .add_channel_with(&cg, None, |ch| {
            ch.data_type = DataType::UnsignedIntegerLE;
            ch.name = Some("V".into());
            ch.bit_count = 16;
        })
        .unwrap();
    w.write_linear_conversion(-40.0, 0.5, Some(&v)).unwrap();
    w.start_data_block_for_cg(&cg, 0).unwrap();
    w.write_record(&cg, &[DecodedValue::UnsignedInteger(100)]).unwrap();
    w.finish_data_block(&cg).unwrap();
    w.finalize().unwrap();

    let mdf = Mdf::from_file(&path).unwrap();
    let group = &mdf.channel_groups()[0];
    let ch = &group.channels()[0];
    assert_eq!(ch.values().unwrap(), vec![10.0]);
    assert_eq!(ch.conversion().unwrap().unwrap().cc_val, vec![-40.0, 0.5]);
}

#[test]
fn window_reads_verify_block_headers() {
    use mf4_rs::index::SliceRangeReader;
    let n = 300_000; // two data blocks
    let path = write_file("index_window_headers.mf4", n);
    let index = MdfIndex::from_file(&path).unwrap();
    let blocks = index.channel_groups[0].data_blocks.clone();
    assert!(blocks.len() > 1);
    let bytes = std::fs::read(&path).unwrap();

    // A block that is not ##DT/##DV (e.g. compressed) is refused, whether the
    // window starts at the block's first record or inside it.
    let second = blocks[1].file_offset as usize;
    let mut dz = bytes.clone();
    dz[second..second + 4].copy_from_slice(b"##DZ");
    let mut r = index.open(SliceRangeReader::new(dz));
    let first_rec_of_second = (blocks[0].size - 24) / 16;
    assert!(
        r.read("V", &mf4_rs::ReadOptions::new().records(first_rec_of_second, 10))
            .is_err()
    );
    assert!(
        r.read("V", &mf4_rs::ReadOptions::new().records(first_rec_of_second + 5, 10))
            .is_err()
    );
    assert!(
        r.read("V", &mf4_rs::ReadOptions::new().records(0, 10)).is_ok(),
        "first block is intact"
    );

    // A header shorter than the index expects (stale index / other file).
    let mut short = bytes.clone();
    let len_pos = second + 8;
    let real = u64::from_le_bytes(short[len_pos..len_pos + 8].try_into().unwrap());
    short[len_pos..len_pos + 8].copy_from_slice(&(real - 16 * 100).to_le_bytes());
    let mut r = index.open(SliceRangeReader::new(short));
    let err = r
        .read("V", &mf4_rs::ReadOptions::new().records(n - 10, 10))
        .unwrap_err()
        .to_string();
    assert!(err.contains("rebuild the index"), "{err}");
}

#[test]
fn virtual_read_is_bounded_by_the_data() {
    let path = write_file("index_window_forged.mf4", 10);
    let mut index = MdfIndex::from_file(&path).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&index.to_json().unwrap()).unwrap();
    v["channel_groups"][0]["record_count"] = serde_json::json!(u64::MAX / 2);
    v["channel_groups"][0]["channels"][1]["channel_type"] = serde_json::json!(6);
    index = MdfIndex::from_json(&v.to_string()).unwrap();
    let mut r = index.open(FileRangeReader::new(&path).unwrap());
    // Ten records are stored, whatever the group's count says.
    assert_eq!(r.decoded_values("V", None).unwrap().len(), 10);
    assert!(r.read("V", &mf4_rs::ReadOptions::new().records(0, 11)).is_err());
}

#[test]
fn writer_conversion_after_start_data_block_is_refused() {
    let path = std::env::temp_dir().join("index_window_late_conv.mf4");
    let mut w = MdfWriter::new(path.to_str().unwrap()).unwrap();
    w.init_mdf_file().unwrap();
    let cg = w.add_channel_group_with(None, |_| {}).unwrap();
    let v = w
        .add_channel_with(&cg, None, |ch| {
            ch.data_type = DataType::UnsignedIntegerLE;
            ch.name = Some("V".into());
            ch.bit_count = 8;
        })
        .unwrap();
    w.start_data_block_for_cg(&cg, 0).unwrap();
    assert!(w.write_linear_conversion(0.0, 1.0, Some(&v)).is_err());
    assert!(w.write_value_to_text_conversion(&[(1, "one")], "x", Some(&v)).is_err());
}

#[test]
fn column_virtual_master_is_bounded_by_its_signal_groups() {
    // Source with a virtual master; the column-oriented output keeps it as a
    // byte-less time group referenced by the signal group.
    let src = std::env::temp_dir().join("index_window_colvirt.mf4");
    let out = std::env::temp_dir().join("index_window_colvirt_out.mf4");
    let mut w = MdfWriter::new(src.to_str().unwrap()).unwrap();
    w.init_mdf_file().unwrap();
    let cg = w.add_channel_group_with(None, |_| {}).unwrap();
    let t = w
        .add_channel_with(&cg, None, |ch| {
            ch.data_type = DataType::UnsignedIntegerLE;
            ch.name = Some("t".into());
            ch.channel_type = 3;
            ch.sync_type = 1;
            ch.bit_count = 0;
        })
        .unwrap();
    w.add_channel_with(&cg, Some(&t), |ch| {
        ch.data_type = DataType::UnsignedIntegerLE;
        ch.name = Some("V".into());
        ch.bit_count = 32;
    })
    .unwrap();
    w.start_data_block_for_cg(&cg, 0).unwrap();
    for i in 0..50u64 {
        w.write_record(
            &cg,
            &[DecodedValue::UnsignedInteger(0), DecodedValue::UnsignedInteger(i)],
        )
        .unwrap();
    }
    w.finish_data_block(&cg).unwrap();
    w.finalize().unwrap();
    mf4_rs::column::to_column_oriented(&src, &out, &Default::default()).unwrap();

    let index = MdfIndex::from_file(out.to_str().unwrap()).unwrap();
    let time_group = index
        .channel_groups
        .iter()
        .position(|g| g.channel("t").is_some())
        .unwrap();
    assert!(
        index.channel_groups[time_group].data_blocks.is_empty(),
        "time group stores no bytes"
    );
    let mut r = index.open(FileRangeReader::new(out.to_str().unwrap()).unwrap());
    let sig = r.read("V", None).unwrap();
    assert_eq!(sig.values.len(), 50);
    assert_eq!(sig.timestamps, (0..50).map(|i| i as f64).collect::<Vec<_>>());

    // A forged time-group record count is limited to the signal's records.
    let mut v: serde_json::Value = serde_json::from_str(&index.to_json().unwrap()).unwrap();
    v["channel_groups"][time_group]["record_count"] = serde_json::json!(u64::MAX / 2);
    let forged = MdfIndex::from_json(&v.to_string()).unwrap();
    let mut r = forged.open(FileRangeReader::new(out.to_str().unwrap()).unwrap());
    assert_eq!(r.decoded_values("t", None).unwrap().len(), 50);
}
