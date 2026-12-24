//! Write speed: `cargo bench --bench write`.

use mf4_rs::blocks::common::DataType;
use mf4_rs::error::MdfError;
use mf4_rs::parsing::decoder::DecodedValue;
use mf4_rs::writer::{ColumnData, MdfWriter};

fn temp_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("mf4rs_wbench_{}.mf4", name))
}

fn cleanup(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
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

fn setup_u64_writer(path: &std::path::Path) -> Result<(MdfWriter, String), MdfError> {
    let mut w = MdfWriter::new(path.to_str().unwrap())?;
    w.init_mdf_file()?;
    let cg = w.add_channel_group_with(None, |_| {})?;
    let t = w.add_channel_with(&cg, None, |ch| {
        ch.data_type = DataType::UnsignedIntegerLE;
        ch.name = Some("Time".into());
        ch.bit_count = 64;
    })?;
    w.set_time_channel(&t)?;
    let a = w.add_channel_with(&cg, Some(&t), |ch| {
        ch.data_type = DataType::UnsignedIntegerLE;
        ch.name = Some("A".into());
        ch.bit_count = 64;
    })?;
    let b = w.add_channel_with(&cg, Some(&a), |ch| {
        ch.data_type = DataType::UnsignedIntegerLE;
        ch.name = Some("B".into());
        ch.bit_count = 64;
    })?;
    w.add_channel_with(&cg, Some(&b), |ch| {
        ch.data_type = DataType::UnsignedIntegerLE;
        ch.name = Some("C".into());
        ch.bit_count = 64;
    })?;
    w.start_data_block_for_cg(&cg, 0)?;
    Ok((w, cg))
}

fn bench_write_record_f64_100k() -> Result<(), MdfError> {
    let n = 100_000usize;
    let iterations = 5;
    let mut times = Vec::new();

    for _ in 0..iterations {
        let path = temp_path("wr_f64_100k");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;

        let start = std::time::Instant::now();
        for i in 0..n {
            let v = i as f64 * 0.001;
            w.write_record(
                &cg,
                &[
                    DecodedValue::Float(v),
                    DecodedValue::Float(v * 2.0),
                    DecodedValue::Float(v * 3.0),
                    DecodedValue::Float(v * 4.0),
                ],
            )?;
        }
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32; // 4 channels * 8 bytes each
    eprintln!(
        "bench_write_record_f64_100k: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_record_f64_1m() -> Result<(), MdfError> {
    let n = 1_000_000usize;
    let iterations = 3;
    let mut times = Vec::new();

    for _ in 0..iterations {
        let path = temp_path("wr_f64_1m");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;

        let start = std::time::Instant::now();
        for i in 0..n {
            let v = i as f64 * 0.001;
            w.write_record(
                &cg,
                &[
                    DecodedValue::Float(v),
                    DecodedValue::Float(v * 2.0),
                    DecodedValue::Float(v * 3.0),
                    DecodedValue::Float(v * 4.0),
                ],
            )?;
        }
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_record_f64_1m: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_records_batch_f64_100k() -> Result<(), MdfError> {
    let n = 100_000usize;
    let iterations = 5;
    let mut times = Vec::new();

    // Pre-build records
    let records: Vec<Vec<DecodedValue>> = (0..n)
        .map(|i| {
            let v = i as f64 * 0.001;
            vec![
                DecodedValue::Float(v),
                DecodedValue::Float(v * 2.0),
                DecodedValue::Float(v * 3.0),
                DecodedValue::Float(v * 4.0),
            ]
        })
        .collect();
    let record_refs: Vec<&[DecodedValue]> = records.iter().map(|r| r.as_slice()).collect();

    for _ in 0..iterations {
        let path = temp_path("wr_batch_f64_100k");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;

        let start = std::time::Instant::now();
        w.write_records(&cg, record_refs.iter().copied())?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_records_batch_f64_100k: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_records_batch_f64_1m() -> Result<(), MdfError> {
    let n = 1_000_000usize;
    let iterations = 3;
    let mut times = Vec::new();

    let records: Vec<Vec<DecodedValue>> = (0..n)
        .map(|i| {
            let v = i as f64 * 0.001;
            vec![
                DecodedValue::Float(v),
                DecodedValue::Float(v * 2.0),
                DecodedValue::Float(v * 3.0),
                DecodedValue::Float(v * 4.0),
            ]
        })
        .collect();
    let record_refs: Vec<&[DecodedValue]> = records.iter().map(|r| r.as_slice()).collect();

    for _ in 0..iterations {
        let path = temp_path("wr_batch_f64_1m");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;

        let start = std::time::Instant::now();
        w.write_records(&cg, record_refs.iter().copied())?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_records_batch_f64_1m: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_records_u64_100k() -> Result<(), MdfError> {
    let n = 100_000usize;
    let iterations = 5;
    let mut times = Vec::new();

    let records: Vec<Vec<u64>> = (0..n)
        .map(|i| vec![i as u64, i as u64 * 2, i as u64 * 3, i as u64 * 4])
        .collect();
    let record_refs: Vec<&[u64]> = records.iter().map(|r| r.as_slice()).collect();

    for _ in 0..iterations {
        let path = temp_path("wr_u64_100k");
        cleanup(&path);
        let (mut w, cg) = setup_u64_writer(&path)?;

        let start = std::time::Instant::now();
        w.write_records_u64(&cg, record_refs.iter().copied())?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_records_u64_100k: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_records_u64_1m() -> Result<(), MdfError> {
    let n = 1_000_000usize;
    let iterations = 3;
    let mut times = Vec::new();

    let records: Vec<Vec<u64>> = (0..n)
        .map(|i| vec![i as u64, i as u64 * 2, i as u64 * 3, i as u64 * 4])
        .collect();
    let record_refs: Vec<&[u64]> = records.iter().map(|r| r.as_slice()).collect();

    for _ in 0..iterations {
        let path = temp_path("wr_u64_1m");
        cleanup(&path);
        let (mut w, cg) = setup_u64_writer(&path)?;

        let start = std::time::Instant::now();
        w.write_records_u64(&cg, record_refs.iter().copied())?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_records_u64_1m: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_records_f64_100k() -> Result<(), MdfError> {
    let n = 100_000usize;
    let iterations = 5;
    let mut times = Vec::new();

    let records: Vec<Vec<f64>> = (0..n)
        .map(|i| {
            let v = i as f64 * 0.001;
            vec![v, v * 2.0, v * 3.0, v * 4.0]
        })
        .collect();
    let record_refs: Vec<&[f64]> = records.iter().map(|r| r.as_slice()).collect();

    for _ in 0..iterations {
        let path = temp_path("wr_f64fast_100k");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;

        let start = std::time::Instant::now();
        w.write_records_f64(&cg, record_refs.iter().copied())?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_records_f64_100k: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_records_f64_1m() -> Result<(), MdfError> {
    let n = 1_000_000usize;
    let iterations = 3;
    let mut times = Vec::new();

    let records: Vec<Vec<f64>> = (0..n)
        .map(|i| {
            let v = i as f64 * 0.001;
            vec![v, v * 2.0, v * 3.0, v * 4.0]
        })
        .collect();
    let record_refs: Vec<&[f64]> = records.iter().map(|r| r.as_slice()).collect();

    for _ in 0..iterations {
        let path = temp_path("wr_f64fast_1m");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;

        let start = std::time::Instant::now();
        w.write_records_f64(&cg, record_refs.iter().copied())?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_records_f64_1m: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_columns_f64_100k() -> Result<(), MdfError> {
    let n = 100_000usize;
    let iterations = 5;
    let mut times = Vec::new();

    let col0: Vec<f64> = (0..n).map(|i| i as f64 * 0.001).collect();
    let col1: Vec<f64> = col0.iter().map(|v| v * 2.0).collect();
    let col2: Vec<f64> = col0.iter().map(|v| v * 3.0).collect();
    let col3: Vec<f64> = col0.iter().map(|v| v * 4.0).collect();

    for _ in 0..iterations {
        let path = temp_path("wr_col_f64_100k");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;

        let start = std::time::Instant::now();
        w.write_columns_f64(&cg, &[&col0, &col1, &col2, &col3])?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_columns_f64_100k: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_columns_f64_1m() -> Result<(), MdfError> {
    let n = 1_000_000usize;
    let iterations = 3;
    let mut times = Vec::new();

    let col0: Vec<f64> = (0..n).map(|i| i as f64 * 0.001).collect();
    let col1: Vec<f64> = col0.iter().map(|v| v * 2.0).collect();
    let col2: Vec<f64> = col0.iter().map(|v| v * 3.0).collect();
    let col3: Vec<f64> = col0.iter().map(|v| v * 4.0).collect();

    for _ in 0..iterations {
        let path = temp_path("wr_col_f64_1m");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;

        let start = std::time::Instant::now();
        w.write_columns_f64(&cg, &[&col0, &col1, &col2, &col3])?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_columns_f64_1m: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

fn bench_write_columns_mixed_1m() -> Result<(), MdfError> {
    let n = 1_000_000usize;
    let iterations = 3;
    let mut times = Vec::new();

    let col_u64: Vec<u64> = (0..n).map(|i| i as u64).collect();
    let col_f64: Vec<f64> = (0..n).map(|i| i as f64 * 0.1).collect();
    let col_i64: Vec<i64> = (0..n).map(|i| -(i as i64)).collect();
    let col_u64_2: Vec<u64> = (0..n).map(|i| i as u64 * 1000).collect();

    // Need a writer with mixed types
    for _ in 0..iterations {
        let path = temp_path("wr_col_mixed_1m");
        cleanup(&path);
        let mut w = MdfWriter::new(path.to_str().unwrap())?;
        w.init_mdf_file()?;
        let cg = w.add_channel_group_with(None, |_| {})?;
        let ch1 = w.add_channel_with(&cg, None, |ch| {
            ch.data_type = DataType::UnsignedIntegerLE;
            ch.name = Some("counter".into());
            ch.bit_count = 64;
        })?;
        let ch2 = w.add_channel_with(&cg, Some(&ch1), |ch| {
            ch.data_type = DataType::FloatLE;
            ch.name = Some("measurement".into());
            ch.bit_count = 64;
        })?;
        let ch3 = w.add_channel_with(&cg, Some(&ch2), |ch| {
            ch.data_type = DataType::SignedIntegerLE;
            ch.name = Some("offset".into());
            ch.bit_count = 64;
        })?;
        w.add_channel_with(&cg, Some(&ch3), |ch| {
            ch.data_type = DataType::UnsignedIntegerLE;
            ch.name = Some("flags".into());
            ch.bit_count = 64;
        })?;
        w.start_data_block_for_cg(&cg, 0)?;

        let start = std::time::Instant::now();
        w.write_columns(
            &cg,
            &[
                ColumnData::U64(&col_u64),
                ColumnData::F64(&col_f64),
                ColumnData::I64(&col_i64),
                ColumnData::U64(&col_u64_2),
            ],
        )?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        let elapsed = start.elapsed();
        times.push(elapsed);
        cleanup(&path);
    }

    times.sort();
    let median = times[iterations / 2];
    let bytes = n * 32;
    eprintln!(
        "bench_write_columns_mixed_1m: median={:.4}s ({:.1}M records/s, {:.0} MB/s)",
        median.as_secs_f64(),
        n as f64 / median.as_secs_f64() / 1_000_000.0,
        bytes as f64 / median.as_secs_f64() / 1_048_576.0,
    );
    Ok(())
}

/// Benchmark: chunked columnar writes vs single-shot,
/// using the same total data (1M records).
fn bench_chunked_vs_single_1m() -> Result<(), MdfError> {
    let n = 1_000_000usize;
    let iterations = 3;

    let col0: Vec<f64> = (0..n).map(|i| i as f64 * 0.001).collect();
    let col1: Vec<f64> = col0.iter().map(|v| v * 2.0).collect();
    let col2: Vec<f64> = col0.iter().map(|v| v * 3.0).collect();
    let col3: Vec<f64> = col0.iter().map(|v| v * 4.0).collect();
    let bytes = n * 32;

    // Single-shot
    let mut times_single = Vec::new();
    for _ in 0..iterations {
        let path = temp_path("bench_single_1m");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;
        let start = std::time::Instant::now();
        w.write_columns_f64(&cg, &[&col0, &col1, &col2, &col3])?;
        w.finish_data_block(&cg)?;
        w.finalize()?;
        times_single.push(start.elapsed());
        cleanup(&path);
    }
    times_single.sort();
    let med_single = times_single[iterations / 2];

    // Chunked: 10K records per call
    let mut times_10k = Vec::new();
    for _ in 0..iterations {
        let path = temp_path("bench_chunk10k_1m");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;
        let start = std::time::Instant::now();
        for s in (0..n).step_by(10_000) {
            let e = (s + 10_000).min(n);
            w.write_columns_f64(&cg, &[&col0[s..e], &col1[s..e], &col2[s..e], &col3[s..e]])?;
        }
        w.finish_data_block(&cg)?;
        w.finalize()?;
        times_10k.push(start.elapsed());
        cleanup(&path);
    }
    times_10k.sort();
    let med_10k = times_10k[iterations / 2];

    // Chunked: 100K records per call
    let mut times_100k = Vec::new();
    for _ in 0..iterations {
        let path = temp_path("bench_chunk100k_1m");
        cleanup(&path);
        let (mut w, cg) = setup_f64_writer(&path)?;
        let start = std::time::Instant::now();
        for s in (0..n).step_by(100_000) {
            let e = (s + 100_000).min(n);
            w.write_columns_f64(&cg, &[&col0[s..e], &col1[s..e], &col2[s..e], &col3[s..e]])?;
        }
        w.finish_data_block(&cg)?;
        w.finalize()?;
        times_100k.push(start.elapsed());
        cleanup(&path);
    }
    times_100k.sort();
    let med_100k = times_100k[iterations / 2];

    eprintln!("bench_chunked_vs_single_1m (4 x f64, 1M records):");
    eprintln!(
        "  single call:      {:.4}s ({:.0} MB/s)",
        med_single.as_secs_f64(),
        bytes as f64 / med_single.as_secs_f64() / 1_048_576.0,
    );
    eprintln!(
        "  10K-row chunks:   {:.4}s ({:.0} MB/s)  overhead: {:.0}%",
        med_10k.as_secs_f64(),
        bytes as f64 / med_10k.as_secs_f64() / 1_048_576.0,
        (med_10k.as_secs_f64() / med_single.as_secs_f64() - 1.0) * 100.0,
    );
    eprintln!(
        "  100K-row chunks:  {:.4}s ({:.0} MB/s)  overhead: {:.0}%",
        med_100k.as_secs_f64(),
        bytes as f64 / med_100k.as_secs_f64() / 1_048_576.0,
        (med_100k.as_secs_f64() / med_single.as_secs_f64() - 1.0) * 100.0,
    );

    Ok(())
}

fn main() -> Result<(), MdfError> {
    bench_write_record_f64_100k()?;
    bench_write_record_f64_1m()?;
    bench_write_records_batch_f64_100k()?;
    bench_write_records_batch_f64_1m()?;
    bench_write_records_u64_100k()?;
    bench_write_records_u64_1m()?;
    bench_write_records_f64_100k()?;
    bench_write_records_f64_1m()?;
    bench_write_columns_f64_100k()?;
    bench_write_columns_f64_1m()?;
    bench_write_columns_mixed_1m()?;
    bench_chunked_vs_single_1m()?;
    Ok(())
}
