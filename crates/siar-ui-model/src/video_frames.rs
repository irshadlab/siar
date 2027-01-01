//! The latest remote video frame, handed from the daemon to the window.
//!
//! One I420 frame per file, replaced by rename so a reader sees a whole frame
//! or the previous one, never a torn mix. In `XDG_RUNTIME_DIR` the file lives
//! in memory. This is one copy per frame, not a zero-copy surface.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 4] = b"SVF1";
const HEADER: usize = 20;
const MAX_SIDE: u32 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Increases with every frame: skip redraws when it hasn't changed.
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    /// Y, then U, then V (4:2:0).
    pub i420: Vec<u8>,
}

fn plane_len(width: u32, height: u32) -> usize {
    let (w, h) = (width as usize, height as usize);
    w * h + 2 * (w.div_ceil(2) * h.div_ceil(2))
}

pub struct FrameWriter {
    path: PathBuf,
    tmp: PathBuf,
    sequence: u64,
}

impl FrameWriter {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            tmp: path.with_extension("tmp"),
            sequence: 0,
        }
    }

    pub fn write(&mut self, width: u32, height: u32, planes: [&[u8]; 3]) -> io::Result<()> {
        if planes.iter().map(|p| p.len()).sum::<usize>() != plane_len(width, height) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.sequence += 1;
        let mut header = [0u8; HEADER];
        header[..4].copy_from_slice(MAGIC);
        header[4..8].copy_from_slice(&width.to_le_bytes());
        header[8..12].copy_from_slice(&height.to_le_bytes());
        header[12..].copy_from_slice(&self.sequence.to_le_bytes());
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&self.tmp)?;
        file.write_all(&header)?;
        for plane in planes {
            file.write_all(plane)?;
        }
        fs::rename(&self.tmp, &self.path)
    }
}

/// `None` when there is no frame (or the file isn't one).
pub fn read(path: &Path) -> Option<Frame> {
    let mut bytes = fs::read(path).ok()?;
    if bytes.len() < HEADER || &bytes[..4] != MAGIC {
        return None;
    }
    let word =
        |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let (width, height) = (word(4), word(8));
    let sequence = u64::from(word(12)) | u64::from(word(16)) << 32;
    if width > MAX_SIDE || height > MAX_SIDE || bytes.len() - HEADER != plane_len(width, height) {
        return None;
    }
    bytes.drain(..HEADER);
    Some(Frame {
        sequence,
        width,
        height,
        i420: bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_round_trips_and_wrong_sizes_are_refused() {
        let path = std::env::temp_dir().join(format!("siar-vf-{}", std::process::id()));
        let mut w = FrameWriter::new(&path);
        assert!(w.write(4, 2, [&[1; 8], &[2; 2], &[3; 1]]).is_err());
        w.write(4, 2, [&[1; 8], &[2; 2], &[3; 2]]).unwrap();
        let f = read(&path).unwrap();
        assert_eq!((f.sequence, f.width, f.height, f.i420.len()), (1, 4, 2, 12));
        fs::write(&path, b"junk").unwrap();
        assert_eq!(read(&path), None);
        let _ = fs::remove_file(&path);
    }
}
