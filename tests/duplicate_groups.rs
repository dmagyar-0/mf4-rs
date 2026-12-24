//! Groups that share a name (or have none) and repeat channel names: a group
//! name cannot tell them apart, so the contract also accepts a group's
//! position in `groups()` (`GroupRef::Index`). Every reader must reach every
//! group's samples that way, and agree.

use mf4_rs::index::SliceRangeReader;
use mf4_rs::{
    ColumnOptions, DecodedValue, GroupRef, Mdf, MdfError, MdfIndex, MdfWriter, ReadOptions, to_column_oriented,
};

/// Four groups — two named "CAN", two unnamed — each with `t` (master) and
/// `Speed`; group `g` holds `Speed` = `100 * g + record`.
fn build(path: &std::path::Path) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path.to_str().unwrap())?;
    w.init_mdf_file()?;
    let mut groups = Vec::new();
    for name in [Some("CAN"), Some("CAN"), None, None] {
        let g = w.add_channel_group(name)?;
        w.add_time_channel(&g, "t")?;
        w.add_float_channel(&g, "Speed")?;
        groups.push(g);
    }
    for (i, g) in groups.iter().enumerate() {
        w.start_data_block(g)?;
        for r in 0..3 {
            w.write_record(
                g,
                &[DecodedValue::Float(r as f64), DecodedValue::Float((100 * i + r) as f64)],
            )?;
        }
        w.finish_data_block(g)?;
    }
    w.finalize()
}

/// A signal's comparable parts.
fn parts(s: &mf4_rs::Signal) -> (String, Vec<f64>, Vec<f64>) {
    (s.name.clone(), s.timestamps.clone(), s.values_f64())
}

fn speed(g: usize) -> Vec<f64> {
    (0..3).map(|r| (100 * g + r) as f64).collect()
}

#[test]
fn a_position_reaches_every_group() -> Result<(), MdfError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dup.mf4");
    build(&path)?;
    let p = path.to_str().unwrap();

    let mdf = Mdf::from_file(p)?;
    let index = MdfIndex::from_file(p)?;
    let reloaded = {
        let mut i = MdfIndex::from_json(&index.to_json()?)?;
        i.set_source(p);
        i
    };

    // By name, only the first group named "CAN" (and nothing of the unnamed
    // groups) is reachable; that does not change.
    assert_eq!(mdf.values("Speed", &ReadOptions::new().group("CAN"))?, speed(0));
    assert_eq!(index.values("Speed", &ReadOptions::new().group("CAN"))?, speed(0));

    for g in 0..4 {
        let options = ReadOptions::new().group(g);
        assert_eq!(mdf.values("Speed", &options)?, speed(g), "Mdf values, group {g}");
        let signal = mdf.read("Speed", &options)?;
        assert_eq!(signal.values_f64(), speed(g));
        assert_eq!(signal.timestamps, vec![0.0, 1.0, 2.0]);
        for (label, idx) in [("index", &index), ("json index", &reloaded)] {
            assert_eq!(idx.values("Speed", &options)?, speed(g), "{label} values, group {g}");
            assert_eq!(
                parts(&idx.read("Speed", &options)?),
                parts(&signal),
                "{label} read, group {g}"
            );
            let many: Vec<_> = idx.read_many(&["Speed", "t"], &options)?.iter().map(parts).collect();
            let want: Vec<_> = mdf.read_many(&["Speed", "t"], &options)?.iter().map(parts).collect();
            assert_eq!(many, want, "{label} read_many, group {g}");
            assert_eq!(idx.time_range("Speed", g)?, mdf.time_range("Speed", g)?);
            assert_eq!(idx.channel("Speed", g)?, mdf.channel("Speed", g)?);
            assert_eq!(idx.conversion("Speed", g)?, mdf.conversion("Speed", g)?);
        }
        // A window in a group picked by position.
        let window = ReadOptions::new().group(g).time(Some(1.0), None);
        assert_eq!(mdf.values("Speed", &window)?, speed(g)[1..]);
        assert_eq!(index.values("Speed", &window)?, speed(g)[1..]);
        // Each position's byte ranges are that group's.
        assert_eq!(index.byte_ranges("Speed", g)?.len(), 1);
        assert_ne!(index.byte_ranges("Speed", g)?, index.byte_ranges("Speed", (g + 1) % 4)?);
    }

    // A range-reader build, and `MdfReader` over the file, by position.
    let bytes = std::fs::read(&path).unwrap();
    let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
    let mut reader = index.open_file(p)?;
    for g in 0..4 {
        let options = ReadOptions::new().group(g);
        let mut bound = remote.open(SliceRangeReader::new(bytes.clone()));
        assert_eq!(
            bound.values("Speed", &options)?,
            speed(g),
            "range-reader index, group {g}"
        );
        assert_eq!(bound.time_range("Speed", g)?, mdf.time_range("Speed", g)?);
        assert_eq!(remote.conversion("Speed", g)?, None);
        assert_eq!(reader.values("Speed", &options)?, speed(g), "MdfReader, group {g}");
        let decoded: Vec<f64> = reader
            .decoded_values("Speed", g)?
            .into_iter()
            .map(|v| match v {
                Some(DecodedValue::Float(f)) => f,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(decoded, speed(g), "MdfReader decoded_values, group {g}");
    }

    // A position past the last group finds nothing.
    assert_eq!(mdf.channel("Speed", 4)?, None);
    assert_eq!(index.channel("Speed", 4)?, None);
    for result in [
        mdf.values("Speed", &ReadOptions::new().group(4)),
        index.values("Speed", &ReadOptions::new().group(4)),
    ] {
        match result {
            Err(MdfError::ChannelNotFound { name, group }) => {
                assert_eq!((name.as_str(), group.as_deref()), ("Speed", Some("#4")));
            }
            other => panic!("expected ChannelNotFound, got {other:?}"),
        }
    }
    // Every `group` form converts.
    assert_eq!(GroupRef::from(None), GroupRef::Any);
    assert_eq!(GroupRef::from(Some("CAN")), GroupRef::Name("CAN".into()));
    assert_eq!(GroupRef::from(&"CAN".to_string()), GroupRef::Name("CAN".into()));
    assert_eq!(GroupRef::from(2usize), GroupRef::Index(2));
    assert_eq!(
        GroupRef::from(std::borrow::Cow::Borrowed("CAN")),
        GroupRef::Name("CAN".into())
    );
    assert_eq!(GroupRef::from(Box::<str>::from("CAN")), GroupRef::Name("CAN".into()));
    Ok(())
}

#[test]
fn a_position_finds_the_shared_time_channel_of_a_column_group() -> Result<(), MdfError> {
    let dir = tempfile::tempdir().unwrap();
    let (source, column) = (dir.path().join("dup.mf4"), dir.path().join("col.mf4"));
    build(&source)?;
    to_column_oriented(&source, &column, &ColumnOptions::default())?;
    let p = column.to_str().unwrap();
    let mdf = Mdf::from_file(p)?;
    let index = MdfIndex::from_file(p)?;
    let groups = mdf.groups()?;
    assert_eq!(groups, index.groups()?);

    // Every signal group of the column file holds one `Speed`; by position
    // each is read with the time axis of the time group it references, and
    // the shared time channel is found through the signal group.
    let mut found = Vec::new();
    for (g, info) in groups.iter().enumerate() {
        if !info.channel_names.iter().any(|n| n == "Speed") {
            continue;
        }
        let options = ReadOptions::new().group(g);
        let signal = mdf.read("Speed", &options)?;
        assert_eq!(signal.timestamps, vec![0.0, 1.0, 2.0]);
        assert_eq!(parts(&index.read("Speed", &options)?), parts(&signal));
        assert_eq!(parts(&mdf.read("t", &options)?), parts(&index.read("t", &options)?));
        assert_eq!(mdf.read("t", &options)?.values_f64(), vec![0.0, 1.0, 2.0]);
        // The remote master's time range and a batch through the shared axis.
        assert_eq!(mdf.time_range("Speed", g)?, index.time_range("Speed", g)?);
        assert_eq!(mdf.time_range("Speed", g)?.map(|r| (r.start, r.end)), Some((0.0, 2.0)));
        let many: Vec<_> = index.read_many(&["t", "Speed"], &options)?.iter().map(parts).collect();
        let want: Vec<_> = mdf.read_many(&["t", "Speed"], &options)?.iter().map(parts).collect();
        assert_eq!(many, want);
        assert_eq!(many[1].2, speed(found.len()));
        found.push(signal.values_f64());
    }
    assert_eq!(found, (0..4).map(speed).collect::<Vec<_>>());
    Ok(())
}
