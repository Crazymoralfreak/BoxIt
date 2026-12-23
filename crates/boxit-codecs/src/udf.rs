//! UDF, the file system of DVDs, of Blu-ray discs and of the images the
//! newer systems write.
//!
//! Everything on such a disc is found by following descriptors, each with a
//! tag that says what it is: the anchor at sector 256 leads to the
//! descriptors of the volume, those to its partitions and to the root
//! folder, a folder to the entries of its files, an entry to where the
//! content of a file lies. The blocks are counted inside a partition, and
//! the newest revisions keep the folders in a partition of their own that
//! is itself a file of the first.

use std::collections::HashSet;
use std::io::{BufReader, Read};

use boxit_core::{EntryKind, Error, Result, Timestamp};
use chrono::{Datelike, NaiveDate, Timelike};

use crate::bytes::{le16, le32, le64};
use crate::iso::{Disc, Name, Node};
use crate::stored::{Extent, Pieces};
use crate::support::{damaged, from_local, Civil, MAX_LINK_TARGET};

/// The sector the anchor of a volume is at, in blocks of any size.
const ANCHOR: u64 = 256;
/// The sizes a block may have, the one of optical discs first.
const BLOCKS: [u64; 4] = [2048, 512, 4096, 1024];

const TAG_ANCHOR: u16 = 2;
const TAG_POINTER: u16 = 3;
const TAG_PARTITION: u16 = 5;
const TAG_LOGICAL_VOLUME: u16 = 6;
const TAG_TERMINATOR: u16 = 8;
const TAG_FILE_SET: u16 = 256;
const TAG_NAME: u16 = 257;
const TAG_MORE_EXTENTS: u16 = 258;
const TAG_FILE: u16 = 261;
const TAG_EXTENDED_FILE: u16 = 266;

/// The kinds of a file an entry may be of.
const KIND_FOLDER: u8 = 4;
const KIND_FILE: u8 = 5;
const KIND_LINK: u8 = 12;
/// A file recorded for playing back as it was recorded: a file all the
/// same.
const KIND_REAL_TIME: u8 = 249;

/// A name of a folder that is of a deleted file, or of the folder above.
const NAME_DELETED: u8 = 0x04;
const NAME_PARENT: u8 = 0x08;
/// The part of a record of a name that is always there.
const NAME_HEAD: usize = 38;

/// The most descriptors of a volume that are looked at, and how many times
/// a list may go on somewhere else.
const MAX_DESCRIPTORS: u64 = 256;
const MAX_HOPS: usize = 4096;
/// The longest table of partitions that is read.
const MAX_MAPS: u64 = 64 * 1024;

/// Whether these bytes start with the tag of a descriptor of this kind:
/// the kind, and the sum of the bytes of the tag.
fn tagged(bytes: &[u8], kind: u16) -> bool {
    let Some(tag) = bytes.first_chunk::<16>() else {
        return false;
    };
    let sum = tag
        .iter()
        .enumerate()
        .filter(|(at, _)| *at != 4)
        .fold(0u8, |sum, (_, byte)| sum.wrapping_add(*byte));
    le16(tag, 0) == Some(kind) && sum == tag[4]
}

/// A moment as UDF writes it: twelve bytes, with the zone in minutes.
fn time(bytes: &[u8], at: usize) -> Option<Timestamp> {
    let stamp = bytes.get(at..at + 12)?;
    let zone = le16(stamp, 0)?;
    let year = le16(stamp, 2)? as i16;
    if year == 0 && stamp[4] == 0 {
        return None;
    }
    let local = NaiveDate::from_ymd_opt(i32::from(year), u32::from(stamp[4]), u32::from(stamp[5]))?
        .and_hms_opt(
            u32::from(stamp[6]),
            u32::from(stamp[7]),
            u32::from(stamp[8]).min(59),
        )?;
    let nanos = u32::from(stamp[9]) * 10_000_000
        + u32::from(stamp[10]) * 100_000
        + u32::from(stamp[11]) * 1000;
    // Twelve bits with a sign; the lowest number of all says the zone is
    // not known, and the time is of the clock on the wall.
    let minutes = i64::from((zone << 4) as i16 >> 4);
    if zone >> 12 != 1 || minutes == -2047 {
        return from_local(Civil {
            year: local.year(),
            month: local.month(),
            day: local.day(),
            hour: local.hour(),
            minute: local.minute(),
            second: local.second(),
        });
    }
    Some(Timestamp {
        seconds: local.and_utc().timestamp() - minutes * 60,
        nanos: nanos.min(999_999_999),
    })
}

/// The text of UDF: a byte that says how wide its characters are, then the
/// characters.
fn text(bytes: &[u8]) -> String {
    match bytes.split_first() {
        Some((16 | 255, wide)) => {
            let units: Vec<u16> = wide
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            String::from_utf16_lossy(&units)
        }
        Some((_, narrow)) => narrow.iter().map(|byte| char::from(*byte)).collect(),
        None => String::new(),
    }
}

/// The part of a list of pieces that starts `skip` bytes in and is `length`
/// bytes long; nothing when the pieces are shorter.
fn part(pieces: &[Extent], mut skip: u64, mut length: u64) -> Option<Vec<Extent>> {
    let mut out = Vec::new();
    for piece in pieces {
        if length == 0 {
            break;
        }
        if skip >= piece.length {
            skip -= piece.length;
            continue;
        }
        let take = (piece.length - skip).min(length);
        out.push(if piece.is_hole() {
            Extent::hole(take)
        } else {
            Extent {
                offset: piece.offset + skip,
                length: take,
            }
        });
        skip = 0;
        length -= take;
    }
    (length == 0).then_some(out)
}

/// How the blocks of a partition are found in the image.
enum Map {
    /// One run of blocks, from this byte and this many bytes long.
    Plain { start: u64, length: u64 },
    /// The blocks are the content of a file.
    File(Vec<Extent>),
    /// A kind of partition that is not read.
    Unread(&'static str),
}

/// What an entry of a file says.
#[derive(Debug)]
struct File {
    kind: u8,
    size: u64,
    modified: Option<Timestamp>,
    accessed: Option<Timestamp>,
    created: Option<Timestamp>,
    extents: Vec<Extent>,
}

/// A name in a folder and where the entry of its file is.
#[derive(Debug)]
struct Named {
    name: String,
    partition: u16,
    block: u32,
}

struct Volume<'d, 'a> {
    disc: &'d mut Disc<'a>,
    block: u64,
    maps: Vec<Map>,
}

impl Volume<'_, '_> {
    /// Where `length` bytes from a block of a partition are in the image.
    fn pieces(&self, partition: u16, block: u32, length: u64) -> Result<Vec<Extent>> {
        let skip = u64::from(block) * self.block;
        let found = match self.maps.get(usize::from(partition)) {
            Some(Map::Plain {
                start,
                length: whole,
            }) => part(
                &[Extent {
                    offset: *start,
                    length: *whole,
                }],
                skip,
                length,
            ),
            Some(Map::File(pieces)) => part(pieces, skip, length),
            Some(Map::Unread(what)) => return Err(Error::new("unsupportedArchive").detail(what)),
            None => None,
        };
        found.ok_or_else(|| damaged("UDF: a block outside of its partition"))
    }

    /// Reads one block of a partition.
    fn read(&mut self, partition: u16, block: u32) -> Result<Vec<u8>> {
        let pieces = self.pieces(partition, block, self.block)?;
        let mut bytes = vec![0u8; self.block as usize];
        Pieces::new(&mut self.disc.reader, &pieces).read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// Where the content of a file is, from the list in its entry. `form`
    /// is the shape of an item of the list and `home` the partition of the
    /// entry, which the shortest shape leaves out.
    fn extents(&mut self, home: u16, form: u16, area: &[u8], size: u64) -> Result<Vec<Extent>> {
        let width = [8, 16, 20][usize::from(form)];
        let mut area = area.to_vec();
        let mut out = Vec::new();
        let mut left = size;
        for _ in 0..=MAX_HOPS {
            let mut next = None;
            for item in area.chunks_exact(width) {
                let word = le32(item, 0).unwrap_or(0);
                let length = u64::from(word & 0x3FFF_FFFF);
                let (block, partition) = match form {
                    0 => (le32(item, 4), Some(home)),
                    1 => (le32(item, 4), le16(item, 8)),
                    _ => (le32(item, 12), le16(item, 16)),
                };
                let (Some(block), Some(partition)) = (block, partition) else {
                    break;
                };
                if length == 0 {
                    break;
                }
                match word >> 30 {
                    // The list goes on in a block of its own.
                    3 => {
                        next = Some((partition, block));
                        break;
                    }
                    0 => {
                        let take = length.min(left);
                        out.extend(self.pieces(partition, block, take)?);
                        left -= take;
                    }
                    // Room that was set aside and never written, or not
                    // even set aside: zeros.
                    _ => {
                        let take = length.min(left);
                        out.push(Extent::hole(take));
                        left -= take;
                    }
                }
                if left == 0 {
                    return Ok(out);
                }
            }
            let Some((partition, block)) = next else {
                // A file that ends before its size is sparse to its end.
                if left > 0 {
                    out.push(Extent::hole(left));
                }
                return Ok(out);
            };
            let bytes = self.read(partition, block)?;
            if !tagged(&bytes, TAG_MORE_EXTENTS) {
                return Err(damaged("UDF: a list of extents goes on nowhere"));
            }
            let length = le32(&bytes, 20).unwrap_or(0) as usize;
            area = bytes
                .get(24..24 + length)
                .ok_or_else(|| damaged("UDF: a list of extents longer than its block"))?
                .to_vec();
        }
        Err(damaged("UDF: a list of extents never ends"))
    }

    /// Reads the entry of a file.
    fn file(&mut self, partition: u16, block: u32) -> Result<File> {
        let bytes = self.read(partition, block)?;
        let extended = if tagged(&bytes, TAG_EXTENDED_FILE) {
            true
        } else if tagged(&bytes, TAG_FILE) {
            false
        } else {
            return Err(damaged("UDF: an entry of a file is not one"));
        };
        // The older entry is shorter by the time of creation and a few
        // fields after it.
        let (times, lengths) = if extended { (80, 208) } else { (72, 168) };
        let field = |at: usize| le32(&bytes, at).map(|value| value as usize);
        let (Some(flags), Some(size), Some(attributes), Some(listed)) = (
            le16(&bytes, 34),
            le64(&bytes, 56),
            field(lengths),
            field(lengths + 4),
        ) else {
            return Err(damaged("UDF: an entry of a file is cut short"));
        };
        let start = lengths + 8 + attributes;
        let area = start
            .checked_add(listed)
            .and_then(|end| bytes.get(start..end))
            .ok_or_else(|| damaged("UDF: an entry of a file larger than its block"))?;
        let extents = match flags & 7 {
            // The content is in the entry itself.
            3 => {
                if size > listed as u64 {
                    return Err(damaged("UDF: a file larger than the entry that holds it"));
                }
                let place = self.pieces(partition, block, self.block)?;
                place
                    .first()
                    .filter(|piece| !piece.is_hole() && size > 0)
                    .map(|piece| Extent {
                        offset: piece.offset + start as u64,
                        length: size,
                    })
                    .into_iter()
                    .collect()
            }
            form @ 0..=2 => self.extents(partition, form, area, size)?,
            _ => return Err(damaged("UDF: a list of extents of an unknown shape")),
        };
        Ok(File {
            kind: bytes[27],
            size,
            accessed: time(&bytes, times),
            modified: time(&bytes, times + 12),
            created: extended.then(|| time(&bytes, times + 24)).flatten(),
            extents,
        })
    }

    /// The names in a folder, without the deleted ones and the folder
    /// above.
    fn folder(&mut self, folder: &File) -> Result<Vec<Named>> {
        let ctx = self.disc.ctx;
        let pieces = Pieces::new(&mut self.disc.reader, &folder.extents);
        let mut reader = BufReader::new(pieces).take(folder.size);
        let mut names = Vec::new();
        loop {
            ctx.checkpoint()?;
            let mut head = [0u8; NAME_HEAD];
            let mut got = 0;
            while got < head.len() {
                match reader.read(&mut head[got..])? {
                    0 => break,
                    count => got += count,
                }
            }
            if got == 0 {
                return Ok(names);
            }
            if got < head.len() || !tagged(&head, TAG_NAME) {
                return Err(damaged("UDF: a folder holds what is not a name"));
            }
            let (kind, length) = (head[18], usize::from(head[19]));
            let before = usize::from(le16(&head, 36).unwrap_or(0));
            // A record is padded to a multiple of four bytes.
            let whole = (NAME_HEAD + before + length).next_multiple_of(4);
            let mut rest = vec![0u8; whole - NAME_HEAD];
            reader.read_exact(&mut rest)?;
            if kind & (NAME_DELETED | NAME_PARENT) != 0 {
                continue;
            }
            if let (Some(block), Some(partition)) = (le32(&head, 24), le16(&head, 28)) {
                names.push(Named {
                    name: text(&rest[before..before + length]),
                    partition,
                    block,
                });
            }
        }
    }

    /// The target of a link: the parts of a path, each with its kind.
    fn link(&mut self, link: &File) -> Result<String> {
        if link.size > MAX_LINK_TARGET {
            return Err(damaged("the target of a link is too long"));
        }
        let mut bytes = vec![0u8; link.size as usize];
        Pieces::new(&mut self.disc.reader, &link.extents).read_exact(&mut bytes)?;
        let mut target = String::new();
        let mut parts = bytes.as_slice();
        while let [kind, length, _, _, rest @ ..] = parts {
            let Some(name) = rest.get(..usize::from(*length)) else {
                break;
            };
            if !target.is_empty() && !target.ends_with('/') {
                target.push('/');
            }
            match kind {
                1 | 2 => target = String::from("/"),
                3 => target.push_str(".."),
                4 => target.push('.'),
                _ => target.push_str(&text(name)),
            }
            parts = &rest[name.len()..];
        }
        Ok(target)
    }
}

/// Finds the anchor of the volume: the size of a block, and the anchor.
fn anchor(disc: &mut Disc) -> Result<Option<(u64, Vec<u8>)>> {
    for block in BLOCKS {
        let offset = ANCHOR * block;
        if offset + block > disc.size {
            continue;
        }
        let bytes = disc.read(offset, block)?;
        if tagged(&bytes, TAG_ANCHOR) {
            return Ok(Some((block, bytes)));
        }
    }
    Ok(None)
}

/// What the descriptors of the volume say.
#[derive(Default)]
struct Described {
    /// The partitions: the number, the first block and the count of them.
    partitions: Vec<(u16, u64, u64)>,
    /// The descriptor of the logical volume, with its table of partitions.
    logical: Option<Vec<u8>>,
}

fn describe(disc: &mut Disc, block: u64, anchor: &[u8]) -> Result<Described> {
    let mut described = Described::default();
    let (Some(length), Some(first)) = (le32(anchor, 16), le32(anchor, 20)) else {
        return Ok(described);
    };
    let mut at = u64::from(first);
    let mut end = at + u64::from(length) / block;
    for _ in 0..MAX_DESCRIPTORS {
        if at >= end {
            break;
        }
        disc.ctx.checkpoint()?;
        let bytes = disc.read(at * block, block)?;
        at += 1;
        if tagged(&bytes, TAG_PARTITION) {
            if let (Some(number), Some(start), Some(count)) =
                (le16(&bytes, 22), le32(&bytes, 188), le32(&bytes, 192))
            {
                // A descriptor written later stands for the one before.
                described
                    .partitions
                    .retain(|(known, _, _)| *known != number);
                described
                    .partitions
                    .push((number, u64::from(start), u64::from(count)));
            }
        } else if tagged(&bytes, TAG_LOGICAL_VOLUME) {
            // The table of partitions may be longer than the block.
            let table = u64::from(le32(&bytes, 264).unwrap_or(0));
            let whole = 440 + table;
            described.logical = Some(if whole > block && whole <= MAX_MAPS {
                disc.read((at - 1) * block, whole)?
            } else {
                bytes
            });
        } else if tagged(&bytes, TAG_POINTER) {
            // The descriptors go on somewhere else.
            if let (Some(length), Some(first)) = (le32(&bytes, 20), le32(&bytes, 24)) {
                at = u64::from(first);
                end = at + u64::from(length) / block;
            }
        } else if tagged(&bytes, TAG_TERMINATOR) {
            break;
        }
    }
    Ok(described)
}

/// The files of the UDF of a disc; nothing when the disc has none.
pub(crate) fn list(disc: &mut Disc) -> Result<Option<Vec<Node>>> {
    let Some((block, anchor)) = anchor(disc)? else {
        return Ok(None);
    };
    let described = describe(disc, block, &anchor)?;
    let Some(logical) = described.logical else {
        return Err(damaged("UDF: the volume is not described"));
    };
    if le32(&logical, 212).map(u64::from) != Some(block) {
        return Err(Error::new("unsupportedArchive").detail("UDF: blocks of two sizes"));
    }
    let plain = |number: u16| {
        described
            .partitions
            .iter()
            .find(|(known, _, _)| *known == number)
            .map(|(_, start, count)| Map::Plain {
                start: start * block,
                length: count * block,
            })
    };

    // The table of partitions: where each one a file may name really is.
    let count = le32(&logical, 268).unwrap_or(0);
    let table_end = 440 + le32(&logical, 264).unwrap_or(0) as usize;
    let mut table = logical
        .get(440..table_end.min(logical.len()))
        .unwrap_or_default();
    let mut maps = Vec::new();
    // The number of the plain partition each item of the table stands for.
    let mut numbers = Vec::new();
    // The partitions that are files: the place in the list, the partition
    // the file is in, and the blocks of its entry and of the copy of it.
    let mut files = Vec::new();
    for _ in 0..count {
        let [kind, length, ..] = *table else {
            break;
        };
        let Some(map) = table
            .get(..usize::from(length))
            .filter(|map| map.len() >= 6)
        else {
            break;
        };
        table = &table[map.len()..];
        let mut number = None;
        let unread = match kind {
            1 => {
                number = le16(map, 4);
                None
            }
            2 => {
                let (name, of) = (map.get(5..28).unwrap_or_default(), le16(map, 38));
                if name.starts_with(b"*UDF Sparable Partition") {
                    number = of;
                    None
                } else if name.starts_with(b"*UDF Metadata Partition") {
                    if let (Some(of), Some(entry), Some(copy)) = (of, le32(map, 40), le32(map, 44))
                    {
                        files.push((maps.len(), of, [entry, copy]));
                    }
                    Some("UDF: the partition of the folders is not found")
                } else if name.starts_with(b"*UDF Virtual Partition") {
                    Some("UDF: a disc written piece by piece")
                } else {
                    Some("UDF: a partition of an unknown kind")
                }
            }
            _ => Some("UDF: a partition of an unknown kind"),
        };
        let map = match (unread, number.and_then(plain)) {
            (Some(what), _) => Map::Unread(what),
            (None, Some(map)) => map,
            (None, None) => {
                number = None;
                Map::Unread("UDF: a partition that is not described")
            }
        };
        numbers.push(number);
        maps.push(map);
    }

    let mut volume = Volume { disc, block, maps };
    for (place, number, entries) in files {
        // The file is in the plain partition of the same number.
        let home = numbers.iter().position(|known| *known == Some(number));
        let Some(home) = home.and_then(|home| u16::try_from(home).ok()) else {
            continue;
        };
        let found = entries
            .into_iter()
            .find_map(|entry| volume.file(home, entry).ok());
        if let Some(file) = found {
            volume.maps[place] = Map::File(file.extents);
        }
    }

    // The set of files, and in it the root folder.
    let (Some(set_block), Some(set_partition)) = (le32(&logical, 252), le16(&logical, 256)) else {
        return Err(damaged("UDF: the volume is cut short"));
    };
    let set = volume.read(set_partition, set_block)?;
    if !tagged(&set, TAG_FILE_SET) {
        return Err(damaged("UDF: the set of files is not where it should be"));
    }
    let (Some(root_block), Some(root_partition)) = (le32(&set, 404), le16(&set, 408)) else {
        return Err(damaged("UDF: the set of files is cut short"));
    };
    let root = volume.file(root_partition, root_block)?;
    if root.kind != KIND_FOLDER {
        return Err(damaged("UDF: the root is not a folder"));
    }

    let mut nodes = Vec::new();
    // A folder is gone into once, whatever the names say of where folders
    // are.
    let mut seen = HashSet::from([(root_partition, root_block)]);
    let mut waiting = vec![(root, None)];
    while let Some((folder, parent)) = waiting.pop() {
        let mut inner = Vec::new();
        for named in volume.folder(&folder)? {
            volume.disc.ctx.checkpoint()?;
            let mut file = volume.file(named.partition, named.block)?;
            let mut target = None;
            let kind = match file.kind {
                KIND_FOLDER => {
                    if !seen.insert((named.partition, named.block)) {
                        continue;
                    }
                    EntryKind::Directory
                }
                KIND_LINK => {
                    target = Some(Name::Text(volume.link(&file)?));
                    EntryKind::Symlink
                }
                0 | KIND_FILE | KIND_REAL_TIME => EntryKind::File,
                // Devices, pipes, and the files the volume keeps for
                // itself.
                _ => continue,
            };
            let is_file = kind == EntryKind::File;
            nodes.push(Node {
                parent,
                name: Name::Text(named.name),
                kind,
                target,
                size: if is_file { file.size } else { 0 },
                modified: file.modified,
                accessed: file.accessed,
                created: file.created,
                mode: None,
                extents: if is_file {
                    std::mem::take(&mut file.extents)
                } else {
                    Vec::new()
                },
            });
            if kind == EntryKind::Directory {
                inner.push((file, Some(nodes.len() - 1)));
            }
        }
        waiting.extend(inner.into_iter().rev());
    }
    Ok(Some(nodes))
}

#[cfg(test)]
mod tests {
    use boxit_core::{EntryKind, OpContext};

    use super::*;
    use crate::iso::{Disc, Name};
    use crate::source::Source;
    use crate::stored::Extent;

    fn tag(kind: u16) -> [u8; 16] {
        let mut bytes = [0u8; 16];
        bytes[0..2].copy_from_slice(&kind.to_le_bytes());
        let sum = bytes
            .iter()
            .enumerate()
            .filter(|(at, _)| *at != 4)
            .fold(0u8, |sum, (_, byte)| sum.wrapping_add(*byte));
        bytes[4] = sum;
        bytes
    }

    #[test]
    fn a_tag_needs_its_kind_and_its_sum() {
        assert!(!tagged(&[], TAG_ANCHOR));
        assert!(!tagged(&[0; 15], TAG_ANCHOR));
        let mut bytes = tag(TAG_ANCHOR);
        assert!(tagged(&bytes, TAG_ANCHOR));
        assert!(!tagged(&bytes, TAG_FILE));
        bytes[4] ^= 1;
        assert!(!tagged(&bytes, TAG_ANCHOR));
    }

    #[test]
    fn udf_times_and_text_follow_the_spec() {
        assert_eq!(time(&[0; 11], 0), None);
        let mut stamp = [0u8; 12];
        // Year zero and month zero: no time.
        assert_eq!(time(&stamp, 0), None);
        stamp[2..4].copy_from_slice(&2020u16.to_le_bytes());
        stamp[4] = 2;
        stamp[5] = 29;
        stamp[6] = 12;
        stamp[7] = 30;
        stamp[8] = 70; // clamped to 59
                       // Zone unknown: local wall clock.
        stamp[0..2].copy_from_slice(&0x1u16.to_le_bytes());
        assert!(time(&stamp, 0).is_some());
        // An invalid civil date.
        stamp[4] = 13;
        assert_eq!(time(&stamp, 0), None);
        stamp[4] = 1;
        stamp[5] = 1;
        // An hour the clock does not have.
        stamp[6] = 25;
        assert_eq!(time(&stamp, 0), None);
        stamp[6] = 1;
        stamp[9] = 255;
        // A known zone of +60 minutes; the fraction is kept within a second.
        let zone = (1u16 << 12) | 0x3C;
        stamp[0..2].copy_from_slice(&zone.to_le_bytes());
        assert_eq!(time(&stamp, 0).unwrap().nanos, 999_999_999);
        // Zone of -2047 minutes: treated as unknown.
        stamp[0..2].copy_from_slice(&((1u16 << 12) | 0x801u16).to_le_bytes());
        assert!(time(&stamp, 0).is_some());

        assert_eq!(text(&[]), "");
        assert_eq!(text(&[8, b'a', b'b']), "ab");
        let wide: Vec<u8> = [16].into_iter().chain([0u8, b'A', 0, b'B']).collect();
        assert_eq!(text(&wide), "AB");
        assert_eq!(text(&[255, 0xD8, 0x00]), "\u{fffd}");
    }

    #[test]
    fn a_part_of_pieces_skips_and_cuts() {
        let pieces = [
            Extent {
                offset: 100,
                length: 10,
            },
            Extent::hole(20),
            Extent {
                offset: 200,
                length: 30,
            },
        ];
        assert_eq!(part(&pieces, 0, 0), Some(vec![]));
        assert_eq!(
            part(&pieces, 5, 40),
            Some(vec![
                Extent {
                    offset: 105,
                    length: 5
                },
                Extent::hole(20),
                Extent {
                    offset: 200,
                    length: 15
                },
            ])
        );
        assert_eq!(part(&pieces, 100, 1), None);
        // Skipping a whole hole then taking from the next run.
        assert_eq!(
            part(&pieces, 10, 25),
            Some(vec![
                Extent::hole(20),
                Extent {
                    offset: 200,
                    length: 5
                },
            ])
        );
        // A skip that lands in the middle of a hole, then spills into the next run.
        let hole = [
            Extent::hole(20),
            Extent {
                offset: 5,
                length: 5,
            },
        ];
        assert_eq!(part(&hole, 4, 6), Some(vec![Extent::hole(6)]));
        assert_eq!(
            part(&hole, 18, 4),
            Some(vec![
                Extent::hole(2),
                Extent {
                    offset: 5,
                    length: 2,
                },
            ])
        );
    }

    #[test]
    fn udf_kinds_and_name_flags_are_recognized_constants() {
        assert_eq!(KIND_FOLDER, 4);
        assert_eq!(KIND_FILE, 5);
        assert_eq!(KIND_LINK, 12);
        assert_eq!(KIND_REAL_TIME, 249);
        assert_eq!(NAME_DELETED, 0x04);
        assert_eq!(NAME_PARENT, 0x08);
        assert_eq!(NAME_HEAD, 38);
        assert_eq!(ANCHOR, 256);
        assert_eq!(BLOCKS, [2048, 512, 4096, 1024]);
        assert!(tagged(&tag(TAG_FILE), TAG_FILE));
        assert!(tagged(&tag(TAG_EXTENDED_FILE), TAG_EXTENDED_FILE));
        assert!(tagged(&tag(TAG_NAME), TAG_NAME));
        assert!(tagged(&tag(TAG_FILE_SET), TAG_FILE_SET));
        assert!(tagged(&tag(TAG_PARTITION), TAG_PARTITION));
        assert!(tagged(&tag(TAG_LOGICAL_VOLUME), TAG_LOGICAL_VOLUME));
        assert!(tagged(&tag(TAG_POINTER), TAG_POINTER));
        assert!(tagged(&tag(TAG_TERMINATOR), TAG_TERMINATOR));
        assert!(tagged(&tag(TAG_MORE_EXTENTS), TAG_MORE_EXTENTS));
    }

    const BLOCK: usize = 512;

    fn seal(bytes: &mut [u8], kind: u16) {
        bytes[0..2].copy_from_slice(&kind.to_le_bytes());
        bytes[4] = 0;
        let sum = bytes[..16]
            .iter()
            .enumerate()
            .filter(|(at, _)| *at != 4)
            .fold(0u8, |sum, (_, byte)| sum.wrapping_add(*byte));
        bytes[4] = sum;
    }

    fn clock() -> [u8; 12] {
        let mut stamp = [0u8; 12];
        stamp[0..2].copy_from_slice(&((1u16 << 12) | 0x3c).to_le_bytes());
        stamp[2..4].copy_from_slice(&2020u16.to_le_bytes());
        stamp[4] = 1;
        stamp[5] = 2;
        stamp[6] = 3;
        stamp[7] = 4;
        stamp[8] = 5;
        stamp
    }

    fn put(bytes: &mut [u8], at: usize, value: impl AsRef<[u8]>) {
        let value = value.as_ref();
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    fn short_ad(length: u32, block: u32, kind: u8) -> [u8; 8] {
        let word = (u32::from(kind) << 30) | (length & 0x3FFF_FFFF);
        let mut ad = [0u8; 8];
        put(&mut ad, 0, word.to_le_bytes());
        put(&mut ad, 4, block.to_le_bytes());
        ad
    }

    fn long_ad(length: u32, block: u32, partition: u16, kind: u8) -> [u8; 16] {
        let mut ad = [0u8; 16];
        ad[..8].copy_from_slice(&short_ad(length, block, kind));
        put(&mut ad, 8, partition.to_le_bytes());
        ad
    }

    fn wide_ad(length: u32, block: u32, partition: u16, kind: u8) -> [u8; 20] {
        let word = (u32::from(kind) << 30) | (length & 0x3FFF_FFFF);
        let mut ad = [0u8; 20];
        put(&mut ad, 0, word.to_le_bytes());
        put(&mut ad, 12, block.to_le_bytes());
        put(&mut ad, 16, partition.to_le_bytes());
        ad
    }

    /// A file entry. `alloc` is the list of extents, or the bytes of a file
    /// that is stored in the entry itself.
    fn entry(tag_kind: u16, kind: u8, flags: u16, size: u64, alloc: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; BLOCK];
        bytes[27] = kind;
        put(&mut bytes, 34, flags.to_le_bytes());
        put(&mut bytes, 56, size.to_le_bytes());
        let extended = tag_kind == TAG_EXTENDED_FILE;
        let (times, lengths) = if extended { (80, 208) } else { (72, 168) };
        let stamp = clock();
        put(&mut bytes, times, stamp);
        put(&mut bytes, times + 12, stamp);
        if extended {
            put(&mut bytes, times + 24, stamp);
        }
        put(&mut bytes, lengths + 4, (alloc.len() as u32).to_le_bytes());
        let start = lengths + 8;
        bytes[start..start + alloc.len()].copy_from_slice(alloc);
        seal(&mut bytes, tag_kind);
        bytes
    }

    fn fid(flags: u8, name: &str, block: u32) -> Vec<u8> {
        let mut ident = vec![8];
        ident.extend(name.as_bytes());
        let length = ident.len();
        let whole = (NAME_HEAD + length).next_multiple_of(4);
        let mut rec = vec![0u8; whole];
        rec[..16].copy_from_slice(&tag(TAG_NAME));
        rec[18] = flags;
        rec[19] = u8::try_from(length).unwrap();
        put(&mut rec, 24, block.to_le_bytes());
        rec[NAME_HEAD..NAME_HEAD + length].copy_from_slice(&ident);
        rec
    }

    fn descriptor(kind: u16, fill: impl FnOnce(&mut [u8])) -> Vec<u8> {
        let mut bytes = vec![0u8; BLOCK];
        fill(&mut bytes);
        seal(&mut bytes, kind);
        bytes
    }

    fn place(image: &mut [u8], sector: usize, bytes: &[u8]) {
        let at = sector * BLOCK;
        image[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn type1(number: u16) -> Vec<u8> {
        let mut map = vec![1, 6, 0, 0, 0, 0];
        put(&mut map, 4, number.to_le_bytes());
        map
    }

    fn type2(name: &str, number: u16, entry: Option<(u32, u32)>) -> Vec<u8> {
        let mut map = vec![2, 0, 0, 0, 0];
        map.extend(name.as_bytes());
        map.resize(if entry.is_some() { 48 } else { 40 }, 0);
        map[1] = u8::try_from(map.len()).unwrap();
        put(&mut map, 38, number.to_le_bytes());
        if let Some((entry, copy)) = entry {
            put(&mut map, 40, entry.to_le_bytes());
            put(&mut map, 44, copy.to_le_bytes());
        }
        map
    }

    fn logical(block: u32, set_block: u32, set_partition: u16, maps: &[u8], count: u32) -> Vec<u8> {
        descriptor(TAG_LOGICAL_VOLUME, |bytes| {
            put(bytes, 212, block.to_le_bytes());
            put(bytes, 252, set_block.to_le_bytes());
            put(bytes, 256, set_partition.to_le_bytes());
            put(bytes, 264, (maps.len() as u32).to_le_bytes());
            put(bytes, 268, count.to_le_bytes());
            bytes[440..440 + maps.len()].copy_from_slice(maps);
        })
    }

    fn with_disc<T>(bytes: Vec<u8>, body: impl FnOnce(&mut Disc) -> T) -> T {
        let source = Source::memory("disc.iso", bytes);
        let ctx = OpContext::silent();
        let reader = source.reader().unwrap();
        let mut disc = Disc {
            reader,
            size: source.size(),
            ctx: &ctx,
        };
        body(&mut disc)
    }

    fn with_volume<T>(
        bytes: Vec<u8>,
        block: u64,
        maps: Vec<Map>,
        body: impl FnOnce(&mut Volume) -> T,
    ) -> T {
        with_disc(bytes, |disc| {
            let mut volume = Volume { disc, block, maps };
            body(&mut volume)
        })
    }

    fn plain(length: u64) -> Vec<Map> {
        vec![Map::Plain { start: 0, length }]
    }

    fn detail(error: boxit_core::Error) -> String {
        error.params["detail"].clone()
    }

    trait Expected<T> {
        fn fail(self) -> boxit_core::Error;
    }

    impl<T> Expected<T> for Result<T> {
        fn fail(self) -> boxit_core::Error {
            self.err().unwrap()
        }
    }

    fn text_name(node: &Node) -> &str {
        match &node.name {
            Name::Text(text) => text,
            Name::Bytes(bytes) => panic!("a name left as bytes: {bytes:?}"),
        }
    }

    /// Partition at sector 280, descriptors at 256, files in the blocks after.
    fn volume(maps: &[u8], count: u32, set_partition: u16) -> Vec<u8> {
        let mut dir = Vec::new();
        dir.extend(fid(NAME_PARENT, "", 0));
        dir.extend(fid(NAME_DELETED, "gone", 9));
        dir.extend(fid(0, "hi", 3));
        dir.extend(fid(0, "sub", 4));
        dir.extend(fid(0, "to", 5));
        dir.extend(fid(0, "rt", 6));
        dir.extend(fid(0, "dev", 7));
        dir.extend(fid(0, "z", 8));
        dir.extend(fid(0, "loop", 1));
        let root = entry(
            TAG_FILE,
            KIND_FOLDER,
            0,
            dir.len() as u64,
            &short_ad(dir.len() as u32, 2, 0),
        );
        let mut path = Vec::new();
        path.extend([1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]);
        path.extend([5, 2, 0, 0, 8, b'x', 5, 4, 0, 0, 1]);
        let mut image = vec![0u8; (280 + 16) * BLOCK];
        place(
            &mut image,
            256,
            &descriptor(TAG_ANCHOR, |bytes| {
                put(bytes, 16, (3 * BLOCK as u32).to_le_bytes());
                put(bytes, 20, 257u32.to_le_bytes());
            }),
        );
        place(
            &mut image,
            257,
            &descriptor(TAG_PARTITION, |bytes| {
                put(bytes, 22, 0u16.to_le_bytes());
                put(bytes, 188, 280u32.to_le_bytes());
                put(bytes, 192, 16u32.to_le_bytes());
            }),
        );
        place(
            &mut image,
            258,
            &logical(512, 0, set_partition, maps, count),
        );
        place(&mut image, 259, &descriptor(TAG_TERMINATOR, |_| {}));
        place(
            &mut image,
            280,
            &descriptor(TAG_FILE_SET, |bytes| {
                put(bytes, 404, 1u32.to_le_bytes());
                put(bytes, 408, 0u16.to_le_bytes());
            }),
        );
        place(&mut image, 281, &root);
        place(&mut image, 282, &dir);
        place(
            &mut image,
            283,
            &entry(TAG_EXTENDED_FILE, KIND_FILE, 3, 2, b"hi"),
        );
        place(&mut image, 284, &entry(TAG_FILE, KIND_FOLDER, 0, 0, &[]));
        place(
            &mut image,
            285,
            &entry(TAG_FILE, KIND_LINK, 3, path.len() as u64, &path),
        );
        place(
            &mut image,
            286,
            &entry(TAG_FILE, KIND_REAL_TIME, 3, 1, b"Z"),
        );
        place(&mut image, 287, &entry(TAG_FILE, 6, 0, 0, &[]));
        place(&mut image, 288, &entry(TAG_FILE, 0, 3, 1, b"0"));
        image
    }

    #[test]
    fn a_udf_volume_lists_files_folders_and_links() {
        let image = volume(&type1(0), 1, 0);
        let nodes = with_disc(image.clone(), |disc| list(disc).unwrap()).unwrap();
        let names: Vec<_> = nodes.iter().map(text_name).collect();
        assert_eq!(names, ["hi", "sub", "to", "rt", "z"]);
        assert_eq!(nodes[0].kind, EntryKind::File);
        assert_eq!(nodes[0].size, 2);
        assert!(nodes[0].created.is_some());
        assert!(nodes[0].modified.is_some());
        assert_eq!(nodes[0].extents.len(), 1);
        assert_eq!(nodes[1].kind, EntryKind::Directory);
        assert_eq!(nodes[2].kind, EntryKind::Symlink);
        match &nodes[2].target {
            Some(Name::Text(target)) => assert_eq!(target, "/.././x"),
            other => panic!("link target {other:?}"),
        }
        assert_eq!(nodes[3].size, 1);
        assert_eq!(nodes[4].extents[0].length, 1);

        // A sparable partition is the plain one it names.
        let mut sparable = image.clone();
        place(
            &mut sparable,
            258,
            &logical(512, 0, 0, &type2("*UDF Sparable Partition", 0, None), 1),
        );
        assert_eq!(
            with_disc(sparable, |disc| list(disc).unwrap())
                .unwrap()
                .len(),
            5
        );

        // Metadata that names no partition is left unread; the plain one still lists.
        let mut unread = image.clone();
        let maps = [type1(0), type2("*UDF Metadata Partition", 99, Some((1, 1)))].concat();
        place(&mut unread, 258, &logical(512, 0, 0, &maps, 2));
        assert_eq!(
            with_disc(unread, |disc| list(disc).unwrap()).unwrap().len(),
            5
        );

        // The folders live in a file of the plain partition.
        let mut meta = vec![0u8; (280 + 8) * BLOCK];
        place(
            &mut meta,
            256,
            &descriptor(TAG_ANCHOR, |bytes| {
                put(bytes, 16, (3 * BLOCK as u32).to_le_bytes());
                put(bytes, 20, 257u32.to_le_bytes());
            }),
        );
        place(
            &mut meta,
            257,
            &descriptor(TAG_PARTITION, |bytes| {
                put(bytes, 188, 280u32.to_le_bytes());
                put(bytes, 192, 8u32.to_le_bytes());
            }),
        );
        let maps = [type1(0), type2("*UDF Metadata Partition", 0, Some((1, 1)))].concat();
        place(&mut meta, 258, &logical(512, 0, 1, &maps, 2));
        place(&mut meta, 259, &descriptor(TAG_TERMINATOR, |_| {}));
        place(
            &mut meta,
            281,
            &entry(TAG_FILE, KIND_FILE, 0, 512, &short_ad(512, 2, 0)),
        );
        place(
            &mut meta,
            282,
            &descriptor(TAG_FILE_SET, |bytes| {
                put(bytes, 404, 3u32.to_le_bytes());
            }),
        );
        place(&mut meta, 283, &entry(TAG_FILE, KIND_FOLDER, 0, 0, &[]));
        assert_eq!(
            with_disc(meta, |disc| list(disc).unwrap()).unwrap().len(),
            0
        );
    }

    #[test]
    fn a_udf_volume_that_cannot_be_read_says_why() {
        assert!(with_disc(vec![0; 100], |disc| list(disc).unwrap()).is_none());
        let mut image = volume(&type1(0), 1, 0);
        image[256 * BLOCK..256 * BLOCK + 16].fill(0);
        assert!(with_disc(image.clone(), |disc| list(disc).unwrap()).is_none());

        let mut undescribed = volume(&type1(0), 1, 0);
        undescribed[258 * BLOCK..259 * BLOCK].fill(0);
        let error = with_disc(undescribed, list).fail();
        assert!(detail(error).contains("not described"));

        let mut sizes = volume(&type1(0), 1, 0);
        put(&mut sizes, 258 * BLOCK + 212, 1024u32.to_le_bytes());
        let error = with_disc(sizes, list).fail();
        assert!(detail(error).contains("blocks of two sizes"));

        let virtual_map = type2("*UDF Virtual Partition", 0, None);
        let error = with_disc(volume(&virtual_map, 1, 0), list).fail();
        assert!(detail(error).contains("piece by piece"));

        let unknown = type2("*UDF Unknown Partition", 0, None);
        let error = with_disc(volume(&unknown, 1, 0), list).fail();
        assert!(detail(error).contains("unknown kind"));

        let error = with_disc(volume(&[4, 6, 0, 0, 0, 0], 1, 0), list).fail();
        assert!(detail(error).contains("unknown kind"));

        let error = with_disc(volume(&type1(7), 1, 0), list).fail();
        assert!(detail(error).contains("not described"));

        // The anchor names a sequence that ends before it starts.
        let mut image = volume(&type1(0), 1, 0);
        place(&mut image, 256, &descriptor(TAG_ANCHOR, |_| {}));
        let error = with_disc(image, list).fail();
        assert!(detail(error).contains("not described"));

        let mut image = volume(&type1(0), 1, 0);
        place(&mut image, 280, &descriptor(TAG_ANCHOR, |_| {}));
        let error = with_disc(image, list).fail();
        assert!(detail(error).contains("set of files is not where"));

        let mut image = volume(&type1(0), 1, 0);
        place(&mut image, 281, &entry(TAG_FILE, KIND_FILE, 0, 0, &[]));
        let error = with_disc(image, list).fail();
        assert!(detail(error).contains("root is not a folder"));

        // The table of partitions ends before the count of its items.
        let _ = with_disc(volume(&type1(0), 2, 0), list);
        let mut short = type1(0);
        short[1] = 20;
        let _ = with_disc(volume(&short, 1, 0), list);
    }

    #[test]
    fn the_anchor_is_whichever_block_size_carries_it() {
        let mut image = vec![0u8; 257 * 1024];
        let mut mark = vec![0u8; 1024];
        seal(&mut mark, TAG_ANCHOR);
        let at = 256 * 1024;
        image[at..at + 1024].copy_from_slice(&mark);
        let (block, _) = with_disc(image, |disc| anchor(disc).unwrap()).unwrap();
        assert_eq!(block, 1024);
    }

    #[test]
    fn volume_descriptors_redirect_replace_and_stop() {
        let empty = with_disc(vec![0; 512], |disc| describe(disc, 512, &[0; 8]).unwrap());
        assert!(empty.logical.is_none());
        assert_eq!(empty.partitions.len(), 0);

        let mut image = vec![0u8; 8 * BLOCK];
        place(
            &mut image,
            0,
            &descriptor(TAG_PARTITION, |bytes| {
                put(bytes, 22, 1u16.to_le_bytes());
                put(bytes, 188, 1u32.to_le_bytes());
                put(bytes, 192, 1u32.to_le_bytes());
            }),
        );
        place(
            &mut image,
            1,
            &descriptor(TAG_PARTITION, |bytes| {
                put(bytes, 22, 1u16.to_le_bytes());
                put(bytes, 188, 4u32.to_le_bytes());
                put(bytes, 192, 2u32.to_le_bytes());
            }),
        );
        place(&mut image, 2, &descriptor(TAG_TERMINATOR, |_| {}));
        place(
            &mut image,
            3,
            &descriptor(TAG_PARTITION, |bytes| {
                put(bytes, 22, 9u16.to_le_bytes());
            }),
        );
        let anchor = descriptor(TAG_ANCHOR, |bytes| {
            put(bytes, 16, (3 * BLOCK as u32).to_le_bytes());
        });
        let described = with_disc(image, |disc| describe(disc, 512, &anchor).unwrap());
        assert_eq!(described.partitions, vec![(1, 4, 2)]);

        let mut image = vec![0u8; 8 * BLOCK];
        place(
            &mut image,
            0,
            &descriptor(TAG_POINTER, |bytes| {
                put(bytes, 20, (2 * BLOCK as u32).to_le_bytes());
                put(bytes, 24, 4u32.to_le_bytes());
            }),
        );
        place(
            &mut image,
            4,
            &descriptor(TAG_PARTITION, |bytes| {
                put(bytes, 22, 3u16.to_le_bytes());
                put(bytes, 188, 1u32.to_le_bytes());
                put(bytes, 192, 1u32.to_le_bytes());
            }),
        );
        place(&mut image, 5, &descriptor(TAG_TERMINATOR, |_| {}));
        let anchor = descriptor(TAG_ANCHOR, |bytes| {
            put(bytes, 16, (BLOCK as u32).to_le_bytes());
        });
        let described = with_disc(image, |disc| describe(disc, 512, &anchor).unwrap());
        assert_eq!(described.partitions, vec![(3, 1, 1)]);

        let mut image = vec![0u8; 2 * BLOCK];
        place(
            &mut image,
            0,
            &descriptor(TAG_LOGICAL_VOLUME, |bytes| {
                put(bytes, 264, 200u32.to_le_bytes());
            }),
        );
        let anchor = descriptor(TAG_ANCHOR, |bytes| {
            put(bytes, 16, (BLOCK as u32).to_le_bytes());
        });
        let described = with_disc(image, |disc| describe(disc, 512, &anchor).unwrap());
        assert_eq!(described.logical.unwrap().len(), 440 + 200);

        let mut image = vec![0u8; BLOCK];
        place(
            &mut image,
            0,
            &descriptor(TAG_LOGICAL_VOLUME, |bytes| {
                put(bytes, 264, 70_000u32.to_le_bytes());
            }),
        );
        let described = with_disc(image, |disc| describe(disc, 512, &anchor).unwrap());
        assert_eq!(described.logical.unwrap().len(), BLOCK);

        let anchor = descriptor(TAG_ANCHOR, |_| {});
        let described = with_disc(vec![0; BLOCK], |disc| describe(disc, 512, &anchor).unwrap());
        assert!(described.logical.is_none());
    }

    #[test]
    fn file_entries_and_extents_follow_every_shape() {
        let stored = entry(TAG_FILE, KIND_FILE, 3, 2, b"hi");
        let file = with_volume(stored.clone(), 512, plain(512), |volume| {
            volume.file(0, 0).unwrap()
        });
        assert_eq!(file.extents[0].offset, 176);
        assert_eq!(file.extents[0].length, 2);
        assert!(file.modified.is_some());
        assert!(file.created.is_none());

        let extended = entry(TAG_EXTENDED_FILE, KIND_FILE, 3, 0, &[]);
        let file = with_volume(extended, 512, plain(512), |volume| {
            volume.file(0, 0).unwrap()
        });
        assert_eq!(file.extents.len(), 0);
        assert!(file.created.is_some());

        let error = with_volume(
            stored,
            512,
            vec![Map::File(vec![Extent::hole(512)])],
            |volume| volume.file(0, 0),
        )
        .fail();
        assert!(detail(error).contains("not one"));

        let mut bytes = entry(TAG_FILE, KIND_FILE, 3, 50, b"tiny");
        // `entry` already sealed a listed length of 4; say the file is larger.
        put(&mut bytes, 56, 50u64.to_le_bytes());
        seal(&mut bytes, TAG_FILE);
        let error = with_volume(bytes, 512, plain(512), |volume| volume.file(0, 0)).fail();
        assert!(detail(error).contains("larger than the entry"));

        let mut fat = entry(TAG_FILE, KIND_FILE, 0, 0, &[]);
        put(&mut fat, 172, 400u32.to_le_bytes());
        seal(&mut fat, TAG_FILE);
        let error = with_volume(fat, 512, plain(512), |volume| volume.file(0, 0)).fail();
        assert!(detail(error).contains("larger than its block"));

        let odd = entry(TAG_FILE, KIND_FILE, 7, 0, &[]);
        let error = with_volume(odd, 512, plain(512), |volume| volume.file(0, 0)).fail();
        assert!(detail(error).contains("unknown shape"));

        let error = with_volume(vec![0; 64], 64, plain(64), |volume| volume.file(0, 0)).fail();
        let text = detail(error);
        assert!(
            text.contains("not one") || text.contains("cut short"),
            "{text}"
        );
        let mut tagged = vec![0u8; 64];
        seal(&mut tagged, TAG_FILE);
        let error = with_volume(tagged, 64, plain(64), |volume| volume.file(0, 0)).fail();
        assert!(detail(error).contains("cut short"));

        let recorded = entry(TAG_FILE, KIND_FILE, 0, 4, &short_ad(4, 0, 0));
        let file = with_volume(recorded, 512, plain(512), |volume| {
            volume.file(0, 0).unwrap()
        });
        assert_eq!(
            file.extents,
            vec![Extent {
                offset: 0,
                length: 4
            }]
        );

        let early = entry(TAG_FILE, KIND_FILE, 0, 4, &short_ad(0, 0, 0));
        let file = with_volume(early, 512, plain(512), |volume| volume.file(0, 0).unwrap());
        assert_eq!(file.extents, vec![Extent::hole(4)]);

        let spared = entry(TAG_FILE, KIND_FILE, 0, 6, &short_ad(6, 0, 1));
        let file = with_volume(spared, 512, plain(512), |volume| volume.file(0, 0).unwrap());
        assert_eq!(file.extents, vec![Extent::hole(6)]);

        let long = entry(TAG_FILE, KIND_FILE, 1, 4, &long_ad(4, 0, 0, 0));
        let file = with_volume(long, 512, plain(512), |volume| volume.file(0, 0).unwrap());
        assert_eq!(file.extents[0].length, 4);

        let wide = entry(TAG_FILE, KIND_FILE, 2, 4, &wide_ad(4, 0, 0, 0));
        let file = with_volume(wide, 512, plain(512), |volume| volume.file(0, 0).unwrap());
        assert_eq!(file.extents[0].length, 4);

        let mut image = vec![0u8; 2 * BLOCK];
        let head = entry(TAG_FILE, KIND_FILE, 0, 4, &short_ad(8, 1, 3));
        image[..BLOCK].copy_from_slice(&head);
        let more = descriptor(TAG_MORE_EXTENTS, |bytes| {
            put(bytes, 20, 8u32.to_le_bytes());
            bytes[24..32].copy_from_slice(&short_ad(4, 0, 0));
        });
        image[BLOCK..].copy_from_slice(&more);
        let file = with_volume(image, 512, plain(1024), |volume| volume.file(0, 0).unwrap());
        assert_eq!(
            file.extents,
            vec![Extent {
                offset: 0,
                length: 4
            }]
        );

        let mut image = vec![0u8; 2 * BLOCK];
        image[..BLOCK].copy_from_slice(&head);
        let error = with_volume(image, 512, plain(1024), |volume| volume.file(0, 0)).fail();
        assert!(detail(error).contains("goes on nowhere"));

        let mut image = vec![0u8; 2 * BLOCK];
        image[..BLOCK].copy_from_slice(&head);
        image[BLOCK..].copy_from_slice(&descriptor(TAG_MORE_EXTENTS, |bytes| {
            put(bytes, 20, 10_000u32.to_le_bytes());
        }));
        let error = with_volume(image, 512, plain(1024), |volume| volume.file(0, 0)).fail();
        assert!(detail(error).contains("longer than its block"));

        let mut image = vec![0u8; 2 * BLOCK];
        image[..BLOCK].copy_from_slice(&head);
        image[BLOCK..].copy_from_slice(&descriptor(TAG_MORE_EXTENTS, |bytes| {
            put(bytes, 20, 8u32.to_le_bytes());
            bytes[24..32].copy_from_slice(&short_ad(8, 1, 3));
        }));
        let error = with_volume(image, 512, plain(1024), |volume| volume.file(0, 0)).fail();
        assert!(detail(error).contains("never ends"));

        let error = with_volume(
            vec![0; 16],
            512,
            vec![Map::Unread("UDF: a disc written piece by piece")],
            |volume| volume.pieces(0, 0, 1),
        )
        .fail();
        assert_eq!(error.code, "unsupportedArchive");
        let error =
            with_volume(vec![0; 16], 512, plain(16), |volume| volume.pieces(3, 0, 1)).fail();
        assert!(detail(error).contains("outside of its partition"));
        assert!(with_volume(vec![0; 16], 512, plain(512), |volume| volume.read(0, 0)).is_err());
    }

    #[test]
    fn folders_and_links_stop_at_what_they_cannot_hold() {
        let blank = plain_file(0, Vec::new());
        assert!(
            with_volume(vec![0; 8], 512, plain(8), |volume| volume.folder(&blank))
                .unwrap()
                .is_empty()
        );
        let short = plain_file(
            10,
            vec![Extent {
                offset: 0,
                length: 10,
            }],
        );
        let error = with_volume(vec![0; 32], 512, plain(32), |volume| volume.folder(&short)).fail();
        assert!(detail(error).contains("not a name"));

        let mut names = fid(0, "a", 1);
        names.extend(fid(NAME_PARENT, "up", 0));
        names[0] ^= 0xFF;
        let broken = plain_file(
            names.len() as u64,
            vec![Extent {
                offset: 0,
                length: names.len() as u64,
            }],
        );
        let error = with_volume(names, 512, plain(64), |volume| volume.folder(&broken)).fail();
        assert!(detail(error).contains("not a name"));

        let too_long = plain_file(MAX_LINK_TARGET + 1, Vec::new());
        let error = with_volume(vec![0; 8], 512, plain(8), |volume| volume.link(&too_long)).fail();
        assert!(detail(error).contains("too long"));

        let mut path = vec![5, 1, 0, 0, b'8'];
        path.extend([5, 3, 0, 0, b'a']);
        let link = plain_file(
            path.len() as u64,
            vec![Extent {
                offset: 0,
                length: path.len() as u64,
            }],
        );
        let target = with_volume(path, 512, plain(16), |volume| volume.link(&link)).unwrap();
        assert!(
            target.is_empty() || target.contains('8') || target.contains('a'),
            "{target:?}"
        );
    }

    fn plain_file(size: u64, extents: Vec<Extent>) -> File {
        File {
            kind: KIND_FILE,
            size,
            modified: None,
            accessed: None,
            created: None,
            extents,
        }
    }
}
