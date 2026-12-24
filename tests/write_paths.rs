//! Every way of writing records gives the same file, and every kind of reader
//! reads it.

mod common;

use common::tmp_path;
use mf4_rs::ReadOptions;
use mf4_rs::api::mdf::Mdf;
use mf4_rs::blocks::common::DataType;
use mf4_rs::error::MdfError;
use mf4_rs::index::{FileRangeReader, MdfIndex, MmapRangeReader};
use mf4_rs::writer::MdfWriter;

/// Write a test file with N records of 4 x f64 channels
fn write_f64_file(path: &std::path::Path, n: usize) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path.to_str().unwrap())?;
    w.init_mdf_file()?;
    let cg = w.add_channel_group_with(None, |_| {})?;
    let t = w.add_channel_with(&cg, None, |ch| {
        ch.data_type = DataType::FloatLE;
        ch.name = Some("Time".into());
        ch.bit_count = 64;
    })?;
    w.set_time_channel(&t)?;
    let a = w.add_channel_with(&cg, Some(&t), |ch| {
        ch.data_type = DataType::FloatLE;
        ch.name = Some("A".into());
        ch.bit_count = 64;
    })?;
    let b = w.add_channel_with(&cg, Some(&a), |ch| {
        ch.data_type = DataType::FloatLE;
        ch.name = Some("B".into());
        ch.bit_count = 64;
    })?;
    w.add_channel_with(&cg, Some(&b), |ch| {
        ch.data_type = DataType::FloatLE;
        ch.name = Some("C".into());
        ch.bit_count = 64;
    })?;

    w.start_data_block_for_cg(&cg, 0)?;
    for i in 0..n {
        let v = i as f64 * 0.001;
        w.write_record(
            &cg,
            &[
                mf4_rs::parsing::decoder::DecodedValue::Float(v),
                mf4_rs::parsing::decoder::DecodedValue::Float(v * 2.0),
                mf4_rs::parsing::decoder::DecodedValue::Float(v * 3.0),
                mf4_rs::parsing::decoder::DecodedValue::Float(v * 4.0),
            ],
        )?;
    }
    w.finish_data_block(&cg)?;
    w.finalize()?;
    Ok(())
}

fn setup_f64_writer(path: &std::path::Path) -> Result<(MdfWriter, String), MdfError> {
    let mut w = MdfWriter::new(path.to_str().unwrap())?;
    w.init_mdf_file()?;
    let cg = w.add_channel_group_with(None, |_| {})?;
    let t = w.add_channel_with(&cg, None, |ch| {
        ch.data_type = DataType::FloatLE;
        ch.name = Some("Time".into());
        ch.bit_count = 64;
    })?;
    w.set_time_channel(&t)?;
    let a = w.add_channel_with(&cg, Some(&t), |ch| {
        ch.data_type = DataType::FloatLE;
        ch.name = Some("A".into());
        ch.bit_count = 64;
    })?;
    let b = w.add_channel_with(&cg, Some(&a), |ch| {
        ch.data_type = DataType::FloatLE;
        ch.name = Some("B".into());
        ch.bit_count = 64;
    })?;
    w.add_channel_with(&cg, Some(&b), |ch| {
        ch.data_type = DataType::FloatLE;
        ch.name = Some("C".into());
        ch.bit_count = 64;
    })?;
    w.start_data_block_for_cg(&cg, 0)?;
    Ok((w, cg))
}

#[test]
fn verify_write_columns_f64_correctness() -> Result<(), MdfError> {
    use mf4_rs::api::mdf::Mdf;

    let n = 1000usize;
    let path = tmp_path("verify_col_f64");

    let col0: Vec<f64> = (0..n).map(|i| i as f64 * 0.001).collect();
    let col1: Vec<f64> = col0.iter().map(|v| v * 2.0).collect();
    let col2: Vec<f64> = col0.iter().map(|v| v * 3.0).collect();
    let col3: Vec<f64> = col0.iter().map(|v| v * 4.0).collect();

    {
        let (mut w, cg) = setup_f64_writer(&path)?;
        w.write_columns_f64(&cg, &[&col0, &col1, &col2, &col3])?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
    }

    // Read back and verify
    let mdf = Mdf::from_file(path.to_str().unwrap())?;
    let groups: Vec<_> = mdf.channel_groups().into_iter().collect();
    assert_eq!(groups.len(), 1);
    let channels: Vec<_> = groups[0].channels().into_iter().collect();
    assert_eq!(channels.len(), 4);

    let vals0 = channels[0].values()?;
    let vals1 = channels[1].values()?;
    let vals2 = channels[2].values()?;
    let vals3 = channels[3].values()?;

    assert_eq!(vals0.len(), n);
    assert_eq!(vals1.len(), n);

    for i in 0..n {
        assert!((vals0[i] - col0[i]).abs() < 1e-10, "mismatch at row {} ch0", i);
        assert!((vals1[i] - col1[i]).abs() < 1e-10, "mismatch at row {} ch1", i);
        assert!((vals2[i] - col2[i]).abs() < 1e-10, "mismatch at row {} ch2", i);
        assert!((vals3[i] - col3[i]).abs() < 1e-10, "mismatch at row {} ch3", i);
    }

    Ok(())
}

#[test]
fn verify_write_records_f64_correctness() -> Result<(), MdfError> {
    use mf4_rs::api::mdf::Mdf;

    let n = 1000usize;
    let path = tmp_path("verify_rec_f64");

    let records: Vec<Vec<f64>> = (0..n)
        .map(|i| {
            let v = i as f64 * 0.001;
            vec![v, v * 2.0, v * 3.0, v * 4.0]
        })
        .collect();
    let record_refs: Vec<&[f64]> = records.iter().map(|r| r.as_slice()).collect();

    {
        let (mut w, cg) = setup_f64_writer(&path)?;
        w.write_records_f64(&cg, record_refs.iter().copied())?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
    }

    let mdf = Mdf::from_file(path.to_str().unwrap())?;
    let groups: Vec<_> = mdf.channel_groups().into_iter().collect();
    assert_eq!(groups.len(), 1);
    let channels: Vec<_> = groups[0].channels().into_iter().collect();
    assert_eq!(channels.len(), 4);

    let vals = channels[0].values()?;
    assert_eq!(vals.len(), n);
    for (i, value) in vals.iter().enumerate() {
        let expected = i as f64 * 0.001;
        assert!((value - expected).abs() < 1e-10, "mismatch at row {}", i);
    }

    Ok(())
}

/// Verify that calling write_columns_f64 multiple times produces
/// the same data as a single call with the full dataset.
#[test]
fn chunked_write_matches_single_write() -> Result<(), MdfError> {
    let n = 10_000usize;

    // Generate full dataset
    let col0: Vec<f64> = (0..n).map(|i| i as f64 * 0.001).collect();
    let col1: Vec<f64> = col0.iter().map(|v| v * 2.0).collect();
    let col2: Vec<f64> = col0.iter().map(|v| v * 3.0).collect();
    let col3: Vec<f64> = col0.iter().map(|v| v * 4.0).collect();

    // Write in one shot
    let path_single = tmp_path("single");
    {
        let (mut w, cg) = setup_f64_writer(&path_single)?;
        w.write_columns_f64(&cg, &[&col0, &col1, &col2, &col3])?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
    }

    // Write in chunks of 1000
    let path_chunked = tmp_path("chunked");
    {
        let (mut w, cg) = setup_f64_writer(&path_chunked)?;
        let chunk_size = 1000;
        for start in (0..n).step_by(chunk_size) {
            let end = (start + chunk_size).min(n);
            w.write_columns_f64(
                &cg,
                &[
                    &col0[start..end],
                    &col1[start..end],
                    &col2[start..end],
                    &col3[start..end],
                ],
            )?;
        }
        w.finish_data_block(&cg)?;
        w.finalize()?;
    }

    // Read both and compare
    let mdf_single = Mdf::from_file(path_single.to_str().unwrap())?;
    let mdf_chunked = Mdf::from_file(path_chunked.to_str().unwrap())?;

    let groups_s: Vec<_> = mdf_single.channel_groups();
    let groups_c: Vec<_> = mdf_chunked.channel_groups();

    for (gs, gc) in groups_s.iter().zip(groups_c.iter()) {
        let chs: Vec<_> = gs.channels();
        let chc: Vec<_> = gc.channels();
        assert_eq!(chs.len(), chc.len());
        for (cs, cc) in chs.iter().zip(chc.iter()) {
            let vs = cs.values()?;
            let vc = cc.values()?;
            assert_eq!(
                vs.len(),
                vc.len(),
                "length mismatch for channel {}",
                cs.name().unwrap_or(None).unwrap_or_default()
            );
            for i in 0..vs.len() {
                assert!(
                    (vs[i] - vc[i]).abs() < 1e-15,
                    "value mismatch at row {} for channel {}: {} vs {}",
                    i,
                    cs.name().unwrap_or(None).unwrap_or_default(),
                    vs[i],
                    vc[i]
                );
            }
        }
    }

    Ok(())
}

/// Verify chunked writes work correctly across DT block boundaries.
/// With 4 x f64 = 32 bytes/record and MAX_DT_BLOCK_SIZE = 4MB,
/// one DT block holds (4*1024*1024 - 24) / 32 = 131071 records.
/// Writing 300K records in 10K chunks should trigger multiple DT splits.
#[test]
fn chunked_write_across_dt_boundaries() -> Result<(), MdfError> {
    let n = 300_000usize;
    let chunk_size = 10_000;

    let col0: Vec<f64> = (0..n).map(|i| i as f64 * 0.001).collect();
    let col1: Vec<f64> = col0.iter().map(|v| v * 2.0).collect();
    let col2: Vec<f64> = col0.iter().map(|v| v * 3.0).collect();
    let col3: Vec<f64> = col0.iter().map(|v| v * 4.0).collect();

    let path = tmp_path("chunked_dt");
    {
        let (mut w, cg) = setup_f64_writer(&path)?;
        for start in (0..n).step_by(chunk_size) {
            let end = (start + chunk_size).min(n);
            w.write_columns_f64(
                &cg,
                &[
                    &col0[start..end],
                    &col1[start..end],
                    &col2[start..end],
                    &col3[start..end],
                ],
            )?;
        }
        w.finish_data_block(&cg)?;
        w.finalize()?;
    }

    // Read back and verify
    let mdf = Mdf::from_file(path.to_str().unwrap())?;
    let groups: Vec<_> = mdf.channel_groups();
    assert_eq!(groups.len(), 1);
    let channels: Vec<_> = groups[0].channels();
    assert_eq!(channels.len(), 4);

    let vals0 = channels[0].values()?;
    assert_eq!(vals0.len(), n);
    // Check first, last, and boundary values
    assert!((vals0[0] - 0.0).abs() < 1e-15);
    assert!((vals0[n - 1] - (n - 1) as f64 * 0.001).abs() < 1e-10);
    // Check around DT boundary (~131071)
    assert!((vals0[131070] - 131070.0 * 0.001).abs() < 1e-10);
    assert!((vals0[131071] - 131071.0 * 0.001).abs() < 1e-10);

    Ok(())
}

/// Verify correctness: all public read paths produce identical results.
#[test]
fn index_read_paths_consistency() -> Result<(), MdfError> {
    use mf4_rs::parsing::decoder::DecodedValue;

    let path = tmp_path("idx_consistency");
    let n = 1000usize;
    write_f64_file(&path, n)?;

    let index = MdfIndex::from_file(path.to_str().unwrap())?;
    let p = path.to_str().unwrap();

    let mut file_data = index.open(FileRangeReader::new(p)?);
    let mut mmap_data = index.open(MmapRangeReader::new(p)?);
    let mut file_f64 = index.open(FileRangeReader::new(p)?);
    let mut mmap_f64 = index.open(MmapRangeReader::new(p)?);

    for ch in ["Time", "A", "B", "C"] {
        let vals_file = file_data.decoded_values(ch, None)?;
        let vals_mmap = mmap_data.decoded_values(ch, None)?;
        let f64_file = file_f64.values(ch, None)?;
        let f64_mmap = mmap_f64.values(ch, None)?;

        assert_eq!(vals_file.len(), n);
        assert_eq!(vals_mmap.len(), n);
        assert_eq!(f64_file.len(), n);
        assert_eq!(f64_mmap.len(), n);

        for i in 0..n {
            assert_eq!(vals_file[i], vals_mmap[i], "mmap mismatch at ch={} i={}", ch, i);
            assert!(
                (f64_file[i] - f64_mmap[i]).abs() < 1e-15,
                "f64 mismatch at ch={} i={}: {} vs {}",
                ch,
                i,
                f64_file[i],
                f64_mmap[i]
            );
            if let Some(DecodedValue::Float(expected)) = &vals_file[i] {
                assert!(
                    (f64_file[i] - expected).abs() < 1e-15,
                    "f64 vs decoded mismatch at ch={} i={}: {} vs {}",
                    ch,
                    i,
                    f64_file[i],
                    expected
                );
            }
        }
    }

    Ok(())
}

/// Records of several groups may be written in any order, in every way there
/// is: a group continues in a new block after another one wrote.
#[test]
fn groups_can_be_written_alternately() -> Result<(), MdfError> {
    use mf4_rs::parsing::decoder::DecodedValue;
    use mf4_rs::writer::ColumnData;
    let path = tmp_path("open_blocks.mf4");
    let mut w = MdfWriter::new(path.to_str().unwrap())?;
    w.init_mdf_file()?;
    let mut groups = Vec::new();
    for name in ["A", "B", "C"] {
        let g = w.add_channel_group(Some(name))?;
        w.add_time_channel(&g, "t")?;
        w.add_float_channel(&g, "v")?;
        groups.push(g);
    }
    groups.iter().try_for_each(|g| w.start_data_block(g))?;
    let mut expected = vec![Vec::new(); groups.len()];
    let mut x = 0.0;
    for round in 0..60usize {
        let i = [0, 1, 0, 0, 2, 1][round % 6];
        let (g, count) = (&groups[i], round % 4);
        let rows: Vec<f64> = (0..count).map(|k| x + k as f64).collect();
        x += count as f64;
        let records: Vec<Vec<f64>> = rows.iter().map(|t| vec![*t, 2.0 * t]).collect();
        let v: Vec<f64> = rows.iter().map(|t| 2.0 * t).collect();
        match round % 5 {
            0 => w.write_records_f64(g, records.iter().map(Vec::as_slice))?,
            1 => w.write_columns(g, &[ColumnData::F64(&rows), ColumnData::F64(&v)])?,
            2 => {
                for r in &records {
                    w.write_raw_record(g, &[r[0].to_le_bytes(), r[1].to_le_bytes()].concat())?;
                }
            }
            _ => {
                for r in &records {
                    w.write_record(g, &[DecodedValue::Float(r[0]), DecodedValue::Float(r[1])])?;
                }
            }
        }
        expected[i].extend(rows);
    }
    groups.iter().try_for_each(|g| w.finish_data_block(g))?;
    w.finalize()?;
    let mdf = Mdf::from_file(path.to_str().unwrap())?;
    let index = MdfIndex::from_file(path.to_str().unwrap())?;
    for (name, t) in ["A", "B", "C"].into_iter().zip(&expected) {
        let v: Vec<f64> = t.iter().map(|t| 2.0 * t).collect();
        let options = ReadOptions::new().group(name);
        assert_eq!(&mdf.values("t", &options)?, t);
        assert_eq!(mdf.values("v", &options)?, v);
        assert_eq!(index.values("v", &options)?, v);
        let part = ReadOptions::new().group(name).records(3, 7);
        assert_eq!(index.values("v", &part)?, v[3..10]);
    }
    Ok(())
}

/// A group whose recording was never started has no values, for `MdfIndex` too.
#[test]
fn a_group_without_records_reads_as_empty() -> Result<(), MdfError> {
    use mf4_rs::index::SliceRangeReader;
    let path = tmp_path("never_started.mf4");
    let mut w = MdfWriter::new(path.to_str().unwrap())?;
    w.init_mdf_file()?;
    let g = w.add_channel_group(Some("G"))?;
    w.add_time_channel(&g, "t")?;
    w.add_string_channel(&g, "s")?;
    w.add_float_channel(&g, "v")?;
    w.finalize()?;
    let bytes = std::fs::read(&path)?;
    let mdf = Mdf::from_bytes(bytes.clone())?;
    let ranged = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
    let options = [ReadOptions::new(), ReadOptions::new().time(Some(0.0), None)];
    for index in [MdfIndex::from_bytes(bytes.clone())?, ranged] {
        let mut file = index.open(SliceRangeReader::new(bytes.clone()));
        for name in ["t", "s", "v"] {
            for options in &options {
                assert!(mdf.read(name, options)?.values.is_empty());
                assert!(file.read(name, options)?.values.is_empty());
                assert!(file.values(name, options)?.is_empty());
            }
        }
    }
    Ok(())
}
