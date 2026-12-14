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
