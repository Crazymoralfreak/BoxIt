//! An archive glued to the end of a program: a self-extracting archive.
//!
//! The program is a Windows executable. The archive starts where the
//! program's own bytes end, and it is a ZIP or a 7z.

use std::io::{Read, Seek, SeekFrom};

use boxit_core::{ArchiveFormat, Error, Result};

use crate::source::Source;

/// The signature of a 7z archive.
const SEVENZ: [u8; 6] = [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
/// The signature of a local header of a ZIP entry.
const ZIP_LOCAL: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];

/// An archive found after a program.
pub(crate) struct Pasted {
    pub format: ArchiveFormat,
    /// Where the archive starts in the file.
    pub offset: u64,
}

/// Reads `buffer` from `at`. A short read is a file that ends there.
fn read_at(source: &Source, at: u64, buffer: &mut [u8]) -> Result<usize> {
    let mut reader = source.reader()?;
    reader.seek(SeekFrom::Start(at)).map_err(Error::from)?;
    reader.read(buffer).map_err(Error::from)
}

fn le16(bytes: &[u8]) -> u64 {
    u16::from_le_bytes([bytes[0], bytes[1]]) as u64
}

fn le32(bytes: &[u8]) -> u64 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64
}

fn signature(magic: &[u8]) -> Option<ArchiveFormat> {
    if magic.len() >= SEVENZ.len() && magic[..SEVENZ.len()] == SEVENZ {
        Some(ArchiveFormat::SevenZ)
    } else if magic.len() >= ZIP_LOCAL.len() && magic[..ZIP_LOCAL.len()] == ZIP_LOCAL {
        Some(ArchiveFormat::Zip)
    } else {
        None
    }
}

/// The archive glued after the program in `source`, when the file is one.
pub(crate) fn find(source: &Source) -> Result<Option<Pasted>> {
    let size = source.size();
    if size < 64 {
        return Ok(None);
    }
    let mut head = [0u8; 64];
    if read_at(source, 0, &mut head)? < 64 || head[0..2] != *b"MZ" {
        return Ok(None);
    }
    let e_lfanew = le32(&head[0x3C..0x40]);
    if e_lfanew < 64 || e_lfanew.saturating_add(24) > size {
        return Ok(None);
    }
    let mut pe = [0u8; 24];
    if read_at(source, e_lfanew, &mut pe)? < 24 || pe[0..4] != *b"PE\0\0" {
        return Ok(None);
    }
    let sections = le16(&pe[6..8]);
    let optional = le16(&pe[20..22]);
    // A program has a modest number of sections; more is not one.
    if sections > 96 {
        return Ok(None);
    }
    let table = e_lfanew + 24 + optional;
    let mut payload = table;
    let mut alignment = 512u64;
    if optional >= 0x28 && e_lfanew + 24 + 0x28 <= size {
        let mut bytes = [0u8; 4];
        if read_at(source, e_lfanew + 24 + 0x24, &mut bytes)? == 4 {
            let align = le32(&bytes);
            if align.is_power_of_two() && (512..=65_536).contains(&align) {
                alignment = align;
            }
        }
    }
    let mut section = [0u8; 40];
    for index in 0..sections {
        let at = table + index * 40;
        if at + 40 > size || read_at(source, at, &mut section)? < 40 {
            return Ok(None);
        }
        let raw_size = le32(&section[16..20]);
        let raw_ptr = le32(&section[20..24]);
        payload = payload.max(raw_ptr.saturating_add(raw_size));
    }
    let aligned = payload.saturating_add(alignment - 1) & !(alignment - 1);
    for offset in [aligned, payload] {
        if offset >= size {
            continue;
        }
        let mut magic = [0u8; 6];
        let read = read_at(source, offset, &mut magic)?;
        if let Some(format) = signature(&magic[..read]) {
            return Ok(Some(Pasted { format, offset }));
        }
    }
    // The program may be padded by a different amount than its header says.
    let window_end = (payload.saturating_add(alignment.saturating_mul(2))).min(size);
    if window_end <= payload.saturating_add(6) {
        return Ok(None);
    }
    let length = (window_end - payload) as usize;
    if length > 256 * 1024 {
        return Ok(None);
    }
    let mut window = vec![0u8; length];
    let read = read_at(source, payload, &mut window)?;
    window.truncate(read);
    for (index, _) in window.iter().enumerate() {
        if let Some(format) = signature(&window[index..]) {
            return Ok(Some(Pasted {
                format,
                offset: payload + index as u64,
            }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    /// A minimal PE image; `archive` is pasted at `at`, or after the
    /// aligned end of the program when `at` is `None`.
    fn pe(archive: &[u8], at: Option<usize>, sections: u16, optional: u16) -> Vec<u8> {
        let e_lfanew = 64u32;
        let table = e_lfanew as usize + 24 + optional as usize;
        let end = table + sections as usize * 40;
        let payload = end.max(512);
        let paste = at.unwrap_or(payload);
        let mut bytes = vec![0u8; paste + archive.len()];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[0x3C..0x40].copy_from_slice(&e_lfanew.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[70..72].copy_from_slice(&sections.to_le_bytes());
        bytes[84..86].copy_from_slice(&optional.to_le_bytes());
        if optional >= 0x28 {
            // FileAlignment of 512.
            bytes[e_lfanew as usize + 24 + 0x24..][..4].copy_from_slice(&512u32.to_le_bytes());
        }
        if sections > 0 {
            // One section that ends where the program payload ends.
            let raw_size = (payload - 512) as u32;
            bytes[table + 16..table + 20].copy_from_slice(&raw_size.to_le_bytes());
            bytes[table + 20..table + 24].copy_from_slice(&512u32.to_le_bytes());
        }
        bytes[paste..paste + archive.len()].copy_from_slice(archive);
        bytes
    }

    #[test]
    fn a_program_with_a_zip_or_7z_after_it_is_found() {
        let zip = b"PK\x03\x04rest";
        let seven = b"\x37\x7A\xBC\xAF\x27\x1Crest";
        for (archive, format) in [
            (zip.as_slice(), ArchiveFormat::Zip),
            (seven.as_slice(), ArchiveFormat::SevenZ),
        ] {
            let bytes = pe(archive, None, 0, 0);
            let found = find(&Source::memory("a.exe", bytes)).unwrap().unwrap();
            assert_eq!(found.format, format);
            assert!(found.offset > 0);
        }
        // Past the aligned end, inside the pad the header does not describe.
        let bytes = pe(zip, Some(520), 0, 0xE0);
        let found = find(&Source::memory("a.exe", bytes)).unwrap().unwrap();
        assert_eq!((found.format, found.offset), (ArchiveFormat::Zip, 520));
    }

    #[test]
    fn what_is_not_a_pasted_archive_is_left_alone() {
        assert!(find(&Source::memory("tiny", vec![0; 32]))
            .unwrap()
            .is_none());
        let mut bytes = pe(b"PK\x03\x04", None, 0, 0);
        bytes[0] = b'X';
        assert!(find(&Source::memory("a.exe", bytes)).unwrap().is_none());
        // e_lfanew too small or past the file.
        let mut bytes = pe(b"PK\x03\x04", None, 0, 0);
        bytes[0x3C..0x40].copy_from_slice(&32u32.to_le_bytes());
        assert!(find(&Source::memory("a.exe", bytes)).unwrap().is_none());
        let mut bytes = pe(b"PK\x03\x04", None, 0, 0);
        bytes[0x3C..0x40].copy_from_slice(&10_000u32.to_le_bytes());
        assert!(find(&Source::memory("a.exe", bytes)).unwrap().is_none());
        // Not a PE after the DOS stub.
        let mut bytes = pe(b"PK\x03\x04", None, 0, 0);
        bytes[64] = b'X';
        assert!(find(&Source::memory("a.exe", bytes)).unwrap().is_none());
        // Too many sections, or a short section table.
        assert!(
            find(&Source::memory("a.exe", pe(b"PK\x03\x04", None, 97, 0)))
                .unwrap()
                .is_none()
        );
        let short = pe(b"PK\x03\x04", Some(200), 2, 0);
        assert!(find(&Source::memory("a.exe", short[..180].to_vec()))
            .unwrap()
            .is_none());
        // A program with nothing recognizable after it.
        let bare = pe(b"not an archive", None, 0, 0);
        assert!(find(&Source::memory("a.exe", bare)).unwrap().is_none());
        // FileAlignment outside the accepted power-of-two window is ignored.
        let mut odd = pe(b"PK\x03\x04", None, 1, 0xE0);
        odd[64 + 24 + 0x24..][..4].copy_from_slice(&100u32.to_le_bytes());
        assert!(find(&Source::memory("a.exe", odd)).unwrap().is_some());
        // A truncated optional header stops before FileAlignment is read.
        let mut cut = pe(b"PK\x03\x04", None, 1, 0x20);
        let table = 64 + 24 + 0x20;
        cut.truncate(table + 20);
        assert!(find(&Source::memory("a.exe", cut)).unwrap().is_none());
        // A huge pad window is refused instead of scanning megabytes of noise.
        let mut huge = pe(b"noise", Some(600), 0, 0xE0);
        huge[64 + 24 + 0x24..][..4].copy_from_slice(&(256 * 1024u32).to_le_bytes());
        assert!(find(&Source::memory("a.exe", huge)).unwrap().is_none());
        // A power-of-two alignment in range moves the paste point.
        let mut aligned = pe(b"PK\x03\x04rest", Some(1024), 0, 0xE0);
        aligned[64 + 24 + 0x24..][..4].copy_from_slice(&1024u32.to_le_bytes());
        let found = find(&Source::memory("a.exe", aligned)).unwrap().unwrap();
        assert_eq!(found.offset, 1024);
    }
}
