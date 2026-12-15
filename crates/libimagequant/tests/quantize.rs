use std::sync::{Arc, Mutex};

use nsio_libimagequant::{Attributes, Error, Image, Rgba};
// Defines the allocator that .cargo/config.toml redirects libimagequant's `malloc` to.
use nsio_alloc as _;

const W: usize = 48;
const H: usize = 32;

fn gradient() -> Vec<Rgba> {
    (0..W * H)
        .map(|i| {
            let (x, y) = (i % W, i / W);
            Rgba::new(
                (x * 255 / W) as u8,
                (y * 255 / H) as u8,
                ((x + y) * 3) as u8,
                255,
            )
        })
        .collect()
}

#[test]
fn quantize_and_remap() {
    let pixels = gradient();
    let mut attr = Attributes::new();
    attr.set_max_colors(32).unwrap();

    let mut image = Image::new(&attr, &pixels, W, H, 0.0).unwrap();
    assert_eq!((image.width(), image.height()), (W, H));

    let mut result = attr.quantize(&mut image).unwrap();
    result.set_dithering_level(1.0).unwrap();
    let (palette, indexes) = result.remap(&mut image).unwrap();

    assert!((2..=32).contains(&palette.len()));
    assert_eq!(indexes.len(), W * H);
    assert!(indexes.iter().all(|&i| (i as usize) < palette.len()));
    assert!(result.quantization_error().is_some());
    assert!(result.quantization_quality().unwrap() <= 100);
}

#[test]
fn few_colors_are_preserved_exactly() {
    let red = Rgba::new(255, 0, 0, 255);
    let blue = Rgba::new(0, 0, 255, 255);
    let pixels: Vec<Rgba> = (0..16)
        .map(|i| if i % 2 == 0 { red } else { blue })
        .collect();

    let attr = Attributes::new();
    let mut image = Image::new_owned(&attr, pixels.clone(), 4, 4, 0.0).unwrap();
    let mut result = attr.quantize(&mut image).unwrap();
    let (palette, indexes) = result.remap(&mut image).unwrap();

    let remapped: Vec<Rgba> = indexes.iter().map(|&i| palette[i as usize]).collect();
    assert_eq!(remapped, pixels);
    assert_eq!(result.quantization_error(), Some(0.0));
}

#[test]
fn from_bytes_and_fixed_color() {
    let bytes: Vec<u8> = gradient().into_iter().flat_map(<[u8; 4]>::from).collect();
    let mut attr = Attributes::new();
    attr.set_max_colors(8).unwrap();

    let fixed = Rgba::new(1, 2, 3, 255);
    let mut image = Image::from_bytes(&attr, &bytes, W, H, 0.0).unwrap();
    image.add_fixed_color(fixed).unwrap();

    let mut result = attr.quantize(&mut image).unwrap();
    assert!(result.palette().contains(&fixed));
}

#[test]
fn attribute_validation() {
    let mut attr = Attributes::new();
    assert_eq!(attr.max_colors(), 256);
    assert_eq!(attr.speed(), 5);

    assert_eq!(attr.set_max_colors(1), Err(Error::ValueOutOfRange));
    assert_eq!(attr.set_max_colors(257), Err(Error::ValueOutOfRange));
    assert_eq!(attr.set_speed(0), Err(Error::ValueOutOfRange));
    assert_eq!(attr.set_speed(u32::MAX), Err(Error::ValueOutOfRange));
    assert_eq!(attr.set_quality(80, 50), Err(Error::ValueOutOfRange));
    assert_eq!(attr.set_min_posterization(5), Err(Error::ValueOutOfRange));

    attr.set_quality(30, 90).unwrap();
    attr.set_speed(3).unwrap();
    let copy = attr.clone();
    assert_eq!((copy.min_quality(), copy.max_quality()), (30, 90));
    assert_eq!(copy.speed(), 3);
}

#[test]
fn image_validation() {
    let attr = Attributes::new();
    let pixels = gradient();

    let err = |r: Result<Image, Error>| r.unwrap_err();
    assert_eq!(
        err(Image::new(&attr, &pixels, W, H + 1, 0.0)),
        Error::SizeMismatch
    );
    assert_eq!(
        err(Image::new(&attr, &pixels[1..], W, H, 0.0)),
        Error::SizeMismatch
    );
    assert_eq!(
        err(Image::new(&attr, &[], 0, 0, 0.0)),
        Error::ValueOutOfRange
    );
    assert_eq!(
        err(Image::new(&attr, &pixels, W, H, 2.2)),
        Error::ValueOutOfRange
    );
    assert_eq!(
        err(Image::new(&attr, &pixels, W, H, f64::NAN)),
        Error::ValueOutOfRange
    );
    assert_eq!(
        err(Image::from_bytes(&attr, &[0; 7], 1, 1, 0.0)),
        Error::SizeMismatch
    );
    assert_eq!(
        err(Image::new_owned(&attr, pixels.clone(), W, H, -1.0)),
        Error::ValueOutOfRange
    );
}

#[test]
fn result_validation() {
    let pixels = gradient();
    let attr = Attributes::new();
    let mut image = Image::new(&attr, &pixels, W, H, 0.0).unwrap();
    let mut result = attr.quantize(&mut image).unwrap();

    assert_eq!(result.set_dithering_level(1.5), Err(Error::ValueOutOfRange));
    assert_eq!(
        result.set_dithering_level(f32::NAN),
        Err(Error::ValueOutOfRange)
    );
    assert_eq!(result.set_output_gamma(1.0), Err(Error::ValueOutOfRange));
    assert_eq!(
        result.set_output_gamma(f64::NAN),
        Err(Error::ValueOutOfRange)
    );
    result.set_output_gamma(0.5).unwrap();
    assert_eq!(result.output_gamma(), 0.5);

    let mut small = vec![0; W * H - 1];
    assert_eq!(
        result.remap_into(&mut image, &mut small),
        Err(Error::BufferTooSmall)
    );
    assert_eq!(
        result.remap_into(&mut image, &mut []),
        Err(Error::BufferTooSmall)
    );
}

#[test]
fn quality_too_low() {
    let pixels = gradient();
    let mut attr = Attributes::new();
    attr.set_max_colors(2).unwrap();
    attr.set_quality(99, 100).unwrap();

    let mut image = Image::new(&attr, &pixels, W, H, 0.0).unwrap();
    assert_eq!(attr.quantize(&mut image).unwrap_err(), Error::QualityTooLow);
}

#[test]
fn log_callback_is_shared_with_clones() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&messages);

    let mut attr = Attributes::new();
    attr.set_log_callback(move |msg| sink.lock().unwrap().push(msg.to_owned()));
    let copy = attr.clone();
    drop(attr);

    let pixels = gradient();
    let mut image = Image::new(&copy, &pixels, W, H, 0.0).unwrap();
    copy.quantize(&mut image).unwrap();
    assert!(!messages.lock().unwrap().is_empty());

    let mut copy = copy;
    copy.clear_log_callback();
    let before = messages.lock().unwrap().len();
    copy.quantize(&mut image).unwrap();
    assert_eq!(messages.lock().unwrap().len(), before);
}

#[test]
fn handles_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Attributes>();
    assert_send_sync::<Image<'_>>();
    assert_send_sync::<nsio_libimagequant::QuantizationResult>();
}
