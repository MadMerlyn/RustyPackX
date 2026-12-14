//! LZ4 block codec (liblz4) used by the CCI container.

use std::os::raw::{c_char, c_int};

use crate::SECTOR_SIZE;

/// Compresses a sector with LZ4-HC level 12 (K4os `LZ4Level.L12_MAX`).
/// Returns the compressed length, or 0 if it does not fit in `dst`.
pub fn compress_hc12(src: &[u8], dst: &mut [u8; SECTOR_SIZE]) -> usize {
    // SAFETY: both buffers are valid for the lengths passed; liblz4 never writes past dstCapacity.
    let n = unsafe {
        lz4_sys::LZ4_compress_HC(
            src.as_ptr() as *const c_char,
            dst.as_mut_ptr() as *mut c_char,
            src.len() as c_int,
            dst.len() as c_int,
            12,
        )
    };
    n.max(0) as usize
}

/// Decompresses one LZ4 block into a sector buffer. Returns the decoded size.
pub fn decompress(src: &[u8], dst: &mut [u8; SECTOR_SIZE]) -> Option<usize> {
    // SAFETY: LZ4_decompress_safe bounds-checks both input and output.
    let n = unsafe {
        lz4_sys::LZ4_decompress_safe(
            src.as_ptr() as *const c_char,
            dst.as_mut_ptr() as *mut c_char,
            src.len() as c_int,
            dst.len() as c_int,
        )
    };
    (n >= 0).then_some(n as usize)
}
