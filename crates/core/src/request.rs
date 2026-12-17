//! Request options. The TypeScript wrapper (`packages/nsio`) passes them through mostly as the
//! caller wrote them, and only validates the few that it uses itself. So this is where they're
//! validated, and unknown fields are rejected. Those errors are `Error::InvalidOptions`, which the
//! wrapper throws as `TypeError`s.

use serde::Deserialize;
use typeshare_annotation::typeshare;

use crate::decode::InputFormat;
use crate::encode::{
    self, AvifSpec, GifSpec, JpegSpec, OutputFormat, OutputSpec, PngSpec, WebpSpec,
};
use crate::error::{Error, Result};
use crate::limits::{Animated, Limits};
use crate::ops::{self, ResizeSpec};
use crate::pipeline::Pipeline;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Transform(Box<TransformOptions>),
    Metadata(LimitOptions),
    /// Which output formats this worker supports (only AVIF varies), without an input.
    Capabilities(CapabilitiesOptions),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilitiesOptions {}

/// The filters that `image` implements, named like sharp's.
#[typeshare]
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kernel {
    Nearest,
    Linear,
    Cubic,
    Lanczos3,
}

/// Like sharp's `fit: 'cover'`: with both dimensions, the excess is cropped, centered.
#[typeshare]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResizeOptions {
    width: Option<f64>,
    height: Option<f64>,
    kernel: Option<Kernel>,
    without_enlargement: Option<bool>,
    without_reduction: Option<bool>,
}

#[typeshare]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct JpegOptions {
    quality: Option<f64>,
    mozjpeg: Option<bool>,
}

#[typeshare]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PngOptions {
    compression_level: Option<f64>,
    adaptive_filtering: Option<bool>,
}

#[typeshare]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WebpOptions {
    quality: Option<f64>,
    alpha_quality: Option<f64>,
    lossless: Option<bool>,
    near_lossless: Option<bool>,
    smart_subsample: Option<bool>,
    effort: Option<f64>,
    /// Requires `allowThreads`. Ignored on wasm.
    extra_thread: Option<bool>,
}

#[typeshare]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GifOptions {
    effort: Option<f64>,
}

#[typeshare]
#[derive(Deserialize)]
enum ChromaSubsampling {
    #[serde(rename = "4:2:0")]
    Yuv420,
    #[serde(rename = "4:4:4")]
    Yuv444,
}

#[typeshare]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AvifOptions {
    quality: Option<f64>,
    lossless: Option<bool>,
    effort: Option<f64>,
    chroma_subsampling: Option<ChromaSubsampling>,
    /// More than 1 requires `allowThreads`.
    threads: Option<f64>,
}

#[typeshare]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LimitOptions {
    /// 0 removes each of these limits.
    limit_input_pixels: Option<f64>,
    limit_output_bytes: Option<f64>,
    allowed_input_formats: Option<Vec<InputFormat>>,
    animated: Option<Animated>,
    /// The native worker's CPU time limit in milliseconds (`RLIMIT_CPU`, unix only), applied before
    /// its first request (see `cpu_time_limit`). 0 removes the limit. Ignored on wasm, Windows, and
    /// subsequent requests; the JS wrapper only sends it when `replaceWorkerAfter` is 1.
    cpu_timeout_ms: Option<f64>,
}

#[typeshare]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransformOptions {
    limits: Option<LimitOptions>,
    auto_orient: Option<bool>,
    /// Clockwise degrees, a multiple of 90.
    rotate: Option<f64>,
    resize: Option<ResizeOptions>,
    /// Required. Optional here only so that a missing format gets a clearer error than serde's.
    format: Option<OutputFormat>,
    jpeg: Option<JpegOptions>,
    png: Option<PngOptions>,
    webp: Option<WebpOptions>,
    gif: Option<GifOptions>,
    avif: Option<AvifOptions>,
}

pub fn parse(json: &[u8]) -> Result<Request> {
    serde_json::from_slice(json).map_err(|err| {
        // The caller never sees the JSON, so the position alone would mean nothing to them.
        let line = err
            .line()
            .checked_sub(1)
            .and_then(|index| json.split(|&b| b == b'\n').nth(index))
            .unwrap_or_default();
        let message = format!("{err} in {}", String::from_utf8_lossy(line));
        // `JSON.stringify` never truncates its output.
        if err.is_eof() {
            Error::Internal(format!("invalid request: {message}"))
        } else {
            invalid(message)
        }
    })
}

fn invalid(message: String) -> Error {
    Error::InvalidOptions(message)
}

/// `max` may be infinite. Casting the result to an integer type saturates.
fn int(name: &str, value: f64, min: f64, max: f64) -> Result<f64> {
    if value.fract() != 0.0 || !(min..=max).contains(&value) {
        let range = if max.is_infinite() {
            format!("of at least {min}")
        } else {
            format!("between {min} and {max}")
        };
        return Err(invalid(format!(
            "{name} must be an integer {range}, got {value}"
        )));
    }
    Ok(value)
}

/// 0 removes the limit.
fn limit(name: &str, value: f64) -> Result<u64> {
    let value = int(name, value, 0.0, f64::INFINITY)? as u64;
    Ok(if value == 0 { u64::MAX } else { value })
}

pub fn parse_limits(options: Option<LimitOptions>) -> Result<Limits> {
    let mut limits = Limits::default();
    if let Some(options) = options {
        // Only validated here: the native worker applies it before handling the request.
        cpu_timeout_ms(&options)?;
        if let Some(pixels) = options.limit_input_pixels {
            limits.input_pixels = limit("limitInputPixels", pixels)?;
        }
        if let Some(bytes) = options.limit_output_bytes {
            limits.output_bytes = limit("limitOutputBytes", bytes)?;
        }
        if let Some(formats) = options.allowed_input_formats {
            if formats.is_empty() {
                return Err(invalid("allowInputFormats() must not be empty".into()));
            }
            limits.input_formats = formats;
        }
        limits.animated = options.animated.unwrap_or(limits.animated);
    }
    Ok(limits)
}

/// `u64::MAX` is no limit.
fn cpu_timeout_ms(options: &LimitOptions) -> Result<u64> {
    options
        .cpu_timeout_ms
        .map_or(Ok(u64::MAX), |ms| limit("cpuTimeoutMs", ms))
}

/// The request's CPU time limit in milliseconds, or `None` if unset, disabled (`0`), or invalid.
pub fn cpu_time_limit(request: &Request) -> Option<u64> {
    let options = match request {
        Request::Transform(options) => options.limits.as_ref()?,
        Request::Metadata(options) => options,
        Request::Capabilities(_) => return None,
    };
    cpu_timeout_ms(options).ok().filter(|&ms| ms != u64::MAX)
}

fn parse_resize(options: ResizeOptions) -> Result<ResizeSpec> {
    let dim = |name, value: Option<f64>| {
        value
            .map(|v| int(name, v, 1.0, f64::from(u32::MAX)).map(|v| v as u32))
            .transpose()
    };
    Ok(ResizeSpec {
        width: dim("resize.width", options.width)?,
        height: dim("resize.height", options.height)?,
        kernel: match options.kernel.unwrap_or(Kernel::Lanczos3) {
            Kernel::Nearest => ops::Kernel::Nearest,
            Kernel::Linear => ops::Kernel::Linear,
            Kernel::Cubic => ops::Kernel::Cubic,
            Kernel::Lanczos3 => ops::Kernel::Lanczos3,
        },
        without_enlargement: options.without_enlargement.unwrap_or(false),
        without_reduction: options.without_reduction.unwrap_or(false),
    })
}

/// libaom's maximum.
const MAX_THREADS: u8 = 64;

/// The JS wrapper also checks this. wasm ignores the thread options (libwebp is built without
/// threads, and there's no libavif).
fn check_threads(option: &str, threaded: bool) -> Result<()> {
    if threaded && !encode::threads_allowed() && !cfg!(target_family = "wasm") {
        return Err(invalid(format!(
            "{option} requires the pool's allowThreads option"
        )));
    }
    Ok(())
}

fn parse_output(options: &mut TransformOptions) -> Result<OutputSpec> {
    let Some(format) = options.format.take() else {
        return Err(invalid(
            "an output format is required: call jpeg(), png(), webp(), gif(), or avif() before toBuffer()"
                .into(),
        ));
    };
    Ok(match format {
        OutputFormat::Jpeg => {
            let mut spec = JpegSpec::default();
            if let Some(o) = options.jpeg.take() {
                if let Some(q) = o.quality {
                    spec.quality = int("jpeg.quality", q, 1.0, 100.0)? as u8;
                }
                spec.mozjpeg = o.mozjpeg.unwrap_or(spec.mozjpeg);
            }
            OutputSpec::Jpeg(spec)
        }
        OutputFormat::Png => {
            let mut spec = PngSpec::default();
            if let Some(o) = options.png.take() {
                if let Some(level) = o.compression_level {
                    spec.compression_level = int("png.compressionLevel", level, 0.0, 9.0)? as u8;
                }
                spec.adaptive_filtering = o.adaptive_filtering.unwrap_or(spec.adaptive_filtering);
            }
            OutputSpec::Png(spec)
        }
        OutputFormat::Webp => {
            let mut spec = WebpSpec::default();
            if let Some(o) = options.webp.take() {
                if let Some(q) = o.quality {
                    spec.quality = int("webp.quality", q, 1.0, 100.0)? as f32;
                }
                if let Some(q) = o.alpha_quality {
                    spec.alpha_quality = int("webp.alphaQuality", q, 0.0, 100.0)? as u8;
                }
                if let Some(e) = o.effort {
                    spec.effort = int("webp.effort", e, 0.0, 6.0)? as u8;
                }
                spec.lossless = o.lossless.unwrap_or(spec.lossless);
                spec.near_lossless = o.near_lossless.unwrap_or(spec.near_lossless);
                spec.smart_subsample = o.smart_subsample.unwrap_or(spec.smart_subsample);
                spec.extra_thread = o.extra_thread.unwrap_or(spec.extra_thread);
                check_threads("webp.extraThread", spec.extra_thread)?;
            }
            OutputSpec::Webp(spec)
        }
        OutputFormat::Gif => {
            let mut spec = GifSpec::default();
            if let Some(o) = options.gif.take()
                && let Some(e) = o.effort
            {
                spec.effort = int("gif.effort", e, 1.0, 10.0)? as u8;
            }
            OutputSpec::Gif(spec)
        }
        OutputFormat::Avif => {
            let mut spec = AvifSpec::default();
            if let Some(o) = options.avif.take() {
                if let Some(q) = o.quality {
                    spec.quality = int("avif.quality", q, 1.0, 100.0)? as u8;
                }
                if let Some(e) = o.effort {
                    spec.effort = int("avif.effort", e, 0.0, 9.0)? as u8;
                }
                if let Some(chroma) = o.chroma_subsampling {
                    spec.subsample = matches!(chroma, ChromaSubsampling::Yuv420);
                }
                spec.lossless = o.lossless.unwrap_or(spec.lossless);
                if let Some(threads) = o.threads {
                    spec.threads = int("avif.threads", threads, 1.0, f64::from(MAX_THREADS))? as u8;
                    check_threads("avif.threads > 1", spec.threads > 1)?;
                }
            }
            OutputSpec::Avif(spec)
        }
    })
}

pub fn parse_pipeline(mut options: Box<TransformOptions>) -> Result<Pipeline> {
    let limits = parse_limits(options.limits.take())?;
    let rotate = match options.rotate {
        None => 0,
        Some(angle) => {
            let angle = int("rotate", angle, -3600.0, 3600.0)? as i32;
            if angle % 90 != 0 {
                return Err(invalid(format!(
                    "rotate only supports multiples of 90 degrees, got {angle}"
                )));
            }
            angle
        }
    };
    let output = parse_output(&mut options)?;
    Ok(Pipeline {
        limits,
        auto_orient: options.auto_orient.unwrap_or(false),
        rotate,
        resize: options.resize.take().map(parse_resize).transpose()?,
        output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn parses_transform() {
        let request = parse(
            br#"{"transform":{"limits":{"limitInputPixels":1000},"rotate":90,"resize":{"width":10},
                "format":"webp","webp":{"quality":50}}}"#,
        )
        .unwrap();
        let Request::Transform(options) = request else {
            panic!("expected a transform request");
        };
        let pipeline = parse_pipeline(options).unwrap();
        assert_eq!(pipeline.limits.input_pixels, 1000);
        assert_eq!(pipeline.rotate, 90);
        assert_eq!(pipeline.resize.unwrap().width, Some(10));
        assert!(matches!(pipeline.output, OutputSpec::Webp(spec) if spec.quality == 50.0));
    }

    fn error(json: &str) -> Error {
        parse(json.as_bytes())
            .and_then(|request| match request {
                Request::Transform(options) => parse_pipeline(options).map(drop),
                Request::Metadata(options) => parse_limits(Some(options)).map(drop),
                Request::Capabilities(_) => Ok(()),
            })
            .expect_err(json)
    }

    #[test]
    fn rejects_invalid_options() {
        for (json, prefix) in [
            (
                r#"{"transform":{"rotate":45,"format":"png"}}"#,
                "rotate only supports",
            ),
            (
                r#"{"transform":{"resize":{"width":0},"format":"png"}}"#,
                "resize.width must be",
            ),
            (
                r#"{"transform":{"resize":{"width":10}}}"#,
                "an output format is required",
            ),
            (
                r#"{"transform":{"resize":{"fit":"contain"}}}"#,
                "unknown field `fit`",
            ),
            (
                r#"{"transform":{"resize":{"kernel":"mitchell"}}}"#,
                "unknown variant `mitchell`",
            ),
            (
                r#"{"transform":{"jpeg":{"mozjpeg":"yes"}}}"#,
                "invalid type: string",
            ),
            (
                r#"{"transform":{"format":"png","png":{"compressionLevel":10}}}"#,
                "png.compressionLevel must be",
            ),
            (
                r#"{"transform":{"format":"heif"}}"#,
                "unknown variant `heif`",
            ),
            (
                r#"{"transform":{"format":"avif","avif":{"effort":10}}}"#,
                "avif.effort must be",
            ),
            (
                r#"{"transform":{"format":"avif","avif":{"threads":0}}}"#,
                "avif.threads must be",
            ),
            (
                r#"{"transform":{"format":"avif","avif":{"threads":2}}}"#,
                "avif.threads > 1 requires the pool's allowThreads option",
            ),
            (
                r#"{"transform":{"format":"webp","webp":{"extraThread":true}}}"#,
                "webp.extraThread requires the pool's allowThreads option",
            ),
            (
                r#"{"transform":{"format":"avif","avif":{"chromaSubsampling":"4:2:2"}}}"#,
                "unknown variant `4:2:2`",
            ),
            (r#"{"capabilities":{"other":1}}"#, "unknown field `other`"),
            (
                r#"{"transform":{"limits":{"failOn":"none"}}}"#,
                "unknown field `failOn`",
            ),
            (
                r#"{"metadata":{"limitInputPixels":-1}}"#,
                "limitInputPixels must be",
            ),
            (
                r#"{"metadata":{"limitOutputBytes":-1}}"#,
                "limitOutputBytes must be",
            ),
            (
                r#"{"metadata":{"cpuTimeoutMs":1.5}}"#,
                "cpuTimeoutMs must be",
            ),
            (
                r#"{"metadata":{"allowedInputFormats":[]}}"#,
                "allowInputFormats() must not be empty",
            ),
            (
                r#"{"metadata":{"allowedInputFormats":["bmp"]}}"#,
                "unknown variant `bmp`",
            ),
            (r#"{"other":{}}"#, "unknown variant `other`"),
        ] {
            let err = error(json);
            assert_eq!(err.code(), ErrorCode::InvalidOptions, "{json}");
            assert!(err.to_string().starts_with(prefix), "{json}: {err}");
        }
    }

    #[test]
    fn errors_include_the_json() {
        let json = "{\"transform\":\n{\"resize\":{\"fit\":\"contain\"}}}";
        let message = error(json).to_string();
        assert!(
            message.ends_with(r#" in {"resize":{"fit":"contain"}}}"#),
            "{message}"
        );
    }

    #[test]
    fn truncated_requests_are_internal() {
        for json in ["", "{\"transform\":"] {
            assert_eq!(error(json).code(), ErrorCode::Internal, "{json}");
        }
    }
}
