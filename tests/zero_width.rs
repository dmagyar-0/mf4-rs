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
