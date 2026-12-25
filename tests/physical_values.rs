//! What a converted read gives is physical: a conversion that cannot be
//! applied is an error, and the unit is the one of the converted values.

mod common;

use common::{put_u64, raw_block, tmp, u64_at};
use mf4_rs::{DecodedValue, Mdf, MdfError, MdfIndex, MdfWriter, ReadOptions, merge_files};

/// A time channel (`1 * x + 0`) and `v` = 1, 2, 3 (`2 * x + 0`), and the
/// addresses of the `##CN` blocks.
fn write(path: &str) -> (Vec<u8>, [usize; 2]) {
    let mut w = MdfWriter::new(path).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    let t = w.add_time_channel(&g, "t").unwrap();
    let v = w.add_float_channel(&g, "v").unwrap();
    w.add_linear_conversion(&t, 0.0, 1.0).unwrap();
    w.add_linear_conversion(&v, 0.0, 2.0).unwrap();
    w.start_data_block(&g).unwrap();
    for i in 1..=3 {
        w.write_record(&g, &[DecodedValue::Float(i as f64), DecodedValue::Float(i as f64)])
            .unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    let bytes = std::fs::read(path).unwrap();
    let dg = u64_at(&bytes, 64 + 24) as usize;
    let cg = u64_at(&bytes, dg + 24 + 8) as usize;
    let t = u64_at(&bytes, cg + 24 + 8) as usize;
    let v = u64_at(&bytes, t + 24) as usize;
    (bytes, [t, v])
}

fn append(bytes: &mut Vec<u8>, block: Vec<u8>) -> u64 {
    common::pad8(bytes);
    let at = bytes.len() as u64;
    bytes.extend(block);
    at
}

fn text(bytes: &mut Vec<u8>, text: &str) -> u64 {
    let mut data = text.as_bytes().to_vec();
    data.push(0);
    append(bytes, raw_block(b"##TX", &[], &data))
}

/// The answers of `Mdf` and of every kind of index build.
fn check(
    bytes: &[u8],
    what: &str,
    check: impl Fn(&dyn Fn(&str, bool) -> Result<Vec<f64>, MdfError>, Vec<Option<String>>),
) {
    let path = tmp(&format!("physical_{what}.mf4"));
    std::fs::write(&path, bytes).unwrap();
    let mdf = Mdf::from_file(&path).unwrap();
    let units = |groups: Vec<mf4_rs::GroupInfo>| groups[0].channels.iter().map(|c| c.unit.clone()).collect();
    check(
        &|name, raw| mdf.values(name, &ReadOptions::new().raw(raw)),
        units(mdf.groups().unwrap()),
    );
    let mut reader = mf4_rs::index::FileRangeReader::new(&path).unwrap();
    let ranged = MdfIndex::from_range_reader(&mut reader, bytes.len() as u64).unwrap();
    let local = MdfIndex::from_file(&path).unwrap();
    let loaded = MdfIndex::from_json(&local.to_json().unwrap()).unwrap();
    for mut index in [local, ranged, loaded] {
        index.set_source(path.as_str());
        check(
            &|name, raw| index.values(name, &ReadOptions::new().raw(raw)),
            units(index.groups().unwrap()),
        );
    }
}

#[test]
fn a_conversion_that_cannot_be_applied_is_an_error() {
    // Type, coefficients and reference of the conversion.
    let formula = |bytes: &mut Vec<u8>| text(bytes, "X *** nonsense");
    let nothing = |_: &mut Vec<u8>| 0;
    let outside = |_: &mut Vec<u8>| 1 << 40;
    type Reference = fn(&mut Vec<u8>) -> u64;
    let cases: [(&str, u8, &[f64], Reference); 8] = [
        ("formula", 3, &[], formula),
        ("no formula", 3, &[], nothing),
        ("type", 77, &[], nothing),
        ("linear", 1, &[1.0], nothing),
        ("rational", 2, &[1.0, 2.0], nothing),
        ("table", 4, &[], nothing),
        ("range table", 6, &[1.0], nothing),
        ("text", 7, &[1.0, 2.0, 3.0], outside),
    ];
    for (what, kind, values, reference) in cases {
        let (mut bytes, [_, v]) = write(&tmp("physical_source.mf4"));
        let link = reference(&mut bytes);
        let links = [0, 0, 0, 0, link, link, link, link];
        let refs = if link == 0 { 0 } else { values.len() + 1 };
        let mut data = vec![kind, 0, 0, 0];
        data.extend((refs as u16).to_le_bytes());
        data.extend((values.len() as u16).to_le_bytes());
        data.extend([0; 16]);
        values.iter().for_each(|v| data.extend(v.to_le_bytes()));
        let cc = append(&mut bytes, raw_block(b"##CC", &links[..4 + refs], &data));
        put_u64(&mut bytes, v + 24 + 32, cc);
        check(&bytes, &what.replace(' ', "_"), |values, _| {
            let error = values("v", false).unwrap_err();
            assert!(
                matches!(error, MdfError::Unsupported(_) | MdfError::InvalidFile(_)),
                "{what}: {error}"
            );
            assert!(error.to_string().contains("`raw`"), "{what}: {error}");
            assert_eq!(values("v", true).unwrap(), [1.0, 2.0, 3.0], "{what}");
            assert_eq!(values("t", false).unwrap(), [1.0, 2.0, 3.0], "{what}");
        });
    }
}

#[test]
fn the_unit_of_the_conversion_is_used_when_the_channel_has_none() {
    let path = tmp("physical_unit_source.mf4");
    let (mut bytes, channels) = write(&path);
    for (channel, unit) in channels.into_iter().zip(["s", "rpm"]) {
        let unit = text(&mut bytes, unit);
        let cc = u64_at(&bytes, channel + 24 + 32) as usize;
        put_u64(&mut bytes, cc + 24 + 8, unit);
    }
    let some = |unit: &str| Some(unit.to_string());
    check(&bytes, "unit", |_, units| assert_eq!(units, [some("s"), some("rpm")]));

    // A damaged one is no unit, and the file stays readable: a link outside
    // the file, one to another kind of block, and a text longer than the file.
    let mut long = bytes.clone();
    let endless = text(&mut long, "rpm");
    put_u64(&mut long, endless as usize + 8, 1 << 28);
    for (n, link) in [1 << 28, 64, endless].into_iter().enumerate() {
        let mut damaged = long.clone();
        let cc = u64_at(&damaged, channels[1] + 24 + 32) as usize;
        put_u64(&mut damaged, cc + 24 + 8, link);
        check(&damaged, &format!("damaged_unit_{n}"), |values, units| {
            assert_eq!(units, [some("s"), None]);
            assert_eq!(values("v", false).unwrap(), [2.0, 4.0, 6.0]);
        });
    }

    // Channels in different units are not joined.
    let mut other = bytes.clone();
    let kilo = text(&mut other, "krpm");
    let cc = u64_at(&other, channels[1] + 24 + 32) as usize;
    put_u64(&mut other, cc + 24 + 8, kilo);
    let [a, b, out] = ["unit_a", "unit_b", "unit_out"].map(|name| tmp(&format!("physical_{name}.mf4")));
    std::fs::write(&a, &bytes).unwrap();
    for (second, groups) in [(&bytes, 1), (&other, 2)] {
        std::fs::write(&b, second).unwrap();
        merge_files(&out, &a, &b).unwrap();
        assert_eq!(Mdf::from_file(&out).unwrap().groups().unwrap().len(), groups);
    }

    // A time stored in another way keeps the unit its conversion states. (The
    // table gives 1 s for the raw value 1, and so on.)
    let mut table = vec![4, 0, 0, 0, 0, 0, 4, 0];
    table.extend([0; 16]);
    [0.0f64, 0.0, 9.0, 9.0]
        .iter()
        .for_each(|v| table.extend(v.to_le_bytes()));
    let unit = text(&mut bytes, "s");
    let cc = append(&mut bytes, raw_block(b"##CC", &[0, unit, 0, 0], &table));
    put_u64(&mut bytes, channels[0] + 24 + 32, cc);
    std::fs::write(&a, &bytes).unwrap();
    let start = u64_at(&bytes, 64 + 72);
    put_u64(&mut bytes, 64 + 72, start + 10_000_000_000);
    std::fs::write(&b, &bytes).unwrap();
    merge_files(&out, &a, &b).unwrap();
    let merged = Mdf::from_file(&out).unwrap();
    assert_eq!(merged.values("t", None).unwrap(), [1.0, 2.0, 3.0, 11.0, 12.0, 13.0]);
    assert_eq!(merged.channel("t", None).unwrap().unwrap().unit, some("s"));

    // The channel's own unit comes first.
    let own = text(&mut bytes, "1/min");
    put_u64(&mut bytes, channels[1] + 24 + 48, own);
    check(&bytes, "own_unit", |_, units| {
        assert_eq!(units, [some("s"), some("1/min")])
    });
}

/// Text conversions applied directly: a broken reference is an error where the
/// result depends on it, and nothing else gets lost.
#[test]
fn references_of_text_conversions() {
    use DecodedValue::{Float, SignedInteger, String as Text, UnsignedInteger};
    use mf4_rs::blocks::common::BlockParse;
    use mf4_rs::blocks::conversion::ConversionBlock;

    let mut file = vec![0u8; 64];
    let [a, b, d] = ["A", "B", "D"].map(|t| text(&mut file, t));
    let key = text(&mut file, "a");
    let mut line = vec![1, 0, 0, 0, 0, 0, 2, 0];
    line.extend([0; 16]);
    [10.0f64, 2.0].iter().for_each(|v| line.extend(v.to_le_bytes()));
    let line = append(&mut file, raw_block(b"##CC", &[0; 4], &line));
    let far = 1 << 40;
    let apply = |kind: u8, refs: &[u64], values: &[f64], value: DecodedValue| {
        let mut data = vec![kind, 0, 0, 0];
        data.extend((refs.len() as u16).to_le_bytes());
        data.extend((values.len() as u16).to_le_bytes());
        data.extend([0; 16]);
        values.iter().for_each(|v| data.extend(v.to_le_bytes()));
        let mut cc = ConversionBlock::from_bytes(&raw_block(b"##CC", &[&[0; 4], refs].concat(), &data)).unwrap();
        cc.resolve_all_dependencies(&file).unwrap();
        cc.apply_decoded(value, &[]).map_err(|e| e.to_string())
    };
    let t = |text: &str| Text(text.to_string());

    // Range to text: the last reference is the default only behind all ranges.
    let ranges = [0.0, 0.0, 1.0, 1.0, 2.0, 9.0];
    let three = |v| apply(8, &[a, b, line], &ranges, UnsignedInteger(v));
    assert_eq!(three(1).unwrap(), t("B"));
    assert_eq!(three(2).unwrap(), Float(14.0));
    assert_eq!(three(10).unwrap(), UnsignedInteger(10));
    assert_eq!(
        apply(8, &[a, b, d, line], &ranges, UnsignedInteger(10)).unwrap(),
        Float(30.0)
    );
    apply(8, &[a, b], &[0.0, 1.0, 2.0], UnsignedInteger(0)).unwrap_err();
    apply(8, &[a], &[0.0, 0.0, 1.0, 1.0], UnsignedInteger(1)).unwrap_err();
    // Value to text.
    apply(7, &[a], &[0.0, 1.0], UnsignedInteger(1)).unwrap_err();
    assert_eq!(apply(7, &[a, 0], &[0.0, 1.0], UnsignedInteger(1)).unwrap(), t(""));
    // Text to value.
    assert_eq!(apply(9, &[key, far], &[1.0, 2.0, 9.0], t("a")).unwrap(), Float(1.0));
    apply(9, &[far, key], &[1.0, 2.0, 9.0], t("a")).unwrap_err();
    apply(9, &[far], &[1.0, 9.0], t("x")).unwrap_err();
    assert_eq!(apply(9, &[key], &[1.0, 9.0], t("x")).unwrap(), Float(9.0));
    apply(9, &[key], &[1.0, 9.0], SignedInteger(3)).unwrap_err();
    // Text to text.
    assert_eq!(apply(10, &[key, a, d], &[], t("a")).unwrap(), t("A"));
    assert_eq!(apply(10, &[key, a, d], &[], t("x")).unwrap(), t("D"));
    assert_eq!(apply(10, &[key, a, 0], &[], t("x")).unwrap(), t("x"));
    apply(10, &[key, far, d], &[], t("a")).unwrap_err();
    apply(10, &[key, a, far], &[], t("x")).unwrap_err();
    apply(10, &[key, a, d], &[], Float(1.0)).unwrap_err();
    // Bits of a number stored as a float.
    let mask = [f64::from_bits(1)];
    let bits = |value| apply(11, &[a], &mask, value);
    assert_eq!(bits(Float(3.0)), bits(UnsignedInteger(3)));
    bits(Float(0.5)).unwrap_err();
}
