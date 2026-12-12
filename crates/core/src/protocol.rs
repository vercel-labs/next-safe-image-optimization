//! The worker protocol, shared by the native worker process and the wasm module.
//! `packages/nsio/protocol.ts` is the other side.
//!
//! A request is `[input][options JSON][u32 LE length of the JSON]`. The options are at the end so
//! that the input can be decoded in place. Requests come from our JS wrapper (trusted), but
//! responses go back to a parent that treats them as untrusted.
//!
//! A response is `[u64 LE length of the rest][u32 LE length of the JSON][JSON][data]`. The JSON is
//! a [`Response`], like `{"type":"transform","meta":{...}}`, and `data` is the encoded image
//! (empty for metadata and errors). The JSON is first, so that the encoded image can be written
//! out without copying it.
//!
//! A transform also reports when it has decoded its input (`on_decoded` in [`handle`]), before its
//! response, so that the parent can stop its decode timeout. The native worker sends
//! [`DECODED_FRAME`], and the wasm module calls an import. The parent rejects a successful transform
//! response without it.
//!
//! Items marked `#[typeshare]` (here, and the request options in `request.rs`) are exported to
//! `packages/nsio/protocol.generated.ts` by `pnpm generate:typeshare`.

use nsio_avif_encode::LoadErrorReason;
use serde::Serialize;
use typeshare_annotation::typeshare;

use crate::alloc::set_memory_limit;
use crate::decode::InputFormat;
use crate::encode::OutputFormat;
use crate::error::{Error, ErrorCode, Result};
use crate::limits::Limits;
use crate::pipeline;
use crate::request::{self, Request};

/// Worker exit codes, besides 0 (stdin closed). `EXIT_OUT_OF_MEMORY` and `EXIT_MEMORY_LIMIT` are
/// also defined in `crates/core/src/alloc.c`.
#[typeshare]
pub const EXIT_OUT_OF_MEMORY: i32 = 86;
#[typeshare]
pub const EXIT_VERSION_MISMATCH: i32 = 87;
#[typeshare]
pub const EXIT_SANDBOX_FAILED: i32 = 88;
#[typeshare]
pub const EXIT_INVALID_FRAME: i32 = 89;
/// Allocations exceeded the request's `limitAllocatorMemoryBytes` (see `alloc.rs`).
#[typeshare]
pub const EXIT_MEMORY_LIMIT: i32 = 90;

/// Error messages are truncated to this many characters, which keeps the JSON well within the JS
/// wrapper's limit (`MAX_JSON_BYTES` in `packages/nsio/protocol.ts`).
const MAX_MESSAGE_CHARS: usize = 1000;

const LENGTH_PREFIX: usize = 8;
const JSON_LENGTH: usize = 4;

/// A frame with nothing after its length prefix, which no response can be (it always has the JSON's
/// length), means the input is decoded.
pub const DECODED_FRAME: [u8; LENGTH_PREFIX] = [0; LENGTH_PREFIX];

#[typeshare]
#[derive(Serialize)]
#[serde(rename_all = "camelCase", tag = "type", content = "meta")]
enum Response {
    Transform(TransformResponse),
    Metadata(MetadataResponse),
    Capabilities(CapabilitiesResponse),
    Error(ErrorResponse),
}

/// Describes the encoded image in `data`.
#[typeshare]
#[derive(Serialize)]
struct TransformResponse {
    format: OutputFormat,
    width: u32,
    height: u32,
    channels: u8,
}

#[typeshare]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MetadataResponse {
    format: InputFormat,
    width: u32,
    height: u32,
    has_alpha: bool,
    /// EXIF orientation, 1-8.
    orientation: u8,
    has_profile: bool,
}

/// Only AVIF output varies: every worker supports the other formats.
#[typeshare]
#[derive(Serialize)]
struct CapabilitiesResponse {
    avif: AvifSupport,
}

/// Either `reason` and `message` (unsupported), or the rest (supported).
#[typeshare]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AvifSupport {
    supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<AvifUnsupportedReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    /// libavif's version, like `1.2.1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    /// libavif's codecs and their versions, like `aom [enc/dec]:3.12.1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    codecs: Option<String>,
    /// The name or path that libavif was loaded from.
    #[serde(skip_serializing_if = "Option::is_none")]
    library: Option<String>,
}

/// A serde-serializable version of [`nsio_avif_encode::LoadErrorReason`].
#[typeshare]
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AvifUnsupportedReason {
    /// The `disableLibAvif` pool option, or `NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF`.
    Disabled,
    /// The wasm backend, or the static musl worker, can't load libraries.
    UnsupportedPlatform,
    NotFound,
    /// A function is missing, so the library isn't libavif 1.x.
    MissingSymbol,
    /// Not libavif 1.x.
    UnsupportedVersion,
    /// libavif was built without libaom, the only AV1 encoder that runs in the worker's sandbox.
    NoAomEncoder,
}

impl From<LoadErrorReason> for AvifUnsupportedReason {
    fn from(reason: LoadErrorReason) -> Self {
        match reason {
            LoadErrorReason::Disabled => Self::Disabled,
            LoadErrorReason::UnsupportedPlatform => Self::UnsupportedPlatform,
            LoadErrorReason::NotFound => Self::NotFound,
            LoadErrorReason::MissingSymbol => Self::MissingSymbol,
            LoadErrorReason::UnsupportedVersion => Self::UnsupportedVersion,
            LoadErrorReason::NoAomEncoder => Self::NoAomEncoder,
        }
    }
}

fn avif_support() -> AvifSupport {
    match nsio_avif_encode::status() {
        Ok(avif) => {
            let info = avif.info();
            AvifSupport {
                supported: true,
                reason: None,
                message: None,
                version: Some(truncate(info.version.clone())),
                codecs: Some(truncate(info.codecs.clone())),
                library: Some(truncate(info.library.clone())),
            }
        }
        Err(err) => AvifSupport {
            supported: false,
            reason: Some(err.reason.into()),
            message: Some(truncate(err.message.clone())),
            version: None,
            codecs: None,
            library: None,
        },
    }
}

#[typeshare]
#[derive(Serialize)]
struct ErrorResponse {
    code: ErrorCode,
    message: String,
}

/// A framed response is `head` followed by `data`. They're separate so that the encoded image
/// doesn't have to be copied.
pub struct Frame {
    /// The length prefixes and the JSON.
    pub head: Vec<u8>,
    pub data: Vec<u8>,
}

/// A request whose options are parsed (by [`parse_request`]), but not its input.
pub struct ParsedRequest {
    input: Vec<u8>,
    options: Result<Request>,
}

impl ParsedRequest {
    /// The request's `cpuTimeoutMs`, for the native worker to apply before [`handle`].
    /// `None` if it's unset, `0` (no limit), or invalid (which [`handle`] reports).
    pub fn cpu_time_limit_ms(&self) -> Option<u64> {
        request::cpu_time_limit(self.options.as_ref().ok()?)
    }
}

/// Splits a request into its input and options, and parses the options (from the trusted JS
/// wrapper). Never looks at the (untrusted) input, so the native worker does this before it
/// installs its seccomp filters, to apply the request's CPU time limit first.
pub fn parse_request(mut request: Vec<u8>) -> ParsedRequest {
    let options = match json_range(&request) {
        Ok(json) => {
            let options = request::parse(&request[json.clone()]);
            request.truncate(json.start);
            options
        }
        Err(err) => Err(err),
    };
    ParsedRequest {
        input: request,
        options,
    }
}

/// Processes a request from [`parse_request`] and returns the framed response. For transforms,
/// calls `on_decoded` once the input is decoded (unless decoding fails).
pub fn handle(request: ParsedRequest, on_decoded: impl FnOnce()) -> Frame {
    let result = run(request, on_decoded);
    // The next request's input is read before its limit is known.
    set_memory_limit(usize::MAX);
    let (response, data) = result.unwrap_or_else(|err| {
        let response = Response::Error(ErrorResponse {
            code: err.code(),
            message: truncate(err.to_string()),
        });
        (response, Vec::new())
    });
    let mut head = vec![0; LENGTH_PREFIX + JSON_LENGTH];
    serde_json::to_writer(&mut head, &response).expect("responses are serializable");
    let json_len = (head.len() - LENGTH_PREFIX - JSON_LENGTH) as u32;
    let len = (head.len() - LENGTH_PREFIX + data.len()) as u64;
    head[..LENGTH_PREFIX].copy_from_slice(&len.to_le_bytes());
    head[LENGTH_PREFIX..][..JSON_LENGTH].copy_from_slice(&json_len.to_le_bytes());
    Frame { head, data }
}

/// To `MAX_MESSAGE_CHARS`.
fn truncate(mut message: String) -> String {
    if let Some((end, _)) = message.char_indices().nth(MAX_MESSAGE_CHARS) {
        message.truncate(end);
    }
    message
}

/// The options JSON's start and end in a request.
fn json_range(request: &[u8]) -> Result<std::ops::Range<usize>> {
    let invalid = || Error::Internal("invalid request: truncated".into());
    let json_len_start = request.len().checked_sub(4).ok_or_else(invalid)?;
    let json_len = u32::from_le_bytes(request[json_len_start..].try_into().unwrap()) as usize;
    let json_start = json_len_start.checked_sub(json_len).ok_or_else(invalid)?;
    Ok(json_start..json_len_start)
}

fn run(request: ParsedRequest, on_decoded: impl FnOnce()) -> Result<(Response, Vec<u8>)> {
    let ParsedRequest { input, options } = request;
    Ok(match options? {
        Request::Transform(options) => {
            let pipeline = request::parse_pipeline(options)?;
            limit_allocator_memory(&pipeline.limits);
            let output = pipeline::run(input, &pipeline, on_decoded)?;
            let encoded = output.encoded;
            let response = Response::Transform(TransformResponse {
                format: output.format,
                width: encoded.width,
                height: encoded.height,
                channels: encoded.channels,
            });
            (response, encoded.data)
        }
        Request::Metadata(options) => {
            let limits = request::parse_limits(Some(options))?;
            limit_allocator_memory(&limits);
            let header = pipeline::metadata(&input, &limits)?;
            let response = Response::Metadata(MetadataResponse {
                format: header.format,
                width: header.width,
                height: header.height,
                has_alpha: header.has_alpha,
                orientation: header.orientation.to_exif(),
                has_profile: header.icc_profile.is_some(),
            });
            (response, Vec::new())
        }
        Request::Capabilities(_) => {
            let response = Response::Capabilities(CapabilitiesResponse {
                avif: avif_support(),
            });
            (response, Vec::new())
        }
    })
}

/// The limit covers everything the worker has allocated, including the request itself.
fn limit_allocator_memory(limits: &Limits) {
    set_memory_limit(usize::try_from(limits.memory).unwrap_or(usize::MAX));
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn request(input: &[u8], json: &str) -> ParsedRequest {
        let mut request = input.to_vec();
        request.extend_from_slice(json.as_bytes());
        request.extend_from_slice(&(json.len() as u32).to_le_bytes());
        parse_request(request)
    }

    /// Returns the JSON and the data.
    fn split(frame: Frame) -> (Value, Vec<u8>) {
        let mut bytes = frame.head;
        bytes.extend_from_slice(&frame.data);
        let len = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        assert_eq!(len as usize, bytes.len() - 8);
        let json_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let data = bytes.split_off(12 + json_len);
        (serde_json::from_slice(&bytes[12..]).unwrap(), data)
    }

    #[test]
    fn transform() {
        let mut png = Vec::new();
        {
            let mut encoder = ::png::Encoder::new(&mut png, 3, 2);
            encoder.set_color(::png::ColorType::Rgb);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[128; 18]).unwrap();
        }
        let mut decoded = false;
        let transform = request(&png, r#"{"transform":{"format":"jpeg"}}"#);
        let (response, data) = split(handle(transform, || decoded = true));
        assert!(decoded);
        let meta = json!({"format": "jpeg", "width": 3, "height": 2, "channels": 3});
        assert_eq!(response, json!({"type": "transform", "meta": meta}));
        assert_eq!(data[..2], [0xFF, 0xD8]);

        let metadata = request(&png, r#"{"metadata":{}}"#);
        let (response, data) = split(handle(metadata, || panic!("metadata doesn't decode")));
        let meta = json!({
            "format": "png",
            "width": 3,
            "height": 2,
            "hasAlpha": false,
            "orientation": 1,
            "hasProfile": false,
        });
        assert_eq!(response, json!({"type": "metadata", "meta": meta}));
        assert!(data.is_empty());
    }

    #[test]
    fn capabilities() {
        let request = request(b"", r#"{"capabilities":{}}"#);
        let (response, data) = split(handle(request, || panic!("nothing to decode")));
        assert_eq!(response["type"], "capabilities");
        let avif = &response["meta"]["avif"];
        match nsio_avif_encode::status() {
            Ok(_) => {
                assert_eq!(avif["supported"], true);
                assert!(avif["version"].as_str().unwrap().starts_with("1."));
            }
            Err(_) => {
                assert_eq!(avif["supported"], false);
                assert!(avif["reason"].is_string());
                assert!(avif["message"].is_string());
            }
        }
        assert!(data.is_empty());
    }

    #[test]
    fn avif_output() {
        let mut png = Vec::new();
        {
            let mut encoder = ::png::Encoder::new(&mut png, 3, 2);
            encoder.set_color(::png::ColorType::Rgba);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[128; 24]).unwrap();
        }
        let transform = request(&png, r#"{"transform":{"format":"avif"}}"#);
        let (response, data) = split(handle(transform, || {}));
        match nsio_avif_encode::status() {
            Ok(_) => {
                let meta = json!({"format": "avif", "width": 3, "height": 2, "channels": 4});
                assert_eq!(response, json!({"type": "transform", "meta": meta}));
                assert_eq!(&data[4..12], b"ftypavif");
            }
            Err(_) => {
                assert_eq!(response["meta"]["code"], "ERR_UNSUPPORTED_OUTPUT_FORMAT");
                assert!(data.is_empty());
            }
        }
    }

    #[test]
    fn errors() {
        for (request, code) in [
            (parse_request(Vec::new()), "ERR_INTERNAL"),
            (parse_request(vec![0, 0, 0, 0xFF]), "ERR_INTERNAL"),
            (request(b"not an image", "{}"), "ERR_INVALID_OPTIONS"),
            (
                request(b"not an image", r#"{"metadata":{}}"#),
                "ERR_UNSUPPORTED_INPUT_FORMAT",
            ),
            (
                request(b"not an image", r#"{"transform":{"format":"png"}}"#),
                "ERR_UNSUPPORTED_INPUT_FORMAT",
            ),
            (
                request(b"not an image", r#"{"transform":{}}"#),
                "ERR_INVALID_OPTIONS",
            ),
        ] {
            let (response, data) = split(handle(request, || panic!("nothing was decoded")));
            assert_eq!(response["type"], "error");
            assert_eq!(response["meta"]["code"], code);
            assert!(response["meta"]["message"].is_string());
            assert!(data.is_empty());
        }
    }

    #[test]
    fn long_error_messages_are_truncated() {
        // The message includes the JSON.
        let json = format!(r#"{{"other":"{}"}}"#, "é".repeat(100_000));
        let (response, _) = split(handle(request(b"", &json), || {}));
        assert_eq!(response["meta"]["code"], "ERR_INVALID_OPTIONS");
        let message = response["meta"]["message"].as_str().unwrap();
        assert_eq!(message.chars().count(), MAX_MESSAGE_CHARS);
    }
}
