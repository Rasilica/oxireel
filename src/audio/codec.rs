//! Native AAC encoding and MP4 muxing.

use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use crate::mp4::Audio;
use ruaac::{AacEncoder, EncoderOptions};

const FRAME: usize = 1024;
const MAX_PACKETS: usize = 1_000_000;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn encode_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("AAC encoder: {error}"))
}

// The caller passes an output in video::publish's private auto-cleaned directory.
struct PacketFile(PathBuf);
impl Drop for PacketFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn mux(video: &Path, pcm: impl Read, output: &Path, kbps: u32) -> io::Result<()> {
    if !(64..=256).contains(&kbps) {
        return Err(invalid("AAC bitrate must be 64..=256 kbps"));
    }
    let path = output.with_extension("aac");
    let file = File::create_new(&path)?;
    let _cleanup = PacketFile(path.clone());
    let mut packets = BufWriter::new(file);
    let audio = encode_pcm(&mut BufReader::new(pcm), &mut packets, kbps)?;
    packets.flush()?;
    drop(packets);
    crate::mp4::remux::replace_audio(video, output, &mut File::open(&path)?, &audio)
}

fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(name);
    out.extend_from_slice(body);
    out
}

pub(crate) fn sample_entry(asc: &[u8], bitrate: u32) -> Vec<u8> {
    // MPEG-4 ES, DecoderConfig, DecoderSpecificInfo and SLConfig descriptors.
    let mut decoder = vec![0x40, 0x15, 0, 0, 0];
    decoder.extend_from_slice(&bitrate.to_be_bytes());
    decoder.extend_from_slice(&bitrate.to_be_bytes());
    decoder.extend_from_slice(&[5, asc.len() as u8]);
    decoder.extend_from_slice(asc);
    let mut es = vec![0, 1, 0, 4, decoder.len() as u8];
    es.extend_from_slice(&decoder);
    es.extend_from_slice(&[6, 1, 2]);
    let mut esds = vec![0; 4];
    esds.extend_from_slice(&[3, es.len() as u8]);
    esds.extend_from_slice(&es);
    let mut entry = vec![0; 28];
    entry[6..8].copy_from_slice(&1u16.to_be_bytes());
    entry[16..18].copy_from_slice(&2u16.to_be_bytes());
    entry[18..20].copy_from_slice(&16u16.to_be_bytes());
    entry[24..28].copy_from_slice(&(48_000u32 << 16).to_be_bytes());
    entry.extend(atom(b"esds", &esds));
    atom(b"mp4a", &entry)
}

fn write_packet(
    out: &mut impl Write,
    packet: &[u8],
    samples: &mut Vec<(u64, u32)>,
    offset: &mut u64,
) -> io::Result<()> {
    if samples.len() >= MAX_PACKETS || packet.is_empty() {
        return Err(invalid("invalid or excessive AAC packets"));
    }
    let size = u32::try_from(packet.len()).map_err(|_| invalid("AAC packet too large"))?;
    let end = offset
        .checked_add(u64::from(size))
        .ok_or_else(|| invalid("AAC offset overflow"))?;
    out.write_all(packet)?;
    samples.push((*offset, size));
    *offset = end;
    Ok(())
}

pub(super) fn encode_pcm(
    input: &mut impl Read,
    out: &mut impl Write,
    kbps: u32,
) -> io::Result<Audio> {
    if !(64..=256).contains(&kbps) {
        return Err(invalid("AAC bitrate must be 64..=256 kbps"));
    }
    let bitrate = kbps * 1000;
    let mut encoder =
        AacEncoder::new(&EncoderOptions::new(48_000, 2).bitrate(bitrate)).map_err(encode_error)?;
    let asc = encoder.config().to_bytes();
    let mut bytes = [0u8; FRAME * 4];
    let mut planar = vec![0.0f32; FRAME * 2];
    let mut packet = Vec::new();
    let mut samples = Vec::new();
    let mut offset = 0u64;
    let mut frames = 0u64;
    loop {
        let mut used = 0;
        while used < bytes.len() {
            match input.read(&mut bytes[used..]) {
                Ok(0) => break,
                Ok(n) => used += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if used == 0 {
            break;
        }
        if used % 4 != 0 {
            return Err(invalid("PCM must contain complete stereo s16le frames"));
        }
        let n = used / 4;
        frames += n as u64;
        // One priming packet plus the input's rounded-up packet count.
        if frames.div_ceil(FRAME as u64) + 1 > MAX_PACKETS as u64 {
            return Err(invalid("too many AAC packets"));
        }
        for (i, sample) in bytes[..used].as_chunks::<4>().0.iter().enumerate() {
            planar[i] = f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32768.0;
            planar[n + i] = f32::from(i16::from_le_bytes([sample[2], sample[3]])) / 32768.0;
        }
        if encoder
            .encode(&planar[..n * 2], &mut packet)
            .map_err(encode_error)?
        {
            write_packet(out, &packet, &mut samples, &mut offset)?;
        }
    }
    if frames == 0 {
        return Err(invalid("empty PCM"));
    }
    while encoder.finish(&mut packet).map_err(encode_error)? {
        write_packet(out, &packet, &mut samples, &mut offset)?;
    }
    let priming = encoder.priming() as u32;
    let total = u64::from(priming) + frames;
    let count = samples.len();
    if count == 0 || total.div_ceil(FRAME as u64) != count as u64 {
        return Err(io::Error::other(
            "AAC encoder produced inconsistent duration",
        ));
    }
    let last = (total - (count as u64 - 1) * FRAME as u64) as u32;
    let mut runs = Vec::new();
    if last == FRAME as u32 {
        runs.push((count as u32, last));
    } else {
        if count > 1 {
            runs.push(((count - 1) as u32, FRAME as u32));
        }
        runs.push((1, last));
    }
    Ok(Audio {
        entry: sample_entry(&asc, bitrate),
        asc,
        samples,
        runs,
        scale: 48_000,
        priming,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn encodes_exact_duration_and_packet_offsets() {
        for frames in [1usize, 1024, 1025, 2400] {
            let pcm = vec![0; frames * 4];
            let mut packets = Cursor::new(Vec::new());
            let audio = encode_pcm(&mut Cursor::new(pcm), &mut packets, 192).unwrap();
            let duration: u64 = audio
                .runs
                .iter()
                .map(|&(n, d)| u64::from(n) * u64::from(d))
                .sum();
            assert_eq!(duration - u64::from(audio.priming), frames as u64);
            assert_eq!(audio.scale, 48_000);
            assert_eq!(audio.asc, [0x11, 0x90]);
            let mut offset = 0;
            for &(start, size) in &audio.samples {
                assert_eq!(start, offset);
                assert!(size > 0);
                offset += u64::from(size);
            }
            assert_eq!(offset, packets.get_ref().len() as u64);
            let mut decoded = Vec::new();
            crate::audio::aac::decode(&mut Cursor::new(packets.into_inner()), &audio, &mut decoded)
                .unwrap();
            assert_eq!(decoded.len(), frames * 4);
        }
    }

    #[test]
    fn builds_aac_sample_entry_with_es_descriptors() {
        let entry = sample_entry(&[0x11, 0x90], 192_000);
        assert_eq!(
            u32::from_be_bytes(entry[..4].try_into().unwrap()) as usize,
            entry.len()
        );
        assert_eq!(&entry[4..8], b"mp4a");
        assert_eq!(&entry[24..28], &[0, 2, 0, 16]);
        assert_eq!(&entry[32..36], &(48_000u32 << 16).to_be_bytes());
        assert_eq!(&entry[40..44], b"esds");
        assert!(entry.windows(4).any(|bytes| bytes == [5, 2, 0x11, 0x90]));
        assert!(entry.ends_with(&[6, 1, 2]));
    }

    #[test]
    fn rejects_invalid_pcm_and_bitrate() {
        for pcm in [vec![], vec![0], vec![0; 3], vec![0; 5]] {
            assert!(encode_pcm(&mut Cursor::new(pcm), &mut Vec::new(), 192).is_err());
        }
        for kbps in [0, 63, 257, u32::MAX] {
            assert!(encode_pcm(&mut Cursor::new(vec![0; 4]), &mut Vec::new(), kbps).is_err());
        }
    }
}
