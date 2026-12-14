# BoxIt v1 (experimental)

`.boxit` is lossless. Version 1 is a wire version, independent of the
application release. It requires no external dictionary or cache. ZIP is
still the default. Encryption, comments, editing and repair are not defined.

All integers are unsigned little-endian unless noted. CRCs are CRC-32/ISO-HDLC
of the indicated uncompressed bytes. They detect damage, not authorship.

1. Header: `42 4f 58 49 54 0d 0a 1a`, then `u16` version 1.
2. Consecutive independent data blocks, with no padding or per-block header.
3. Directory: `u32` block count, `u32` entry count, block records, entry
   records. The empty directory is eight zero bytes.
4. Last 20 bytes: `u64` absolute directory offset, `u64` directory byte
   length, `u32` directory CRC. The directory ends exactly at this footer.

Each 29-byte block record holds `u64` absolute offset, `u64` stored length,
`u64` decoded length, `u8` method, `u32` decoded CRC. Stored length is
positive and at most decoded length; decoded length is at most 1 MiB.
Offsets partition the payload in order. Decoded blocks form one logical
stream. A reader may skip every block outside the selected logical ranges.

- 0: verbatim, equal lengths.
- 1: pattern (below).
- 2: one Zstandard frame, no external dictionary.
- 3: one raw LZ4 block, no length prefix.

Each entry holds `u64` logical offset, `u64` length, `u8` kind (0 file,
1 directory, 2 symbolic link, 3 hard link), `u8` flags, path, then link
target for kinds 2 and 3. Strings are a `u32` byte length followed by UTF-8
(at most 65536 bytes); path components are separated by `/`. Non-files have
zero length. Ranges partition the logical stream in entry order without gaps
or overlaps. Empty ranges consume no bytes. An entry may span blocks, and
several small entries may share a block.

Flags bits 0–4 append respectively modification, creation and access time,
Unix permissions and Windows attributes, in that order. A time is signed
`i64` Unix seconds and `u32` nanoseconds below one billion. Both attribute
fields are `u32`. Other flags, unknown methods, unknown versions and trailing
bytes are invalid. Implementation limits: 128 MiB directory, at most one
million entries and one million blocks.

## Pattern stream

`u32` width W, `1 <= W <= decoded length / 2`, then W template bytes,
which are also the first output record. Commands encode subsequent complete
records. Every reference is to the first record in this block.

- `00` + W literal bytes.
- `01` + ceil(W/8) mask bytes + replacement bytes. Copy the template,
  then replace each set position in increasing order. Bit 0 of the first
  mask byte corresponds to position 0; unused high bits are zero.
- `02` + positive `u32` number of template copies.

After exactly floor(decoded length / W) records, the remaining
`decoded length mod W` bytes are literal. No terminator or padding.
Encoder heuristics are not part of the format. The comparison control
`BOXIT_BENCH_NO_PATTERN=1` disables method 1 on write, not on read.
