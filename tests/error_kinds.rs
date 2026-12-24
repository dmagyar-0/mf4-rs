//! Failures have a kind that callers can match, and keep their cause.

use mf4_rs::index::SliceRangeReader;
use mf4_rs::{DecodedValue, Mdf, MdfError, MdfIndex, MdfWriter, ReadOptions};
use std::error::Error;

fn file() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kinds.mf4");
    let mut w = MdfWriter::new(path.to_str().unwrap()).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_time_channel(&g, "Time").unwrap();
    w.add_string_channel(&g, "Text").unwrap();
    // Not started yet.
    let early = w.write_record(&g, &[DecodedValue::Float(0.0), DecodedValue::String("a".into())]);
    assert!(matches!(early, Err(MdfError::InvalidArgument(_))), "{early:?}");
    w.start_data_block(&g).unwrap();
    for i in 0..10 {
        let record = [DecodedValue::Float(i as f64), DecodedValue::String("abc".into())];
        w.write_record(&g, &record).unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    std::fs::read(&path).unwrap()
}

#[test]
fn a_damaged_file_and_a_damaged_index_are_different_errors() {
    let bytes = file();
    let index = MdfIndex::from_bytes(bytes.clone()).unwrap();

    // The length of the first text, larger than the rest of the file.
    let mut damaged = bytes.clone();
    let text = index.indexed_channel("Text", None).unwrap().vlsd_data_blocks[0].file_offset as usize + 24;
    damaged[text..text + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let error = Mdf::from_bytes(damaged).unwrap().read("Text", None).unwrap_err();
    assert!(matches!(error, MdfError::InvalidFile(_)), "{error:?}");

    let mut json: serde_json::Value = serde_json::from_str(&index.to_json().unwrap()).unwrap();
    json["channel_groups"][0]["data_blocks"][0]["size"] = 3.into();
    let error = MdfIndex::from_json(&json.to_string()).unwrap_err();
    assert!(matches!(error, MdfError::InvalidIndex(_)), "{error:?}");

    let mut json: serde_json::Value = serde_json::from_str(&index.to_json().unwrap()).unwrap();
    json["channel_groups"][0]["record_size"] = 0.into();
    let error = MdfIndex::from_json(&json.to_string()).unwrap_err();
    assert!(matches!(error, MdfError::InvalidIndex(_)), "{error:?}");

    // The attachment link leads to a block of another type.
    let mut damaged = bytes.clone();
    damaged[64 + 24 + 24..64 + 24 + 32].copy_from_slice(&64u64.to_le_bytes());
    let from_file = Mdf::from_bytes(damaged.clone()).unwrap().attachments().unwrap_err();
    let from_index = MdfIndex::from_bytes(damaged).unwrap().attachments().unwrap_err();
    assert!(matches!(from_file, MdfError::InvalidFile(_)), "{from_file:?}");
    assert_eq!(format!("{from_file:?}"), format!("{from_index:?}"));

    let error = MdfIndex::from_json("{").unwrap_err();
    assert!(matches!(error, MdfError::Json(_)), "{error:?}");
    assert!(error.source().unwrap().is::<serde_json::Error>());
}

#[test]
fn a_wrong_request_and_an_unsupported_one_are_different_errors() {
    let index = MdfIndex::from_bytes(file()).unwrap();
    let error = index.read("Text", None).unwrap_err();
    assert!(matches!(error, MdfError::InvalidArgument(_)), "no source: {error:?}");
    let error = index.byte_ranges("Text", None).unwrap_err();
    assert!(matches!(error, MdfError::Unsupported(_)), "{error:?}");
    let mdf = Mdf::from_bytes(file()).unwrap();
    let error = mdf.read("Text", &ReadOptions::new().records(5, 6)).unwrap_err();
    assert!(matches!(error, MdfError::InvalidArgument(_)), "{error:?}");
}

#[cfg(feature = "http")]
#[test]
fn a_failed_request_tells_its_status_or_its_cause() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/missing.mf4", server.server_addr());
    let answer = std::thread::spawn(move || {
        let request = server.recv().unwrap();
        request.respond(tiny_http::Response::empty(404)).unwrap();
    });
    let error = MdfIndex::from_url(&url).unwrap_err();
    answer.join().unwrap();
    assert!(matches!(error, MdfError::Http { status: Some(404), .. }), "{error:?}");

    // A port nobody listens on.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let error = MdfIndex::from_url(&format!("http://{port}/x.mf4")).unwrap_err();
    assert!(matches!(error, MdfError::Http { status: None, .. }), "{error:?}");
    assert!(error.source().is_some());
}

/// A VLSD channel without a link to its signal data is the field in the record.
#[test]
fn both_readers_treat_a_missing_signal_data_link_alike() {
    let mut bytes = file();
    let address = MdfIndex::from_bytes(bytes.clone()).unwrap();
    let address = address
        .indexed_channel("Text", None)
        .unwrap()
        .vlsd_data_address
        .unwrap();
    let link = bytes.windows(8).position(|w| w == address.to_le_bytes()).unwrap();
    bytes[link..link + 8].fill(0);
    let mdf = Mdf::from_bytes(bytes.clone()).unwrap();
    let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
    let mut index = index.open(SliceRangeReader::new(bytes));
    let whole = mdf.read("Text", None).unwrap();
    assert_eq!(whole.values.len(), 10);
    assert_eq!(whole.values, index.read("Text", None).unwrap().values);
    let window = ReadOptions::new().records(2, 3);
    let part = mdf.read("Text", &window).unwrap();
    assert_eq!(part.values.len(), 3);
    assert_eq!(part.values, index.read("Text", &window).unwrap().values);
}

#[test]
fn writing_to_an_unknown_block_is_a_wrong_argument() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = MdfWriter::new(dir.path().join("w.mf4").to_str().unwrap()).unwrap();
    w.init_mdf_file().unwrap();
    let error = w.set_time_channel("cn_9").unwrap_err();
    assert!(matches!(error, MdfError::InvalidArgument(_)), "{error:?}");
}

/// The operating system's text does not say which file is missing.
#[test]
fn errors_name_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    let (good, missing, text) = (path("good.mf4"), path("missing.mf4"), path("text.mf4"));
    let mut w = mf4_rs::MdfWriter::new(&good).unwrap();
    w.init_mdf_file().unwrap();
    w.finalize().unwrap();
    std::fs::write(&text, [b'x'; 1000]).unwrap();
    let out = path("out.mf4");
    let nowhere = path("no/where.mf4");
    let options = Default::default();
    use mf4_rs::block_layout::FileLayout;
    use mf4_rs::column::to_column_oriented;
    use mf4_rs::cut::cut_mdf_by_time;
    use mf4_rs::merge::merge_files;
    use mf4_rs::{Mdf, MdfIndex, MdfWriter};
    let index = MdfIndex::from_file(&good).unwrap();
    for (error, file) in [
        (Mdf::from_file(&missing).err(), &missing),
        (MdfIndex::from_file(&missing).err(), &missing),
        (MdfIndex::load(&missing).err(), &missing),
        (index.save(&nowhere).err(), &nowhere),
        (FileLayout::from_file(&missing).err(), &missing),
        (MdfWriter::new(&nowhere).err(), &nowhere),
        (cut_mdf_by_time(&missing, &out, 0.0, 1.0).err(), &missing),
        (cut_mdf_by_time(&good, &nowhere, 0.0, 1.0).err(), &nowhere),
        (to_column_oriented(&missing, &out, &options).err(), &missing),
        (merge_files(&out, &missing, &good).err(), &missing),
        (merge_files(&out, &good, &missing).err(), &missing),
        (merge_files(&nowhere, &good, &good).err(), &nowhere),
    ] {
        let error = error.unwrap();
        assert!(error.to_string().contains(file.as_str()), "{error}");
        let mf4_rs::MdfError::IOError(e) = error else {
            panic!("{error:?}")
        };
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    }
    let error = merge_files(&out, &good, &text).unwrap_err();
    assert!(matches!(error, mf4_rs::MdfError::FileIdentifierError(_)));
    assert!(error.to_string().contains(&text), "{error}");
}
