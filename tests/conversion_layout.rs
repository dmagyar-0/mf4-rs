//! `##CC` block layout (MDF 4.1 §6.17): the data section always stores
//! `cc_phy_range_min` / `cc_phy_range_max` before `cc_val`, whether or not
//! flag bit 1 marks them valid. mf4-rs once left them out of linear
//! conversions, so spec readers (asammdf) dropped the conversion.

use mf4_rs::blocks::common::BlockParse;
use mf4_rs::blocks::conversion::{ConversionBlock, ConversionType};
use mf4_rs::{Mdf, MdfWriter};

fn f64_at(bytes: &[u8], at: usize) -> f64 {
    f64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// Every `##CC` block in `bytes`, as (offset, block bytes).
fn cc_blocks(bytes: &[u8]) -> Vec<(usize, &[u8])> {
    (0..bytes.len().saturating_sub(24))
        .step_by(8)
        .filter(|&i| &bytes[i..i + 4] == b"##CC")
        .map(|i| (i, &bytes[i..i + u64_at(bytes, i + 8) as usize]))
        .collect()
}

#[test]
fn written_conversions_store_the_physical_range_fields() {
    let dir = tempfile_dir();
    let path = dir.join("linear_layout.mf4");
    let path_s = path.to_str().unwrap();

    let mut w = MdfWriter::new(path_s).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_time_channel(&g, "Time").unwrap();
    let speed = w.add_int_channel(&g, "Speed").unwrap();
    w.add_linear_conversion(&speed, 10.0, 2.0).unwrap();
    let gear = w.add_int_channel(&g, "Gear").unwrap();
    w.add_value_to_text_conversion(&gear, &[(0, "N"), (1, "D")], "?").unwrap();
    w.finalize().unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let blocks = cc_blocks(&bytes);
    assert_eq!(blocks.len(), 2, "expected two ##CC blocks");
    for (_, block) in blocks {
        let links = u64_at(block, 16) as usize;
        let data = 24 + links * 8;
        let flags = u16::from_le_bytes([block[data + 2], block[data + 3]]);
        let val_count = u16::from_le_bytes([block[data + 6], block[data + 7]]) as usize;
        // type, precision, flags, ref count, val count, range min, range max, values
        assert_eq!(block.len(), data + 8 + 16 + val_count * 8, "##CC length");
        assert_eq!(flags & 0b10, 0, "no physical range is declared valid");
        let vals: Vec<f64> = (0..val_count).map(|i| f64_at(block, data + 24 + i * 8)).collect();
        match block[data] {
            1 => assert_eq!(vals, vec![10.0, 2.0]),
            7 => assert_eq!(vals, vec![0.0, 1.0]),
            other => panic!("unexpected conversion type {other}"),
        }
    }

    let mdf = Mdf::from_file(path_s).unwrap();
    let conv = mdf.conversion("Speed", None).unwrap().unwrap();
    assert_eq!(conv.values, vec![10.0, 2.0]);
    assert_eq!(conv.physical_range, None);
    let _ = std::fs::remove_dir_all(dir);
}

/// Files written before the fix (no range fields) still parse correctly.
#[test]
fn legacy_conversion_without_range_fields_still_parses() {
    let mut block = Vec::new();
    block.extend_from_slice(b"##CC");
    block.extend_from_slice(&[0u8; 4]);
    block.extend_from_slice(&80u64.to_le_bytes()); // 24 + 32 + 8 + 16
    block.extend_from_slice(&4u64.to_le_bytes());
    block.extend_from_slice(&[0u8; 32]);
    block.extend_from_slice(&[1, 0, 0, 0, 0, 0, 2, 0]);
    block.extend_from_slice(&10.0f64.to_le_bytes());
    block.extend_from_slice(&2.0f64.to_le_bytes());

    let cc = ConversionBlock::from_bytes(&block).unwrap();
    assert!(matches!(cc.cc_type, ConversionType::Linear));
    assert_eq!(cc.cc_val, vec![10.0, 2.0]);
    assert_eq!(cc.cc_phy_range_min, None);

    // Re-serialising writes the spec layout, which reads back the same values.
    let fixed = cc.to_bytes().unwrap();
    assert_eq!(fixed.len(), 96);
    let back = ConversionBlock::from_bytes(&fixed).unwrap();
    assert_eq!(back.cc_val, vec![10.0, 2.0]);
}

fn tempfile_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mf4rs_conversion_layout_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
