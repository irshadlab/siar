//! `SVM1` voice-message container (Part 26): the bytes that travel as an encrypted attachment.
//!
//! This crate is deliberately *only* the container: parse, serialize, bounds. It has no codec,
//! no DSP and no audio-device dependency, so the daemon (which never plays audio) can validate a
//! voice message before sending it and before handing a received one to a client, without
//! linking `libopus`/`cpal`. Recording and decoding live in `siar-media-audio`.
//!
//! The container is parsed from **untrusted peers**: every length is bounded and nothing here
//! panics or allocates more than the input justifies (see the tests: every truncation of a valid
//! message, random bytes, hostile headers).
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! "SVM1" | ver u8=1 | codec u8=1 (Opus) | rate u32 | channels u8 | frame u16 | pre_skip u16
//!        | samples u64 (valid, per channel, after pre-skip) | wave_len u8 | wave[wave_len]
//!        | packets u32 | { len u16 | bytes }*
//! ```
//!
//! Not encrypted here: the attachment layer (`siar-crypto::encrypt_attachment`) wraps it.

pub const MAGIC: &[u8; 4] = b"SVM1";
pub const VERSION: u8 = 1;
pub const CODEC_OPUS: u8 = 1;
pub const SAMPLE_RATE: u32 = 48_000;
/// One Opus frame at 48 kHz mono: 20 ms.
pub const FRAME_SAMPLES: usize = 960;
/// 10 minutes at 20 ms frames.
pub const MAX_PACKETS: u32 = 30_000;
/// Opus's own packet ceiling.
pub const MAX_PACKET_BYTES: usize = 1_275;
pub const MAX_WAVEFORM: usize = 128;
pub const DEFAULT_WAVEFORM: usize = 64;
/// Hard ceiling on a serialized container: header + waveform + `MAX_PACKETS` full-size packets
/// with their 2-byte lengths. Anything larger cannot be valid, so a downloader can refuse
/// before fetching.
pub const MAX_CONTAINER_BYTES: usize =
    24 + MAX_WAVEFORM + 4 + MAX_PACKETS as usize * (MAX_PACKET_BYTES + 2);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VoiceMessageError {
    #[error("not a voice message (bad magic)")]
    BadMagic,
    #[error("unsupported voice message version {0} / codec {1}")]
    Unsupported(u8, u8),
    #[error("voice message is malformed: {0}")]
    Malformed(&'static str),
    #[error("voice message exceeds the {0}-packet limit")]
    TooLong(u32),
}

/// A finished, encoded voice message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceMessage {
    pub sample_rate: u32,
    pub pre_skip: u16,
    /// Valid decoded samples (mono, after pre-skip).
    pub samples: u64,
    pub waveform: Vec<u8>,
    pub packets: Vec<Vec<u8>>,
}

impl VoiceMessage {
    pub fn duration_ms(&self) -> u64 {
        self.samples * 1000 / u64::from(self.sample_rate.max(1))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(32 + self.waveform.len() + self.packets.iter().map(|p| p.len() + 2).sum::<usize>());
        o.extend_from_slice(MAGIC);
        o.push(VERSION);
        o.push(CODEC_OPUS);
        o.extend_from_slice(&self.sample_rate.to_le_bytes());
        o.push(1); // mono
        o.extend_from_slice(&(FRAME_SAMPLES as u16).to_le_bytes());
        o.extend_from_slice(&self.pre_skip.to_le_bytes());
        o.extend_from_slice(&self.samples.to_le_bytes());
        o.push(self.waveform.len().min(MAX_WAVEFORM) as u8);
        o.extend_from_slice(&self.waveform[..self.waveform.len().min(MAX_WAVEFORM)]);
        o.extend_from_slice(&(self.packets.len() as u32).to_le_bytes());
        for p in &self.packets {
            o.extend_from_slice(&(p.len() as u16).to_le_bytes());
            o.extend_from_slice(p);
        }
        o
    }

    /// Parses untrusted bytes. Never panics, never allocates more than the input justifies.
    pub fn from_bytes(b: &[u8]) -> Result<Self, VoiceMessageError> {
        let mut r = Reader(b);
        if r.take(4)? != MAGIC {
            return Err(VoiceMessageError::BadMagic);
        }
        let (ver, codec) = (r.u8()?, r.u8()?);
        if ver != VERSION || codec != CODEC_OPUS {
            return Err(VoiceMessageError::Unsupported(ver, codec));
        }
        let sample_rate = r.u32()?;
        if sample_rate != SAMPLE_RATE {
            return Err(VoiceMessageError::Malformed("sample rate must be 48000"));
        }
        if r.u8()? != 1 {
            return Err(VoiceMessageError::Malformed("only mono is supported"));
        }
        if usize::from(r.u16()?) != FRAME_SAMPLES {
            return Err(VoiceMessageError::Malformed("frame size must be 960"));
        }
        let pre_skip = r.u16()?;
        let samples = r.u64()?;
        let wave_len = usize::from(r.u8()?);
        if wave_len > MAX_WAVEFORM {
            return Err(VoiceMessageError::Malformed("waveform too long"));
        }
        let waveform = r.take(wave_len)?.to_vec();
        let count = r.u32()?;
        if count > MAX_PACKETS {
            return Err(VoiceMessageError::TooLong(MAX_PACKETS));
        }
        // each packet needs at least 3 bytes (len + 1): reject counts the input cannot hold
        if (count as usize).saturating_mul(3) > r.0.len() {
            return Err(VoiceMessageError::Malformed("packet count exceeds data"));
        }
        let mut packets = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let len = usize::from(r.u16()?);
            if len == 0 || len > MAX_PACKET_BYTES {
                return Err(VoiceMessageError::Malformed("bad packet length"));
            }
            packets.push(r.take(len)?.to_vec());
        }
        if !r.0.is_empty() {
            return Err(VoiceMessageError::Malformed("trailing bytes"));
        }
        let max_samples = u64::from(count) * FRAME_SAMPLES as u64;
        if samples > max_samples {
            return Err(VoiceMessageError::Malformed("sample count exceeds packets"));
        }
        Ok(Self { sample_rate, pre_skip, samples, waveform, packets })
    }
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], VoiceMessageError> {
        if self.0.len() < n {
            return Err(VoiceMessageError::Malformed("truncated"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, VoiceMessageError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, VoiceMessageError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, VoiceMessageError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, VoiceMessageError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn sample(packets: usize) -> VoiceMessage {
        VoiceMessage {
            sample_rate: SAMPLE_RATE,
            pre_skip: 312,
            samples: (packets * FRAME_SAMPLES) as u64 - 312,
            waveform: (0..DEFAULT_WAVEFORM as u8).collect(),
            packets: (0..packets).map(|i| vec![(i % 251) as u8 + 1; 40 + i % 7]).collect(),
        }
    }

    #[test]
    fn roundtrip() {
        let m = sample(50);
        assert_eq!(VoiceMessage::from_bytes(&m.to_bytes()).unwrap(), m);
        assert_eq!(m.duration_ms(), (50 * 960 - 312) as u64 * 1000 / 48_000);
    }

    #[test]
    fn every_truncation_is_rejected_without_panic() {
        let bytes = sample(5).to_bytes();
        for cut in 0..bytes.len() {
            assert!(VoiceMessage::from_bytes(&bytes[..cut]).is_err(), "prefix {cut} accepted");
        }
    }

    #[test]
    fn hostile_headers_are_rejected() {
        let good = sample(3).to_bytes();
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(VoiceMessage::from_bytes(&trailing).is_err());
        let mut bad_magic = good.clone();
        bad_magic[0] ^= 0xff;
        assert_eq!(VoiceMessage::from_bytes(&bad_magic), Err(VoiceMessageError::BadMagic));
        let header = 4 + 2 + 4 + 1 + 2 + 2 + 8; // wave_len byte follows
        let mut huge = good[..header + 1 + usize::from(good[header])].to_vec();
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(VoiceMessage::from_bytes(&huge), Err(VoiceMessageError::TooLong(MAX_PACKETS)));
        // more samples claimed than packets can hold
        let mut m = sample(3);
        m.samples = 3 * FRAME_SAMPLES as u64 + 1;
        assert!(VoiceMessage::from_bytes(&m.to_bytes()).is_err());
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for len in 0..400usize {
            let b: Vec<u8> = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            let _ = VoiceMessage::from_bytes(&b);
            let mut with_magic = MAGIC.to_vec();
            with_magic.extend(&b);
            let _ = VoiceMessage::from_bytes(&with_magic);
        }
    }

    #[test]
    fn the_size_ceiling_really_bounds_a_valid_container() {
        // the biggest legal message: MAX_PACKETS packets of MAX_PACKET_BYTES, max waveform
        let m = VoiceMessage {
            sample_rate: SAMPLE_RATE,
            pre_skip: 0,
            samples: u64::from(MAX_PACKETS) * FRAME_SAMPLES as u64,
            waveform: vec![1; MAX_WAVEFORM],
            packets: vec![vec![1; MAX_PACKET_BYTES]; MAX_PACKETS as usize],
        };
        let bytes = m.to_bytes();
        assert!(bytes.len() <= MAX_CONTAINER_BYTES, "{} > {}", bytes.len(), MAX_CONTAINER_BYTES);
        assert!(VoiceMessage::from_bytes(&bytes).is_ok());
    }
}
