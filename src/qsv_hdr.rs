use super::{read_id, read_size, ID_BLOCKGROUP, ID_CLUSTER, ID_SEGMENT, ID_SIMPLEBLOCK, ID_TRACKS};
use crate::optimizer::{leb, Job};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Unexpected AV1 or Matroska structure. Output discarded.",
    )
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct StaticHdr {
    display: Option<[u8; 24]>,
    pub(crate) light: Option<[u8; 4]>,
}

impl StaticHdr {
    pub(crate) fn from_values(values: &BTreeMap<&str, String>) -> Self {
        let short = |key: &str| Some(values.get(key)?.parse::<u16>().ok()?.to_be_bytes());
        let display = || {
            let mut bytes = [0; 24];
            for (pair, key) in bytes[..16].as_chunks_mut::<2>().0.iter_mut().zip([
                "red_x",
                "red_y",
                "green_x",
                "green_y",
                "blue_x",
                "blue_y",
                "white_point_x",
                "white_point_y",
            ]) {
                pair.copy_from_slice(&short(key)?);
            }
            for (part, key) in bytes[16..]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(["max_luminance", "min_luminance"])
            {
                part.copy_from_slice(&values.get(key)?.parse::<u32>().ok()?.to_be_bytes());
            }
            Some(bytes)
        };
        let light = || {
            let [high, low] = short("max_content")?;
            let [avg_high, avg_low] = short("max_average")?;
            Some([high, low, avg_high, avg_low])
        };
        Self {
            display: display(),
            light: light(),
        }
    }

    pub(crate) fn has_metadata(&self) -> bool {
        self.display.is_some() || self.light.is_some()
    }

    fn update_obus(&self, mut data: &mut [u8]) -> io::Result<bool> {
        let mut changed = false;
        while !data.is_empty() {
            let header = data[0];
            if header & 0x83 != 2 {
                return Err(invalid());
            }
            let mut cursor = data
                .get(if header & 4 == 0 { 1.. } else { 2.. })
                .ok_or_else(invalid)?;
            let size = leb(&mut cursor).ok_or_else(invalid)?;
            let offset = data.len() - cursor.len();
            let (payload, tail) = data[offset..]
                .split_at_mut_checked(size)
                .ok_or_else(invalid)?;
            data = tail;
            if header >> 3 != 5 {
                continue;
            }
            let mut remaining = &payload[..];
            let replacement: &[u8] = match (
                leb(&mut remaining).ok_or_else(invalid)?,
                &self.light,
                &self.display,
            ) {
                (1, Some(light), _) => light,
                (2, _, Some(display)) => display,
                _ => continue,
            };
            if remaining.len() != replacement.len() + 1 || remaining.last() != Some(&0x80) {
                return Err(invalid());
            }
            if remaining[..replacement.len()] != *replacement {
                let start = payload.len() - remaining.len();
                payload[start..start + replacement.len()].copy_from_slice(replacement);
                changed = true;
            }
        }
        Ok(changed)
    }

    pub(crate) fn restore(&self, path: &Path, job: &Job) -> io::Result<()> {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let length = file.metadata()?.len();
        let mut segment = false;
        let mut video = None;
        let mut section = Vec::new();
        while file.stream_position()? < length {
            job.check().map_err(io::Error::other)?;
            let id = read_id(&mut file)?.0;
            let size = read_size(&mut file)?.0;
            let start = file.stream_position()?;
            let end = start
                .checked_add(size)
                .filter(|end| *end <= length)
                .ok_or_else(invalid)?;
            if id == ID_SEGMENT && !segment && end == length {
                segment = true;
                continue;
            }
            if !segment || !matches!(id, ID_TRACKS | ID_CLUSTER) {
                file.seek(SeekFrom::Start(end))?;
                continue;
            }
            if size > 64 << 20 {
                return Err(invalid());
            }
            section.resize(size as usize, 0);
            file.read_exact(&mut section)?;
            let changed = visit(&mut section, |kind, body| match (id, kind) {
                (ID_TRACKS, 0xae) => {
                    let mut track = None;
                    let mut av1 = false;
                    visit(body, |field, bytes| {
                        if field == 0xd7 && (1..=8).contains(&bytes.len()) {
                            track = Some(
                                bytes
                                    .iter()
                                    .fold(0u64, |num, byte| num << 8 | u64::from(*byte)),
                            );
                        }
                        if field == 0x86 {
                            av1 = bytes == b"V_AV1";
                        }
                        Ok(false)
                    })?;
                    if !av1 {
                        return Ok(false);
                    }
                    video = Some(track.ok_or_else(invalid)?);
                    visit(body, |field, bytes| {
                        if field == 0x63a2 {
                            self.update_obus(bytes.get_mut(4..).ok_or_else(invalid)?)
                        } else {
                            Ok(false)
                        }
                    })
                }
                (ID_CLUSTER, ID_SIMPLEBLOCK) => self.block(body, video),
                (ID_CLUSTER, ID_BLOCKGROUP) => visit(body, |field, bytes| {
                    if field == 0xa1 {
                        self.block(bytes, video)
                    } else {
                        Ok(false)
                    }
                }),
                _ => Ok(false),
            })?;
            if changed {
                file.seek(SeekFrom::Start(start))?;
                file.write_all(&section)?;
            }
        }
        Ok(())
    }

    fn block(&self, bytes: &mut [u8], video: Option<u64>) -> io::Result<bool> {
        let (track, width) = read_size(&mut &bytes[..])?;
        if track != video.ok_or_else(invalid)? {
            return Ok(false);
        }
        let (head, payload) = bytes
            .split_at_mut_checked(width as usize + 3)
            .ok_or_else(invalid)?;
        if head[head.len() - 1] & 6 != 0 {
            return Err(invalid());
        }
        self.update_obus(payload)
    }
}

fn visit(
    data: &mut [u8],
    mut field: impl FnMut(u32, &mut [u8]) -> io::Result<bool>,
) -> io::Result<bool> {
    let mut changed = false;
    let mut tail = &mut data[..];
    let mut checksum = None;
    while !tail.is_empty() {
        let mut cursor = &tail[..];
        let (id, id_size) = read_id(&mut cursor)?;
        let (size, width) = read_size(&mut cursor)?;
        let offset = (id_size + width) as usize;
        let (body, rest) = tail[offset..]
            .split_at_mut_checked(usize::try_from(size).map_err(|_| invalid())?)
            .ok_or_else(invalid)?;
        if id == 0xbf {
            if size != 4 || checksum.is_some() {
                return Err(invalid());
            }
            checksum = Some((rest.len(), offset));
        } else {
            changed |= field(id, body)?;
        }
        tail = rest;
    }
    if let Some((remaining, width)) = checksum.filter(|_| changed) {
        let end = data.len() - remaining;
        let mut crc = flate2::Crc::new();
        crc.update(&data[..end - 4 - width]);
        crc.update(&data[end..]);
        data[end - 4..end].copy_from_slice(&crc.sum().to_le_bytes());
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svt_reserved_light_slot_preserves_explicit_zero_and_picture() {
        let hdr = StaticHdr {
            light: Some([0; 4]),
            ..Default::default()
        };
        let mut data = [0x2a, 6, 1, 0, 1, 0, 1, 0x80, 0x32, 2, 0xaa, 0xbb];
        let mut absent = data;
        assert!(!StaticHdr::default().update_obus(&mut absent).unwrap());
        assert_eq!(data, absent);
        assert!(hdr.update_obus(&mut data).unwrap());
        assert_eq!(data, [0x2a, 6, 1, 0, 0, 0, 0, 0x80, 0x32, 2, 0xaa, 0xbb]);
        assert!(!hdr.update_obus(&mut data).unwrap());
    }

    #[test]
    fn restore_static_obus_without_touching_picture_bytes() {
        let hdr = StaticHdr {
            light: Some([0; 4]),
            display: Some([7; 24]),
        };
        let mut packet = vec![
            0x32, 8, 0x2a, 6, 1, 0, 1, 0, 1, 0x80, 0x2a, 6, 1, 0, 1, 0, 1, 0x80, 0x2a, 26, 2,
        ];
        packet.extend([0; 24]);
        packet.push(0x80);
        let picture = packet[..10].to_vec();
        assert!(hdr.update_obus(&mut packet).unwrap());
        assert_eq!(&packet[..10], picture);
        assert_eq!(&packet[13..17], &[0; 4]);
        assert_eq!(&packet[21..45], &[7; 24]);
        assert!(!hdr.update_obus(&mut packet).unwrap());
        assert!(hdr.update_obus(&mut packet[..44]).is_err());
        assert!(hdr.update_obus(&mut [0x2a, 0x80]).is_err());
        assert!(hdr.block(&mut [0x81, 0, 0, 6], Some(1)).is_err());
        assert!(!hdr.block(&mut [0x82, 0, 0, 6], Some(1)).unwrap());
    }

    #[test]
    fn update_only_the_changed_parent_checksum() {
        let mut data = [0xbf, 0x84, 0, 0, 0, 0, 0x81, 0x81, 1];
        assert!(visit(&mut data, |_, bytes| {
            bytes[0] = 2;
            Ok(true)
        })
        .unwrap());
        let mut crc = flate2::Crc::new();
        crc.update(&[0x81, 0x81, 2]);
        assert_eq!(data[2..6], crc.sum().to_le_bytes());
        assert!(visit(&mut data[..8], |_, _| Ok(false)).is_err());
    }
}
