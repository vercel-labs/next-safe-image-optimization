use crate::color;
use crate::decode::{self, Header};
use crate::encode::{self, Encoded, OutputFormat, OutputSpec};
use crate::error::Result;
use crate::limits::Limits;
use crate::ops::{self, ResizeSpec};
use crate::orientation::Transform;

#[derive(Clone, Debug)]
pub struct Pipeline {
    pub limits: Limits,
    pub auto_orient: bool,
    /// Clockwise, a multiple of 90. Applied after auto-orientation.
    pub rotate: i32,
    pub resize: Option<ResizeSpec>,
    pub output: OutputSpec,
}

pub struct Output {
    pub encoded: Encoded,
    pub format: OutputFormat,
}

/// Calls `on_decoded` once the input is decoded, before the rest of the pipeline runs.
pub fn run(input: Vec<u8>, pipeline: &Pipeline, on_decoded: impl FnOnce()) -> Result<Output> {
    // Vector images have no orientation, so only the rotation applies.
    let decoded = decode::decode(&input, &pipeline.limits, |width, height| {
        pipeline.resize.as_ref().map_or(1.0, |spec| {
            let transform = Transform::from_rotation(pipeline.rotate);
            ops::vector_scale((width, height), spec, transform)
        })
    })?;
    drop(input);
    on_decoded();

    let mut transform = Transform::IDENTITY;
    if pipeline.auto_orient {
        transform = Transform::from_orientation(decoded.header.orientation);
    }
    transform = transform.then(Transform::from_rotation(pipeline.rotate));

    let mut img = decoded.image;
    if let Some(spec) = &pipeline.resize {
        img = ops::resize(img, spec, transform, &pipeline.limits)?;
    }
    // After resizing, because it's cheaper on fewer pixels.
    if let Some(icc) = &decoded.header.icc_profile {
        img = color::to_srgb(img, icc);
    }
    img.apply_orientation(transform.to_orientation());

    let encoded = encode::encode(img, &pipeline.output, &pipeline.limits)?;
    pipeline.limits.check_output_bytes(encoded.data.len())?;
    Ok(Output {
        encoded,
        format: pipeline.output.format(),
    })
}

pub fn metadata(input: &[u8], limits: &Limits) -> Result<Header> {
    decode::header(input, limits)
}
