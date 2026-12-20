use thiserror::Error;

#[derive(Debug, Error)]
pub enum CameraError {
    #[error("no usable camera found")]
    NoDevice,
    #[error("camera offers no format this build can convert (supported: I420, NV12, YUYV, MJPEG)")]
    NoSupportedMode,
    #[error("camera I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad frame: {0}")]
    BadFrame(String),
    #[error("no camera backend for this platform")]
    Unsupported,
}
