//! Cut and merge copy records as they are stored: every channel property,
//! byte order and byte survives, whatever the channel type.

use std::path::{Path, PathBuf};

use mf4_rs::blocks::channel_block::ChannelBlock;
use mf4_rs::{DataType, DecodedValue, Mdf, MdfError, MdfWriter, ReadOptions, cut_mdf_by_time, merge_files};

const N: u64 = 10;

/// One channel group of raw records.
struct Group<'a> {
    name: &'a str,
    /// Each channel's configuration.
    channels: Vec<Box<dyn Fn(&mut ChannelBlock) + 'a>>,
    data_bytes: u32,
    invalidation_bytes: u32,
    /// Data and invalidation bytes of record `i`.
    record: Box<dyn Fn(u64) -> Vec<u8> + 'a>,
    /// Signal data entries of a channel (by position).
    signal: Vec<(usize, Vec<Vec<u8>>)>,
}

fn write(path: &Path, groups: &[Group<'_>]) {
    let mut w = MdfWriter::new(path.to_str().unwrap()).unwrap();
    w.init_mdf_file().unwrap();
    for group in groups {
        let g = w.add_channel_group(Some(group.name)).unwrap();
        w.set_channel_group_comment(&g, &format!("about {}", group.name))
            .unwrap();
        let mut ids: Vec<String> = Vec::new();
        for configure in &group.channels {
            let id = w
                .add_channel_preserving_offsets(&g, ids.last().map(String::as_str), configure)
                .unwrap();
            ids.push(id);
        }
        w.start_data_block_for_cg_raw(&g, 0, group.data_bytes, group.invalidation_bytes)
            .unwrap();
        for i in 0..N {
            w.write_raw_record(&g, &(group.record)(i)).unwrap();
        }
        w.finish_data_block(&g).unwrap();
        for (channel, entries) in &group.signal {
            w.start_signal_data_block(&ids[*channel]).unwrap();
            for entry in entries {
                w.write_signal_data(&ids[*channel], entry).unwrap();
            }
            w.finish_signal_data_block(&ids[*channel]).unwrap();
        }
    }
    w.finalize().unwrap();
}

fn channel(name: &str, data_type: DataType, byte_offset: u32, bit_count: u32) -> impl Fn(&mut ChannelBlock) + '_ {
    move |c| {
        c.name = Some(name.to_string());
        c.data_type = data_type.clone();
        c.byte_offset = byte_offset;
        c.bit_count = bit_count;
    }
}

fn time() -> Box<dyn Fn(&mut ChannelBlock)> {
    Box::new(|c| {
        channel("t", DataType::FloatLE, 0, 64)(c);
        c.channel_type = 2;
        c.sync_type = 1;
    })
}

struct Files {
    dir: PathBuf,
    input: PathBuf,
    cut: PathBuf,
    merged: PathBuf,
}

fn files(test: &str) -> Files {
    let dir = std::env::temp_dir().join(format!("mf4_copy_groups_{test}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str| dir.join(name);
    Files {
        input: file("in.mf4"),
        cut: file("cut.mf4"),
        merged: file("merged.mf4"),
        dir,
    }
}

impl Files {
    fn cut(&self, start: f64, end: f64) -> Result<Mdf, MdfError> {
        cut_mdf_by_time(self.input.to_str().unwrap(), self.cut.to_str().unwrap(), start, end)?;
        Mdf::from_file(self.cut.to_str().unwrap())
    }
    /// The input merged with `other`.
    fn merge(&self, other: &Path) -> Result<Mdf, MdfError> {
        merge_files(
            self.merged.to_str().unwrap(),
            self.input.to_str().unwrap(),
            other.to_str().unwrap(),
        )?;
        Mdf::from_file(self.merged.to_str().unwrap())
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn read(mdf: &Mdf, name: &str) -> Vec<Option<DecodedValue>> {
    mdf.read(name, None).unwrap().values
}

/// What a cut to records 2 to 4, and a merge of the file with itself, must hold.
fn check_both(files: &Files, names: &[&str]) {
    let source = Mdf::from_file(files.input.to_str().unwrap()).unwrap();
    let cut = files.cut(2.0, 4.0).unwrap();
    let merged = files.merge(&files.input).unwrap();
    for name in names {
        let all = read(&source, name);
        assert_eq!(read(&cut, name), all[2..5], "{name}");
        assert_eq!(read(&merged, name), [all.clone(), all].concat(), "{name}");
    }
}

#[test]
fn properties_byte_orders_and_invalid_samples_survive() {
    let files = files("properties");
    write(
        &files.input,
        &[Group {
            name: "G",
            channels: vec![
                time(),
                Box::new(|c| {
                    channel("be", DataType::FloatBE, 8, 64)(c);
                    c.precision = 3;
                    c.flags = 0b1010; // invalidation bit, value range
                    c.pos_invalidation_bit = 1;
                    (c.min_raw_value, c.max_raw_value) = (1.5, 9.5);
                }),
                Box::new(|c| {
                    channel("bits", DataType::UnsignedIntegerLE, 16, 5)(c);
                    c.bit_offset = 3;
                }),
                // Not described by any flag of the group: bytes 17 to 20 are a gap.
                Box::new(channel("text", DataType::StringUtf8, 20, 32)),
            ],
            data_bytes: 24,
            invalidation_bytes: 1,
            record: Box::new(|i| {
                let mut r = (i as f64).to_le_bytes().to_vec();
                r.extend((i as f64 * 1.5).to_be_bytes());
                r.extend([(i as u8) << 3 | 0b101, 0xAA, 0xBB, 0xCC]);
                r.extend([b'a', 0xFF, 0xFE, i as u8]); // not UTF-8
                r.push(if i % 3 == 0 { 0b10 } else { 0 });
                r
            }),
            signal: Vec::new(),
        }],
    );
    check_both(&files, &["t", "be", "bits", "text"]);
    let source = std::fs::read(&files.input).unwrap();
    for path in [&files.cut, &files.merged] {
        let mdf = Mdf::from_file(path.to_str().unwrap()).unwrap();
        let groups = mdf.channel_groups();
        assert_eq!(groups[0].comment().unwrap().as_deref(), Some("about G"));
        let channels = groups[0].channels();
        let be = channels[1].block();
        assert_eq!((be.precision, be.flags), (3, 0b1010));
        assert_eq!((be.min_raw_value, be.max_raw_value), (1.5, 9.5));
        // Record 3, with the bytes no channel describes.
        let copy = std::fs::read(path).unwrap();
        let record = |i: u64| {
            let mut r = (i as f64).to_le_bytes().to_vec();
            r.extend((i as f64 * 1.5).to_be_bytes());
            r.extend([(i as u8) << 3 | 0b101, 0xAA, 0xBB, 0xCC, b'a', 0xFF, 0xFE, i as u8]);
            r
        };
        assert!(source.windows(24).any(|w| w == record(3)));
        assert!(copy.windows(24).any(|w| w == record(3)));
    }
}

/// Offsets that are shared, out of order, narrower than 64 bits, or broken in
/// invalid records.
#[test]
fn signal_data_is_copied_by_offset_and_once() {
    let files = files("signal");
    let entries: Vec<Vec<u8>> = (0..4).map(|i| vec![b'a' + i as u8; 1000 * (i + 1)]).collect();
    let starts = [0u32, 1004, 3008, 6012];
    let pick = |i: u64| [2, 0, 1, 1, 3, 0, 2, 3, 1, 0][i as usize];
    write(
        &files.input,
        &[Group {
            name: "G",
            channels: vec![
                time(),
                Box::new(|c| {
                    channel("s", DataType::StringUtf8, 8, 64)(c);
                    c.channel_type = 1;
                    c.data = 1;
                    c.flags = 0b10;
                }),
                Box::new(channel("next", DataType::UnsignedIntegerLE, 12, 32)),
            ],
            data_bytes: 16,
            invalidation_bytes: 1,
            record: Box::new(move |i| {
                let mut r = (i as f64).to_le_bytes().to_vec();
                r.extend(if i == 3 { u32::MAX } else { starts[pick(i)] }.to_le_bytes());
                r.extend((i as u32 + 7).to_le_bytes());
                r.push((i == 3) as u8);
                r
            }),
            signal: vec![(1, entries)],
        }],
    );
    // The writer makes every offset field 64 bits wide; this one has 32.
    let mut bytes = std::fs::read(&files.input).unwrap();
    let cn = {
        let mdf = Mdf::from_file(files.input.to_str().unwrap()).unwrap();
        let g = mdf.channel_groups();
        let first = g[0].raw_channel_group().block.first_ch_addr as usize;
        u64::from_le_bytes(bytes[first + 24..first + 32].try_into().unwrap()) as usize
    };
    bytes[cn + 24 + 64 + 8..][..4].copy_from_slice(&32u32.to_le_bytes());
    std::fs::write(&files.input, &bytes).unwrap();
    check_both(&files, &["t", "s", "next"]);
    // Records 2 and 4 refer to different entries of 2000 and 4000 bytes.
    let size = |p: &Path| std::fs::metadata(p).unwrap().len();
    assert!(size(&files.cut) < size(&files.input) - 3500);
    // One copy per input file, although records share entries.
    assert!(size(&files.merged) < size(&files.input) * 2);
}

/// Virtual channels store no value: it is the record's position, which changes.
#[test]
fn virtual_channels_keep_their_values() {
    for data_bytes in [0u32, 8] {
        let files = files(&format!("virtual{data_bytes}"));
        let mut channels: Vec<Box<dyn Fn(&mut ChannelBlock)>> = vec![
            Box::new(|c| {
                channel("t", DataType::UnsignedIntegerLE, 0, 0)(c);
                (c.channel_type, c.sync_type) = (3, 1);
            }),
            Box::new(|c| {
                channel("n", DataType::UnsignedIntegerLE, 0, 0)(c);
                c.channel_type = 6;
            }),
        ];
        let mut names = vec!["t", "n"];
        if data_bytes > 0 {
            channels.push(Box::new(channel("v", DataType::UnsignedIntegerLE, 0, 64)));
            names.push("v");
        }
        write(
            &files.input,
            &[Group {
                name: "G",
                channels,
                data_bytes,
                invalidation_bytes: 0,
                record: Box::new(move |i| (i * 11).to_le_bytes()[..data_bytes as usize].to_vec()),
                signal: Vec::new(),
            }],
        );
        check_both(&files, &names);
        let window = ReadOptions {
            start_time: Some(2.0),
            end_time: Some(4.0),
            ..Default::default()
        };
        let source = Mdf::from_file(files.input.to_str().unwrap()).unwrap();
        assert_eq!(source.read("n", &window).unwrap().values.len(), 3);
    }
}

/// Any master the readers know selects the records, not only a time channel.
#[test]
fn cut_uses_the_master_of_the_readers() {
    for sync_type in 0..=4 {
        let files = files(&format!("sync{sync_type}"));
        write(
            &files.input,
            &[Group {
                name: "G",
                channels: vec![Box::new(move |c| {
                    time()(c);
                    c.sync_type = sync_type;
                })],
                data_bytes: 8,
                invalidation_bytes: 0,
                record: Box::new(|i| (i as f64).to_le_bytes().to_vec()),
                signal: Vec::new(),
            }],
        );
        assert_eq!(files.cut(2.0, 4.0).unwrap().values("t", None).unwrap(), [2.0, 3.0, 4.0]);
    }
}

fn value_group<'a>(name: &'a str, first: u64, data_bytes: u32) -> Group<'a> {
    Group {
        name,
        channels: vec![time(), Box::new(channel("v", DataType::UnsignedIntegerLE, 8, 32))],
        data_bytes,
        invalidation_bytes: 0,
        record: Box::new(move |i| {
            let mut r = (i as f64).to_le_bytes().to_vec();
            r.extend((first + i).to_le_bytes());
            r.resize(data_bytes as usize, 0xEE);
            r
        }),
        signal: Vec::new(),
    }
}

#[test]
fn merge_joins_groups_by_name_and_different_record_sizes() {
    let files = files("names");
    let other = files.dir.join("other.mf4");
    write(&files.input, &[value_group("A", 0, 16), value_group("B", 100, 16)]);
    write(&other, &[value_group("B", 300, 24), value_group("A", 200, 12)]);
    let merged = files.merge(&other).unwrap();
    assert_eq!(merged.channel_groups().len(), 2);
    for (name, first) in [("A", 0), ("B", 100)] {
        let options = ReadOptions {
            group: name.into(),
            ..Default::default()
        };
        let expected: Vec<f64> = (first..first + N)
            .chain(first + 200..first + 200 + N)
            .map(|v| v as f64)
            .collect();
        assert_eq!(merged.values("v", &options).unwrap(), expected, "{name}");
    }
}

/// A group is joined with its namesake even when others of the same layout come
/// before it, or are one more than there are namesakes.
#[test]
fn merge_pairs_namesakes_first() {
    let files = files("namesakes");
    let other = files.dir.join("other.mf4");
    write(&files.input, &[value_group("A", 0, 16), value_group("B", 100, 16)]);
    let firsts = |mdf: &Mdf, name: &str| -> Vec<f64> {
        let options = ReadOptions {
            group: name.into(),
            ..Default::default()
        };
        let values = mdf.values("v", &options).unwrap();
        values.into_iter().step_by(N as usize).collect()
    };
    write(
        &other,
        &[
            value_group("C", 200, 16),
            value_group("A", 300, 16),
            value_group("B", 400, 16),
        ],
    );
    let merged = files.merge(&other).unwrap();
    assert_eq!(firsts(&merged, "A")[..2], [0.0, 300.0]);
    assert_eq!(firsts(&merged, "B"), [100.0, 400.0]);
    write(
        &other,
        &[
            value_group("A", 200, 16),
            value_group("A", 300, 16),
            value_group("B", 400, 16),
        ],
    );
    let merged = files.merge(&other).unwrap();
    assert_eq!(firsts(&merged, "A"), [0.0, 200.0, 300.0]);
    assert_eq!(firsts(&merged, "B"), [100.0, 400.0]);
}

/// `N` records of a text channel with offsets of `bits` bits, to entries of
/// `length` bytes; the last record refers to the first entry again.
fn write_texts(path: &Path, bits: u32, length: usize) {
    let entry = 4 + length as u64;
    write(
        path,
        &[Group {
            name: "G",
            channels: vec![
                time(),
                Box::new(|c| {
                    channel("s", DataType::StringUtf8, 8, 64)(c);
                    c.channel_type = 1;
                    c.data = 1;
                }),
            ],
            data_bytes: 16,
            invalidation_bytes: 0,
            record: Box::new(move |i| {
                let mut r = (i as f64).to_le_bytes().to_vec();
                r.extend((i % (N - 1) * entry).to_le_bytes());
                r
            }),
            signal: vec![(1, (0..N as u8 - 1).map(|i| vec![b'a' + i; length]).collect())],
        }],
    );
    // The writer makes every offset field 64 bits wide.
    let mut bytes = std::fs::read(path).unwrap();
    let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
    let first = mdf.channel_groups()[0].raw_channel_group().block.first_ch_addr as usize;
    let cn = u64::from_le_bytes(bytes[first + 24..first + 32].try_into().unwrap()) as usize;
    bytes[cn + 24 + 64 + 8..][..4].copy_from_slice(&bits.to_le_bytes());
    std::fs::write(path, &bytes).unwrap();
}

/// The last record's entry is the last one (asammdf reads no further).
#[test]
fn signal_data_ends_with_the_entry_of_the_last_record() {
    let files = files("last_entry");
    write_texts(&files.input, 64, 100);
    check_both(&files, &["t", "s"]);
    for mdf in [files.cut(0.0, N as f64).unwrap(), files.merge(&files.input).unwrap()] {
        let groups = mdf.channel_groups();
        let raw = groups[0].raw_channel_group();
        let sections = groups[0].raw_data_group().data_blocks(groups[0].mmap()).unwrap();
        let offsets: Vec<u64> = sections
            .iter()
            .flat_map(|block| block.data.chunks_exact(raw.block.samples_byte_nr as usize))
            .map(|record| u64::from_le_bytes(record[8..16].try_into().unwrap()))
            .collect();
        assert_eq!(offsets.iter().max(), offsets.last());
        assert_eq!(offsets[0], 0);
    }
}

/// Signal data that would be too long for the offsets of its channel is not
/// joined.
#[test]
fn merge_keeps_groups_apart_whose_offsets_are_too_narrow() {
    let files = files("narrow");
    write_texts(&files.input, 16, 6000);
    let merged = files.merge(&files.input).unwrap();
    assert_eq!(merged.channel_groups().len(), 2);
    let source = Mdf::from_file(files.input.to_str().unwrap()).unwrap();
    for group in 0..2usize {
        let options = ReadOptions {
            group: group.into(),
            ..Default::default()
        };
        assert_eq!(merged.read("s", &options).unwrap().values, read(&source, "s"));
    }
    write_texts(&files.input, 16, 1000);
    assert_eq!(files.merge(&files.input).unwrap().channel_groups().len(), 1);
    check_both(&files, &["t", "s"]);
}

/// Value ranges of joined groups are combined, and dropped when one has none.
#[test]
fn merge_combines_value_ranges() {
    let files = files("ranges");
    let other = files.dir.join("other.mf4");
    let ranged = |range: Option<(f64, f64)>| {
        let mut g = value_group("A", 0, 16);
        g.channels[1] = Box::new(move |c| {
            channel("v", DataType::UnsignedIntegerLE, 8, 32)(c);
            if let Some((min, max)) = range {
                c.flags = 1 << 3;
                (c.min_raw_value, c.max_raw_value) = (min, max);
            }
        });
        g
    };
    write(&files.input, &[ranged(Some((0.0, 9.0)))]);
    for (range, expected) in [(Some((-4.0, 5.0)), (1 << 3, -4.0, 9.0)), (None, (0, 0.0, 0.0))] {
        write(&other, &[ranged(range)]);
        let merged = files.merge(&other).unwrap();
        let groups = merged.channel_groups();
        let channels = groups[0].channels();
        let v = channels[1].block();
        assert_eq!((v.flags, v.min_raw_value, v.max_raw_value), expected);
    }
}

/// A stored virtual channel must not become the value of a channel that lies
/// outside the records.
#[test]
fn a_channel_outside_the_records_stays_without_values() {
    for data_bytes in [0u32, 4] {
        let files = files(&format!("outside{data_bytes}"));
        let channels: Vec<Box<dyn Fn(&mut ChannelBlock)>> = vec![
            Box::new(|c| {
                channel("t", DataType::UnsignedIntegerLE, 0, 0)(c);
                (c.channel_type, c.sync_type) = (3, 1);
            }),
            Box::new(channel("after", DataType::UnsignedIntegerLE, data_bytes, 32)),
            Box::new(channel("across", DataType::UnsignedIntegerLE, data_bytes / 2, 32)),
        ];
        write(
            &files.input,
            &[Group {
                name: "G",
                channels,
                data_bytes,
                invalidation_bytes: 0,
                record: Box::new(move |i| (i as u32 + 1).to_le_bytes()[..data_bytes as usize].to_vec()),
                signal: Vec::new(),
            }],
        );
        check_both(&files, &["t", "after", "across"]);
        let cut = files.cut(1.0, 3.0).unwrap();
        for name in ["after", "across"] {
            assert_eq!(read(&cut, name), [None, None, None], "{name}");
        }
    }
}
