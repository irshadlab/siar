//! Camera frame -> tight I420 (`width x height` luma, `ceil(w/2) x ceil(h/2)` chroma).

use crate::error::CameraError;
use crate::format::PixelFormat;

/// A tightly packed I420 image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct I420Image {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl I420Image {
    pub fn chroma_dims(width: u32, height: u32) -> (usize, usize) {
        (width.div_ceil(2) as usize, height.div_ceil(2) as usize)
    }
}

fn bad(msg: impl Into<String>) -> CameraError {
    CameraError::BadFrame(msg.into())
}

/// Convert one captured buffer. `stride` is the luma/packed bytes per line the driver reported
/// (ignored for MJPEG, which carries its own geometry).
pub fn to_i420(
    format: PixelFormat,
    data: &[u8],
    width: u32,
    height: u32,
    stride: usize,
) -> Result<I420Image, CameraError> {
    match format {
        PixelFormat::I420 => from_i420(data, width, height, stride),
        PixelFormat::Nv12 => from_nv12(data, width, height, stride),
        PixelFormat::Yuyv => from_yuyv(data, width, height, stride),
        PixelFormat::Mjpeg => from_mjpeg(data),
    }
}

fn copy_rows(src: &[u8], stride: usize, w: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h);
    for row in 0..h {
        out.extend_from_slice(&src[row * stride..row * stride + w]);
    }
    out
}

fn from_i420(data: &[u8], width: u32, height: u32, stride: usize) -> Result<I420Image, CameraError> {
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = I420Image::chroma_dims(width, height);
    let cstride = stride.div_ceil(2);
    if stride < w || data.len() < stride * h + 2 * cstride * ch {
        return Err(bad(format!("I420 buffer of {} bytes too small for {width}x{height}", data.len())));
    }
    let (y, rest) = data.split_at(stride * h);
    let (u, v) = rest.split_at(cstride * ch);
    Ok(I420Image {
        width,
        height,
        y: copy_rows(y, stride, w, h),
        u: copy_rows(u, cstride, cw, ch),
        v: copy_rows(v, cstride, cw, ch),
    })
}

fn from_nv12(data: &[u8], width: u32, height: u32, stride: usize) -> Result<I420Image, CameraError> {
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = I420Image::chroma_dims(width, height);
    if stride < w || stride < cw * 2 || data.len() < stride * h + stride * ch {
        return Err(bad(format!("NV12 buffer of {} bytes too small for {width}x{height}", data.len())));
    }
    let (y, uv) = data.split_at(stride * h);
    let mut u = Vec::with_capacity(cw * ch);
    let mut v = Vec::with_capacity(cw * ch);
    for row in 0..ch {
        for pair in uv[row * stride..row * stride + cw * 2].as_chunks::<2>().0 {
            u.push(pair[0]);
            v.push(pair[1]);
        }
    }
    Ok(I420Image { width, height, y: copy_rows(y, stride, w, h), u, v })
}

fn from_yuyv(data: &[u8], width: u32, height: u32, stride: usize) -> Result<I420Image, CameraError> {
    let (w, h) = (width as usize, height as usize);
    if w % 2 != 0 {
        return Err(bad("YUYV needs an even width"));
    }
    if stride < w * 2 || data.len() < stride * h {
        return Err(bad(format!("YUYV buffer of {} bytes too small for {width}x{height}", data.len())));
    }
    let (cw, ch) = I420Image::chroma_dims(width, height);
    let mut y = Vec::with_capacity(w * h);
    for row in 0..h {
        y.extend(data[row * stride..row * stride + w * 2].as_chunks::<2>().0.iter().map(|p| p[0]));
    }
    // 4:2:2 -> 4:2:0: average the chroma of each vertical row pair (a lone last row reuses itself).
    let mut u = Vec::with_capacity(cw * ch);
    let mut v = Vec::with_capacity(cw * ch);
    for crow in 0..ch {
        let r0 = &data[(crow * 2) * stride..(crow * 2) * stride + w * 2];
        let r1 = if crow * 2 + 1 < h {
            &data[(crow * 2 + 1) * stride..(crow * 2 + 1) * stride + w * 2]
        } else {
            r0
        };
        for (a, b) in r0.as_chunks::<4>().0.iter().zip(r1.as_chunks::<4>().0) {
            u.push((u16::from(a[1]) + u16::from(b[1])).div_ceil(2) as u8);
            v.push((u16::from(a[3]) + u16::from(b[3])).div_ceil(2) as u8);
        }
    }
    Ok(I420Image { width, height, y, u, v })
}

/// Reduce a chroma plane (`sw x sh`, any sampling) to the 4:2:0 size `tw x th`.
fn chroma_to_420(src: &[u8], sw: usize, sh: usize, stride: usize, tw: usize, th: usize) -> Vec<u8> {
    let (fx, fy) = (if sw >= tw * 2 { 2 } else { 1 }, if sh >= th * 2 { 2 } else { 1 });
    let mut out = Vec::with_capacity(tw * th);
    for ty in 0..th {
        for tx in 0..tw {
            let (mut sum, mut n) = (0u32, 0u32);
            for dy in 0..fy {
                for dx in 0..fx {
                    let (x, y) = ((tx * fx + dx).min(sw - 1), (ty * fy + dy).min(sh - 1));
                    sum += u32::from(src[y * stride + x]);
                    n += 1;
                }
            }
            out.push(((sum + n / 2) / n) as u8);
        }
    }
    out
}

fn from_mjpeg(data: &[u8]) -> Result<I420Image, CameraError> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::JpegDecoder;

    let mut dec = JpegDecoder::new(ZCursor::new(data));
    dec.decode_headers().map_err(|e| bad(format!("jpeg header: {e:?}")))?;
    let mut raw = dec.raw_output();
    let layout = raw.layout().ok_or_else(|| bad("jpeg layout unavailable"))?;
    let count = raw.num_components().ok_or_else(|| bad("jpeg components unavailable"))?;
    if count != 1 && count != 3 {
        return Err(bad(format!("jpeg with {count} components")));
    }
    let mut bufs: Vec<Vec<u8>> = (0..count).map(|i| vec![0u8; layout[i].byte_size]).collect();
    let mut planes: Vec<&mut [u8]> = bufs.iter_mut().map(Vec::as_mut_slice).collect();
    raw.decode_into_planes(&mut planes).map_err(|e| bad(format!("jpeg decode: {e:?}")))?;

    let (yw, yh, ystride) = (layout[0].width, layout[0].height, layout[0].stride);
    let (width, height) = (yw as u32, yh as u32);
    let (cw, ch) = I420Image::chroma_dims(width, height);
    let y = copy_rows(&bufs[0], ystride, yw, yh);
    let (u, v) = if count == 3 {
        let c = &layout[1];
        (
            chroma_to_420(&bufs[1], c.width, c.height, c.stride, cw, ch),
            chroma_to_420(&bufs[2], layout[2].width, layout[2].height, layout[2].stride, cw, ch),
        )
    } else {
        (vec![128; cw * ch], vec![128; cw * ch])
    };
    Ok(I420Image { width, height, y, u, v })
}
