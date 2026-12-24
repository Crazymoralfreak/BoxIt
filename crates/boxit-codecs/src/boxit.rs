//! Experimental BoxIt v1. The data is a single logical byte stream, but
//! blocks share neither dictionaries nor decoder state. See BOXIT-V1.md.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom, Write};

use boxit_core::format::BOXIT_MAGIC;
use boxit_core::{
    ArchiveReader, ArchiveWriter, Budget, Capabilities, CreateOptions, Entry, EntryMeta, EntrySink,
    Error, Method, OpContext, Result, Selection,
};
use rayon::prelude::*;

use crate::plan;
use crate::source::{Source, SourceReader};
use crate::support::{damaged, pool, unsupported_method, Watched};
use index::{Block, Index};

mod block;
mod index;

const BLOCK: usize = 1 << 20;
const VERSION: [u8; 2] = 1u16.to_le_bytes();
const HEADER: u64 = 10;

// Batches use indexed parallel iterators so only the owner writes to the
// archive or the sink. The serial path avoids a pool for short operations.
struct Workers {
    count: usize,
    pool: Option<rayon::ThreadPool>,
}

impl Workers {
    fn new(budget: Budget) -> Result<Self> {
        let count = plan::boxit_workers(budget);
        if count == 0 {
            return Err(Error::new("notEnoughMemory"));
        }
        Ok(Self { count, pool: None })
    }

    fn map<T: Send, U: Send>(
        &mut self,
        batch: Vec<T>,
        work: impl Fn(T) -> Result<U> + Sync + Send,
    ) -> Result<Vec<U>> {
        if batch.len() <= 1 {
            return batch.into_iter().map(work).collect();
        }
        if self.pool.is_none() {
            self.pool = Some(pool(self.count)?);
        }
        self.pool
            .as_ref()
            .unwrap()
            .install(|| batch.into_par_iter().map(work).collect())
    }
}

#[derive(Default)]
struct Group {
    raw: Vec<u8>,
    stride: Option<usize>,
}

pub(super) struct Writer<W> {
    output: W,
    workers: Workers,
    method: Method,
    pattern: bool,
    pending: Group,
    queue: Vec<Group>,
    blocks: Vec<u8>,
    files: Vec<u8>,
    count: usize,
    offset: u64,
    start: u64,
    ctx: Option<OpContext>,
}

impl<W: Write> Writer<W> {
    pub fn new(mut output: W, options: &CreateOptions, budget: Budget) -> Result<Self> {
        let workers = Workers::new(budget)?;
        let method = plan::method(options);
        if !matches!(method, Method::Hybrid | Method::Store) {
            return Err(unsupported_method(method.name()));
        }
        if options.comment.as_deref().is_some_and(|s| !s.is_empty()) || options.encrypt_names {
            return Err(Error::new("cannotCreate").with("format", "boxit"));
        }
        output.write_all(BOXIT_MAGIC)?;
        output.write_all(&VERSION)?;
        Ok(Self {
            output,
            workers,
            method,
            pattern: std::env::var_os("BOXIT_BENCH_NO_PATTERN").is_none(),
            pending: Group::default(),
            queue: Vec::new(),
            blocks: Vec::new(),
            files: Vec::new(),
            count: 0,
            offset: HEADER,
            start: 0,
            ctx: None,
        })
    }

    fn check_index(&self) -> Result<()> {
        index::check_size(
            self.count,
            self.blocks.len() / 29,
            8 + self.blocks.len() + self.files.len(),
        )
    }

    fn flush(&mut self, ctx: &OpContext) -> Result<()> {
        let (method, pattern) = (self.method, self.pattern);
        let packed = self.workers.map(std::mem::take(&mut self.queue), |group| {
            ctx.checkpoint()?;
            let size = group.raw.len() as u64;
            let crc = crc32fast::hash(&group.raw);
            let (id, bytes) = if method == Method::Store {
                (0, group.raw)
            } else {
                block::encode(&group.raw, group.stride, pattern)?
            };
            Ok((id, bytes, size, crc))
        })?;
        for (id, bytes, size, crc) in packed {
            ctx.checkpoint()?;
            self.output.write_all(&bytes)?;
            self.blocks.extend(self.offset.to_le_bytes());
            self.blocks.extend((bytes.len() as u64).to_le_bytes());
            self.blocks.extend(size.to_le_bytes());
            self.blocks.push(id);
            self.blocks.extend(crc.to_le_bytes());
            self.offset += bytes.len() as u64;
            self.check_index()?;
        }
        Ok(())
    }

    fn seal(&mut self, ctx: &OpContext) -> Result<()> {
        if !self.pending.raw.is_empty() {
            self.queue.push(std::mem::take(&mut self.pending));
        }
        if self.queue.len() >= self.workers.count {
            self.flush(ctx)?;
        }
        Ok(())
    }

    fn append(&mut self, meta: &EntryMeta, input: &mut dyn Read, ctx: &OpContext) -> Result<u64> {
        let hint = meta.size.unwrap_or(BLOCK as u64);
        if hint > (BLOCK - self.pending.raw.len()) as u64 {
            self.seal(ctx)?;
        }
        let stride = (hint > 0 && hint < BLOCK as u64).then_some(hint as usize);
        if self.pending.raw.is_empty() {
            self.pending.stride = stride;
        } else if hint > 0 && self.pending.stride != stride {
            self.pending.stride = None;
        }
        let mut size = 0;
        loop {
            ctx.checkpoint()?;
            let room = BLOCK - self.pending.raw.len();
            // Limit the EOF probe to the current block.
            if self.pending.raw.is_empty() {
                self.pending.raw.reserve(BLOCK);
            }
            let n = input.take(room as u64).read_to_end(&mut self.pending.raw)?;
            size += n as u64;
            if n < room {
                break;
            }
            self.seal(ctx)?;
        }
        if meta.size.is_some_and(|expected| expected != size) {
            return Err(Error::new("damagedEntry").with("name", &meta.path));
        }
        Ok(size)
    }
}

impl<W: Write + Send> ArchiveWriter for Writer<W> {
    fn add(&mut self, meta: &EntryMeta, data: &mut dyn Read, ctx: &OpContext) -> Result<()> {
        ctx.checkpoint()?;
        let limit = plan::boxit_workers(ctx.budget);
        if limit == 0 {
            return Err(Error::new("notEnoughMemory"));
        }
        if limit < self.workers.count {
            self.flush(ctx)?;
            self.workers = Workers::new(ctx.budget)?;
        }
        self.ctx = Some(ctx.clone());
        let size = if meta.is_file() {
            self.append(meta, data, ctx)?
        } else {
            0
        };
        index::put_file(&mut self.files, self.start, size, meta)?;
        self.start += size;
        self.count += 1;
        self.check_index()
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        if let Some(ctx) = self.ctx.take() {
            ctx.checkpoint()?;
            self.seal(&ctx)?;
            self.flush(&ctx)?;
        }
        let count = (self.blocks.len() / 29) as u32;
        let files = self.count as u32;
        let len = 8 + (self.blocks.len() + self.files.len()) as u64;
        let mut crc = crc32fast::Hasher::new();
        for part in [
            &count.to_le_bytes()[..],
            &files.to_le_bytes(),
            &self.blocks,
            &self.files,
        ] {
            crc.update(part);
            self.output.write_all(part)?;
        }
        self.output.write_all(&self.offset.to_le_bytes())?;
        self.output.write_all(&len.to_le_bytes())?;
        self.output.write_all(&crc.finalize().to_le_bytes())?;
        self.output.flush()?;
        Ok(())
    }
}

pub(super) struct Reader {
    source: Source,
    index: Option<Index>,
}

impl Reader {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            index: None,
        }
    }

    fn index(&mut self, ctx: &OpContext) -> Result<&Index> {
        ctx.checkpoint()?;
        if self.index.is_none() {
            self.index = Some(Index::load(&self.source, ctx)?);
        }
        Ok(self.index.as_ref().unwrap())
    }
}

// A sink may consume just a prefix. Resolve the next position by absolute
// offset, retaining the last shared block across calls to accept().
struct Stream<'a> {
    input: SourceReader,
    blocks: &'a [Block],
    workers: Workers,
    ready: VecDeque<(u64, Vec<u8>)>,
    position: u64,
    end: u64,
    ctx: &'a OpContext,
}

impl Stream<'_> {
    fn refill(&mut self) -> Result<()> {
        let first = self
            .blocks
            .partition_point(|b| b.start + b.size as u64 <= self.position);
        let mut batch = Vec::new();
        for block in self.blocks[first..].iter().take(self.workers.count) {
            if block.start >= self.end {
                break;
            }
            self.ctx.checkpoint()?;
            if batch.is_empty() {
                self.input.seek(SeekFrom::Start(block.offset))?;
            }
            let mut data = vec![0; block.packed];
            self.input.read_exact(&mut data)?;
            batch.push((block, data));
        }
        let ctx = self.ctx;
        self.ready = self
            .workers
            .map(batch, |(block, data)| {
                ctx.checkpoint()?;
                let raw = block::decode(block.method, &data, block.size)?;
                if raw.len() != block.size || crc32fast::hash(&raw) != block.crc {
                    return Err(damaged("BoxIt block checksum"));
                }
                Ok((block.start, raw))
            })?
            .into();
        Ok(())
    }
}

impl Read for Stream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.position == self.end {
            return Ok(0);
        }
        self.ctx.checkpoint().map_err(Error::into_io)?;
        while self
            .ready
            .front()
            .is_some_and(|(at, bytes)| self.position >= *at + bytes.len() as u64)
        {
            self.ready.pop_front();
        }
        if self.ready.is_empty() {
            self.refill().map_err(Error::into_io)?;
        }
        let (at, bytes) = self.ready.front().ok_or(io::ErrorKind::UnexpectedEof)?;
        let start = (self.position - at) as usize;
        let n = (self.end - self.position).min(buf.len() as u64) as usize;
        let n = n.min(bytes.len() - start);
        buf[..n].copy_from_slice(&bytes[start..start + n]);
        self.position += n as u64;
        Ok(n)
    }
}

impl ArchiveReader for Reader {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            has_index: true,
            random_access: true,
            solid: true,
            parallel: true,
        }
    }

    fn entries(&mut self, ctx: &OpContext) -> Result<Vec<Entry>> {
        Ok(self
            .index(ctx)?
            .files
            .iter()
            .map(|file| file.entry.clone())
            .collect())
    }

    fn tied(&mut self, id: u64, ctx: &OpContext) -> Result<Vec<u64>> {
        let index = self.index(ctx)?;
        let Some(file) = index.files.get(id as usize) else {
            return Ok(Vec::new());
        };
        let end = file.start + file.entry.meta.size.unwrap_or_default();
        if end == file.start {
            return Ok(Vec::new());
        }
        let last = index.blocks.partition_point(|block| block.start < end) - 1;
        let block = &index.blocks[last];
        let limit = block.start + block.size as u64;
        Ok(index.files[id as usize + 1..]
            .iter()
            .take_while(|other| other.start < limit)
            .filter(|other| other.entry.meta.size != Some(0))
            .map(|other| other.entry.index)
            .collect())
    }

    fn extract(&mut self, pick: &Selection, sink: &dyn EntrySink, ctx: &OpContext) -> Result<()> {
        let input = self.source.reader()?;
        let index = self.index(ctx)?;
        let mut data = Stream {
            input,
            blocks: &index.blocks,
            workers: Workers::new(ctx.budget)?,
            ready: VecDeque::new(),
            position: 0,
            end: 0,
            ctx,
        };
        for file in &index.files {
            ctx.checkpoint()?;
            if pick.contains(&file.entry) {
                data.position = file.start;
                data.end = file.start + file.entry.meta.size.unwrap_or_default();
                let mut watched = Watched::new(&mut data);
                sink.accept(&file.entry, &mut watched)
                    .map_err(|err| watched.settle(&file.entry, err))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boxit_core::{ArchiveFormat, Budget, CreateOptions, EntryMeta, Method, OpContext};
    use std::io::Cursor;

    #[test]
    fn writer_refuses_unsupported_methods_and_options() {
        let budget = Budget {
            threads: 1,
            memory: 64 << 20,
        };
        let mut options = CreateOptions::new(ArchiveFormat::BoxIt);
        options.method = Some(Method::Zstd);
        assert!(Writer::new(Cursor::new(Vec::new()), &options, budget).is_err());

        options.method = Some(Method::Hybrid);
        options.comment = Some(String::from("note"));
        assert_eq!(
            Writer::new(Cursor::new(Vec::new()), &options, budget)
                .err()
                .unwrap()
                .code,
            "cannotCreate"
        );

        options.comment = None;
        options.encrypt_names = true;
        assert_eq!(
            Writer::new(Cursor::new(Vec::new()), &options, budget)
                .err()
                .unwrap()
                .code,
            "cannotCreate"
        );

        options.encrypt_names = false;
        let mut writer = Writer::new(Cursor::new(Vec::new()), &options, budget).unwrap();
        let ctx = OpContext::silent();
        let mut data = Cursor::new(b"abc");
        let mut meta = EntryMeta::file("a.txt", 2);
        assert_eq!(
            writer.add(&meta, &mut data, &ctx).unwrap_err().code,
            "damagedEntry"
        );
        meta = EntryMeta::file("a.txt", 3);
        data = Cursor::new(b"abc");
        writer.add(&meta, &mut data, &ctx).unwrap();
        Box::new(writer).finish().unwrap();
    }

    #[test]
    fn writer_accepts_store_without_the_pattern_codec() {
        let budget = Budget {
            threads: 2,
            memory: 64 << 20,
        };
        let mut options = CreateOptions::new(ArchiveFormat::BoxIt);
        options.method = Some(Method::Store);
        let mut writer = Writer::new(Cursor::new(Vec::new()), &options, budget).unwrap();
        let ctx = OpContext::silent();
        let mut data = Cursor::new(b"payload");
        writer
            .add(&EntryMeta::file("a.txt", 7), &mut data, &ctx)
            .unwrap();
        writer
            .add(&EntryMeta::directory("dir"), &mut Cursor::new([]), &ctx)
            .unwrap();
        Box::new(writer).finish().unwrap();
    }

    #[test]
    fn workers_follow_the_budget_and_a_cancelled_add_stops() {
        let tiny = Budget {
            threads: 2,
            memory: 1,
        };
        assert_eq!(Workers::new(tiny).err().unwrap().code, "notEnoughMemory");
        let options = CreateOptions::new(ArchiveFormat::BoxIt);
        let mut writer = Writer::new(
            Cursor::new(Vec::new()),
            &options,
            Budget {
                threads: 2,
                memory: 64 << 20,
            },
        )
        .unwrap();
        let empty = OpContext::silent();
        let none = Budget {
            threads: 1,
            memory: 0,
        };
        let starved = OpContext {
            budget: none,
            ..OpContext::silent()
        };
        assert_eq!(
            writer
                .add(&EntryMeta::file("a", 1), &mut &b"z"[..], &starved)
                .unwrap_err()
                .code,
            "notEnoughMemory"
        );
        writer
            .add(&EntryMeta::file("b", 1), &mut &b"z"[..], &empty)
            .unwrap();
        let fewer = OpContext {
            budget: Budget {
                threads: 1,
                memory: 64 << 20,
            },
            ..OpContext::silent()
        };
        writer
            .add(&EntryMeta::file("c", 1), &mut &b"z"[..], &fewer)
            .unwrap();
        let budget = Budget {
            threads: 2,
            memory: 64 << 20,
        };
        let mut workers = Workers::new(budget).unwrap();
        assert_eq!(
            workers
                .map(vec![1, 2], |value| Ok::<_, Error>(value + 1))
                .unwrap(),
            vec![2, 3]
        );
        assert_eq!(
            workers
                .map(Vec::<u8>::new(), |_| Ok::<_, Error>(0))
                .unwrap()
                .len(),
            0
        );
        let options = CreateOptions::new(ArchiveFormat::BoxIt);
        let mut writer = Writer::new(Cursor::new(Vec::new()), &options, budget).unwrap();
        let ctx = OpContext::silent();
        ctx.control.cancel();
        assert!(writer
            .add(&EntryMeta::file("a", 1), &mut &b"z"[..], &ctx)
            .unwrap_err()
            .is_cancelled());
    }
}
