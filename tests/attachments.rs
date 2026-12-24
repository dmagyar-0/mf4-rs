//! File attachments (`##AT` blocks): written by `MdfWriter::add_attachment`,
//! listed and read back by `Mdf` and every `MdfIndex` build, kept by cut and
//! merge, shown by `FileLayout` — and channels that reference attachments
//! (`cn_at_reference` links, which move the `##CN` data section) decode
//! correctly.

use mf4_rs::blocks::attachment_block::AttachmentBlock;
use mf4_rs::blocks::text_block::TextBlock;
use mf4_rs::index::SliceRangeReader;
use mf4_rs::{
    AttachmentInfo, ColumnOptions, DataType, DecodedValue, FileLayout, Mdf, MdfError, MdfIndex, MdfWriter,
    cut_mdf_by_time, merge_files, to_column_oriented,
};

fn big_payload() -> Vec<u8> {
    (0..50_000u32).map(|i| (i * 7 % 251) as u8).collect()
}

/// A file with three attachments (plain, compressed, empty) around one group
/// whose `Speed` channel references the first two.
fn write_file(path: &str) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path)?;
    w.init_mdf_file()?;
    assert_eq!(
        w.add_attachment("notes.txt", b"hello", Some("text/plain"), Some("a note"), false)?,
        0
    );
    assert_eq!(w.add_attachment("big.bin", &big_payload(), None, None, true)?, 1);
    let first = w.get_block_position("at_0").unwrap();
    let second = w.get_block_position("at_1").unwrap();

    let g = w.add_channel_group(Some("Engine"))?;
    let time = w.add_time_channel(&g, "Time")?;
    w.add_channel_with(&g, Some(&time), |ch| {
        ch.data_type = DataType::FloatLE;
        ch.bit_count = 64;
        ch.name = Some("Speed".into());
        ch.attachment_addrs = vec![first, second];
    })?;
    w.add_int_channel(&g, "Gear")?;
    w.start_data_block(&g)?;
    // No attachment while a data block is open.
    assert!(matches!(
        w.add_attachment("x", b"x", None, None, false),
        Err(MdfError::InvalidArgument(_))
    ));
    for i in 0..10u64 {
        w.write_record(
            &g,
            &[
                DecodedValue::Float(i as f64 * 0.1),
                DecodedValue::Float(i as f64 * 2.0),
                DecodedValue::UnsignedInteger(i),
            ],
        )?;
    }
    w.finish_data_block(&g)?;
    assert_eq!(w.add_attachment("empty.dat", b"", None, None, true)?, 2);
    w.finalize()
}

/// The attachments `write_file` writes. `embedded_size` of the compressed
/// payload and the MD5 of the big payload are checked separately.
fn expected() -> Vec<AttachmentInfo> {
    let info =
        |name: &str, mime: Option<&str>, comment: Option<&str>, compressed: bool, size: u64, md5: Option<&str>| {
            serde_json::from_value(serde_json::json!({
                "fileName": name,
                "mimeType": mime,
                "comment": comment,
                "embedded": true,
                "compressed": compressed,
                "originalSize": size,
                "embeddedSize": 0,
                "md5": md5,
            }))
            .unwrap()
        };
    vec![
        // MD5 test vectors (RFC 1321 style digests of "hello" and "").
        info(
            "notes.txt",
            Some("text/plain"),
            Some("a note"),
            false,
            5,
            Some("5d41402abc4b2a76b9719d911017c592"),
        ),
        info("big.bin", None, None, true, 50_000, None),
        info(
            "empty.dat",
            None,
            None,
            true,
            0,
            Some("d41d8cd98f00b204e9800998ecf8427e"),
        ),
    ]
}

fn check_infos(actual: &[AttachmentInfo]) {
    let expected = expected();
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(&expected) {
        assert_eq!(a.file_name, e.file_name);
        assert_eq!(a.mime_type, e.mime_type);
        assert_eq!(a.comment, e.comment);
        assert_eq!(
            (a.embedded, a.compressed, a.original_size),
            (e.embedded, e.compressed, e.original_size)
        );
        match &e.md5 {
            Some(md5) => assert_eq!(a.md5.as_ref(), Some(md5)),
            // Verified on every read of the data.
            None => assert_eq!(a.md5.as_ref().map(String::len), Some(32)),
        }
    }
    assert_eq!(actual[0].embedded_size, 5);
    assert!(
        actual[1].embedded_size > 0 && actual[1].embedded_size < 5_000,
        "compressed payload"
    );
}

fn check_data(mut data: impl FnMut(usize) -> Result<Vec<u8>, MdfError>) {
    assert_eq!(data(0).unwrap(), b"hello");
    assert_eq!(data(1).unwrap(), big_payload());
    assert_eq!(data(2).unwrap(), b"");
    assert!(matches!(data(3), Err(MdfError::InvalidArgument(_))));
}

#[test]
fn every_reader_lists_and_reads_attachments() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("att.mf4");
    let path = path.to_str().unwrap();
    write_file(path)?;
    let bytes = std::fs::read(path)?;

    let mdf = Mdf::from_file(path)?;
    check_infos(&mdf.attachments()?);
    check_data(|i| mdf.attachment_data(i));
    // The referencing channel decodes as usual.
    assert_eq!(
        mdf.values("Speed", None)?,
        (0..10).map(|i| i as f64 * 2.0).collect::<Vec<_>>()
    );
    assert_eq!(mdf.values("Gear", None)?, (0..10).map(|i| i as f64).collect::<Vec<_>>());
    let speed = mdf.channel("Speed", None)?.unwrap();
    assert_eq!((speed.data_type.as_str(), speed.bit_count), ("FloatLE", 64));

    let local = MdfIndex::from_file(path)?;
    let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
    let mut reloaded = MdfIndex::from_json(&local.to_json()?)?;
    reloaded.validate()?;
    reloaded.set_source(path);
    for index in [&local, &remote, &reloaded] {
        assert_eq!(index.attachments()?, mdf.attachments()?);
    }
    for index in [&local, &reloaded] {
        assert_eq!(index.values("Speed", None)?, mdf.values("Speed", None)?);
    }
    assert_eq!(
        remote
            .open(SliceRangeReader::new(bytes.clone()))
            .values("Speed", None)?,
        mdf.values("Speed", None)?
    );
    check_data(|i| local.attachment_data(i));
    check_data(|i| reloaded.attachment_data(i));
    // No source: the data cannot be read, the metadata can.
    assert!(MdfIndex::from_bytes(bytes.clone())?.attachment_data(0).is_err());
    let mut reader = remote.open(SliceRangeReader::new(bytes.clone()));
    check_data(|i| reader.attachment_data(i));

    // An index saved before attachments were indexed loads with none.
    let mut json: serde_json::Value = serde_json::from_str(&local.to_json()?).unwrap();
    json.as_object_mut().unwrap().remove("attachments");
    assert!(MdfIndex::from_json(&json.to_string())?.attachments()?.is_empty());
    Ok(())
}

#[test]
fn channel_attachment_links_are_written_and_parsed() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("att.mf4");
    let path = path.to_str().unwrap();
    write_file(path)?;
    let bytes = std::fs::read(path)?;
    let layout = FileLayout::from_file(path)?;

    let ats: Vec<_> = layout.blocks.iter().filter(|b| b.block_type == "##AT").collect();
    assert_eq!(ats.len(), 3);
    assert!(ats[0].description.contains("notes.txt"));
    assert!(ats[1].description.contains("compressed"));
    let speed = layout
        .blocks
        .iter()
        .find(|b| b.block_type == "##CN" && b.description.contains("'Speed'"))
        .unwrap();
    // 8 fixed links + 2 attachment links; 24 + 10 * 8 + 72 bytes.
    assert_eq!(speed.size, 176);
    let refs: Vec<u64> = speed
        .links
        .iter()
        .filter(|l| l.name.starts_with("attachment_addr"))
        .map(|l| l.target)
        .collect();
    assert_eq!(refs, [ats[0].offset, ats[1].offset]);
    let count = u16::from_le_bytes(bytes[speed.offset as usize + 104 + 22..][..2].try_into().unwrap());
    assert_eq!(count, 2, "cn_attachment_count");
    Ok(())
}

#[test]
fn corrupt_attachments_are_refused() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("att.mf4");
    let path = path.to_str().unwrap();
    write_file(path)?;
    let bytes = std::fs::read(path)?;
    let layout = FileLayout::from_file(path)?;
    let at = layout.blocks.iter().find(|b| b.block_type == "##AT").unwrap().offset as usize;

    // A changed payload byte fails the MD5 check.
    let mut corrupt = bytes.clone();
    corrupt[at + 24 + 32 + 40] ^= 0xff;
    let mdf = Mdf::from_bytes(corrupt.clone())?;
    assert!(mdf.attachment_data(0).unwrap_err().to_string().contains("MD5"));
    assert_eq!(mdf.attachment_data(1)?, big_payload());

    // A chain that loops back on itself, or links past the end of the file,
    // is an error for the attachment calls of every reader — but the file's
    // signals, its layout, cut and merge still work.
    let mut cyclic = bytes.clone();
    cyclic[at + 24..at + 32].copy_from_slice(&(at as u64).to_le_bytes());
    let mut past_end = bytes.clone();
    let beyond = bytes.len() as u64 + 64;
    past_end[at + 24..at + 32].copy_from_slice(&beyond.to_le_bytes());
    let speed = Mdf::from_bytes(bytes.clone())?.values("Speed", None)?;
    for broken in [cyclic, past_end] {
        let mdf = Mdf::from_bytes(broken.clone())?;
        assert!(mdf.attachments().is_err());
        assert_eq!(mdf.values("Speed", None)?, speed);
        mdf.file_layout()?;

        let size = broken.len() as u64;
        let indexes = [
            MdfIndex::from_bytes(broken.clone())?,
            MdfIndex::from_range_reader(&mut SliceRangeReader::new(broken.clone()), size)?,
        ];
        for index in indexes {
            assert!(index.attachments().is_err());
            assert!(index.attachment_data(0).is_err());
            let reloaded = MdfIndex::from_json(&index.to_json()?)?;
            assert!(reloaded.attachments().is_err(), "the error survives JSON");
            assert_eq!(
                index
                    .open(SliceRangeReader::new(broken.clone()))
                    .values("Speed", None)?,
                speed
            );
        }

        let broken_path = dir.path().join("broken.mf4");
        std::fs::write(&broken_path, &broken)?;
        let cut = dir.path().join("broken_cut.mf4");
        cut_mdf_by_time(broken_path.to_str().unwrap(), cut.to_str().unwrap(), f64::MIN, f64::MAX)?;
        // The chain's first block is still readable, so it is kept.
        assert_eq!(Mdf::from_file(cut.to_str().unwrap())?.attachments()?.len(), 1);
        let merged = dir.path().join("broken_merged.mf4");
        merge_files(merged.to_str().unwrap(), broken_path.to_str().unwrap(), path)?;
        Mdf::from_file(merged.to_str().unwrap())?.attachments()?;
    }
    Ok(())
}

#[test]
fn external_attachments_have_no_data() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ext.mf4");
    let path_str = path.to_str().unwrap();
    let mut w = MdfWriter::new(path_str)?;
    w.init_mdf_file()?;
    let name = w.write_block(&TextBlock::new("bus.dbc").to_bytes()?)?;
    let block = AttachmentBlock {
        file_name_addr: name,
        ..AttachmentBlock::default()
    };
    let at = w.write_block(&block.to_bytes(&[])?)?;
    // ##HD at offset 64, hd_at_first is its fourth link.
    w.update_link(64 + 24 + 3 * 8, at)?;
    w.finalize()?;

    let mdf = Mdf::from_file(path_str)?;
    let infos = mdf.attachments()?;
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].file_name.as_deref(), Some("bus.dbc"));
    assert!(!infos[0].embedded && infos[0].md5.is_none() && infos[0].embedded_size == 0);
    let err = mdf.attachment_data(0).unwrap_err().to_string();
    assert!(err.contains("external"), "{err}");
    assert!(MdfIndex::from_file(path_str)?.attachment_data(0).is_err());
    Ok(())
}

#[test]
fn cut_and_merge_keep_attachments() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("src.mf4");
    let src = src.to_str().unwrap();
    write_file(src)?;
    let source = Mdf::from_file(src)?;

    let cut = dir.path().join("cut.mf4");
    let cut = cut.to_str().unwrap();
    cut_mdf_by_time(src, cut, 0.2, 0.5)?;
    let cut_mdf = Mdf::from_file(cut)?;
    assert_eq!(cut_mdf.attachments()?, source.attachments()?);
    check_data(|i| cut_mdf.attachment_data(i));
    assert_eq!(cut_mdf.values("Speed", None)?, [4.0, 6.0, 8.0, 10.0]);
    // The channel's attachment links point at the copies.
    let layout = FileLayout::from_file(cut)?;
    let ats: Vec<u64> = layout
        .blocks
        .iter()
        .filter(|b| b.block_type == "##AT")
        .map(|b| b.offset)
        .collect();
    let speed = layout
        .blocks
        .iter()
        .find(|b| b.block_type == "##CN" && b.description.contains("'Speed'"))
        .unwrap();
    let refs: Vec<u64> = speed
        .links
        .iter()
        .filter(|l| l.name.starts_with("attachment_addr"))
        .map(|l| l.target)
        .collect();
    assert_eq!(refs, ats[..2]);

    // Merging the source with its own cut keeps one copy of each attachment;
    // a different attachment in the second file is added.
    let other = dir.path().join("other.mf4");
    let other = other.to_str().unwrap();
    {
        let mut w = MdfWriter::new(other)?;
        w.init_mdf_file()?;
        w.add_attachment("other.txt", b"second file", None, None, false)?;
        w.add_attachment("notes.txt", b"hello", Some("text/plain"), Some("a note"), false)?;
        let g = w.add_channel_group(Some("Engine"))?;
        w.add_time_channel(&g, "Time")?;
        w.start_data_block(&g)?;
        w.write_record(&g, &[DecodedValue::Float(5.0)])?;
        w.finish_data_block(&g)?;
        w.finalize()?;
    }
    let merged = dir.path().join("merged.mf4");
    let merged = merged.to_str().unwrap();
    merge_files(merged, src, cut)?;
    assert_eq!(Mdf::from_file(merged)?.attachments()?, source.attachments()?);
    merge_files(merged, src, other)?;
    let m = Mdf::from_file(merged)?;
    let names: Vec<_> = m.attachments()?.into_iter().map(|a| a.file_name.unwrap()).collect();
    assert_eq!(names, ["notes.txt", "big.bin", "empty.dat", "other.txt"]);
    assert_eq!(m.attachment_data(3)?, b"second file");
    assert_eq!(m.values("Speed", None)?.len(), 10);
    Ok(())
}

#[test]
fn column_oriented_output_keeps_attachments() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("src.mf4");
    let src = src.to_str().unwrap();
    write_file(src)?;
    let out = dir.path().join("col.mf4");
    to_column_oriented(src, &out, &ColumnOptions::default())?;
    let bytes = std::fs::read(&out)?;

    let mdf = Mdf::from_bytes(bytes.clone())?;
    check_infos(&mdf.attachments()?);
    check_data(|i| mdf.attachment_data(i));
    let remote = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.clone()), bytes.len() as u64)?;
    assert_eq!(remote.attachments()?, mdf.attachments()?);
    let mut reader = remote.open(SliceRangeReader::new(bytes));
    check_data(|i| reader.attachment_data(i));
    Ok(())
}

/// A probing (incremental) index build — the one the TypeScript package
/// drives — converges on attachments and never asks for bytes past the end.
#[test]
fn probing_build_collects_attachments() -> Result<(), MdfError> {
    struct Probe<'a> {
        bytes: &'a [u8],
        fetched: &'a [(u64, u64)],
        misses: Vec<(u64, u64)>,
    }
    impl mf4_rs::index::ByteRangeReader for Probe<'_> {
        type Error = MdfError;
        fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
            if self
                .fetched
                .iter()
                .any(|&(o, l)| o <= offset && offset + length <= o + l)
            {
                return Ok(self.bytes[offset as usize..(offset + length) as usize].to_vec());
            }
            self.misses.push((offset, length));
            Err(MdfError::BlockSerializationError("not fetched yet".into()))
        }
        fn read_range_optional(&mut self, offset: u64, length: u64) -> Result<Option<Vec<u8>>, MdfError> {
            Ok(self.read_range(offset, length).ok())
        }
        fn is_probing(&self) -> bool {
            true
        }
    }

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("att.mf4");
    write_file(path.to_str().unwrap())?;
    let bytes = std::fs::read(&path)?;
    let size = bytes.len() as u64;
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
                    "asked for {offset}+{length} past the end ({size})"
                );
                fetched.push((offset, length));
            }
            None
        })
        .expect("the build converges")?;
    assert_eq!(index.attachments()?, Mdf::from_bytes(bytes)?.attachments()?);
    // Only metadata was fetched: never the compressed payload.
    let payload = index.attachments[1].data_offset;
    assert!(!fetched.iter().any(|&(o, l)| o <= payload && payload < o + l));
    Ok(())
}

#[test]
fn a_files_own_duplicate_attachments_are_all_kept() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("dup.mf4");
    let src = src.to_str().unwrap();
    {
        let mut w = MdfWriter::new(src)?;
        w.init_mdf_file()?;
        // The same file attached twice (e.g. one DBC for two buses).
        w.add_attachment("bus.dbc", b"BO_ 1", None, None, false)?;
        w.add_attachment("bus.dbc", b"BO_ 1", None, None, false)?;
        w.add_attachment("other.txt", b"x", None, None, false)?;
        let g = w.add_channel_group(Some("Engine"))?;
        w.add_time_channel(&g, "Time")?;
        w.start_data_block(&g)?;
        w.write_record(&g, &[DecodedValue::Float(1.0)])?;
        w.finish_data_block(&g)?;
        w.finalize()?;
    }
    let source = Mdf::from_file(src)?.attachments()?;
    assert_eq!(source.len(), 3);

    let cut = dir.path().join("dup_cut.mf4");
    let cut = cut.to_str().unwrap();
    cut_mdf_by_time(src, cut, f64::MIN, f64::MAX)?;
    assert_eq!(Mdf::from_file(cut)?.attachments()?, source);

    // Merging with itself: the second file's attachments each match one of
    // the first's, so the output keeps exactly the first file's list.
    let merged = dir.path().join("dup_merged.mf4");
    let merged = merged.to_str().unwrap();
    merge_files(merged, src, src)?;
    assert_eq!(Mdf::from_file(merged)?.attachments()?, source);
    Ok(())
}

#[test]
fn set_time_channel_patches_a_channel_with_attachment_links() -> Result<(), MdfError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("master_at.mf4");
    let path = path.to_str().unwrap();
    let mut w = MdfWriter::new(path)?;
    w.init_mdf_file()?;
    w.add_attachment("clock.txt", b"tick", None, None, false)?;
    let at = w.get_block_position("at_0").unwrap();
    let g = w.add_channel_group(Some("G"))?;
    let time = w.add_channel_with(&g, None, |ch| {
        ch.data_type = DataType::FloatLE;
        ch.bit_count = 64;
        ch.name = Some("t".into());
        ch.attachment_addrs = vec![at];
    })?;
    w.set_time_channel(&time)?;
    w.add_float_channel(&g, "v")?;
    w.start_data_block(&g)?;
    for i in 0..3 {
        w.write_record(
            &g,
            &[DecodedValue::Float(i as f64), DecodedValue::Float(i as f64 * 10.0)],
        )?;
    }
    w.finish_data_block(&g)?;
    w.finalize()?;

    let mdf = Mdf::from_file(path)?;
    let signal = mdf.read("v", None)?;
    assert_eq!(signal.timestamps, [0.0, 1.0, 2.0]);
    let layout = FileLayout::from_file(path)?;
    let cn = layout
        .blocks
        .iter()
        .find(|b| b.block_type == "##CN" && b.description.contains("'t'"))
        .unwrap();
    let link = cn.links.iter().find(|l| l.name.starts_with("attachment_addr")).unwrap();
    assert_eq!(link.target, at, "the attachment link is intact");
    Ok(())
}
