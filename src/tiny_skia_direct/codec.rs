//! Image decoding (PNG via `png`, JPEG via `zune-jpeg`) into premultiplied
//! tiny-skia pixmaps, and PNG (`png` + zlib-rs) / JPEG (mozjpeg-rs) encoding of
//! the rendered page.

use tiny_skia::{IntSize, Pixmap, PixmapRef};

use super::JpegSubsampling;

/// Decodes PNG or JPEG bytes into a premultiplied RGBA pixmap, like
/// `SkImage::MakeFromEncoded` does for the formats the renderer needs.
pub(super) fn decode_image(bytes: &[u8]) -> Option<Pixmap> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png(bytes)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        decode_jpeg(bytes)
    } else {
        None
    }
}

fn decode_png(bytes: &[u8]) -> Option<Pixmap> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0_u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => expand(&buf, 3, |p| [p[0], p[1], p[2], 255]),
        png::ColorType::GrayscaleAlpha => expand(&buf, 2, |p| [p[0], p[0], p[0], p[1]]),
        png::ColorType::Grayscale => expand(&buf, 1, |p| [p[0], p[0], p[0], 255]),
        png::ColorType::Indexed => return None,
    };
    premultiplied_pixmap(rgba, info.width, info.height)
}

fn decode_jpeg(bytes: &[u8]) -> Option<Pixmap> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let pixels = decoder.decode().ok()?;
    let (width, height) = decoder.dimensions()?;
    // JPEG has no alpha, so the RGBA output is already premultiplied.
    Pixmap::from_vec(pixels, IntSize::from_wh(width as u32, height as u32)?)
}

fn expand(buf: &[u8], channels: usize, f: impl Fn(&[u8]) -> [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len() / channels * 4);
    for pixel in buf.chunks_exact(channels) {
        out.extend_from_slice(&f(pixel));
    }
    out
}

fn premultiplied_pixmap(mut rgba: Vec<u8>, width: u32, height: u32) -> Option<Pixmap> {
    for pixel in rgba.as_chunks_mut::<4>().0.iter_mut() {
        let a = pixel[3];
        if a != 255 {
            for c in &mut pixel[..3] {
                *c = mul_div_255_round(*c, a);
            }
        }
    }
    Pixmap::from_vec(rgba, IntSize::from_wh(width, height)?)
}

/// `SkMulDiv255Round`, the rounding Skia uses when premultiplying decoded pixels.
fn mul_div_255_round(c: u8, a: u8) -> u8 {
    let prod = u32::from(c) * u32::from(a) + 128;
    ((prod + (prod >> 8)) >> 8) as u8
}

/// Unpremultiplied RGBA rows, as Skia's `Surface::read_pixels(.., AlphaType::Unpremul, ..)`
/// produces them.
#[cfg(test)]
pub(super) fn unpremultiplied_rgba(pixmap: PixmapRef<'_>) -> Vec<u8> {
    let mut out = vec![0; pixmap.data().len()];
    demultiply_row(pixmap.data(), &mut out);
    out
}

/// One pixel of `unpremultiplied_rgba`.
fn demultiply_rgba(pixel: [u8; 4]) -> [u8; 4] {
    let a = pixel[3];
    match a {
        255 => pixel,
        0 => [0, 0, 0, 0],
        _ => {
            let un =
                |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
            [un(pixel[0]), un(pixel[1]), un(pixel[2]), a]
        }
    }
}

/// Pixels per PNG band. It depends on nothing but the image, so the encoded
/// bytes are the same on every machine, however many threads deflate them.
const PNG_BAND_PIXELS: usize = 512 * 1024;
/// Filtered bytes handed to the compressor at a time (a few rows; fits the cache).
const PNG_BLOCK_BYTES: usize = 64 * 1024;

/// RGBA PNG with the Up filter and zlib-rs deflate level 2, deflated in
/// parallel bands of rows.
///
/// On chart pages rows repeat vertically, so Up beats the adaptive filter in
/// both size and speed, and zlib-rs level 2 is about as fast per core as the
/// "quick" level 1 at a much better ratio. Each band is a raw deflate stream
/// that ends on a byte boundary (a sync flush); the bands back to back are one
/// zlib stream, as in pigz. A band starts without the 32 KiB of history before
/// it, which costs well under 1% of the size at this band height.
pub(super) fn encode_png(pixmap: PixmapRef<'_>) -> Option<Vec<u8>> {
    let (width, height) = (pixmap.width() as usize, pixmap.height() as usize);
    let row_bytes = width * 4;
    let band_rows = (PNG_BAND_PIXELS / width).max(1);
    let band_count = height.div_ceil(band_rows);
    let bands = run_indexed(band_count, |index| {
        let rows = index * band_rows..((index + 1) * band_rows).min(height);
        deflate_png_band(pixmap.data(), row_bytes, rows, index + 1 == band_count)
    })
    .into_iter()
    .collect::<Option<Vec<PngBand>>>()?;

    // The zlib stream: header (32 KiB window, "fast" level hint), the bands,
    // and the Adler-32 of everything that was deflated.
    let mut adler = 1;
    for band in &bands {
        adler = adler32_combine(adler, band.adler, band.filtered_len);
    }
    let deflated: usize = bands.iter().map(|band| band.deflated.len()).sum();
    let mut out = Vec::with_capacity(deflated + 128);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut header = [0_u8; 13];
    header[..4].copy_from_slice(&pixmap.width().to_be_bytes());
    header[4..8].copy_from_slice(&pixmap.height().to_be_bytes());
    // 8 bits per channel, RGBA, deflate, adaptive filtering, not interlaced.
    header[8..].copy_from_slice(&[8, 6, 0, 0, 0]);
    write_png_chunk(&mut out, b"IHDR", &[&header])?;
    let mut parts: Vec<&[u8]> = Vec::with_capacity(bands.len() + 2);
    parts.push(&[0x78, 0x5e]);
    parts.extend(bands.iter().map(|band| band.deflated.as_slice()));
    let adler = adler.to_be_bytes();
    parts.push(&adler);
    write_png_chunk(&mut out, b"IDAT", &parts)?;
    write_png_chunk(&mut out, b"IEND", &[])?;
    Some(out)
}

/// One band of rows, filtered and deflated on its own.
struct PngBand {
    deflated: Vec<u8>,
    /// Adler-32 and length of the filtered bytes of the band.
    adler: u32,
    filtered_len: usize,
}

fn deflate_png_band(
    data: &[u8],
    row_bytes: usize,
    rows: std::ops::Range<usize>,
    last: bool,
) -> Option<PngBand> {
    use flate2::{Compress, Compression, FlushCompress};

    let mut deflate = Compress::new(Compression::new(2), false);
    let mut adler = simd_adler32::Adler32::new();
    let mut filtered_len = 0;
    let mut deflated = Vec::with_capacity(rows.len() * row_bytes / 16 + 4096);
    let mut block = Vec::with_capacity(PNG_BLOCK_BYTES + row_bytes + 1);
    // The Up filter subtracts the row above; there is none above the first row.
    let mut above = vec![0_u8; row_bytes];
    if let Some(row) = rows.start.checked_sub(1) {
        demultiply_row(&data[row * row_bytes..][..row_bytes], &mut above);
    }
    let mut current = vec![0_u8; row_bytes];
    for row in rows {
        demultiply_row(&data[row * row_bytes..][..row_bytes], &mut current);
        block.push(png::Filter::Up as u8);
        block.extend(current.iter().zip(&above).map(|(c, a)| c.wrapping_sub(*a)));
        std::mem::swap(&mut current, &mut above);
        if block.len() >= PNG_BLOCK_BYTES {
            adler.write(&block);
            filtered_len += block.len();
            deflate_into(&mut deflate, &block, &mut deflated, FlushCompress::None)?;
            block.clear();
        }
    }
    adler.write(&block);
    filtered_len += block.len();
    let flush = if last {
        FlushCompress::Finish
    } else {
        FlushCompress::Sync
    };
    deflate_into(&mut deflate, &block, &mut deflated, flush)?;
    Some(PngBand {
        deflated,
        adler: adler.finish(),
        filtered_len,
    })
}

/// Deflates all of `input` and, for a sync flush or a finish, everything the
/// compressor still holds.
fn deflate_into(
    deflate: &mut flate2::Compress,
    mut input: &[u8],
    out: &mut Vec<u8>,
    flush: flate2::FlushCompress,
) -> Option<()> {
    use flate2::{FlushCompress, Status};

    loop {
        if out.capacity() - out.len() < 4096 {
            out.reserve(PNG_BLOCK_BYTES);
        }
        let consumed = deflate.total_in();
        let status = deflate.compress_vec(input, out, flush).ok()?;
        input = &input[(deflate.total_in() - consumed) as usize..];
        let done = match flush {
            FlushCompress::Finish => status == Status::StreamEnd,
            FlushCompress::None => input.is_empty(),
            // A flush is complete once the compressor leaves output space unused.
            _ => input.is_empty() && out.len() < out.capacity(),
        };
        if done {
            return Some(());
        }
    }
}

/// Unpremultiplies a row of RGBA pixels, as Skia's
/// `Surface::read_pixels(.., AlphaType::Unpremul, ..)` does.
fn demultiply_row(row: &[u8], out: &mut [u8]) {
    let pixels = row.as_chunks::<4>().0;
    if pixels.iter().all(|pixel| pixel[3] == 255) {
        out.copy_from_slice(row);
        return;
    }
    for (out, pixel) in out.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
        *out = demultiply_rgba(*pixel);
    }
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], parts: &[&[u8]]) -> Option<()> {
    let len: usize = parts.iter().map(|part| part.len()).sum();
    // Chunk lengths are 31 bits.
    let len = u32::try_from(len)
        .ok()
        .filter(|len| *len <= i32::MAX as u32)?;
    out.extend_from_slice(&len.to_be_bytes());
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    out.extend_from_slice(kind);
    for part in parts {
        crc.update(part);
        out.extend_from_slice(part);
    }
    out.extend_from_slice(&crc.finalize().to_be_bytes());
    Some(())
}

/// The Adler-32 of two byte strings back to back, from the Adler-32 of each and
/// the length of the second (zlib's `adler32_combine`).
fn adler32_combine(first: u32, second: u32, second_len: usize) -> u32 {
    const BASE: u64 = 65521;
    let len = second_len as u64 % BASE;
    let (a1, b1) = (u64::from(first & 0xffff), u64::from(first >> 16));
    let (a2, b2) = (u64::from(second & 0xffff), u64::from(second >> 16));
    // The second string's sums started from a = 1, b = 0 instead of a1, b1.
    let a = (a1 + a2 + BASE - 1) % BASE;
    let b = (b1 + b2 + len * (a1 + BASE - 1)) % BASE;
    (b as u32) << 16 | a as u32
}

/// `f(0), f(1), .. f(count - 1)`, computed on up to `worker_threads()` threads.
fn run_indexed<T: Send>(count: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let threads = super::worker_threads().min(count);
    if threads <= 1 {
        return (0..count).map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let mut results: Vec<Option<T>> = Vec::new();
    results.resize_with(count, || None);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= count {
                            return done;
                        }
                        done.push((index, f(index)));
                    }
                })
            })
            .collect();
        for worker in workers {
            match worker.join() {
                Ok(done) => {
                    for (index, value) in done {
                        results[index] = Some(value);
                    }
                }
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    results
        .into_iter()
        .map(|value| value.expect("every index is computed once"))
        .collect()
}

/// Baseline JPEG with optimized Huffman tables through mozjpeg-rs in its
/// libjpeg-turbo-compatible mode (Annex K quantization tables, no trellis or
/// deringing): the scan data matches what libjpeg-turbo, and so Skia, writes.
/// Like Skia's default `AlphaOption::kIgnore`, the premultiplied colour is
/// encoded and alpha dropped.
pub(super) fn encode_jpeg(
    pixmap: PixmapRef<'_>,
    quality: u8,
    subsampling: JpegSubsampling,
) -> Option<Vec<u8>> {
    mozjpeg_rs::Encoder::fastest()
        .quant_tables(mozjpeg_rs::QuantTableIdx::JpegAnnexK)
        .quality(quality.clamp(1, 100))
        .subsampling(match subsampling {
            JpegSubsampling::Yuv420 => mozjpeg_rs::Subsampling::S420,
            JpegSubsampling::Yuv444 => mozjpeg_rs::Subsampling::S444,
        })
        .optimize_huffman(true)
        .encode_rgba(pixmap.data(), pixmap.width(), pixmap.height())
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adler32_combine_matches_one_pass() {
        let data: Vec<u8> = (0..200_000_u32).map(|i| (i * 31 % 251) as u8).collect();
        let adler = |bytes: &[u8]| {
            let mut hash = simd_adler32::Adler32::new();
            hash.write(bytes);
            hash.finish()
        };
        for split in [0, 1, 5552, 65_521, 131_072, data.len()] {
            let (first, second) = data.split_at(split);
            assert_eq!(
                adler32_combine(adler(first), adler(second), second.len()),
                adler(&data),
                "split at {split}"
            );
        }
    }

    #[test]
    fn png_bands_decode_to_the_source_pixels() {
        // Tall enough for several bands, with translucent and transparent pixels.
        let (width, height) = (1500_u32, 1100_u32);
        assert!((width * height) as usize > 3 * PNG_BAND_PIXELS);
        let mut pixmap = Pixmap::new(width, height).expect("pixmap");
        for (i, pixel) in pixmap
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let (x, y) = (i as u32 % width, i as u32 / width);
            let alpha = match y % 7 {
                0 => 0,
                1 => (x % 256) as u8,
                _ => 255,
            };
            let colour = [(x * 3 + y) as u8, (x ^ y) as u8, (y * 5) as u8];
            *pixel = [
                mul_div_255_round(colour[0], alpha),
                mul_div_255_round(colour[1], alpha),
                mul_div_255_round(colour[2], alpha),
                alpha,
            ];
        }
        let encoded = encode_png(pixmap.as_ref()).expect("PNG encode");
        let mut decoder = png::Decoder::new(std::io::Cursor::new(&encoded));
        decoder.set_transformations(png::Transformations::IDENTITY);
        let mut reader = decoder.read_info().expect("PNG header");
        let mut decoded = vec![0_u8; reader.output_buffer_size().expect("PNG size")];
        let info = reader.next_frame(&mut decoded).expect("PNG data");
        assert_eq!((info.width, info.height), (width, height));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(decoded, unpremultiplied_rgba(pixmap.as_ref()));
    }
}
