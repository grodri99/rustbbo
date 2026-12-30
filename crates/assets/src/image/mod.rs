mod jpeg;

pub use jpeg::JpegError;

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("png: {0}")]
    Png(#[from] png::DecodingError),
    #[error("gif: {0}")]
    Gif(#[from] gif::DecodingError),
    #[error("jpeg: {0}")]
    Jpeg(#[from] JpegError),
    #[error("gif has no frames")]
    EmptyGif,
    #[error("unsupported png layout")]
    Layout,
    #[error("{width}x{height} pixels are too many")]
    TooLarge { width: u32, height: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

const NO_AVERAGE: u32 = 0xFF_FF_FF;

pub fn average_color(image: &Rgba) -> u32 {
    let (mut sums, mut count) = ([0u64; 3], 0u64);
    for px in image.pixels.as_chunks::<4>().0.iter().filter(|px| px[3] > 0) {
        for (sum, &channel) in sums.iter_mut().zip(&px[..3]) {
            *sum += u64::from(channel) * u64::from(u8::MAX) / u64::from(px[3]);
        }
        count += 1;
    }
    match count {
        0 => NO_AVERAGE,
        _ => sums.iter().fold(0, |color, sum| (color << 8) | (sum / count) as u32),
    }
}

const GIF_SIGNATURE: &[u8] = b"GIF8";
const MOST_PIXELS: usize = 8192 * 8192;

fn rgba_size(width: u32, height: u32) -> Result<usize, ImageError> {
    let pixels = (width as usize).checked_mul(height as usize).filter(|&pixels| pixels <= MOST_PIXELS);
    pixels.map(|pixels| pixels * 4).ok_or(ImageError::TooLarge { width, height })
}

pub fn half_nearest(src: &Rgba) -> Rgba {
    let (width, height) = (src.width / 2, src.height / 2);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let row = ((2 * y + 1) * src.width) as usize * 4;
        for x in 0..width {
            let at = row + (2 * x + 1) as usize * 4;
            pixels.extend_from_slice(&src.pixels[at..at + 4]);
        }
    }
    Rgba { width, height, pixels }
}

pub fn mirrored(src: &Rgba) -> Rgba {
    let line = (src.width as usize * 4).max(1);
    let pixels = src.pixels.chunks_exact(line).flat_map(|row| row.as_chunks::<4>().0.iter().rev().flatten().copied()).collect();
    Rgba { width: src.width, height: src.height, pixels }
}

pub fn averaged(src: &Rgba, times: u32) -> Rgba {
    let times = times.max(1);
    let (width, height) = (src.width / times, src.height / times);
    let area = times * times;
    let line = src.width as usize * 4;
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let rows = src.pixels.chunks_exact(line).skip((y * times) as usize).take(times as usize);
        for x in 0..width {
            let start = (x * times) as usize * 4;
            let square = rows.clone().flat_map(|row| row[start..start + times as usize * 4].as_chunks::<4>().0);
            let sums = square.fold([0u32; 4], |sums, pixel| std::array::from_fn(|at| sums[at] + u32::from(pixel[at])));
            pixels.extend(sums.map(|sum| ((sum + area / 2) / area) as u8));
        }
    }
    Rgba { width, height, pixels }
}

pub fn enlarged(src: &Rgba, times: u32) -> Rgba {
    let times = times.max(1);
    let repeats = times as usize;
    let mut pixels = Vec::with_capacity(src.pixels.len() * repeats * repeats);
    for line in src.pixels.chunks_exact((src.width as usize * 4).max(1)) {
        let start = pixels.len();
        pixels.extend(line.as_chunks::<4>().0.iter().flat_map(|pixel| std::iter::repeat_n(*pixel, repeats)).flatten());
        let end = pixels.len();
        for _ in 1..repeats {
            pixels.extend_from_within(start..end);
        }
    }
    Rgba { width: src.width * times, height: src.height * times, pixels }
}

pub fn decode_premultiplied(bytes: &[u8]) -> Result<Rgba, ImageError> {
    match bytes {
        _ if bytes.starts_with(GIF_SIGNATURE) => decode_gif_premultiplied(bytes),
        _ if jpeg::is_jpeg(bytes) => jpeg::decode(bytes),
        _ => decode_png_premultiplied(bytes),
    }
}

fn decode_gif_premultiplied(bytes: &[u8]) -> Result<Rgba, ImageError> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(std::io::Cursor::new(bytes))?;
    let (width, height) = (decoder.width() as u32, decoder.height() as u32);
    let size = rgba_size(width, height)?;
    let frame = decoder.read_next_frame()?.ok_or(ImageError::EmptyGif)?;
    let mut pixels = vec![0; size];
    let (left, top, w) = (frame.left as usize, frame.top as usize, frame.width as usize);
    for (row, line) in frame.buffer.chunks_exact(w * 4).enumerate() {
        let y = top + row;
        if y >= height as usize {
            break;
        }
        let start = (y * width as usize + left) * 4;
        let end = (start + line.len()).min((y + 1) * width as usize * 4);
        let Some(shown) = pixels.get_mut(start..end) else { break };
        shown.copy_from_slice(&line[..shown.len()]);
    }
    let mut out = Rgba { width, height, pixels };
    premultiply(&mut out.pixels);
    Ok(out)
}

pub fn decode_png_premultiplied(bytes: &[u8]) -> Result<Rgba, ImageError> {
    let mut out = decode_png(bytes)?;
    premultiply(&mut out.pixels);
    Ok(out)
}

pub fn decode_png(bytes: &[u8]) -> Result<Rgba, ImageError> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    rgba_size(reader.info().width, reader.info().height)?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or(ImageError::Layout)?];
    let info = reader.next_frame(&mut buf)?;
    buf.truncate(info.buffer_size());
    let pixels = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err(ImageError::Layout),
    };
    Ok(Rgba { width: info.width, height: info.height, pixels })
}

pub fn premultiply(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as u16;
        if a != 255 {
            for c in &mut px[..3] {
                *c = ((*c as u16 * a + 127) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averages_only_count_visible_pixels() {
        let image = Rgba { width: 3, height: 1, pixels: vec![200, 0, 100, 255, 50, 0, 25, 128, 9, 9, 9, 0] };
        assert_eq!(average_color(&image), 0x95_00_4A);
        assert_eq!(average_color(&Rgba { width: 1, height: 1, pixels: vec![0; 4] }), NO_AVERAGE);
    }

    #[test]
    fn a_mirrored_picture_turns_each_row_around() {
        let image = |reds: [u8; 4]| Rgba { width: 2, height: 2, pixels: reds.iter().flat_map(|&red| [red, 0, 0, 255]).collect() };
        assert_eq!(mirrored(&image([1, 2, 3, 4])), image([2, 1, 4, 3]));
    }

    #[test]
    fn a_smaller_picture_is_the_mean_of_each_square() {
        let pixels = [0u8, 10, 99, 20, 30, 99].iter().flat_map(|&red| [red, 0, 0, 255]).collect();
        let image = Rgba { width: 3, height: 2, pixels };
        assert_eq!(averaged(&image, 2), Rgba { width: 1, height: 1, pixels: vec![15, 0, 0, 255] });
        assert_eq!(averaged(&image, 1), image);
        assert!(averaged(&image, 3).pixels.is_empty());
    }

    #[test]
    fn a_larger_picture_repeats_each_pixel() {
        let image = |width, height, reds: &[u8]| Rgba { width, height, pixels: reds.iter().flat_map(|&red| [red, 0, 0, 255]).collect() };
        let small = image(2, 2, &[1, 2, 3, 4]);
        assert_eq!(enlarged(&small, 2), image(4, 4, &[1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4]));
        assert_eq!(enlarged(&small, 1), small);
        assert!(enlarged(&image(0, 0, &[]), 2).pixels.is_empty());
    }

    #[test]
    fn halving_samples_the_pixel_under_each_target_centre() {
        let pixels = (0..5 * 3).flat_map(|i| [i as u8, 0, 0, 255]).collect();
        let half = half_nearest(&Rgba { width: 5, height: 3, pixels });
        assert_eq!((half.width, half.height), (2, 1));
        assert_eq!(half.pixels.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), vec![6, 8]);
    }

    fn gif_with_frame(canvas: (u16, u16), corner: (u16, u16)) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = gif::Encoder::new(&mut bytes, canvas.0, canvas.1, &[0, 0, 0, 255, 0, 0]).unwrap();
        let frame = gif::Frame { left: corner.0, top: corner.1, width: 2, height: 2, buffer: vec![1; 4].into(), ..Default::default() };
        encoder.write_frame(&frame).unwrap();
        drop(encoder);
        bytes
    }

    fn png_of_size(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut writer = png::Encoder::new(&mut bytes, width, height).write_header().unwrap();
        writer.write_chunk(png::chunk::IDAT, &[]).unwrap();
        drop(writer);
        bytes
    }

    #[test]
    fn a_gif_frame_outside_its_canvas_is_not_drawn() {
        let drawn = |corner| {
            let image = decode_premultiplied(&gif_with_frame((4, 4), corner)).unwrap();
            assert_eq!((image.width, image.height, image.pixels.len()), (4, 4, 4 * 4 * 4));
            image.pixels.as_chunks::<4>().0.iter().enumerate().filter(|(_, pixel)| pixel[3] > 0).map(|(at, _)| at).collect::<Vec<_>>()
        };
        assert_eq!(drawn((1, 1)), [5, 6, 9, 10]);
        assert_eq!(drawn((3, 3)), [15]);
        for outside in [(4, 0), (10, 0), (10, 3), (0, 4), (u16::MAX, u16::MAX)] {
            assert!(drawn(outside).is_empty(), "{outside:?}");
        }
    }

    #[test]
    fn a_picture_that_says_it_is_huge_is_refused() {
        let side = u32::from(u16::MAX);
        for bytes in [gif_with_frame((u16::MAX, u16::MAX), (0, 0)), png_of_size(side, side)] {
            let refused = decode_premultiplied(&bytes).unwrap_err();
            assert!(matches!(refused, ImageError::TooLarge { width, height } if (width, height) == (side, side)), "{refused}");
        }
    }
}
