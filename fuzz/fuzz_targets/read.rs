//! Read a file in every way that does not write to disk. Start from real
//! files: put a few small ones into `fuzz/corpus/read/`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mf4_rs::block_layout::FileLayout;
use mf4_rs::column::to_column_oriented_bytes;
use mf4_rs::index::SliceRangeReader;
use mf4_rs::{Mdf, MdfIndex, ReadOptions};

fuzz_target!(|bytes: &[u8]| {
    let windows = [ReadOptions::new(), ReadOptions::new().time(Some(0.1), Some(0.5)), ReadOptions::new().records(1, 3)];
    let _ = FileLayout::from_bytes(bytes).map(|l| l.to_json());
    if let Ok(mdf) = Mdf::from_bytes(bytes.to_vec()) {
        let _ = (mdf.groups(), mdf.attachments(), mdf.attachment_data(0));
        for name in mdf.channel_names().unwrap_or_default().iter().take(8) {
            let _ = (mdf.values(name, None), mdf.time_range(name, None));
            windows.iter().for_each(|w| drop(mdf.read(name, w)));
        }
    }
    let ranged = MdfIndex::from_range_reader(&mut SliceRangeReader::new(bytes.to_vec()), bytes.len() as u64);
    for index in [MdfIndex::from_bytes(bytes.to_vec()), ranged].into_iter().flatten() {
        let mut reader = index.open(SliceRangeReader::new(bytes.to_vec()));
        for name in index.channel_names().unwrap_or_default().iter().take(8) {
            let _ = (reader.values(name, None), reader.time_range(name, None), index.byte_ranges(name, None));
            windows.iter().for_each(|w| drop(reader.read(name, w)));
        }
    }
    let _ = to_column_oriented_bytes(bytes, &Default::default());
});
