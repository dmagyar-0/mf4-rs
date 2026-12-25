//! Writer calls in an unusual order, or after a failed write, must not lose or
//! damage records without an error.

mod common;

use common::tmp;
use mf4_rs::blocks::common::DataType;
use mf4_rs::error::MdfError;
use mf4_rs::{DecodedValue, Mdf, MdfIndex, MdfWriter, ReadOptions};

fn float(v: f64) -> DecodedValue {
    DecodedValue::Float(v)
}

fn new_writer(path: &str) -> MdfWriter {
    let mut w = MdfWriter::new(path).unwrap();
    w.init_mdf_file().unwrap();
    w
}

/// A group `name` with a time channel `t` and a float channel `v`.
fn group(w: &mut MdfWriter, name: &str) -> String {
    let g = w.add_channel_group(Some(name)).unwrap();
    w.add_time_channel(&g, "t").unwrap();
    w.add_float_channel(&g, "v").unwrap();
    g
}

fn values(path: &str, channel: &str, group: &str) -> Vec<f64> {
    let options = ReadOptions::new().group(group);
    let direct = Mdf::from_file(path).unwrap().values(channel, &options).unwrap();
    let index = MdfIndex::from_file(path).unwrap().values(channel, &options).unwrap();
    let bits = |v: &[f64]| v.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&direct), bits(&index));
    direct
}

fn refused<T>(result: Result<T, MdfError>, part: &str) {
    match result {
        Err(MdfError::InvalidArgument(text)) => assert!(text.contains(part), "{text}"),
        Err(other) => panic!("another error: {other}"),
        Ok(_) => panic!("accepted, expected an error with '{part}'"),
    }
}

#[test]
fn finalize_finishes_open_data_blocks() {
    let write = |path: &str, finish: bool| {
        let mut w = new_writer(path);
        w.set_start_time(1).unwrap();
        let a = group(&mut w, "A");
        let b = group(&mut w, "B");
        w.add_string_channel(&b, "s").unwrap();
        w.start_data_block(&a).unwrap();
        w.start_data_block(&b).unwrap();
        for i in 0..5 {
            let i = f64::from(i);
            w.write_record(&a, &[float(i), float(i * 2.0)]).unwrap();
            let text = DecodedValue::String(format!("text {i}"));
            w.write_record(&b, &[float(i), float(i * 3.0), text]).unwrap();
        }
        if finish {
            w.finish_data_block(&a).unwrap();
            w.finish_data_block(&b).unwrap();
        }
        w.finalize().unwrap();
    };
    let (open, finished) = (tmp("finalize_open.mf4"), tmp("finalize_finished.mf4"));
    write(&open, false);
    write(&finished, true);
    assert_eq!(values(&open, "v", "A"), [0.0, 2.0, 4.0, 6.0, 8.0]);
    assert_eq!(values(&open, "v", "B"), [0.0, 3.0, 6.0, 9.0, 12.0]);
    let text = |path: &str| Mdf::from_file(path).unwrap().read("s", None).unwrap().values;
    assert_eq!(text(&open), text(&finished));
    let count = |path: &str| {
        let mdf = Mdf::from_file(path).unwrap();
        mdf.groups().unwrap().iter().map(|g| g.record_count).collect::<Vec<_>>()
    };
    assert_eq!(count(&open), [5, 5]);
    // The blocks are finished in the order they were started.
    assert_eq!(
        std::fs::metadata(&open).unwrap().len(),
        std::fs::metadata(&finished).unwrap().len()
    );
}

#[test]
fn finalize_finishes_open_signal_data() {
    let path = tmp("finalize_signal_data.mf4");
    let mut w = new_writer(&path);
    let g = w.add_channel_group(Some("G")).unwrap();
    let t = w.add_time_channel(&g, "t").unwrap();
    let s = w
        .add_channel_with(&g, Some(&t), |c| {
            c.name = Some("s".into());
            c.data_type = DataType::StringUtf8;
            c.channel_type = 1;
        })
        .unwrap();
    w.start_data_block_for_cg_raw(&g, 0, 16, 0).unwrap();
    w.start_signal_data_block(&s).unwrap();
    w.write_raw_record(&g, &[0; 16]).unwrap();
    w.write_signal_data(&s, b"hello").unwrap();
    w.finalize().unwrap();
    let read = Mdf::from_file(&path).unwrap().read("s", None).unwrap().values;
    assert_eq!(read, [Some(DecodedValue::String("hello".into()))]);
}

#[test]
fn a_finished_group_cannot_be_started_again() {
    let path = tmp("restart.mf4");
    let mut w = new_writer(&path);
    let g = group(&mut w, "G");
    // Nothing is lost when the first block held no records.
    w.start_data_block(&g).unwrap();
    w.finish_data_block(&g).unwrap();
    w.start_data_block(&g).unwrap();
    w.write_record(&g, &[float(0.0), float(5.0)]).unwrap();
    w.finish_data_block(&g).unwrap();
    refused(w.start_data_block(&g), "already has records");
    refused(w.start_data_block_for_cg_raw(&g, 0, 16, 0), "already has records");
    w.finalize().unwrap();
    assert_eq!(values(&path, "v", "G"), [5.0]);
}

#[test]
fn a_channel_outside_the_written_records_is_refused() {
    let path = tmp("late_channel.mf4");
    let mut w = new_writer(&path);
    let g = group(&mut w, "G");
    w.start_data_block(&g).unwrap();
    refused(w.add_float_channel(&g, "late"), "late");
    w.write_record(&g, &[float(0.0), float(5.0)]).unwrap();
    // Other groups can still be added, and so can another view of the bytes.
    let other = group(&mut w, "Other");
    w.write_record(&g, &[float(1.0), float(6.0)]).unwrap();
    w.finish_data_block(&g).unwrap();
    refused(w.add_string_channel(&g, "late"), "late");
    w.start_data_block(&other).unwrap();
    w.finalize().unwrap();
    assert_eq!(values(&path, "v", "G"), [5.0, 6.0]);
    assert_eq!(
        Mdf::from_file(&path).unwrap().channel_names().unwrap(),
        ["t", "v", "t", "v"]
    );
}

#[test]
fn a_value_to_text_table_must_fit_its_block() {
    let path = tmp("large_table.mf4");
    let mut w = new_writer(&path);
    let g = w.add_channel_group(Some("G")).unwrap();
    let c = w.add_int_channel(&g, "c").unwrap();
    let mapping: Vec<(i64, &str)> = (0..65_535).map(|i| (i, "x")).collect();
    let before = w.offset();
    refused(w.add_value_to_text_conversion(&c, &mapping, "other"), "65534");
    assert_eq!(w.offset(), before);
    w.add_value_to_text_conversion(&c, &mapping[..65_534], "other").unwrap();
    w.start_data_block(&g).unwrap();
    w.write_record_u64(&g, &[65_533]).unwrap();
    w.write_record_u64(&g, &[65_534]).unwrap();
    w.finalize().unwrap();
    let text = |t: &str| Some(DecodedValue::String(t.into()));
    let read = Mdf::from_file(&path).unwrap().read("c", None).unwrap().values;
    assert_eq!(read, [text("x"), text("other")]);
}

/// Keys are stored as `f64`.
#[test]
fn value_to_text_keys_that_become_equal_are_refused() {
    let mut w = new_writer(&tmp("large_keys.mf4"));
    let g = w.add_channel_group(Some("G")).unwrap();
    let c = w.add_int_channel(&g, "c").unwrap();
    let big = 1i64 << 53;
    refused(
        w.add_value_to_text_conversion(&c, &[(big, "A"), (big + 1, "B")], ""),
        "cannot be told apart",
    );
    w.add_value_to_text_conversion(&c, &[(big, "A"), (big, "A"), (i64::MAX, "max")], "")
        .unwrap();
}

#[test]
fn each_group_of_add_channel_group_with_has_its_own_data() {
    let path = tmp("previous_group.mf4");
    let mut w = new_writer(&path);
    let a = w.add_channel_group_with(None, |_| {}).unwrap();
    w.add_float_channel(&a, "x").unwrap();
    let b = w.add_channel_group_with(Some(&a), |_| {}).unwrap();
    w.add_float_channel(&b, "y").unwrap();
    for (g, v) in [(&a, 1.0), (&b, 2.0)] {
        w.start_data_block(g).unwrap();
        w.write_record(g, &[float(v)]).unwrap();
        w.write_record(g, &[float(v + 10.0)]).unwrap();
        w.finish_data_block(g).unwrap();
    }
    w.finalize().unwrap();
    let mdf = Mdf::from_file(&path).unwrap();
    let index = MdfIndex::from_file(&path).unwrap();
    for (name, expected) in [("x", [1.0, 11.0]), ("y", [2.0, 12.0])] {
        assert_eq!(mdf.values(name, None).unwrap(), expected);
        assert_eq!(index.values(name, None).unwrap(), expected);
    }
}

#[test]
fn init_comes_first_and_once() {
    let path = tmp("init_order.mf4");
    let mut w = MdfWriter::new(&path).unwrap();
    refused(w.add_channel_group(Some("G")), "init_mdf_file");
    refused(w.set_start_time(5), "init_mdf_file");
    w.init_mdf_file().unwrap();
    refused(w.init_mdf_file(), "init_mdf_file");
    let g = group(&mut w, "G");
    w.start_data_block(&g).unwrap();
    w.write_record(&g, &[float(0.0), float(5.0)]).unwrap();
    w.finalize().unwrap();
    assert_eq!(values(&path, "v", "G"), [5.0]);
}

/// `write` fails when the file is full; then every record before it is there.
fn full_file(name: &str, size: usize, write: impl FnOnce(&mut MdfWriter, &str) -> Result<(), MdfError>) {
    let path = tmp(name);
    let mut w = MdfWriter::new_mmap(&path, size).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_float_channel(&g, "v").unwrap();
    w.start_data_block(&g).unwrap();
    for i in 0..5 {
        w.write_record(&g, &[float(f64::from(i))]).unwrap();
    }
    write(&mut w, &g).unwrap_err();
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    let read = values(&path, "v", "G");
    assert!(read.len() >= 5 && read.iter().enumerate().all(|(i, v)| *v == i as f64));
    assert_eq!(
        Mdf::from_file(&path).unwrap().groups().unwrap()[0].record_count,
        read.len() as u64
    );
}

#[test]
fn records_that_were_not_written_are_not_counted() {
    let more: Vec<Vec<DecodedValue>> = (5..1005).map(|i| vec![float(f64::from(i))]).collect();
    full_file("full_batch.mf4", 4096, |w, g| {
        w.write_records(g, more.iter().map(Vec::as_slice))
    });
    full_file("full_single.mf4", 4096, |w, g| {
        more.iter().try_for_each(|r| w.write_record(g, r))
    });
}

#[test]
fn raw_records_that_were_not_written_are_not_counted() {
    let path = tmp("full_raw.mf4");
    let mut w = MdfWriter::new_mmap(&path, 4096).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_float_channel(&g, "v").unwrap();
    w.start_data_block_for_cg_raw(&g, 0, 8, 0).unwrap();
    let written = (0..1000)
        .take_while(|i| w.write_raw_record(&g, &f64::from(*i).to_le_bytes()).is_ok())
        .count();
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    assert_eq!(values(&path, "v", "G").len(), written);
}

/// The file is full exactly where the second 4 MB block would start.
#[test]
fn a_block_that_cannot_be_started_does_not_count_records_twice() {
    let mut probe = MdfWriter::new(&tmp("full_split_probe.mf4")).unwrap();
    probe.init_mdf_file().unwrap();
    let g = probe.add_channel_group(Some("G")).unwrap();
    probe.add_float_channel(&g, "v").unwrap();
    let start = probe.offset().next_multiple_of(8) as usize;
    full_file("full_split.mf4", start + 4 * 1024 * 1024 + 8, |w, g| {
        let result = (5..).try_for_each(|i| w.write_record(g, &[float(f64::from(i))]));
        w.write_record(g, &[float(0.0)]).unwrap_err();
        result
    });
}

#[test]
fn bytes_that_do_not_fit_are_refused() {
    let path = tmp("long_bytes.mf4");
    let mut w = new_writer(&path);
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_channel_with(&g, None, |c| {
        c.name = Some("b".into());
        c.data_type = DataType::ByteArray;
        c.bit_count = 16;
    })
    .unwrap();
    w.start_data_block(&g).unwrap();
    let bytes = |b: &[u8]| [DecodedValue::ByteArray(b.to_vec())];
    refused(w.write_record(&g, &bytes(&[1, 2, 3])), "3 bytes");
    w.write_record(&g, &bytes(&[1, 2])).unwrap();
    w.write_record(&g, &bytes(&[1])).unwrap();
    w.finalize().unwrap();
    let read = Mdf::from_file(&path).unwrap().read("b", None).unwrap().values;
    let expected = [[1, 2], [1, 0]].map(|b| Some(DecodedValue::ByteArray(b.to_vec())));
    assert_eq!(read, expected);
}

#[test]
fn a_record_too_large_for_its_field_is_refused() {
    let mut w = new_writer(&tmp("huge_record.mf4"));
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_channel_with(&g, None, |c| {
        c.name = Some("far".into());
        c.data_type = DataType::FloatLE;
        c.byte_offset = u32::MAX - 3;
        c.bit_count = 64;
    })
    .unwrap();
    refused(w.start_data_block(&g), "record");
}

#[test]
fn ids_of_the_wrong_kind_are_refused() {
    let path = tmp("wrong_ids.mf4");
    let mut w = new_writer(&path);
    let g = group(&mut w, "G");
    let v = w.add_float_channel(&g, "w").unwrap();
    refused(w.set_channel_group_name(&v, "X"), "channel group");
    refused(w.set_channel_group_comment(&v, "X"), "channel group");
    refused(w.add_linear_conversion(&g, 1.0, 2.0), "channel");
    refused(w.add_value_to_text_conversion(&g, &[(1, "a")], ""), "channel");
    refused(w.set_time_channel(&g), "channel");
    refused(w.add_linear_conversion("nope", 1.0, 2.0), "nope");
    refused(w.set_channel_group_name("nope", "X"), "nope");
    refused(w.start_data_block("nope"), "nope");
    refused(w.finish_data_block(&g), &g);
    w.finalize().unwrap();
    let mdf = Mdf::from_file(&path).unwrap();
    assert_eq!(mdf.channel_names().unwrap(), ["t", "v", "w"]);
    assert_eq!(mdf.groups().unwrap()[0].name.as_deref(), Some("G"));
}

#[test]
fn a_group_has_one_time_channel() {
    let path = tmp("second_master.mf4");
    let mut w = new_writer(&path);
    let g = group(&mut w, "G");
    let s = w.add_string_channel(&g, "s").unwrap();
    refused(w.set_time_channel(&s), "variable-length");
    let v = w.add_float_channel(&g, "w").unwrap();
    w.set_time_channel(&v).unwrap();
    w.start_data_block(&g).unwrap();
    let text = DecodedValue::String("a".into());
    w.write_record(&g, &[float(1.0), float(2.0), text, float(3.0)]).unwrap();
    w.finalize().unwrap();
    let mdf = Mdf::from_file(&path).unwrap();
    let masters: Vec<_> = mdf.groups().unwrap()[0].channels.iter().map(|c| c.is_master).collect();
    assert_eq!(masters, [false, false, false, true]);
    assert_eq!(mdf.read("v", None).unwrap().timestamps, [3.0]);
}
