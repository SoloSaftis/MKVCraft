//! Byte and bit helpers shared by the disc, stream and file-writing code.

/// Big-endian readers that return `None` instead of panicking past the end.
pub fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

pub fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// Reads bits most-significant first. Reads past the end give zeros and set `overrun`.
pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    pub overrun: bool,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            overrun: false,
        }
    }

    pub fn bit(&mut self) -> u32 {
        let byte = self.pos >> 3;
        if byte >= self.data.len() {
            self.overrun = true;
            return 0;
        }
        let v = (self.data[byte] >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        v as u32
    }

    pub fn bits(&mut self, n: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit();
        }
        v
    }

    pub fn skip(&mut self, n: usize) {
        self.pos += n;
        if self.pos > self.data.len() * 8 {
            self.overrun = true;
        }
    }

    /// Unsigned Exp-Golomb code, as used by H.264 and HEVC headers.
    pub fn ue(&mut self) -> u32 {
        let mut zeros = 0;
        while self.bit() == 0 {
            zeros += 1;
            if zeros > 31 || self.overrun {
                self.overrun = true;
                return 0;
            }
        }
        if zeros == 0 {
            return 0;
        }
        // Capped well above any real header field. A malformed stream can code a value near
        // 2^32; without this cap the callers' own `+ 8`, `* 4` and the like would overflow
        // (a panic in a checked build), so the value is held to a size that keeps every such
        // step inside 32 bits. No genuine field in an H.264 or HEVC header comes near it.
        const MAX_UE: u32 = 0x00ff_ffff;
        ((1u32 << zeros) - 1)
            .wrapping_add(self.bits(zeros))
            .min(MAX_UE)
    }

    /// Signed Exp-Golomb code.
    pub fn se(&mut self) -> i32 {
        let k = self.ue();
        if k & 1 == 1 {
            (k / 2 + 1) as i32
        } else {
            -((k / 2) as i32)
        }
    }
}

/// Removes the escape bytes (00 00 03) from a NAL unit so its header fields can be read.
pub fn unescape_nal(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
        out.push(b);
    }
    out
}

/// Splits a start-code stream (00 00 01 …) into its units, without the start codes and
/// without the zero bytes that pad the end of a unit.
pub fn split_start_codes(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else if data[i + 2] > 1 {
            // Neither this position nor the next two can start a 00 00 01.
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &s) in starts.iter().enumerate() {
        let mut end = if n + 1 < starts.len() {
            starts[n + 1] - 3
        } else {
            data.len()
        };
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            out.push(&data[s..end]);
        }
    }
    out
}

/// Finds the next 00 00 01 start code at or after `from`; returns the index of its first zero.
pub fn find_start_code(data: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            return Some(i);
        }
        i += if data[i + 2] > 1 { 3 } else { 1 };
    }
    None
}

/// 64-bit FNV-1a, used to check that a copied file reads back the same.
pub struct Fnv64(pub u64);

impl Fnv64 {
    pub fn new() -> Self {
        Fnv64(0xcbf29ce484222325)
    }
    pub fn update(&mut self, data: &[u8]) {
        let mut h = self.0;
        for &b in data {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        self.0 = h;
    }
}

/// A fast 64-bit check sum that takes eight bytes at a time, used to compare a copied file
/// with what was read from the disc. Feeding the same bytes in pieces of any size gives the
/// same result.
pub struct WordHash {
    h: u64,
    tail: [u8; 8],
    tail_len: usize,
    len: u64,
}

impl WordHash {
    pub fn new() -> Self {
        WordHash {
            h: 0x243f6a8885a308d3,
            tail: [0; 8],
            tail_len: 0,
            len: 0,
        }
    }

    fn mix(h: u64, word: u64) -> u64 {
        (h ^ word).wrapping_mul(0x9e3779b97f4a7c15).rotate_left(29)
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if self.tail_len > 0 {
            let take = (8 - self.tail_len).min(data.len());
            self.tail[self.tail_len..self.tail_len + take].copy_from_slice(&data[..take]);
            self.tail_len += take;
            data = &data[take..];
            if self.tail_len < 8 {
                return;
            }
            self.h = Self::mix(self.h, u64::from_le_bytes(self.tail));
            self.tail_len = 0;
        }
        let mut h = self.h;
        let (words, rest) = data.as_chunks::<8>();
        for &w in words {
            h = Self::mix(h, u64::from_le_bytes(w));
        }
        self.h = h;
        self.tail[..rest.len()].copy_from_slice(rest);
        self.tail_len = rest.len();
    }

    pub fn finish(&self) -> u64 {
        let mut last = [0u8; 8];
        last[..self.tail_len].copy_from_slice(&self.tail[..self.tail_len]);
        Self::mix(Self::mix(self.h, u64::from_le_bytes(last)), self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golomb_codes() {
        // 1 | 010 | 011 | 00100 | 00101
        let data = [0b1010_0110, 0b0100_0010, 0b1000_0000];
        let mut r = BitReader::new(&data);
        assert_eq!(r.ue(), 0);
        assert_eq!(r.ue(), 1);
        assert_eq!(r.ue(), 2);
        assert_eq!(r.ue(), 3);
        assert_eq!(r.ue(), 4);
        assert!(!r.overrun);
    }

    #[test]
    fn exp_golomb_value_is_capped_not_wild() {
        // 31 leading zeros then a 1 and 31 one-bits codes a value near 2^32; it must come back
        // held to the safe ceiling, never a number that would overflow a caller's arithmetic.
        let data = [0x00, 0x00, 0x00, 0x01, 0xff, 0xff, 0xff, 0xff];
        let mut r = BitReader::new(&data);
        let v = r.ue();
        assert!(v <= 0x00ff_ffff, "ue returned {v}, above the cap");
        // The capped value survives the kind of arithmetic the codec readers do.
        assert!(v.checked_add(8).is_some());
        assert!(v.checked_mul(4).is_some());
    }

    #[test]
    fn start_codes_and_escapes() {
        let data = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 9, 0, 0, 0, 1, 0x65, 0, 0, 3, 1,
        ];
        let units = split_start_codes(&data);
        assert_eq!(units.len(), 3);
        assert_eq!(units[0], &[0x67, 1, 2]);
        assert_eq!(units[1], &[0x68, 9]);
        assert_eq!(unescape_nal(units[2]), vec![0x65, 0, 0, 1]);
    }

    #[test]
    fn word_hash_does_not_depend_on_piece_sizes() {
        let data: Vec<u8> = (0..10_007u32).map(|i| (i * 31 % 251) as u8).collect();
        let mut whole = WordHash::new();
        whole.update(&data);
        for step in [1usize, 3, 7, 8, 13, 4096] {
            let mut parts = WordHash::new();
            for c in data.chunks(step) {
                parts.update(c);
            }
            assert_eq!(parts.finish(), whole.finish(), "pieces of {step}");
        }
        // One changed byte, or one byte more or less, changes the result.
        let mut other = data.clone();
        other[5000] ^= 1;
        let mut h = WordHash::new();
        h.update(&other);
        assert_ne!(h.finish(), whole.finish());
        let mut shorter = WordHash::new();
        shorter.update(&data[..data.len() - 1]);
        assert_ne!(shorter.finish(), whole.finish());
        let mut padded = WordHash::new();
        padded.update(&data);
        padded.update(&[0]);
        assert_ne!(padded.finish(), whole.finish());
    }
}
