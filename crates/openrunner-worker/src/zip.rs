//! Minimal stored ZIP archive writer using IEEE 802.3 CRC-32.

use std::time::{SystemTime, UNIX_EPOCH};

const LOCAL_FILE_HEADER: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIR: u32 = 0x0605_4b50;
const METHOD_STORED: u16 = 0;
const VERSION_NEEDED: u16 = 20;
const VERSION_MADE_BY: u16 = 0x0314;
const UTF8_FLAG: u16 = 0x0800;

/// Entry stored inside a ZIP archive.
#[derive(Clone, Copy, Debug)]
pub struct ZipEntry<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    pub modified: SystemTime,
}

/// Errors while building a stored ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ZipError {
    #[error("zip entry path '{0}' is invalid")]
    InvalidPath(String),
    #[error("zip entry or archive exceeds 32-bit zip limits")]
    TooLarge,
    #[error("too many zip entries")]
    TooManyEntries,
}

struct CentralRecord<'a> {
    name: &'a [u8],
    crc: u32,
    size: u32,
    dos_time: u16,
    dos_date: u16,
    offset: u32,
}

/// Builds a stored (uncompressed) ZIP archive holding `entries`.
///
/// # Errors
///
/// Rejects invalid entry names (empty, leading `/`, `..` or `.` segments, `\`,
/// or NUL bytes) and archives or entries exceeding 32-bit ZIP limits.
pub fn build_stored_zip(entries: &[ZipEntry<'_>]) -> Result<Vec<u8>, ZipError> {
    let count = u16::try_from(entries.len()).map_err(|_| ZipError::TooManyEntries)?;
    let mut out = Vec::new();
    let mut records = Vec::with_capacity(entries.len());

    for entry in entries {
        records.push(append_zip_entry(&mut out, entry)?);
    }

    let cd_offset = u32::try_from(out.len()).map_err(|_| ZipError::TooLarge)?;
    for record in &records {
        write_central_header(&mut out, record)?;
    }
    let cd_size = u32::try_from(out.len())
        .map_err(|_| ZipError::TooLarge)?
        .checked_sub(cd_offset)
        .ok_or(ZipError::TooLarge)?;
    write_eocd(&mut out, count, cd_size, cd_offset);
    Ok(out)
}

fn append_zip_entry<'a>(
    out: &mut Vec<u8>,
    entry: &ZipEntry<'a>,
) -> Result<CentralRecord<'a>, ZipError> {
    validate_name(entry.name)?;
    let name = entry.name.as_bytes();
    let name_len = u16::try_from(name.len()).map_err(|_| ZipError::TooLarge)?;
    let size = u32::try_from(entry.data.len()).map_err(|_| ZipError::TooLarge)?;
    let offset = u32::try_from(out.len()).map_err(|_| ZipError::TooLarge)?;
    let crc = crc32(entry.data);
    let (dos_time, dos_date) = dos_timestamp(entry.modified);

    write_local_header(out, name, name_len, (crc, size, dos_time, dos_date));
    out.extend_from_slice(entry.data);
    Ok(CentralRecord {
        name,
        crc,
        size,
        dos_time,
        dos_date,
        offset,
    })
}

fn validate_name(name: &str) -> Result<(), ZipError> {
    if name.is_empty() || name.starts_with('/') || name.contains(['\\', '\0']) {
        return Err(ZipError::InvalidPath(name.to_owned()));
    }
    for segment in name.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(ZipError::InvalidPath(name.to_owned()));
        }
    }
    Ok(())
}

fn write_local_header(
    out: &mut Vec<u8>,
    name: &[u8],
    name_len: u16,
    (crc, size, dos_time, dos_date): (u32, u32, u16, u16),
) {
    out.extend_from_slice(&LOCAL_FILE_HEADER.to_le_bytes());
    out.extend_from_slice(&VERSION_NEEDED.to_le_bytes());
    out.extend_from_slice(&UTF8_FLAG.to_le_bytes());
    out.extend_from_slice(&METHOD_STORED.to_le_bytes());
    out.extend_from_slice(&dos_time.to_le_bytes());
    out.extend_from_slice(&dos_date.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(name);
}

fn write_central_header(out: &mut Vec<u8>, rec: &CentralRecord<'_>) -> Result<(), ZipError> {
    let name_len = u16::try_from(rec.name.len()).map_err(|_| ZipError::TooLarge)?;
    out.extend_from_slice(&CENTRAL_DIR_HEADER.to_le_bytes());
    out.extend_from_slice(&VERSION_MADE_BY.to_le_bytes());
    out.extend_from_slice(&VERSION_NEEDED.to_le_bytes());
    out.extend_from_slice(&UTF8_FLAG.to_le_bytes());
    out.extend_from_slice(&METHOD_STORED.to_le_bytes());
    out.extend_from_slice(&rec.dos_time.to_le_bytes());
    out.extend_from_slice(&rec.dos_date.to_le_bytes());
    out.extend_from_slice(&rec.crc.to_le_bytes());
    out.extend_from_slice(&rec.size.to_le_bytes());
    out.extend_from_slice(&rec.size.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&rec.offset.to_le_bytes());
    out.extend_from_slice(rec.name);
    Ok(())
}

fn write_eocd(out: &mut Vec<u8>, count: u16, cd_size: u32, cd_offset: u32) {
    out.extend_from_slice(&END_OF_CENTRAL_DIR.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn dos_timestamp(time: SystemTime) -> (u16, u16) {
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = u32::try_from(secs % 86_400).unwrap_or(0);
    let (year, month, day) = civil_from_days(days);
    let clamped_year = u32::try_from((year - 1980).clamp(0, 127)).unwrap_or(0);
    let dos_date = u16::try_from((clamped_year << 9) | (month << 5) | day).unwrap_or(0);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let two_second = (rem % 60) / 2;
    let dos_time = u16::try_from((hour << 11) | (min << 5) | two_second).unwrap_or(0);
    (dos_time, dos_date)
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = u64::try_from(z.rem_euclid(146_097)).unwrap_or(0);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let year = y + i64::from(m <= 2);
    (year, m, d)
}

#[cfg(test)]
#[path = "zip_tests.rs"]
mod tests;
