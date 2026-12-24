//! `##FH` file history: every file the writer produces carries an entry that
//! names mf4-rs and its version (MDF 4 requires at least one), and cut /
//! merge keep the source's history and add their own entry.

use mf4_rs::block_layout::FileLayout;
use mf4_rs::blocks::common::{BlockParse, DataType};
use mf4_rs::blocks::file_history_block::FileHistoryBlock;
use mf4_rs::blocks::header_block::HeaderBlock;
use mf4_rs::blocks::metadata_block::MetadataBlock;
use mf4_rs::cut::cut_mdf_by_time;
use mf4_rs::error::MdfError;
use mf4_rs::merge::merge_files;
use mf4_rs::parsing::decoder::DecodedValue;
use mf4_rs::writer::MdfWriter;

/// The `<FHcomment>` XML of each `##FH` entry, in chain order.
fn history(path: &str) -> Vec<String> {
    let data = std::fs::read(path).unwrap();
    let hd = HeaderBlock::from_bytes(&data[64..168]).unwrap();
    let mut out = Vec::new();
    let mut addr = hd.file_history_addr as usize;
    while addr != 0 {
        let fh = FileHistoryBlock::from_bytes(&data[addr..]).unwrap();
        assert!(fh.time_ns > 0, "history entry without a time stamp");
        let md = MetadataBlock::from_bytes(&data[fh.comment_addr as usize..]).unwrap();
        out.push(md.xml);
        addr = fh.next_fh_addr as usize;
    }
    out
}

fn write_file(path: &str, start: u64) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path)?;
    w.init_mdf_file()?;
    let cg = w.add_channel_group(Some("G"))?;
    w.add_time_channel(&cg, "Time")?;
    w.add_channel(&cg, "Value", DataType::FloatLE)?;
    w.start_data_block(&cg)?;
    for i in start..start + 10 {
        w.write_record(
            &cg,
            &[DecodedValue::Float(i as f64 * 0.1), DecodedValue::Float(i as f64)],
        )?;
    }
    w.finish_data_block(&cg)?;
    w.finalize()
}

fn tmp(name: &str) -> String {
    std::env::temp_dir().join(name).to_str().unwrap().to_string()
}

fn assert_mf4rs_entry(xml: &str, text: &str) {
    assert!(xml.starts_with("<FHcomment"), "{xml}");
    assert!(xml.contains(&format!("<TX>{text}</TX>")), "{xml}");
    assert!(xml.contains("<tool_id>mf4-rs</tool_id>"), "{xml}");
    assert!(xml.contains("<tool_vendor>mf4-rs</tool_vendor>"), "{xml}");
    assert!(
        xml.contains(&format!("<tool_version>{}</tool_version>", env!("CARGO_PKG_VERSION"))),
        "{xml}"
    );
}

#[test]
fn writer_records_tool_and_version() -> Result<(), MdfError> {
    let path = tmp("fh_writer.mf4");
    write_file(&path, 0)?;
    let entries = history(&path);
    assert_eq!(entries.len(), 1);
    assert_mf4rs_entry(&entries[0], "created");

    // The layout walks the chain: no gaps, one ##FH with its ##MD.
    let layout = FileLayout::from_file(&path)?;
    assert_eq!(layout.blocks.iter().filter(|b| b.block_type == "##FH").count(), 1);
    assert!(layout.gaps.is_empty(), "{:?}", layout.gaps);
    Ok(())
}

#[test]
fn cut_and_merge_keep_history_and_add_an_entry() -> Result<(), MdfError> {
    let (a, b, cut, merged) = (
        tmp("fh_a.mf4"),
        tmp("fh_b.mf4"),
        tmp("fh_cut.mf4"),
        tmp("fh_merged.mf4"),
    );
    write_file(&a, 0)?;
    write_file(&b, 10)?;

    cut_mdf_by_time(&a, &cut, 0.2, 0.5)?;
    let entries = history(&cut);
    assert_eq!(entries.len(), 2);
    assert_mf4rs_entry(&entries[0], "created");
    assert_mf4rs_entry(&entries[1], "cut to the time window [0.2, 0.5] s");

    merge_files(&merged, &cut, &b)?;
    let entries = history(&merged);
    assert_eq!(entries.len(), 3, "the first file's history plus the merge entry");
    assert_mf4rs_entry(&entries[2], "merged from two files");
    assert!(FileLayout::from_file(&merged)?.gaps.is_empty());
    Ok(())
}

/// Patch the little-endian u64 at `offset` of the file at `path`.
fn patch_u64(path: &str, offset: usize, value: u64) {
    let mut data = std::fs::read(path).unwrap();
    data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    std::fs::write(path, data).unwrap();
}

/// File offsets of `hd_fh_first`, the first ##FH block and `hd_dg_first`'s target.
fn offsets(path: &str) -> (usize, usize, u64) {
    let data = std::fs::read(path).unwrap();
    let hd = HeaderBlock::from_bytes(&data[64..168]).unwrap();
    (64 + 32, hd.file_history_addr as usize, hd.first_dg_addr)
}

#[test]
fn history_link_to_another_block_hides_nothing() -> Result<(), MdfError> {
    let (src, cut) = (tmp("fh_bad_link.mf4"), tmp("fh_bad_link_cut.mf4"));
    write_file(&src, 0)?;
    let (hd_fh, _, first_dg) = offsets(&src);
    let before = FileLayout::from_file(&src)?.blocks.len();
    // hd_fh_first -> the first ##DG: not a history entry.
    patch_u64(&src, hd_fh, first_dg);
    let layout = FileLayout::from_file(&src)?;
    assert_eq!(layout.blocks.iter().filter(|b| b.block_type == "##DG").count(), 1);
    assert_eq!(layout.blocks.iter().filter(|b| b.block_type == "##FH").count(), 0);
    // Only the (now unreachable) ##FH and its ##MD are gone.
    assert_eq!(layout.blocks.len(), before - 2);

    cut_mdf_by_time(&src, &cut, 0.2, 0.5)?;
    let entries = history(&cut);
    assert_eq!(entries.len(), 1, "only the cut's own entry");
    assert_mf4rs_entry(&entries[0], "cut to the time window [0.2, 0.5] s");
    Ok(())
}

#[test]
fn corrupt_history_never_fails_cut_or_layout() -> Result<(), MdfError> {
    let (src, cut, merged) = (
        tmp("fh_corrupt.mf4"),
        tmp("fh_corrupt_cut.mf4"),
        tmp("fh_corrupt_merged.mf4"),
    );

    // Comment link far out of range: the entry is skipped, nothing panics.
    write_file(&src, 0)?;
    let (_, fh, _) = offsets(&src);
    patch_u64(&src, fh + 32, u64::MAX - 8);
    cut_mdf_by_time(&src, &cut, 0.2, 0.5)?;
    assert_eq!(history(&cut).len(), 1);
    merge_files(&merged, &src, &cut)?;
    assert_eq!(history(&merged).len(), 1);
    FileLayout::from_file(&src)?;

    // Next link far out of range: the chain ends there.
    write_file(&src, 0)?;
    patch_u64(&src, fh + 24, u64::MAX - 3);
    FileLayout::from_file(&src)?;
    cut_mdf_by_time(&src, &cut, 0.2, 0.5)?;
    assert_eq!(history(&cut).len(), 2);

    // A looping chain is copied once.
    write_file(&src, 0)?;
    patch_u64(&src, fh + 24, fh as u64);
    assert_eq!(
        FileLayout::from_file(&src)?
            .blocks
            .iter()
            .filter(|b| b.block_type == "##FH")
            .count(),
        1
    );
    cut_mdf_by_time(&src, &cut, 0.2, 0.5)?;
    assert_eq!(history(&cut).len(), 2);

    // An oversized block_len ends the chain instead of panicking.
    write_file(&src, 0)?;
    patch_u64(&src, fh + 8, u64::MAX);
    FileLayout::from_file(&src)?;
    cut_mdf_by_time(&src, &cut, 0.2, 0.5)?;
    Ok(())
}
