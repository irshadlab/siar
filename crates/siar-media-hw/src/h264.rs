//! H.264 bitstream plumbing shared by every hardware backend.
//!
//! Wire convention for this application: **Annex B, with SPS and PPS in-band before every IDR
//! frame**. The platforms disagree:
//!
//! | platform | produces / consumes |
//! |---|---|
//! | VideoToolbox | AVCC (length-prefixed) frames; SPS/PPS only in the `CMFormatDescription` |
//! | Media Foundation | Annex B; SPS/PPS usually in-band on the first frame only |
//! | VA-API (`cros-codecs`) | Annex B; SPS/PPS emitted per its own cadence |
//!
//! A receiver that joins mid-stream (or lost a keyframe) needs parameter sets with every IDR,
//! so backends convert at their boundary with the functions here and call
//! [`ensure_parameter_sets_before_idr`].
//!
//! Everything here parses **untrusted** bytes (the peer's video): no panics, every length bounds-
//! checked, output sizes bounded by input size.

use std::fmt;

pub const NAL_SLICE_NON_IDR: u8 = 1;
pub const NAL_SLICE_IDR: u8 = 5;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;

const START_CODE: [u8; 4] = [0, 0, 0, 1];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum H264Error {
    /// A length prefix points past the end of the buffer, or is zero.
    BadLength,
    /// The AVCC length-field width must be 1, 2 or 4 bytes.
    BadLengthSize(usize),
    /// `avcC` record shorter than its own fields claim.
    BadConfigRecord,
}

impl fmt::Display for H264Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            H264Error::BadLength => f.write_str("NAL length prefix is zero or exceeds the buffer"),
            H264Error::BadLengthSize(n) => write!(f, "unsupported NAL length-field size {n}"),
            H264Error::BadConfigRecord => f.write_str("avcC configuration record is truncated"),
        }
    }
}

impl std::error::Error for H264Error {}

pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1f)
}

/// Splits an Annex B buffer into NAL units (without start codes). Accepts 3- and 4-byte start
/// codes, tolerates leading/trailing zero bytes, skips empty units, never panics.
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    // positions of the byte after each 00 00 01
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        // trailing_zero_8bits and the leading zero of a following 4-byte start code
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            out.push(&data[s..end]);
        }
    }
    out
}

/// True when the Annex B access unit contains an IDR slice (a real random-access point).
pub fn is_idr(annexb: &[u8]) -> bool {
    split_annexb(annexb).iter().any(|n| nal_type(n) == Some(NAL_SLICE_IDR))
}

/// Annex B → AVCC with a `length_size`-byte big-endian length before each NAL.
pub fn annexb_to_avcc(annexb: &[u8], length_size: usize) -> Result<Vec<u8>, H264Error> {
    if !matches!(length_size, 1 | 2 | 4) {
        return Err(H264Error::BadLengthSize(length_size));
    }
    let max = if length_size == 4 { u32::MAX as usize } else { (1usize << (8 * length_size)) - 1 };
    let mut out = Vec::with_capacity(annexb.len());
    for nal in split_annexb(annexb) {
        if nal.len() > max {
            return Err(H264Error::BadLength);
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes()[4 - length_size..]);
        out.extend_from_slice(nal);
    }
    Ok(out)
}

/// AVCC → Annex B (4-byte start codes). Fails on a zero or overlong length rather than guessing.
pub fn avcc_to_annexb(avcc: &[u8], length_size: usize) -> Result<Vec<u8>, H264Error> {
    if !matches!(length_size, 1 | 2 | 4) {
        return Err(H264Error::BadLengthSize(length_size));
    }
    let mut out = Vec::with_capacity(avcc.len() + 16);
    let mut rest = avcc;
    while !rest.is_empty() {
        if rest.len() < length_size {
            return Err(H264Error::BadLength);
        }
        let (len_bytes, tail) = rest.split_at(length_size);
        let len = len_bytes.iter().fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        if len == 0 || len > tail.len() {
            return Err(H264Error::BadLength);
        }
        let (nal, next) = tail.split_at(len);
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
        rest = next;
    }
    Ok(out)
}

/// SPS and PPS NAL units found in an Annex B buffer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParameterSets {
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl ParameterSets {
    pub fn is_complete(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    pub fn from_annexb(annexb: &[u8]) -> Self {
        let mut p = Self::default();
        for nal in split_annexb(annexb) {
            match nal_type(nal) {
                Some(NAL_SPS) => p.sps.push(nal.to_vec()),
                Some(NAL_PPS) => p.pps.push(nal.to_vec()),
                _ => {}
            }
        }
        p
    }

    /// Parses an `avcC` (AVCDecoderConfigurationRecord), the form VideoToolbox exposes its
    /// parameter sets in. Returns the sets and the NAL length-field size the stream uses.
    pub fn from_avcc_record(record: &[u8]) -> Result<(Self, usize), H264Error> {
        // [0]=version [1..4]=profile/compat/level [4]=0xFC|(lengthSize-1) [5]=0xE0|numSPS
        if record.len() < 7 || record[0] != 1 {
            return Err(H264Error::BadConfigRecord);
        }
        let length_size = usize::from(record[4] & 0b11) + 1;
        let mut p = Self::default();
        let mut pos = 5;
        let n_sps = usize::from(record[pos] & 0x1f);
        pos += 1;
        for _ in 0..n_sps {
            p.sps.push(read_u16_prefixed(record, &mut pos)?);
        }
        let n_pps = usize::from(*record.get(pos).ok_or(H264Error::BadConfigRecord)?);
        pos += 1;
        for _ in 0..n_pps {
            p.pps.push(read_u16_prefixed(record, &mut pos)?);
        }
        Ok((p, length_size))
    }

    fn to_annexb(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for n in self.sps.iter().chain(&self.pps) {
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(n);
        }
        out
    }
}

fn read_u16_prefixed(buf: &[u8], pos: &mut usize) -> Result<Vec<u8>, H264Error> {
    let len_end = pos.checked_add(2).ok_or(H264Error::BadConfigRecord)?;
    let len_bytes = buf.get(*pos..len_end).ok_or(H264Error::BadConfigRecord)?;
    let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
    let end = len_end.checked_add(len).ok_or(H264Error::BadConfigRecord)?;
    let nal = buf.get(len_end..end).ok_or(H264Error::BadConfigRecord)?;
    *pos = end;
    Ok(nal.to_vec())
}

/// Returns `annexb` such that, if it is an IDR access unit, SPS and PPS precede it. If the frame
/// already carries both, it is returned unchanged; otherwise `fallback` (parameter sets the
/// backend learned from its format description / first frame) is prepended. Non-IDR frames are
/// never touched.
pub fn ensure_parameter_sets_before_idr(annexb: &[u8], fallback: &ParameterSets) -> Vec<u8> {
    if !is_idr(annexb) {
        return annexb.to_vec();
    }
    let present = ParameterSets::from_annexb(annexb);
    if present.is_complete() || !fallback.is_complete() {
        return annexb.to_vec();
    }
    let mut out = fallback.to_annexb();
    out.extend_from_slice(annexb);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(t: u8, n: usize) -> Vec<u8> {
        let mut v = vec![0x60 | t];
        v.extend((0..n).map(|i| (i as u8) | 0x80)); // no 0x00 so no accidental start codes
        v
    }
    fn annexb(nals: &[Vec<u8>], four: bool) -> Vec<u8> {
        let mut out = Vec::new();
        for n in nals {
            out.extend_from_slice(if four { &[0, 0, 0, 1][..] } else { &[0, 0, 1][..] });
            out.extend_from_slice(n);
        }
        out
    }

    #[test]
    fn split_handles_three_and_four_byte_start_codes_and_trailing_zeros() {
        let (a, b, c) = (nal(7, 5), nal(8, 3), nal(5, 40));
        let mut buf = annexb(std::slice::from_ref(&a), true);
        buf.extend(annexb(std::slice::from_ref(&b), false));
        buf.extend(annexb(std::slice::from_ref(&c), true));
        buf.extend([0, 0, 0]); // trailing_zero_8bits
        assert_eq!(split_annexb(&buf), vec![&a[..], &b[..], &c[..]]);
    }

    #[test]
    fn split_never_panics_on_garbage() {
        let mut x = 0xC0FF_EE12_3456_789Au64;
        for len in 0..600usize {
            let b: Vec<u8> = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x as u8) % 3 // lots of zeros and ones: worst case for start-code scanning
                })
                .collect();
            let _ = split_annexb(&b);
            let _ = is_idr(&b);
            let _ = avcc_to_annexb(&b, 4);
            let _ = ParameterSets::from_avcc_record(&b);
        }
    }

    #[test]
    fn annexb_avcc_roundtrip_for_every_length_size() {
        let nals = vec![nal(7, 9), nal(8, 4), nal(5, 200)];
        let ab = annexb(&nals, true);
        for ls in [1usize, 2, 4] {
            let avcc = annexb_to_avcc(&ab, ls).unwrap();
            assert_eq!(avcc_to_annexb(&avcc, ls).unwrap(), ab, "length size {ls}");
        }
        assert_eq!(annexb_to_avcc(&ab, 3), Err(H264Error::BadLengthSize(3)));
        // a NAL too long for a 1-byte length field is refused, not truncated
        assert_eq!(annexb_to_avcc(&annexb(&[nal(5, 300)], true), 1), Err(H264Error::BadLength));
    }

    #[test]
    fn avcc_with_bad_lengths_is_rejected() {
        assert_eq!(avcc_to_annexb(&[0, 0, 0, 5, 1, 2], 4), Err(H264Error::BadLength)); // overruns
        assert_eq!(avcc_to_annexb(&[0, 0, 0, 0], 4), Err(H264Error::BadLength)); // zero length
        assert_eq!(avcc_to_annexb(&[0, 0], 4), Err(H264Error::BadLength)); // truncated prefix
        assert_eq!(avcc_to_annexb(&[], 4), Ok(vec![]));
    }

    #[test]
    fn idr_detection() {
        assert!(is_idr(&annexb(&[nal(7, 4), nal(8, 4), nal(5, 10)], true)));
        assert!(!is_idr(&annexb(&[nal(1, 10)], true)));
        assert!(!is_idr(&[]));
    }

    #[test]
    fn avcc_record_parses_sets_and_length_size() {
        let (sps, pps) = (nal(7, 6), nal(8, 2));
        let mut rec = vec![1, 66, 0, 30, 0xFC | 3, 0xE0 | 1];
        rec.extend((sps.len() as u16).to_be_bytes());
        rec.extend(&sps);
        rec.push(1);
        rec.extend((pps.len() as u16).to_be_bytes());
        rec.extend(&pps);
        let (p, ls) = ParameterSets::from_avcc_record(&rec).unwrap();
        assert_eq!((p.sps, p.pps, ls), (vec![sps], vec![pps], 4));
        // every truncation is an error, never a panic
        for cut in 0..rec.len() {
            let _ = ParameterSets::from_avcc_record(&rec[..cut]);
        }
        assert!(ParameterSets::from_avcc_record(&rec[..rec.len() - 1]).is_err());
        assert!(ParameterSets::from_avcc_record(&[2, 0, 0, 0, 0xFF, 0xE0, 0]).is_err()); // version
    }

    #[test]
    fn idr_without_parameter_sets_gets_them_prepended_and_others_are_untouched() {
        let fallback = ParameterSets { sps: vec![nal(7, 6)], pps: vec![nal(8, 2)] };
        let bare_idr = annexb(&[nal(5, 30)], true);
        let fixed = ensure_parameter_sets_before_idr(&bare_idr, &fallback);
        let kinds: Vec<_> = split_annexb(&fixed).iter().map(|n| nal_type(n).unwrap()).collect();
        assert_eq!(kinds, vec![NAL_SPS, NAL_PPS, NAL_SLICE_IDR]);

        let already = annexb(&[nal(7, 6), nal(8, 2), nal(5, 30)], true);
        assert_eq!(ensure_parameter_sets_before_idr(&already, &fallback), already);

        let p_frame = annexb(&[nal(1, 30)], true);
        assert_eq!(ensure_parameter_sets_before_idr(&p_frame, &fallback), p_frame);

        // nothing to prepend: unchanged rather than invented
        assert_eq!(ensure_parameter_sets_before_idr(&bare_idr, &ParameterSets::default()), bare_idr);
    }
}
