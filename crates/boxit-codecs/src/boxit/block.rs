//! Independent v1 blocks. The container bounds both sizes to 1 MiB, supplies
//! the decoded length and checks the CRC. No method needs a previous block.

use boxit_core::Result;

use crate::support::{damaged, decode_error, unsupported_method};

const STORE: u8 = 0;
const PATTERN: u8 = 1;
const ZSTD: u8 = 2;
const LZ4: u8 = 3;

pub(super) fn encode(raw: &[u8], stride: Option<usize>, pattern: bool) -> Result<(u8, Vec<u8>)> {
    if raw.len() < 32 {
        return Ok((STORE, raw.to_vec()));
    }

    // Pick one encoder. A bad prediction costs at most one attempt.
    let width = if pattern {
        period(raw, stride).filter(|&width| width > 1 || uniform_records(raw, width))
    } else {
        None
    };
    let (method, mut packed) = if let Some(width) = width {
        (PATTERN, pack_pattern(raw, width))
    } else {
        match fallback(raw) {
            LZ4 => (LZ4, lz4_flex::block::compress(raw)),
            ZSTD => (ZSTD, zstd::bulk::compress(raw, 1)?),
            _ => return Ok((STORE, raw.to_vec())),
        }
    };
    if packed.len() >= raw.len() {
        packed.clear();
        packed.extend_from_slice(raw);
        return Ok((STORE, packed));
    }
    Ok((method, packed))
}

pub(super) fn decode(method: u8, packed: &[u8], size: usize) -> Result<Vec<u8>> {
    let raw = match method {
        STORE => packed.to_vec(),
        PATTERN => unpack_pattern(packed, size).ok_or_else(|| damaged("BoxIt pattern"))?,
        ZSTD => {
            // One frame, not a stream of concatenated or skippable frames.
            // Single-shot decoding uses the bounded output as its history.
            if zstd::zstd_safe::find_frame_compressed_size(packed) != Ok(packed.len()) {
                return Err(damaged("BoxIt Zstd frame"));
            }
            zstd::bulk::decompress(packed, size).map_err(decode_error)?
        }
        LZ4 => {
            // Raw LZ4 block, without a second length prefix.
            let mut bytes = vec![0; size];
            let written = lz4_flex::block::decompress_into(packed, &mut bytes).map_err(damaged)?;
            bytes.truncate(written);
            bytes
        }
        _ => return Err(unsupported_method(method)),
    };
    if raw.len() != size {
        return Err(damaged("BoxIt block length"));
    }
    Ok(raw)
}

/// Compare adjacent records at the start, middle and end. The file-size hint
/// is just another candidate: an unrelated file of the same size can follow.
fn period(raw: &[u8], stride: Option<usize>) -> Option<usize> {
    let limit = raw.len() / 2;
    let sample = limit.min(64);
    let mut best = None;
    let mut fewest = 3 * sample + 1;
    let widths = (1..=128.min(limit))
        .chain([256, 512, 1024, 2048, 4096])
        .chain(stride);
    for width in widths.filter(|w| (1..=limit).contains(w)) {
        let last = raw.len() - width - sample;
        let mut changes = 0;
        for start in [0, last / 2, last] {
            changes += raw[start..start + sample]
                .iter()
                .zip(&raw[start + width..])
                .filter(|(a, b)| a != b)
                .count();
            if changes >= fewest {
                break;
            }
        }
        // Allow up to 3/8 changed bytes. Very short records can afford
        // fewer changes because the per-record tags cost proportionally more.
        if changes < fewest && changes * 8 <= 3 * sample * width.min(3) {
            best = Some(width);
            fewest = changes;
            if changes == 0 {
                break;
            }
        }
    }
    best
}

/// True when every whole record after the template equals the template.
/// Width 1 that is not such a fill is a byte RLE of mixed data: packing
/// walks every byte, and sparse blocks then lose to LZ4 or Zstd.
fn uniform_records(raw: &[u8], width: usize) -> bool {
    let tail = raw.len() % width;
    let body = raw.len() - width - tail;
    raw[width..width + body] == raw[..body]
}

/// Four short samples, at most 4 KiB in all. Frequent repeated words favour
/// LZ4; an almost uniform byte distribution with no word matches favours
/// storing. Leave mixed blocks and small alphabets to Zstd.
fn fallback(raw: &[u8]) -> u8 {
    let length = (raw.len() / 4).min(1024);
    let mut words = [0u32; 1024];
    let mut counts = [0usize; 256];
    let mut hits = 0;
    let mut pairs = 0;
    for i in 0..4 {
        let start = i * (raw.len() - length) / 3;
        let sample = &raw[start..start + length];
        for &byte in sample {
            let count = &mut counts[usize::from(byte)];
            pairs += *count;
            *count += 1;
        }
        for &bytes in sample.as_chunks::<4>().0 {
            let word = u32::from_le_bytes(bytes);
            let slot = &mut words[(word.wrapping_mul(0x9E37_79B1) >> 22) as usize];
            hits += usize::from(*slot == word);
            *slot = word;
        }
    }
    let n = 4 * length;
    // Two independent uniform bytes match with probability 1/256. Allow
    // some skew (1/200) and don't draw that conclusion from a tiny sample.
    if hits * 4 >= length {
        LZ4
    } else if n >= 1024 && hits == 0 && pairs * 400 < n * (n - 1) {
        STORE
    } else {
        ZSTD
    }
}

// Pattern v1: u32 LE record width, one literal template, commands for the
// remaining whole records, then size % width verbatim bytes. Each command
// starts with a byte:
//   0: one literal record
//   1: ceil(width / 8) mask bytes, then replacements in position order
//      (low bit first; unused high bits must be zero)
//   2: u32 LE positive number of consecutive copies of the template.
const LITERAL: u8 = 0;
const PATCH: u8 = 1;
const REPEAT: u8 = 2;

fn pack_pattern(raw: &[u8], width: usize) -> Vec<u8> {
    let template = &raw[..width];
    let mut packed = Vec::with_capacity(raw.len());
    packed.extend_from_slice(&(width as u32).to_le_bytes());
    packed.extend_from_slice(template);
    let mut records = raw[width..].chunks_exact(width);
    let tail = records.remainder();
    let mut copies = 0u32;
    // Long periodic runs, including fills, need just one comparison.
    if uniform_records(raw, width) {
        copies = records.len() as u32;
    } else {
        for record in &mut records {
            if record == template {
                copies += 1;
                continue;
            }
            repeat(&mut packed, copies);
            copies = 0;
            patch(&mut packed, template, record);
            if packed.len() >= raw.len() {
                return packed;
            }
        }
    }
    repeat(&mut packed, copies);
    packed.extend_from_slice(tail);
    packed
}

fn repeat(packed: &mut Vec<u8>, copies: u32) {
    if copies != 0 {
        packed.push(REPEAT);
        packed.extend_from_slice(&copies.to_le_bytes());
    }
}

fn patch(packed: &mut Vec<u8>, template: &[u8], record: &[u8]) {
    let start = packed.len();
    packed.push(PATCH);
    let mask = packed.len();
    packed.resize(mask + record.len().div_ceil(8), 0);
    for (i, (&byte, &base)) in record.iter().zip(template).enumerate() {
        if byte != base {
            packed[mask + i / 8] |= 1 << (i % 8);
            packed.push(byte);
        }
    }
    if packed.len() - mask >= record.len() {
        packed.truncate(start);
        packed.push(LITERAL);
        packed.extend_from_slice(record);
    }
}

fn unpack_pattern(mut packed: &[u8], size: usize) -> Option<Vec<u8>> {
    let width = u32::from_le_bytes(packed.split_off(..4)?.try_into().ok()?) as usize;
    if width == 0 || width > size / 2 {
        return None;
    }
    let template = packed.split_off(..width)?;
    let mut raw = Vec::with_capacity(size);
    raw.extend_from_slice(template);
    let end = size - size % width;
    while raw.len() < end {
        match *packed.split_off_first()? {
            LITERAL => raw.extend_from_slice(packed.split_off(..width)?),
            PATCH => {
                let mask = packed.split_off(..width.div_ceil(8))?;
                let start = raw.len();
                raw.extend_from_slice(template);
                for (i, &byte) in mask.iter().enumerate() {
                    let mut bits = byte;
                    while bits != 0 {
                        let offset = i * 8 + bits.trailing_zeros() as usize;
                        *raw.get_mut(start + offset)? = *packed.split_off_first()?;
                        bits &= bits - 1;
                    }
                }
            }
            REPEAT => {
                let count = u32::from_le_bytes(packed.split_off(..4)?.try_into().ok()?) as usize;
                if count == 0 || count > (end - raw.len()) / width {
                    return None;
                }
                let start = raw.len();
                let stop = start + count * width;
                raw.extend_from_slice(template);
                while raw.len() < stop {
                    let take = (raw.len() - start).min(stop - raw.len());
                    raw.extend_from_within(start..start + take);
                }
            }
            _ => return None,
        }
    }
    if packed.len() != size - end {
        return None;
    }
    raw.extend_from_slice(packed);
    Some(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(raw: &[u8], stride: Option<usize>, pattern: bool, expected: u8) -> Vec<u8> {
        let (method, packed) = encode(raw, stride, pattern).unwrap();
        assert_eq!(method, expected);
        if method == STORE {
            assert_eq!(packed, raw);
        } else {
            assert!(packed.len() < raw.len());
        }
        assert_eq!(decode(method, &packed, raw.len()).unwrap(), raw);
        packed
    }

    #[test]
    fn store_short_uniformly_distributed_and_expanding_blocks() {
        for n in 1..32 {
            round_trip(&vec![42; n], Some(n), true, 0);
        }
        let uniform: Vec<_> = (0..=u8::MAX)
            .flat_map(|i| [!i, i.wrapping_mul(3), i.wrapping_mul(5), i.wrapping_mul(7)])
            .collect();
        assert_eq!(fallback(&uniform), STORE);
        round_trip(&uniform, None, true, 0);

        // Too short to call noise, but compressing it would make it bigger.
        round_trip(&uniform[..64], None, false, 0);
        // Samples suggest a fill, but the middle differs from the template.
        // Byte RLE of mixed data is left to the fallback codecs.
        let mut misleading = [0; 1024];
        misleading[100..900].fill(1);
        assert_eq!(period(&misleading, None), Some(1));
        assert!(!uniform_records(&misleading, 1));
        let (method, packed) = encode(&misleading, None, true).unwrap();
        assert_ne!(method, PATTERN);
        assert_eq!(
            decode(method, &packed, misleading.len()).unwrap(),
            misleading
        );
    }

    #[test]
    fn sparse_blocks_skip_byte_rle_and_keep_a_true_fill() {
        let mut sparse = vec![0; 1 << 16];
        sparse[1200..1320].fill(9);
        for (i, byte) in sparse[8000..8180].iter_mut().enumerate() {
            *byte = (i * 13 + 5) as u8;
        }
        assert_eq!(period(&sparse, None), Some(1));
        assert!(!uniform_records(&sparse, 1));
        let (method, packed) = encode(&sparse, None, true).unwrap();
        assert_ne!(method, PATTERN);
        assert!(packed.len() < sparse.len());
        assert_eq!(decode(method, &packed, sparse.len()).unwrap(), sparse);
        let fill = vec![0; 1 << 16];
        assert!(uniform_records(&fill, 1));
        round_trip(&fill, None, true, PATTERN);
    }

    #[test]
    fn a_wide_period_that_does_not_pack_is_stored() {
        let width = 16;
        let template: Vec<_> = (0..width as u8).collect();
        let other: Vec<_> = template.iter().map(|byte| byte ^ 0x5a).collect();
        let mut raw = template.repeat(200);
        let sample = 64;
        let last = raw.len() - width - sample;
        for byte in raw.iter_mut().take(last / 2).skip(80) {
            *byte = !*byte;
        }
        for byte in raw.iter_mut().take(last).skip(last / 2 + sample + width) {
            *byte = !*byte;
        }
        // Keep the sampled records periodic, but not equal to the template.
        for (i, byte) in raw[last / 2..last / 2 + sample + width]
            .iter_mut()
            .enumerate()
        {
            *byte = other[i % width];
        }
        for (i, byte) in raw[last..].iter_mut().enumerate() {
            *byte = other[i % width];
        }
        assert_eq!(period(&raw, None), Some(width));
        assert!(!uniform_records(&raw, width));
        round_trip(&raw, None, true, STORE);
    }

    #[test]
    fn repeated_words_with_and_without_pattern() {
        let raw = b"abcd".repeat(1024);
        round_trip(&raw, Some(4), true, 1);
        round_trip(&raw, Some(4), false, 3);
        let fill = vec![0; 1 << 20];
        assert_eq!(round_trip(&fill, None, true, 1).len(), 10);
    }

    #[test]
    fn zstd_for_a_small_alphabet_without_a_common_period() {
        let raw: Vec<_> = (0..1024)
            .flat_map(|i| [i % 11, 16 + i % 13, 32 + i % 17, 64 + i % 19])
            .map(|i| i as u8)
            .collect();
        let frame = round_trip(&raw, None, true, 2);
        assert_eq!(round_trip(&raw, None, false, 2), frame);
        assert!(decode(ZSTD, &frame.repeat(2), 2 * raw.len()).is_err());
    }

    #[test]
    fn odd_record_widths_and_file_size_hints() {
        for width in [13, 193] {
            let template: Vec<_> = (0..width as u8).collect();
            let mut raw = template.repeat(20);
            for (i, row) in raw.chunks_exact_mut(width).enumerate() {
                row[0] = i as u8;
            }
            let hint = (width > 128).then_some(width);
            assert_eq!(period(&raw, hint), Some(width));
            let packed = round_trip(&raw, hint, true, PATTERN);
            assert_eq!(&packed[..4], &(width as u32).to_le_bytes());
            if hint.is_none() {
                for invalid in [0, 17, usize::MAX] {
                    assert_eq!(period(&raw, Some(invalid)), Some(width));
                }
            } else {
                assert_eq!(period(&raw, None), None);
            }
        }
    }

    #[test]
    fn masks_and_literal_tails_cross_byte_boundaries() {
        for width in 7..=18 {
            let mut raw = vec![0; width * 20];
            for (i, row) in raw.chunks_exact_mut(width).enumerate().skip(1) {
                row[(i - 1) % width] = i as u8;
            }
            for tail in 0..width {
                let data = &raw[..raw.len() - tail];
                let packed = pack_pattern(data, width);
                assert!(packed.len() < data.len());
                assert_eq!(decode(PATTERN, &packed, data.len()).unwrap(), data);
            }
        }
    }

    #[test]
    fn v1_pattern_bytes_pin_all_three_commands() {
        let packed = b"\x09\0\0\0abcdefghi\
                       \x02\x03\0\0\0\
                       \x01\x81\x01AHI\
                       \x00123456789\
                       \x02\x01\0\0\0z";
        let raw = b"abcdefghiabcdefghiabcdefghiabcdefghiAbcdefgHI123456789abcdefghiz";
        assert_eq!(pack_pattern(raw, 9), packed);
        assert_eq!(decode(1, packed, raw.len()).unwrap(), raw);
        for len in 0..packed.len() {
            assert_eq!(
                decode(1, &packed[..len], raw.len()).unwrap_err().code,
                "damaged"
            );
        }
        assert!(decode(1, packed, raw.len() - 1).is_err());
    }

    #[test]
    fn reject_invalid_widths_commands_counts_and_padding() {
        for packed in [
            &b"\0\0\0\0"[..],
            b"\xff\xff\xff\xff",
            b"\x01\0\0\0a\x03",
            b"\x01\0\0\0a\x02\0\0\0\0",
            b"\x01\0\0\0a\x02\xff\xff\xff\xff",
            b"\x01\0\0\0a\x01\x02b",
        ] {
            assert_eq!(decode(PATTERN, packed, 32).unwrap_err().code, "damaged");
        }
    }

    #[test]
    fn exact_decoded_length_and_known_method_are_required() {
        assert_eq!(decode(0, b"x", 2).unwrap_err().code, "damaged");
        let raw = [7; 512];
        for (method, packed) in [
            (ZSTD, zstd::bulk::compress(&raw, 1).unwrap()),
            (LZ4, lz4_flex::block::compress(&raw)),
        ] {
            assert_eq!(decode(method, &packed, raw.len()).unwrap(), raw);
            for wrong in [raw.len() - 1, raw.len() + 1] {
                assert_eq!(decode(method, &packed, wrong).unwrap_err().code, "damaged");
            }
            assert!(decode(method, &[0xff], raw.len()).is_err());
        }
        let error = decode(255, b"x", 1).unwrap_err();
        assert_eq!(error.code, "unsupportedMethod");
        assert_eq!(error.params["method"], "255");
    }
}
