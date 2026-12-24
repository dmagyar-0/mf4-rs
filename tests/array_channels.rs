//! `##CA` array channels (CN template storage): every array is read as one
//! scalar channel per element, named `Name[i]` / `Name[i][j]` (asammdf's
//! naming).
//!
//! The hand-built file holds one group `G` with
//! * `Time` — f64 master at byte 0,
//! * `Vec`  — f64 `[3]` at byte 8, packed, with one invalidation bit per
//!   element (bits 0, 1, 2) and an axis conversion,
//! * `Mat`  — i16 `[2][3]` at byte 32, packed row-major, linear conversion
//!   `phys = 1 + 2·raw`,
//! * `Col`  — u8 `[2][2]` at byte 44, column-major (inverse layout flag),
//! * `P`/`Q` — u8 `[3]` interleaved at bytes 48/49 with a byte offset base
//!   of 2 (P0 Q0 P1 Q1 P2 Q2),
//! * `Dyn`  — u8 `[2]` at byte 54 with dynamic sizes, which is not expanded
//!   and keeps reading as one channel.
//!
//! 55 data bytes and one invalidation byte per record.

use mf4_rs::index::SliceRangeReader;
use mf4_rs::parsing::decoder::DecodedValue;
use mf4_rs::{FileLayout, Mdf, MdfError, MdfIndex, ReadOptions};

const N: u64 = 8;
const DATA_BYTES: u32 = 55;

fn raw_block(id: &[u8; 4], links: &[u64], data: &[u8]) -> Vec<u8> {
    let len = 24 + links.len() * 8 + data.len();
    let mut b = Vec::new();
    b.extend_from_slice(id);
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&(len as u64).to_le_bytes());
    b.extend_from_slice(&(links.len() as u64).to_le_bytes());
    for l in links {
        b.extend_from_slice(&l.to_le_bytes());
    }
    b.extend_from_slice(data);
    while b.len() % 8 != 0 {
        b.push(0);
    }
    b
}

fn cn_data(
    channel_type: u8,
    sync: u8,
    data_type: u8,
    byte_offset: u32,
    bits: u32,
    flags: u32,
    inval_bit: u32,
) -> Vec<u8> {
    let mut d = vec![channel_type, sync, data_type, 0];
    d.extend_from_slice(&byte_offset.to_le_bytes());
    d.extend_from_slice(&bits.to_le_bytes());
    d.extend_from_slice(&flags.to_le_bytes());
    d.extend_from_slice(&inval_bit.to_le_bytes());
    d.extend_from_slice(&[0; 4]);
    d.extend_from_slice(&[0; 48]);
    d
}

/// `##CA` data section (CN template, plain array).
fn ca_data(flags: u32, byte_base: i32, inval_base: u32, dims: &[u64]) -> Vec<u8> {
    let mut d = vec![0u8, 0u8];
    d.extend_from_slice(&(dims.len() as u16).to_le_bytes());
    d.extend_from_slice(&flags.to_le_bytes());
    d.extend_from_slice(&byte_base.to_le_bytes());
    d.extend_from_slice(&inval_base.to_le_bytes());
    for x in dims {
        d.extend_from_slice(&x.to_le_bytes());
    }
    d
}

fn vec_value(i: u64, e: u64) -> f64 {
    i as f64 * 10.0 + e as f64 + 0.5
}
fn mat_raw(i: u64, r: u64, c: u64) -> i16 {
    i as i16 * 6 + (r * 3 + c) as i16 - 20
}
fn col_value(i: u64, r: u64, c: u64) -> u8 {
    (i * 4 + r * 2 + c) as u8
}
/// `Vec[e]` is invalid in record `i` when `(i + e) % 3 == 0`.
fn vec_invalid(i: u64, e: u64) -> bool {
    (i + e).is_multiple_of(3)
}

fn record(i: u64) -> Vec<u8> {
    let mut r = vec![0u8; DATA_BYTES as usize + 1];
    r[0..8].copy_from_slice(&(i as f64 * 0.1).to_le_bytes());
    for e in 0..3 {
        let o = 8 + 8 * e as usize;
        r[o..o + 8].copy_from_slice(&vec_value(i, e).to_le_bytes());
        if vec_invalid(i, e) {
            r[DATA_BYTES as usize] |= 1 << e;
        }
    }
    for row in 0..2 {
        for c in 0..3 {
            let o = 32 + 2 * (row * 3 + c) as usize;
            r[o..o + 2].copy_from_slice(&mat_raw(i, row, c).to_le_bytes());
        }
    }
    for row in 0..2 {
        for c in 0..2 {
            // column-major: [r][c] at r + 2·c
            r[44 + (row + 2 * c) as usize] = col_value(i, row, c);
        }
    }
    for e in 0..3 {
        r[48 + 2 * e as usize] = (100 + i * 3 + e) as u8; // P
        r[49 + 2 * e as usize] = (200 + i * 3 + e) as u8; // Q
    }
    r[54] = i as u8; // Dyn
    r
}

fn build() -> Vec<u8> {
    let mut f = vec![0u8; 64 + 104];
    f[0..8].copy_from_slice(b"MDF     ");
    f[8..16].copy_from_slice(b"4.10    ");
    f[16..24].copy_from_slice(b"handmade");
    f[28..30].copy_from_slice(&410u16.to_le_bytes());
    let push = |f: &mut Vec<u8>, b: Vec<u8>| -> u64 {
        let at = f.len() as u64;
        f.extend_from_slice(&b);
        at
    };
    let txt = |s: &str| {
        let mut d = s.as_bytes().to_vec();
        d.push(0);
        raw_block(b"##TX", &[], &d)
    };
    let name = |f: &mut Vec<u8>, s: &str| push(f, txt(s));

    // Linear conversion 1 + 2·x for Mat.
    let mut cc = vec![1u8, 0, 0, 0, 0, 0, 2, 0]; // type, precision, flags(2), ref count(2), val count(2)
    cc.extend_from_slice(&0f64.to_le_bytes());
    cc.extend_from_slice(&0f64.to_le_bytes());
    cc.extend_from_slice(&1f64.to_le_bytes());
    cc.extend_from_slice(&2f64.to_le_bytes());
    let cc = push(&mut f, raw_block(b"##CC", &[0, 0, 0, 0], &cc));

    // Vec carries an axis conversion (flag bit 4: one ##CC link per
    // dimension, then three NIL axis links per dimension), reachable only
    // from its ##CA.
    let mut axis_cc = vec![1u8, 0, 0, 0, 0, 0, 2, 0];
    axis_cc.extend_from_slice(&[0; 16]);
    axis_cc.extend_from_slice(&0.5f64.to_le_bytes());
    axis_cc.extend_from_slice(&0.25f64.to_le_bytes());
    let axis_cc = push(&mut f, raw_block(b"##CC", &[0, 0, 0, 0], &axis_cc));
    let ca_vec = push(
        &mut f,
        raw_block(b"##CA", &[0, axis_cc, 0, 0, 0], &ca_data(1 << 4, 8, 1, &[3])),
    );
    let ca_mat = push(&mut f, raw_block(b"##CA", &[0], &ca_data(0, 2, 0, &[2, 3])));
    let ca_col = push(&mut f, raw_block(b"##CA", &[0], &ca_data(1 << 6, 1, 0, &[2, 2])));
    let ca_pq = push(&mut f, raw_block(b"##CA", &[0], &ca_data(0, 2, 0, &[3])));
    // Dynamic size: three NIL size links per dimension.
    let ca_dyn = push(&mut f, raw_block(b"##CA", &[0, 0, 0, 0], &ca_data(1, 1, 0, &[2])));

    let n = name(&mut f, "Dyn");
    let dyn_ = push(
        &mut f,
        raw_block(b"##CN", &[0, ca_dyn, n, 0, 0, 0, 0, 0], &cn_data(0, 0, 0, 54, 8, 0, 0)),
    );
    let n = name(&mut f, "Q");
    let q = push(
        &mut f,
        raw_block(
            b"##CN",
            &[dyn_, ca_pq, n, 0, 0, 0, 0, 0],
            &cn_data(0, 0, 0, 49, 8, 0, 0),
        ),
    );
    let n = name(&mut f, "P");
    let p = push(
        &mut f,
        raw_block(b"##CN", &[q, ca_pq, n, 0, 0, 0, 0, 0], &cn_data(0, 0, 0, 48, 8, 0, 0)),
    );
    let n = name(&mut f, "Col");
    let col = push(
        &mut f,
        raw_block(b"##CN", &[p, ca_col, n, 0, 0, 0, 0, 0], &cn_data(0, 0, 0, 44, 8, 0, 0)),
    );
    let n = name(&mut f, "Mat");
    let unit = name(&mut f, "bar");
    let mat = push(
        &mut f,
        raw_block(
            b"##CN",
            &[col, ca_mat, n, 0, cc, 0, unit, 0],
            &cn_data(0, 0, 2, 32, 16, 0, 0),
        ),
    );
    let n = name(&mut f, "Vec");
    let vec_ = push(
        &mut f,
        raw_block(
            b"##CN",
            &[mat, ca_vec, n, 0, 0, 0, 0, 0],
            &cn_data(0, 0, 4, 8, 64, 2, 0),
        ),
    );
    let n = name(&mut f, "Time");
    let t = push(
        &mut f,
        raw_block(b"##CN", &[vec_, 0, n, 0, 0, 0, 0, 0], &cn_data(2, 1, 4, 0, 64, 0, 0)),
    );

    let mut cg = Vec::new();
    cg.extend_from_slice(&0u64.to_le_bytes());
    cg.extend_from_slice(&N.to_le_bytes());
    cg.extend_from_slice(&[0; 8]);
    cg.extend_from_slice(&DATA_BYTES.to_le_bytes());
    cg.extend_from_slice(&1u32.to_le_bytes());
    let g = name(&mut f, "G");
    let cg = push(&mut f, raw_block(b"##CG", &[0, t, g, 0, 0, 0], &cg));
    let dt: Vec<u8> = (0..N).flat_map(record).collect();
    let dt = push(&mut f, raw_block(b"##DT", &[], &dt));
    let dg = push(&mut f, raw_block(b"##DG", &[0, cg, dt, 0], &[0; 8]));
    let mut hd = vec![0u8; 32];
    hd[0..8].copy_from_slice(&1_700_000_000_000_000_000u64.to_le_bytes());
    f[64..64 + 104].copy_from_slice(&raw_block(b"##HD", &[dg, 0, 0, 0, 0, 0], &hd));
    f
}

fn expected_names() -> Vec<String> {
    let mut v = vec!["Time".to_string()];
    v.extend((0..3).map(|e| format!("Vec[{e}]")));
    for r in 0..2 {
        v.extend((0..3).map(|c| format!("Mat[{r}][{c}]")));
    }
    for r in 0..2 {
        v.extend((0..2).map(|c| format!("Col[{r}][{c}]")));
    }
    v.extend((0..3).map(|e| format!("P[{e}]")));
    v.extend((0..3).map(|e| format!("Q[{e}]")));
    v.push("Dyn".to_string());
    v
}

/// Every element channel with the values it must read as.
fn expected_values() -> Vec<(String, Vec<Option<DecodedValue>>)> {
    let mut out = Vec::new();
    for e in 0..3 {
        out.push((
            format!("Vec[{e}]"),
            (0..N)
                .map(|i| (!vec_invalid(i, e)).then_some(DecodedValue::Float(vec_value(i, e))))
                .collect(),
        ));
    }
    for r in 0..2 {
        for c in 0..3 {
            out.push((
                format!("Mat[{r}][{c}]"),
                (0..N)
                    .map(|i| Some(DecodedValue::Float(1.0 + 2.0 * mat_raw(i, r, c) as f64)))
                    .collect(),
            ));
        }
    }
    for r in 0..2 {
        for c in 0..2 {
            out.push((
                format!("Col[{r}][{c}]"),
                (0..N)
                    .map(|i| Some(DecodedValue::UnsignedInteger(col_value(i, r, c) as u64)))
                    .collect(),
            ));
        }
    }
    for (name, base) in [("P", 100), ("Q", 200)] {
        for e in 0..3 {
            out.push((
                format!("{name}[{e}]"),
                (0..N)
                    .map(|i| Some(DecodedValue::UnsignedInteger(base + i * 3 + e)))
                    .collect(),
            ));
        }
    }
    out.push((
        "Dyn".to_string(),
        (0..N).map(|i| Some(DecodedValue::UnsignedInteger(i))).collect(),
    ));
    out
}

#[test]
fn array_elements_are_channels() -> Result<(), MdfError> {
    let bytes = build();
    let mdf = Mdf::from_bytes(bytes.clone())?;
    assert_eq!(mdf.channel_names()?, expected_names());
    assert!(
        mdf.channel("Vec", None)?.is_none(),
        "the array itself is replaced by its elements"
    );
    let mat = mdf.channel("Mat[1][2]", Some("G"))?.expect("element channel");
    assert_eq!(mat.unit.as_deref(), Some("bar"));
    assert!(mat.has_conversion);
    assert_eq!(mat.data_type, "SignedIntegerLE");
    assert_eq!(mdf.groups()?[0].channel_names, expected_names());

    let times: Vec<f64> = (0..N).map(|i| i as f64 * 0.1).collect();
    for (name, values) in expected_values() {
        let signal = mdf.read(&name, None)?;
        assert_eq!(signal.values, values, "{name}");
        assert_eq!(signal.timestamps, times, "{name} timestamps");
    }
    // The raw (unconverted) Mat values.
    let raw = mdf.read("Mat[1][0]", &ReadOptions::new().raw(true))?;
    assert_eq!(
        raw.values[2],
        Some(DecodedValue::SignedInteger(mat_raw(2, 1, 0) as i64))
    );
    Ok(())
}

#[test]
fn every_index_reads_array_elements_like_mdf() -> Result<(), MdfError> {
    let bytes = build();
    let mdf = Mdf::from_bytes(bytes.clone())?;
    let local = MdfIndex::from_bytes(bytes.clone())?;
    let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
    let json = MdfIndex::from_json(&local.to_json()?)?;
    let windows = [
        ReadOptions::new(),
        ReadOptions::new().records(2, 4),
        ReadOptions::new().time(Some(0.25), Some(0.55)),
    ];
    for (label, index) in [("local", &local), ("remote", &remote), ("json", &json)] {
        assert_eq!(index.channel_names()?, expected_names(), "{label}");
        let mut reader = index.open(SliceRangeReader::new(bytes.clone()));
        for (name, _) in expected_values() {
            assert_eq!(index.channel(&name, None)?, mdf.channel(&name, None)?, "{label} {name}");
            for options in &windows {
                let reference = mdf.read(&name, options)?;
                let signal = reader.read(&name, options)?;
                assert_eq!(signal.values, reference.values, "{label} {name} {options:?}");
                assert_eq!(signal.timestamps, reference.timestamps, "{label} {name} {options:?}");
                let values = reader.values(&name, options)?;
                let expected: Vec<f64> = reference.values_f64();
                assert_eq!(values.len(), expected.len());
                for (a, b) in values.iter().zip(&expected) {
                    assert!(a == b || (a.is_nan() && b.is_nan()), "{label} {name}: {a} vs {b}");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn layout_and_cut_with_array_channels() -> Result<(), MdfError> {
    let bytes = build();
    let layout = FileLayout::from_bytes(&bytes)?;
    let arrays: Vec<_> = layout.blocks.iter().filter(|b| b.block_type == "##CA").collect();
    assert_eq!(
        arrays.len(),
        5,
        "{:?}",
        layout.blocks.iter().map(|b| &b.block_type).collect::<Vec<_>>()
    );
    assert!(arrays.iter().any(|b| b.description.contains("[2x3]")));
    // Only alignment padding is left unreferenced.
    assert!(
        layout.gaps.iter().all(|g| g.size < 8),
        "every ##CA block is referenced: {:?}",
        layout.gaps
    );

    // cut writes the elements as ordinary scalar channels.
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("arrays.mf4");
    let out = dir.path().join("arrays_cut.mf4");
    std::fs::write(&src, &bytes)?;
    mf4_rs::cut_mdf_by_time(src.to_str().unwrap(), out.to_str().unwrap(), 0.15, 0.45)?;
    let cut = Mdf::from_file(out.to_str().unwrap())?;
    assert_eq!(cut.channel_names()?, expected_names());
    for (name, values) in expected_values() {
        assert_eq!(cut.read(&name, None)?.values, values[2..5].to_vec(), "cut {name}");
    }
    Ok(())
}

/// Offsets of every block with this id, in file order.
fn block_offsets(bytes: &[u8], id: &[u8; 4]) -> Vec<usize> {
    (0..bytes.len().saturating_sub(4))
        .step_by(8)
        .filter(|&o| &bytes[o..o + 4] == id)
        .collect()
}

/// A `##CA` that cannot be used — malformed, or linked from outside the file —
/// leaves its channel as one channel; it must not fail `Mdf` or any index
/// build, and every walk must agree.
#[test]
fn unusable_array_blocks_leave_the_channel_alone() -> Result<(), MdfError> {
    let mut expected = expected_names();
    let col = expected.iter().position(|n| n == "Col[0][0]").unwrap();
    expected.drain(col..col + 4);
    expected.insert(col, "Col".to_string());

    let mut bytes = build();
    let ca = block_offsets(&bytes, b"##CA");
    assert_eq!(ca.len(), 5);
    // `Dyn`'s ##CA (4 links) claims 1000 dimensions it does not hold.
    bytes[ca[4] + 24 + 4 * 8 + 2..ca[4] + 24 + 4 * 8 + 4].copy_from_slice(&1000u16.to_le_bytes());
    // `Col`'s ##CN links its composition past the end of the file.
    let col_cn = block_offsets(&bytes, b"##CN")
        .into_iter()
        .find(|&o| u64::from_le_bytes(bytes[o + 32..o + 40].try_into().unwrap()) == ca[2] as u64)
        .unwrap();
    let past_end = bytes.len() as u64 + 4096;
    bytes[col_cn + 32..col_cn + 40].copy_from_slice(&past_end.to_le_bytes());

    let mdf = Mdf::from_bytes(bytes.clone())?;
    assert_eq!(mdf.channel_names()?, expected);
    let local = MdfIndex::from_bytes(bytes.clone())?;
    let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
    for (label, index) in [("local", &local), ("remote", &remote)] {
        assert_eq!(index.channel_names()?, expected, "{label}");
        let mut reader = index.open(SliceRangeReader::new(bytes.clone()));
        for name in ["Col", "Dyn", "Mat[1][2]"] {
            assert_eq!(
                reader.read(name, None)?.values,
                mdf.read(name, None)?.values,
                "{label} {name}"
            );
        }
    }
    // `Col` reads as its first element, as before arrays were expanded.
    let first: Vec<_> = (0..N)
        .map(|i| Some(DecodedValue::UnsignedInteger(col_value(i, 0, 0) as u64)))
        .collect();
    assert_eq!(mdf.read("Col", None)?.values, first);
    Ok(())
}

/// A probing reader like the wasm build's: serves what was fetched so far and
/// records every range it still needs.
struct Probe<'a> {
    bytes: &'a [u8],
    fetched: &'a [(u64, u64)],
    misses: Vec<(u64, u64)>,
}

impl Probe<'_> {
    fn covered(&self, offset: u64, length: u64) -> bool {
        self.fetched
            .iter()
            .any(|&(o, l)| o <= offset && offset + length <= o + l)
    }
}

impl mf4_rs::index::ByteRangeReader for Probe<'_> {
    type Error = MdfError;
    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        if self.covered(offset, length) {
            return Ok(self.bytes[offset as usize..(offset + length) as usize].to_vec());
        }
        self.misses.push((offset, length));
        Err(MdfError::BlockSerializationError("not fetched yet".into()))
    }
    fn read_range_optional(&mut self, offset: u64, length: u64) -> Result<Option<Vec<u8>>, MdfError> {
        match self.read_range(offset, length) {
            Ok(b) => Ok(Some(b)),
            Err(_) => Ok(None),
        }
    }
    fn is_probing(&self) -> bool {
        true
    }
}

/// The incremental (probing) index build converges on array channels — also
/// when a composition link points past the end of the file, which it must
/// never ask for (an HTTP source refuses such a range, and the build would
/// never finish).
#[test]
fn probing_build_expands_arrays_and_never_reads_past_the_end() -> Result<(), MdfError> {
    let mut past_end = build();
    let ca = block_offsets(&past_end, b"##CA");
    let col_cn = block_offsets(&past_end, b"##CN")
        .into_iter()
        .find(|&o| u64::from_le_bytes(past_end[o + 32..o + 40].try_into().unwrap()) == ca[2] as u64)
        .unwrap();
    let beyond = past_end.len() as u64 + 4096;
    past_end[col_cn + 32..col_cn + 40].copy_from_slice(&beyond.to_le_bytes());
    // `Mat`'s ##CA header lies in the file but claims a block_len past its end.
    let mut long_block = build();
    let ca = block_offsets(&long_block, b"##CA");
    let len = long_block.len() as u64 - ca[1] as u64 + 8;
    long_block[ca[1] + 8..ca[1] + 16].copy_from_slice(&len.to_le_bytes());

    for (label, bytes) in [("plain", build()), ("past end", past_end), ("long block", long_block)] {
        let size = bytes.len() as u64;
        let mdf = Mdf::from_bytes(bytes.clone())?;
        let mut fetched = vec![(0u64, 64u64)];
        let index = (0..200)
            .find_map(|_| {
                let mut probe = Probe {
                    bytes: &bytes,
                    fetched: &fetched,
                    misses: Vec::new(),
                };
                let built = MdfIndex::from_range_reader(&mut probe, size);
                if probe.misses.is_empty() {
                    return Some(built);
                }
                for (offset, length) in probe.misses {
                    assert!(
                        offset + length <= size,
                        "{label}: asked for {offset}+{length} past the end ({size})"
                    );
                    fetched.push((offset, length));
                }
                None
            })
            .expect("the build converges")?;
        assert_eq!(index.channel_names()?, mdf.channel_names()?, "{label}");
        let mut reader = index.open(SliceRangeReader::new(bytes.clone()));
        for name in mdf.channel_names()? {
            assert_eq!(
                reader.read(&name, None)?.values,
                mdf.read(&name, None)?.values,
                "{label} {name}"
            );
        }
    }
    Ok(())
}

/// merge writes the elements as ordinary scalar channels (merge refuses
/// invalidation bytes, so the file is patched to carry none).
#[test]
fn merge_with_array_channels() -> Result<(), MdfError> {
    let mut bytes = build();
    let cg = block_offsets(&bytes, b"##CG")[0];
    let d = cg + 24 + 6 * 8;
    bytes[d + 24..d + 28].copy_from_slice(&56u32.to_le_bytes());
    bytes[d + 28..d + 32].copy_from_slice(&0u32.to_le_bytes());
    for o in block_offsets(&bytes, b"##CN") {
        bytes[o + 100..o + 104].copy_from_slice(&0u32.to_le_bytes());
    }
    let mdf = Mdf::from_bytes(bytes.clone())?;
    let dir = tempfile::tempdir()?;
    let a = dir.path().join("a.mf4");
    let out = dir.path().join("m.mf4");
    std::fs::write(&a, &bytes)?;
    mf4_rs::merge_files(out.to_str().unwrap(), a.to_str().unwrap(), a.to_str().unwrap())?;
    let merged = Mdf::from_file(out.to_str().unwrap())?;
    assert_eq!(merged.channel_names()?, mdf.channel_names()?);
    for name in mdf.channel_names()? {
        let mut v = mdf.read(&name, None)?.values;
        v.extend(v.clone());
        assert_eq!(merged.read(&name, None)?.values, v, "{name}");
    }
    Ok(())
}

/// A composition link to a `##CA` id in the file's last bytes (too short for a
/// block header) leaves the channel alone everywhere, `FileLayout` included.
#[test]
fn truncated_array_header_at_the_end_of_the_file() -> Result<(), MdfError> {
    let mut bytes = build();
    let ca = block_offsets(&bytes, b"##CA");
    let col_cn = block_offsets(&bytes, b"##CN")
        .into_iter()
        .find(|&o| u64::from_le_bytes(bytes[o + 32..o + 40].try_into().unwrap()) == ca[2] as u64)
        .unwrap();
    let tail = bytes.len() as u64;
    bytes.extend_from_slice(b"##CA\0\0\0\0");
    bytes[col_cn + 32..col_cn + 40].copy_from_slice(&tail.to_le_bytes());

    FileLayout::from_bytes(&bytes)?;
    let mdf = Mdf::from_bytes(bytes.clone())?;
    let index = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
    assert!(mdf.channel_names()?.contains(&"Col".to_string()));
    assert_eq!(index.channel_names()?, mdf.channel_names()?);
    Ok(())
}
