//! Turns the packets of each stream into frames ready for an MKV file, and reads the facts
//! (picture size, channels, sample rate) the file header needs. Written from the public
//! format documents: H.264 (ITU-T H.264), HEVC (H.265), MPEG-2 video (H.262), VC-1 (SMPTE 421M),
//! AC-3/E-AC-3 (ETSI TS 102 366), DTS (ETSI TS 102 114), Dolby TrueHD/MLP, Blu-ray LPCM and
//! Blu-ray picture subtitles (PGS).

use crate::bits::{find_start_code, split_start_codes, unescape_nal, BitReader};
use crate::ts::Pes;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Mpeg1Video,
    Mpeg2Video,
    H264,
    Mvc,
    Hevc,
    Vc1,
    MpegAudio,
    Lpcm,
    Ac3,
    Dts,
    TrueHd,
    Eac3,
    DtsHdHr,
    DtsHdMa,
    Eac3Secondary,
    DtsExpress,
    Pgs,
    Ig,
    TextSub,
    Other(u8),
}

impl Codec {
    /// The stream type numbers used by Blu-ray playlists and program tables.
    pub fn from_stream_type(t: u8) -> Codec {
        match t {
            0x01 => Codec::Mpeg1Video,
            0x02 => Codec::Mpeg2Video,
            0x1b => Codec::H264,
            0x20 => Codec::Mvc,
            0x24 => Codec::Hevc,
            0xea => Codec::Vc1,
            0x03 | 0x04 => Codec::MpegAudio,
            0x80 => Codec::Lpcm,
            0x81 => Codec::Ac3,
            0x82 => Codec::Dts,
            0x83 => Codec::TrueHd,
            0x84 => Codec::Eac3,
            0x85 => Codec::DtsHdHr,
            0x86 => Codec::DtsHdMa,
            0xa1 => Codec::Eac3Secondary,
            0xa2 => Codec::DtsExpress,
            0x90 => Codec::Pgs,
            0x91 => Codec::Ig,
            0x92 => Codec::TextSub,
            other => Codec::Other(other),
        }
    }

    pub fn kind(self) -> Option<Kind> {
        Some(match self {
            Codec::Mpeg1Video
            | Codec::Mpeg2Video
            | Codec::H264
            | Codec::Mvc
            | Codec::Hevc
            | Codec::Vc1 => Kind::Video,
            Codec::MpegAudio
            | Codec::Lpcm
            | Codec::Ac3
            | Codec::Dts
            | Codec::TrueHd
            | Codec::Eac3
            | Codec::DtsHdHr
            | Codec::DtsHdMa
            | Codec::Eac3Secondary
            | Codec::DtsExpress => Kind::Audio,
            Codec::Pgs | Codec::TextSub => Kind::Subtitle,
            Codec::Ig | Codec::Other(_) => return None,
        })
    }

    pub fn short_name(self) -> &'static str {
        match self {
            Codec::Mpeg1Video => "MPEG-1",
            Codec::Mpeg2Video => "MPEG-2",
            Codec::H264 => "H.264",
            Codec::Mvc => "H.264 MVC (3D)",
            Codec::Hevc => "HEVC",
            Codec::Vc1 => "VC-1",
            Codec::MpegAudio => "MPEG audio",
            Codec::Lpcm => "PCM",
            Codec::Ac3 => "Dolby Digital",
            Codec::Dts => "DTS",
            Codec::TrueHd => "Dolby TrueHD",
            Codec::Eac3 | Codec::Eac3Secondary => "Dolby Digital Plus",
            Codec::DtsHdHr => "DTS-HD High Resolution",
            Codec::DtsHdMa => "DTS-HD Master Audio",
            Codec::DtsExpress => "DTS Express",
            Codec::Pgs => "Picture subtitles (PGS)",
            Codec::Ig => "Menu graphics",
            Codec::TextSub => "Text subtitles",
            Codec::Other(_) => "Unknown",
        }
    }

    /// Whether this version can write the stream into an MKV file.
    pub fn can_save(self) -> bool {
        matches!(
            self,
            Codec::Mpeg1Video
                | Codec::Mpeg2Video
                | Codec::H264
                | Codec::Hevc
                | Codec::Vc1
                | Codec::Lpcm
                | Codec::Ac3
                | Codec::Dts
                | Codec::TrueHd
                | Codec::Eac3
                | Codec::DtsHdHr
                | Codec::DtsHdMa
                | Codec::Eac3Secondary
                | Codec::DtsExpress
                | Codec::Pgs
        )
    }

    /// Audio that keeps every bit of the studio master.
    pub fn is_lossless(self) -> bool {
        matches!(self, Codec::Lpcm | Codec::TrueHd | Codec::DtsHdMa)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub display_width: u32,
    pub display_height: u32,
    /// Frames per second as a fraction; 0/0 when the stream does not say.
    pub fps_num: u32,
    pub fps_den: u32,
    pub interlaced: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioInfo {
    pub channels: u32,
    pub sample_rate: u32,
    pub bits: u32,
}

/// What the MKV track header needs to know about a stream.
#[derive(Clone, Debug, Default)]
pub struct TrackInit {
    pub codec_id: &'static str,
    pub private: Vec<u8>,
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
}

/// One block for the MKV file. Times are in 90 kHz units of the source.
#[derive(Clone, Debug)]
pub struct Frame {
    pub pts: i64,
    /// Decode time when the source gives one (video), else the same as `pts`.
    pub dts: i64,
    /// Length in 90 kHz units; 0 when unknown.
    pub duration: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

pub trait Framer: Send {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>);
    /// Hands out what is still held back (end of a file or of a playlist part).
    fn flush(&mut self, out: &mut Vec<Frame>);
    fn init(&self) -> Option<TrackInit>;
    /// Bytes that could not be understood and were skipped.
    fn skipped_bytes(&self) -> u64 {
        0
    }
}

pub fn make_framer(codec: Codec) -> Option<Box<dyn Framer>> {
    Some(match codec {
        Codec::H264 => Box::new(H264Framer::default()),
        Codec::Hevc => Box::new(HevcFramer::default()),
        Codec::Mpeg1Video | Codec::Mpeg2Video => {
            Box::new(Mpeg2Framer::new(codec == Codec::Mpeg1Video))
        }
        Codec::Vc1 => Box::new(Vc1Framer::default()),
        Codec::Ac3 => Box::new(Ac3Framer::new(false)),
        Codec::Eac3 | Codec::Eac3Secondary => Box::new(Ac3Framer::new(true)),
        Codec::Dts | Codec::DtsHdHr | Codec::DtsHdMa | Codec::DtsExpress => {
            Box::new(DtsFramer::default())
        }
        Codec::TrueHd => Box::new(TrueHdFramer::default()),
        Codec::Lpcm => Box::new(LpcmFramer::default()),
        Codec::Pgs => Box::new(PgsFramer::default()),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// Shared helpers

/// Collects stream bytes and remembers which time stamp belongs to which byte position, so
/// frames cut out of the buffer get the right time: a packet's time stamp belongs to the first
/// frame that starts inside that packet.
#[derive(Default)]
struct Carver {
    buf: Vec<u8>,
    /// Bytes at the front of `buf` that are already used up; they are removed in batches.
    start: usize,
    /// Position in the whole stream of the first live byte.
    base: u64,
    marks: VecDeque<(u64, i64)>,
    /// Predicted time of the next frame, in 90 kHz units (fractions kept).
    next: Option<f64>,
    skipped: u64,
}

impl Carver {
    /// The bytes not yet used.
    fn live(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    fn push(&mut self, pes: &Pes) {
        if self.start > 0 && (self.start == self.buf.len() || self.start >= 64 * 1024) {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        if let Some(pts) = pes.pts {
            self.marks
                .push_back((self.base + (self.buf.len() - self.start) as u64, pts));
        }
        self.buf.extend_from_slice(&pes.data);
    }

    /// The time of a frame starting `at` bytes into the live data, lasting `duration`
    /// (90 kHz units).
    fn time_for(&mut self, at: usize, duration: f64) -> Option<i64> {
        let abs = self.base + at as u64;
        let mut stamp = None;
        while let Some(&(pos, pts)) = self.marks.front() {
            if pos <= abs {
                stamp = Some(pts);
                self.marks.pop_front();
            } else {
                break;
            }
        }
        let t = match stamp {
            Some(pts) => pts as f64,
            None => self.next?,
        };
        self.next = Some(t + duration);
        Some(t.round() as i64)
    }

    fn consume(&mut self, n: usize) {
        let n = n.min(self.buf.len() - self.start);
        self.start += n;
        self.base += n as u64;
    }

    fn skip(&mut self, n: usize) {
        self.skipped += n as u64;
        self.consume(n);
    }

    fn clear(&mut self) {
        self.base += (self.buf.len() - self.start) as u64;
        self.buf.clear();
        self.start = 0;
        self.marks.clear();
        self.next = None;
    }
}

/// Holds one video frame back until the next one starts, so a packet without its own time
/// stamp (the second field of a picture) can be joined to the frame before it.
struct Pending {
    frame: Option<Frame>,
    /// Latest display time seen, and the shortest step between two times (one frame).
    max_pts: i64,
    last_pts: Option<i64>,
    step: i64,
}

impl Default for Pending {
    fn default() -> Self {
        Self {
            frame: None,
            max_pts: i64::MIN,
            last_pts: None,
            step: 0,
        }
    }
}

impl Pending {
    /// `new_picture` says the packet starts a picture of its own. A packet without a time
    /// stamp that does not (the second field of a picture, or the rest of a picture) is joined
    /// to the frame before it; one that does gets the time after the latest picture seen.
    fn add(
        &mut self,
        pes: &Pes,
        data: Vec<u8>,
        key: bool,
        new_picture: bool,
        out: &mut Vec<Frame>,
    ) {
        let pts = match pes.pts {
            Some(p) => {
                if let Some(last) = self.last_pts {
                    let d = (p - last).abs();
                    if d > 0 && (self.step == 0 || d < self.step) {
                        self.step = d;
                    }
                }
                self.last_pts = Some(p);
                Some(p)
            }
            None if new_picture && self.max_pts != i64::MIN => {
                Some(self.max_pts + if self.step > 0 { self.step } else { 3754 })
            }
            None => None,
        };
        match (pts, self.frame.as_mut()) {
            (None, Some(f)) => {
                f.data.extend_from_slice(&data);
                f.key |= key;
            }
            (None, None) => {}
            (Some(pts), _) => {
                if let Some(f) = self.frame.take() {
                    out.push(f);
                }
                self.max_pts = self.max_pts.max(pts);
                let dts = if pes.pts.is_some() {
                    pes.dts.unwrap_or(pts)
                } else {
                    pts
                };
                self.frame = Some(Frame {
                    pts,
                    dts,
                    duration: 0,
                    key,
                    data,
                });
            }
        }
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        if let Some(f) = self.frame.take() {
            out.push(f);
        }
    }
}

/// The time stamps of a packet for its first picture; none for the pictures after it.
fn stamp_of(pes: &Pes, later: bool) -> Pes {
    Pes {
        pid: pes.pid,
        pts: if later { None } else { pes.pts },
        dts: if later { None } else { pes.dts },
        ext_id: pes.ext_id,
        data: Vec::new(),
    }
}

fn frame_rate_fraction(fps: f64) -> (u32, u32) {
    for &(n, d) in &[
        (24000u32, 1001u32),
        (24, 1),
        (25, 1),
        (30000, 1001),
        (30, 1),
        (50, 1),
        (60000, 1001),
        (60, 1),
        (48, 1),
        (120, 1),
    ] {
        if (fps - n as f64 / d as f64).abs() < 0.002 {
            return (n, d);
        }
    }
    if fps > 0.5 && fps < 1000.0 {
        ((fps * 1000.0).round() as u32, 1000)
    } else {
        (0, 0)
    }
}

// ---------------------------------------------------------------------------------------------
// H.264

#[derive(Clone, Debug, Default, PartialEq)]
pub struct H264Sps {
    pub profile: u8,
    pub compat: u8,
    pub level: u8,
    pub chroma_format: u32,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    pub width: u32,
    pub height: u32,
    pub frame_mbs_only: bool,
    pub sar: (u32, u32),
    pub fps: f64,
}

const H264_SAR: [(u32, u32); 17] = [
    (0, 0),
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

fn skip_scaling_list(r: &mut BitReader, size: usize) {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let delta = r.se();
            next = (last + delta + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
}

/// Reads a sequence parameter set (the NAL unit, with its one-byte header).
pub fn parse_h264_sps(nal: &[u8]) -> Option<H264Sps> {
    let rbsp = unescape_nal(nal);
    if rbsp.len() < 5 {
        return None;
    }
    let mut s = H264Sps {
        profile: rbsp[1],
        compat: rbsp[2],
        level: rbsp[3],
        chroma_format: 1,
        bit_depth_luma: 8,
        bit_depth_chroma: 8,
        ..Default::default()
    };
    let mut r = BitReader::new(&rbsp[4..]);
    r.ue(); // parameter set id
    if matches!(
        s.profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        s.chroma_format = r.ue();
        if s.chroma_format == 3 {
            r.bit();
        }
        s.bit_depth_luma = r.ue() + 8;
        s.bit_depth_chroma = r.ue() + 8;
        r.bit();
        if r.bit() == 1 {
            let lists = if s.chroma_format != 3 { 8 } else { 12 };
            for i in 0..lists {
                if r.bit() == 1 {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 });
                }
            }
        }
    }
    r.ue(); // log2_max_frame_num
    let poc_type = r.ue();
    if poc_type == 0 {
        r.ue();
    } else if poc_type == 1 {
        r.bit();
        r.se();
        r.se();
        let n = r.ue();
        if n > 255 {
            return None;
        }
        for _ in 0..n {
            r.se();
        }
    }
    r.ue(); // reference frames
    r.bit();
    let width_mbs = r.ue() + 1;
    let height_units = r.ue() + 1;
    s.frame_mbs_only = r.bit() == 1;
    if !s.frame_mbs_only {
        r.bit();
    }
    r.bit();
    let (mut cl, mut cr, mut ct, mut cb) = (0, 0, 0, 0);
    if r.bit() == 1 {
        cl = r.ue();
        cr = r.ue();
        ct = r.ue();
        cb = r.ue();
    }
    let field_factor = if s.frame_mbs_only { 1 } else { 2 };
    let (crop_x, crop_y) = match s.chroma_format {
        0 => (1, field_factor),
        1 => (2, 2 * field_factor),
        2 => (2, field_factor),
        _ => (1, field_factor),
    };
    if width_mbs > 1024 || height_units > 1024 {
        return None;
    }
    s.width = (width_mbs * 16).checked_sub(crop_x * (cl.checked_add(cr)?))?;
    s.height = (height_units * 16 * field_factor).checked_sub(crop_y * (ct.checked_add(cb)?))?;
    s.sar = (1, 1);
    if r.bit() == 1 {
        // Extra display information.
        if r.bit() == 1 {
            let idc = r.bits(8) as usize;
            if idc == 255 {
                let w = r.bits(16);
                let h = r.bits(16);
                if w > 0 && h > 0 {
                    s.sar = (w, h);
                }
            } else if idc > 0 && idc < H264_SAR.len() {
                s.sar = H264_SAR[idc];
            }
        }
        if r.bit() == 1 {
            r.bit();
        }
        if r.bit() == 1 {
            r.bits(4);
            if r.bit() == 1 {
                r.bits(24);
            }
        }
        if r.bit() == 1 {
            r.ue();
            r.ue();
        }
        if r.bit() == 1 {
            let units = r.bits(32);
            let scale = r.bits(32);
            if units > 0 && scale > 0 && !r.overrun {
                s.fps = scale as f64 / (2.0 * units as f64);
            }
        }
    }
    if r.overrun || s.width == 0 || s.height == 0 {
        return None;
    }
    Some(s)
}

fn display_size(width: u32, height: u32, sar: (u32, u32)) -> (u32, u32) {
    if sar.0 == 0 || sar.1 == 0 || sar.0 == sar.1 {
        return (width, height);
    }
    (
        ((width as u64 * sar.0 as u64 + sar.1 as u64 / 2) / sar.1 as u64) as u32,
        height,
    )
}

#[derive(Default)]
pub struct H264Framer {
    sps: Option<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    info: Option<H264Sps>,
    pending: Pending,
}

impl Framer for H264Framer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        let mut data = Vec::with_capacity(pes.data.len() + 16);
        let mut key = false;
        let mut first_slice = false;
        let mut has_slice = false;
        let mut later = false;
        let progressive = self
            .info
            .as_ref()
            .map(|i| i.frame_mbs_only)
            .unwrap_or(false);
        for nal in split_start_codes(&pes.data) {
            let t = nal[0] & 0x1f;
            // A delimiter after picture data: the packet carries another picture.
            if t == 9 && has_slice {
                self.pending.add(
                    &stamp_of(pes, later),
                    std::mem::take(&mut data),
                    key,
                    first_slice && progressive,
                    out,
                );
                later = true;
                key = false;
                first_slice = false;
                has_slice = false;
            }
            match t {
                9 | 12 => continue, // access unit delimiter and filler: not stored in MKV
                7 => {
                    key = true;
                    if self.sps.is_none() {
                        if let Some(info) = parse_h264_sps(nal) {
                            self.info = Some(info);
                            self.sps = Some(nal.to_vec());
                        }
                    }
                }
                8 => {
                    if self.pps.len() < 32 && !self.pps.iter().any(|p| p.as_slice() == nal) {
                        self.pps.push(nal.to_vec());
                    }
                }
                5 => key = true,
                _ => {}
            }
            if matches!(t, 1 | 5) {
                has_slice = true;
                // A slice that starts at the first block of a picture.
                if nal.len() > 1 && nal[1] & 0x80 != 0 {
                    first_slice = true;
                }
            }
            data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            data.extend_from_slice(nal);
        }
        if data.is_empty() {
            return;
        }
        // With field pictures, a picture without a time stamp is the second field of a frame.
        self.pending.add(
            &stamp_of(pes, later),
            data,
            key,
            first_slice && progressive,
            out,
        );
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        self.pending.flush(out);
    }

    fn init(&self) -> Option<TrackInit> {
        let sps = self.sps.as_ref()?;
        let info = self.info.as_ref()?;
        if self.pps.is_empty() {
            return None;
        }
        // The decoder configuration record of ISO/IEC 14496-15.
        let mut p = vec![1, info.profile, info.compat, info.level, 0xff, 0xe1];
        p.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        p.extend_from_slice(sps);
        p.push(self.pps.len() as u8);
        for pps in &self.pps {
            p.extend_from_slice(&(pps.len() as u16).to_be_bytes());
            p.extend_from_slice(pps);
        }
        if matches!(info.profile, 100 | 110 | 122 | 144) {
            p.push(0xfc | (info.chroma_format as u8 & 3));
            p.push(0xf8 | ((info.bit_depth_luma - 8) as u8 & 7));
            p.push(0xf8 | ((info.bit_depth_chroma - 8) as u8 & 7));
            p.push(0);
        }
        let (dw, dh) = display_size(info.width, info.height, info.sar);
        let (n, d) = frame_rate_fraction(info.fps);
        Some(TrackInit {
            codec_id: "V_MPEG4/ISO/AVC",
            private: p,
            video: Some(VideoInfo {
                width: info.width,
                height: info.height,
                display_width: dw,
                display_height: dh,
                fps_num: n,
                fps_den: d,
                interlaced: !info.frame_mbs_only,
            }),
            audio: None,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// HEVC

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HevcSps {
    /// profile space, tier and profile in one byte, as stored in the configuration record
    pub profile_byte: u8,
    pub compat: u32,
    pub constraint: [u8; 6],
    pub level: u8,
    pub chroma_format: u32,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    pub width: u32,
    pub height: u32,
    pub sub_layers: u32,
    pub nesting: bool,
}

pub fn parse_hevc_sps(nal: &[u8]) -> Option<HevcSps> {
    let rbsp = unescape_nal(nal);
    if rbsp.len() < 15 {
        return None;
    }
    let mut r = BitReader::new(&rbsp[2..]);
    r.bits(4);
    let max_sub_layers_minus1 = r.bits(3);
    let nesting = r.bit() == 1;
    let mut s = HevcSps {
        sub_layers: max_sub_layers_minus1 + 1,
        nesting,
        ..Default::default()
    };
    s.profile_byte = r.bits(8) as u8;
    s.compat = r.bits(32);
    for c in s.constraint.iter_mut() {
        *c = r.bits(8) as u8;
    }
    s.level = r.bits(8) as u8;
    let mut profile_present = [false; 8];
    let mut level_present = [false; 8];
    for i in 0..max_sub_layers_minus1 as usize {
        profile_present[i] = r.bit() == 1;
        level_present[i] = r.bit() == 1;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            r.bits(2);
        }
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if profile_present[i] {
            r.skip(88);
        }
        if level_present[i] {
            r.skip(8);
        }
    }
    r.ue();
    s.chroma_format = r.ue();
    if s.chroma_format == 3 {
        r.bit();
    }
    let width = r.ue();
    let height = r.ue();
    let (mut cl, mut cr, mut ct, mut cb) = (0u32, 0u32, 0u32, 0u32);
    if r.bit() == 1 {
        cl = r.ue();
        cr = r.ue();
        ct = r.ue();
        cb = r.ue();
    }
    s.bit_depth_luma = r.ue() + 8;
    s.bit_depth_chroma = r.ue() + 8;
    if r.overrun
        || width == 0
        || height == 0
        || width > 16384
        || height > 16384
        || s.chroma_format > 3
    {
        return None;
    }
    let (sx, sy) = match s.chroma_format {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    s.width = width.checked_sub(sx * cl.checked_add(cr)?)?;
    s.height = height.checked_sub(sy * ct.checked_add(cb)?)?;
    Some(s)
}

#[derive(Default)]
pub struct HevcFramer {
    preserve_units: bool,
    static_hdr: [Option<Vec<u8>>; 2],
    saw_picture: bool,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    info: Option<HevcSps>,
    pending: Pending,
}

// Prefix SEI can contain multiple messages. Copy only the two static HDR
// messages into hvcC/hvcE. Leave the entire original NAL in the picture,
// including HDR10+, user data and any unknown messages.
fn static_hdr_sei(nal: &[u8], slots: &mut [Option<Vec<u8>>; 2]) {
    if nal.len() < 5
        || nal.len() > 65535
        || nal[0] >> 1 != 39
        || nal[0] & 1 != 0
        || nal[1] >> 3 != 0
    {
        return;
    }
    let rbsp = unescape_nal(&nal[2..]);
    let Some(mut rest) = rbsp.strip_suffix(&[0x80]) else {
        return;
    };
    fn number(bytes: &mut &[u8]) -> Option<usize> {
        let mut n = 0;
        loop {
            let (&b, r) = bytes.split_first()?;
            *bytes = r;
            n += b as usize;
            if b != 255 {
                return Some(n);
            }
        }
    }
    let mut found = [None, None];
    while !rest.is_empty() {
        let (Some(kind), Some(size)) = (number(&mut rest), number(&mut rest)) else {
            return;
        };
        let Some((payload, next)) = rest.split_at_checked(size) else {
            return;
        };
        rest = next;
        let slot = match (kind, size) {
            (137, 24) => 0,
            (144, 4) => 1,
            _ => continue,
        };
        if slots[slot].is_some() || found[slot].is_some() {
            continue;
        }
        let mut unit = vec![nal[0], nal[1], kind as u8, size as u8];
        let mut zeros = 0;
        for &b in payload {
            if zeros == 2 && b <= 3 {
                unit.push(3);
                zeros = 0
            }
            unit.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        unit.push(0x80);
        found[slot] = Some(unit);
    }
    for (slot, value) in slots.iter_mut().zip(found) {
        if value.is_some() {
            *slot = value
        }
    }
}

impl HevcFramer {
    pub fn dual_layer() -> Self {
        Self {
            preserve_units: true,
            ..Self::default()
        }
    }
}
impl Framer for HevcFramer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        let mut data = Vec::with_capacity(pes.data.len() + 16);
        let mut key = false;
        let mut first_slice = false;
        let mut has_slice = false;
        let mut later = false;
        for nal in split_start_codes(&pes.data) {
            if nal.len() < 2 {
                continue;
            }
            let t = (nal[0] >> 1) & 0x3f;
            // A delimiter after picture data: the packet carries another picture.
            if t == 35 && has_slice {
                self.pending.add(
                    &stamp_of(pes, later),
                    std::mem::take(&mut data),
                    key,
                    first_slice,
                    out,
                );
                later = true;
                key = false;
                first_slice = false;
                has_slice = false;
            }
            match t {
                39 if !self.saw_picture => static_hdr_sei(nal, &mut self.static_hdr),
                35 | 38 if !self.preserve_units => continue, // delimiter and filler
                32 => {
                    if self.vps.is_none() {
                        self.vps = Some(nal.to_vec());
                    }
                }
                33 => {
                    if self.sps.is_none() {
                        if let Some(info) = parse_hevc_sps(nal) {
                            self.info = Some(info);
                            self.sps = Some(nal.to_vec());
                        }
                    }
                }
                34 => {
                    if self.pps.len() < 32 && !self.pps.iter().any(|p| p.as_slice() == nal) {
                        self.pps.push(nal.to_vec());
                    }
                }
                16..=23 => key = true, // pictures a player can start from
                _ => {}
            }
            if t < 32 {
                self.saw_picture = true;
                has_slice = true;
                // A slice that starts a picture.
                if nal.len() > 2 && nal[2] & 0x80 != 0 {
                    first_slice = true;
                }
            }
            data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            data.extend_from_slice(nal);
        }
        if data.is_empty() {
            return;
        }
        self.pending
            .add(&stamp_of(pes, later), data, key, first_slice, out);
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        self.pending.flush(out);
    }

    fn init(&self) -> Option<TrackInit> {
        let (vps, sps, info) = (self.vps.as_ref()?, self.sps.as_ref()?, self.info.as_ref()?);
        if self.pps.is_empty() {
            return None;
        }
        // The decoder configuration record of ISO/IEC 14496-15.
        let mut p = vec![1, info.profile_byte];
        p.extend_from_slice(&info.compat.to_be_bytes());
        p.extend_from_slice(&info.constraint);
        p.push(info.level);
        p.extend_from_slice(&[0xf0, 0x00]); // spatial segmentation: not stated
        p.push(0xfc); // parallelism: not stated
        p.push(0xfc | (info.chroma_format as u8 & 3));
        p.push(0xf8 | ((info.bit_depth_luma - 8) as u8 & 7));
        p.push(0xf8 | ((info.bit_depth_chroma - 8) as u8 & 7));
        p.extend_from_slice(&[0, 0]); // average frame rate: not stated
        p.push(((info.sub_layers as u8 & 7) << 3) | ((info.nesting as u8) << 2) | 3);
        let messages = self.static_hdr.iter().flatten().collect::<Vec<_>>();
        p.push(if messages.is_empty() { 3 } else { 4 });
        let arrays = [
            (32, vec![vps]),
            (33, vec![sps]),
            (34, self.pps.iter().collect()),
            (39, messages),
        ];
        for (t, units) in arrays {
            if units.is_empty() {
                continue;
            }
            // Further prefix SEI may occur in-band.
            p.push(if t == 39 { t } else { 0x80 | t });
            p.extend_from_slice(&(units.len() as u16).to_be_bytes());
            for u in units {
                p.extend_from_slice(&(u.len() as u16).to_be_bytes());
                p.extend_from_slice(u);
            }
        }
        Some(TrackInit {
            codec_id: "V_MPEGH/ISO/HEVC",
            private: p,
            video: Some(VideoInfo {
                width: info.width,
                height: info.height,
                display_width: info.width,
                display_height: info.height,
                fps_num: 0,
                fps_den: 0,
                interlaced: false,
            }),
            audio: None,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// MPEG-1 and MPEG-2 video

pub struct Mpeg2Framer {
    mpeg1: bool,
    private: Option<Vec<u8>>,
    info: Option<VideoInfo>,
    pending: Pending,
}

impl Mpeg2Framer {
    fn new(mpeg1: bool) -> Self {
        Self {
            mpeg1,
            private: None,
            info: None,
            pending: Pending::default(),
        }
    }

    fn read_headers(&mut self, d: &[u8]) {
        let Some(seq) = find_code(d, 0xb3) else {
            return;
        };
        let h = &d[seq + 4..];
        if h.len() < 8 {
            return;
        }
        let width = ((h[0] as u32) << 4) | (h[1] as u32 >> 4);
        let height = (((h[1] & 0x0f) as u32) << 8) | h[2] as u32;
        let aspect = h[3] >> 4;
        let rate = h[3] & 0x0f;
        if width == 0 || height == 0 {
            return;
        }
        let (n, dn) = match rate {
            1 => (24000, 1001),
            2 => (24, 1),
            3 => (25, 1),
            4 => (30000, 1001),
            5 => (30, 1),
            6 => (50, 1),
            7 => (60000, 1001),
            8 => (60, 1),
            _ => (0, 0),
        };
        let (dw, dh) = match aspect {
            2 => ((height * 4 + 1) / 3, height),
            3 => ((height * 16 + 4) / 9, height),
            4 => ((height * 221 + 50) / 100, height),
            _ => (width, height),
        };
        // The header block runs up to the first group or picture start.
        let mut end = seq + 4;
        let mut progressive = self.mpeg1;
        loop {
            match find_start_code(d, end) {
                Some(p) if p + 3 < d.len() => {
                    let code = d[p + 3];
                    if code == 0xb5 {
                        if p + 6 < d.len() && d[p + 4] >> 4 == 1 {
                            progressive = d[p + 5] & 0x08 != 0;
                        }
                        end = p + 4;
                    } else if code == 0xb2 {
                        end = p + 4;
                    } else {
                        end = p;
                        break;
                    }
                }
                _ => {
                    end = d.len();
                    break;
                }
            }
        }
        self.private = Some(d[seq..end].to_vec());
        self.info = Some(VideoInfo {
            width,
            height,
            display_width: dw,
            display_height: dh,
            fps_num: n,
            fps_den: dn,
            interlaced: !progressive,
        });
    }
}

/// Finds the start code `00 00 01 code`; returns the index of its first zero.
fn find_code(d: &[u8], code: u8) -> Option<usize> {
    let mut from = 0;
    while let Some(p) = find_start_code(d, from) {
        if d.get(p + 3) == Some(&code) {
            return Some(p);
        }
        from = p + 3;
    }
    None
}

impl Framer for Mpeg2Framer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        let d = &pes.data;
        if d.is_empty() {
            return;
        }
        if self.private.is_none() {
            self.read_headers(d);
        }
        // Picture start: 10 bits of order, then 3 bits of type (1 = a full picture).
        let key = match find_code(d, 0x00) {
            Some(p) if p + 5 < d.len() => (d[p + 5] >> 3) & 7 == 1,
            _ => false,
        };
        self.pending.add(pes, d.clone(), key, false, out);
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        self.pending.flush(out);
    }

    fn init(&self) -> Option<TrackInit> {
        Some(TrackInit {
            codec_id: if self.mpeg1 { "V_MPEG1" } else { "V_MPEG2" },
            private: self.private.clone()?,
            video: self.info.clone(),
            audio: None,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// VC-1

#[derive(Default)]
pub struct Vc1Framer {
    headers: Option<Vec<u8>>,
    size: Option<(u32, u32)>,
    pending: Pending,
}

impl Framer for Vc1Framer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        let d = &pes.data;
        if d.is_empty() {
            return;
        }
        let seq = find_code(d, 0x0f);
        let key = seq.is_some();
        if self.headers.is_none() {
            if let Some(s) = seq {
                let h = &d[s + 4..];
                if h.len() >= 6 {
                    let mut r = BitReader::new(h);
                    let profile = r.bits(2);
                    r.bits(3 + 2 + 3 + 5 + 1);
                    let w = (r.bits(12) + 1) * 2;
                    let hgt = (r.bits(12) + 1) * 2;
                    if profile == 3 {
                        // Keep the sequence and entry-point headers, up to the first frame.
                        let mut end = s + 4;
                        loop {
                            match find_start_code(d, end) {
                                Some(p) if d.get(p + 3) == Some(&0x0e) => end = p + 4,
                                Some(p) => {
                                    end = p;
                                    break;
                                }
                                None => {
                                    end = d.len();
                                    break;
                                }
                            }
                        }
                        self.headers = Some(d[s..end].to_vec());
                        self.size = Some((w, hgt));
                    }
                }
            }
        }
        self.pending.add(pes, d.clone(), key, false, out);
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        self.pending.flush(out);
    }

    fn init(&self) -> Option<TrackInit> {
        let headers = self.headers.as_ref()?;
        let (w, h) = self.size?;
        // A Windows bitmap header followed by the stream headers.
        let mut p = Vec::with_capacity(40 + headers.len());
        p.extend_from_slice(&((40 + headers.len()) as u32).to_le_bytes());
        p.extend_from_slice(&w.to_le_bytes());
        p.extend_from_slice(&h.to_le_bytes());
        p.extend_from_slice(&1u16.to_le_bytes());
        p.extend_from_slice(&24u16.to_le_bytes());
        p.extend_from_slice(b"WVC1");
        p.extend_from_slice(&(w * h * 3).to_le_bytes());
        p.extend_from_slice(&[0; 16]);
        p.extend_from_slice(headers);
        Some(TrackInit {
            codec_id: "V_MS/VFW/FOURCC",
            private: p,
            video: Some(VideoInfo {
                width: w,
                height: h,
                display_width: w,
                display_height: h,
                fps_num: 0,
                fps_den: 0,
                interlaced: false,
            }),
            audio: None,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// AC-3 and E-AC-3

const AC3_BITRATES: [u32; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];
const AC3_CHANNELS: [u32; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ac3Header {
    pub size: usize,
    pub sample_rate: u32,
    pub samples: u32,
    pub channels: u32,
    pub enhanced: bool,
    /// False for a frame that only adds channels to the frame before it.
    pub independent: bool,
}

/// Reads the header of an AC-3 or E-AC-3 frame starting at `d[0]`.
pub fn parse_ac3_header(d: &[u8]) -> Option<Ac3Header> {
    if d.len() < 7 || d[0] != 0x0b || d[1] != 0x77 {
        return None;
    }
    let bsid = d[5] >> 3;
    if bsid <= 10 {
        let fscod = d[4] >> 6;
        let code = (d[4] & 0x3f) as usize;
        if fscod == 3 || code >= 38 {
            return None;
        }
        let br = AC3_BITRATES[code / 2] as usize;
        let size = match fscod {
            0 => br * 4,
            1 => 2 * (br * 320 / 147 + (code & 1)),
            _ => br * 6,
        };
        let acmod = (d[6] >> 5) as usize;
        let mut r = BitReader::new(&d[6..]);
        r.bits(3);
        if acmod & 1 != 0 && acmod != 1 {
            r.bits(2);
        }
        if acmod & 4 != 0 {
            r.bits(2);
        }
        if acmod == 2 {
            r.bits(2);
        }
        let lfe = r.bit();
        Some(Ac3Header {
            size,
            sample_rate: [48000, 44100, 32000][fscod as usize],
            samples: 1536,
            channels: AC3_CHANNELS[acmod] + lfe,
            enhanced: false,
            independent: true,
        })
    } else if bsid <= 16 {
        let strmtyp = d[2] >> 6;
        let substream = (d[2] >> 3) & 7;
        let size = ((((d[2] & 7) as usize) << 8 | d[3] as usize) + 1) * 2;
        let fscod = d[4] >> 6;
        let (sample_rate, blocks) = if fscod == 3 {
            let fscod2 = (d[4] >> 4) & 3;
            if fscod2 == 3 {
                return None;
            }
            ([24000, 22050, 16000][fscod2 as usize], 6)
        } else {
            (
                [48000, 44100, 32000][fscod as usize],
                [1, 2, 3, 6][((d[4] >> 4) & 3) as usize],
            )
        };
        let acmod = ((d[4] >> 1) & 7) as usize;
        let lfe = (d[4] & 1) as u32;
        Some(Ac3Header {
            size,
            sample_rate,
            samples: blocks * 256,
            channels: AC3_CHANNELS[acmod] + lfe,
            enhanced: true,
            independent: strmtyp != 1 && substream == 0,
        })
    } else {
        None
    }
}

pub struct Ac3Framer {
    enhanced: bool,
    carve: Carver,
    unit: Option<Frame>,
    info: Option<AudioInfo>,
}

impl Ac3Framer {
    fn new(enhanced: bool) -> Self {
        Self {
            enhanced,
            carve: Carver::default(),
            unit: None,
            info: None,
        }
    }
}

impl Framer for Ac3Framer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        self.carve.push(pes);
        loop {
            let b = self.carve.live();
            if b.len() < 7 {
                break;
            }
            let Some(h) = parse_ac3_header(b) else {
                self.carve.skip(1);
                continue;
            };
            if b.len() < h.size + 2 && b.len() < h.size {
                break;
            }
            if b.len() < h.size {
                break;
            }
            // A real frame is followed by another one (or by the end of what we have).
            if b.len() >= h.size + 2 && !(b[h.size] == 0x0b && b[h.size + 1] == 0x77) {
                self.carve.skip(1);
                continue;
            }
            let duration = h.samples as f64 * 90000.0 / h.sample_rate as f64;
            let data = b[..h.size].to_vec();
            if h.independent {
                if let Some(u) = self.unit.take() {
                    out.push(u);
                }
                let Some(pts) = self.carve.time_for(0, duration) else {
                    self.carve.consume(h.size);
                    continue;
                };
                if self.info.is_none() {
                    self.info = Some(AudioInfo {
                        channels: h.channels,
                        sample_rate: h.sample_rate,
                        bits: 0,
                    });
                }
                self.unit = Some(Frame {
                    pts,
                    dts: pts,
                    duration: duration.round() as i64,
                    key: true,
                    data,
                });
            } else if let Some(u) = self.unit.as_mut() {
                // Extra channels for the frame before: same block.
                u.data.extend_from_slice(&data);
            }
            self.carve.consume(h.size);
            if !self.enhanced {
                if let Some(u) = self.unit.take() {
                    out.push(u);
                }
            }
        }
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        // The last frame has no follower to confirm it; accept it if it is complete.
        if let Some(h) = parse_ac3_header(self.carve.live()) {
            if self.carve.live().len() >= h.size {
                let duration = h.samples as f64 * 90000.0 / h.sample_rate as f64;
                let data = self.carve.live()[..h.size].to_vec();
                if h.independent {
                    if let Some(u) = self.unit.take() {
                        out.push(u);
                    }
                    if let Some(pts) = self.carve.time_for(0, duration) {
                        self.unit = Some(Frame {
                            pts,
                            dts: pts,
                            duration: duration.round() as i64,
                            key: true,
                            data,
                        });
                    }
                } else if let Some(u) = self.unit.as_mut() {
                    u.data.extend_from_slice(&data);
                }
            }
        }
        if let Some(u) = self.unit.take() {
            out.push(u);
        }
        self.carve.clear();
    }

    fn init(&self) -> Option<TrackInit> {
        Some(TrackInit {
            codec_id: if self.enhanced { "A_EAC3" } else { "A_AC3" },
            private: Vec::new(),
            video: None,
            audio: Some(self.info.clone()?),
        })
    }

    fn skipped_bytes(&self) -> u64 {
        self.carve.skipped
    }
}

// ---------------------------------------------------------------------------------------------
// DTS and DTS-HD

const DTS_RATES: [u32; 16] = [
    0, 8000, 16000, 32000, 0, 0, 11025, 22050, 44100, 0, 0, 12000, 24000, 48000, 0, 0,
];
const DTS_CHANNELS: [u32; 16] = [1, 2, 2, 2, 2, 3, 3, 4, 4, 5, 6, 6, 6, 7, 8, 8];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DtsCore {
    pub size: usize,
    pub samples: u32,
    pub sample_rate: u32,
    pub channels: u32,
}

pub fn parse_dts_core(d: &[u8]) -> Option<DtsCore> {
    if d.len() < 12 || d[..4] != [0x7f, 0xfe, 0x80, 0x01] {
        return None;
    }
    let mut r = BitReader::new(&d[4..]);
    r.bits(1 + 5 + 1);
    let blocks = r.bits(7) + 1;
    let size = r.bits(14) as usize + 1;
    let amode = r.bits(6) as usize;
    let sfreq = r.bits(4) as usize;
    r.bits(5 + 1 + 1 + 1 + 1 + 1 + 3 + 1 + 1);
    let lfe = r.bits(2);
    let sample_rate = DTS_RATES[sfreq];
    if size < 96 || blocks < 6 || sample_rate == 0 {
        return None;
    }
    let channels =
        DTS_CHANNELS.get(amode).copied().unwrap_or(2) + if lfe == 1 || lfe == 2 { 1 } else { 0 };
    Some(DtsCore {
        size,
        samples: blocks * 32,
        sample_rate,
        channels,
    })
}

/// The size of a DTS-HD extension frame starting at `d[0]`.
pub fn parse_dts_extension(d: &[u8]) -> Option<usize> {
    if d.len() < 10 || d[..4] != [0x64, 0x58, 0x20, 0x25] {
        return None;
    }
    let mut r = BitReader::new(&d[4..]);
    r.bits(8 + 2);
    let wide = r.bit() == 1;
    let (header_bits, size_bits) = if wide { (12, 20) } else { (8, 16) };
    let _header = r.bits(header_bits) + 1;
    let size = r.bits(size_bits) as usize + 1;
    if size < 10 {
        return None;
    }
    Some(size)
}

#[derive(Default)]
pub struct DtsFramer {
    carve: Carver,
    unit: Option<Frame>,
    unit_has_core: bool,
    info: Option<AudioInfo>,
}

impl Framer for DtsFramer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        self.carve.push(pes);
        loop {
            let b = self.carve.live();
            if b.len() < 16 {
                break;
            }
            if let Some(core) = parse_dts_core(b) {
                if b.len() < core.size {
                    break;
                }
                let duration = core.samples as f64 * 90000.0 / core.sample_rate as f64;
                let data = b[..core.size].to_vec();
                if let Some(u) = self.unit.take() {
                    out.push(u);
                }
                if let Some(pts) = self.carve.time_for(0, duration) {
                    if self.info.is_none() {
                        self.info = Some(AudioInfo {
                            channels: core.channels,
                            sample_rate: core.sample_rate,
                            bits: 0,
                        });
                    }
                    self.unit = Some(Frame {
                        pts,
                        dts: pts,
                        duration: duration.round() as i64,
                        key: true,
                        data,
                    });
                    self.unit_has_core = true;
                }
                self.carve.consume(core.size);
            } else if let Some(size) = parse_dts_extension(b) {
                if b.len() < size {
                    break;
                }
                let data = b[..size].to_vec();
                match self.unit.as_mut() {
                    Some(u) if self.unit_has_core => u.data.extend_from_slice(&data),
                    _ => {
                        // A stream made of extension frames only.
                        if let Some(u) = self.unit.take() {
                            out.push(u);
                        }
                        if let Some(pts) = self.carve.time_for(0, 0.0) {
                            if self.info.is_none() {
                                self.info = Some(AudioInfo {
                                    channels: 2,
                                    sample_rate: 48000,
                                    bits: 0,
                                });
                            }
                            self.unit = Some(Frame {
                                pts,
                                dts: pts,
                                duration: 0,
                                key: true,
                                data,
                            });
                            self.unit_has_core = false;
                        }
                    }
                }
                self.carve.consume(size);
            } else {
                self.carve.skip(1);
            }
        }
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        if let Some(u) = self.unit.take() {
            out.push(u);
        }
        self.carve.clear();
    }

    fn init(&self) -> Option<TrackInit> {
        Some(TrackInit {
            codec_id: "A_DTS",
            private: Vec::new(),
            video: None,
            audio: Some(self.info.clone()?),
        })
    }

    fn skipped_bytes(&self) -> u64 {
        self.carve.skipped
    }
}

// ---------------------------------------------------------------------------------------------
// Dolby TrueHD

const TRUEHD_SYNC: [u8; 4] = [0xf8, 0x72, 0x6f, 0xba];
const TRUEHD_CHANNELS_8: [u32; 13] = [2, 1, 1, 2, 2, 2, 2, 1, 1, 2, 2, 1, 1];
const TRUEHD_CHANNELS_6: [u32; 5] = [2, 1, 1, 2, 2];

#[derive(Default)]
pub struct TrueHdFramer {
    carve: Carver,
    synced: bool,
    info: Option<AudioInfo>,
}

impl TrueHdFramer {
    fn read_major_sync(&mut self, unit: &[u8]) {
        if unit.len() < 12 {
            return;
        }
        let mut r = BitReader::new(&unit[8..]);
        let rate = r.bits(4);
        r.bits(4 + 2 + 2);
        let six = r.bits(5);
        r.bits(2);
        let eight = r.bits(13);
        let sample_rate = match rate {
            0 => 48000,
            1 => 96000,
            2 => 192000,
            8 => 44100,
            9 => 88200,
            10 => 176400,
            _ => return,
        };
        let mut channels = 0;
        if eight != 0 {
            for (i, n) in TRUEHD_CHANNELS_8.iter().enumerate() {
                if eight & (1 << i) != 0 {
                    channels += n;
                }
            }
        } else {
            for (i, n) in TRUEHD_CHANNELS_6.iter().enumerate() {
                if six & (1 << i) != 0 {
                    channels += n;
                }
            }
        }
        if channels == 0 {
            channels = 2;
        }
        self.info = Some(AudioInfo {
            channels,
            sample_rate,
            bits: 0,
        });
    }
}

impl Framer for TrueHdFramer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        // The disc carries a plain Dolby Digital copy in the same stream, marked with its own
        // extended id; the lossless part is what gets saved.
        if pes.ext_id == Some(0x76) {
            return;
        }
        self.carve.push(pes);
        loop {
            let b = self.carve.live();
            if b.len() < 8 {
                break;
            }
            if !self.synced {
                // Start at the first unit that carries the sync word.
                match b.windows(4).position(|w| w == TRUEHD_SYNC) {
                    Some(p) if p >= 4 => {
                        self.carve.skip(p - 4);
                        self.synced = true;
                        continue;
                    }
                    Some(_) => {
                        self.carve.skip(1);
                        continue;
                    }
                    None => {
                        let keep = 7.min(b.len());
                        let drop = b.len() - keep;
                        self.carve.skip(drop);
                        break;
                    }
                }
            }
            let size = ((((b[0] & 0x0f) as usize) << 8) | b[1] as usize) * 2;
            if size < 6 {
                self.synced = false;
                self.carve.skip(1);
                continue;
            }
            if b.len() < size {
                break;
            }
            let major = b[4..8] == TRUEHD_SYNC;
            let unit = b[..size].to_vec();
            if major && self.info.is_none() {
                self.read_major_sync(&unit);
            }
            // Every unit lasts 1/1200 of a second: 75 ticks of the 90 kHz clock.
            if let Some(pts) = self.carve.time_for(0, 75.0) {
                out.push(Frame {
                    pts,
                    dts: pts,
                    duration: 75,
                    key: major,
                    data: unit,
                })
            }
            self.carve.consume(size);
        }
    }

    fn flush(&mut self, _out: &mut Vec<Frame>) {
        self.carve.clear();
        self.synced = false;
    }

    fn init(&self) -> Option<TrackInit> {
        Some(TrackInit {
            codec_id: "A_TRUEHD",
            private: Vec::new(),
            video: None,
            audio: Some(self.info.clone()?),
        })
    }

    fn skipped_bytes(&self) -> u64 {
        self.carve.skipped
    }
}

// ---------------------------------------------------------------------------------------------
// Blu-ray LPCM

/// For each layout code: channels saved, channels stored on the disc (always even), and where
/// each saved channel comes from, to get the usual WAV order (front L, R, C, LFE, back, side).
fn lpcm_layout(code: u8) -> Option<(usize, usize, [usize; 8])> {
    Some(match code {
        1 => (1, 2, [0, 0, 0, 0, 0, 0, 0, 0]),
        3 => (2, 2, [0, 1, 0, 0, 0, 0, 0, 0]),
        4 | 5 => (3, 4, [0, 1, 2, 0, 0, 0, 0, 0]),
        6 | 7 => (4, 4, [0, 1, 2, 3, 0, 0, 0, 0]),
        8 => (5, 6, [0, 1, 2, 3, 4, 0, 0, 0]),
        9 => (6, 6, [0, 1, 2, 5, 3, 4, 0, 0]),
        10 => (7, 8, [0, 1, 2, 4, 5, 3, 6, 0]),
        11 => (8, 8, [0, 1, 2, 7, 4, 5, 3, 6]),
        _ => return None,
    })
}

#[derive(Default)]
pub struct LpcmFramer {
    info: Option<AudioInfo>,
    next: Option<f64>,
    skipped: u64,
}

impl Framer for LpcmFramer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        let d = &pes.data;
        if d.len() < 4 {
            return;
        }
        let layout = d[2] >> 4;
        let rate = match d[2] & 0x0f {
            1 => 48000u32,
            4 => 96000,
            5 => 192000,
            _ => {
                self.skipped += d.len() as u64;
                return;
            }
        };
        let (bits, bytes) = match d[3] >> 6 {
            1 => (16u32, 2usize),
            2 | 3 => (24, 3),
            _ => {
                self.skipped += d.len() as u64;
                return;
            }
        };
        let Some((channels, stored, map)) = lpcm_layout(layout) else {
            self.skipped += d.len() as u64;
            return;
        };
        let body = &d[4..];
        let step = stored * bytes;
        let samples = body.len() / step;
        if samples == 0 {
            return;
        }
        self.skipped += (body.len() - samples * step) as u64;
        // Big-endian on the disc; saved little-endian in the usual channel order.
        let mut data = Vec::with_capacity(samples * channels * bytes);
        for s in 0..samples {
            let frame = &body[s * step..(s + 1) * step];
            for &src in map.iter().take(channels) {
                let v = &frame[src * bytes..(src + 1) * bytes];
                for k in (0..bytes).rev() {
                    data.push(v[k]);
                }
            }
        }
        let duration = samples as f64 * 90000.0 / rate as f64;
        let t = match pes.pts {
            Some(p) => p as f64,
            None => match self.next {
                Some(n) => n,
                None => return,
            },
        };
        self.next = Some(t + duration);
        if self.info.is_none() {
            self.info = Some(AudioInfo {
                channels: channels as u32,
                sample_rate: rate,
                bits,
            });
        }
        let pts = t.round() as i64;
        out.push(Frame {
            pts,
            dts: pts,
            duration: duration.round() as i64,
            key: true,
            data,
        });
    }

    fn flush(&mut self, _out: &mut Vec<Frame>) {
        self.next = None;
    }

    fn init(&self) -> Option<TrackInit> {
        Some(TrackInit {
            codec_id: "A_PCM/INT/LIT",
            private: Vec::new(),
            video: None,
            audio: Some(self.info.clone()?),
        })
    }

    fn skipped_bytes(&self) -> u64 {
        self.skipped
    }
}

// ---------------------------------------------------------------------------------------------
// Blu-ray picture subtitles (PGS)

#[derive(Default)]
pub struct PgsFramer {
    set: Option<Frame>,
    seen: bool,
}

impl Framer for PgsFramer {
    fn push(&mut self, pes: &Pes, out: &mut Vec<Frame>) {
        let d = &pes.data;
        let mut at = 0;
        // A packet holds one or more segments: type, 16-bit length, body.
        while at + 3 <= d.len() {
            let kind = d[at];
            let len = ((d[at + 1] as usize) << 8) | d[at + 2] as usize;
            let end = at + 3 + len;
            if end > d.len() {
                break;
            }
            let segment = &d[at..end];
            at = end;
            if kind == 0x16 {
                // A new picture description starts a new set.
                if let Some(f) = self.set.take() {
                    out.push(f);
                }
                if let Some(pts) = pes.pts {
                    self.set = Some(Frame {
                        pts,
                        dts: pts,
                        duration: 0,
                        key: true,
                        data: Vec::new(),
                    });
                    self.seen = true;
                }
            }
            if let Some(f) = self.set.as_mut() {
                f.data.extend_from_slice(segment);
                if kind == 0x80 {
                    out.push(self.set.take().unwrap());
                }
            }
        }
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        if let Some(f) = self.set.take() {
            out.push(f);
        }
    }

    fn init(&self) -> Option<TrackInit> {
        // Subtitles may start late in a title; the track needs no stream facts.
        let _ = self.seen;
        Some(TrackInit {
            codec_id: "S_HDMV/PGS",
            private: Vec::new(),
            video: None,
            audio: None,
        })
    }
}

#[test]
fn static_hdr_keeps_only_mastering_and_light_messages() {
    let mut slots = [None, None];
    let mut hdr = vec![78, 1, 4, 3, 0xb5, 0, 0x3c, 137, 24];
    hdr.extend([42; 24]);
    hdr.extend([144, 4, 0, 0, 3, 0, 0, 0x80]);
    static_hdr_sei(&hdr, &mut slots);
    assert_eq!(slots[0].as_ref().unwrap().len(), 29);
    assert_eq!(
        slots[1].as_deref(),
        Some(&[78, 1, 144, 4, 0, 0, 3, 0, 0, 0x80][..])
    );
    let mut invalid = [None, None];
    hdr.pop();
    static_hdr_sei(&hdr, &mut invalid);
    assert_eq!(invalid, [None, None]);
    static_hdr_sei(&[78, 1, 4, 2, 0xb5, 1, 0x80], &mut invalid);
    assert_eq!(invalid, [None, None]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pes(pts: Option<i64>, data: &[u8]) -> Pes {
        Pes {
            pid: 1,
            pts,
            dts: None,
            ext_id: None,
            data: data.to_vec(),
        }
    }

    fn ac3_frame(fill: u8) -> Vec<u8> {
        // 48 kHz, 192 kbit/s (768 bytes), 3/2 channels with LFE.
        let mut f = vec![fill; 768];
        f[0] = 0x0b;
        f[1] = 0x77;
        f[4] = 0x14; // fscod 0, frame size code 20
        f[5] = 8 << 3;
        f[6] = 0b1110_0001; // acmod 7, two mix levels, then LFE on
        f
    }

    #[test]
    fn ac3_header_fields() {
        let h = parse_ac3_header(&ac3_frame(0)).unwrap();
        assert_eq!(h.size, 768);
        assert_eq!(h.sample_rate, 48000);
        assert_eq!(h.channels, 6);
        assert!(!h.enhanced);
    }

    #[test]
    fn ac3_frames_split_across_packets_keep_their_times() {
        let mut stream = Vec::new();
        for i in 0..4 {
            stream.extend(ac3_frame(i + 1));
        }
        let mut f = Ac3Framer::new(false);
        let mut out = Vec::new();
        // First packet: one and a half frames; second: the rest, stamped for frame 3's start.
        f.push(&pes(Some(1000), &stream[..1152]), &mut out);
        f.push(&pes(Some(1000 + 2 * 2880), &stream[1152..1536]), &mut out);
        f.push(&pes(Some(1000 + 2 * 2880), &stream[1536..]), &mut out);
        f.flush(&mut out);
        assert_eq!(out.len(), 4);
        for (i, fr) in out.iter().enumerate() {
            assert_eq!(fr.pts, 1000 + 2880 * i as i64, "frame {i}");
            assert_eq!(fr.data.len(), 768);
            assert_eq!(fr.data[10], i as u8 + 1);
            assert_eq!(fr.duration, 2880);
        }
        assert_eq!(f.init().unwrap().audio.unwrap().channels, 6);
    }

    #[test]
    fn lpcm_is_reordered_and_byte_swapped() {
        // 5.1, 48 kHz, 16 bit: one sample, channels L R C Ls Rs LFE on the disc.
        let mut d = vec![0, 12, 0x91, 0x40];
        for ch in 1..=6u8 {
            d.extend_from_slice(&[ch, 0x10 + ch]);
        }
        let mut f = LpcmFramer::default();
        let mut out = Vec::new();
        f.push(&pes(Some(0), &d), &mut out);
        assert_eq!(out.len(), 1);
        // Saved as L R C LFE Ls Rs, low byte first.
        assert_eq!(
            out[0].data,
            vec![0x11, 1, 0x12, 2, 0x13, 3, 0x16, 6, 0x14, 4, 0x15, 5]
        );
        let info = f.init().unwrap().audio.unwrap();
        assert_eq!((info.channels, info.sample_rate, info.bits), (6, 48000, 16));
    }

    #[test]
    fn pgs_sets_are_grouped() {
        let pcs = [0x16, 0, 2, 9, 9];
        let end = [0x80, 0, 0];
        let mut f = PgsFramer::default();
        let mut out = Vec::new();
        f.push(&pes(Some(500), &pcs), &mut out);
        f.push(&pes(Some(500), &[0x17, 0, 1, 7]), &mut out);
        f.push(&pes(Some(500), &end), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pts, 500);
        assert_eq!(
            out[0].data,
            vec![0x16, 0, 2, 9, 9, 0x17, 0, 1, 7, 0x80, 0, 0]
        );
    }

    #[test]
    fn dts_core_header() {
        // Sync, then: 1 type, 5 short, 1 crc, 7 blocks (15 → 16 blocks), 14 size (1023 → 1024),
        // 6 amode (9 = 5 channels), 4 rate (13 = 48 kHz), then flags with LFE = 1.
        let mut bits: Vec<u8> = Vec::new();
        let mut push = |v: u32, n: u32| {
            for i in (0..n).rev() {
                bits.push(((v >> i) & 1) as u8);
            }
        };
        push(1, 1);
        push(31, 5);
        push(0, 1);
        push(15, 7);
        push(1023, 14);
        push(9, 6);
        push(13, 4);
        push(0, 5 + 1 + 1 + 1 + 1 + 1 + 3 + 1 + 1);
        push(1, 2);
        let mut d = vec![0x7f, 0xfe, 0x80, 0x01];
        for chunk in bits.chunks(8) {
            let mut b = 0u8;
            for (i, bit) in chunk.iter().enumerate() {
                b |= bit << (7 - i);
            }
            d.push(b);
        }
        d.resize(16, 0);
        let c = parse_dts_core(&d).unwrap();
        assert_eq!(
            (c.size, c.samples, c.sample_rate, c.channels),
            (1024, 512, 48000, 6)
        );
    }

    fn pack_bits(fields: &[(u32, u32)], total: usize, fill: u8) -> Vec<u8> {
        let mut bits: Vec<u8> = Vec::new();
        for &(v, n) in fields {
            for i in (0..n).rev() {
                bits.push(((v >> i) & 1) as u8);
            }
        }
        let mut d: Vec<u8> = bits
            .chunks(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |b, (i, bit)| b | (bit << (7 - i)))
            })
            .collect();
        d.resize(total, fill);
        d
    }

    #[test]
    fn dts_extension_frames_stay_with_their_core_frame() {
        // A 128-byte core frame (16 blocks of 32 samples, 48 kHz) and a 64-byte extension.
        let core = |fill| {
            pack_bits(
                &[
                    (0x7ffe8001, 32),
                    (1, 1),
                    (31, 5),
                    (0, 1),
                    (15, 7),
                    (127, 14),
                    (9, 6),
                    (13, 4),
                    (0, 15),
                    (1, 2),
                ],
                128,
                fill,
            )
        };
        let ext = |fill| {
            pack_bits(
                &[(0x64582025, 32), (0, 8), (0, 2), (0, 1), (11, 8), (63, 16)],
                64,
                fill,
            )
        };
        assert_eq!(parse_dts_extension(&ext(0)), Some(64));
        let mut stream = Vec::new();
        for i in 0..3u8 {
            stream.extend(core(0x10 + i));
            stream.extend(ext(0x20 + i));
        }
        let mut f = DtsFramer::default();
        let mut out = Vec::new();
        // Cut the stream at an awkward place: inside the first extension frame.
        f.push(&pes(Some(9000), &stream[..150]), &mut out);
        f.push(&pes(None, &stream[150..]), &mut out);
        f.flush(&mut out);
        assert_eq!(out.len(), 3);
        for (i, fr) in out.iter().enumerate() {
            assert_eq!(fr.data.len(), 192, "block {i} holds core and extension");
            assert_eq!(fr.pts, 9000 + 960 * i as i64);
            assert_eq!(
                (fr.data[100], fr.data[180]),
                (0x10 + i as u8, 0x20 + i as u8)
            );
        }
    }

    /// A TrueHD unit of 40 bytes; `major` gives it the sync word and a 5.1, 48 kHz layout.
    fn truehd_unit(major: bool, fill: u8) -> Vec<u8> {
        let mut u = vec![fill; 40];
        u[0] = 0;
        u[1] = 20; // length in 16-bit words
        if major {
            u[4..8].copy_from_slice(&TRUEHD_SYNC);
            u[8] = 0x00;
            u[9] = 0x07;
            u[10] = 0x80;
            u[11] = 0x00;
        }
        u
    }

    #[test]
    fn truehd_leaves_the_plain_copy_out() {
        let mut f = TrueHdFramer::default();
        let mut out = Vec::new();
        let core = |pts| Pes {
            pid: 1,
            pts: Some(pts),
            dts: None,
            ext_id: Some(0x76),
            data: ac3_frame(9),
        };
        let mut lossless = truehd_unit(true, 0x11);
        lossless.extend(truehd_unit(false, 0x22));
        let second = truehd_unit(false, 0x33);
        f.push(&core(900), &mut out);
        f.push(
            &Pes {
                pid: 1,
                pts: Some(1000),
                dts: None,
                ext_id: Some(0x72),
                data: lossless,
            },
            &mut out,
        );
        f.push(&core(3780), &mut out);
        f.push(
            &Pes {
                pid: 1,
                pts: Some(1150),
                dts: None,
                ext_id: Some(0x72),
                data: second,
            },
            &mut out,
        );
        f.flush(&mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(
            out.iter().map(|x| x.pts).collect::<Vec<_>>(),
            vec![1000, 1075, 1150]
        );
        assert_eq!(
            out.iter().map(|x| x.key).collect::<Vec<_>>(),
            vec![true, false, false]
        );
        assert!(out
            .iter()
            .all(|x| x.data.len() == 40 && x.data[0] == 0 && x.data[1] == 20));
        assert_eq!(
            (out[0].data[20], out[1].data[20], out[2].data[20]),
            (0x11, 0x22, 0x33)
        );
        let info = f.init().unwrap().audio.unwrap();
        assert_eq!((info.channels, info.sample_rate), (6, 48000));
    }

    fn hevc_picture(fill: u8) -> Vec<u8> {
        // Delimiter, then one slice that starts a picture.
        vec![
            0,
            0,
            1,
            0x46,
            0x01,
            0x50,
            0,
            0,
            1,
            0x02,
            0x01,
            0x80 | (fill & 0x7f),
            fill,
            0xa5,
        ]
    }

    #[test]
    fn two_pictures_in_one_packet_become_two_frames() {
        let mut f = HevcFramer::default();
        let mut out = Vec::new();
        f.push(&pes(Some(1000), &hevc_picture(1)), &mut out);
        let mut both = hevc_picture(2);
        both.extend(hevc_picture(3));
        f.push(&pes(Some(4754), &both), &mut out);
        f.flush(&mut out);
        assert_eq!(out.len(), 3);
        // The picture without a time stamp of its own comes one frame after the latest one.
        assert_eq!(
            out.iter().map(|x| x.pts).collect::<Vec<_>>(),
            vec![1000, 4754, 8508]
        );
        for (i, fr) in out.iter().enumerate() {
            let n = i as u8 + 1;
            assert_eq!(fr.data, vec![0, 0, 0, 5, 0x02, 0x01, 0x80 | n, n, 0xa5]);
        }
    }

    #[test]
    fn a_packet_without_a_time_stamp_joins_the_frame_before() {
        // No stream header seen yet, so the stream may use field pictures.
        let mut f = H264Framer::default();
        let mut out = Vec::new();
        f.push(
            &pes(
                Some(1000),
                &[0, 0, 1, 0x09, 0x10, 0, 0, 1, 0x41, 0x9a, 0x21],
            ),
            &mut out,
        );
        f.push(
            &pes(None, &[0, 0, 1, 0x09, 0x10, 0, 0, 1, 0x41, 0x9b, 0x22]),
            &mut out,
        );
        f.push(&pes(Some(4600), &[0, 0, 1, 0x41, 0x9a, 0x23]), &mut out);
        f.flush(&mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[0].data,
            vec![0, 0, 0, 3, 0x41, 0x9a, 0x21, 0, 0, 0, 3, 0x41, 0x9b, 0x22]
        );
        assert_eq!(out[1].pts, 4600);
    }
}
