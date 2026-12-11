use std::fmt;

use serde::Serialize;
use typeshare_annotation::typeshare;

/// Errors are sent to JS as a code and a message (see `protocol.rs`), so that the JS wrapper can
/// construct an `Error` with a stable `code` property.
#[derive(Debug)]
pub enum Error {
    UnsupportedInputFormat(String),
    /// Like AVIF without libavif (see `encode/avif.rs`).
    UnsupportedOutputFormat(String),
    /// An animated image, with `animated('reject')`.
    Animated(String),
    /// `limitInputPixels()`, before decoding (or for an SVG's rendered size).
    InputPixelsExceeded(String),
    /// `limitOutputBytes()`.
    OutputBytesExceeded(String),
    /// The worker's memory limit (`limitMemoryBytes`), checked before allocating. Exceeding it
    /// while allocating exits the worker instead (`EXIT_OUT_OF_MEMORY`), which the JS wrapper
    /// reports with the same code.
    MemoryExceeded(String),
    Decode(String),
    Encode(String),
    /// Options the caller passed (see `request.rs`). The JS wrapper throws these as `TypeError`s.
    InvalidOptions(String),
    /// This should never happen: a malformed request from the JS wrapper, or an unexpected error
    /// from a library.
    Internal(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[typeshare]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ErrorCode {
    #[serde(rename = "ERR_UNSUPPORTED_INPUT_FORMAT")]
    UnsupportedInputFormat,
    #[serde(rename = "ERR_UNSUPPORTED_OUTPUT_FORMAT")]
    UnsupportedOutputFormat,
    #[serde(rename = "ERR_LIMIT_EXCEEDED_INPUT_PIXELS")]
    LimitExceededInputPixels,
    #[serde(rename = "ERR_LIMIT_EXCEEDED_OUTPUT_BYTES")]
    LimitExceededOutputBytes,
    /// Also for a worker that exited with `EXIT_OUT_OF_MEMORY` (set by the JS wrapper).
    #[serde(rename = "ERR_LIMIT_EXCEEDED_MEMORY")]
    LimitExceededMemory,
    #[serde(rename = "ERR_DECODE_FAILED")]
    DecodeFailed,
    #[serde(rename = "ERR_ENCODE_FAILED")]
    EncodeFailed,
    #[serde(rename = "ERR_INTERNAL")]
    Internal,
    /// The input is animated, with `animated('reject')`.
    #[serde(rename = "ERR_ANIMATED")]
    Animated,
    /// Thrown as a `TypeError` with this `code`, not a `SafeImageOptimizationError`.
    #[serde(rename = "ERR_INVALID_OPTIONS")]
    InvalidOptions,
}

impl Error {
    pub fn code(&self) -> ErrorCode {
        match self {
            Error::UnsupportedInputFormat(_) => ErrorCode::UnsupportedInputFormat,
            Error::UnsupportedOutputFormat(_) => ErrorCode::UnsupportedOutputFormat,
            Error::Animated(_) => ErrorCode::Animated,
            Error::InputPixelsExceeded(_) => ErrorCode::LimitExceededInputPixels,
            Error::OutputBytesExceeded(_) => ErrorCode::LimitExceededOutputBytes,
            Error::MemoryExceeded(_) => ErrorCode::LimitExceededMemory,
            Error::Decode(_) => ErrorCode::DecodeFailed,
            Error::Encode(_) => ErrorCode::EncodeFailed,
            Error::InvalidOptions(_) => ErrorCode::InvalidOptions,
            Error::Internal(_) => ErrorCode::Internal,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnsupportedInputFormat(msg) => write!(f, "Unsupported input format: {msg}"),
            Error::UnsupportedOutputFormat(msg) => write!(f, "Unsupported output format: {msg}"),
            Error::Animated(msg) => write!(f, "Animated images are not allowed: {msg}"),
            Error::InputPixelsExceeded(msg)
            | Error::OutputBytesExceeded(msg)
            | Error::MemoryExceeded(msg) => write!(f, "Limit exceeded: {msg}"),
            Error::Decode(msg) => write!(f, "Failed to decode image: {msg}"),
            Error::Encode(msg) => write!(f, "Failed to encode image: {msg}"),
            // Becomes a `TypeError`, like the wrapper's own, which have no prefix either.
            Error::InvalidOptions(msg) => f.write_str(msg),
            Error::Internal(msg) => write!(f, "Internal error: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<image::ImageError> for Error {
    fn from(err: image::ImageError) -> Self {
        use image::ImageError as E;
        use image::error::LimitErrorKind;
        match err {
            E::Limits(err) => match err.kind() {
                LimitErrorKind::InsufficientMemory => Error::MemoryExceeded(err.to_string()),
                // We don't set `image`'s dimension limits, but decoders can report their own.
                LimitErrorKind::DimensionError => Error::InputPixelsExceeded(err.to_string()),
                // We never ask for strict limits.
                _ => Error::Internal(err.to_string()),
            },
            E::Unsupported(err) => Error::UnsupportedInputFormat(err.to_string()),
            E::Encoding(err) => Error::Encode(err.to_string()),
            err @ (E::Decoding(_) | E::Parameter(_) | E::IoError(_)) => {
                Error::Decode(err.to_string())
            }
        }
    }
}
