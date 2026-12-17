use image::metadata::Orientation;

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

impl Pipeline {
    /// Auto-orientation (if enabled), then the rotation.
    fn transform(&self, orientation: Orientation) -> Transform {
        let mut transform = Transform::IDENTITY;
        if self.auto_orient {
            transform = Transform::from_orientation(orientation);
        }
        transform.then(Transform::from_rotation(self.rotate))
    }
}

pub struct Output {
    pub encoded: Encoded,
    pub format: OutputFormat,
}

/// Calls `on_decoded` once the input is decoded, before the rest of the pipeline runs.
pub fn run(input: Vec<u8>, pipeline: &Pipeline, on_decoded: impl FnOnce()) -> Result<Output> {
    // Vector images have no orientation, so only the rotation applies to them.
    let decoded = decode::decode(&input, &pipeline.limits, |width, height, orientation| {
        pipeline.resize.as_ref().map_or(1.0, |spec| {
            ops::load_shrink((width, height), spec, pipeline.transform(orientation))
        })
    })?;
    drop(input);
    on_decoded();

    let transform = pipeline.transform(decoded.header.orientation);

    let mut img = decoded.image;
    if let Some(spec) = &pipeline.resize {
        img = ops::resize(img, decoded.reduced, spec, transform, &pipeline.limits)?;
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
