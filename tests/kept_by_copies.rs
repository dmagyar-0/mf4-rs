//! What cut, merge, column conversion, the index and the writer must keep.
//!
//! Each of these tests fails on a small change to the library that no other
//! test noticed (see `review/2026-12-audit-2`, TEST-1 to TEST-8).

mod common;

use common::u64_at as at;
use mf4_rs::blocks::common::{BlockHeader, BlockParse, DataType};
use mf4_rs::blocks::conversion::{ConversionBlock, ConversionType};
use mf4_rs::blocks::text_block::TextBlock;
use mf4_rs::column::to_column_oriented_bytes;
use mf4_rs::{DecodedValue, Mdf, MdfWriter, cut_mdf_by_time, merge_files};

/// How a test group differs from a plain one.
#[derive(Default)]
struct Opt {
    cg_flags: u16,
    sep: u16,
    inval_bit: Option<(u32, u8)>,
    cc: Option<(f64, f64)>,
    range: Option<(f64, f64)>,
    master_flag_bit: Option<u8>,
    base: u8,
}

fn cc(p: (f64, f64), links: [Option<u64>; 4]) -> Vec<u8> {
    ConversionBlock {
        header: BlockHeader {
            id: "##CC".into(),
            reserved0: 0,
            block_len: 0,
            links_nr: 0,
        },
        cc_tx_name: links[0],
        cc_md_unit: links[1],
        cc_md_comment: links[2],
        cc_cc_inverse: links[3],
        cc_ref: vec![],
        cc_type: ConversionType::Linear,
        cc_precision: 0,
        cc_flags: 0,
        cc_ref_count: 0,
        cc_val_count: 2,
        cc_phy_range_min: None,
        cc_phy_range_max: None,
        cc_val: vec![p.0, p.1],
        formula: None,
        resolved_texts: None,
        resolved_conversions: None,
        default_conversion: None,
    }
    .to_bytes()
    .unwrap()
}

/// Groups `G<n>`: t f64, V u8, one invalidation byte whose value is `mask` in record 1
fn write(path: &str, groups: &[Opt]) {
    let mut w = MdfWriter::new(path).unwrap();
    w.init_mdf_file().unwrap();
    for (n, o) in groups.iter().enumerate() {
        let name = w
            .write_block_with_id(&TextBlock::new(&format!("G{n}")).to_bytes().unwrap(), &format!("gn{n}"))
            .unwrap();
        let conv = o.cc.map_or(0, |p| {
            let mut tx = |t: &str| {
                Some(
                    w.write_block_with_id(&TextBlock::new(t).to_bytes().unwrap(), &format!("{t}{n}"))
                        .unwrap(),
                )
            };
            let (a, b, c) = (tx("name"), tx("unit"), tx("comment"));
            let inv = w
                .write_block_with_id(&cc((-p.0, 1.0 / p.1), [None; 4]), &format!("inv{n}"))
                .unwrap();
            w.write_block_with_id(&cc(p, [a, b, c, Some(inv)]), &format!("cc{n}"))
                .unwrap()
        });
        let g = w
            .add_channel_group_with(None, |c| {
                c.flags = o.cg_flags;
                c.path_separator = o.sep;
                c.acq_name_addr = name;
            })
            .unwrap();
        let t = w
            .add_channel_preserving_offsets(&g, None, |c| {
                c.name = Some("t".into());
                c.data_type = DataType::FloatLE;
                c.bit_count = 64;
                c.channel_type = 2;
                c.sync_type = 1;
                if o.master_flag_bit.is_some() {
                    c.flags = 2;
                    c.pos_invalidation_bit = 0;
                }
            })
            .unwrap();
        w.add_channel_preserving_offsets(&g, Some(&t), |c| {
            c.name = Some("V".into());
            c.data_type = DataType::UnsignedIntegerLE;
            c.byte_offset = 8;
            c.bit_count = 8;
            c.conversion_addr = conv;
            if let Some((bit, _)) = o.inval_bit {
                c.flags = 2;
                c.pos_invalidation_bit = bit;
            }
            if let Some((a, b)) = o.range {
                c.flags |= 8;
                c.min_raw_value = a;
                c.max_raw_value = b;
            }
        })
        .unwrap();
        w.start_data_block_for_cg_raw(&g, 0, 9, 1).unwrap();
        for i in 0..4u8 {
            let mut r = (i as f64).to_le_bytes().to_vec();
            r.push(o.base + i);
            r.push(if let Some(at) = o.master_flag_bit {
                u8::from(i == at)
            } else if i == 1 {
                o.inval_bit.map_or(0, |b| b.1)
            } else {
                0
            });
            w.write_raw_record(&g, &r).unwrap();
        }
        w.finish_data_block(&g).unwrap();
    }
    w.finalize().unwrap();
}
fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// A path in `d`.
fn p(d: &tempfile::TempDir, n: &str) -> String {
    d.path().join(n).to_str().unwrap().into()
}

#[test]
fn cut_keeps_group_flags_separator() {
    let d = tempdir();
    write(
        &p(&d, "a"),
        &[Opt {
            cg_flags: 0b110,
            sep: b'/' as u16,
            ..Default::default()
        }],
    );
    cut_mdf_by_time(&p(&d, "a"), &p(&d, "o"), 0.0, 9.0).unwrap();
    let m = Mdf::from_file(&p(&d, "o")).unwrap();
    let g = m.channel_groups();
    let b = &g[0].raw_channel_group().block;
    assert_eq!(b.flags & 0b110, 0b110, "flags");
}

#[test]
fn cut_keeps_separator() {
    let d = tempdir();
    write(
        &p(&d, "a"),
        &[Opt {
            sep: b'/' as u16,
            ..Default::default()
        }],
    );
    cut_mdf_by_time(&p(&d, "a"), &p(&d, "o"), 0.0, 9.0).unwrap();
    let m = Mdf::from_file(&p(&d, "o")).unwrap();
    let g = m.channel_groups();
    assert_eq!(g[0].raw_channel_group().block.path_separator, b'/' as u16);
}

#[test]
fn column_keeps_separator() {
    let d = tempdir();
    write(
        &p(&d, "a"),
        &[Opt {
            sep: b'/' as u16,
            ..Default::default()
        }],
    );
    let (o, _) = to_column_oriented_bytes(&std::fs::read(p(&d, "a")).unwrap(), &Default::default()).unwrap();
    let m = Mdf::from_bytes(o).unwrap();
    assert!(
        m.channel_groups()
            .iter()
            .all(|g| g.raw_channel_group().block.path_separator == b'/' as u16)
    );
}

#[test]
fn cut_keeps_conversion_links() {
    let d = tempdir();
    write(
        &p(&d, "a"),
        &[Opt {
            cc: Some((1.0, 2.0)),
            ..Default::default()
        }],
    );
    cut_mdf_by_time(&p(&d, "a"), &p(&d, "o"), 0.0, 9.0).unwrap();
    let bytes = std::fs::read(p(&d, "o")).unwrap();
    let m = Mdf::from_file(&p(&d, "o")).unwrap();
    let g = m.channel_groups();
    let c = ConversionBlock::from_bytes(&bytes[g[0].channels()[1].block().conversion_addr as usize..]).unwrap();
    let text = |a: Option<u64>| TextBlock::from_bytes(&bytes[a.unwrap() as usize..]).unwrap().text;
    assert_eq!(
        (text(c.cc_tx_name), text(c.cc_md_unit), text(c.cc_md_comment)),
        ("name".into(), "unit".into(), "comment".into())
    );
    let inv = ConversionBlock::from_bytes(&bytes[c.cc_cc_inverse.expect("inverse") as usize..]).unwrap();
    assert_eq!(inv.cc_val, [-1.0, 0.5]);
}
/// Merge two one-group files; the values of `V` per group.
fn merged(a: Opt, b: Opt) -> Vec<Vec<Option<DecodedValue>>> {
    let d = tempdir();
    write(&p(&d, "a"), &[a]);
    write(&p(&d, "b"), &[b]);
    merge_files(&p(&d, "o"), &p(&d, "a"), &p(&d, "b")).unwrap();
    let m = Mdf::from_file(&p(&d, "o")).unwrap();
    m.channel_groups()
        .iter()
        .map(|g| g.channels()[1].decoded_values().unwrap())
        .collect()
}

#[test]
fn merge_keeps_groups_apart_with_other_invalidation_bit() {
    let v = merged(
        Opt {
            inval_bit: Some((0, 1)),
            ..Default::default()
        },
        Opt {
            inval_bit: Some((3, 8)),
            ..Default::default()
        },
    );
    assert_eq!(v.len(), 2);
    for v in v {
        assert_eq!(
            v.iter().map(Option::is_none).collect::<Vec<_>>(),
            [false, true, false, false]
        );
    }
}

#[test]
fn merge_keeps_groups_apart_with_other_conversion() {
    let v = merged(
        Opt {
            cc: Some((0.0, 2.0)),
            ..Default::default()
        },
        Opt {
            cc: Some((0.0, 3.0)),
            ..Default::default()
        },
    );
    assert_eq!(v.len(), 2);
    assert_eq!(
        (&v[0][3], &v[1][3]),
        (&Some(DecodedValue::Float(6.0)), &Some(DecodedValue::Float(9.0)))
    );
}

#[test]
fn merge_joins_value_ranges() {
    let d = tempdir();
    write(
        &p(&d, "a"),
        &[Opt {
            range: Some((0.0, 3.0)),
            ..Default::default()
        }],
    );
    write(
        &p(&d, "b"),
        &[Opt {
            range: Some((5.0, 8.0)),
            base: 5,
            ..Default::default()
        }],
    );
    merge_files(&p(&d, "o"), &p(&d, "a"), &p(&d, "b")).unwrap();
    let m = Mdf::from_file(&p(&d, "o")).unwrap();
    let g = m.channel_groups();
    assert_eq!(g.len(), 1);
    let ch = g[0].channels();
    let c = ch[1].block();
    assert_eq!((c.flags & 8, c.min_raw_value, c.max_raw_value), (8, 0.0, 8.0));
}

#[test]
fn time_axes_with_other_invalid_samples_are_not_shared() {
    let d = tempdir();
    write(
        &p(&d, "a"),
        &[
            Opt {
                master_flag_bit: Some(1),
                ..Default::default()
            },
            Opt {
                master_flag_bit: Some(2),
                ..Default::default()
            },
        ],
    );
    let (_, r) = to_column_oriented_bytes(&std::fs::read(p(&d, "a")).unwrap(), &Default::default()).unwrap();
    assert_eq!((r.time_groups, r.shared_time_groups), (2, 0));
}

#[test]
fn vlsd_window_ends_with_an_empty_last_entry() {
    let d = tempdir();
    let f = p(&d, "v");
    let mut w = MdfWriter::new(&f).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_time_channel(&g, "t").unwrap();
    w.add_string_channel(&g, "S").unwrap();
    w.start_data_block(&g).unwrap();
    for (i, s) in ["a", "bb", ""].iter().enumerate() {
        w.write_record(
            &g,
            &[DecodedValue::Float(i as f64), DecodedValue::String(s.to_string())],
        )
        .unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    let i = mf4_rs::MdfIndex::from_file(&f).unwrap();
    let o = mf4_rs::ReadOptions::new().records(1, 2);
    let got = i
        .open(mf4_rs::index::SliceRangeReader::new(std::fs::read(&f).unwrap()))
        .read("S", &o)
        .unwrap();
    assert_eq!(got.values, Mdf::from_file(&f).unwrap().read("S", &o).unwrap().values);
    assert_eq!(got.values[1], Some(DecodedValue::String("".into())));
}

#[test]
fn a_longer_last_block_is_not_an_equal_length_list() {
    let d = tempdir();
    let f = p(&d, "v");
    let mut w = MdfWriter::new(&f).unwrap();
    w.init_mdf_file().unwrap();
    let a = w.add_channel_group(Some("A")).unwrap();
    w.add_time_channel(&a, "t").unwrap();
    let b = w.add_channel_group(Some("B")).unwrap();
    w.add_time_channel(&b, "t").unwrap();
    w.start_data_block(&a).unwrap();
    w.start_data_block(&b).unwrap();
    for (g, n) in [(&a, 1), (&b, 1), (&a, 5)] {
        for i in 0..n {
            w.write_record(g, &[DecodedValue::Float(i as f64)]).unwrap();
        }
    }
    w.finish_data_block(&a).unwrap();
    w.finish_data_block(&b).unwrap();
    w.finalize().unwrap();
    let x = std::fs::read(&f).unwrap();
    let dg = at(&x, 88) as usize;
    let dl = at(&x, dg + 40) as usize;
    assert_eq!(&x[dl..dl + 4], b"##DL");
    let flags = x[dl + 24 + 8 * at(&x, dl + 16) as usize];
    assert_eq!(flags & 1, 0);
    let v: Vec<u64> = (0..2).map(|i| at(&x, dl + 24 + 8 * 3 + 8 + 8 * i)).collect();
    assert_eq!(v, [0, 8]);
}

#[test]
fn a_virtual_master_group_keeps_its_smaller_cycle_count() {
    let d = tempdir();
    let f = p(&d, "v");
    let mut w = MdfWriter::new(&f).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    let t = w
        .add_channel_with(&g, None, |c| {
            c.name = Some("t".into());
            c.data_type = DataType::UnsignedIntegerLE;
            c.channel_type = 3;
            c.sync_type = 1;
            c.bit_count = 0;
        })
        .unwrap();
    w.add_channel_with(&g, Some(&t), |c| {
        c.name = Some("V".into());
        c.data_type = DataType::UnsignedIntegerLE;
        c.bit_count = 32;
    })
    .unwrap();
    w.start_data_block_for_cg(&g, 0).unwrap();
    for i in 0..10 {
        w.write_record(
            &g,
            &[DecodedValue::UnsignedInteger(i), DecodedValue::UnsignedInteger(i)],
        )
        .unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    let (mut x, _) = to_column_oriented_bytes(&std::fs::read(&f).unwrap(), &Default::default()).unwrap();
    let mut dg = at(&x, 88) as usize;
    let mut patched = 0;
    while dg != 0 {
        let cg = at(&x, dg + 32) as usize;
        let c = cg + 24 + 8 * at(&x, cg + 16) as usize;
        if x[c + 24..c + 28] == [0; 4] {
            x[c + 8..c + 16].copy_from_slice(&3u64.to_le_bytes());
            patched += 1;
        }
        dg = at(&x, dg + 24) as usize;
    }
    assert_eq!(patched, 1);
    let i = mf4_rs::MdfIndex::from_bytes(x.clone()).unwrap();
    let n = i
        .open(mf4_rs::index::SliceRangeReader::new(x.clone()))
        .read("t", None)
        .unwrap()
        .values
        .len();
    assert_eq!(
        (
            Mdf::from_bytes(x.clone())
                .unwrap()
                .read("t", None)
                .unwrap()
                .values
                .len(),
            n
        ),
        (3, 3)
    );
}

#[test]
fn column_drops_a_virtual_master_shorter_than_its_users() {
    let d = tempdir();
    let f = p(&d, "v");
    let mut w = MdfWriter::new(&f).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    let t = w
        .add_channel_with(&g, None, |c| {
            c.name = Some("t".into());
            c.data_type = DataType::UnsignedIntegerLE;
            c.channel_type = 3;
            c.sync_type = 1;
            c.bit_count = 0;
        })
        .unwrap();
    w.add_channel_with(&g, Some(&t), |c| {
        c.name = Some("V".into());
        c.data_type = DataType::UnsignedIntegerLE;
        c.bit_count = 32;
    })
    .unwrap();
    w.start_data_block_for_cg(&g, 0).unwrap();
    for i in 0..10 {
        w.write_record(
            &g,
            &[DecodedValue::UnsignedInteger(i), DecodedValue::UnsignedInteger(i)],
        )
        .unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    let (mut x, _) = to_column_oriented_bytes(&std::fs::read(&f).unwrap(), &Default::default()).unwrap();
    let mut dg = at(&x, 88) as usize;
    while dg != 0 {
        let cg = at(&x, dg + 32) as usize;
        let c = cg + 24 + 8 * at(&x, cg + 16) as usize;
        if x[c + 24..c + 28] == [0; 4] {
            x[c + 8..c + 16].copy_from_slice(&3u64.to_le_bytes());
        }
        dg = at(&x, dg + 24) as usize;
    }
    let (_, r) = to_column_oriented_bytes(&x, &Default::default()).unwrap();
    assert!(
        r.skipped_channels
            .iter()
            .any(|s| s.contains("remote master dropped (10 records, master group has 3)")),
        "{r:?}"
    );
}
