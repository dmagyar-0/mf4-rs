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
        w.write_record(&cg, &[DecodedValue::Float(i as f64 * 0.1), DecodedValue::Float(i as f64)])?;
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
    let (a, b, cut, merged) =
        (tmp("fh_a.mf4"), tmp("fh_b.mf4"), tmp("fh_cut.mf4"), tmp("fh_merged.mf4"));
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
