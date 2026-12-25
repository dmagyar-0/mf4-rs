//! A merged file has one start time, and every time in it counts from there.

mod common;

use common::tmp;
use mf4_rs::blocks::channel_block::ChannelBlock;
use mf4_rs::{DataType, DecodedValue, Mdf, MdfIndex, MdfWriter, ReadOptions, cut_mdf_by_time, merge_files};

const N: u64 = 5;
const START: u64 = 1_700_000_000_000_000_000;
const SECOND: u64 = 1_000_000_000;

/// How the time axis of a test file is stored: the raw value of a time in
/// tenths of a second, and the linear conversion to seconds.
struct Axis {
    data_type: DataType,
    bits: u32,
    channel_type: u8,
    raw: fn(u64) -> Vec<u8>,
    linear: Option<(f64, f64)>,
}

fn axis(data_type: DataType, bits: u32, raw: fn(u64) -> Vec<u8>, linear: Option<(f64, f64)>) -> Axis {
    Axis {
        data_type,
        bits,
        channel_type: 2,
        raw,
        linear,
    }
}

fn seconds() -> Axis {
    axis(DataType::FloatLE, 64, |i| (i as f64 * 0.1).to_le_bytes().to_vec(), None)
}

fn nanoseconds() -> Axis {
    axis(
        DataType::UnsignedIntegerLE,
        64,
        |i| (i * SECOND / 10).to_le_bytes().to_vec(),
        Some((0.0, 1e-9)),
    )
}

/// `N` records 0.1 s apart: the time, then `v` = `first`, `first` + 1, ...
fn write(path: &str, start: u64, group: &str, axis: &Axis, first: u32) {
    let time_bytes = if axis.channel_type == 3 { 0 } else { axis.bits / 8 };
    let mut w = MdfWriter::new(path).unwrap();
    w.init_mdf_file().unwrap();
    w.set_start_time(start).unwrap();
    let g = w.add_channel_group(Some(group)).unwrap();
    let configure = |c: &mut ChannelBlock| {
        c.name = Some("t".into());
        c.channel_type = axis.channel_type;
        c.sync_type = 1;
        c.data_type = axis.data_type.clone();
        c.bit_count = axis.bits;
        // A stated range must follow the values.
        (c.flags, c.min_raw_value, c.max_raw_value) = (1 << 3, 0.0, 7.0);
    };
    let t = w.add_channel_preserving_offsets(&g, None, configure).unwrap();
    if let Some((offset, factor)) = axis.linear {
        w.add_linear_conversion(&t, offset, factor).unwrap();
    }
    w.add_channel_preserving_offsets(&g, Some(&t), |c| {
        c.name = Some("v".into());
        c.data_type = DataType::UnsignedIntegerLE;
        c.byte_offset = time_bytes;
        c.bit_count = 32;
    })
    .unwrap();
    w.start_data_block_for_cg_raw(&g, 0, time_bytes + 4, 0).unwrap();
    for i in 0..N {
        let mut record = if time_bytes == 0 { Vec::new() } else { (axis.raw)(i) };
        record.extend((first + i as u32).to_le_bytes());
        w.write_raw_record(&g, &record).unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
}

fn times(mdf: &Mdf, group: usize) -> Vec<f64> {
    let options = ReadOptions::new().group(group);
    let signal = mdf.read("v", &options).unwrap();
    assert_eq!(mdf.values("t", &options).unwrap(), signal.timestamps);
    signal.timestamps
}

#[track_caller]
fn assert_close(times: &[f64], expected: &[f64]) {
    assert_eq!(times.len(), expected.len(), "{times:?}");
    for (time, expected) in times.iter().zip(expected) {
        assert!((time - expected).abs() < 1e-9, "{times:?} instead of {expected:?}");
    }
}

/// The times of `N` records from each of `starts` on.
fn from(starts: &[f64]) -> Vec<f64> {
    let records = |&start: &f64| (0..N).map(move |i| start + i as f64 * 0.1);
    starts.iter().flat_map(records).collect()
}

/// Every way to store a time is shifted, and joined records are found by time.
#[test]
fn joined_times_count_from_the_earlier_start() {
    let mut virtual_time = axis(DataType::UnsignedIntegerLE, 64, |_| Vec::new(), Some((0.0, 0.1)));
    virtual_time.channel_type = 3;
    // (axis, 0.5 s are a whole number of its steps and it has room for them)
    let axes = [
        (seconds(), true),
        (nanoseconds(), true),
        (
            axis(
                DataType::FloatBE,
                64,
                |i| (i as f64 * 100.0).to_be_bytes().to_vec(),
                Some((0.0, 1e-3)),
            ),
            true,
        ),
        (
            axis(
                DataType::SignedIntegerBE,
                32,
                |i| (i as i32 * 10 - 40).to_be_bytes().to_vec(),
                Some((0.4, 0.01)),
            ),
            true,
        ),
        (
            axis(
                DataType::FloatLE,
                32,
                |i| (i as f32).to_le_bytes().to_vec(),
                Some((0.0, 0.1)),
            ),
            false,
        ),
        // 60.5 s are 605 steps, more than a byte holds.
        (
            axis(DataType::UnsignedIntegerLE, 8, |i| vec![i as u8], Some((0.0, 0.1))),
            false,
        ),
        (virtual_time, false),
    ];
    for (n, (axis, in_place)) in axes.iter().enumerate() {
        let [a, b, out, cut] = ["a", "b", "out", "cut"].map(|name| tmp(&format!("joined_{n}_{name}.mf4")));
        write(&a, START, "G", axis, 0);
        write(&b, START + 60 * SECOND + SECOND / 2, "G", axis, 100);
        // The order of the arguments does not matter.
        for (first, second) in [(&a, &b), (&b, &a)] {
            merge_files(&out, first, second).unwrap();
            let merged = Mdf::from_file(&out).unwrap();
            assert_eq!(merged.start_time_ns(), Some(START), "axis {n}");
            assert_eq!(merged.groups().unwrap().len(), 1, "axis {n}");
            assert_close(&times(&merged, 0), &from(&[0.0, 60.5]));
            let values: Vec<f64> = (0..N).chain(100..100 + N).map(|v| v as f64).collect();
            assert_eq!(merged.values("v", None).unwrap(), values);
            let window = ReadOptions::new().time(Some(60.45), Some(60.75));
            assert_eq!(merged.values("v", &window).unwrap(), [100.0, 101.0, 102.0]);
            let index = MdfIndex::from_file(&out).unwrap();
            assert_eq!(index.values("v", &window).unwrap(), [100.0, 101.0, 102.0]);

            let groups = merged.channel_groups();
            let channels = groups[0].channels();
            let time = channels[0].block();
            assert_eq!(time.byte_offset == 0, *in_place, "axis {n}");
            if *in_place {
                assert_eq!((time.min_raw_value, time.flags & 8), (0.0, 8));
                assert!(time.max_raw_value > 7.0);
            } else {
                assert_eq!((time.max_raw_value, time.flags & 8), (0.0, 0));
            }
            cut_mdf_by_time(&out, &cut, 60.45, 70.0).unwrap();
            assert_eq!(Mdf::from_file(&cut).unwrap().values("v", None).unwrap(), values[5..]);
        }
    }
}

/// Merging file after file joins them all, whatever the order.
#[test]
fn results_of_a_merge_can_be_merged() {
    for (n, axis) in [seconds(), nanoseconds()].iter().enumerate() {
        let [a, b, c, ab, abc] = ["a", "b", "c", "ab", "abc"].map(|name| tmp(&format!("chain_{n}_{name}.mf4")));
        write(&a, START, "G", axis, 0);
        write(&b, START + 10 * SECOND + 123, "G", axis, 100);
        write(&c, START - 3600 * SECOND, "G", axis, 200);
        merge_files(&ab, &a, &b).unwrap();
        merge_files(&abc, &ab, &c).unwrap();
        let merged = Mdf::from_file(&abc).unwrap();
        assert_eq!(merged.start_time_ns(), Some(START - 3600 * SECOND));
        assert_eq!(merged.groups().unwrap().len(), 1);
        assert_close(&times(&merged, 0), &from(&[0.0, 3600.0, 3610.000000123]));
    }
}

/// Groups of different names stay apart, but share the time axis.
#[test]
fn only_groups_of_the_same_name_are_joined() {
    let [a, b, out] = ["names_a", "names_b", "names_out"].map(|name| tmp(&format!("{name}.mf4")));
    for axis in [seconds(), nanoseconds()] {
        write(&a, START, "Engine", &axis, 0);
        write(&b, START + 2 * SECOND, "Gearbox", &axis, 100);
        merge_files(&out, &a, &b).unwrap();
        let merged = Mdf::from_file(&out).unwrap();
        let names: Vec<_> = merged.groups().unwrap().into_iter().map(|g| g.name).collect();
        assert_eq!(names, [Some("Engine".to_string()), Some("Gearbox".to_string())]);
        assert_close(&times(&merged, 0), &from(&[0.0]));
        assert_close(&times(&merged, 1), &from(&[2.0]));
    }
}

/// Without two start times there is nothing to shift by: records stay as they are.
#[test]
fn times_are_kept_without_a_start_time() {
    let [a, b, out] = ["unknown_a", "unknown_b", "unknown_out"].map(|name| tmp(&format!("{name}.mf4")));
    for (first, second, start) in [(0, START, None), (START, 0, Some(START)), (START, START, Some(START))] {
        write(&a, first, "G", &nanoseconds(), 0);
        write(&b, second, "G", &nanoseconds(), 100);
        merge_files(&out, &a, &b).unwrap();
        let merged = Mdf::from_file(&out).unwrap();
        assert_eq!(merged.start_time_ns(), start);
        assert_close(&times(&merged, 0), &from(&[0.0, 0.0]));
    }
}

/// A distance does not depend on when a recording started.
#[test]
fn only_time_axes_are_shifted() {
    let [a, b, out] = ["distance_a", "distance_b", "distance_out"].map(|name| tmp(&format!("{name}.mf4")));
    for (path, start) in [(&a, START), (&b, START + 5 * SECOND)] {
        let mut w = MdfWriter::new(path).unwrap();
        w.init_mdf_file().unwrap();
        w.set_start_time(start).unwrap();
        let g = w.add_channel_group(Some("G")).unwrap();
        w.add_channel_with(&g, None, |c| {
            c.name = Some("d".into());
            c.data_type = DataType::FloatLE;
            c.bit_count = 64;
            (c.channel_type, c.sync_type) = (2, 3);
        })
        .unwrap();
        w.start_data_block(&g).unwrap();
        w.write_record(&g, &[DecodedValue::Float(7.0)]).unwrap();
        w.finish_data_block(&g).unwrap();
        w.finalize().unwrap();
    }
    merge_files(&out, &a, &b).unwrap();
    assert_eq!(Mdf::from_file(&out).unwrap().values("d", None).unwrap(), [7.0, 7.0]);
}

/// Groups of raw records: channels as (name, type, sync type, byte offset,
/// linear factor), 64-bit floats or, when virtual, integers.
type Channels<'a> = &'a [(&'a str, u8, u8, u32, f64)];

fn write_raw(path: &str, start: u64, channels: Channels, data_bytes: u32, records: &[Vec<u8>]) {
    let mut w = MdfWriter::new(path).unwrap();
    w.init_mdf_file().unwrap();
    w.set_start_time(start).unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    let mut previous: Option<String> = None;
    for &(name, channel_type, sync_type, byte_offset, factor) in channels {
        let id = w
            .add_channel_preserving_offsets(&g, previous.as_deref(), |c| {
                c.name = Some(name.into());
                (c.channel_type, c.sync_type, c.byte_offset, c.bit_count) = (channel_type, sync_type, byte_offset, 64);
                c.data_type = match channel_type {
                    3 | 6 => DataType::UnsignedIntegerLE,
                    _ => DataType::FloatLE,
                };
            })
            .unwrap();
        w.add_linear_conversion(&id, 0.0, factor).unwrap();
        previous = Some(id);
    }
    w.start_data_block_for_cg_raw(&g, 0, data_bytes, 0).unwrap();
    for record in records {
        w.write_raw_record(&g, record).unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
}

/// A group that stores nothing gets the data bytes of the one it is joined with.
#[test]
fn a_group_without_bytes_joins_one_with_bytes() {
    let [a, b, out] = ["bytes_a", "bytes_b", "bytes_out"].map(|name| tmp(&format!("{name}.mf4")));
    let channels: Channels = &[("t", 3, 1, 0, 0.1), ("i", 6, 0, 0, 1.0)];
    for (channels, later) in [(channels, 0), (channels, 5), (&channels[..1], 0), (&channels[..1], 5)] {
        for n in 1..8 {
            write_raw(&a, START, channels, 4, &[vec![1; 4], vec![2; 4]]);
            write_raw(&b, START + later * SECOND, channels, 0, &vec![Vec::new(); n]);
            merge_files(&out, &a, &b).unwrap();
            let merged = Mdf::from_file(&out).unwrap();
            let own = |start: f64, n: usize| (0..n).map(move |i| start + i as f64 * 0.1);
            let expected: Vec<f64> = own(0.0, 2).chain(own(later as f64, n)).collect();
            assert_close(&merged.values("t", None).unwrap(), &expected);
            if channels.len() == 2 {
                let positions: Vec<f64> = (0..2).chain(0..n).map(|i| i as f64).collect();
                assert_eq!(merged.values("i", None).unwrap(), positions);
            }
        }
    }
}

/// The time is shifted also when another master comes before it.
#[test]
fn a_time_axis_behind_an_angle_is_shifted() {
    let [a, b, out] = ["angle_a", "angle_b", "angle_out"].map(|name| tmp(&format!("{name}.mf4")));
    let channels: Channels = &[("angle", 2, 2, 0, 1.0), ("t", 2, 1, 8, 1.0)];
    let records: Vec<Vec<u8>> = (0..3)
        .map(|i| {
            [i as f64 * 9.0, i as f64]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect()
        })
        .collect();
    write_raw(&a, START, channels, 16, &records);
    write_raw(&b, START + 5 * SECOND, channels, 16, &records);
    merge_files(&out, &a, &b).unwrap();
    let merged = Mdf::from_file(&out).unwrap();
    assert_eq!(merged.values("t", None).unwrap(), [0.0, 1.0, 2.0, 5.0, 6.0, 7.0]);
    assert_eq!(merged.values("angle", None).unwrap(), [0.0, 9.0, 18.0, 0.0, 9.0, 18.0]);
}

/// Integer nanoseconds are shifted by exactly the difference, and a factor too
/// small to divide by does not make the times infinite.
#[test]
fn long_gaps_are_exact() {
    let [a, b, out] = ["gap_a", "gap_b", "gap_out"].map(|name| tmp(&format!("{name}.mf4")));
    let gap = 86_400_000_123_456_789;
    write(&a, START, "G", &nanoseconds(), 0);
    write(&b, START + gap, "G", &nanoseconds(), 0);
    merge_files(&out, &a, &b).unwrap();
    let raw = Mdf::from_file(&out)
        .unwrap()
        .read("t", &ReadOptions::new().raw(true))
        .unwrap();
    assert_eq!(raw.values[N as usize], Some(DecodedValue::UnsignedInteger(gap)));

    let channels: Channels = &[("t", 2, 1, 0, 1e-300)];
    let record = 1e300f64.to_le_bytes().to_vec();
    write_raw(&a, 1, channels, 8, std::slice::from_ref(&record));
    write_raw(&b, START, channels, 8, &[record]);
    merge_files(&out, &a, &b).unwrap();
    let times = Mdf::from_file(&out).unwrap().values("t", None).unwrap();
    assert!((times[1] - 1.7e9 - 1.0).abs() < 1e-3, "{times:?}");
}

/// A small file that declares huge records does not make a huge output.
#[test]
fn records_are_not_padded_to_a_forged_size() {
    let [a, b, out] = ["forged_a", "forged_b", "forged_out"].map(|name| tmp(&format!("{name}.mf4")));
    let channels: Channels = &[("t", 2, 1, 0, 1.0)];
    write_raw(&a, START, channels, 1 << 24, &[]);
    write_raw(&b, START, channels, 8, &vec![vec![0; 8]; 4]);
    merge_files(&out, &a, &b).unwrap();
    assert!(std::fs::metadata(&out).unwrap().len() < 1 << 16);
    assert_eq!(Mdf::from_file(&out).unwrap().groups().unwrap().len(), 2);
}
