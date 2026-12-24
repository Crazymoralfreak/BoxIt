//! One compressed file: `.gz`, `.bz2`, `.xz`, `.zst`, `.lz4`.
//!
//! These are not containers. The file holds the content of one file and, at
//! most, its name; it is shown as an archive of one entry, named after the
//! file itself without the extension of the compression.

use std::io::Read;

use boxit_core::{
    ArchiveFormat, ArchiveReader, ArchiveWriter, Capabilities, Entry, EntryMeta, EntrySink, Error,
    OpContext, Result, Selection, Stream, Timestamp,
};
use flate2::read::GzDecoder;

use crate::source::Source;
use crate::stream::{self, Encoder};
use crate::support::{copy, Watched};
use crate::tar_archive::stream_name;

/// The name of the entry when the file has nothing but an extension.
const NAMELESS: &str = "data";

/// The name of a file without the extension of its compression.
fn inner_name(name: &str, stream: Stream) -> String {
    let stem = ArchiveFormat::of_stream(stream, false)
        .extensions()
        .iter()
        .find_map(|extension| {
            let at = name.len().checked_sub(extension.len() + 1)?;
            let tail = name.get(at..)?;
            (tail.starts_with('.') && tail[1..].eq_ignore_ascii_case(extension)).then_some(at)
        })
        .map_or(name, |at| &name[..at]);
    if stem.is_empty() {
        String::from(NAMELESS)
    } else {
        stem.to_owned()
    }
}

/// One compressed file opened for reading.
pub struct SingleReader {
    source: Source,
    stream: Stream,
}

impl SingleReader {
    pub fn new(source: Source, stream: Stream) -> Self {
        Self { source, stream }
    }

    /// What gzip keeps about the file it compressed: its name and its time.
    fn gzip_header(&self) -> (Option<String>, Option<Timestamp>) {
        let Ok(reader) = self.source.reader() else {
            return (None, None);
        };
        let decoder = GzDecoder::new(reader);
        let Some(header) = decoder.header() else {
            return (None, None);
        };
        let name = header
            .filename()
            .map(|name| String::from_utf8_lossy(name).into_owned())
            // A name, not a path: what leads to it is of another machine.
            .and_then(|name| name.rsplit(['/', '\\']).next().map(str::to_owned))
            .filter(|name| !name.is_empty());
        let modified =
            (header.mtime() != 0).then(|| Timestamp::from_seconds(i64::from(header.mtime())));
        (name, modified)
    }

    fn entry(&self) -> Entry {
        let (name, modified) = if self.stream == Stream::Gzip {
            self.gzip_header()
        } else {
            (None, None)
        };
        Entry {
            index: 0,
            meta: EntryMeta {
                path: name.unwrap_or_else(|| inner_name(&self.source.name(), self.stream)),
                // The size is known only once the content is decompressed.
                size: None,
                modified,
                ..EntryMeta::default()
            },
            packed_size: Some(self.source.size()),
            method: Some(stream_name(self.stream).into()),
            ..Entry::default()
        }
    }
}

impl ArchiveReader for SingleReader {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: false,
            solid: false,
            parallel: false,
            has_index: true,
        }
    }

    fn entries(&mut self, _ctx: &OpContext) -> Result<Vec<Entry>> {
        Ok(vec![self.entry()])
    }

    fn extract(&mut self, pick: &Selection, sink: &dyn EntrySink, ctx: &OpContext) -> Result<()> {
        let entry = self.entry();
        if !pick.contains(&entry) {
            return Ok(());
        }
        ctx.checkpoint()?;
        let decoder = stream::decoder(self.stream, self.source.reader()?, ctx.budget.memory)?;
        let mut data = Watched::new(decoder);
        sink.accept(&entry, &mut data)
            .map_err(|error| data.settle(&entry, error))
    }
}

/// One compressed file being written.
pub struct SingleCreator<'a> {
    output: Box<dyn Encoder + 'a>,
    written: bool,
}

impl<'a> SingleCreator<'a> {
    pub fn new(output: Box<dyn Encoder + 'a>) -> Self {
        Self {
            output,
            written: false,
        }
    }
}

impl ArchiveWriter for SingleCreator<'_> {
    fn add(&mut self, meta: &EntryMeta, data: &mut dyn Read, ctx: &OpContext) -> Result<()> {
        if self.written || !meta.is_file() {
            return Err(Error::new("singleFileOnly"));
        }
        self.written = true;
        copy(data, &mut self.output, ctx)
    }

    fn finish(self: Box<Self>) -> Result<()> {
        self.output.finish()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boxit_core::{EntrySink, OpContext, Selection};
    use flate2::{Compression, GzBuilder};
    use std::io::{self, Read, Write};

    use crate::tests::Collector;

    #[test]
    fn the_entry_is_named_after_the_file() {
        assert_eq!(inner_name("notes.txt.gz", Stream::Gzip), "notes.txt");
        assert_eq!(inner_name("NOTES.TXT.GZ", Stream::Gzip), "NOTES.TXT");
        assert_eq!(inner_name("dump.sql.zstd", Stream::Zstd), "dump.sql");
        assert_eq!(inner_name("a.bz2", Stream::Bzip2), "a");
        // The extension of another compression is part of the name.
        assert_eq!(inner_name("a.gz", Stream::Xz), "a.gz");
        assert_eq!(inner_name("backup", Stream::Lz4), "backup");
        assert_eq!(inner_name(".gz", Stream::Gzip), "data");
        assert_eq!(inner_name("İ.gz", Stream::Gzip), "İ");
    }

    fn gzip_bytes(name: Option<&str>, body: &[u8]) -> Vec<u8> {
        let mut builder = GzBuilder::new();
        if let Some(name) = name {
            builder = builder.filename(name);
        }
        let mut encoder = builder.write(Vec::new(), Compression::default());
        encoder.write_all(body).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn gzip_keeps_a_nested_file_name_and_skips_empty_ones() {
        let nested = gzip_bytes(Some("dir/nested.txt"), b"hi");
        let reader = SingleReader::new(Source::memory("x.gz", nested), Stream::Gzip);
        assert_eq!(reader.entry().meta.path, "nested.txt");

        let empty = gzip_bytes(Some(""), b"hi");
        let reader = SingleReader::new(Source::memory("x.gz", empty), Stream::Gzip);
        assert_eq!(reader.entry().meta.path, "x");

        let plain = gzip_bytes(None, b"hi");
        let reader = SingleReader::new(Source::memory("notes.gz", plain), Stream::Gzip);
        assert_eq!(reader.entry().meta.path, "notes");

        let builder = GzBuilder::new()
            .mtime(1_700_000_000)
            .filename(r"C:\tmp\leaf.txt");
        let mut encoder = builder.write(Vec::new(), Compression::default());
        encoder.write_all(b"hi").unwrap();
        let stamped = encoder.finish().unwrap();
        let reader = SingleReader::new(Source::memory("leaf.gz", stamped), Stream::Gzip);
        let entry = reader.entry();
        assert_eq!(entry.meta.path, "leaf.txt");
        assert!(entry.meta.modified.is_some());
    }

    #[test]
    fn extract_skips_entries_outside_the_selection() {
        struct Drain;
        impl EntrySink for Drain {
            fn accept(
                &self,
                _entry: &boxit_core::Entry,
                data: &mut dyn Read,
            ) -> boxit_core::Result<()> {
                io::copy(data, &mut io::sink())?;
                Ok(())
            }
        }

        let bytes = gzip_bytes(Some("a.txt"), b"payload");
        let mut reader = SingleReader::new(Source::memory("a.gz", bytes), Stream::Gzip);
        let entry = reader.entry();
        let pick = Selection::paths([entry.meta.path.clone() + ".other"]);
        reader.extract(&pick, &Drain, &OpContext::silent()).unwrap();
        reader
            .extract(&Selection::All, &Drain, &OpContext::silent())
            .unwrap();
        reader
            .extract(&Selection::All, &Collector::default(), &OpContext::silent())
            .unwrap();
    }

    #[test]
    fn a_gzip_without_a_header_has_no_stored_name() {
        let reader = SingleReader::new(
            Source::memory("broken.gz", b"not gzip".to_vec()),
            Stream::Gzip,
        );
        assert_eq!(reader.entry().meta.path, "broken");
        let reader = SingleReader::new(Source::memory("empty.gz", Vec::new()), Stream::Gzip);
        assert_eq!(reader.entry().meta.path, "empty");

        let path = std::env::temp_dir().join(format!("boxit-empty-{}.gz", std::process::id()));
        std::fs::write(&path, []).unwrap();
        let source = Source::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let reader = SingleReader::new(source, Stream::Gzip);
        assert_eq!(
            reader.entry().meta.path,
            path.file_stem().unwrap().to_str().unwrap()
        );
    }
}
