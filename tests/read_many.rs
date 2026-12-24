//! `read_many` splits large reads over several threads, and an index keeps
//! its file mapped between reads. Neither may change a result.

use mf4_rs::writer::ColumnData;
use mf4_rs::{Mdf, MdfError, MdfIndex, MdfWriter, ReadOptions};
use std::path::Path;

const RECORDS: usize = 150_000;

/// Two groups of a time and five number channels, `scale` in the values.
fn write(path: &Path, records: usize, scale: f64) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path.to_str().unwrap())?;
    w.init_mdf_file()?;
    for g in 0..2 {
        let group = w.add_channel_group(Some(&format!("G{g}")))?;
        w.add_time_channel(&group, "Time")?;
        for c in 0..5 {
            w.add_float_channel(&group, &format!("G{g}C{c}"))?;
        }
        w.start_data_block(&group)?;
        let time: Vec<f64> = (0..records).map(|i| i as f64 * 0.001 * (g + 1) as f64).collect();
        let columns: Vec<Vec<f64>> = (0..5)
            .map(|c| (0..records).map(|i| (i * (c + 2) + g) as f64 * scale).collect())
            .collect();
        let mut data = vec![ColumnData::F64(&time)];
        data.extend(columns.iter().map(|c| ColumnData::F64(c)));
        w.write_columns(&group, &data)?;
        w.finish_data_block(&group)?;
    }
    w.finalize()
}

fn names() -> Vec<String> {
    (0..5)
        .flat_map(|c| (0..2).rev().map(move |g| format!("G{g}C{c}")))
        .chain(["Time".to_string()])
        .collect()
}

#[test]
fn large_reads_give_the_same_signals_as_a_loop_of_read() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("many.mf4");
    write(&path, RECORDS, 0.5)?;
    let mdf = Mdf::from_file(path.to_str().unwrap())?;
    let index = MdfIndex::from_file(path.to_str().unwrap())?;
    let names = names();
    for options in [
        ReadOptions::new(),
        ReadOptions::new().raw(true),
        ReadOptions::new().time(Some(1.5), Some(140.0)),
        ReadOptions::new().time(Some(1.5), Some(1.6)),
        ReadOptions::new().records(77, 120_000),
    ] {
        let one_by_one: Vec<_> = names
            .iter()
            .map(|n| mdf.read(n, &options))
            .collect::<Result<_, MdfError>>()?;
        for (what, many) in [
            ("Mdf", mdf.read_many(&names, &options)?),
            ("MdfIndex", index.read_many(&names, &options)?),
        ] {
            assert_eq!(many.len(), one_by_one.len());
            for (a, b) in many.iter().zip(&one_by_one) {
                assert_eq!(a.name, b.name, "{what}");
                assert!(a.timestamps == b.timestamps, "{what} {} {options:?}", a.name);
                assert!(a.values == b.values, "{what} {} {options:?}", a.name);
            }
        }
    }
    // A window none of the channels has.
    let beyond = ReadOptions::new().records(0, RECORDS as u64 + 1);
    let one = mdf.read(&names[0], &beyond).unwrap_err().to_string();
    assert_eq!(mdf.read_many(&names, &beyond).unwrap_err().to_string(), one);
    assert!(index.read_many(&names, &beyond).is_err());
    Ok(())
}

#[test]
fn an_index_notices_that_its_file_was_replaced() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("kept.mf4");
    write(&path, 1000, 1.0)?;
    let index = MdfIndex::from_file(path.to_str().unwrap())?;
    assert_eq!(index.values("G0C0", None)?[10], 20.0);
    let copy = index.clone();

    // A file of the same size, renamed over the old one.
    let other = dir.path().join("other.mf4");
    write(&other, 1000, 3.0)?;
    std::fs::rename(&other, &path)?;
    assert_eq!(index.values("G0C0", None)?[10], 60.0);
    assert_eq!(copy.values("G0C0", None)?[10], 60.0);

    // One of another size is refused, as is a missing one.
    write(&other, 999, 3.0)?;
    std::fs::rename(&other, &path)?;
    assert!(index.values("G0C0", None).is_err());
    std::fs::remove_file(&path)?;
    let error = index.values("G0C0", None).unwrap_err().to_string();
    assert!(error.contains("cannot open source"), "{error}");

    // It reads again once the file is back.
    write(&path, 1000, 5.0)?;
    assert_eq!(index.values("G0C0", None)?[10], 100.0);
    Ok(())
}
