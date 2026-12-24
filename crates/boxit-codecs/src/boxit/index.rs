//! Wire layout of the v1 directory. All ranges form exact partitions of the
//! physical payload and the logical byte stream, respectively.

use std::io::{Read, Seek, SeekFrom};

use boxit_core::{Entry, EntryKind, EntryMeta, Error, Method, OpContext, Result, Timestamp};

use super::{BLOCK, HEADER, VERSION};
use crate::source::Source;
use crate::support::{damaged, unsupported_method};

const FOOTER: u64 = 20;
const MAX_INDEX: usize = 128 << 20;
const MAX_ENTRIES: usize = 1_000_000;
const MAX_TEXT: usize = 65536;

#[derive(Default)]
pub(super) struct Index {
    pub blocks: Vec<Block>,
    pub files: Vec<File>,
}

pub(super) struct Block {
    pub offset: u64,
    pub start: u64,
    pub packed: usize,
    pub size: usize,
    pub method: u8,
    pub crc: u32,
}

pub(super) struct File {
    pub entry: Entry,
    pub start: u64,
}

fn invalid() -> Error {
    damaged("BoxIt index")
}

fn text(out: &mut Vec<u8>, value: &str) -> Result<()> {
    if value.len() > MAX_TEXT {
        return Err(invalid());
    }
    out.extend((value.len() as u32).to_le_bytes());
    out.extend(value.as_bytes());
    Ok(())
}

fn kind(meta: &EntryMeta) -> Result<u8> {
    match (meta.kind, meta.link_target.is_some()) {
        (EntryKind::File, false) => Ok(0),
        (EntryKind::Directory, false) => Ok(1),
        (EntryKind::Symlink, true) => Ok(2),
        (EntryKind::Hardlink, true) => Ok(3),
        _ => Err(invalid()),
    }
}

pub(super) fn put_file(out: &mut Vec<u8>, start: u64, size: u64, meta: &EntryMeta) -> Result<()> {
    out.extend(start.to_le_bytes());
    out.extend(size.to_le_bytes());
    out.push(kind(meta)?);
    let flags = u8::from(meta.modified.is_some())
        | (u8::from(meta.created.is_some()) << 1)
        | (u8::from(meta.accessed.is_some()) << 2)
        | (u8::from(meta.unix_mode.is_some()) << 3)
        | (u8::from(meta.windows_attributes.is_some()) << 4);
    out.push(flags);
    text(out, &meta.path)?;
    if let Some(target) = &meta.link_target {
        text(out, target)?;
    }
    for stamp in [meta.modified, meta.created, meta.accessed]
        .into_iter()
        .flatten()
    {
        if stamp.nanos >= 1_000_000_000 {
            return Err(invalid());
        }
        out.extend(stamp.seconds.to_le_bytes());
        out.extend(stamp.nanos.to_le_bytes());
    }
    for bits in [meta.unix_mode, meta.windows_attributes]
        .into_iter()
        .flatten()
    {
        out.extend(bits.to_le_bytes());
    }
    Ok(())
}

pub(super) fn check_size(files: usize, blocks: usize, bytes: usize) -> Result<()> {
    if files > MAX_ENTRIES || blocks > MAX_ENTRIES || bytes > MAX_INDEX {
        return Err(Error::new("notEnoughMemory"));
    }
    Ok(())
}

struct Parser<'a>(&'a [u8]);

impl Parser<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.0
            .split_off(..N)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(invalid)
    }

    fn word(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    fn text(&mut self) -> Result<String> {
        let len = u32::from_le_bytes(self.take()?) as usize;
        if len > MAX_TEXT {
            return Err(invalid());
        }
        let bytes = self.0.split_off(..len).ok_or_else(invalid)?;
        Ok(str::from_utf8(bytes).map_err(damaged)?.to_owned())
    }

    fn meta(&mut self, size: u64) -> Result<EntryMeta> {
        let [tag, flags] = self.take()?;
        let kind = match tag {
            0 => EntryKind::File,
            1 => EntryKind::Directory,
            2 => EntryKind::Symlink,
            3 => EntryKind::Hardlink,
            _ => return Err(invalid()),
        };
        if flags > 31 || (tag != 0 && size != 0) {
            return Err(invalid());
        }
        let path = self.text()?;
        let link_target = (tag >= 2).then(|| self.text()).transpose()?;
        let mut time = |bit: u8| -> Result<Option<Timestamp>> {
            if flags & bit == 0 {
                return Ok(None);
            }
            let seconds = i64::from_le_bytes(self.take()?);
            let nanos = u32::from_le_bytes(self.take()?);
            if nanos >= 1_000_000_000 {
                return Err(invalid());
            }
            Ok(Some(Timestamp { seconds, nanos }))
        };
        Ok(EntryMeta {
            path,
            kind,
            link_target,
            size: Some(size),
            modified: time(1)?,
            created: time(2)?,
            accessed: time(4)?,
            unix_mode: (flags & 8 != 0)
                .then(|| self.take().map(u32::from_le_bytes))
                .transpose()?,
            windows_attributes: (flags & 16 != 0)
                .then(|| self.take().map(u32::from_le_bytes))
                .transpose()?,
        })
    }
}

impl Index {
    pub fn load(source: &Source, ctx: &OpContext) -> Result<Self> {
        ctx.checkpoint()?;
        let mut input = source.reader()?;
        let mut header = [0; HEADER as usize];
        input.read_exact(&mut header)?;
        if &header[..8] != boxit_core::format::BOXIT_MAGIC {
            return Err(invalid());
        }
        if header[8..] != VERSION {
            return Err(Error::new("unsupportedFormat").with("format", "BoxIt"));
        }
        let end = source.size().checked_sub(FOOTER).ok_or_else(invalid)?;
        input.seek(SeekFrom::Start(end))?;
        let mut footer = [0; FOOTER as usize];
        input.read_exact(&mut footer)?;
        let mut tail = Parser(&footer);
        let offset = tail.word()?;
        let len = tail.word()?;
        let crc = u32::from_le_bytes(tail.take()?);
        if offset < HEADER || offset.checked_add(len) != Some(end) || len > MAX_INDEX as u64 {
            return Err(invalid());
        }
        if len > ctx.budget.memory {
            return Err(Error::new("notEnoughMemory"));
        }
        input.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; len as usize];
        input.read_exact(&mut bytes)?;
        if crc32fast::hash(&bytes) != crc {
            return Err(invalid());
        }
        Self::parse(&bytes, offset, ctx)
    }

    fn parse(bytes: &[u8], end: u64, ctx: &OpContext) -> Result<Self> {
        let mut parser = Parser(bytes);
        let count = u32::from_le_bytes(parser.take()?) as usize;
        let files = u32::from_le_bytes(parser.take()?) as usize;
        check_size(files, count, bytes.len())?;
        let mut index = Self::default();
        let mut offset = HEADER;
        let mut start = 0;
        for _ in 0..count {
            ctx.checkpoint()?;
            let at = parser.word()?;
            let packed = parser.word()?;
            let size = parser.word()?;
            let [method] = parser.take()?;
            let crc = u32::from_le_bytes(parser.take()?);
            if method > 3 {
                return Err(unsupported_method(method));
            }
            if offset != at
                || packed == 0
                || packed > size
                || size > BLOCK as u64
                || (method == 0 && packed != size)
            {
                return Err(invalid());
            }
            index.blocks.push(Block {
                offset,
                start,
                packed: packed as usize,
                size: size as usize,
                method,
                crc,
            });
            offset += packed;
            start += size;
        }
        let mut position = 0;
        let mut next = 0;
        for id in 0..files {
            ctx.checkpoint()?;
            let at = parser.word()?;
            let size = parser.word()?;
            if at != position || size > start - position {
                return Err(invalid());
            }
            let meta = parser.meta(size)?;
            position += size;
            // A shared block is charged to its first file only.
            let mut packed = 0;
            while next < count && index.blocks[next].start < position {
                packed += index.blocks[next].packed as u64;
                next += 1;
            }
            let entry = Entry {
                index: id as u64,
                meta,
                packed_size: (packed > 0 || size == 0).then_some(packed),
                method: (size > 0).then(|| Method::Hybrid.name().into()),
                ..Entry::default()
            };
            index.files.push(File { entry, start: at });
        }
        if offset != end || start != position || !parser.0.is_empty() {
            return Err(invalid());
        }
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_file_rejects_impossible_metadata() {
        let mut out = Vec::new();
        let long = "x".repeat(MAX_TEXT + 1);
        let mut meta = EntryMeta::file(&long, 1);
        assert!(put_file(&mut out, 0, 1, &meta).is_err());

        meta = EntryMeta::file("a", 1);
        meta.kind = EntryKind::Symlink;
        assert!(put_file(&mut out, 0, 1, &meta).is_err());

        meta = EntryMeta::symlink("a", "b");
        meta.modified = Some(Timestamp {
            seconds: 1,
            nanos: 1_000_000_000,
        });
        assert!(put_file(&mut out, 0, 0, &meta).is_err());
    }

    #[test]
    fn check_size_enforces_the_index_ceiling() {
        assert!(check_size(MAX_ENTRIES, 0, 0).is_ok());
        assert_eq!(
            check_size(MAX_ENTRIES + 1, 0, 0).unwrap_err().code,
            "notEnoughMemory"
        );
        assert_eq!(
            check_size(0, MAX_ENTRIES + 1, 0).unwrap_err().code,
            "notEnoughMemory"
        );
        assert_eq!(
            check_size(0, 0, MAX_INDEX + 1).unwrap_err().code,
            "notEnoughMemory"
        );
    }

    #[test]
    fn parse_rejects_truncated_and_inconsistent_indexes() {
        let ctx = OpContext::silent();
        assert!(Index::parse(&[], HEADER, &ctx).is_err());
        assert!(Index::parse(&[0; 7], HEADER, &ctx).is_err());

        let mut bytes = Vec::new();
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes.extend(HEADER.to_le_bytes());
        bytes.extend(4u64.to_le_bytes());
        bytes.extend(4u64.to_le_bytes());
        bytes.push(4);
        bytes.extend(0u32.to_le_bytes());
        assert_eq!(
            Index::parse(&bytes, HEADER + 4, &ctx).err().unwrap().code,
            "unsupportedMethod"
        );

        let mut bytes = Vec::new();
        bytes.extend(0u32.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(0u64.to_le_bytes());
        bytes.extend(1u64.to_le_bytes());
        bytes.push(0);
        bytes.push(0);
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(b"a");
        assert!(Index::parse(&bytes, HEADER, &ctx).is_err());
    }

    #[test]
    fn load_rejects_bad_headers_and_footers() {
        let ctx = OpContext::silent();
        let tiny = Source::memory("a.boxit", vec![0; 8]);
        assert!(Index::load(&tiny, &ctx).is_err());

        let mut bytes = Vec::new();
        bytes.extend(boxit_core::format::BOXIT_MAGIC);
        bytes.extend(99u16.to_le_bytes());
        bytes.extend([0u8; 20]);
        let wrong = Source::memory("a.boxit", bytes);
        assert_eq!(
            Index::load(&wrong, &ctx).err().unwrap().code,
            "unsupportedFormat"
        );

        let mut bytes = Vec::new();
        bytes.extend(boxit_core::format::BOXIT_MAGIC);
        bytes.extend(VERSION);
        bytes.extend([0u8; 20]);
        let short = Source::memory("a.boxit", bytes);
        assert!(Index::load(&short, &ctx).is_err());
    }

    fn wrap(index: &[u8]) -> Vec<u8> {
        wrap_at(index, 0)
    }

    fn wrap_at(index: &[u8], payload: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(boxit_core::format::BOXIT_MAGIC);
        out.extend(VERSION);
        out.resize(HEADER as usize + payload, 0);
        let offset = out.len() as u64;
        out.extend(index);
        out.extend(offset.to_le_bytes());
        out.extend((index.len() as u64).to_le_bytes());
        out.extend(crc32fast::hash(index).to_le_bytes());
        out
    }

    #[test]
    fn a_well_formed_index_loads_and_a_broken_one_does_not() {
        let ctx = OpContext::silent();
        let empty = wrap(&{
            let mut index = Vec::new();
            index.extend(0u32.to_le_bytes());
            index.extend(0u32.to_le_bytes());
            index
        });
        let loaded = Index::load(&Source::memory("empty.boxit", empty.clone()), &ctx).unwrap();
        assert!(loaded.files.is_empty());

        let mut files = Vec::new();
        let mut meta = EntryMeta::file("a", 4);
        meta.modified = Some(Timestamp::from_seconds(10));
        meta.unix_mode = Some(0o644);
        meta.windows_attributes = Some(0x20);
        put_file(&mut files, 0, 4, &meta).unwrap();
        put_file(&mut files, 4, 0, &EntryMeta::directory("d")).unwrap();
        let link = EntryMeta {
            path: String::from("h"),
            kind: EntryKind::Hardlink,
            link_target: Some(String::from("a")),
            size: Some(0),
            ..EntryMeta::default()
        };
        put_file(&mut files, 4, 0, &link).unwrap();
        let mut index = Vec::new();
        index.extend(1u32.to_le_bytes());
        index.extend(3u32.to_le_bytes());
        index.extend(HEADER.to_le_bytes());
        index.extend(4u64.to_le_bytes());
        index.extend(4u64.to_le_bytes());
        index.push(0);
        index.extend(0u32.to_le_bytes());
        index.extend(&files);
        let parsed = Index::parse(&index, HEADER + 4, &ctx).unwrap();
        assert_eq!(parsed.files.len(), 3);
        assert_eq!(parsed.files[0].entry.packed_size, Some(4));
        assert_eq!(parsed.files[1].entry.packed_size, Some(0));
        assert!(Index::load(&Source::memory("a.boxit", wrap_at(&index, 4)), &ctx).is_ok());

        let mut bad = wrap(&index);
        bad[8] = 0;
        assert_eq!(
            Index::load(&Source::memory("a.boxit", bad), &ctx)
                .err()
                .unwrap()
                .code,
            "unsupportedFormat"
        );
        let mut bad = wrap(&index);
        let index_at = HEADER as usize;
        bad[index_at] ^= 0xFF;
        assert!(Index::load(&Source::memory("a.boxit", bad), &ctx).is_err());

        let mut tight = OpContext::silent();
        tight.budget.memory = 1;
        assert_eq!(
            Index::load(&Source::memory("a.boxit", wrap(&index)), &tight)
                .err()
                .unwrap()
                .code,
            "notEnoughMemory"
        );

        let mut bytes = index.clone();
        bytes.push(1);
        assert!(Index::parse(&bytes, HEADER + 4, &ctx).is_err());

        let mut packed = Vec::new();
        packed.extend(1u32.to_le_bytes());
        packed.extend(0u32.to_le_bytes());
        packed.extend(HEADER.to_le_bytes());
        packed.extend(0u64.to_le_bytes());
        packed.extend(4u64.to_le_bytes());
        packed.push(0);
        packed.extend(0u32.to_le_bytes());
        assert!(Index::parse(&packed, HEADER + 4, &ctx).is_err());

        let mut wide = Vec::new();
        wide.extend(1u32.to_le_bytes());
        wide.extend(0u32.to_le_bytes());
        wide.extend(HEADER.to_le_bytes());
        wide.extend(5u64.to_le_bytes());
        wide.extend(4u64.to_le_bytes());
        wide.push(0);
        wide.extend(0u32.to_le_bytes());
        assert!(Index::parse(&wide, HEADER + 5, &ctx).is_err());

        let mut text = Vec::new();
        text.extend(0u32.to_le_bytes());
        text.extend(1u32.to_le_bytes());
        text.extend(0u64.to_le_bytes());
        text.extend(0u64.to_le_bytes());
        text.push(0);
        text.push(0);
        text.extend(1u32.to_le_bytes());
        text.push(0xFF);
        assert!(Index::parse(&text, HEADER, &ctx).is_err());

        let mut flags = Vec::new();
        flags.extend(0u32.to_le_bytes());
        flags.extend(1u32.to_le_bytes());
        flags.extend(0u64.to_le_bytes());
        flags.extend(0u64.to_le_bytes());
        flags.push(1);
        flags.push(32);
        flags.extend(1u32.to_le_bytes());
        flags.push(b'd');
        assert!(Index::parse(&flags, HEADER, &ctx).is_err());

        let mut nanos = Vec::new();
        nanos.extend(0u32.to_le_bytes());
        nanos.extend(1u32.to_le_bytes());
        nanos.extend(0u64.to_le_bytes());
        nanos.extend(0u64.to_le_bytes());
        nanos.push(0);
        nanos.push(1);
        nanos.extend(1u32.to_le_bytes());
        nanos.push(b'a');
        nanos.extend(1i64.to_le_bytes());
        nanos.extend(1_000_000_000u32.to_le_bytes());
        assert!(Index::parse(&nanos, HEADER, &ctx).is_err());

        let mut stored = Vec::new();
        stored.extend(1u32.to_le_bytes());
        stored.extend(0u32.to_le_bytes());
        stored.extend(HEADER.to_le_bytes());
        stored.extend(3u64.to_le_bytes());
        stored.extend(4u64.to_le_bytes());
        stored.push(0);
        stored.extend(0u32.to_le_bytes());
        assert!(Index::parse(&stored, HEADER + 3, &ctx).is_err());

        let mut long = Vec::new();
        long.extend(0u32.to_le_bytes());
        long.extend(1u32.to_le_bytes());
        long.extend(0u64.to_le_bytes());
        long.extend(0u64.to_le_bytes());
        long.push(0);
        long.push(0);
        long.extend(((MAX_TEXT as u32) + 1).to_le_bytes());
        assert!(Index::parse(&long, HEADER, &ctx).is_err());
    }
}
