//! UHD Blu-ray dual-stream HEVC. Preserve both bitstreams and the original
//! per-picture RPU. Never synthesize metadata or silently downgrade to HDR10.
use super::*;
use crate::bits::split_start_codes;
use std::collections::VecDeque;

pub const EL: u16 = 0x1015;
pub const BASE: u16 = 0x1011;
const ERROR: &str =
    "Dolby Vision could not be preserved. No MKV was saved. Keep the full disc backup.";
#[derive(Clone, Debug)]
pub struct Config {
    pub hvce: Vec<u8>,
    pub dvcc: [u8; 24],
}

pub fn probe(fs: &dyn DiscFs, path: &str, track: &Track) -> Result<Option<Config>, String> {
    let sample = fs
        .read_all(path, 16 << 20)
        .map_err(|e| format!("Cannot check UHD layers: {e}"))?;
    let mut demux = Demux::new(Some(vec![EL]));
    let mut packets = vec![];
    demux.feed(&sample, &mut packets);
    demux.flush(&mut packets);
    let mut descriptor = None;
    for stream in &demux.streams {
        if let Some(d) = &stream.dovi {
            if stream.pid != EL
                || d.len() < 6
                || d[0] != 1
                || d[2] >> 1 != 7
                || d[3] & 7 != 6
                || u16::from_be_bytes([d[4], d[5]]) >> 3 != track.pid
            {
                return Err(format!(
                    "Unsupported Dolby Vision stream descriptor. {ERROR}"
                ));
            }
            descriptor = Some(d);
        }
    }
    if packets.is_empty() && !demux.streams.iter().any(|s| s.pid == EL) {
        return Ok(None);
    }
    if track.pid != BASE {
        return Err(ERROR.into());
    }
    let mut framer = crate::codecs::HevcFramer::default();
    let mut frames = vec![];
    let mut rpu = false;
    for p in &packets {
        rpu |= split_start_codes(&p.data)
            .iter()
            .any(|n| n.starts_with(&[0x7c, 1, 0x19]));
        framer.push(p, &mut frames);
        if rpu && framer.init().is_some() {
            break;
        }
    }
    let init = framer
        .init()
        .filter(|_| rpu)
        .ok_or_else(|| format!("Missing enhancement headers or RPU. {ERROR}"))?;
    let mut dvcc = [0; 24];
    if let Some(d) = descriptor {
        dvcc[..4].copy_from_slice(&d[..4]);
        dvcc[3] |= 1; // Both layers now share the Matroska video track.
        dvcc[4] = d.get(6).copied().unwrap_or(0x60) & 0xfc;
    } else {
        // Legacy UHD streams without a descriptor. Restrict inference to the
        // standard two-PID layout with actual EL slices and RPU data.
        let level = match track.rate {
            1 | 2 => 6,
            3 | 4 => 7,
            6 | 7 => 9,
            _ => return Err(format!("Unknown UHD frame rate. {ERROR}")),
        };
        dvcc[..5].copy_from_slice(&[1, 0, 14, (level << 3) | 7, 0x60]);
    }
    Ok(Some(Config {
        hvce: init.private,
        dvcc,
    }))
}

fn units(
    mut data: &[u8],
    mut visit: impl FnMut(u8, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    while !data.is_empty() {
        if data.len() < 6 {
            return Err(ERROR.into());
        }
        let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        let (nal, rest) = data[4..].split_at_checked(size).ok_or(ERROR)?;
        if nal.len() < 2 || nal[0] & 128 != 0 || nal[1] & 7 == 0 {
            return Err(ERROR.into());
        }
        visit(nal[0] >> 1, nal)?;
        data = rest;
    }
    Ok(())
}

pub fn check_base(frame: &Frame) -> Result<(), String> {
    units(&frame.data, |ty, _| {
        if ty >= 62 {
            Err(format!("Unexpected in-band Dolby Vision. {ERROR}"))
        } else {
            Ok(())
        }
    })
}

// The CRC-32/MPEG-2 covers the unescaped RPU body and checksum, excluding
// the NAL header, RPU prefix byte and final byte-alignment marker.
fn checksum(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for b in bytes {
        crc ^= (*b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x80000000 != 0 {
                (crc << 1) ^ 0x04c11db7
            } else {
                crc << 1
            };
        }
    }
    crc
}
fn valid_rpu(nal: &[u8]) -> bool {
    if !(10..=65536).contains(&nal.len()) || !nal.starts_with(&[0x7c, 1, 0x19]) {
        return false;
    }
    let bytes = crate::bits::unescape_nal(&nal[3..]);
    bytes
        .strip_suffix(&[0x80])
        .is_some_and(|b| b.len() >= 6 && checksum(b) == 0)
}

fn combine(mut base: Frame, el: Frame) -> Result<Frame, String> {
    if base.pts != el.pts || base.key != el.key {
        return Err(format!("Layer timestamps or keyframes differ. {ERROR}"));
    }
    check_base(&base)?;
    let mut base_pictures = 0;
    units(&base.data, |ty, nal| {
        if ty < 32 && nal.get(2).is_some_and(|v| v & 0x80 != 0) {
            base_pictures += 1;
        }
        Ok(())
    })?;
    if base_pictures != 1 {
        return Err(format!("Expected one base picture per timestamp. {ERROR}"));
    }
    let mut rpu = None;
    let mut picture = false;
    units(&el.data, |ty, nal| {
        match ty {
            62 => {
                if !valid_rpu(nal) || rpu.is_some() {
                    return Err(format!("Duplicate or corrupt Dolby Vision RPU. {ERROR}"));
                }
                rpu = Some(nal.to_vec());
            }
            63 => return Err(ERROR.into()),
            _ => {
                if ty < 32
                    && nal.get(2).is_some_and(|v| v & 0x80 != 0)
                    && std::mem::replace(&mut picture, true)
                {
                    return Err(ERROR.into());
                }
                base.data
                    .extend_from_slice(&((nal.len() + 2) as u32).to_be_bytes());
                base.data.extend_from_slice(&[0x7e, 1]);
                base.data.extend_from_slice(nal);
            }
        }
        Ok(())
    })?;
    let rpu = rpu
        .filter(|_| picture)
        .ok_or_else(|| format!("Missing enhancement picture or RPU. {ERROR}"))?;
    base.data
        .extend_from_slice(&(rpu.len() as u32).to_be_bytes());
    base.data.extend_from_slice(&rpu);
    Ok(base)
}

#[derive(Default)]
pub struct Pairer {
    base: VecDeque<Frame>,
    enhancement: VecDeque<Frame>,
    bytes: usize,
}
impl Pairer {
    // PTS need not increase in decode order. Both HEVC streams must keep
    // their decode order, so never sort the pictures or guess a missing PTS.
    pub fn push(&mut self, enhancement: bool, frame: Frame) -> Result<Option<Frame>, String> {
        self.bytes += frame.data.len();
        if self.bytes > 128 << 20 || self.base.len() + self.enhancement.len() > 256 {
            return Err(format!("Layer alignment exceeded its limit. {ERROR}"));
        }
        if enhancement {
            self.enhancement.push_back(frame)
        } else {
            self.base.push_back(frame)
        }
        if self.base.is_empty() || self.enhancement.is_empty() {
            return Ok(None);
        }
        let base = self.base.pop_front().unwrap();
        let el = self.enhancement.pop_front().unwrap();
        self.bytes -= base.data.len() + el.data.len();
        combine(base, el).map(Some)
    }
    pub fn finish(&self, base: i64, length: Option<i64>) -> Result<(), String> {
        if self.base.iter().chain(&self.enhancement).any(|f| {
            let rel = stamp_diff(f.pts, base);
            rel >= 0 && length.is_none_or(|l| rel < l)
        }) {
            return Err(format!("Missing matching video layer. {ERROR}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn unit(data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend(data);
        out
    }
    fn frame(pts: i64, el: bool) -> Frame {
        let mut data = unit(&[2, 1, 0x80, if el { 2 } else { 1 }]);
        if el {
            let mut rpu = vec![0x7c, 1, 0x19, 0x08, 0x09, 0x0a];
            rpu.extend(checksum(&rpu[3..]).to_be_bytes());
            rpu.push(0x80);
            data.extend(unit(&rpu));
        }
        Frame {
            pts,
            dts: pts,
            key: false,
            duration: 0,
            data,
        }
    }
    #[test]
    fn paired_layers_keep_decode_order_and_metadata() {
        assert_eq!(checksum(b"123456789"), 0x0376e6e7);
        let mut q = Pairer::default();
        for pts in [1, 3, 2] {
            assert!(q.push(true, frame(pts, true)).unwrap().is_none());
        }
        for pts in [1, 3, 2] {
            let base = frame(pts, false);
            let merged = q.push(false, base.clone()).unwrap().unwrap();
            assert_eq!(merged.pts, pts);
            let mut expected = base.data;
            expected.extend(unit(&[0x7e, 1, 2, 1, 0x80, 2]));
            expected.extend(&frame(pts, true).data[8..]);
            assert_eq!(merged.data, expected);
        }
        q.finish(0, None).unwrap();
    }
    #[test]
    fn refuse_partial_or_damaged_dolby_vision() {
        let base = frame(1, false);
        assert!(combine(base.clone(), frame(2, true)).is_err());
        assert!(combine(base.clone(), base.clone()).is_err());
        let mut el = frame(1, true);
        let n = el.data.len();
        el.data[n - 3] ^= 1;
        assert!(combine(base.clone(), el).is_err());
        let mut dup = frame(1, true);
        dup.data.extend_from_within(8..);
        assert!(combine(base.clone(), dup).is_err());
        let mut queue = Pairer::default();
        queue.push(false, base).unwrap();
        assert!(queue.finish(0, None).is_err());
        assert!(queue.finish(0, Some(1)).is_ok());
        assert!(check_base(&frame(1, true)).is_err());
    }
}
