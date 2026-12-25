//! Corrupt files must give errors: never a panic, a stack overflow, an
//! endless loop or an allocation out of proportion to the file. `Mdf` and
//! `MdfIndex` must also agree on what is left.

mod common;

use common::{put_u64, tmp};
use std::panic::catch_unwind;

use mf4_rs::DataType;
use mf4_rs::MdfError;
use mf4_rs::block_layout::FileLayout;
use mf4_rs::column::to_column_oriented_bytes;
use mf4_rs::cut::cut_mdf_by_time;
use mf4_rs::index::{ByteRangeReader, CachingRangeReader, SliceRangeReader};
use mf4_rs::merge::merge_files;
use mf4_rs::{DecodedValue, Mdf, MdfIndex, MdfWriter, ReadOptions, Signal};

/// A file built block by block.
struct File(Vec<u8>);

impl File {
    fn new() -> Self {
        let mut bytes = b"MDF     4.10    test    \0\0\0\0\x9a\x01".to_vec();
        bytes.resize(64, 0);
        let mut file = File(bytes);
        file.block(b"##HD", &[0; 6], &[0; 32]);
        file
    }

    fn block(&mut self, id: &[u8; 4], links: &[u64], data: &[u8]) -> u64 {
        self.0.resize(self.0.len().next_multiple_of(8), 0);
        let addr = self.0.len() as u64;
        self.0.extend_from_slice(id);
        self.0.extend([0; 4]);
        self.0
            .extend((24 + links.len() as u64 * 8 + data.len() as u64).to_le_bytes());
        self.0.extend((links.len() as u64).to_le_bytes());
        links.iter().for_each(|l| self.0.extend(l.to_le_bytes()));
        self.0.extend_from_slice(data);
        addr
    }

    fn text(&mut self, text: &str) -> u64 {
        self.block(b"##TX", &[], format!("{text}\0").as_bytes())
    }

    fn set(&mut self, at: u64, value: u64) {
        self.0[at as usize..at as usize + 8].copy_from_slice(&value.to_le_bytes());
    }

    /// `links`: next channel, `##CA`, conversion.
    fn channel(&mut self, name: &str, kind: (u8, u8), bits: u32, links: [u64; 3]) -> u64 {
        let name = self.text(name);
        let mut data = vec![kind.0, kind.1, 0, 0, 0, 0, 0, 0];
        data.extend(bits.to_le_bytes());
        data.resize(72, 0);
        self.block(b"##CN", &[links[0], links[1], name, 0, links[2], 0, 0, 0], &data)
    }

    /// The `##CG` of a one-group `##DG` with the record count `cycles`.
    fn group(&mut self, channel: u64, data: u64, cycles: u64, record: u32) -> u64 {
        let mut fixed = vec![0; 8];
        fixed.extend(cycles.to_le_bytes());
        fixed.extend([0; 8]);
        fixed.extend(record.to_le_bytes());
        fixed.extend([0; 4]);
        let cg = self.block(b"##CG", &[0, channel, 0, 0, 0, 0], &fixed);
        let dg = self.block(b"##DG", &[0, cg, data, 0], &[0; 8]);
        self.set(64 + 24, dg);
        cg
    }
}

/// `##CC` data: type, reference and value counts, then the values.
fn conversion(kind: u8, refs: u16, values: &[f64]) -> Vec<u8> {
    let mut data = vec![kind, 0, 0, 0];
    data.extend(refs.to_le_bytes());
    data.extend((values.len() as u16).to_le_bytes());
    data.extend([0; 16]);
    values.iter().for_each(|v| data.extend(v.to_le_bytes()));
    data
}

fn index_values(bytes: &[u8], index: &MdfIndex, name: &str) -> Result<Vec<f64>, MdfError> {
    index.open(SliceRangeReader::new(bytes.to_vec())).values(name, None)
}

/// `values` of `name` through `Mdf` and every kind of index build.
fn all_values(bytes: &[u8], name: &str) -> Vec<Result<Vec<f64>, MdfError>> {
    let ranged = |b: &[u8]| MdfIndex::from_range_reader(&mut SliceRangeReader::new(b.to_vec()), b.len() as u64);
    vec![
        Mdf::from_bytes(bytes.to_vec()).and_then(|m| m.values(name, None)),
        MdfIndex::from_bytes(bytes.to_vec()).and_then(|i| index_values(bytes, &i, name)),
        ranged(bytes).and_then(|i| index_values(bytes, &i, name)),
    ]
}

/// Eight records of channel `A` (one byte each) with the conversion at `cc`.
fn converted(mut file: File, cc: u64) -> Vec<u8> {
    let cn = file.channel("A", (0, 0), 8, [0, 0, cc]);
    let dt = file.block(b"##DT", &[], &[1; 8]);
    file.group(cn, dt, 8, 1);
    file.0
}

/// Cut, merge and column-convert `bytes`; only the way they fail matters.
fn rewrite(bytes: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    let path = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    std::fs::write(path("in"), bytes).unwrap();
    let _ = cut_mdf_by_time(&path("in"), &path("cut"), 0.1, 0.3);
    let _ = merge_files(&path("merged"), &path("in"), &path("in"));
    let _ = to_column_oriented_bytes(bytes, &Default::default());
}

#[test]
fn a_conversion_referring_to_itself_is_an_error() {
    let mut file = File::new();
    let cc = file.block(b"##CC", &[0; 6], &conversion(7, 2, &[5.0]));
    file.set(cc + 24 + 5 * 8, cc); // the default
    let bytes = converted(file, cc);
    for result in all_values(&bytes, "A") {
        assert!(
            matches!(result, Err(MdfError::ConversionChainCycle { .. })),
            "{result:?}"
        );
    }
    // Raw values need no conversion.
    let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
    assert_eq!(mdf.read("A", &ReadOptions::new().raw(true)).unwrap().values.len(), 8);
    assert!(FileLayout::from_bytes(&bytes).is_ok());
    rewrite(&bytes);
}

#[test]
fn conversions_sharing_references_are_not_expanded_without_limit() {
    let mut file = File::new();
    let mut next = file.text("leaf");
    for _ in 0..12 {
        next = file.block(
            b"##CC",
            &[&[0; 4][..], &[next; 8]].concat(),
            &conversion(7, 8, &[0.0; 8]),
        );
    }
    let bytes = converted(file, next);
    for result in all_values(&bytes, "A") {
        assert!(result.unwrap_err().to_string().contains("too much data"));
    }
    rewrite(&bytes);
}

#[test]
fn deep_conversion_chains_do_not_overflow_the_stack() {
    let mut file = File::new();
    let mut next = 0;
    for _ in 0..20_000 {
        next = file.block(b"##CC", &[0, 0, 0, 0, 0, next], &conversion(7, 2, &[5.0]));
    }
    let bytes = converted(file, next);
    for result in all_values(&bytes, "A") {
        assert!(result.is_err());
    }
    let _ = FileLayout::from_bytes(&bytes);
    rewrite(&bytes);
}

#[test]
fn addresses_and_lengths_near_the_maximum_are_errors() {
    let mut file = File::new();
    let cc = file.block(b"##CC", &[0; 4], &conversion(1, 0, &[0.0, 2.0]));
    let bytes = converted(file, cc);
    assert_eq!(all_values(&bytes, "A").pop().unwrap().unwrap(), [2.0; 8]);
    // Every 8-byte word that is a link, a length or a link count.
    for at in (64..bytes.len() - 8).step_by(8) {
        for value in [u64::MAX, u64::MAX - 23, i64::MAX as u64, bytes.len() as u64 - 8] {
            let mut corrupt = bytes.clone();
            corrupt[at..at + 8].copy_from_slice(&value.to_le_bytes());
            all_values(&corrupt, "A");
            let _ = FileLayout::from_bytes(&corrupt).map(|l| l.to_json());
            if at % 32 == 0 {
                rewrite(&corrupt);
            }
        }
    }
}

#[test]
fn the_record_count_comes_from_the_stored_data() {
    // The group's cycle count is wrong (0: a recording never finalized).
    for cycles in [0, 3, 8, u64::MAX] {
        let mut file = File::new();
        let value = file.channel("A", (0, 0), 8, [0; 3]);
        let time = file.channel("t", (3, 1), 0, [value, 0, 0]);
        let dt = file.block(b"##DT", &[], &[1; 8]);
        file.group(time, dt, cycles, 1);
        let bytes = file.0;
        for name in ["A", "t"] {
            for result in all_values(&bytes, name) {
                assert_eq!(result.unwrap().len(), 8, "{name}, {cycles} cycles");
            }
        }
        let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
        let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
        let mut reader = index.open(SliceRangeReader::new(bytes));
        for options in [
            ReadOptions::new().time(Some(2.0), Some(4.0)),
            ReadOptions::new().records(2, 3),
        ] {
            let (a, b) = (mdf.read("A", &options).unwrap(), reader.read("A", &options).unwrap());
            assert_eq!((a.timestamps.as_slice(), a.values.len()), (&[2.0, 3.0, 4.0][..], 3));
            assert!(same(&a, &b), "{a:?}\n{b:?}");
        }
        let range = mdf.time_range("A", None).unwrap();
        assert_eq!(range.as_ref().map(|r| (r.start, r.end)), Some((0.0, 7.0)));
        assert_eq!(range, reader.time_range("A", None).unwrap());
    }
}

#[test]
fn a_virtual_channel_cannot_claim_unlimited_records() {
    let file = |cycles| {
        let mut file = File::new();
        let time = file.channel("t", (3, 1), 0, [0; 3]);
        file.group(time, 0, cycles, 0);
        file.0
    };
    for result in all_values(&file(1000), "t") {
        assert_eq!(result.unwrap().len(), 1000);
    }
    let bytes = file(1 << 40);
    for result in all_values(&bytes, "t") {
        assert!(result.unwrap_err().to_string().contains("record windows"));
    }
    // Windows still work.
    let options = ReadOptions::new().records(1 << 39, 2);
    let mdf = Mdf::from_bytes(bytes.clone()).unwrap().read("t", &options).unwrap();
    let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
    assert!(same(
        &mdf,
        &index
            .open(SliceRangeReader::new(bytes.clone()))
            .read("t", &options)
            .unwrap()
    ));
    assert_eq!(mdf.values.len(), 2);
    rewrite(&bytes);
}

#[test]
fn array_channels_have_a_limit_per_file() {
    // 100 channels share one array of 65,536 elements; 16 KB in total.
    let mut file = File::new();
    let mut ca = vec![0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
    ca.extend(65_536u64.to_le_bytes());
    let ca = file.block(b"##CA", &[0], &ca);
    let mut next = 0;
    for _ in 0..100 {
        next = file.channel("A", (0, 0), 8, [next, ca, 0]);
    }
    file.group(next, 0, 0, 65_536);
    let count = Mdf::from_bytes(file.0.clone()).unwrap().channel_names().unwrap().len();
    // 2^20 elements, i.e. 16 arrays; the others stay one channel each.
    assert_eq!(count, 16 * 65_536 + 84);
    let index = MdfIndex::from_bytes(file.0.clone()).unwrap();
    assert_eq!(index.channel_groups[0].channels.len(), count);
}

/// An array whose elements all have record bytes of their own is expanded
/// however large it is: the file stores every element.
#[test]
fn large_stored_arrays_are_expanded() {
    let mut file = File::new();
    let (dims, count) = (512u64, 5);
    let record = (dims * dims) as u32 * count;
    // ca_type, storage, ndim, flags, byte offset base, invalidation base, sizes.
    let mut ca = vec![0, 0, 2, 0, 0, 0, 0, 0];
    ca.extend(1i32.to_le_bytes());
    ca.extend(0u32.to_le_bytes());
    ca.extend(256u64.to_le_bytes());
    ca.extend(256u64.to_le_bytes());
    let ca = file.block(b"##CA", &[0], &ca);
    let mut next = 0;
    for i in 0..count {
        next = file.channel(&format!("M{i}"), (0, 0), 8, [next, ca, 0]);
        // cn_byte_offset
        let at = next as usize + 24 + 64 + 4;
        file.0[at..at + 4].copy_from_slice(&(i * 65536).to_le_bytes());
    }
    let dt = file.block(b"##DT", &[], &vec![7; record as usize]);
    file.group(next, dt, 1, record);
    let mdf = Mdf::from_bytes(file.0).unwrap();
    assert_eq!(mdf.groups().unwrap()[0].channels.len(), count as usize * 65536);
}

/// Channels sharing one long text or conversion do not each get a copy
/// without limit.
#[test]
fn metadata_shared_by_many_channels_is_not_copied_without_limit() {
    let shared = |text: bool| {
        let mut file = File::new();
        let long = file.text(&"u".repeat(1 << 20));
        let cc = file.block(b"##CC", &[0, 0, 0, 0], &conversion(4, 0, &vec![1.0; 65534]));
        let mut next = 0;
        for i in 0..2000 {
            next = file.channel(&format!("C{i}"), (0, 0), 8, [next, 0, if text { 0 } else { cc }]);
            if text {
                file.set(next + 24 + 6 * 8, long); // cn_md_unit
            }
        }
        let dt = file.block(b"##DT", &[], &[1; 8]);
        file.group(next, dt, 8, 1);
        file.0
    };
    // Texts: an index holds them all, so it is refused. `Mdf` reads them on demand.
    let texts = shared(true);
    let all = all_values(&texts, "C7");
    assert_eq!(all[0].as_ref().unwrap(), &[1.0; 8]);
    assert!(all[1].is_err() && all[2].is_err());
    // Conversions: loaded when the channel is read.
    for values in all_values(&shared(false), "C7") {
        assert_eq!(values.unwrap(), [1.0; 8]);
    }
}

/// Data groups may list the same channel group (its data follows from the
/// group listing it), but not so many of them that they fill the memory.
#[test]
fn groups_sharing_channels_are_not_copied_without_limit() {
    let shared = |channels: usize, groups: usize| {
        let mut file = File::new();
        let mut next = 0;
        for _ in 0..channels {
            next = file.channel("c", (0, 0), 8, [next, 0, 0]);
        }
        let dt = file.block(b"##DT", &[], &[1; 8]);
        let cg = file.group(next, dt, 8, 1);
        let mut dg = 0;
        for _ in 0..groups {
            dg = file.block(b"##DG", &[dg, cg, dt, 0], &[0; 8]);
        }
        file.set(64 + 24, dg);
        file.0
    };
    for values in all_values(&shared(3, 4), "c") {
        assert_eq!(values.unwrap(), [1.0; 8]);
    }
    for values in all_values(&shared(2000, 2000), "c") {
        assert!(values.unwrap_err().to_string().contains("share"));
    }
}

/// An index of `file` is refused, and its layout does not fill the memory.
fn refused(file: &File) {
    let bytes = &file.0;
    let ranged = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64);
    let local = MdfIndex::from_bytes(bytes.clone());
    for index in [local, ranged] {
        assert!(index.and_then(|index| index.groups()).is_err());
    }
    let _ = FileLayout::from_bytes(bytes);
}

#[test]
fn texts_shared_by_many_groups_are_not_copied_without_limit() {
    // 1,500 groups named by one text of 1 MB.
    let mut file = File::new();
    let channel = file.channel("c", (0, 0), 8, [0; 3]);
    let long = file.text(&"u".repeat(1 << 20));
    let mut dg = 0;
    for _ in 0..1500 {
        let cg = file.group(channel, 0, 0, 1);
        file.set(cg + 24 + 2 * 8, long);
        dg = file.block(b"##DG", &[dg, cg, 0, 0], &[0; 8]);
    }
    file.set(64 + 24, dg);
    refused(&file);
    assert!(Mdf::from_bytes(file.0).unwrap().groups().is_err());
}

#[test]
fn a_source_shared_by_many_channels_is_not_copied_without_limit() {
    // 1,500 channels with one source whose path is 1 MB long.
    let mut file = File::new();
    let long = file.text(&"u".repeat(1 << 20));
    let source = file.block(b"##SI", &[0, long, 0], &[0; 8]);
    let mut channel = 0;
    for _ in 0..1500 {
        channel = file.channel("c", (0, 0), 8, [channel, 0, 0]);
        file.set(channel + 24 + 3 * 8, source);
    }
    file.group(channel, 0, 0, 1);
    refused(&file);
    assert!(Mdf::from_bytes(file.0).unwrap().groups().is_err());
}

#[test]
fn a_block_list_shared_by_many_groups_is_not_copied_without_limit() {
    // 1,500 groups sharing a list of 30,000 data blocks.
    let mut file = File::new();
    let channel = file.channel("c", (0, 0), 8, [0; 3]);
    let mut links = vec![0];
    links.extend((0..30_000).map(|_| file.block(b"##DT", &[], &[0; 8])));
    let mut fixed = vec![0; 4];
    fixed.extend(30_000u32.to_le_bytes());
    (0..30_000u64).for_each(|i| fixed.extend((i * 8).to_le_bytes()));
    let list = file.block(b"##DL", &links, &fixed);
    let mut dg = 0;
    for _ in 0..1500 {
        let cg = file.group(channel, 0, 240_000, 1);
        dg = file.block(b"##DG", &[dg, cg, list, 0], &[0; 8]);
    }
    file.set(64 + 24, dg);
    refused(&file);
}

/// A reader for remote files is not asked for bytes past the end of the file,
/// whatever lengths the file states.
#[test]
fn a_range_reader_never_reads_past_the_end() {
    struct Strict(Vec<u8>);
    impl ByteRangeReader for Strict {
        type Error = MdfError;
        fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
            let end = offset.checked_add(length).filter(|&end| end <= self.0.len() as u64);
            let end = end.unwrap_or_else(|| panic!("asked for {length} bytes at {offset}"));
            Ok(self.0[offset as usize..end as usize].to_vec())
        }
    }
    let bytes = converted(File::new(), 0);
    let text = bytes.windows(4).position(|w| w == b"##TX").unwrap() as u64;
    for length in [1 << 20, 1 << 40, u64::MAX] {
        let mut file = File(bytes.clone());
        file.set(text + 8, length);
        let size = file.0.len() as u64;
        assert!(MdfIndex::from_range_reader(&mut Strict(file.0.clone()), size).is_err());
        let mut cached = CachingRangeReader::with_chunk_size(SliceRangeReader::new(file.0), 64);
        cached.set_known_size(size);
        assert!(cached.read_range(text, length).is_err());
    }
}

/// Blocks shorter than their own header, and a broken conversion, are treated
/// alike however the file is opened.
#[test]
fn short_blocks_and_broken_conversions_give_the_same_result() {
    let mut file = File::new();
    let cc = file.block(b"##CC", &[0, 0, 0, 0], &conversion(4, 0, &[1.0, 2.0]));
    let good = converted(file, cc);
    let find = |id: &[u8]| good.windows(4).position(|w| w == id).unwrap() as u64;
    for (id, readable) in [(b"##TX", true), (b"##DT", false), (b"##CC", false)] {
        let mut file = File(good.clone());
        file.set(find(id) + 8, 8);
        let name = if readable { "" } else { "A" };
        let all: Vec<_> = all_values(&file.0, name).into_iter().map(|v| v.ok()).collect();
        assert!(all.iter().all(|v| *v == all[0]), "{id:?}: {all:?}");
        assert_eq!(all[0].is_some(), readable, "{id:?}");
    }
    // A broken conversion leaves the file's other channels readable.
    let mut file = File(good.clone());
    file.set(find(b"##CC") + 8, 8);
    assert!(Mdf::from_bytes(file.0).is_ok());
}

/// The inflated length in a `##DZ` header is a claim, not stored data.
#[test]
fn a_compressed_block_cannot_confirm_any_record_count() {
    let mut file = File::new();
    let time = file.channel("T", (3, 1), 0, [0; 3]);
    let mut dz = b"DT\0\0\0\0\0\0".to_vec();
    dz.extend((1u64 << 40).to_le_bytes());
    dz.extend(8u64.to_le_bytes());
    dz.extend([0; 8]);
    let dz = file.block(b"##DZ", &[], &dz);
    file.group(time, dz, 1 << 40, 1);
    for values in all_values(&file.0, "T") {
        assert!(values.is_err());
    }
}

/// The time axis is as long as the values when the cycle count of an
/// equal-length list is too small.
#[test]
fn a_virtual_axis_follows_the_values() {
    let mut file = File::new();
    let blocks: Vec<u64> = (0..4).map(|_| file.block(b"##DT", &[], &[5; 10])).collect();
    let mut dl = vec![1, 0, 0, 0];
    dl.extend(4u32.to_le_bytes());
    dl.extend(10u64.to_le_bytes());
    let dl = file.block(b"##DL", &[&[0], &blocks[..]].concat(), &dl);
    let value = file.channel("V", (0, 0), 8, [0; 3]);
    let time = file.channel("T", (3, 1), 0, [value, 0, 0]);
    file.group(time, dl, 35, 1);
    let ranged = MdfIndex::from_range_reader(&mut SliceRangeReader::new(file.0.clone()), file.0.len() as u64).unwrap();
    let signal = ranged
        .open(SliceRangeReader::new(file.0.clone()))
        .read("V", None)
        .unwrap();
    assert_eq!(signal.values.len(), 40);
    assert_eq!(
        signal.timestamps,
        Mdf::from_bytes(file.0).unwrap().read("V", None).unwrap().timestamps
    );
}

#[test]
fn an_unknown_file_size_checks_nothing() {
    let bytes = sample();
    let size_unknown = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), 0).unwrap();
    let known = MdfIndex::from_bytes(bytes).unwrap();
    assert_eq!(size_unknown.groups().unwrap(), known.groups().unwrap());
}

#[test]
fn data_blocks_listed_repeatedly_are_refused() {
    let mut file = File::new();
    let cn = file.channel("A", (0, 0), 8, [0; 3]);
    let dt = file.block(b"##DT", &[], &[1; 4096]);
    let mut dl = vec![0; 8];
    dl[4..].copy_from_slice(&1000u32.to_le_bytes());
    dl.resize(8 + 8 * 1000, 0);
    let list = file.block(b"##DL", &[&[0][..], &[dt; 1000]].concat(), &dl);
    file.group(cn, list, 4_096_000, 1);
    for result in all_values(&file.0, "A") {
        assert!(result.unwrap_err().to_string().contains("listed repeatedly"));
    }
    assert!(to_column_oriented_bytes(&file.0, &Default::default()).is_err());
}

/// Every group gets a copy of its data, so sharing it would make a file of
/// any size out of a small one.
#[test]
fn groups_sharing_data_blocks_are_not_copied_without_limit() {
    let mut file = File::new();
    let dt = file.block(b"##DT", &[], &vec![1; 1 << 20]);
    let mut previous = 0;
    for _ in 0..300 {
        let cn = file.channel("A", (0, 0), 8, [0; 3]);
        let cg = file.group(cn, dt, 1 << 20, 1);
        let dg = (cg + 104).next_multiple_of(8);
        file.set(dg + 24, previous);
        previous = dg;
    }
    let mdf = Mdf::from_bytes(file.0.clone()).unwrap();
    assert_eq!(mdf.channel_groups().len(), 300);
    let dir = std::env::temp_dir().join(format!("mf4_shared_data_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
    std::fs::write(path("in.mf4"), &file.0).unwrap();
    for result in [
        cut_mdf_by_time(&path("in.mf4"), &path("out.mf4"), 0.0, 1.0),
        merge_files(&path("out.mf4"), &path("in.mf4"), &path("in.mf4")),
        to_column_oriented_bytes(&file.0, &Default::default()).map(|_| ()),
    ] {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("share more data blocks"), "{error}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Groups that say they have many records of virtual channels, and store none,
/// share one limit per file, as every record is written.
#[test]
fn virtual_groups_do_not_make_an_output_of_any_size() {
    let mut file = File::new();
    let mut dg = 0;
    for _ in 0..3 {
        let time = file.channel("t", (3, 1), 0, [0; 3]);
        let cg = file.group(time, 0, 1 << 23, 0);
        dg = file.block(b"##DG", &[dg, cg, 0, 0], &[0; 8]);
    }
    file.set(64 + 24, dg);
    let dir = tempfile::tempdir().unwrap();
    let path = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    std::fs::write(path("in"), &file.0).unwrap();
    let error = cut_mdf_by_time(&path("in"), &path("cut"), -1.0, 0.0).unwrap_err();
    assert!(error.to_string().contains("refusing"), "{error}");
    assert!(!dir.path().join("cut").exists());
}

#[test]
fn a_forged_length_does_not_size_the_column_output() {
    let mut file = File::new();
    let cn = file.channel("A", (0, 0), 8, [0; 3]);
    let dt = file.block(b"##DT", &[], &[1; 64]);
    file.group(cn, dt, 64, 1);
    file.set(dt + 8, 1 << 40);
    assert!(to_column_oriented_bytes(&file.0, &Default::default()).is_err());
}

/// Channels that share bytes get a copy each in a column file.
#[test]
fn channels_sharing_data_are_not_converted_without_limit() {
    // 5,000 channels with the same 1 MB of signal data.
    let mut file = File::new();
    let mut entry = (1u32 << 20).to_le_bytes().to_vec();
    entry.resize(4 + (1 << 20), b'x');
    let signal = file.block(b"##SD", &[], &entry);
    let mut channel = 0;
    for _ in 0..5000 {
        channel = file.channel("c", (1, 0), 64, [channel, 0, 0]);
        file.set(channel + 24 + 5 * 8, signal);
        file.0[channel as usize + 24 + 64 + 2] = 6; // text
    }
    let data = file.block(b"##DT", &[], &[0; 8]);
    file.group(channel, data, 1, 8);
    let error = to_column_oriented_bytes(&file.0, &Default::default()).unwrap_err();
    assert!(error.to_string().contains("share more data"), "{error}");
}

#[test]
fn overlapping_metadata_is_not_copied_without_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    // Attachments 96 bytes apart, each reaching to the end of the file.
    let mut attachments = File::new();
    let ats: Vec<u64> = (0..4000)
        .map(|_| attachments.block(b"##AT", &[0; 4], &[0; 40]))
        .collect();
    let end = attachments.0.len() as u64;
    for (i, &at) in ats.iter().enumerate() {
        attachments.set(at + 8, end - at);
        attachments.set(at + 24, ats.get(i + 1).copied().unwrap_or(0));
        attachments.0[at as usize + 56] = 1; // embedded
        attachments.set(at + 56 + 24, end - at - 96);
        attachments.set(at + 56 + 32, end - at - 96);
    }
    attachments.set(64 + 24 + 3 * 8, ats[0]);
    let channel = attachments.channel("c", (0, 0), 8, [0; 3]);
    let data = attachments.block(b"##DT", &[], &[0; 8]);
    attachments.group(channel, data, 8, 1);
    // Channel names 24 bytes apart, likewise.
    let mut names = File::new();
    let texts: Vec<u64> = (0..5000).map(|_| names.block(b"##TX", &[], &[])).collect();
    let end = names.0.len() as u64;
    let mut channel = 0;
    for &text in &texts {
        names.set(text + 8, end - text);
        channel = names.channel("c", (0, 0), 8, [channel, 0, 0]);
        names.set(channel + 24 + 2 * 8, text);
    }
    let data = names.block(b"##DT", &[], &[0; 8]);
    names.group(channel, data, 8, 1);
    for file in [attachments, names] {
        std::fs::write(path("in"), &file.0).unwrap();
        for result in [
            cut_mdf_by_time(&path("in"), &path("out"), -1.0, 100.0),
            merge_files(&path("out"), &path("in"), &path("in")),
        ] {
            let size = std::fs::metadata(path("out")).map_or(0, |m| m.len());
            assert!(result.is_err() || size < 4 * file.0.len() as u64, "{size} bytes");
        }
    }
}

/// `Mdf` left out a compressed block that claims to be empty and is not.
#[test]
fn a_compressed_block_that_claims_to_be_empty_is_checked() {
    let zlib = [0x78, 0x01, 0x01, 4, 0, 0xfb, 0xff, 1, 2, 3, 4, 0, 0x18, 0, 0x0b];
    let empty = [0x78, 0x9c, 0x03, 0, 0, 0, 0, 1];
    for (stream, valid) in [(&zlib[..], false), (&empty[..], true)] {
        let mut file = File::new();
        let cn = file.channel("A", (0, 0), 8, [0; 3]);
        let first = file.block(b"##DT", &[], &[1; 4]);
        let mut fixed = b"DT\0\0\0\0\0\0".to_vec();
        fixed.extend(0u64.to_le_bytes());
        fixed.extend((stream.len() as u64).to_le_bytes());
        fixed.extend(stream);
        let zipped = file.block(b"##DZ", &[], &fixed);
        let last = file.block(b"##DT", &[], &[2; 4]);
        let mut dl = vec![0; 32];
        dl[4] = 3;
        let list = file.block(b"##DL", &[0, first, zipped, last], &dl);
        file.group(cn, list, 8, 1);
        for values in all_values(&file.0, "A") {
            assert_eq!(values.is_ok(), valid, "{values:?}");
        }
    }
}

/// An index can be damaged as well as a file.
#[test]
fn a_damaged_index_does_not_fill_the_memory() {
    let mut file = File::new();
    let cn = file.channel("A", (1, 0), 64, [0; 3]);
    let sd = file.block(b"##SD", &[], &vec![0; 4 << 20]);
    file.set(cn + 24 + 5 * 8, sd);
    file.0[cn as usize + 24 + 64 + 2] = 6;
    let dt = file.block(b"##DT", &[], &[0; 8]);
    file.group(cn, dt, 1, 8);
    let index = MdfIndex::from_bytes(file.0.clone()).unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&index.to_json().unwrap()).unwrap();
    let blocks = &mut json["channel_groups"][0]["channels"][0]["vlsd_data_blocks"];
    *blocks = vec![blocks[0].clone(); 2000].into();
    assert!(MdfIndex::from_json(&json.to_string()).is_err());

    // Without a file size, a block's length confirms no record count.
    let mut file = File::new();
    let cn = file.channel("A", (3, 0), 0, [0; 3]);
    let dt = file.block(b"##DT", &[], &[0; 8]);
    file.group(cn, dt, 8, 1);
    let index = MdfIndex::from_bytes(file.0.clone()).unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&index.to_json().unwrap()).unwrap();
    json["file_size"] = 0.into();
    json["channel_groups"][0]["record_count"] = (1u64 << 47).into();
    json["channel_groups"][0]["data_blocks"][0]["size"] = (1u64 << 50).into();
    let index = MdfIndex::from_json(&json.to_string()).unwrap();
    assert!(index_values(&file.0, &index, "A").is_err());
}

#[test]
fn a_conversion_of_impossible_length_affects_only_itself() {
    let mut file = File::new();
    let bad = file.block(b"##CC", &[0; 4], &conversion(1, 0, &[0.0, 1.0]));
    file.set(bad + 8, u64::MAX - 7);
    let table = file.block(b"##CC", &[0, 0, 0, 0, bad], &conversion(8, 1, &[0.0, 1.0]));
    let good = file.block(b"##CC", &[0; 4], &conversion(1, 0, &[1.0, 2.0]));
    let b = file.channel("B", (0, 0), 8, [0, 0, good]);
    let a = file.channel("A", (0, 0), 8, [b, 0, table]);
    let dt = file.block(b"##DT", &[], &[3; 8]);
    file.group(a, dt, 8, 1);
    let index = MdfIndex::from_bytes(file.0.clone()).unwrap();
    assert!(index.channel_groups[0].channels[1].conversion.is_some());
    for values in all_values(&file.0, "B") {
        assert_eq!(values.unwrap(), [7.0; 8]);
    }
    // The layout is the tool for looking at such a file.
    let layout = FileLayout::from_bytes(&file.0).unwrap();
    let damaged = layout.blocks.iter().find(|b| b.offset == bad).unwrap();
    assert!(damaged.description.contains("damaged"), "{}", damaged.description);
    assert!(layout.blocks.iter().any(|b| b.offset == good));
}

/// The new file is private while a private one is being replaced, and an
/// index is replaced only by a complete one.
#[cfg(unix)]
#[test]
fn saving_an_index_replaces_the_old_one_at_once() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.json");
    let index = MdfIndex::from_bytes(sample()).unwrap();
    index.save(path.to_str().unwrap()).unwrap();
    let old = std::fs::metadata(&path).unwrap().ino();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
    index.save(path.to_str().unwrap()).unwrap();
    let new = std::fs::metadata(&path).unwrap();
    assert_ne!(new.ino(), old);
    assert_eq!(new.mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    MdfIndex::load(path.to_str().unwrap()).unwrap();
}

/// A file with most of what the crate can write.
fn sample() -> Vec<u8> {
    use mf4_rs::DecodedValue::{Float, String, UnsignedInteger};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.mf4");
    let mut w = MdfWriter::new(path.to_str().unwrap()).unwrap();
    w.init_mdf_file().unwrap();
    for name in ["G1", "G2"] {
        let g = w.add_channel_group(Some(name)).unwrap();
        w.add_time_channel(&g, "Time").unwrap();
        let linear = w.add_float_channel(&g, "Linear").unwrap();
        w.add_linear_conversion(&linear, 1.0, 2.0).unwrap();
        let state = w.add_channel(&g, "State", DataType::UnsignedIntegerLE).unwrap();
        w.add_value_to_text_conversion(&state, &[(1, "on"), (2, "off")], "other")
            .unwrap();
        w.add_string_channel(&g, "Text").unwrap();
        w.start_data_block(&g).unwrap();
        for i in 0..20u64 {
            let text = "x".repeat(i as usize % 5);
            w.write_record(
                &g,
                &[
                    Float(i as f64 * 0.1),
                    Float(i as f64),
                    UnsignedInteger(i % 4),
                    String(text),
                ],
            )
            .unwrap();
        }
        w.finish_data_block(&g).unwrap();
    }
    w.add_attachment("a.txt", b"hello hello hello", Some("text/plain"), None, true)
        .unwrap();
    w.finalize().unwrap();
    std::fs::read(path).unwrap()
}

/// Every read of the file, through `Mdf` and an index; equal where both work.
fn read_everything(bytes: &[u8]) {
    let _ = FileLayout::from_bytes(bytes).map(|l| l.to_json());
    let mdf = Mdf::from_bytes(bytes.to_vec());
    let index = MdfIndex::from_bytes(bytes.to_vec());
    let ranged = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.to_vec()), bytes.len() as u64);
    if let Ok(mdf) = &mdf {
        let _ = (mdf.groups(), mdf.attachments(), mdf.attachment_data(0));
    }
    for name in ["Time", "Linear", "State", "Text"] {
        for group in ["G1", "G2"] {
            for window in [
                ReadOptions::new(),
                ReadOptions::new().time(Some(0.3), Some(0.9)),
                ReadOptions::new().records(2, 5),
            ] {
                let options = window.group(group);
                let direct = mdf.as_ref().ok().and_then(|m| m.read(name, &options).ok());
                for index in [&index, &ranged].into_iter().flatten() {
                    let indexed = index
                        .open(SliceRangeReader::new(bytes.to_vec()))
                        .read(name, &options)
                        .ok();
                    if let (Some(a), Some(b)) = (&direct, indexed) {
                        assert!(same(a, &b), "{name} {group}: {a:?}\n{b:?}");
                    }
                }
            }
        }
    }
}

/// Equality with `NaN` equal to itself.
fn same(a: &Signal, b: &Signal) -> bool {
    format!("{a:?}") == format!("{b:?}")
}

#[test]
fn random_mutations_never_panic() {
    let sample = sample();
    assert_eq!(all_values(&sample, "Linear").pop().unwrap().unwrap()[1], 3.0);
    let headers: Vec<usize> = (0..sample.len() - 4)
        .step_by(8)
        .filter(|&i| &sample[i..i + 2] == b"##")
        .collect();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    for round in 0..1500 {
        let mut bytes = sample.clone();
        let mut changes = Vec::new();
        for _ in 0..1 + random(3) {
            let at = headers[random(headers.len())] + 8 + random(20) * 8 + if random(3) == 0 { random(8) } else { 0 };
            let width = [1, 2, 4, 8][random(4)];
            let value = match random(6) {
                0 => u64::MAX - random(64) as u64,
                1 => random(64) as u64,
                2 => 1 << random(64),
                3 => headers[random(headers.len())] as u64,
                4 => i64::MAX as u64,
                _ => random(usize::MAX) as u64,
            };
            if at + width <= bytes.len() {
                bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
                changes.push((at, width, value));
            }
        }
        let ok = catch_unwind(|| {
            read_everything(&bytes);
            if round % 10 == 0 {
                rewrite(&bytes);
            }
        });
        assert!(ok.is_ok(), "round {round}: {changes:x?}");
    }
}

/// Entries that overlap could blow a small stream up to any size when each is
/// copied for itself.
#[test]
fn cut_refuses_overlapping_signal_data_entries() {
    let (path, out) = (tmp("overlapping_entries.mf4"), tmp("overlapping_entries_cut.mf4"));
    let mut w = MdfWriter::new(&path).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(None).unwrap();
    w.add_string_channel(&g, "Text").unwrap();
    w.start_data_block(&g).unwrap();
    for _ in 0..64 {
        w.write_record(&g, &[DecodedValue::String("abcd".into())]).unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    let at = |bytes: &[u8], id: &[u8]| bytes.windows(4).position(|w| w == id).unwrap() + 24;
    let (records, entries) = (at(&bytes, b"##DT"), at(&bytes, b"##SD"));
    // Entries that all reach to the end, referred to from the last to the first.
    let size = 64 * 8;
    for i in 0..64 {
        let start = size - 8 * (i + 1);
        bytes[entries + start..][..4].copy_from_slice(&((size - start - 4) as u32).to_le_bytes());
        put_u64(&mut bytes, records + 8 * i, start as u64);
    }
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(Mdf::from_file(&path).unwrap().read("Text", None).unwrap().len(), 64);
    let error = cut_mdf_by_time(&path, &out, f64::NEG_INFINITY, f64::INFINITY).unwrap_err();
    assert!(error.to_string().contains("overlap"), "{error}");
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&out);
}
