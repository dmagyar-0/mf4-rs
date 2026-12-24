//! `##SI` signal / acquisition sources: every reader reports them on
//! `ChannelInfo::source` and `GroupInfo::source`, the index stores each
//! distinct source once, and a broken source link never fails a lookup or an
//! index build.

use mf4_rs::blocks::source_block::SourceBlock;
use mf4_rs::blocks::text_block::TextBlock;
use mf4_rs::index::FileRangeReader;
use mf4_rs::{DecodedValue, GroupInfo, Mdf, MdfError, MdfIndex, MdfWriter, SourceInfo};

/// `cn_si_source` / `cg_si_acq_source` link offsets inside their blocks.
const CN_SOURCE_LINK: u64 = 24 + 3 * 8;
const CG_SOURCE_LINK: u64 = 24 + 3 * 8;

fn write_text(w: &mut MdfWriter, text: &str) -> Result<u64, MdfError> {
    w.write_block(&TextBlock::new(text).to_bytes()?)
}

fn write_source(
    w: &mut MdfWriter,
    name: &str,
    path: &str,
    comment: Option<&str>,
    source_type: u8,
    bus_type: u8,
    flags: u8,
) -> Result<u64, MdfError> {
    let name_addr = write_text(w, name)?;
    let path_addr = write_text(w, path)?;
    let comment_addr = match comment {
        Some(c) => write_text(w, c)?,
        None => 0,
    };
    let block = SourceBlock {
        name_addr,
        path_addr,
        comment_addr,
        source_type,
        bus_type,
        flags,
        ..Default::default()
    };
    w.write_block(&block.to_bytes()?)
}

fn link(w: &mut MdfWriter, id: &str, at: u64, target: u64) -> Result<(), MdfError> {
    let pos = w.get_block_position(id).expect("block position");
    w.update_link(pos + at, target)
}

/// Two groups: "Engine" (acquired by a tool) whose `Speed` comes from an ECU
/// on CAN and `Rpm` from a second, identical `##SI` block; "Body" whose
/// `Door` has a simulated LIN source and whose `Broken` channel links to a
/// text block instead of an `##SI`.
fn write_fixture(path: &str) -> Result<(), MdfError> {
    let mut w = MdfWriter::new(path)?;
    w.init_mdf_file()?;

    let engine = w.add_channel_group(Some("Engine"))?;
    w.add_time_channel(&engine, "Time")?;
    let speed = w.add_float_channel(&engine, "Speed")?;
    let rpm = w.add_float_channel(&engine, "Rpm")?;

    let body = w.add_channel_group(Some("Body"))?;
    w.add_time_channel(&body, "Time")?;
    let door = w.add_float_channel(&body, "Door")?;
    let broken = w.add_float_channel(&body, "Broken")?;

    let ecu = write_source(&mut w, "Engine_ECU", "CAN1", Some("engine control"), 1, 2, 0)?;
    let ecu_copy = write_source(&mut w, "Engine_ECU", "CAN1", Some("engine control"), 1, 2, 0)?;
    let tool = write_source(&mut w, "Logger", "XCP", None, 4, 0, 0)?;
    let lin = write_source(&mut w, "Door_ECU", "LIN2", None, 1, 3, 1)?;
    let not_a_source = write_text(&mut w, "not an ##SI block")?;
    link(&mut w, &speed, CN_SOURCE_LINK, ecu)?;
    link(&mut w, &rpm, CN_SOURCE_LINK, ecu_copy)?;
    link(&mut w, &engine, CG_SOURCE_LINK, tool)?;
    link(&mut w, &door, CN_SOURCE_LINK, lin)?;
    link(&mut w, &broken, CN_SOURCE_LINK, not_a_source)?;

    for group in [&engine, &body] {
        w.start_data_block(group)?;
        for i in 0..5 {
            let v = i as f64;
            w.write_record(
                group,
                &[
                    DecodedValue::Float(v),
                    DecodedValue::Float(v * 2.0),
                    DecodedValue::Float(v * 3.0),
                ],
            )?;
        }
        w.finish_data_block(group)?;
    }
    w.finalize()
}

fn source(
    name: &str,
    path: &str,
    comment: Option<&str>,
    source_type: &str,
    bus_type: &str,
    simulated: bool,
) -> SourceInfo {
    serde_json::from_value(serde_json::json!({
        "name": name,
        "path": path,
        "comment": comment,
        "sourceType": source_type,
        "busType": bus_type,
        "simulated": simulated,
    }))
    .unwrap()
}

fn channel_source(groups: &[GroupInfo], group: &str, channel: &str) -> Option<SourceInfo> {
    let g = groups.iter().find(|g| g.name.as_deref() == Some(group)).unwrap();
    g.channel(channel).unwrap().source.clone()
}

#[test]
fn every_reader_reports_sources() -> Result<(), MdfError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sources.mf4");
    let path = path.to_str().unwrap();
    write_fixture(path)?;

    let ecu = source("Engine_ECU", "CAN1", Some("engine control"), "ECU", "CAN", false);
    let tool = source("Logger", "XCP", None, "TOOL", "NONE", false);
    let lin = source("Door_ECU", "LIN2", None, "ECU", "LIN", true);

    let mdf = Mdf::from_file(path)?;
    let groups = mdf.groups()?;
    assert_eq!(channel_source(&groups, "Engine", "Speed"), Some(ecu.clone()));
    assert_eq!(channel_source(&groups, "Engine", "Rpm"), Some(ecu.clone()));
    assert_eq!(channel_source(&groups, "Engine", "Time"), None);
    assert_eq!(channel_source(&groups, "Body", "Door"), Some(lin.clone()));
    assert_eq!(channel_source(&groups, "Body", "Broken"), None);
    assert_eq!(groups[0].source, Some(tool.clone()));
    assert_eq!(groups[1].source, None);
    assert_eq!(mdf.channel("Speed", None)?.unwrap().source, Some(ecu.clone()));
    assert_eq!(mdf.group("Engine")?.unwrap().source, Some(tool));

    let local = MdfIndex::from_file(path)?;
    let mut reader = FileRangeReader::new(path)?;
    let size = std::fs::metadata(path).unwrap().len();
    let ranged = MdfIndex::from_range_reader(&mut reader, size)?;
    let reloaded = MdfIndex::from_json(&local.to_json()?)?;
    reloaded.validate()?;

    for (label, index) in [("local", &local), ("range reader", &ranged), ("json", &reloaded)] {
        // The two identical ##SI blocks share one entry.
        assert_eq!(index.sources.len(), 3, "{label}: distinct sources");
        assert_eq!(index.groups()?, groups, "{label}: groups");
        assert_eq!(index.group("Engine")?, mdf.group("Engine")?, "{label}: group");
        for name in ["Speed", "Rpm", "Door", "Broken", "Time"] {
            assert_eq!(index.channel(name, None)?, mdf.channel(name, None)?, "{label}: {name}");
        }
    }
    assert_eq!(local.channel("Door", "Body")?.unwrap().source, Some(lin));

    // The JSON stores each source once, not once per channel.
    let json = local.to_json()?;
    assert_eq!(json.matches("Engine_ECU").count(), 1);
    Ok(())
}

#[test]
fn indexes_without_sources_still_load() -> Result<(), MdfError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sources.mf4");
    let path = path.to_str().unwrap();
    write_fixture(path)?;

    // An index saved before sources were indexed has no `sources` table and
    // no per-channel positions: it loads and reports no sources.
    let mut json: serde_json::Value = serde_json::from_str(&MdfIndex::from_file(path)?.to_json()?).unwrap();
    json.as_object_mut().unwrap().remove("sources");
    for group in json["channel_groups"].as_array_mut().unwrap() {
        group.as_object_mut().unwrap().remove("source");
        for channel in group["channels"].as_array_mut().unwrap() {
            channel.as_object_mut().unwrap().remove("source");
        }
    }
    let old = MdfIndex::from_json(&json.to_string())?;
    old.validate()?;
    assert!(
        old.groups()?
            .iter()
            .all(|g| g.source.is_none() && g.channels.iter().all(|c| c.source.is_none()))
    );

    // A position past the table is refused by `validate`.
    let mut bad = MdfIndex::from_file(path)?;
    bad.sources.clear();
    assert!(bad.validate().is_err());
    assert_eq!(bad.channel("Speed", None)?.unwrap().source, None);
    Ok(())
}

#[test]
fn cut_merge_and_column_conversion_keep_sources() -> Result<(), MdfError> {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("sources.mf4");
    let input = input.to_str().unwrap();
    write_fixture(input)?;
    let expected = Mdf::from_file(input)?;

    let cut = dir.path().join("cut.mf4");
    mf4_rs::cut_mdf_by_time(input, cut.to_str().unwrap(), 1.0, 3.0)?;
    let merged = dir.path().join("merged.mf4");
    mf4_rs::merge_files(merged.to_str().unwrap(), input, input)?;
    let column = dir.path().join("column.mf4");
    mf4_rs::to_column_oriented(input, &column, &Default::default())?;

    for output in [&cut, &merged, &column] {
        let path = output.to_str().unwrap();
        let mdf = Mdf::from_file(path)?;
        let index = MdfIndex::from_file(path)?;
        for name in ["Speed", "Rpm", "Door", "Time"] {
            let want = expected.channel(name, None)?.unwrap().source;
            assert_eq!(mdf.channel(name, None)?.unwrap().source, want, "{path}: {name}");
            assert_eq!(
                index.channel(name, None)?.unwrap().source,
                want,
                "{path}: {name} (index)"
            );
        }
        assert_eq!(
            mdf.group("Engine")?.unwrap().source,
            expected.group("Engine")?.unwrap().source,
            "{path}: group source"
        );
    }
    Ok(())
}

/// A `##TX` header whose `block_len` reaches far past the end of the file.
fn oversized_text_block() -> Vec<u8> {
    let mut b = TextBlock::new("cut short").to_bytes().unwrap();
    b[8..16].copy_from_slice(&(1u64 << 30).to_le_bytes());
    b
}

#[test]
fn sources_with_text_outside_the_file_read_as_none_everywhere() -> Result<(), MdfError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.mf4");
    let path = path.to_str().unwrap();
    {
        let mut w = MdfWriter::new(path)?;
        w.init_mdf_file()?;
        let g = w.add_channel_group(Some("G"))?;
        w.add_time_channel(&g, "Time")?;
        let far = w.add_float_channel(&g, "FarLink")?;
        let long = w.add_float_channel(&g, "LongText")?;
        let p = write_text(&mut w, "p")?;
        let far_si = w.write_block(
            &SourceBlock {
                name_addr: 1 << 40,
                path_addr: p,
                source_type: 1,
                ..Default::default()
            }
            .to_bytes()?,
        )?;
        let long_tx = w.write_block(&oversized_text_block())?;
        let long_si = w.write_block(
            &SourceBlock {
                name_addr: long_tx,
                path_addr: p,
                ..Default::default()
            }
            .to_bytes()?,
        )?;
        link(&mut w, &far, CN_SOURCE_LINK, far_si)?;
        link(&mut w, &long, CN_SOURCE_LINK, long_si)?;
        w.start_data_block(&g)?;
        w.write_record(
            &g,
            &[
                DecodedValue::Float(0.0),
                DecodedValue::Float(1.0),
                DecodedValue::Float(2.0),
            ],
        )?;
        w.finish_data_block(&g)?;
        w.finalize()?;
    }
    let mdf = Mdf::from_file(path)?;
    let local = MdfIndex::from_file(path)?;
    let mut reader = FileRangeReader::new(path)?;
    let ranged = MdfIndex::from_range_reader(&mut reader, std::fs::metadata(path).unwrap().len())?;
    for name in ["FarLink", "LongText"] {
        assert_eq!(mdf.channel(name, None)?.unwrap().source, None, "Mdf: {name}");
        assert_eq!(local.channel(name, None)?.unwrap().source, None, "local index: {name}");
        assert_eq!(ranged.channel(name, None)?.unwrap().source, None, "range index: {name}");
    }
    Ok(())
}
