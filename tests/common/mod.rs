//! Helpers shared by the test files: temporary paths and hand-built blocks.
#![allow(dead_code)] // Every test file uses some of them.

use std::path::PathBuf;

/// A path in this test process's own temporary directory, with no file there.
pub fn tmp_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mf4rs_tests_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    path
}

/// [`tmp_path`] as a string.
pub fn tmp(name: &str) -> String {
    tmp_path(name).to_str().unwrap().to_string()
}

pub fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

pub fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

pub fn pad8(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(8), 0);
}

/// A whole block: header, links and data, padded to 8 bytes.
pub fn raw_block(id: &[u8; 4], links: &[u64], data: &[u8]) -> Vec<u8> {
    let len = 24 + links.len() * 8 + data.len();
    let mut b = Vec::new();
    b.extend_from_slice(id);
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&(len as u64).to_le_bytes());
    b.extend_from_slice(&(links.len() as u64).to_le_bytes());
    for l in links {
        b.extend_from_slice(&l.to_le_bytes());
    }
    b.extend_from_slice(data);
    while b.len() % 8 != 0 {
        b.push(0);
    }
    b
}

/// The data section of a `##CN` block.
pub fn cn_data(
    channel_type: u8,
    sync: u8,
    data_type: u8,
    byte_offset: u32,
    bits: u32,
    flags: u32,
    inval_bit: u32,
) -> Vec<u8> {
    let mut d = vec![channel_type, sync, data_type, 0];
    d.extend_from_slice(&byte_offset.to_le_bytes());
    d.extend_from_slice(&bits.to_le_bytes());
    d.extend_from_slice(&flags.to_le_bytes());
    d.extend_from_slice(&inval_bit.to_le_bytes());
    d.extend_from_slice(&[0; 4]); // precision, reserved, attachment count
    d.extend_from_slice(&[0; 48]); // ranges / limits
    d
}
