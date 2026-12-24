//! MDF 4.2 `##LD` storage: `##DV` data blocks with the invalidation bytes in
//! separate `##DI` blocks (or none at all).
//!
//! Hand-built files check every reader (`Mdf`, `MdfIndex` from bytes, from a
//! range reader and from JSON, windows, `cut`, `FileLayout`); converter tests
//! check that `to_column_oriented` writes `##LD` + `##DI` exactly for the
//! channels with invalid samples and drops the invalidation bits elsewhere.

use mf4_rs::blocks::common::DataType;
use mf4_rs::column::{ColumnOptions, to_column_oriented, to_column_oriented_bytes};
use mf4_rs::index::{ByteRangeReader, SliceRangeReader};
use mf4_rs::parsing::decoder::DecodedValue;
use mf4_rs::writer::MdfWriter;
use mf4_rs::{FileLayout, Mdf, MdfError, MdfIndex, ReadOptions, Signal};

const N: u64 = 10;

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

/// `##CN` data section: type, sync, data type, byte offset, bits, flags and
/// invalidation bit position.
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
    d.extend_from_slice(&[0; 4]); // precision, reserved, attachment count
    d.extend_from_slice(&[0; 48]); // ranges / limits
    d
}

/// How the hand-built file lists its blocks.
#[derive(Clone, Copy, Debug)]
enum Lists {
    /// One `##LD`, equal sample count (6 + 4 records).
    Equal,
    /// One `##LD` with sample offsets (3 + 7 records).
    Offsets,
    /// Two chained `##LD`s of one block each (5 + 5 records).
    Chained,
    /// Malformed: like `Equal`, but the `##DI` blocks hold 5 + 5 records
    /// (the same total, split differently from the `##DV` blocks).
    BadDi,
}

/// Record `i`: Time = i·0.1 s, A (u16) = 100 + i, B (u8) = 3·i.
fn record(i: u64) -> Vec<u8> {
    let mut r = (i as f64 * 0.1).to_le_bytes().to_vec();
    r.extend_from_slice(&(100 + i as u16).to_le_bytes());
    r.push((3 * i) as u8);
    r
}

/// Invalidation byte of record `i`: A (bit 0) is invalid when `i % 4 == 1`,
/// B (bit 1) when `i % 3 == 0`.
fn inval(i: u64) -> u8 {
    u8::from(i % 4 == 1) | (u8::from(i.is_multiple_of(3)) << 1)
}

/// A 4.20 file with one group `G` (Time master, A, B; one invalidation byte
/// per record) whose data is listed by `##LD` blocks: `##DV` data blocks
/// and — with `with_di` — matching `##DI` blocks.
fn build(lists: Lists, with_di: bool) -> Vec<u8> {
    let mut f = vec![0u8; 64 + 104];
    f[0..8].copy_from_slice(b"MDF     ");
    f[8..16].copy_from_slice(b"4.20    ");
    f[16..24].copy_from_slice(b"handmade");
    f[28..30].copy_from_slice(&420u16.to_le_bytes());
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
    let names: Vec<u64> = ["G", "Time", "A", "B"].iter().map(|s| push(&mut f, txt(s))).collect();
    let b = push(
        &mut f,
        raw_block(
            b"##CN",
            &[0, 0, names[3], 0, 0, 0, 0, 0],
            &cn_data(0, 0, 0, 10, 8, 2, 1),
        ),
    );
    let a = push(
        &mut f,
        raw_block(
            b"##CN",
            &[b, 0, names[2], 0, 0, 0, 0, 0],
            &cn_data(0, 0, 0, 8, 16, 2, 0),
        ),
    );
    let t = push(
        &mut f,
        raw_block(
            b"##CN",
            &[a, 0, names[1], 0, 0, 0, 0, 0],
            &cn_data(2, 1, 4, 0, 64, 0, 0),
        ),
    );
    let mut cg = Vec::new();
    cg.extend_from_slice(&0u64.to_le_bytes()); // record id
    cg.extend_from_slice(&N.to_le_bytes());
    cg.extend_from_slice(&[0; 8]); // flags, path separator, reserved
    cg.extend_from_slice(&11u32.to_le_bytes()); // data bytes
    cg.extend_from_slice(&1u32.to_le_bytes()); // invalidation bytes
    let cg = push(&mut f, raw_block(b"##CG", &[0, t, names[0], 0, 0, 0], &cg));

    let splits: &[u64] = match lists {
        Lists::Equal | Lists::BadDi => &[6, 4],
        Lists::Offsets => &[3, 7],
        Lists::Chained => &[5, 5],
    };
    let di_splits: &[u64] = match lists {
        Lists::BadDi => &[5, 5],
        _ => splits,
    };
    let mut blocks = Vec::new(); // (dv, di, first record)
    let (mut first, mut di_first) = (0, 0);
    for (&n, &m) in splits.iter().zip(di_splits) {
        let dv: Vec<u8> = (first..first + n).flat_map(record).collect();
        let dv = push(&mut f, raw_block(b"##DV", &[], &dv));
        let di: Vec<u8> = (di_first..di_first + m).map(inval).collect();
        let di = if with_di {
            push(&mut f, raw_block(b"##DI", &[], &di))
        } else {
            0
        };
        blocks.push((dv, di, first));
        first += n;
        di_first += m;
    }
    let ld = |f: &mut Vec<u8>, next: u64, blocks: &[(u64, u64, u64)], equal: Option<u64>| {
        let mut links = vec![next];
        links.extend(blocks.iter().map(|b| b.0));
        let mut flags = 0u32;
        if with_di {
            links.extend(blocks.iter().map(|b| b.1));
            flags |= 1 << 31;
        }
        if equal.is_some() {
            flags |= 1;
        }
        let mut d = flags.to_le_bytes().to_vec();
        d.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
        match equal {
            Some(n) => d.extend_from_slice(&n.to_le_bytes()),
            None => blocks.iter().for_each(|b| d.extend_from_slice(&b.2.to_le_bytes())),
        }
        push(f, raw_block(b"##LD", &links, &d))
    };
    let data = match lists {
        Lists::Equal | Lists::BadDi => ld(&mut f, 0, &blocks, Some(6)),
        Lists::Offsets => ld(&mut f, 0, &blocks, None),
        Lists::Chained => {
            let second = ld(&mut f, 0, &blocks[1..], Some(5));
            ld(&mut f, second, &blocks[..1], Some(5))
        }
    };
    let dg = push(&mut f, raw_block(b"##DG", &[0, cg, data, 0], &[0; 8]));
    let mut hd = vec![0u8; 32];
    hd[0..8].copy_from_slice(&1_700_000_000_000_000_000u64.to_le_bytes());
    f[64..64 + 104].copy_from_slice(&raw_block(b"##HD", &[dg, 0, 0, 0, 0, 0], &hd));
    f
}

/// The values `A` and `B` must read as.
fn expected(name: &str, with_di: bool) -> Vec<Option<DecodedValue>> {
    (0..N)
        .map(|i| {
            let (value, bit) = match name {
                "A" => (100 + i, 1),
                _ => (3 * i, 2),
            };
            (!with_di || inval(i) & bit == 0).then_some(DecodedValue::UnsignedInteger(value))
        })
        .collect()
}

fn same(a: &Signal, b: &Signal, what: &str) {
    assert_eq!(a.values, b.values, "{what}: values");
    assert_eq!(a.timestamps, b.timestamps, "{what}: timestamps");
}

fn windows() -> Vec<ReadOptions> {
    vec![
        ReadOptions::new(),
        ReadOptions::new().records(0, N),
        ReadOptions::new().records(2, 6), // crosses the block boundary
        ReadOptions::new().records(7, 3),
        ReadOptions::new().time(Some(0.25), Some(0.75)),
    ]
}

#[test]
fn list_data_reads_identically_through_every_reader() -> Result<(), MdfError> {
    for lists in [Lists::Equal, Lists::Offsets, Lists::Chained] {
        for with_di in [true, false] {
            let what = format!("{lists:?}, ##DI {with_di}");
            let bytes = build(lists, with_di);
            let mdf = Mdf::from_bytes(bytes.clone())?;
            let local = MdfIndex::from_bytes(bytes.clone())?;
            let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
            let json = MdfIndex::from_json(&local.to_json()?)?;
            assert!(local.channel_groups[0].list_data, "{what}");
            assert_eq!(
                local.channel_groups[0].invalidation_blocks.len(),
                if with_di { 2 } else { 0 },
                "{what}"
            );

            for name in ["A", "B"] {
                let whole = mdf.read(name, None)?;
                assert_eq!(whole.values, expected(name, with_di), "{what} {name}");
                let times: Vec<f64> = (0..N).map(|i| i as f64 * 0.1).collect();
                assert_eq!(whole.timestamps, times, "{what} {name} timestamps");
                for options in windows() {
                    let reference = mdf.read(name, &options)?;
                    for (label, index) in [("local", &local), ("remote", &remote), ("json", &json)] {
                        let mut reader = index.open(SliceRangeReader::new(bytes.clone()));
                        let signal = reader.read(name, &options)?;
                        same(&reference, &signal, &format!("{what} {label} {name} {options:?}"));
                        let values = reader.values(name, &options)?;
                        assert_eq!(values.len(), reference.values.len());
                        for (v, r) in values.iter().zip(&reference.values) {
                            match r {
                                Some(DecodedValue::UnsignedInteger(x)) => assert_eq!(*v, *x as f64),
                                _ => assert!(v.is_nan(), "{what} {label} {name}: invalid sample must be NaN"),
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn list_data_layout_raw_records_and_cut() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    for with_di in [true, false] {
        let bytes = build(Lists::Equal, with_di);
        let layout = FileLayout::from_bytes(&bytes)?;
        let kinds: Vec<&str> = layout.blocks.iter().map(|b| b.block_type.as_str()).collect();
        assert!(kinds.contains(&"##LD"), "{kinds:?}");
        assert_eq!(
            kinds.iter().filter(|k| **k == "##DI").count(),
            if with_di { 2 } else { 0 },
            "{kinds:?}"
        );
        assert_eq!(kinds.iter().filter(|k| **k == "##DV").count(), 2, "{kinds:?}");

        // RawChannel::records hands out slices of the file: impossible when
        // the invalidation bytes live in ##DI blocks, fine without them.
        let mdf = Mdf::from_bytes(bytes.clone())?;
        let group = &mdf.channel_groups()[0];
        let raw = group.raw_channel_group().raw_channels[1].records(
            group.raw_data_group(),
            group.raw_channel_group(),
            group.mmap(),
        );
        match with_di {
            true => assert!(raw.is_err(), "separate ##DI bytes cannot be returned as file slices"),
            false => assert_eq!(raw?.count() as u64, N),
        }

        // cut copies whole records: the ##DI bytes are joined back in.
        let src = dir.path().join(format!("ld_{with_di}.mf4"));
        let out = dir.path().join(format!("ld_cut_{with_di}.mf4"));
        std::fs::write(&src, &bytes)?;
        mf4_rs::cut_mdf_by_time(src.to_str().unwrap(), out.to_str().unwrap(), 0.25, 0.75)?;
        let cut = Mdf::from_file(out.to_str().unwrap())?;
        for name in ["A", "B"] {
            let values = cut.read(name, None)?.values;
            assert_eq!(
                values,
                expected(name, with_di)[3..8].to_vec(),
                "cut {name} (##DI {with_di})"
            );
        }
    }
    Ok(())
}

#[test]
fn corrupt_list_data_errors_cleanly() {
    let mut bytes = build(Lists::Equal, true);
    let ld = bytes.windows(4).rposition(|w| w == b"##LD").unwrap();
    // Claim 5 data blocks: more than the links hold.
    let links = u64::from_le_bytes(bytes[ld + 16..ld + 24].try_into().unwrap()) as usize;
    let count_at = ld + 24 + links * 8 + 4;
    bytes[count_at..count_at + 4].copy_from_slice(&5u32.to_le_bytes());
    assert!(Mdf::from_bytes(bytes.clone()).and_then(|m| m.read("A", None)).is_err());
    assert!(MdfIndex::from_bytes(bytes).is_err());
}

/// Every reader and the converter must refuse the same unsupported `##LD`
/// layouts instead of reading them differently.
fn refused_everywhere(bytes: Vec<u8>, what: &str) {
    assert!(
        Mdf::from_bytes(bytes.clone()).and_then(|m| m.read("A", None)).is_err(),
        "Mdf: {what}"
    );
    assert!(MdfIndex::from_bytes(bytes.clone()).is_err(), "local index: {what}");
    let len = bytes.len() as u64;
    assert!(
        MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), len).is_err(),
        "range-reader index: {what}"
    );
    assert!(
        to_column_oriented_bytes(&bytes, &ColumnOptions::default()).is_err(),
        "converter: {what}"
    );
}

#[test]
fn unsupported_list_data_layouts_are_refused_consistently() {
    // A record id in the data group: ##DV blocks carry none, so the readers
    // would otherwise disagree on the record size.
    let mut bytes = build(Lists::Equal, true);
    let dg = bytes.windows(4).rposition(|w| w == b"##DG").unwrap();
    bytes[dg + 24 + 4 * 8] = 1; // dg_rec_id_size
    refused_everywhere(bytes, "record ids");

    // A NIL data link would shift the ##DV records against their ##DI bytes.
    for lists in [Lists::Equal, Lists::Offsets] {
        let mut bytes = build(lists, true);
        let ld = bytes.windows(4).rposition(|w| w == b"##LD").unwrap();
        bytes[ld + 32..ld + 40].copy_from_slice(&0u64.to_le_bytes()); // first ##DV link
        refused_everywhere(bytes, &format!("NIL ##DV link ({lists:?})"));
    }
}

#[test]
fn list_data_fields_must_lie_inside_the_block() {
    use mf4_rs::blocks::common::BlockParse;
    use mf4_rs::blocks::list_data_block::ListDataBlock;
    let ld = ListDataBlock::new_equal(vec![100, 200], Some(vec![300, 400]), 7)
        .to_bytes()
        .unwrap();
    assert!(ListDataBlock::from_bytes(&ld).is_ok());
    // block_len too short for the sample count: the bytes after the block
    // (here: more zeros) must not be read in its place.
    let mut short = ld.clone();
    let len = ld.len() as u64 - 8;
    short[8..16].copy_from_slice(&len.to_le_bytes());
    short.extend_from_slice(&[0; 64]);
    assert!(ListDataBlock::from_bytes(&short).is_err());
}

#[test]
fn list_data_blocks_must_have_the_right_ids_and_sizes() {
    // Every reader must refuse the file, or every read that touches the
    // broken block (the lazy index never looks at blocks a read skips).
    let refused = |bytes: Vec<u8>, windows: &[ReadOptions], what: &str| {
        let mdf = Mdf::from_bytes(bytes.clone()).and_then(|m| m.read("A", None));
        assert!(mdf.is_err(), "Mdf: {what}");
        let len = bytes.len() as u64;
        let local = MdfIndex::from_bytes(bytes.clone());
        let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), len);
        for (label, index) in [("local", local), ("remote", remote)] {
            let Ok(index) = index else { continue };
            for options in windows {
                let read = index.open(SliceRangeReader::new(bytes.clone())).read("A", options);
                assert!(read.is_err(), "{label} index {options:?}: {what}");
            }
        }
    };
    let rename = |mut bytes: Vec<u8>, nth: usize, from: &[u8; 4], to: &[u8; 4]| {
        let at = bytes
            .windows(4)
            .enumerate()
            .filter(|(_, w)| w == from)
            .nth(nth)
            .unwrap()
            .0;
        bytes[at..at + 4].copy_from_slice(to);
        bytes
    };
    let ok = build(Lists::Equal, true);
    // Windows touching the first block (records 0..6).
    let first = [
        ReadOptions::new(),
        ReadOptions::new().records(2, 3),
        ReadOptions::new().records(5, 3),
    ];
    refused(rename(ok.clone(), 0, b"##DV", b"##DT"), &first, "##DT in a ##DV slot");
    refused(rename(ok.clone(), 0, b"##DI", b"##DV"), &first, "##DV in a ##DI slot");
    // ##DI blocks split differently from what the ##LD claims: any read
    // touching a mis-sized ##DI block, including a single record of the
    // second one.
    let any = [
        ReadOptions::new(),
        ReadOptions::new().records(5, 3),
        ReadOptions::new().records(9, 1),
    ];
    refused(
        build(Lists::BadDi, true),
        &any,
        "##DI split differs from the ##LD sample count",
    );
}

#[test]
fn an_ld_chain_continues_with_ld_blocks_only() {
    // ##LD (no ##DI) whose `next` points at a ##DT block: the ##DT records
    // carry inline invalidation bytes the ##LD framing would read as data.
    for target in [&b"##DT"[..], &b"##DL"[..]] {
        let mut bytes = build(Lists::Equal, false);
        let ld = bytes.windows(4).rposition(|w| w == b"##LD").unwrap();
        let dt_at = bytes.len() as u64;
        let dt = raw_block(
            b"##DT",
            &[],
            &(0..2).flat_map(|i| [record(i), vec![0]].concat()).collect::<Vec<u8>>(),
        );
        bytes.extend_from_slice(&dt);
        let next = if target == b"##DL" {
            let dl_at = bytes.len() as u64;
            let mut d = vec![0u8; 8];
            d[4..8].copy_from_slice(&1u32.to_le_bytes());
            bytes.extend_from_slice(&raw_block(b"##DL", &[0, dt_at], &d));
            dl_at
        } else {
            dt_at
        };
        bytes[ld + 24..ld + 32].copy_from_slice(&next.to_le_bytes());
        let what = String::from_utf8_lossy(target).into_owned();
        assert!(
            Mdf::from_bytes(bytes.clone()).and_then(|m| m.read("A", None)).is_err(),
            "Mdf: ##LD -> {what}"
        );
        assert!(
            MdfIndex::from_bytes(bytes.clone()).is_err(),
            "local index: ##LD -> {what}"
        );
        let len = bytes.len() as u64;
        assert!(
            MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), len).is_err(),
            "range-reader index: ##LD -> {what}"
        );
        assert!(
            to_column_oriented_bytes(&bytes, &ColumnOptions::default()).is_err(),
            "converter: ##LD -> {what}"
        );
    }
}

#[test]
fn list_data_columns_read_in_one_request_per_stream() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("src.mf4");
    build_source(&src)?;
    let (bytes, _) = to_column_oriented_bytes(
        &std::fs::read(&src)?,
        &ColumnOptions {
            block_size: 256,
            ..Default::default()
        },
    )?;
    let index = MdfIndex::from_bytes(bytes.clone())?;
    let (g, _) = index
        .channel_groups
        .iter()
        .enumerate()
        .find(|(_, g)| g.channels[0].name.as_deref() == Some("Temp"))
        .unwrap();
    assert!(index.channel_groups[g].data_blocks.len() > 10, "many ##DV blocks");
    assert!(
        index.channel_groups[g].invalidation_blocks.len() > 10,
        "many ##DI blocks"
    );
    for (options, max) in [
        // The ##DV run and the ##DI run: one request each.
        (ReadOptions::new(), 2),
        // A window starting inside a block also reads that block's headers.
        (ReadOptions::new().records(1234, 2000), 4),
    ] {
        let mut reader = index.open(CountingReader {
            inner: SliceRangeReader::new(bytes.clone()),
            max_end: 0,
            requests: 0,
        });
        let values = reader.values("Temp", &options)?;
        assert!(!values.is_empty());
        let requests = reader.reader_mut().requests;
        assert!(requests <= max, "{options:?}: {requests} requests");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Converter
// ---------------------------------------------------------------------------

const ROWS: u64 = 5_000;

/// Group `Body`: Time, `Temp` (f32, invalid every 7th record), `Clean` (f32
/// with an invalidation bit that is never set), `Flag` (u8, invalid every
/// 3rd record) and `Plain` (u16, no invalidation bit).
fn build_source(path: &std::path::Path) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path.to_str().unwrap())?;
    w.init_mdf_file()?;
    let body = w.add_channel_group_with(None, |_| {})?;
    w.set_channel_group_name(&body, "Body")?;
    let t = w.add_channel_preserving_offsets(&body, None, |c| {
        c.data_type = DataType::FloatLE;
        c.bit_count = 64;
        c.name = Some("Time".into());
    })?;
    w.set_time_channel(&t)?;
    let mut prev = t;
    for (name, offset, bits, data_type, inval_bit) in [
        ("Temp", 8, 32, DataType::FloatLE, Some(0)),
        ("Clean", 12, 32, DataType::FloatLE, Some(1)),
        ("Flag", 16, 8, DataType::UnsignedIntegerLE, Some(2)),
        ("Plain", 17, 16, DataType::UnsignedIntegerLE, None),
    ] {
        prev = w.add_channel_preserving_offsets(&body, Some(&prev), |c| {
            c.data_type = data_type;
            c.byte_offset = offset;
            c.bit_count = bits;
            if let Some(bit) = inval_bit {
                c.flags = 0x02;
                c.pos_invalidation_bit = bit;
            }
            c.name = Some(name.into());
        })?;
    }
    w.start_data_block_for_cg_raw(&body, 0, 19, 1)?;
    for i in 0..ROWS {
        let mut r = (i as f64 * 0.01).to_le_bytes().to_vec();
        r.extend_from_slice(&(i as f32 * 0.5).to_le_bytes());
        r.extend_from_slice(&(i as f32 * -2.0).to_le_bytes());
        r.push((i % 200) as u8);
        r.extend_from_slice(&(i as u16).to_le_bytes());
        r.push(u8::from(i % 7 == 3) | (u8::from(i % 3 == 0) << 2));
        w.write_raw_record(&body, &r)?;
    }
    w.finish_data_block(&body)?;
    w.finalize()
}

/// Block id the data group of the signal group holding `name` links to, its
/// `cg_inval_bytes` and the channel's flags.
fn storage_of(mdf: &Mdf, name: &str) -> (String, u32, u32) {
    let groups = mdf.channel_groups();
    let g = groups
        .iter()
        .find(|g| g.channels().len() == 1 && g.channels()[0].name().ok().flatten().as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no column for {name}"));
    let addr = g.raw_data_group().block.data_block_addr as usize;
    let id = String::from_utf8_lossy(&g.mmap()[addr..addr + 4]).into_owned();
    (
        id,
        g.raw_channel_group().block.invalidation_bytes_nr,
        g.channels()[0].block().flags,
    )
}

#[test]
fn columns_keep_invalidation_only_where_a_sample_is_invalid() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("src.mf4");
    build_source(&src)?;
    let source = Mdf::from_file(src.to_str().unwrap())?;
    // Small blocks: several ##DV / ##DI blocks per column.
    let options = ColumnOptions {
        block_size: 1024,
        ..Default::default()
    };
    for col in [dir.path().join("col.mf4")] {
        let report = to_column_oriented(&src, &col, &options)?;
        let mdf = Mdf::from_file(col.to_str().unwrap())?;

        // Temp / Flag: ##LD with ##DI and one invalidation byte per record.
        for name in ["Temp", "Flag"] {
            let (id, inval, flags) = storage_of(&mdf, name);
            assert_eq!((id.as_str(), inval, flags & 2), ("##LD", 1, 2), "{name}");
        }
        // Clean was never invalid, Plain has no bit: no invalidation stored.
        for name in ["Clean", "Plain", "Time"] {
            let (id, inval, flags) = storage_of(&mdf, name);
            assert_eq!((id.as_str(), inval, flags & 2), ("##DL", 0, 0), "{name}");
        }

        let layout = FileLayout::from_file(col.to_str().unwrap())?;
        let count = |kind: &str| layout.blocks.iter().filter(|b| b.block_type == kind).count();
        assert_eq!(count("##LD"), 2);
        assert!(count("##DI") >= 4, "several ##DI blocks per column");
        for b in &layout.blocks {
            let is_data = matches!(b.block_type.as_str(), "##DV" | "##DI" | "##DT" | "##SD");
            assert_eq!(
                b.offset >= report.metadata_size,
                is_data,
                "{} at {}",
                b.block_type,
                b.offset
            );
        }

        // Every reader reads what the source holds, windows included.
        let index = MdfIndex::from_file(col.to_str().unwrap())?;
        let bytes = std::fs::read(&col)?;
        let counted = CountingReader {
            inner: SliceRangeReader::new(bytes.clone()),
            max_end: 0,
            requests: 0,
        };
        let mut counted = counted;
        let remote = MdfIndex::from_range_reader(&mut counted, bytes.len() as u64)?;
        assert!(
            counted.max_end <= report.metadata_size,
            "the index build must stay in the metadata prefix ({} > {})",
            counted.max_end,
            report.metadata_size
        );
        for name in ["Temp", "Clean", "Flag", "Plain"] {
            for options in [
                ReadOptions::new(),
                ReadOptions::new().records(100, 2000),
                ReadOptions::new().time(Some(3.333), Some(17.0)),
            ] {
                let reference = source.read(name, &options)?;
                same(
                    &reference,
                    &mdf.read(name, &options)?,
                    &format!("Mdf {name} {options:?}"),
                );
                for (label, index) in [("local", &index), ("remote", &remote)] {
                    let mut reader = index.open(SliceRangeReader::new(bytes.clone()));
                    same(
                        &reference,
                        &reader.read(name, &options)?,
                        &format!("{label} {name} {options:?}"),
                    );
                }
            }
        }
        let invalid = source.read("Temp", None)?.values.iter().filter(|v| v.is_none()).count();
        assert_eq!(
            invalid as u64,
            ROWS.div_ceil(7) - u64::from(ROWS % 7 <= 3),
            "Temp invalid samples"
        );

        // Re-converting the column file (##LD input) is stable.
        let (again, _) = to_column_oriented_bytes(&bytes, &ColumnOptions::default())?;
        let again = Mdf::from_bytes(again)?;
        for name in ["Temp", "Clean", "Flag", "Plain"] {
            same(
                &source.read(name, None)?,
                &again.read(name, None)?,
                &format!("re-converted {name}"),
            );
        }
        assert_eq!(storage_of(&again, "Temp").0, "##LD");
    }
    Ok(())
}

/// Range reader remembering the furthest byte it was asked for and how many
/// requests it served.
struct CountingReader {
    inner: SliceRangeReader,
    max_end: u64,
    requests: u64,
}

impl ByteRangeReader for CountingReader {
    type Error = MdfError;
    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        self.max_end = self.max_end.max(offset + length);
        self.requests += 1;
        self.inner.read_range(offset, length)
    }
}

/// Point the data group of a [`build`] file at `head`, a block appended to
/// the file whose chain ends in the file's own `##LD`.
fn with_head(mut bytes: Vec<u8>, head: impl FnOnce(u64) -> Vec<u8>) -> Vec<u8> {
    let ld = bytes.windows(4).rposition(|w| w == b"##LD").unwrap() as u64;
    let at = bytes.len() as u64;
    bytes.extend_from_slice(&head(ld));
    let dg = bytes.windows(4).rposition(|w| w == b"##DG").unwrap();
    bytes[dg + 24 + 2 * 8..dg + 24 + 3 * 8].copy_from_slice(&at.to_le_bytes());
    bytes
}

#[test]
fn readers_agree_on_how_an_ld_chain_may_start() -> Result<(), MdfError> {
    // A ##DL (one NIL link) chaining to the ##LD: refused everywhere.
    let mut dl = vec![0u8; 4];
    dl.extend_from_slice(&1u32.to_le_bytes());
    dl.extend_from_slice(&0u64.to_le_bytes()); // offset of the (NIL) fragment
    let bytes = with_head(build(Lists::Equal, true), |ld| raw_block(b"##DL", &[ld, 0], &dl));
    refused_everywhere(bytes, "##DL before an ##LD");

    // An empty ##LD (no blocks, no ##DI flag) chaining to the ##LD with ##DI
    // blocks: read the same way everywhere.
    let mut empty = 0u32.to_le_bytes().to_vec();
    empty.extend_from_slice(&0u32.to_le_bytes());
    let bytes = with_head(build(Lists::Equal, true), |ld| raw_block(b"##LD", &[ld], &empty));
    let mdf = Mdf::from_bytes(bytes.clone())?;
    let local = MdfIndex::from_bytes(bytes.clone())?;
    let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
    let (converted, _) = to_column_oriented_bytes(&bytes, &ColumnOptions::default())?;
    let converted = Mdf::from_bytes(converted)?;
    for name in ["A", "B"] {
        let reference = mdf.read(name, None)?;
        assert_eq!(reference.values, expected(name, true), "{name}");
        for (label, index) in [("local", &local), ("remote", &remote)] {
            same(
                &reference,
                &index.open(SliceRangeReader::new(bytes.clone())).read(name, None)?,
                &format!("{label} {name}"),
            );
        }
        same(&reference, &converted.read(name, None)?, &format!("converted {name}"));
    }
    Ok(())
}

#[test]
fn readers_agree_on_di_blocks_outside_ld_and_empty_di_lists() -> Result<(), MdfError> {
    // A ##DL listing a ##DI block: its invalidation bytes are no record data.
    let bytes = build(Lists::Equal, true);
    let di = bytes.windows(4).position(|w| w == b"##DI").unwrap() as u64;
    let mut dl = vec![0u8; 4];
    dl.extend_from_slice(&1u32.to_le_bytes());
    dl.extend_from_slice(&0u64.to_le_bytes());
    let bytes = with_head(bytes, |_| raw_block(b"##DL", &[0, di], &dl));
    assert!(
        Mdf::from_bytes(bytes.clone()).and_then(|m| m.read("A", None)).is_err(),
        "Mdf"
    );
    let index = MdfIndex::from_bytes(bytes.clone());
    assert!(
        index
            .and_then(|i| i.open(SliceRangeReader::new(bytes.clone())).read("A", None))
            .is_err(),
        "index"
    );
    assert!(
        to_column_oriented_bytes(&bytes, &ColumnOptions::default()).is_err(),
        "converter"
    );

    // An empty ##LD flagged "invalidation present" before an ##LD without
    // ##DI: every reader reads all values as valid.
    let mut empty = (1u32 << 31).to_le_bytes().to_vec();
    empty.extend_from_slice(&0u32.to_le_bytes());
    let bytes = with_head(build(Lists::Equal, false), |ld| raw_block(b"##LD", &[ld], &empty));
    let index = MdfIndex::from_bytes(bytes.clone())?;
    let (converted, _) = to_column_oriented_bytes(&bytes, &ColumnOptions::default())?;
    let converted = Mdf::from_bytes(converted)?;
    let mdf = Mdf::from_bytes(bytes.clone())?;
    for name in ["A", "B"] {
        let reference = mdf.read(name, None)?;
        assert_eq!(reference.values, expected(name, false), "{name}");
        same(
            &reference,
            &index.open(SliceRangeReader::new(bytes.clone())).read(name, None)?,
            &format!("index {name}"),
        );
        same(&reference, &converted.read(name, None)?, &format!("converted {name}"));
    }
    Ok(())
}
