//! Records or fields without bytes: every channel of a group has one value per
//! record, whichever way the file is read, and no operation loses them.

mod common;
use common::{cn_data, put_u64, raw_block, tmp};
use mf4_rs::index::SliceRangeReader;
use mf4_rs::{ColumnOptions, DecodedValue, Mdf, MdfError, MdfIndex, ReadOptions, TimeRange};

const RECORDS: u64 = 5;

/// `(name, cn_type, data type, byte offset, bits, flags)`
type Channel = (&'static str, u8, u8, u32, u32, u32);
const VIRTUAL_TIME: Channel = ("Time", 3, 4, 0, 0, 0);
const COUNTER: Channel = ("Counter", 6, 0, 0, 0, 0);

/// A file with one group: `data` holds its records of `data_bytes` bytes and
/// `inval_bytes` invalidation bytes.
fn file(channels: &[Channel], data: Option<&[u8]>, cycles: u64, data_bytes: u32, inval_bytes: u32) -> Vec<u8> {
    let mut b = vec![0u8; 64];
    b[..8].copy_from_slice(b"MDF     ");
    b[8..16].copy_from_slice(b"4.10    ");
    b[28..30].copy_from_slice(&410u16.to_le_bytes());
    let mut add = |block: Vec<u8>| {
        let at = b.len() as u64;
        b.extend_from_slice(&block);
        at
    };
    let header = add(raw_block(b"##HD", &[0; 6], &[0; 32]));
    let mut next = 0;
    for &(name, cn_type, data_type, offset, bits, flags) in channels.iter().rev() {
        let name = add(raw_block(b"##TX", &[], format!("{name}\0").as_bytes()));
        let sync = u8::from(cn_type == 2 || cn_type == 3);
        let data = cn_data(cn_type, sync, data_type, offset, bits, flags, 0);
        next = add(raw_block(b"##CN", &[next, 0, name, 0, 0, 0, 0, 0], &data));
    }
    let mut cg = vec![0; 32];
    cg[8..16].copy_from_slice(&cycles.to_le_bytes());
    cg[24..28].copy_from_slice(&data_bytes.to_le_bytes());
    cg[28..32].copy_from_slice(&inval_bytes.to_le_bytes());
    let group = add(raw_block(b"##CG", &[0, next, 0, 0, 0, 0], &cg));
    let data = data.map_or(0, |data| add(raw_block(b"##DT", &[], data)));
    let data_group = add(raw_block(b"##DG", &[0, group, data, 0], &[0; 8]));
    put_u64(&mut b, header as usize + 24, data_group);
    b
}

fn reads(mdf: &Mdf, name: &str) -> (Vec<f64>, Vec<Option<DecodedValue>>) {
    let signal = mdf.read(name, None).unwrap();
    (signal.timestamps, signal.values)
}

/// Every reader gives the same for `bytes`, and the cut, merged and converted
/// files (converted twice, too) hold the same values.
fn check(name: &str, bytes: &[u8], channels: &[Channel]) {
    let mdf = Mdf::from_bytes(bytes.to_vec()).unwrap();
    let built = MdfIndex::from_bytes(bytes.to_vec()).unwrap();
    let ranged = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.to_vec()), bytes.len() as u64).unwrap();
    let saved = MdfIndex::from_json(&built.to_json().unwrap()).unwrap();
    let options = [
        ReadOptions::new(),
        ReadOptions::new().raw(true),
        ReadOptions::new().records(1, 2),
        ReadOptions::new().records(1, 99),
        ReadOptions::new().time(Some(1.0), Some(3.0)),
    ];
    for index in [&built, &ranged, &saved] {
        let mut index = index.open(SliceRangeReader::new(bytes.to_vec()));
        for &(channel, ..) in channels {
            for options in &options {
                let what = format!("{name}: {channel} {options:?}");
                match (mdf.read(channel, options), index.read(channel, options)) {
                    (Ok(a), Ok(b)) => {
                        assert_eq!(a.values, b.values, "{what}");
                        assert_eq!(a.timestamps, b.timestamps, "{what}");
                        let numbers = index.values(channel, options).unwrap();
                        assert_eq!(numbers.len(), a.values.len(), "{what}");
                    }
                    (a, b) => assert_eq!(a.unwrap_err().to_string(), b.unwrap_err().to_string(), "{what}"),
                }
            }
            assert_eq!(
                mdf.time_range(channel, None).map_err(|e| e.to_string()),
                index.time_range(channel, None).map_err(|e| e.to_string()),
            );
        }
    }

    let paths = ["in", "cut", "merged", "column", "column2"].map(|step| tmp(&format!("zero_{name}_{step}.mf4")));
    let [input, cut, merged, column, column2] = &paths;
    std::fs::write(input, bytes).unwrap();
    mf4_rs::cut_mdf_by_time(input, cut, -1.0, 100.0).unwrap();
    mf4_rs::merge_files(merged, input, input).unwrap();
    for (from, to) in [(input, column), (column, column2)] {
        let report = mf4_rs::to_column_oriented(from, to, &ColumnOptions::default()).unwrap();
        assert_eq!(report.skipped_channels, Vec::<String>::new(), "{name}");
    }
    for &(channel, ..) in channels {
        let (times, values) = reads(&mdf, channel);
        assert_eq!(values.len() as u64, RECORDS, "{name}: {channel}");
        for path in [cut, column, column2] {
            let found = reads(&Mdf::from_file(path).unwrap(), channel);
            assert_eq!(found, (times.clone(), values.clone()), "{path}: {channel}");
        }
        let twice = reads(&Mdf::from_file(merged).unwrap(), channel);
        assert_eq!(twice.1.len() as u64, 2 * RECORDS, "{name}: {channel}");
        assert_eq!(twice.1[..RECORDS as usize], values, "{name}: {channel}");
    }
    for path in &paths {
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn a_group_without_record_bytes_has_its_cycle_count() {
    let text = ("Text", 0, 6, 0, 0, 0);
    let number = ("Number", 0, 0, 0, 0, 0);
    let cases: [(&str, &[Channel]); 4] = [
        ("virtual", &[VIRTUAL_TIME, COUNTER]),
        ("mixed", &[VIRTUAL_TIME, text, number, COUNTER]),
        ("no_master", &[text, number]),
        ("counter", &[COUNTER]),
    ];
    for (name, channels) in cases {
        for (suffix, data) in [
            ("no_block", None),
            ("empty", Some(&b""[..])),
            ("junk", Some(&b"junk"[..])),
        ] {
            let bytes = file(channels, data, RECORDS, 0, 0);
            check(&format!("{name}_{suffix}"), &bytes, channels);
        }
    }
    let mdf = Mdf::from_bytes(file(&[VIRTUAL_TIME, text, number], None, RECORDS, 0, 0)).unwrap();
    let empty = Some(DecodedValue::String(String::new()));
    assert_eq!(reads(&mdf, "Text"), (vec![0.0, 1.0, 2.0, 3.0, 4.0], vec![empty; 5]));
    assert_eq!(reads(&mdf, "Number").1, vec![None; 5]);
    let range = TimeRange { start: 0.0, end: 4.0 };
    assert_eq!(mdf.time_range("Text", None).unwrap(), Some(range));
}

#[test]
fn a_field_without_bytes_keeps_its_values() {
    let channels = [
        ("Time", 2, 4, 0, 64, 0),
        ("Text", 0, 6, 8, 0, 0),
        ("Bytes", 0, 10, 8, 0, 0),
        ("Number", 0, 0, 8, 0, 0),
        // Invalid in every other record.
        ("Flagged", 0, 6, 8, 0, 2),
    ];
    let records: Vec<u8> = (0..RECORDS)
        .flat_map(|i| [&(i as f64).to_le_bytes()[..], &[(i % 2) as u8]].concat())
        .collect();
    let bytes = file(&channels, Some(&records), RECORDS, 8, 1);
    check("field", &bytes, &channels);
    let flagged = reads(&Mdf::from_bytes(bytes).unwrap(), "Flagged").1;
    assert_eq!(flagged.iter().filter(|v| v.is_none()).count(), 2);
}

/// Nothing in the file confirms the count, so it must not decide how much is
/// read or written.
#[test]
fn a_forged_cycle_count_is_refused() {
    let bytes = file(&[("Text", 0, 6, 0, 0, 0)], None, u64::MAX, 0, 0);
    let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
    let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
    let mut index = index.open(SliceRangeReader::new(bytes.clone()));
    assert!(mdf.read("Text", None).is_err());
    assert!(index.read("Text", None).is_err());
    let window = ReadOptions::new().records(u64::MAX - 2, 2);
    assert_eq!(mdf.read("Text", &window).unwrap().values.len(), 2);
    assert_eq!(index.read("Text", &window).unwrap().values.len(), 2);

    let (input, output) = (tmp("zero_forged.mf4"), tmp("zero_forged_out.mf4"));
    std::fs::write(&input, bytes).unwrap();
    let error = mf4_rs::to_column_oriented(&input, &output, &ColumnOptions::default()).unwrap_err();
    assert!(matches!(error, MdfError::InvalidArgument(_)), "{error}");
    assert!(!std::path::Path::new(&output).exists());
    // Cut writes nothing per record here, so it keeps the claim as it is.
    mf4_rs::cut_mdf_by_time(&input, &output, 0.0, 1.0).unwrap();
    let cut = Mdf::from_file(&output).unwrap();
    assert!(std::fs::metadata(&output).unwrap().len() < 10_000);
    assert_eq!(cut.read("Text", &window).unwrap().values.len(), 2);
    let _ = (std::fs::remove_file(&output), std::fs::remove_file(&input));
}

/// Groups that share a virtual master may hold different numbers of records:
/// the first one must not limit the times of the others.
#[test]
fn a_shared_virtual_master_serves_its_longest_group() {
    let mut b = vec![0u8; 64];
    b[..8].copy_from_slice(b"MDF     ");
    b[8..16].copy_from_slice(b"4.20    ");
    b[28..30].copy_from_slice(&420u16.to_le_bytes());
    let mut add = |block: Vec<u8>| {
        let at = b.len() as u64;
        b.extend_from_slice(&block);
        at
    };
    let header = add(raw_block(b"##HD", &[0; 6], &[0; 32]));
    let mut group = |name: &str, channel: Vec<u8>, bytes: u32, records: u64, master: u64, next: u64| {
        let name = add(raw_block(b"##TX", &[], format!("{name}\0").as_bytes()));
        let cn = add(raw_block(b"##CN", &[0, 0, name, 0, 0, 0, 0, 0], &channel));
        let mut data = vec![0; 32];
        data[8..16].copy_from_slice(&records.to_le_bytes());
        data[16] = if master != 0 { 8 } else { 0 }; // remote master
        data[24..28].copy_from_slice(&bytes.to_le_bytes());
        let links = [0, cn, 0, 0, 0, 0, master];
        let cg = add(raw_block(b"##CG", &links[..if master != 0 { 7 } else { 6 }], &data));
        let values: Vec<u8> = (0..records * bytes as u64).map(|i| i as u8).collect();
        let dt = if bytes > 0 {
            add(raw_block(b"##DT", &[], &values))
        } else {
            0
        };
        (cg, add(raw_block(b"##DG", &[next, cg, dt, 0], &[0; 8])))
    };
    let (master, dg) = group("t", cn_data(3, 1, 0, 0, 0, 0, 0), 0, 10, 0, 0);
    let (_, dg) = group("long", cn_data(0, 0, 0, 0, 8, 0, 0), 1, 10, master, dg);
    let (_, dg) = group("short", cn_data(0, 0, 0, 0, 8, 0, 0), 1, 6, master, dg);
    put_u64(&mut b, header as usize + 24, dg);

    let mdf = Mdf::from_bytes(b.clone()).unwrap();
    let index = MdfIndex::from_bytes(b.clone()).unwrap();
    let mut index = index.open(SliceRangeReader::new(b));
    for options in [ReadOptions::new(), ReadOptions::new().time(Some(5.0), Some(9.0))] {
        let expected = if options.start_time.is_some() { 5 } else { 10 };
        for signal in [
            mdf.read("long", &options).unwrap(),
            index.read("long", &options).unwrap(),
        ] {
            assert_eq!((signal.values.len(), signal.timestamps.len()), (expected, expected));
        }
    }
}

/// An index serves what is left of a file that was cut off in its data.
#[test]
fn an_index_reads_the_intact_part_of_a_truncated_file() {
    let records: Vec<u8> = (0..100u64).flat_map(|i| (i as f64).to_le_bytes()).collect();
    let bytes = file(&[("Time", 2, 4, 0, 64, 0)], Some(&records), 100, 8, 0);
    let data = bytes.windows(4).position(|w| w == b"##DT").unwrap();
    // The data block is the last but one: end the file inside it, and put the
    // rest, which the header refers to, before it.
    let mut moved = bytes[..data].to_vec();
    let dg = &bytes[data + 24 + records.len()..];
    let new_dt = (data + dg.len()) as u64;
    moved.extend_from_slice(dg);
    put_u64(&mut moved, 64 + 24, data as u64);
    put_u64(&mut moved, data + 24 + 16, new_dt);
    moved.extend_from_slice(&bytes[data..data + 24 + 400]);

    let built = MdfIndex::from_bytes(moved.clone()).unwrap();
    let saved = MdfIndex::from_json(&built.to_json().unwrap()).unwrap();
    for index in [built, saved] {
        let mut index = index.open(SliceRangeReader::new(moved.clone()));
        let window = ReadOptions::new().records(10, 5);
        assert_eq!(index.values("Time", &window).unwrap(), [10.0, 11.0, 12.0, 13.0, 14.0]);
        assert!(index.values("Time", None).is_err());
    }
    // Neither does a virtual channel trust a length past the end.
    let counter = file(&[COUNTER, ("V", 0, 0, 0, 8, 0)], Some(&[1, 2, 3]), 3, 1, 0);
    let at = counter.windows(4).position(|w| w == b"##DT").unwrap();
    let mut forged = counter;
    put_u64(&mut forged, at + 8, 1 << 50);
    let index = MdfIndex::from_bytes(forged.clone()).unwrap();
    let mut index = index.open(SliceRangeReader::new(forged));
    assert!(index.values("Counter", None).is_err());
    assert_eq!(
        index.values("V", &ReadOptions::new().records(0, 3)).unwrap(),
        [1.0, 2.0, 3.0]
    );
    // An impossible length is refused.
    put_u64(&mut moved, new_dt as usize + 8, u64::MAX - 7);
    assert!(MdfIndex::from_bytes(moved).is_err());
}
