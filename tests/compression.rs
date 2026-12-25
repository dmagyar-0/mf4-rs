//! Compressed data (`##DZ` blocks, `##HL` lists): every reader reads a
//! compressed file exactly like the uncompressed file it was made from.
//!
//! The fixtures are written uncompressed by `MdfWriter`, then compressed here:
//! each data group's record stream (and each VLSD channel's signal-data
//! stream) is cut into chunks that end mid-record / mid-entry, every chunk is
//! deflated into a `##DZ` block (with and without byte transposition), the
//! blocks are appended to the file behind a `##DL` (behind a `##HL`, as
//! asammdf writes them, or directly), and the data links are re-pointed. The
//! old blocks stay in the file, unreferenced.

mod common;

use common::tmp;
use mf4_rs::blocks::common::BlockHeader;
use mf4_rs::blocks::data_list_block::DataListBlock;
use mf4_rs::blocks::dz_block::{self, HeaderListBlock};
use mf4_rs::index::{ByteRangeReader, CachingRangeReader, SliceRangeReader};
use mf4_rs::{DecodedValue, Mdf, MdfError, MdfIndex, MdfWriter, ReadOptions};

const RECORDS: u64 = 20_000;

/// Two groups: "Fast" (time, float, int, string) and "Slow" (time, float32).
fn write_source(path: &str) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path)?;
    w.init_mdf_file()?;
    let fast = w.add_channel_group(Some("Fast"))?;
    w.add_time_channel(&fast, "Time")?;
    let speed = w.add_float_channel(&fast, "Speed")?;
    w.add_int_channel(&fast, "Count")?;
    w.add_string_channel(&fast, "Label")?;
    w.add_linear_conversion(&speed, 1.0, 0.5)?;
    w.start_data_block(&fast)?;
    for i in 0..RECORDS {
        w.write_record(
            &fast,
            &[
                DecodedValue::Float(i as f64 * 0.01),
                DecodedValue::Float((i as f64 * 0.1).sin() * 100.0),
                DecodedValue::UnsignedInteger(i % 1000),
                DecodedValue::String(format!("label-{}", i % 37).repeat(1 + (i % 3) as usize)),
            ],
        )?;
    }
    w.finish_data_block(&fast)?;
    let slow = w.add_channel_group(Some("Slow"))?;
    w.add_time_channel(&slow, "Time")?;
    w.add_float32_channel(&slow, "Temp")?;
    w.start_data_block(&slow)?;
    for i in 0..500u64 {
        w.write_record(
            &slow,
            &[
                DecodedValue::Float(i as f64 * 0.4),
                DecodedValue::Float(20.0 + i as f64 * 0.25),
            ],
        )?;
    }
    w.finish_data_block(&slow)?;
    w.finalize()
}

fn u64_at(b: &[u8], at: u64) -> u64 {
    u64::from_le_bytes(b[at as usize..at as usize + 8].try_into().unwrap())
}

fn u32_at(b: &[u8], at: u64) -> u32 {
    u32::from_le_bytes(b[at as usize..at as usize + 4].try_into().unwrap())
}

fn header(b: &[u8], at: u64) -> BlockHeader {
    BlockHeader::from_bytes(&b[at as usize..at as usize + 24]).unwrap()
}

/// The data sections of the `##DT`/`##SD` block or `##DL` chain at `addr`.
fn stream(b: &[u8], mut addr: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while addr != 0 {
        let h = header(b, addr);
        match h.id.as_str() {
            "##DL" => {
                for i in 1..h.links_nr {
                    let frag = u64_at(b, addr + 24 + 8 * i);
                    let fh = header(b, frag);
                    out.extend_from_slice(&b[frag as usize + 24..(frag + fh.block_len) as usize]);
                }
                addr = u64_at(b, addr + 24);
            }
            _ => {
                out.extend_from_slice(&b[addr as usize + 24..(addr + h.block_len) as usize]);
                addr = 0;
            }
        }
    }
    out
}

/// How a stream is stored once compressed.
#[derive(Clone, Copy)]
enum Layout {
    /// `##HL` → `##DL` (variable length) → `##DZ` chunks of `chunk` bytes.
    HeaderList { chunk: usize },
    /// One `##DZ` block linked directly.
    Single,
    /// An equal-length `##DL` linked directly, its `##DZ` blocks spaced so
    /// that sizes derived from the list (as if uncompressed) fit the file.
    EqualList { chunk: usize },
}

fn append(out: &mut Vec<u8>, block: &[u8]) -> u64 {
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    let at = out.len() as u64;
    out.extend_from_slice(block);
    at
}

/// Append `data` compressed as `org` blocks in `layout`; the address to link.
fn append_compressed(out: &mut Vec<u8>, data: &[u8], org: [u8; 2], transpose: Option<u32>, layout: Layout) -> u64 {
    match layout {
        Layout::Single => append(out, &dz_block::encode(org, data, transpose)),
        Layout::HeaderList { chunk } => {
            let (mut links, mut offsets) = (Vec::new(), Vec::new());
            for (i, part) in data.chunks(chunk).enumerate() {
                offsets.push((i * chunk) as u64);
                // Alternate transposed and plain blocks.
                links.push(append(
                    out,
                    &dz_block::encode(org, part, transpose.filter(|_| i % 2 == 0)),
                ));
            }
            let dl = append(out, &DataListBlock::new_variable(links, offsets).to_bytes().unwrap());
            let hl = HeaderListBlock {
                header: BlockHeader {
                    id: "##HL".into(),
                    reserved0: 0,
                    block_len: 40,
                    links_nr: 1,
                },
                first_dl: dl,
                flags: 0,
                zip_type: 1,
            };
            append(out, &hl.to_bytes().unwrap())
        }
        Layout::EqualList { chunk } => {
            let mut links = Vec::new();
            for part in data.chunks(chunk) {
                let at = append(out, &dz_block::encode(org, part, transpose));
                // Room for the block as if it were uncompressed.
                out.resize((at as usize + 24 + part.len()).max(out.len()), 0);
                links.push(at);
            }
            append(out, &DataListBlock::new_equal(links, chunk as u64).to_bytes().unwrap())
        }
    }
}

/// `src` with every data group and VLSD stream compressed; `layouts[g]` is
/// the layout of data group `g`'s records.
fn compress(src: &[u8], layouts: &[Layout]) -> Vec<u8> {
    let mut out = src.to_vec();
    let mut dg = u64_at(src, 64 + 24);
    let mut g = 0;
    while dg != 0 {
        let cg = u64_at(src, dg + 24 + 8);
        let record_size = u32_at(src, cg + 96) + u32_at(src, cg + 100);
        let data_link = dg + 24 + 16;
        let records = stream(src, u64_at(src, data_link));
        let at = append_compressed(&mut out, &records, *b"DT", Some(record_size), layouts[g]);
        out[data_link as usize..data_link as usize + 8].copy_from_slice(&at.to_le_bytes());
        // VLSD channels: their signal data, split mid-entry.
        let mut cn = u64_at(src, cg + 24 + 8);
        while cn != 0 {
            let links = header(src, cn).links_nr;
            let cn_type = src[(cn + 24 + 8 * links) as usize];
            let data_link = cn + 24 + 5 * 8;
            if cn_type == 1 && u64_at(src, data_link) != 0 {
                let sd = stream(src, u64_at(src, data_link));
                let at = append_compressed(&mut out, &sd, *b"SD", None, Layout::HeaderList { chunk: 10_007 });
                out[data_link as usize..data_link as usize + 8].copy_from_slice(&at.to_le_bytes());
            }
            cn = u64_at(src, cn + 24);
        }
        dg = u64_at(src, dg + 24);
        g += 1;
    }
    out
}

struct Fixture {
    plain: String,
    zipped: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.plain);
        let _ = std::fs::remove_file(&self.zipped);
    }
}

fn fixture(name: &str, layouts: &[Layout]) -> Fixture {
    let plain = tmp(&format!("{name}_plain.mf4"));
    let zipped = tmp(&format!("{name}_zipped.mf4"));
    write_source(&plain).unwrap();
    std::fs::write(&zipped, compress(&std::fs::read(&plain).unwrap(), layouts)).unwrap();
    Fixture { plain, zipped }
}

const CHANNELS: [(&str, &str); 6] = [
    ("Fast", "Time"),
    ("Fast", "Speed"),
    ("Fast", "Count"),
    ("Fast", "Label"),
    ("Slow", "Time"),
    ("Slow", "Temp"),
];

fn windows() -> Vec<ReadOptions> {
    vec![
        ReadOptions::new(),
        ReadOptions::new().records(0, 1),
        ReadOptions::new().records(1234, 5000),
        ReadOptions::new().records(RECORDS - 3, 3),
        ReadOptions::new().time(Some(37.123), Some(81.5)),
        ReadOptions::new().time(Some(199.9), None),
        ReadOptions::new().raw(true),
    ]
}

/// Every channel and window reads the same from `zipped` as from `plain`
/// (a window the plain file refuses — past a group's end — is refused too).
fn assert_same_reads(
    what: &str,
    zipped: &mut dyn FnMut(&str, &ReadOptions) -> Result<mf4_rs::Signal, MdfError>,
    plain: &Mdf,
) {
    for (group, name) in CHANNELS {
        for opts in windows() {
            let opts = opts.group(group);
            let got = zipped(name, &opts);
            let Ok(expected) = plain.read(name, &opts) else {
                assert!(got.is_err(), "{what}: {group}/{name} {opts:?} must be refused");
                continue;
            };
            let got = got.unwrap_or_else(|e| panic!("{what}: {group}/{name} {opts:?}: {e}"));
            assert_eq!(got.values, expected.values, "{what}: {group}/{name} {opts:?}");
            assert_eq!(got.timestamps, expected.timestamps, "{what}: {group}/{name} {opts:?}");
        }
    }
}

fn check_all_readers(fx: &Fixture) {
    let plain = Mdf::from_file(&fx.plain).unwrap();
    let mdf = Mdf::from_file(&fx.zipped).unwrap();
    assert_same_reads("Mdf", &mut |n, o| mdf.read(n, o), &plain);
    for (group, name) in CHANNELS {
        let opts = ReadOptions::new().group(group);
        assert_eq!(
            mdf.values(name, &opts).unwrap().len(),
            plain.values(name, &opts).unwrap().len()
        );
        let (a, b) = (
            mdf.time_range(name, group).unwrap(),
            plain.time_range(name, group).unwrap(),
        );
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
    }

    let bytes = std::fs::read(&fx.zipped).unwrap();
    let local = MdfIndex::from_file(&fx.zipped).unwrap();
    assert!(
        local
            .channel_groups
            .iter()
            .flat_map(|g| &g.data_blocks)
            .any(|b| b.is_compressed)
    );
    let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64).unwrap();
    let json = MdfIndex::from_json(&local.to_json().unwrap()).unwrap();
    for (what, index) in [
        ("local index", &local),
        ("range-reader index", &remote),
        ("JSON index", &json),
    ] {
        let mut reader = index.open(SliceRangeReader::new(bytes.clone()));
        assert_same_reads(what, &mut |n, o| reader.read(n, o), &plain);
        for (group, name) in CHANNELS {
            let opts = ReadOptions::new().group(group);
            let expected = plain.values(name, &opts).unwrap();
            let got = reader.values(name, &opts).unwrap();
            assert_eq!(got.len(), expected.len(), "{what} {name}");
            assert!(
                got.iter()
                    .zip(&expected)
                    .all(|(a, b)| a == b || (a.is_nan() && b.is_nan())),
                "{what} {name}"
            );
            let (a, b) = (
                reader.time_range(name, group).unwrap(),
                plain.time_range(name, group).unwrap(),
            );
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "{what} {name}");
        }
        // Byte ranges cannot express compressed data (an index that derived
        // an equal-length list's fragments never saw that they are ##DZ).
        if index.channel_groups[0].data_blocks.iter().any(|b| b.is_compressed) {
            assert!(index.byte_ranges("Speed", "Fast").is_err(), "{what}");
        }
    }
    // An index with a source reads too (the path the Python bindings take).
    let attached = MdfIndex::from_file(&fx.zipped).unwrap();
    assert_same_reads("index with source", &mut |n, o| attached.read(n, o), &plain);
    let many = attached
        .read_many(&["Speed", "Count", "Label"], &ReadOptions::new().group("Fast"))
        .unwrap();
    assert_eq!(
        many[2].values,
        plain.read("Label", &ReadOptions::new().group("Fast")).unwrap().values
    );
}

#[test]
fn header_lists_of_compressed_blocks_read_like_the_original() {
    // Chunks that end mid-record (record sizes 32 and 12 bytes).
    let fx = fixture(
        "hl",
        &[Layout::HeaderList { chunk: 40_001 }, Layout::HeaderList { chunk: 999 }],
    );
    check_all_readers(&fx);
}

#[test]
fn single_compressed_blocks_read_like_the_original() {
    let fx = fixture("single", &[Layout::Single, Layout::Single]);
    check_all_readers(&fx);
}

#[test]
fn equal_length_lists_of_compressed_blocks_read_like_the_original() {
    // An equal-length ##DL linked straight from the data group: a range
    // build derives its fragments without reading their headers (as if they
    // were uncompressed); reads must still find and inflate the ##DZ blocks.
    let fx = fixture(
        "equal",
        &[Layout::EqualList { chunk: 64_000 }, Layout::EqualList { chunk: 1_200 }],
    );
    let bytes = std::fs::read(&fx.zipped).unwrap();
    let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64).unwrap();
    assert!(
        remote.channel_groups[0].data_blocks.iter().all(|b| !b.is_compressed),
        "fixture must exercise derived fragment sizes"
    );
    check_all_readers(&fx);
}

#[test]
fn file_layout_describes_compressed_blocks() {
    let fx = fixture("layout", &[Layout::HeaderList { chunk: 40_001 }, Layout::Single]);
    let layout = Mdf::from_file(&fx.zipped).unwrap().file_layout().unwrap();
    let dz: Vec<_> = layout.blocks.iter().filter(|b| b.block_type == "##DZ").collect();
    assert!(dz.len() > 3);
    assert!(
        dz.iter()
            .any(|b| b.description.contains("##DT") && b.extra.as_deref().unwrap().contains("transposition"))
    );
    assert!(dz.iter().any(|b| b.description.contains("##SD")));
    assert!(layout.blocks.iter().any(|b| b.block_type == "##HL"));
}

#[test]
fn raw_slices_refuse_compressed_data() {
    let fx = fixture("raw", &[Layout::Single, Layout::Single]);
    let mdf = Mdf::from_file(&fx.zipped).unwrap();
    let group = &mdf.channel_groups()[0];
    let mmap = group.mmap();
    let err = group.raw_data_group().data_blocks(mmap).unwrap_err().to_string();
    assert!(err.contains("compressed"), "{err}");
    let raw = &group.raw_channel_group().raw_channels[1];
    let err = raw
        .records(group.raw_data_group(), group.raw_channel_group(), mmap)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("compressed"), "{err}");
}

#[test]
fn cut_merge_and_column_conversion_inflate_compressed_input() {
    let fx = fixture("tools", &[Layout::HeaderList { chunk: 40_001 }, Layout::Single]);
    let plain = Mdf::from_file(&fx.plain).unwrap();

    let cut_plain = tmp("cut_plain.mf4");
    let cut_zipped = tmp("cut_zipped.mf4");
    mf4_rs::cut_mdf_by_time(&fx.plain, &cut_plain, 12.5, 77.25).unwrap();
    mf4_rs::cut_mdf_by_time(&fx.zipped, &cut_zipped, 12.5, 77.25).unwrap();
    let (a, b) = (
        Mdf::from_file(&cut_plain).unwrap(),
        Mdf::from_file(&cut_zipped).unwrap(),
    );
    assert_same_reads("cut", &mut |n, o| b.read(n, o), &a);
    assert_eq!(
        b.read("Label", &ReadOptions::new().group("Fast")).unwrap().values,
        a.read("Label", &ReadOptions::new().group("Fast")).unwrap().values
    );

    let merged_plain = tmp("merged_plain.mf4");
    let merged_zipped = tmp("merged_zipped.mf4");
    mf4_rs::merge_files(&merged_plain, &fx.plain, &fx.plain).unwrap();
    mf4_rs::merge_files(&merged_zipped, &fx.zipped, &fx.zipped).unwrap();
    let (a, b) = (
        Mdf::from_file(&merged_plain).unwrap(),
        Mdf::from_file(&merged_zipped).unwrap(),
    );
    for (group, name) in CHANNELS {
        let opts = ReadOptions::new().group(group);
        assert_eq!(
            b.read(name, &opts).unwrap().values,
            a.read(name, &opts).unwrap().values,
            "merge {name}"
        );
    }

    let options = mf4_rs::ColumnOptions::default();
    let (col, report) =
        mf4_rs::column::to_column_oriented_bytes(&std::fs::read(&fx.zipped).unwrap(), &options).unwrap();
    assert!(report.skipped_channels.is_empty(), "{:?}", report.skipped_channels);
    let col = Mdf::from_bytes(col).unwrap();
    for (group, name) in CHANNELS {
        let opts = ReadOptions::new().group(group);
        let (x, y) = (col.read(name, &opts).unwrap(), plain.read(name, &opts).unwrap());
        assert_eq!(x.values, y.values, "column {name}");
        assert_eq!(x.timestamps, y.timestamps, "column {name}");
    }
    for p in [cut_plain, cut_zipped, merged_plain, merged_zipped] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn corrupt_compressed_blocks_fail_cleanly() {
    let fx = fixture("corrupt", &[Layout::Single, Layout::Single]);
    let mut bytes = std::fs::read(&fx.zipped).unwrap();
    // Flip bytes inside the first group's compressed records.
    let dg = u64_at(&bytes, 64 + 24);
    let dz = u64_at(&bytes, dg + 24 + 16) as usize;
    for b in &mut bytes[dz + 60..dz + 80] {
        *b ^= 0x5a;
    }
    let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
    assert!(mdf.read("Speed", &ReadOptions::new().group("Fast")).is_err());
    assert!(
        mdf.read("Temp", &ReadOptions::new().group("Slow")).is_ok(),
        "other groups stay readable"
    );
    let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
    let mut reader = index.open(SliceRangeReader::new(bytes.clone()));
    assert!(reader.read("Speed", &ReadOptions::new().group("Fast")).is_err());
    assert!(
        reader
            .read("Speed", &ReadOptions::new().group("Fast").records(5, 5))
            .is_err()
    );

    // A way of compressing this crate does not know: not a damaged file.
    let mut bytes = std::fs::read(&fx.zipped).unwrap();
    bytes[dz + 26] = 9;
    let group = ReadOptions::new().group("Fast");
    let from_file = Mdf::from_bytes(bytes.clone())
        .unwrap()
        .read("Speed", &group)
        .unwrap_err();
    let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
    let from_index = index
        .open(SliceRangeReader::new(bytes))
        .read("Speed", &group)
        .unwrap_err();
    for error in [from_file, from_index] {
        assert!(matches!(error, MdfError::Unsupported(_)), "{error:?}");
        assert_eq!(error.to_string().matches("Not supported").count(), 1, "{error}");
    }

    // A declared original size that does not match what the block inflates to.
    let mut bytes = std::fs::read(&fx.zipped).unwrap();
    let declared = u64_at(&bytes, dz as u64 + 32);
    bytes[dz + 32..dz + 40].copy_from_slice(&(declared + 32).to_le_bytes());
    let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
    assert!(mdf.read("Speed", &ReadOptions::new().group("Fast")).is_err());
}

#[test]
fn index_json_records_inflated_sizes() {
    let fx = fixture("json", &[Layout::Single, Layout::Single]);
    let index = MdfIndex::from_file(&fx.zipped).unwrap();
    let json = index.to_json().unwrap();
    assert!(json.contains("\"uncompressed_size\""));
    // An index written before the field existed cannot place the records of
    // a compressed block: it asks for a rebuild instead of misreading.
    let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
    for g in v["channel_groups"].as_array_mut().unwrap() {
        for b in g["data_blocks"].as_array_mut().unwrap() {
            b.as_object_mut().unwrap().remove("uncompressed_size");
        }
    }
    let mut old = MdfIndex::from_json(&v.to_string()).unwrap();
    old.set_source(fx.zipped.as_str());
    let err = old
        .read("Speed", &ReadOptions::new().group("Fast"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("rebuild the index"), "{err}");
}

/// Blocks large enough to be inflated several at a time on several cores.
#[test]
fn large_blocks_inflated_together_read_like_the_original() {
    let small = Layout::HeaderList { chunk: 999 };
    let fx = fixture("together", &[Layout::HeaderList { chunk: 130_003 }, small]);
    check_all_readers(&fx);

    // A damaged block among them is an error for every whole read, and does
    // not affect a window that ends before it.
    let mut bytes = std::fs::read(&fx.zipped).unwrap();
    let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
    let block = &index.channel_groups[0].data_blocks[3];
    let from = (block.file_offset + 48 + 100) as usize;
    bytes[from..from + 200].fill(0xFF);
    let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
    let mut reader = index.open(SliceRangeReader::new(bytes));
    let error = mdf.read("Speed", None).unwrap_err().to_string();
    assert!(error.contains("compressed data block"), "{error}");
    let error = reader.read("Speed", None).unwrap_err().to_string();
    assert!(error.contains("compressed data block"), "{error}");
    let before = ReadOptions::new().records(0, 12_000);
    assert_eq!(mdf.read("Speed", &before).unwrap().values.len(), 12_000);
    assert_eq!(reader.read("Speed", &before).unwrap().values.len(), 12_000);
}

/// Counts what is read. Refuses a range past the end, like many sources, with
/// an error that does not tell the size.
struct Counted {
    inner: SliceRangeReader,
    size: u64,
    requests: std::rc::Rc<std::cell::RefCell<Vec<(u64, u64)>>>,
}

type Requests = std::rc::Rc<std::cell::RefCell<Vec<(u64, u64)>>>;

fn counted(bytes: &[u8]) -> (Counted, Requests) {
    let requests = Requests::default();
    let reader = Counted {
        inner: SliceRangeReader::new(bytes.to_vec()),
        size: bytes.len() as u64,
        requests: requests.clone(),
    };
    (reader, requests)
}

impl ByteRangeReader for Counted {
    type Error = MdfError;

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        self.requests.borrow_mut().push((offset, length));
        if offset + length > self.size {
            return Err(MdfError::IOError(std::io::Error::other("refused")));
        }
        self.inner.read_range(offset, length)
    }
}

/// The channels of a group and its time axis are in the same bytes: these are
/// fetched once, however many of them are read.
#[test]
fn whole_reads_fetch_a_group_once() {
    let fx = fixture("once", &[Layout::HeaderList { chunk: 50_000 }; 2]);
    for file in [&fx.plain, &fx.zipped] {
        let bytes = std::fs::read(file).unwrap();
        let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
        let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
        let block_bytes: u64 = index.channel_groups[0].data_blocks.iter().map(|b| b.size).sum();
        for names in [
            &["Speed"][..],
            &["Speed", "Count", "Speed"],
            &["Time", "Count", "Speed"],
            &["Count", "Time"],
            &["Time"],
        ] {
            for raw in [false, true] {
                let (reader, requests) = counted(&bytes);
                let options = ReadOptions::default().group("Fast").raw(raw);
                let signals = index.open(reader).read_many(names, &options).unwrap();
                let expected = mdf.read_many(names, &options).unwrap();
                assert_eq!(format!("{signals:?}"), format!("{expected:?}"));
                let fetched: u64 = requests.borrow().iter().map(|r| r.1).sum();
                assert!(fetched < block_bytes + 2000, "{names:?}: {fetched} of {block_bytes}");
            }
        }
        // Other groups and signal data in the same call.
        let names = ["Label", "Temp", "Count", "Speed"];
        let (reader, _) = counted(&bytes);
        let signals = index.open(reader).read_many(&names, None).unwrap();
        assert_eq!(
            format!("{signals:?}"),
            format!("{:?}", mdf.read_many(&names, None).unwrap())
        );
    }
}

/// A time window is searched in a few blocks, each of which is fetched for
/// many probes in turn.
#[test]
fn a_time_window_does_not_fetch_a_compressed_block_for_every_probe() {
    let fx = fixture("probes", &[Layout::HeaderList { chunk: 50_000 }; 2]);
    let bytes = std::fs::read(&fx.zipped).unwrap();
    let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
    let options = ReadOptions::default().group("Fast").time(Some(50.0), Some(50.5));
    let (reader, requests) = counted(&bytes);
    let signal = index.open(reader).read("Speed", &options).unwrap();
    assert_eq!(signal.len(), 51);
    let mut large: Vec<_> = requests.borrow().iter().copied().filter(|r| r.1 >= 4096).collect();
    let fetches = large.len();
    large.sort_unstable();
    large.dedup();
    assert!(
        fetches <= 2 * large.len() + 2,
        "{fetches} fetches of {} blocks",
        large.len()
    );
}

#[test]
fn an_index_build_does_not_fetch_a_chunk_again() {
    let fx = fixture("chunks", &[Layout::HeaderList { chunk: 50_000 }; 2]);
    let bytes = std::fs::read(&fx.zipped).unwrap();
    let (reader, requests) = counted(&bytes);
    let mut cached = CachingRangeReader::with_chunk_size(reader, 64 << 10);
    MdfIndex::from_range_reader(&mut cached, bytes.len() as u64).unwrap();
    let requests = requests.borrow();
    assert!(requests.iter().all(|(at, n)| at + n <= bytes.len() as u64));
    assert!(requests.len() <= bytes.len().div_ceil(64 << 10), "{}", requests.len());
}
