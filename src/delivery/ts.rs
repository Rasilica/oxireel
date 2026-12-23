//! 표준 라이브러리만 사용하는 MPEG-TS 먹서 (H.264 Annex B + 선택적 AAC ADTS).
//! 모든 시각은 90kHz 틱이며 호출자가 양수임을 보장한다.

use std::io::{self, Write};

const PACKET: usize = 188;
const PAYLOAD: usize = 184;
const SYNC: u8 = 0x47;
const PID_PAT: u16 = 0;
const PID_PMT: u16 = 0x1000;
const PID_VIDEO: u16 = 0x100;
const PID_AUDIO: u16 = 0x101;
const STREAM_H264: u8 = 0x1B;
const STREAM_AAC: u8 = 0x0F;
const SID_VIDEO: u8 = 0xE0;
const SID_AUDIO: u8 = 0xC0;
/// PAT/PMT 재전송 최대 간격 (0.1초).
const TABLE_INTERVAL: u64 = 9_000;
/// PCR이 DTS보다 앞서 도착하도록 두는 여유 (0.5초).
const PCR_LEAD: u64 = 45_000;
const TS_MASK: u64 = (1 << 33) - 1;
const AUD_NAL: [u8; 6] = [0, 0, 0, 1, 0x09, 0xF0];

/// `cc` 배열 인덱스: PID별 연속성 카운터.
const CC_PAT: usize = 0;
const CC_PMT: usize = 1;
const CC_VIDEO: usize = 2;
const CC_AUDIO: usize = 3;

pub struct Mux<W: Write> {
    out: W,
    audio: bool,
    cc: [u8; 4],
    last_tables: Option<u64>,
}

impl Mux<Vec<u8>> {
    pub(super) fn buffer(&mut self) -> &mut Vec<u8> {
        &mut self.out
    }
}
impl<W: Write> Mux<W> {
    pub fn new(out: W, audio: bool) -> Self {
        Self {
            out,
            audio,
            cc: [0; 4],
            last_tables: None,
        }
    }

    pub fn video(&mut self, annex_b: &[u8], dts: u64, pts: u64, key: bool) -> io::Result<()> {
        let mut es = Vec::with_capacity(annex_b.len() + AUD_NAL.len());
        if !starts_with_aud(annex_b) {
            es.extend_from_slice(&AUD_NAL);
        }
        es.extend_from_slice(annex_b);
        let pes = build_pes(SID_VIDEO, &es, pts, (pts != dts).then_some(dts))?;
        let mut buf = Vec::with_capacity(pes.len() / PAYLOAD * PACKET + 3 * PACKET);
        self.tables(dts, key, &mut buf);
        let pcr = dts.saturating_sub(PCR_LEAD) & TS_MASK;
        self.packetize(PID_VIDEO, CC_VIDEO, &pes, Some(pcr), key, &mut buf);
        self.out.write_all(&buf)
    }

    pub fn audio(&mut self, adts: &[u8], pts: u64) -> io::Result<()> {
        if !self.audio {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio stream not enabled",
            ));
        }
        let pes = build_pes(SID_AUDIO, adts, pts, None)?;
        let mut buf = Vec::with_capacity(pes.len() / PAYLOAD * PACKET + 3 * PACKET);
        self.tables(pts, false, &mut buf);
        self.packetize(PID_AUDIO, CC_AUDIO, &pes, None, false, &mut buf);
        self.out.write_all(&buf)
    }

    fn tables(&mut self, time: u64, force: bool, buf: &mut Vec<u8>) {
        let due = match self.last_tables {
            None => true,
            Some(last) => force || time.saturating_sub(last) >= TABLE_INTERVAL,
        };
        if !due {
            return;
        }
        self.last_tables = Some(time);
        self.psi(PID_PAT, CC_PAT, &pat_section(), buf);
        self.psi(PID_PMT, CC_PMT, &pmt_section(self.audio), buf);
    }

    fn next_cc(&mut self, slot: usize) -> u8 {
        let cc = self.cc[slot];
        self.cc[slot] = (cc + 1) & 0x0F;
        cc
    }

    fn psi(&mut self, pid: u16, slot: usize, section: &[u8], buf: &mut Vec<u8>) {
        let cc = self.next_cc(slot);
        let start = buf.len();
        buf.extend_from_slice(&[SYNC, 0x40 | (pid >> 8) as u8, pid as u8, 0x10 | cc, 0]);
        buf.extend_from_slice(section);
        buf.resize(start + PACKET, 0xFF);
    }

    fn packetize(
        &mut self,
        pid: u16,
        slot: usize,
        pes: &[u8],
        pcr: Option<u64>,
        rai: bool,
        buf: &mut Vec<u8>,
    ) {
        let mut off = 0;
        while off < pes.len() {
            let first = off == 0;
            let pcr_here = if first { pcr } else { None };
            let rai_here = first && rai;
            let af_min = match (pcr_here.is_some(), rai_here) {
                (true, _) => 8,
                (false, true) => 2,
                _ => 0,
            };
            let take = (pes.len() - off).min(PAYLOAD - af_min);
            // 페이로드가 모자라면 적응 필드를 늘려 스터핑한다.
            let af_total = PAYLOAD - take;
            let cc = self.next_cc(slot);
            buf.extend_from_slice(&[
                SYNC,
                (if first { 0x40 } else { 0 }) | (pid >> 8) as u8,
                pid as u8,
                (if af_total > 0 { 0x30 } else { 0x10 }) | cc,
            ]);
            if af_total > 0 {
                write_adaptation(af_total, pcr_here, rai_here, buf);
            }
            buf.extend_from_slice(&pes[off..off + take]);
            off += take;
        }
    }
}

/// `total` 바이트(길이 필드 포함)의 적응 필드를 쓴다.
fn write_adaptation(total: usize, pcr: Option<u64>, rai: bool, buf: &mut Vec<u8>) {
    buf.push((total - 1) as u8);
    if total == 1 {
        return;
    }
    buf.push(if rai { 0x40 } else { 0 } | if pcr.is_some() { 0x10 } else { 0 });
    let mut used = 2;
    if let Some(p) = pcr {
        buf.extend_from_slice(&[
            (p >> 25) as u8,
            (p >> 17) as u8,
            (p >> 9) as u8,
            (p >> 1) as u8,
            ((p & 1) << 7) as u8 | 0x7E,
            0,
        ]);
        used += 6;
    }
    buf.resize(buf.len() + total - used, 0xFF);
}

fn starts_with_aud(data: &[u8]) -> bool {
    let zeros = data.iter().take_while(|&&b| b == 0).count();
    zeros >= 2 && data.get(zeros) == Some(&1) && data.get(zeros + 1).is_some_and(|n| n & 0x1F == 9)
}

fn pes_timestamp(prefix: u8, ts: u64) -> [u8; 5] {
    let t = ts & TS_MASK;
    [
        (prefix << 4) | (((t >> 30) as u8 & 7) << 1) | 1,
        (t >> 22) as u8,
        (((t >> 15) as u8) << 1) | 1,
        (t >> 7) as u8,
        ((t as u8) << 1) | 1,
    ]
}

/// 비디오는 길이 0(무제한)을 허용하고, 오디오처럼 길이가 필요한 PES는 0xFFFF 초과 시 오류를 낸다.
fn build_pes(stream_id: u8, es: &[u8], pts: u64, dts: Option<u64>) -> io::Result<Vec<u8>> {
    let header_len: usize = if dts.is_some() { 10 } else { 5 };
    let body = 3 + header_len + es.len();
    let length = match (stream_id == SID_VIDEO, u16::try_from(body)) {
        (true, _) => 0,
        (false, Ok(n)) => n,
        (false, Err(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio PES payload too large",
            ));
        }
    };
    let mut pes = Vec::with_capacity(6 + body);
    pes.extend_from_slice(&[0, 0, 1, stream_id]);
    pes.extend_from_slice(&length.to_be_bytes());
    pes.extend_from_slice(&[
        0x80,
        if dts.is_some() { 0xC0 } else { 0x80 },
        header_len as u8,
    ]);
    pes.extend_from_slice(&pes_timestamp(if dts.is_some() { 3 } else { 2 }, pts));
    if let Some(d) = dts {
        pes.extend_from_slice(&pes_timestamp(1, d));
    }
    pes.extend_from_slice(es);
    Ok(pes)
}

fn crc32_mpeg(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn with_crc(mut section: Vec<u8>) -> Vec<u8> {
    let crc = crc32_mpeg(&section);
    section.extend_from_slice(&crc.to_be_bytes());
    section
}

fn pat_section() -> Vec<u8> {
    with_crc(vec![
        0x00,
        0xB0,
        0x0D,
        0x00,
        0x01,
        0xC1,
        0x00,
        0x00,
        0x00,
        0x01,
        0xE0 | (PID_PMT >> 8) as u8,
        PID_PMT as u8,
    ])
}

fn pmt_section(audio: bool) -> Vec<u8> {
    let length = 13 + 5 * (1 + usize::from(audio));
    let mut s = vec![
        0x02,
        0xB0 | (length >> 8) as u8,
        length as u8,
        0x00,
        0x01,
        0xC1,
        0x00,
        0x00,
        0xE0 | (PID_VIDEO >> 8) as u8,
        PID_VIDEO as u8,
        0xF0,
        0x00,
    ];
    s.extend_from_slice(&[
        STREAM_H264,
        0xE0 | (PID_VIDEO >> 8) as u8,
        PID_VIDEO as u8,
        0xF0,
        0x00,
    ]);
    if audio {
        s.extend_from_slice(&[
            STREAM_AAC,
            0xE0 | (PID_AUDIO >> 8) as u8,
            PID_AUDIO as u8,
            0xF0,
            0x00,
        ]);
    }
    with_crc(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid_of(p: &[u8]) -> u16 {
        (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])
    }

    fn mux_video(frames: &[(&[u8], u64, u64, bool)], audio: bool) -> Vec<u8> {
        let mut m = Mux::new(Vec::new(), audio);
        for &(d, dts, pts, key) in frames {
            m.video(d, dts, pts, key).unwrap();
        }
        m.out
    }

    /// 한 PID의 페이로드를 이어 붙인다.
    fn payload(ts: &[u8], pid: u16) -> Vec<u8> {
        let mut out = Vec::new();
        for p in ts.chunks(PACKET).filter(|p| pid_of(p) == pid) {
            let start = if p[3] & 0x20 != 0 {
                5 + p[4] as usize
            } else {
                4
            };
            out.extend_from_slice(&p[start..]);
        }
        out
    }

    #[test]
    fn crc_matches_known_pat() {
        let head = [
            0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xF0, 0x00,
        ];
        assert_eq!(crc32_mpeg(&head), 0x2AB1_04B2);
        assert_eq!(pat_section()[12..], 0x2AB1_04B2u32.to_be_bytes());
    }

    #[test]
    fn crc_of_whole_section_is_zero() {
        assert_eq!(crc32_mpeg(&pmt_section(true)), 0);
        assert_eq!(crc32_mpeg(&pmt_section(false)), 0);
    }

    #[test]
    fn pmt_section_length_matches() {
        for audio in [false, true] {
            let s = pmt_section(audio);
            assert_eq!(
                ((usize::from(s[1] & 0x0F) << 8) | usize::from(s[2])) + 3,
                s.len()
            );
        }
    }

    #[test]
    fn output_is_packet_aligned_with_sync() {
        let data = vec![0x65u8; 1000];
        let ts = mux_video(
            &[
                (&data, 3000, 6000, true),
                (&[0x41, 1, 2], 6000, 6000, false),
            ],
            false,
        );
        assert_eq!(ts.len() % PACKET, 0);
        assert!(ts.chunks(PACKET).all(|p| p[0] == SYNC));
    }

    #[test]
    fn starts_with_pat_and_pmt() {
        let ts = mux_video(&[(&[0, 0, 0, 1, 0x65, 1], 90_000, 90_000, true)], true);
        assert_eq!(pid_of(&ts[..PACKET]), PID_PAT);
        assert_eq!(pid_of(&ts[PACKET..]), PID_PMT);
        let pmt = pmt_section(true);
        assert_eq!(ts[PACKET + 5..PACKET + 5 + pmt.len()], pmt[..]);
    }

    #[test]
    fn video_pes_roundtrip_with_aud_pts_dts() {
        let nal: Vec<u8> = (0..700u32).map(|i| (i % 251) as u8 | 1).collect();
        let ts = mux_video(&[(&nal, 90_000, 93_600, true)], false);
        let pes = payload(&ts, PID_VIDEO);
        assert_eq!(pes[..4], [0, 0, 1, SID_VIDEO]);
        assert_eq!(pes[4..6], [0, 0]);
        assert_eq!(pes[7], 0xC0);
        assert_eq!(pes[8], 10);
        assert_eq!(pes[9] >> 4, 3);
        assert_eq!(pes[14] >> 4, 1);
        assert_eq!(pes[19..25], AUD_NAL);
        assert_eq!(pes[25..], nal[..]);
    }

    #[test]
    fn existing_aud_is_not_duplicated() {
        let data = [0, 0, 0, 1, 0x09, 0x10, 0, 0, 1, 0x65, 9];
        let ts = mux_video(&[(&data, 1, 1, true)], false);
        let pes = payload(&ts, PID_VIDEO);
        assert_eq!(pes[7], 0x80);
        assert_eq!(pes[14..], data[..]);
    }

    #[test]
    fn key_frame_has_rai_and_pcr() {
        let ts = mux_video(
            &[(&[0, 0, 0, 1, 0x65, 1, 2, 3], 100_000, 100_000, true)],
            false,
        );
        let p = &ts[2 * PACKET..3 * PACKET];
        assert_eq!(p[1] & 0x40, 0x40);
        assert_eq!(p[3] & 0x30, 0x30);
        assert_eq!(p[5], 0x50);
        let base = (u64::from(p[6]) << 25)
            | (u64::from(p[7]) << 17)
            | (u64::from(p[8]) << 9)
            | (u64::from(p[9]) << 1)
            | u64::from(p[10] >> 7);
        assert_eq!(base, 100_000 - PCR_LEAD);
    }

    #[test]
    fn small_payload_is_stuffed_with_adaptation_field() {
        let ts = mux_video(&[(&[0, 0, 0, 1, 0x41, 7], 9_000, 9_000, false)], false);
        let p = &ts[2 * PACKET..];
        assert_eq!(p.len(), PACKET);
        assert_eq!(p[3] & 0x30, 0x30);
        // PES 헤더 14 + AUD 6 + 데이터 6 = 26바이트, 나머지는 적응 필드.
        assert_eq!(p[4] as usize + 1, PAYLOAD - 26);
        assert_eq!(p[5] & 0x10, 0x10);
    }

    #[test]
    fn single_byte_adaptation_when_one_byte_short() {
        let mut m = Mux::new(Vec::new(), true);
        let mut buf = Vec::new();
        m.packetize(PID_AUDIO, CC_AUDIO, &[1u8; 183], None, false, &mut buf);
        assert_eq!(buf.len(), PACKET);
        assert_eq!(buf[3] & 0x30, 0x30);
        assert_eq!(buf[4], 0);
        assert_eq!(buf[5..], [1u8; 183]);
    }

    #[test]
    fn exact_fit_has_no_adaptation_field() {
        let mut m = Mux::new(Vec::new(), true);
        let mut buf = Vec::new();
        m.packetize(PID_AUDIO, CC_AUDIO, &[1u8; 184], None, false, &mut buf);
        assert_eq!(buf.len(), PACKET);
        assert_eq!(buf[3] & 0x30, 0x10);
    }

    #[test]
    fn continuity_counters_increment_per_pid() {
        let data = vec![0x41u8; 2000];
        let ts = mux_video(
            &[(&data, 1000, 1000, true), (&data, 4000, 4000, false)],
            false,
        );
        let mut expect = std::collections::HashMap::new();
        for p in ts.chunks(PACKET) {
            let e = expect.entry(pid_of(p)).or_insert(0u8);
            assert_eq!(p[3] & 0x0F, *e, "pid {}", pid_of(p));
            *e = (*e + 1) & 0x0F;
        }
        assert_eq!(expect.len(), 3);
        assert!(payload(&ts, PID_VIDEO).len() > 4000);
    }

    #[test]
    fn tables_repeat_on_key_frames_and_after_interval() {
        let tiny = [0, 0, 0, 1, 0x41, 1];
        let ts = mux_video(
            &[
                (&tiny, 0, 0, true),
                (&tiny, 3000, 3000, false),
                (&tiny, 9000, 9000, false),
                (&tiny, 9500, 9500, true),
            ],
            false,
        );
        let pats = ts.chunks(PACKET).filter(|p| pid_of(p) == PID_PAT).count();
        assert_eq!(pats, 3);
    }

    #[test]
    fn audio_pes_has_length_and_pts() {
        let adts = vec![0xFFu8, 0xF1, 0x50, 0x80, 0x01, 0x00, 0xFC, 1, 2, 3];
        let mut m = Mux::new(Vec::new(), true);
        m.audio(&adts, 90_000).unwrap();
        let pes = payload(&m.out, PID_AUDIO);
        assert_eq!(pes[..4], [0, 0, 1, SID_AUDIO]);
        assert_eq!(
            usize::from(u16::from_be_bytes([pes[4], pes[5]])),
            pes.len() - 6
        );
        assert_eq!(pes[7], 0x80);
        assert_eq!(pes[14..], adts[..]);
        assert_eq!(pid_of(&m.out[..PACKET]), PID_PAT);
    }

    #[test]
    fn audio_rejected_when_disabled_or_oversize() {
        let mut m = Mux::new(Vec::new(), false);
        assert!(m.audio(&[1], 0).is_err());
        let mut m = Mux::new(Vec::new(), true);
        assert!(m.audio(&vec![0u8; 70_000], 0).is_err());
        assert!(m.out.is_empty());
    }

    #[test]
    fn timestamp_encoding_roundtrips() {
        let b = pes_timestamp(2, 0x1_2345_6789);
        let ts = (u64::from(b[0] >> 1 & 7) << 30)
            | (u64::from(b[1]) << 22)
            | (u64::from(b[2] >> 1) << 15)
            | (u64::from(b[3]) << 7)
            | u64::from(b[4] >> 1);
        assert_eq!(ts, 0x1_2345_6789);
        assert_eq!(b[0] >> 4, 2);
        assert!(b[0] & 1 == 1 && b[2] & 1 == 1 && b[4] & 1 == 1);
    }
}
