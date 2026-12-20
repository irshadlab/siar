//! Centre-crop to the target aspect ratio, then SIMD-resize each plane to the exact target size.
//! The encoder rejects any other size, so this is what makes "whatever the camera has" usable.

use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

use crate::convert::I420Image;
use crate::error::CameraError;

pub struct Scaler {
    resizer: Resizer,
    options: ResizeOptions,
}

impl Default for Scaler {
    fn default() -> Self {
        Self {
            resizer: Resizer::new(),
            options: ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)),
        }
    }
}

/// Largest centred crop of `sw x sh` with the aspect of `tw x th`, even-aligned (4:2:0 safe).
fn crop_rect(sw: u32, sh: u32, tw: u32, th: u32) -> (u32, u32, u32, u32) {
    let (mut cw, mut ch) = (sw, sh);
    if u64::from(sw) * u64::from(th) > u64::from(tw) * u64::from(sh) {
        cw = ((u64::from(sh) * u64::from(tw) / u64::from(th)) as u32) & !1;
    } else {
        ch = ((u64::from(sw) * u64::from(th) / u64::from(tw)) as u32) & !1;
    }
    let (cw, ch) = (cw.clamp(2.min(sw), sw), ch.clamp(2.min(sh), sh));
    (((sw - cw) / 2) & !1, ((sh - ch) / 2) & !1, cw, ch)
}

fn crop_plane(src: &[u8], stride: usize, x0: usize, y0: usize, w: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h);
    for row in y0..y0 + h {
        out.extend_from_slice(&src[row * stride + x0..row * stride + x0 + w]);
    }
    out
}

impl Scaler {
    fn plane(&mut self, src: Vec<u8>, sw: u32, sh: u32, tw: u32, th: u32) -> Result<Vec<u8>, CameraError> {
        if (sw, sh) == (tw, th) {
            return Ok(src);
        }
        let err = |e: &dyn std::fmt::Debug| CameraError::BadFrame(format!("resize: {e:?}"));
        let input = Image::from_vec_u8(sw, sh, src, PixelType::U8).map_err(|e| err(&e))?;
        let mut output = Image::new(tw, th, PixelType::U8);
        self.resizer.resize(&input, &mut output, &self.options).map_err(|e| err(&e))?;
        Ok(output.into_vec())
    }

    /// Return `img` as exactly `tw x th`, cropping (never stretching) when the aspect differs.
    pub fn fit(&mut self, img: I420Image, tw: u32, th: u32) -> Result<I420Image, CameraError> {
        if (img.width, img.height) == (tw, th) {
            return Ok(img);
        }
        let (x0, y0, cw, ch) = crop_rect(img.width, img.height, tw, th);
        let (sw_c, _) = I420Image::chroma_dims(img.width, img.height);
        let (ccw, cch) = I420Image::chroma_dims(cw, ch);
        let cropped = (cw, ch) != (img.width, img.height);
        let (y, u, v) = if cropped {
            (
                crop_plane(&img.y, img.width as usize, x0 as usize, y0 as usize, cw as usize, ch as usize),
                crop_plane(&img.u, sw_c, x0 as usize / 2, y0 as usize / 2, ccw, cch),
                crop_plane(&img.v, sw_c, x0 as usize / 2, y0 as usize / 2, ccw, cch),
            )
        } else {
            (img.y, img.u, img.v)
        };
        let (tcw, tch) = I420Image::chroma_dims(tw, th);
        Ok(I420Image {
            width: tw,
            height: th,
            y: self.plane(y, cw, ch, tw, th)?,
            u: self.plane(u, ccw as u32, cch as u32, tcw as u32, tch as u32)?,
            v: self.plane(v, ccw as u32, cch as u32, tcw as u32, tch as u32)?,
        })
    }
}
