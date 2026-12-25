//! What cut, merge and column conversion must carry over, and which broken
//! inputs they must refuse because the output would hold wrong values.

mod common;

use common::{put_u64, raw_block, tmp, u64_at};
use mf4_rs::column::to_column_oriented_bytes;
use mf4_rs::{
    DecodedValue, Mdf, MdfError, MdfIndex, MdfWriter, ReadOptions, cut_mdf_by_time, cut_mdf_by_utc, merge_files,
};

const CN_CONVERSION: usize = 56;
const CN_DATA: usize = 64;
const CN_TYPE: usize = 88;

/// Groups of a time channel and an integer channel, `records` records each,
/// time = record number. The integers get the conversion `5 + 2x`.
fn write(path: &str, groups: &[(&str, &str, &str)], records: u64) {
    let mut w = MdfWriter::new(path).unwrap();
    w.init_mdf_file().unwrap();
    w.set_start_time(1_000_000_000_000).unwrap();
    for (group, time, value) in groups {
        let g = w.add_channel_group(Some(group)).unwrap();
        w.add_time_channel(&g, time).unwrap();
        let v = w.add_int_channel(&g, value).unwrap();
        w.add_linear_conversion(&v, 5.0, 2.0).unwrap();
        w.start_data_block(&g).unwrap();
        for i in 0..records {
            w.write_record(&g, &[DecodedValue::Float(i as f64), DecodedValue::UnsignedInteger(i)])
                .unwrap();
        }
        w.finish_data_block(&g).unwrap();
    }
    w.finalize().unwrap();
}

fn dgs(b: &[u8]) -> Vec<usize> {
    let next = |at: u64| (at != 0).then_some(at as usize);
    std::iter::successors(next(u64_at(b, 64 + 24)), |&dg| next(u64_at(b, dg + 24))).collect()
}

/// The `##CN` blocks of the data group at `dg`.
fn cns(b: &[u8], dg: usize) -> Vec<usize> {
    let cg = u64_at(b, dg + 32) as usize;
    let next = |at: u64| (at != 0).then_some(at as usize);
    std::iter::successors(next(u64_at(b, cg + 32)), |&cn| next(u64_at(b, cn + 24))).collect()
}

fn append(b: &mut Vec<u8>, block: Vec<u8>) -> u64 {
    b.resize(b.len().next_multiple_of(8), 0);
    let at = b.len() as u64;
    b.extend(block);
    at
}

fn convert(input: &str) -> Result<Vec<u8>, MdfError> {
    to_column_oriented_bytes(&std::fs::read(input).unwrap(), &Default::default()).map(|(bytes, _)| bytes)
}

/// The outputs of cut (everything), merge (with itself) and conversion.
fn outputs(input: &str) -> [Result<Vec<u8>, MdfError>; 3] {
    let out = format!("{input}.out");
    let read = |()| std::fs::read(&out).unwrap();
    [
        cut_mdf_by_time(input, &out, 0.0, 1e9).map(read),
        merge_files(&out, input, input).map(read),
        convert(input),
    ]
}

fn text(b: &[u8], at: u64) -> String {
    let at = at as usize;
    let end = at + u64_at(b, at + 8) as usize;
    String::from_utf8_lossy(&b[at + 24..end])
        .trim_end_matches('\0')
        .to_string()
}

#[test]
fn header_and_data_group_comments_are_kept() {
    let path = tmp("details_comments.mf4");
    write(&path, &[("G", "t", "v")], 3);
    let mut b = std::fs::read(&path).unwrap();
    let file_comment = append(&mut b, raw_block(b"##TX", &[], b"the file\0"));
    let group_comment = append(&mut b, raw_block(b"##TX", &[], b"the group\0"));
    put_u64(&mut b, 64 + 64, file_comment);
    b[64 + 86] = 3;
    put_u64(&mut b, 64 + 88, 1.5f64.to_bits());
    put_u64(&mut b, 64 + 96, 2000f64.to_bits());
    let dg = dgs(&b)[0];
    put_u64(&mut b, dg + 48, group_comment);
    std::fs::write(&path, &b).unwrap();
    for out in outputs(&path) {
        let out = out.unwrap();
        assert_eq!(text(&out, u64_at(&out, 64 + 64)), "the file");
        assert_eq!(out[64 + 86..64 + 104], b[64 + 86..64 + 104]);
        assert_eq!(text(&out, u64_at(&out, dgs(&out)[0] + 48)), "the group");
    }
}

#[test]
fn an_unusable_conversion_is_refused_instead_of_dropped() {
    let path = tmp("details_conversion.mf4");
    write(&path, &[("G", "t", "v")], 3);
    let original = std::fs::read(&path).unwrap();
    let cn = cns(&original, dgs(&original)[0])[1];
    let cc = u64_at(&original, cn + CN_CONVERSION);

    // Outside the file.
    let mut b = original.clone();
    put_u64(&mut b, cn + CN_CONVERSION, 1 << 40);
    std::fs::write(&path, &b).unwrap();
    for out in outputs(&path) {
        assert!(matches!(out, Err(MdfError::TooShortBuffer { .. })), "{:?}", out.err());
    }

    // Another kind of block.
    let mut b = original.clone();
    put_u64(&mut b, cn + CN_CONVERSION, dgs(&original)[0] as u64);
    std::fs::write(&path, &b).unwrap();
    for out in outputs(&path) {
        assert!(matches!(out, Err(MdfError::BlockIDError { .. })), "{:?}", out.err());
    }

    // Value to text (type 7) whose default is the conversion itself.
    let mut b = original.clone();
    let mut data = vec![7u8, 0, 0, 0, 1, 0, 0, 0];
    data.extend([0; 16]);
    let at = append(&mut b, raw_block(b"##CC", &[0; 5], &data));
    put_u64(&mut b, at as usize + 24 + 4 * 8, at);
    put_u64(&mut b, cn + CN_CONVERSION, at);
    std::fs::write(&path, &b).unwrap();
    for out in outputs(&path) {
        assert!(
            matches!(out, Err(MdfError::ConversionChainCycle { address }) if address == at),
            "{:?}",
            out.err()
        );
    }

    // Value to text whose default lies outside the file: a copy without it
    // would give the raw value where the original gives an error. As the
    // inverse of a usable conversion, which no value depends on, it is dropped.
    let mut b = original.clone();
    let broken = append(&mut b, raw_block(b"##CC", &[0, 0, 0, 0, 1 << 40], &data));
    let mut inverse = b.clone();
    put_u64(&mut b, cn + CN_CONVERSION, broken);
    std::fs::write(&path, &b).unwrap();
    for out in outputs(&path) {
        assert!(matches!(out, Err(MdfError::BlockLinkError(_))), "{:?}", out.err());
    }
    put_u64(&mut inverse, cc as usize + 24 + 3 * 8, broken);
    std::fs::write(&path, &inverse).unwrap();
    for out in outputs(&path) {
        assert!(out.is_ok(), "{:?}", out.err());
    }

    // Two linear conversions that name each other as inverse are fine.
    let mut b = original.clone();
    let len = u64_at(&b, cc as usize + 8) as usize;
    let mut other = b[cc as usize..cc as usize + len].to_vec();
    put_u64(&mut other, 24 + 3 * 8, cc);
    let other = append(&mut b, other);
    put_u64(&mut b, cc as usize + 24 + 3 * 8, other);
    std::fs::write(&path, &b).unwrap();
    for out in outputs(&path) {
        let out = out.unwrap();
        let result = tmp("details_inverse_out.mf4");
        std::fs::write(&result, &out).unwrap();
        let values = Mdf::from_file(&result).unwrap().values("v", None).unwrap();
        assert_eq!(values[..3], [5.0, 7.0, 9.0]);
        let mdf_layout = |at: u64| u64_at(&out, at as usize + 24 + 3 * 8);
        let cc = dgs(&out)
            .into_iter()
            .flat_map(|dg| cns(&out, dg))
            .map(|cn| u64_at(&out, cn + CN_CONVERSION))
            .find(|&cc| cc != 0)
            .unwrap();
        assert_eq!(mdf_layout(mdf_layout(cc)), cc, "both links are kept");
    }
}

#[test]
fn a_source_link_outside_the_file_is_dropped_by_all() {
    let path = tmp("details_source.mf4");
    write(&path, &[("G", "t", "v")], 3);
    let mut b = std::fs::read(&path).unwrap();
    let cn = cns(&b, dgs(&b)[0])[1];
    put_u64(&mut b, cn + 48, 1 << 40);
    std::fs::write(&path, &b).unwrap();
    for out in outputs(&path) {
        assert!(out.is_ok(), "{:?}", out.err());
    }
}

#[test]
fn a_shared_time_axis_needs_the_same_name() {
    let path = tmp("details_time_names.mf4");
    write(
        &path,
        &[("A", "time_a", "v"), ("B", "time_b", "w"), ("C", "time_a", "x")],
        10,
    );
    let out = tmp("details_time_names_out.mf4");
    std::fs::write(&out, convert(&path).unwrap()).unwrap();
    let mdf = Mdf::from_file(&out).unwrap();
    assert_eq!(mdf.channel_names().unwrap(), ["time_a", "v", "time_b", "w", "x"]);
    assert_eq!(mdf.values("time_b", None).unwrap().len(), 10);
    // A and C still share one.
    assert_eq!(dgs(&std::fs::read(&out).unwrap()).len(), 5);
}

#[test]
fn a_maximum_length_channel_keeps_the_link_to_its_size() {
    let path = tmp("details_mlsd.mf4");
    write(&path, &[("G", "t", "size"), ("G2", "t", "v")], 3);
    let mut b = std::fs::read(&path).unwrap();
    // The time channel's bytes become a byte array of variable length.
    let cn = cns(&b, dgs(&b)[0]);
    b[cn[0] + CN_TYPE] = 5;
    b[cn[0] + CN_TYPE + 1] = 0;
    b[cn[0] + CN_TYPE + 2] = 10;
    put_u64(&mut b, cn[0] + CN_DATA, cn[1] as u64);
    std::fs::write(&path, &b).unwrap();
    let [cut, merged, _] = outputs(&path);
    for out in [cut.unwrap(), merged.unwrap()] {
        let cn = cns(&out, dgs(&out)[0]);
        assert_eq!(u64_at(&out, cn[0] + CN_DATA), cn[1] as u64);
    }
}

#[test]
fn a_utc_cut_keeps_angle_groups_whole() {
    let path = tmp("details_angle.mf4");
    write(&path, &[("Time", "t", "v"), ("Crank", "angle", "p")], 10);
    let mut b = std::fs::read(&path).unwrap();
    let cn = cns(&b, dgs(&b)[1])[0];
    b[cn + CN_TYPE + 1] = 2;
    std::fs::write(&path, &b).unwrap();
    let out = tmp("details_angle_out.mf4");
    let start = 1_000_000_000_000i64;
    cut_mdf_by_utc(&path, &out, start + 2_000_000_000, start + 4_000_000_000).unwrap();
    let count = |name| Mdf::from_file(&out).unwrap().values(name, None).unwrap().len();
    assert_eq!((count("v"), count("p")), (3, 10));
    // Bounds in the masters' own units apply to both.
    cut_mdf_by_time(&path, &out, 2.0, 4.0).unwrap();
    assert_eq!((count("v"), count("p")), (3, 3));
}

#[test]
fn cut_refuses_nan_bounds() {
    let path = tmp("details_nan.mf4");
    write(&path, &[("G", "t", "v")], 3);
    let before = std::fs::read(&path).unwrap();
    for (start, end) in [(f64::NAN, 1.0), (0.0, f64::NAN)] {
        let result = cut_mdf_by_time(&path, &path, start, end);
        assert!(matches!(result, Err(MdfError::InvalidArgument(_))));
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// Ten records with time = value = record number; the times of `flagged` have
/// their invalidation bit set.
fn write_flagged(path: &str, flagged: &[u64], nan: Option<u64>) {
    let mut w = MdfWriter::new(path).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group_with(None, |g| g.invalidation_bytes_nr = 1).unwrap();
    let t = w.add_time_channel(&g, "t").unwrap();
    w.add_int_channel(&g, "v").unwrap();
    let position = w.get_block_position(&t).unwrap() as usize;
    w.start_data_block(&g).unwrap();
    for i in 0..10u64 {
        let time = if nan == Some(i) { f64::NAN } else { i as f64 };
        let mut record = time.to_le_bytes().to_vec();
        record.extend(i.to_le_bytes());
        record.push(flagged.contains(&i).into());
        w.write_raw_record(&g, &record).unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    let mut b = std::fs::read(path).unwrap();
    b[position + 100] = 2; // cn_flags: the invalidation bit counts
    std::fs::write(path, &b).unwrap();
}

#[test]
fn time_windows_ignore_the_invalidation_bit_of_the_time() {
    let path = tmp("details_flagged.mf4");
    for (flagged, all) in [(&[4][..], false), (&[0, 9], false), (&[], true)] {
        write_flagged(&path, flagged, None);
        if all {
            let mut b = std::fs::read(&path).unwrap();
            let cn = cns(&b, dgs(&b)[0])[0];
            b[cn + 100] = 1;
            std::fs::write(&path, &b).unwrap();
        }
        let mdf = Mdf::from_file(&path).unwrap();
        let index = MdfIndex::from_file(&path).unwrap();
        for (start, end) in [(2.0, 8.0), (6.0, 8.0), (0.0, 9.0), (4.0, 4.0)] {
            let options = ReadOptions::new().time(Some(start), Some(end));
            let want: Vec<f64> = (start as u64..=end as u64).map(|i| i as f64).collect();
            assert_eq!(mdf.values("v", &options).unwrap(), want);
            assert_eq!(index.values("v", &options).unwrap(), want);
            assert_eq!(mdf.values("t", &options).unwrap().len(), want.len());
            assert_eq!(index.values("t", &options).unwrap().len(), want.len());
        }
    }
}

#[test]
fn a_nan_time_that_the_search_meets_is_an_error() {
    let path = tmp("details_nan_time.mf4");
    write_flagged(&path, &[], Some(4));
    let options = ReadOptions::new().time(Some(6.0), Some(8.0));
    let mdf = Mdf::from_file(&path).unwrap().values("v", &options);
    let index = MdfIndex::from_file(&path).unwrap().values("v", &options);
    for result in [mdf, index] {
        assert!(matches!(result, Err(MdfError::InvalidArgument(_))), "{result:?}");
    }
}
