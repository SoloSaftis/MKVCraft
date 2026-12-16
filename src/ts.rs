//! Transport stream reader: takes the 188-byte packets (192 on Blu-ray, which adds a 4-byte
//! arrival time in front) apart and hands back whole stream packets (PES) per stream id (PID).
//! Format: ISO/IEC 13818-1.

use std::collections::HashMap;

/// One elementary-stream packet with its time stamps (90 kHz units).
#[derive(Clone, Debug, Default)]
pub struct Pes {
    pub pid: u16,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    /// The extended stream id, which tells the parts of a layered audio stream apart.
    pub ext_id: Option<u8>,
    pub data: Vec<u8>,
}

/// A stream announced by the file's own program table.
#[derive(Clone, Debug, PartialEq)]
pub struct PmtStream {
    pub pid: u16,
    pub stream_type: u8,
    pub dovi: Option<Vec<u8>>,
    pub lang: String,
}

#[derive(Default)]
struct PesBuf {
    buf: Vec<u8>,
    started: bool,
    /// Total size announced by the packet header (0 = until the next start).
    expected: usize,
}

#[derive(Default)]
struct SectionBuf {
    buf: Vec<u8>,
    active: bool,
}

#[derive(Default, Clone, Debug)]
pub struct DemuxStats {
    pub packets: u64,
    /// Packets missing in a stream (the 4-bit counter jumped).
    pub continuity_errors: u64,
    /// Packets the source itself marked as damaged.
    pub transport_errors: u64,
    /// Times the packet rhythm was lost and found again.
    pub sync_losses: u64,
    /// Packets that are still scrambled.
    pub scrambled: u64,
}

pub struct Demux {
    packet_size: usize,
    sync_at: usize,
    carry: Vec<u8>,
    /// `None` collects every stream; otherwise only these PIDs.
    wanted: Option<Vec<u16>>,
    pes: HashMap<u16, PesBuf>,
    /// Last counter value per stream id; 0xff = none seen yet.
    last_cc: Vec<u8>,
    sections: HashMap<u16, SectionBuf>,
    pmt_pids: Vec<u16>,
    pub streams: Vec<PmtStream>,
    pub stats: DemuxStats,
}

pub const TS: usize = 188;

/// Works out the packet layout from the start of a file: `(packet size, offset of the sync byte)`.
pub fn detect_layout(data: &[u8]) -> Option<(usize, usize)> {
    for &(size, at) in &[(192usize, 4usize), (188, 0), (204, 0)] {
        let mut ok = 0;
        for k in 0..6 {
            match data.get(at + k * size) {
                Some(0x47) => ok += 1,
                Some(_) => {
                    ok = 0;
                    break;
                }
                None => break,
            }
        }
        if ok >= 3 {
            return Some((size, at));
        }
    }
    None
}

impl Demux {
    pub fn new(wanted: Option<Vec<u16>>) -> Self {
        Self {
            packet_size: 0,
            sync_at: 0,
            carry: Vec::new(),
            wanted,
            pes: HashMap::new(),
            last_cc: vec![0xff; 8192],
            sections: HashMap::new(),
            pmt_pids: Vec::new(),
            streams: Vec::new(),
            stats: DemuxStats::default(),
        }
    }

    /// Feeds the next piece of the file. Complete stream packets are appended to `out`.
    pub fn feed(&mut self, data: &[u8], out: &mut Vec<Pes>) {
        let joined;
        let mut data = data;
        if !self.carry.is_empty() {
            let mut v = std::mem::take(&mut self.carry);
            v.extend_from_slice(data);
            joined = v;
            data = &joined;
        }
        let mut pos = 0;
        if self.packet_size == 0 {
            // Find the layout; it may not start at the very first byte.
            let mut found = None;
            let limit = data.len().min(64 * 1024);
            for start in 0..limit {
                if let Some((size, at)) = detect_layout(&data[start..]) {
                    found = Some((start, size, at));
                    break;
                }
            }
            match found {
                Some((start, size, at)) => {
                    self.packet_size = size;
                    self.sync_at = at;
                    pos = start;
                }
                None => {
                    if data.len() < 2 * 1024 * 1024 {
                        self.carry = data.to_vec();
                    }
                    // Otherwise this is not a transport stream; drop the data.
                    return;
                }
            }
        }
        let size = self.packet_size;
        let at = self.sync_at;
        while pos + size <= data.len() {
            if data[pos + at] != 0x47 {
                // Lost the rhythm: look for the next place where three packets line up.
                self.stats.sync_losses += 1;
                let mut p = pos + 1;
                let mut found = false;
                while p + at + 2 * size < data.len() {
                    if data[p + at] == 0x47
                        && data[p + at + size] == 0x47
                        && data[p + at + 2 * size] == 0x47
                    {
                        found = true;
                        break;
                    }
                    p += 1;
                }
                if !found {
                    // Keep the tail for the next call.
                    pos = p.min(data.len());
                    break;
                }
                pos = p;
                continue;
            }
            let pkt = &data[pos + at..pos + at + TS];
            pos += size;
            self.packet(pkt, out);
        }
        if pos < data.len() {
            self.carry = data[pos..].to_vec();
        }
    }

    /// Hands out the packets still being collected (call at the end of a file).
    pub fn flush(&mut self, out: &mut Vec<Pes>) {
        self.carry.clear();
        let mut pids: Vec<u16> = self.pes.keys().copied().collect();
        pids.sort_unstable();
        for pid in pids {
            self.emit(pid, out);
        }
    }

    fn packet(&mut self, pkt: &[u8], out: &mut Vec<Pes>) {
        self.stats.packets += 1;
        let pid = (((pkt[1] & 0x1f) as u16) << 8) | pkt[2] as u16;
        if pid == 0x1fff {
            return;
        }
        if pkt[1] & 0x80 != 0 {
            self.stats.transport_errors += 1;
            return;
        }
        let pusi = pkt[1] & 0x40 != 0;
        let scrambling = pkt[3] >> 6;
        let adaptation = (pkt[3] >> 4) & 3;
        let cc = pkt[3] & 0x0f;
        let mut off = 4;
        let mut discontinuity = false;
        if adaptation & 2 != 0 {
            let len = pkt[4] as usize;
            if len > 0 {
                discontinuity = pkt[5] & 0x80 != 0;
            }
            off = 5 + len;
        }
        let has_payload = adaptation & 1 != 0 && off < TS;
        let is_psi = pid == 0 || self.pmt_pids.contains(&pid);
        let is_wanted = match &self.wanted {
            Some(w) => w.contains(&pid),
            None => !is_psi && pid >= 0x20,
        };
        if !is_psi && !is_wanted {
            return;
        }
        if has_payload {
            // The counter goes up by one for each packet that carries data.
            let last = self.last_cc[pid as usize];
            if last != 0xff && !discontinuity && cc != ((last + 1) & 0x0f) {
                if cc == last {
                    return; // a repeated packet: allowed, and ignored
                }
                self.stats.continuity_errors += 1;
            }
            self.last_cc[pid as usize] = cc;
        }
        if !has_payload {
            return;
        }
        let payload = &pkt[off..];
        if is_psi {
            self.psi(pid, pusi, payload);
            return;
        }
        if scrambling != 0 {
            self.stats.scrambled += 1;
            return;
        }
        if pusi {
            self.emit(pid, out);
            let e = self.pes.entry(pid).or_default();
            e.started = true;
            e.buf.clear();
            e.expected = 0;
            e.buf.extend_from_slice(payload);
        } else {
            let e = self.pes.entry(pid).or_default();
            if !e.started {
                return;
            }
            e.buf.extend_from_slice(payload);
        }
        let e = self.pes.get_mut(&pid).unwrap();
        if e.expected == 0 && e.buf.len() >= 6 {
            let len = ((e.buf[4] as usize) << 8) | e.buf[5] as usize;
            if len > 0 {
                e.expected = len + 6;
            }
        }
        // Video frames carry a length of 0 and end only at the next start, so the buffer grows
        // until then. A corrupt stream that never sends another start would grow it without end;
        // past a generous ceiling the half-gathered unit is dropped so memory cannot run away.
        const MAX_PES: usize = 64 * 1024 * 1024;
        if e.buf.len() > MAX_PES {
            e.started = false;
            e.buf = Vec::new();
            e.expected = 0;
            return;
        }
        if e.expected > 0 && e.buf.len() >= e.expected {
            self.emit(pid, out);
        }
    }

    fn emit(&mut self, pid: u16, out: &mut Vec<Pes>) {
        let Some(e) = self.pes.get_mut(&pid) else {
            return;
        };
        if !e.started {
            return;
        }
        e.started = false;
        let mut buf = std::mem::take(&mut e.buf);
        if e.expected > 0 && buf.len() > e.expected {
            buf.truncate(e.expected);
        }
        e.expected = 0;
        if let Some(p) = parse_pes(pid, &buf) {
            out.push(p);
        }
    }

    fn psi(&mut self, pid: u16, pusi: bool, payload: &[u8]) {
        let s = self.sections.entry(pid).or_default();
        if pusi {
            let Some(&pointer) = payload.first() else {
                return;
            };
            let start = 1 + pointer as usize;
            if start > payload.len() {
                return;
            }
            s.buf.clear();
            s.buf.extend_from_slice(&payload[start..]);
            s.active = true;
        } else if s.active {
            if s.buf.len() > 8192 {
                s.active = false;
                return;
            }
            s.buf.extend_from_slice(payload);
        } else {
            return;
        }
        if s.buf.len() < 3 {
            return;
        }
        let len = 3 + ((((s.buf[1] & 0x0f) as usize) << 8) | s.buf[2] as usize);
        if s.buf.len() < len {
            return;
        }
        let section = s.buf[..len].to_vec();
        s.active = false;
        if pid == 0 {
            self.pat(&section);
        } else {
            self.pmt(&section);
        }
    }

    fn pat(&mut self, s: &[u8]) {
        if s.len() < 12 || s[0] != 0 {
            return;
        }
        let mut i = 8;
        while i + 4 <= s.len() - 4 {
            let program = ((s[i] as u16) << 8) | s[i + 1] as u16;
            let pid = (((s[i + 2] & 0x1f) as u16) << 8) | s[i + 3] as u16;
            if program != 0 && !self.pmt_pids.contains(&pid) {
                self.pmt_pids.push(pid);
            }
            i += 4;
        }
    }

    fn pmt(&mut self, s: &[u8]) {
        if s.len() < 16 || s[0] != 2 {
            return;
        }
        let info_len = (((s[10] & 0x0f) as usize) << 8) | s[11] as usize;
        let mut i = 12 + info_len;
        let end = s.len() - 4;
        while i + 5 <= end {
            let stream_type = s[i];
            let pid = (((s[i + 1] & 0x1f) as u16) << 8) | s[i + 2] as u16;
            let es_len = (((s[i + 3] & 0x0f) as usize) << 8) | s[i + 4] as usize;
            let mut lang = String::new();
            let mut private_type = None;
            let mut dovi = None;
            let mut d = i + 5;
            let d_end = (d + es_len).min(end);
            while d + 2 <= d_end {
                let tag = s[d];
                let len = s[d + 1] as usize;
                if d + 2 + len > d_end {
                    break;
                }
                let body = &s[d + 2..d + 2 + len];
                match tag {
                    0x0a if len >= 3 => {
                        lang = String::from_utf8_lossy(&body[..3]).to_ascii_lowercase();
                    }
                    0xb0 => dovi = Some(body.to_vec()),
                    0x6a => private_type = Some(0x81), // AC-3
                    0x7a => private_type = Some(0x84), // E-AC-3
                    0x7b => private_type = Some(0x82), // DTS
                    _ => {}
                }
                d += 2 + len;
            }
            let stream_type = if stream_type == 0x06 {
                private_type.unwrap_or(0x06)
            } else {
                stream_type
            };
            if !self.streams.iter().any(|x| x.pid == pid) {
                self.streams.push(PmtStream {
                    pid,
                    stream_type,
                    dovi,
                    lang,
                });
            }
            i += 5 + es_len;
        }
    }
}

fn read_ts(b: &[u8]) -> Option<i64> {
    if b.len() < 5 {
        return None;
    }
    Some(
        (((b[0] as i64) >> 1) & 7) << 30
            | (b[1] as i64) << 22
            | ((b[2] as i64) >> 1) << 15
            | (b[3] as i64) << 7
            | (b[4] as i64) >> 1,
    )
}

fn parse_pes(pid: u16, buf: &[u8]) -> Option<Pes> {
    if buf.len() < 9 || buf[0] != 0 || buf[1] != 0 || buf[2] != 1 {
        return None;
    }
    let stream_id = buf[3];
    // Padding and the header-less private streams carry nothing we save.
    if matches!(
        stream_id,
        0xbc | 0xbe | 0xbf | 0xf0 | 0xf1 | 0xf2 | 0xf8 | 0xff
    ) {
        return None;
    }
    if buf[6] & 0xc0 != 0x80 {
        return None;
    }
    let flags = buf[7];
    let header_len = buf[8] as usize;
    let payload_at = 9 + header_len;
    if payload_at > buf.len() {
        return None;
    }
    let header = &buf[9..payload_at];
    let mut p = 0;
    let mut pts = None;
    let mut dts = None;
    if flags & 0x80 != 0 {
        pts = read_ts(header.get(p..)?);
        p += 5;
        if flags & 0x40 != 0 {
            dts = read_ts(header.get(p..)?);
            p += 5;
        }
    }
    if flags & 0x20 != 0 {
        p += 6;
    }
    if flags & 0x10 != 0 {
        p += 3;
    }
    if flags & 0x08 != 0 {
        p += 1;
    }
    if flags & 0x04 != 0 {
        p += 1;
    }
    if flags & 0x02 != 0 {
        p += 2;
    }
    let mut ext_id = None;
    if flags & 0x01 != 0 {
        if let Some(&e) = header.get(p) {
            p += 1;
            if e & 0x80 != 0 {
                p += 16;
            }
            if e & 0x40 != 0 {
                p += 1 + header.get(p).copied().unwrap_or(0) as usize;
            }
            if e & 0x20 != 0 {
                p += 2;
            }
            if e & 0x10 != 0 {
                p += 2;
            }
            if e & 0x01 != 0 {
                if let (Some(_len), Some(&x)) = (header.get(p), header.get(p + 1)) {
                    if x & 0x80 == 0 {
                        ext_id = Some(x & 0x7f);
                    }
                }
            }
        }
    }
    Some(Pes {
        pid,
        pts,
        dts,
        ext_id,
        data: buf[payload_at..].to_vec(),
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Wraps one stream packet into transport packets (192-byte layout), for tests.
    pub fn packetize(
        pid: u16,
        pts: i64,
        stream_id: u8,
        payload: &[u8],
        cc: &mut u8,
        m2ts: bool,
    ) -> Vec<u8> {
        let mut pes = vec![0, 0, 1, stream_id];
        let total = payload.len() + 8;
        let len = if stream_id & 0xf0 == 0xe0 || total > 0xffff {
            0
        } else {
            total
        };
        pes.extend_from_slice(&(len as u16).to_be_bytes());
        pes.extend_from_slice(&[0x80, 0x80, 5]);
        pes.push(0x21 | (((pts >> 30) & 7) << 1) as u8);
        pes.push((pts >> 22) as u8);
        pes.push(1 | ((pts >> 15) << 1) as u8);
        pes.push((pts >> 7) as u8);
        pes.push(1 | (pts << 1) as u8);
        pes.extend_from_slice(payload);
        let mut out = Vec::new();
        let mut first = true;
        let mut rest = &pes[..];
        while !rest.is_empty() {
            if m2ts {
                out.extend_from_slice(&[0, 0, 0, 0]);
            }
            let take = rest.len().min(184);
            let stuffing = 184 - take;
            out.push(0x47);
            out.push(if first { 0x40 } else { 0 } | (pid >> 8) as u8);
            out.push(pid as u8);
            if stuffing > 0 {
                out.push(0x30 | *cc);
                out.push((stuffing - 1) as u8);
                if stuffing > 1 {
                    out.push(0);
                    out.extend(std::iter::repeat_n(0xff, stuffing - 2));
                }
            } else {
                out.push(0x10 | *cc);
            }
            out.extend_from_slice(&rest[..take]);
            *cc = (*cc + 1) & 0x0f;
            rest = &rest[take..];
            first = false;
        }
        out
    }

    #[test]
    fn transport_table_retains_dolby_vision_dependency() {
        let mut d = Demux::new(Some(vec![]));
        let mut section = vec![
            2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x24, 0xf0, 0x15, 0xf0, 9, 0xb0, 7,
        ];
        let descriptor = [1, 0, 14, 0x36, 0x80, 0x8f, 0x60];
        section.extend(descriptor);
        section.extend([0; 4]);
        d.pmt(&section);
        assert_eq!(d.streams[0].pid, 0x1015);
        assert_eq!(d.streams[0].dovi.as_deref(), Some(&descriptor[..]));
    }
    #[test]
    fn round_trip_with_odd_chunks() {
        let mut cc = 0;
        let a: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let b: Vec<u8> = (0..300u32).map(|i| (i % 7) as u8).collect();
        let mut file = packetize(0x1100, 90000, 0xbd, &a, &mut cc, true);
        file.extend(packetize(0x1100, 93003, 0xbd, &b, &mut cc, true));
        let mut d = Demux::new(Some(vec![0x1100]));
        let mut out = Vec::new();
        for chunk in file.chunks(77) {
            d.feed(chunk, &mut out);
        }
        d.flush(&mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].data, a);
        assert_eq!(out[0].pts, Some(90000));
        assert_eq!(out[1].data, b);
        assert_eq!(out[1].pts, Some(93003));
        assert_eq!(d.stats.continuity_errors, 0);
    }

    #[test]
    fn missing_packet_is_counted() {
        let mut cc = 0;
        let a: Vec<u8> = vec![5; 2000];
        let mut file = packetize(0x1011, 1, 0xe0, &a, &mut cc, true);
        file.drain(192..384);
        file.extend(packetize(0x1011, 2, 0xe0, &a, &mut cc, true));
        let mut d = Demux::new(Some(vec![0x1011]));
        let mut out = Vec::new();
        d.feed(&file, &mut out);
        d.flush(&mut out);
        assert_eq!(d.stats.continuity_errors, 1);
    }

    #[test]
    fn large_time_stamp() {
        let mut cc = 0;
        let pts = (1i64 << 33) - 5;
        let file = packetize(0x1200, pts, 0xbd, &[1, 2, 3], &mut cc, false);
        let mut d = Demux::new(None);
        let mut out = Vec::new();
        // The 188-byte layout needs three packets to be recognised.
        let mut three = file.clone();
        three.extend(packetize(0x1200, pts, 0xbd, &[4], &mut cc, false));
        three.extend(packetize(0x1200, pts, 0xbd, &[5], &mut cc, false));
        d.feed(&three, &mut out);
        d.flush(&mut out);
        assert_eq!(out[0].pts, Some(pts));
        assert_eq!(out.len(), 3);
    }
}
