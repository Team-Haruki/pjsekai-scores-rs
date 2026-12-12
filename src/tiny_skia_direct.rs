//! Direct PNG/JPEG renderer on tiny-skia + skrifa (opt-in feature `image`).
//!
//! It replaced the Skia (skia-safe) renderer in 0.6.0. The layout and drawing code
//! is that renderer's, function by function; the `canvas`, `text`, `aaa` and
//! `raster` submodules reproduce what Skia rasterized on Linux, and `codec` handles
//! image decoding and PNG/JPEG encoding. Pixels are premultiplied RGBA8888.
//! Fonts come from `font_paths` / `font_dirs`; with the `system-fonts` feature,
//! families that are not registered there resolve from the system fonts.

mod aaa;
mod canvas;
mod codec;
mod raster;
#[cfg(feature = "system-fonts")]
mod system_fonts;
mod text;

use rayon::prelude::*;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tiny_skia::{Color, PathBuilder, Pixmap, PixmapMut};

use self::canvas::{Canvas, ClippedImage, Image, Paint, PaintStyle, Rect};
use self::text::{Font, FontStyle, Typeface, Unichar};

use crate::drawing::{
    CoverObject, Drawing, DrawingConfig, SpeedMark, combo_label_position, event_label,
    next_slide_path_node, speed_arrow_geometry, speed_marks,
};
use crate::fraction::Fraction;
use crate::lyric::Lyric;
use crate::notes::directional::DirectionalType;
use crate::notes::event::Event;
use crate::notes::slide::SlideType;
use crate::notes::{NO_NOTE, NoteData, NoteIdx};
use crate::score::Score;

type BezierPoints = [(f64, f64); 4];
type CustomTypefaceMap = HashMap<String, Vec<Typeface>>;
type SharedCustomTypefaces = Arc<CustomTypefaceMap>;

const CUSTOM_FONT_CACHE_MAX_ENTRIES: usize = 8;

static CUSTOM_FONT_CACHE: LazyLock<Mutex<HashMap<Vec<FontFileKey>, SharedCustomTypefaces>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static PROFILE_ENABLED: OnceLock<bool> = OnceLock::new();
/// Decoded note sprites per sprite set; at most this many sets are kept.
const NOTE_ASSET_CACHE_MAX_ENTRIES: usize = 4;
static NOTE_ASSET_CACHE: LazyLock<Mutex<HashMap<NoteAssetsKey, Arc<NoteAssets>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Recently drawn jackets, decoded (most recent last); at most this many.
const JACKET_CACHE_MAX_ENTRIES: usize = 8;
static JACKET_CACHE: LazyLock<Mutex<Vec<(FontFileKey, Image)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

const FALLBACK_FONT_FAMILIES: &[&str] = &[
    "Hiragino Sans",
    "Hiragino Kaku Gothic Pro",
    "Noto Sans CJK JP",
    "Noto Sans CJK SC",
    "Noto Sans JP",
    "Source Han Sans",
    "Source Han Sans JP",
    "Source Han Sans SC",
    "WenQuanYi Zen Hei",
    "Yu Gothic",
    "Meiryo",
    "Microsoft YaHei",
    "Avenir",
    "Helvetica Neue",
    "Arial",
    "sans-serif",
];

#[derive(Debug)]
pub enum SkiaDirectError {
    InvalidSize,
    Surface,
    RenderWorker,
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Font {
        path: PathBuf,
        source: std::io::Error,
    },
    Decode(PathBuf),
    Encode,
    /// No font to draw text with: nothing in `font_paths` / `font_dirs` and no
    /// system font fallback.
    NoFonts,
}

/// Name of this raster backend.
pub const BACKEND_NAME: &str = "tiny-skia";

#[derive(Debug, Clone, Copy)]
pub enum SkiaImageFormat {
    Png,
    /// Baseline JPEG with 4:2:0 chroma subsampling.
    Jpeg {
        quality: u8,
    },
    /// Baseline JPEG with the given chroma subsampling.
    JpegSubsampled {
        quality: u8,
        subsampling: JpegSubsampling,
    },
}

/// Chroma subsampling of JPEG output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum JpegSubsampling {
    /// Chroma at half resolution in both directions: libjpeg's and Skia's
    /// default, the smallest files.
    #[default]
    Yuv420,
    /// Chroma at full resolution: sharper coloured edges (thin lines, small
    /// coloured text), larger files.
    Yuv444,
}

impl JpegSubsampling {
    /// Parses `"420"`/`"4:2:0"` or `"444"`/`"4:4:4"`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "420" | "4:2:0" => Some(Self::Yuv420),
            "444" | "4:4:4" => Some(Self::Yuv444),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkiaRasterColorType {
    Rgba8888,
    Bgra8888,
}

impl SkiaRasterColorType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rgba8888 => "rgba8888",
            Self::Bgra8888 => "bgra8888",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SkiaRenderStats {
    pub layout: Duration,
    pub setup: Duration,
    pub draw: Duration,
    pub encode: Duration,
    pub copy: Duration,
    pub total: Duration,
}

#[derive(Debug)]
pub struct SkiaImageOutput {
    pub bytes: Vec<u8>,
    pub stats: SkiaRenderStats,
}

#[derive(Debug)]
pub struct SkiaRasterOutput {
    pub width: i32,
    pub height: i32,
    pub row_bytes: usize,
    pub color_type: SkiaRasterColorType,
    pub pixels: Vec<u8>,
    pub stats: SkiaRenderStats,
}

impl fmt::Display for SkiaDirectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SkiaDirectError::InvalidSize => f.write_str("chart has an invalid raster size"),
            SkiaDirectError::Surface => f.write_str("failed to create tiny-skia raster pixmap"),
            SkiaDirectError::RenderWorker => {
                f.write_str("tiny-skia render worker panicked or could not be started")
            }
            SkiaDirectError::Io { path, source } => {
                write!(f, "failed to read image asset {}: {source}", path.display())
            }
            SkiaDirectError::Font { path, source } => {
                write!(f, "failed to read font {}: {source}", path.display())
            }
            SkiaDirectError::Decode(path) => {
                write!(f, "failed to decode image asset {}", path.display())
            }
            SkiaDirectError::Encode => f.write_str("failed to encode raster output"),
            SkiaDirectError::NoFonts => f.write_str(
                "no fonts to draw text with: the tiny-skia backend only uses fonts passed in \
                 font_paths / font_dirs unless it is built with the `system-fonts` feature",
            ),
        }
    }
}

impl std::error::Error for SkiaDirectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SkiaDirectError::Io { source, .. } | SkiaDirectError::Font { source, .. } => {
                Some(source)
            }
            _ => None,
        }
    }
}

pub fn score_to_skia_png(
    drawing: &mut Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
) -> Result<Vec<u8>, SkiaDirectError> {
    score_to_skia_image(drawing, score, lyric, SkiaImageFormat::Png)
}

pub fn score_to_skia_jpeg(
    drawing: &mut Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
    quality: u8,
) -> Result<Vec<u8>, SkiaDirectError> {
    score_to_skia_image(drawing, score, lyric, SkiaImageFormat::Jpeg { quality })
}

pub fn score_to_skia_jpeg_with_subsampling(
    drawing: &mut Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
    quality: u8,
    subsampling: JpegSubsampling,
) -> Result<Vec<u8>, SkiaDirectError> {
    score_to_skia_image(
        drawing,
        score,
        lyric,
        SkiaImageFormat::JpegSubsampled {
            quality,
            subsampling,
        },
    )
}

pub fn score_to_skia_image(
    drawing: &mut Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
    format: SkiaImageFormat,
) -> Result<Vec<u8>, SkiaDirectError> {
    Ok(score_to_skia_image_with_stats(drawing, score, lyric, format)?.bytes)
}

pub fn score_to_skia_image_with_stats(
    drawing: &mut Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
    format: SkiaImageFormat,
) -> Result<SkiaImageOutput, SkiaDirectError> {
    render_pool()?.install(|| render_image(drawing, score, lyric, format))
}

fn render_image(
    drawing: &mut Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
    format: SkiaImageFormat,
) -> Result<SkiaImageOutput, SkiaDirectError> {
    let total_started = Instant::now();
    let prepared = prepare_render(drawing, score)?;
    let setup_started = Instant::now();
    let mut surface = Pixmap::new(prepared.width as u32, prepared.height as u32)
        .ok_or(SkiaDirectError::Surface)?;
    let (setup_duration, draw_duration) = draw_prepared(
        Canvas::new(surface.as_mut()),
        drawing,
        score,
        lyric,
        &prepared.layout,
        setup_started,
    )?;

    let encode_started = Instant::now();
    let (bytes, encoder_name) = match format {
        SkiaImageFormat::Png => (
            codec::encode_png(surface.as_ref()).ok_or(SkiaDirectError::Encode)?,
            "png",
        ),
        SkiaImageFormat::Jpeg { quality } => (
            codec::encode_jpeg(surface.as_ref(), quality.min(100), JpegSubsampling::Yuv420)
                .ok_or(SkiaDirectError::Encode)?,
            "mozjpeg-rs",
        ),
        SkiaImageFormat::JpegSubsampled {
            quality,
            subsampling,
        } => (
            codec::encode_jpeg(surface.as_ref(), quality.min(100), subsampling)
                .ok_or(SkiaDirectError::Encode)?,
            "mozjpeg-rs",
        ),
    };
    let output = SkiaImageOutput {
        bytes,
        stats: SkiaRenderStats {
            layout: prepared.layout_duration,
            setup: setup_duration,
            draw: draw_duration,
            encode: encode_started.elapsed(),
            copy: Duration::ZERO,
            total: total_started.elapsed(),
        },
    };
    log_profile(
        encoder_name,
        prepared.width,
        prepared.height,
        output.bytes.len(),
        &output.stats,
    );
    Ok(output)
}

pub fn score_to_skia_raster(
    drawing: &mut Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
) -> Result<SkiaRasterOutput, SkiaDirectError> {
    render_pool()?.install(|| render_raster(drawing, score, lyric))
}

fn render_raster(
    drawing: &mut Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
) -> Result<SkiaRasterOutput, SkiaDirectError> {
    let total_started = Instant::now();
    let prepared = prepare_render(drawing, score)?;
    // tiny-skia pixmaps are always premultiplied RGBA8888, tightly packed.
    let color_type = SkiaRasterColorType::Rgba8888;
    let row_bytes = prepared.width as usize * 4;
    let mut pixels = vec![0_u8; row_bytes * prepared.height as usize];
    let setup_started = Instant::now();
    let surface = PixmapMut::from_bytes(&mut pixels, prepared.width as u32, prepared.height as u32)
        .ok_or(SkiaDirectError::Surface)?;
    let (setup_duration, draw_duration) = draw_prepared(
        Canvas::new(surface),
        drawing,
        score,
        lyric,
        &prepared.layout,
        setup_started,
    )?;

    let output = SkiaRasterOutput {
        width: prepared.width,
        height: prepared.height,
        row_bytes,
        color_type,
        pixels,
        stats: SkiaRenderStats {
            layout: prepared.layout_duration,
            setup: setup_duration,
            draw: draw_duration,
            encode: Duration::ZERO,
            copy: Duration::ZERO,
            total: total_started.elapsed(),
        },
    };
    log_profile(
        "raw-n32",
        output.width,
        output.height,
        output.pixels.len(),
        &output.stats,
    );
    Ok(output)
}

struct PreparedRender {
    layout: Layout,
    width: i32,
    height: i32,
    layout_duration: Duration,
}

fn prepare_render(
    drawing: &mut Drawing,
    score: &mut Score,
) -> Result<PreparedRender, SkiaDirectError> {
    if drawing.skill {
        drawing.build_skill_covers(score);
    }

    let layout_started = Instant::now();
    let layout = Layout::new(&drawing.config, score);
    let layout_duration = layout_started.elapsed();
    let width = round_even(layout.final_width) as i32;
    let height = round_even(layout.final_height) as i32;
    if width <= 0 || height <= 0 {
        return Err(SkiaDirectError::InvalidSize);
    }
    Ok(PreparedRender {
        layout,
        width,
        height,
        layout_duration,
    })
}

fn draw_prepared(
    mut canvas: Canvas<'_>,
    drawing: &Drawing,
    score: &mut Score,
    lyric: Option<&Lyric>,
    layout: &Layout,
    setup_started: Instant,
) -> Result<(Duration, Duration), SkiaDirectError> {
    let styles = CssStyles::parse(&drawing.style_sheet);
    let renderer = DirectRenderer::new(drawing, styles)?;
    let setup_duration = setup_started.elapsed();
    let draw_started = Instant::now();
    renderer.draw_page(&mut canvas, score, lyric, layout)?;
    Ok((setup_duration, draw_started.elapsed()))
}

fn log_profile(encoder: &str, width: i32, height: i32, bytes: usize, stats: &SkiaRenderStats) {
    if profile_enabled() {
        eprintln!(
            "pjsekai_scores_rs.profile encoder={} image={}x{} bytes={} layout={:.4}s setup={:.4}s draw={:.4}s encode={:.4}s copy={:.4}s total={:.4}s",
            encoder,
            width,
            height,
            bytes,
            stats.layout.as_secs_f64(),
            stats.setup.as_secs_f64(),
            stats.draw.as_secs_f64(),
            stats.encode.as_secs_f64(),
            stats.copy.as_secs_f64(),
            stats.total.as_secs_f64(),
        );
    }
}

fn profile_enabled() -> bool {
    *PROFILE_ENABLED.get_or_init(|| {
        std::env::var("PJSEKAI_SCORES_PROFILE")
            .ok()
            .is_some_and(|value| !matches!(value.as_str(), "" | "0" | "false" | "False"))
    })
}

struct Layout {
    segments: Vec<Segment>,
    total_width: f64,
    max_height: f64,
    final_width: f64,
    final_height: f64,
}

struct Segment {
    start: i32,
    stop: i32,
    width: f64,
    height: f64,
}

impl Layout {
    fn new(cfg: &DrawingConfig, score: &mut Score) -> Self {
        let n_bars = score
            .active_notes
            .last()
            .map(|&idx| score.notes[idx].bar().ceil() as i32)
            .unwrap_or(0);

        let mut ranges: Vec<(i32, i32)> = Vec::new();
        let mut bar_start = 0;
        let mut event = Event::new(Fraction::zero());
        event.bpm = Some(Fraction::from_integer(120));
        event.bar_length = Some(Fraction::from_integer(4));
        event.sentence_length = Some(4);

        for i in 0..=n_bars {
            let e = score.get_event(Fraction::from_integer(i as i64));
            let current_sentence_length = e.sentence_length.unwrap_or(4);
            let previous_sentence_length = event.sentence_length.unwrap_or(4);

            if bar_start != i
                && (e.section != event.section
                    || current_sentence_length != previous_sentence_length
                    || i == bar_start + previous_sentence_length
                    || i == n_bars)
            {
                ranges.push((bar_start, i));
                bar_start = i;
            }

            event.merge_from(&e);
        }

        let mut segments = Vec::with_capacity(ranges.len());
        let mut total_width = 0.0;
        let mut max_height = 0.0;
        for (start, stop) in ranges {
            let height = cfg.time_height
                * score.get_time_delta_f64(
                    Fraction::from_integer(start as i64),
                    Fraction::from_integer(stop as i64),
                )
                + cfg.time_padding as f64 * 2.0;
            let width = cfg.lane_width as f64 * cfg.n_lanes as f64 + cfg.lane_padding as f64 * 2.0;
            total_width += width;
            if height > max_height {
                max_height = height;
            }
            segments.push(Segment {
                start,
                stop,
                width,
                height,
            });
        }

        let final_width = total_width + cfg.lane_padding as f64 * 2.0;
        let final_height = max_height
            + cfg.time_padding as f64 * 2.0
            + cfg.meta_size as f64
            + cfg.time_padding as f64 * 2.0;

        Self {
            segments,
            total_width,
            max_height,
            final_width,
            final_height,
        }
    }
}

struct DirectRenderer<'a> {
    drawing: &'a Drawing,
    styles: CssStyles,
    custom_typefaces: SharedCustomTypefaces,
    note_assets: Arc<NoteAssets>,
    font_cache: Mutex<HashMap<FontKey, Font>>,
}

impl<'a> DirectRenderer<'a> {
    fn new(drawing: &'a Drawing, styles: CssStyles) -> Result<Self, SkiaDirectError> {
        let note_assets = NoteAssets::load(&drawing.config);
        let custom_typefaces = build_font_manager(&drawing.config)?;
        if custom_typefaces.is_empty() && !system_fonts_available() {
            return Err(SkiaDirectError::NoFonts);
        }
        Ok(Self {
            drawing,
            styles,
            custom_typefaces,
            note_assets,
            font_cache: Mutex::new(HashMap::new()),
        })
    }

    fn draw_page(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        lyric: Option<&Lyric>,
        layout: &Layout,
    ) -> Result<(), SkiaDirectError> {
        let cfg = &self.drawing.config;
        let notes_snapshot = score.notes.clone();
        let mut render_index = RenderIndex::new(&score.active_notes, &notes_snapshot);
        render_index.combo_bars = cfg.combo_labels.then(|| score.combo_bars());
        let mut x_offset = 0.0;
        if renders_segment_rasters(layout) {
            // The page chrome is drawn on this thread while the workers render
            // the segments; the segments are composited over it afterwards.
            let score: &Score = score;
            let segment_rasters = self.render_segment_rasters(
                score,
                lyric,
                layout,
                &notes_snapshot,
                &render_index,
                || self.draw_page_chrome(canvas, score, layout),
            )?;
            let mut images = Vec::with_capacity(segment_rasters.len());
            for (segment, raster) in layout.segments.iter().zip(&segment_rasters) {
                let x = x_offset + cfg.lane_padding as f64;
                let y = layout.max_height - segment.height + cfg.time_padding as f64;
                images.push(ClippedImage {
                    image: &raster.image,
                    dst: rect(x, y, raster.width as f64, raster.height as f64),
                    clip: Rect::from_xywh(
                        as_f32(x),
                        as_f32(y),
                        as_f32(segment.width),
                        as_f32(segment.height),
                    ),
                    opaque: raster.opaque,
                });
                x_offset += segment.width;
            }
            canvas.draw_images_clipped(&images);
        } else {
            self.draw_page_chrome(canvas, score, layout)?;
            for segment in &layout.segments {
                let y_offset = layout.max_height - segment.height + cfg.time_padding as f64;
                canvas.save();
                canvas.clip_rect(Rect::from_xywh(
                    as_f32(x_offset + cfg.lane_padding as f64),
                    as_f32(y_offset),
                    as_f32(segment.width),
                    as_f32(segment.height),
                ));
                canvas.translate((as_f32(x_offset + cfg.lane_padding as f64), as_f32(y_offset)));
                self.draw_segment(
                    canvas,
                    score,
                    lyric,
                    segment,
                    &notes_snapshot,
                    &render_index,
                );
                canvas.restore();
                x_offset += segment.width;
            }
        }
        debug_assert!((x_offset - layout.total_width).abs() < 0.001);
        Ok(())
    }

    /// Everything on the page but the segments: background, meta area, jacket,
    /// title and subtitle.
    fn draw_page_chrome(
        &self,
        canvas: &mut Canvas<'_>,
        score: &Score,
        layout: &Layout,
    ) -> Result<(), SkiaDirectError> {
        let cfg = &self.drawing.config;
        canvas.clear(self.color("background", RGBA::WHITE).to_color());

        self.draw_rect(
            canvas,
            0.0,
            0.0,
            layout.final_width,
            layout.max_height + cfg.time_padding as f64 * 2.0,
            "background",
            RGBA::WHITE,
        );
        self.draw_rect(
            canvas,
            0.0,
            layout.max_height + cfg.time_padding as f64 * 2.0,
            layout.final_width,
            cfg.meta_size as f64 + cfg.time_padding as f64 * 2.0,
            "meta",
            RGBA::WHITE,
        );
        self.draw_line(
            canvas,
            0.0,
            layout.max_height + cfg.time_padding as f64 * 2.0,
            layout.final_width,
            layout.max_height + cfg.time_padding as f64 * 2.0,
            "meta-line",
            RGBA::rgb(0xe2, 0xe2, 0xe2),
            2.0,
        );

        self.draw_jacket(
            canvas,
            score,
            cfg.lane_padding as f64 * 2.0,
            layout.max_height + cfg.time_padding as f64 * 3.0,
            cfg.meta_size as f64,
            cfg.meta_size as f64,
        )?;

        let title = [score.meta.title.as_deref(), score.meta.artist.as_deref()]
            .iter()
            .filter_map(|x| *x)
            .collect::<Vec<_>>()
            .join(" - ");
        let title = if title.is_empty() {
            "Untitled".to_string()
        } else {
            title
        };
        self.draw_text(
            canvas,
            &title,
            (cfg.meta_size + cfg.lane_padding * 4) as f64,
            cfg.meta_size as f64 + layout.max_height + cfg.time_padding as f64 * 3.0 - 16.0,
            "title",
            TextDefaults::new(RGBA::BLACK, 96.0, 900),
            TextAnchor::Start,
        );

        let subtitle_parts: Vec<String> = [
            score
                .meta
                .difficulty
                .as_ref()
                .filter(|d| !d.is_empty() && d.parse::<f64>() != Ok(0.0))
                .map(|d| d.to_uppercase()),
            score
                .meta
                .playlevel
                .as_ref()
                .filter(|p| !p.is_empty())
                .cloned(),
            Some(format!(
                "Code by pjsekai.moe, Modified by bilibili @xfl03 (3-3.dev),Generated by {}",
                self.drawing.config.generator
            )),
        ]
        .iter()
        .filter_map(|x| x.clone())
        .collect();
        let subtitle = subtitle_parts.join(" ");
        self.draw_text(
            canvas,
            &subtitle,
            (cfg.meta_size + cfg.lane_padding * 4) as f64,
            cfg.meta_size as f64 / 3.0 + layout.max_height + cfg.time_padding as f64 * 3.0 - 8.0,
            "subtitle",
            TextDefaults::new(RGBA::BLACK, 48.0, 700),
            TextAnchor::Start,
        );
        Ok(())
    }

    /// Renders every segment on the worker pool; `while_rendering` runs
    /// alongside. A segment that panics is `SkiaDirectError::RenderWorker`.
    fn render_segment_rasters(
        &self,
        score: &Score,
        lyric: Option<&Lyric>,
        layout: &Layout,
        notes_snapshot: &[NoteData],
        render_index: &RenderIndex,
        while_rendering: impl FnOnce() -> Result<(), SkiaDirectError> + Send,
    ) -> Result<Vec<SegmentRaster>, SkiaDirectError> {
        if layout.segments.is_empty() {
            while_rendering()?;
            return Ok(Vec::new());
        }

        let drawing = self.drawing;
        let render = || {
            layout
                .segments
                .par_iter()
                .map_init(
                    || DirectRenderer {
                        drawing,
                        styles: self.styles.clone(),
                        custom_typefaces: self.custom_typefaces.clone(),
                        note_assets: Arc::clone(&self.note_assets),
                        font_cache: Mutex::new(HashMap::new()),
                    },
                    |renderer, segment| {
                        catch_panic(|| {
                            renderer.render_segment_raster(
                                score,
                                lyric,
                                segment,
                                notes_snapshot,
                                render_index,
                            )
                        })
                        .unwrap_or(Err(SkiaDirectError::RenderWorker))
                    },
                )
                .collect::<Result<Vec<_>, _>>()
        };
        let (while_rendering, rasters) = rayon::join(while_rendering, render);
        while_rendering?;
        rasters
    }

    fn render_segment_raster(
        &self,
        score: &Score,
        lyric: Option<&Lyric>,
        segment: &Segment,
        notes_snapshot: &[NoteData],
        render_index: &RenderIndex,
    ) -> Result<SegmentRaster, SkiaDirectError> {
        let width = round_even(segment.width) as i32;
        let height = round_even(segment.height) as i32;
        if width <= 0 || height <= 0 {
            return Err(SkiaDirectError::InvalidSize);
        }

        let mut segment_score = segment_score(score);
        let mut surface =
            Pixmap::new(width as u32, height as u32).ok_or(SkiaDirectError::Surface)?;
        self.draw_segment(
            &mut Canvas::new(surface.as_mut()),
            &mut segment_score,
            lyric,
            segment,
            notes_snapshot,
            render_index,
        );

        let opaque = surface
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[3] == 255);
        Ok(SegmentRaster {
            width,
            height,
            image: Arc::new(surface),
            opaque,
        })
    }

    fn draw_segment(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        lyric: Option<&Lyric>,
        segment: &Segment,
        notes_snapshot: &[NoteData],
        render_index: &RenderIndex,
    ) {
        let cfg = &self.drawing.config;
        let bar_start_f = Fraction::from_integer(segment.start as i64);
        let bar_stop_f = Fraction::from_integer(segment.stop as i64);

        self.draw_rect(
            canvas,
            0.0,
            0.0,
            segment.width,
            segment.height,
            "background",
            RGBA::WHITE,
        );
        self.draw_rect(
            canvas,
            cfg.lane_padding as f64,
            0.0,
            cfg.lane_width as f64 * cfg.n_lanes as f64,
            segment.height,
            "lane",
            RGBA::rgb(0xcf, 0xd8, 0xdc),
        );

        self.draw_segment_covers(canvas, score, bar_start_f, bar_stop_f);

        self.draw_segment_grid(canvas, score, segment, bar_stop_f);

        self.draw_event_labels(canvas, score, segment.start, segment.stop);
        if let Some(combo_bars) = render_index.combo_bars.as_deref() {
            self.draw_combo_labels(canvas, score, segment, bar_stop_f, combo_bars);
        }
        let speed_marks = speed_marks(cfg, score, bar_start_f, bar_stop_f);
        if let Some(lyric) = lyric {
            self.draw_lyrics(canvas, score, lyric, bar_start_f, bar_stop_f);
        }

        self.draw_segment_notes(
            canvas,
            score,
            notes_snapshot,
            render_index,
            bar_start_f,
            bar_stop_f,
        );
        self.draw_speed_marks(canvas, &speed_marks);
    }

    fn draw_segment_covers(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        bar_start: Fraction,
        bar_stop: Fraction,
    ) {
        for cover in &self.drawing.special_cover_objects {
            match cover {
                CoverObject::Text {
                    bar_from,
                    css_class,
                    text,
                } => self.draw_segment_text_cover(
                    canvas, score, *bar_from, css_class, text, bar_start, bar_stop,
                ),
                CoverObject::Rect {
                    bar_from,
                    css_class,
                    bar_to,
                } => self.draw_segment_rect_cover(
                    canvas, score, *bar_from, *bar_to, css_class, bar_start, bar_stop,
                ),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_segment_text_cover(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        bar_from: Fraction,
        css_class: &str,
        text: &str,
        bar_start: Fraction,
        bar_stop: Fraction,
    ) {
        if bar_from < bar_start - Fraction::from_f64(0.2)
            || bar_from >= bar_stop - Fraction::from_f64(0.1)
        {
            return;
        }
        let cfg = &self.drawing.config;
        let y = cfg.time_height * score.get_time_delta_f64(bar_from, bar_stop)
            + cfg.time_padding as f64;
        let x = cfg.lane_width as f64 * cfg.n_lanes as f64 + cfg.lane_padding as f64 * 2.0 - 3.0;
        self.draw_rotated_text(
            canvas,
            text,
            x,
            y,
            x,
            y,
            css_class,
            TextDefaults::new(RGBA::WHITE, 38.0, 400),
            TextAnchor::Start,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_segment_rect_cover(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        bar_from: Fraction,
        bar_to: Fraction,
        css_class: &str,
        bar_start: Fraction,
        bar_stop: Fraction,
    ) {
        let cover_from = bar_from.max(bar_start - Fraction::from_f64(0.2));
        let cover_to = bar_to.min(bar_stop + Fraction::from_f64(0.2));
        if cover_to <= cover_from {
            return;
        }
        let cfg = &self.drawing.config;
        let y = cfg.time_height * score.get_time_delta_f64(cover_to, bar_stop)
            + cfg.time_padding as f64;
        let height = cfg.time_height * score.get_time_delta_f64(cover_from, cover_to);
        self.draw_rect(
            canvas,
            cfg.lane_padding as f64,
            y,
            cfg.lane_width as f64 * cfg.n_lanes as f64,
            height,
            css_class,
            RGBA::rgb(0x78, 0x90, 0x9c),
        );
    }

    fn draw_segment_grid(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        segment: &Segment,
        bar_stop: Fraction,
    ) {
        self.draw_segment_lane_lines(canvas, segment.height);
        for bar in segment.start..=segment.stop {
            let bar = Fraction::from_integer(bar as i64);
            self.draw_segment_bar_line(canvas, score, bar, bar_stop);
            self.draw_segment_beat_lines(canvas, score, bar, bar_stop);
        }
    }

    fn draw_segment_lane_lines(&self, canvas: &mut Canvas<'_>, height: f64) {
        let cfg = &self.drawing.config;
        for lane in (0..=cfg.n_lanes).step_by(2) {
            let x = cfg.lane_width as f64 * lane as f64 + cfg.lane_padding as f64;
            self.draw_line(
                canvas,
                x,
                0.0,
                x,
                height,
                "lane-line",
                RGBA::rgb(0xe2, 0xe2, 0xe2),
                1.0,
            );
        }
    }

    fn draw_segment_bar_line(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        bar: Fraction,
        bar_stop: Fraction,
    ) {
        let cfg = &self.drawing.config;
        let y = cfg.time_height * score.get_time_delta_f64(bar, bar_stop) + cfg.time_padding as f64;
        let x1 = cfg.lane_padding as f64;
        let x2 = cfg.lane_width as f64 * cfg.n_lanes as f64 + x1;
        self.draw_line(
            canvas,
            x1,
            y,
            x2,
            y,
            "bar-line",
            RGBA::rgb(0xe2, 0xe2, 0xe2),
            4.0,
        );
    }

    fn draw_segment_beat_lines(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        bar: Fraction,
        bar_stop: Fraction,
    ) {
        let cfg = &self.drawing.config;
        let bar_length = score
            .get_event(bar)
            .bar_length
            .unwrap_or(Fraction::from_integer(4));
        let x1 = cfg.lane_padding as f64;
        let x2 = cfg.lane_width as f64 * cfg.n_lanes as f64 + x1;
        for beat_idx in 1..bar_length.to_f64().ceil() as i32 {
            let beat_bar = bar + Fraction::new(beat_idx as i64, 1) / bar_length;
            let y = cfg.time_height * score.get_time_delta_f64(beat_bar, bar_stop)
                + cfg.time_padding as f64;
            self.draw_line(
                canvas,
                x1,
                y,
                x2,
                y,
                "beat-line",
                RGBA::rgb(0xe2, 0xe2, 0xe2),
                1.0,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_segment_notes(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        arena: &[NoteData],
        render_index: &RenderIndex,
        bar_start: Fraction,
        bar_stop: Fraction,
    ) {
        let layers = self.collect_note_layers(render_index, arena, bar_start, bar_stop);
        let mut amongs = Vec::new();
        for &note_idx in &layers.slide_paths {
            self.draw_slide_path(canvas, score, arena, note_idx, bar_stop, &mut amongs);
        }
        for &note_idx in &layers.notes {
            self.draw_note(canvas, score, arena, note_idx, bar_stop);
        }
        for among in amongs {
            self.draw_among(
                canvas,
                among.kind,
                among.x,
                among.y,
                among.width,
                among.height,
            );
        }
        for &note_idx in layers.flicks.iter().rev() {
            self.draw_flick(canvas, score, arena, note_idx, bar_stop);
        }
        for tick in layers.ticks {
            self.draw_tick(canvas, score, arena, tick, bar_stop);
        }
    }

    fn draw_speed_marks(&self, canvas: &mut Canvas<'_>, marks: &[SpeedMark]) {
        let cfg = &self.drawing.config;
        let x1 = cfg.lane_padding as f64;
        let x2 = cfg.lane_width as f64 * cfg.n_lanes as f64 + x1;
        let magenta = RGBA::rgb(0xff, 0x33, 0xff);
        for mark in marks {
            match *mark {
                SpeedMark::Line {
                    y,
                    label_y,
                    speed,
                    condensed: false,
                } => {
                    self.draw_line(canvas, x1, y, x2, y, "speed-line", magenta, 1.0);
                    self.draw_speed_text(canvas, speed, x2, label_y);
                }
                SpeedMark::Line {
                    y,
                    label_y,
                    speed,
                    condensed: true,
                } => {
                    // `stroke-dasharray: 5 4`, drawn as separate dashes.
                    let mut x = x1;
                    while x < x2 {
                        let end = (x + 5.0).min(x2);
                        self.draw_line(canvas, x, y, end, y, "speed-line-condensed", magenta, 1.0);
                        x += 9.0;
                    }
                    self.draw_speed_text(canvas, speed, x2, label_y);
                }
                SpeedMark::Arrow { x, from_y, to_y } => {
                    let (shaft_end, head) = speed_arrow_geometry(x, from_y, to_y);
                    let line = self.styles.get("speed-trend-line");
                    let color = line
                        .stroke
                        .unwrap_or(magenta)
                        .with_alpha_factor(line.stroke_opacity.unwrap_or(0.7));
                    canvas.draw_line(
                        (as_f32(x), as_f32(from_y)),
                        (as_f32(x), as_f32(shaft_end)),
                        &stroke_paint(color, line.stroke_width.unwrap_or(1.5)),
                    );
                    let fill = self.styles.get("speed-trend-head");
                    let color = fill
                        .fill
                        .unwrap_or(magenta)
                        .with_alpha_factor(fill.fill_opacity.unwrap_or(0.7));
                    draw_polygon(canvas, &head, fill_paint(color));
                }
            }
        }
    }

    fn draw_speed_text(&self, canvas: &mut Canvas<'_>, speed: f64, x2: f64, baseline: f64) {
        self.draw_text(
            canvas,
            &format!("{}x", format_g(speed)),
            x2 - 2.0,
            baseline,
            "speed-text",
            TextDefaults::new(RGBA::rgb(0xff, 0x33, 0xff), 12.0, 400),
            TextAnchor::End,
        );
    }

    fn draw_event_labels(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        bar_start: i32,
        bar_stop: i32,
    ) {
        let bar_stop_f = Fraction::from_integer(bar_stop as i64);
        let mut print_events: Vec<Event> = Vec::new();
        let all_events = skia_sentence_events(score, bar_start, bar_stop);

        for event in &all_events {
            // Speed changes are drawn by `speed_marks`.
            if event.speed.is_some() {
                continue;
            }
            merge_skia_print_event(&mut print_events, event);
            self.draw_skia_event_flag(canvas, score, event, bar_stop_f);
        }

        for event in &print_events {
            self.draw_skia_event_text(canvas, score, event, bar_stop_f);
        }
    }

    /// The combo at each bar line of the segment, under the line's left end.
    fn draw_combo_labels(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        segment: &Segment,
        bar_stop: Fraction,
        combo_bars: &[Fraction],
    ) {
        let cfg = &self.drawing.config;
        for bar in segment.start..=segment.stop {
            let bar = Fraction::from_integer(bar.into());
            let y =
                cfg.time_height * score.get_time_delta_f64(bar, bar_stop) + cfg.time_padding as f64;
            let (x, y) = combo_label_position(cfg, y);
            self.draw_text(
                canvas,
                &Score::combo_at(combo_bars, bar).to_string(),
                x,
                y,
                "combo-text",
                TextDefaults::new(RGBA::rgb(0x00, 0x97, 0xa7), 11.0, 700),
                TextAnchor::Start,
            );
        }
    }

    fn draw_skia_event_flag(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        event: &Event,
        bar_stop: Fraction,
    ) {
        let special = skia_event_special(event);
        let y = self.drawing.config.time_height * score.get_time_delta_f64(event.bar, bar_stop)
            + self.drawing.config.time_padding as f64;
        self.draw_line(
            canvas,
            0.0,
            y,
            self.drawing.config.lane_padding as f64,
            y,
            if special {
                "event-flag"
            } else {
                "bar-count-flag"
            },
            if special {
                RGBA::rgb(0xfe, 0xe3, 0x00)
            } else {
                RGBA::WHITE
            },
            4.0,
        );
    }

    fn draw_skia_event_text(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        event: &Event,
        bar_stop: Fraction,
    ) {
        let text = event_label(event);
        if text.is_empty() {
            return;
        }
        let special = skia_event_special(event);
        let cfg = &self.drawing.config;
        let y = cfg.time_height * score.get_time_delta_f64(event.bar, bar_stop)
            + cfg.time_padding as f64;
        self.draw_rotated_text(
            canvas,
            &text,
            cfg.lane_padding as f64 + 8.0,
            y - cfg.lane_width as f64 * 1.5,
            cfg.lane_padding as f64,
            y,
            if special {
                "event-text"
            } else {
                "bar-count-text"
            },
            TextDefaults::new(
                if special {
                    RGBA::rgb(0xfe, 0xe3, 0x00)
                } else {
                    RGBA::WHITE
                },
                12.0,
                900,
            ),
            TextAnchor::Start,
        );
    }

    fn draw_lyrics(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        lyric: &Lyric,
        bar_start_f: Fraction,
        bar_stop_f: Fraction,
    ) {
        let cfg = &self.drawing.config;
        for word in &lyric.words {
            if !(bar_start_f - Fraction::from_integer(1) <= word.bar
                && word.bar < bar_stop_f + Fraction::from_integer(1))
            {
                continue;
            }
            let y = cfg.time_height * score.get_time_delta_f64(word.bar, bar_stop_f)
                + cfg.time_padding as f64;
            let x = cfg.lane_width as f64 * cfg.n_lanes as f64 + cfg.lane_padding as f64;
            self.draw_rotated_text(
                canvas,
                &word.text,
                x,
                y + 16.0,
                x,
                y,
                "lyric-text",
                TextDefaults::new(RGBA::WHITE, 12.0, 400),
                TextAnchor::Start,
            );
        }
    }

    fn collect_note_layers(
        &self,
        render_index: &RenderIndex,
        notes_snapshot: &[NoteData],
        bar_start_f: Fraction,
        bar_stop_f: Fraction,
    ) -> SegmentLayers {
        let mut layers = SegmentLayers::default();
        let window_start = bar_start_f - Fraction::from_integer(1);
        let window_stop = bar_stop_f + Fraction::from_integer(1);
        let start = render_index
            .note_bars
            .partition_point(|&bar| bar < window_start);
        let stop = render_index
            .note_bars
            .partition_point(|&bar| bar < window_stop);

        for &note_idx in &render_index.active_notes[start..stop] {
            let note = &notes_snapshot[note_idx];
            if note.is_slide() && !note_visible(note, notes_snapshot, bar_start_f, bar_stop_f) {
                continue;
            }
            self.collect_visible_note(&mut layers, render_index, notes_snapshot, note_idx, note);
        }

        let slide_stop = render_index
            .slide_start_bars
            .partition_point(|&bar| bar < window_start);
        for &note_idx in &render_index.slide_starts[..slide_stop] {
            let note = &notes_snapshot[note_idx];
            if note_visible(note, notes_snapshot, bar_start_f, bar_stop_f) {
                self.collect_visible_note(
                    &mut layers,
                    render_index,
                    notes_snapshot,
                    note_idx,
                    note,
                );
            }
        }

        layers
    }

    fn collect_visible_note(
        &self,
        layers: &mut SegmentLayers,
        render_index: &RenderIndex,
        notes_snapshot: &[NoteData],
        note_idx: NoteIdx,
        note: &NoteData,
    ) {
        collect_tick_command(layers, render_index, notes_snapshot, note_idx, note);
        match note {
            NoteData::Tap(..) => layers.notes.push(note_idx),
            NoteData::Directional(..) => {
                layers.flicks.push(note_idx);
                layers.notes.push(note_idx);
            }
            NoteData::Slide(_, slide) => collect_slide_commands(layers, note_idx, note, slide),
        }
    }

    fn draw_slide_path(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        arena: &[NoteData],
        start_idx: NoteIdx,
        bar_stop: Fraction,
        amongs: &mut Vec<AmongCommand>,
    ) {
        let (lefts, rights) =
            self.collect_skia_slide_edges(score, arena, start_idx, bar_stop, amongs);
        if lefts.is_empty() {
            return;
        }

        let is_critical = arena[start_idx].is_critical(arena);
        let is_decoration = arena[start_idx]
            .as_slide()
            .is_some_and(|slide| slide.decoration);
        let (class_name, fallback, gradient_id) = slide_paint_style(is_decoration, is_critical);

        let mut path = PathBuilder::new();
        for (i, left) in lefts.iter().enumerate() {
            if i == 0 {
                let (x, y) = point(left[0]);
                path.move_to(x, y);
            }
            let ((x1, y1), (x2, y2), (x, y)) = (point(left[1]), point(left[2]), point(left[3]));
            path.cubic_to(x1, y1, x2, y2, x, y);
        }
        for (i, right) in rights.iter().rev().enumerate() {
            if i == 0 {
                let (x, y) = point(right[3]);
                path.line_to(x, y);
            }
            let ((x1, y1), (x2, y2), (x, y)) = (point(right[2]), point(right[1]), point(right[0]));
            path.cubic_to(x1, y1, x2, y2, x, y);
        }
        path.close();
        let Some(path) = path.finish() else {
            return;
        };
        let paint = if let Some(gradient_id) = gradient_id {
            let stops = self
                .styles
                .gradient_stops(gradient_id, decoration_gradient_fallback(is_critical));
            let bounds = path.bounds();
            gradient_fill_paint(
                Rect::from_xywh(bounds.x(), bounds.y(), bounds.width(), bounds.height()),
                stops,
            )
            .unwrap_or_else(|| fill_paint(self.color(class_name, fallback)))
        } else {
            fill_paint(self.color(class_name, fallback))
        };
        canvas.draw_path(&path, &paint);
    }

    fn collect_skia_slide_edges(
        &self,
        score: &mut Score,
        arena: &[NoteData],
        start_idx: NoteIdx,
        bar_stop: Fraction,
        amongs: &mut Vec<AmongCommand>,
    ) -> (Vec<BezierPoints>, Vec<BezierPoints>) {
        let mut lefts = Vec::new();
        let mut rights = Vec::new();
        let mut current_idx = start_idx;
        loop {
            if matches!(
                SlideType::from_i32(arena[current_idx].note_type()),
                Some(SlideType::End)
            ) {
                break;
            }
            let Some(slide) = arena[current_idx].as_slide() else {
                break;
            };
            if slide.next_idx == NO_NOTE {
                break;
            }
            let (next_idx, relay_amongs) = next_slide_path_node(arena, slide.next_idx);
            let (left, right) =
                self.drawing
                    .get_bezier_coordinates(score, arena, current_idx, next_idx, bar_stop);
            self.push_skia_slide_amongs(
                score,
                arena,
                &relay_amongs,
                bar_stop,
                &left,
                &right,
                amongs,
            );
            lefts.push(left);
            rights.push(right);
            current_idx = next_idx;
        }
        (lefts, rights)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_skia_slide_amongs(
        &self,
        score: &mut Score,
        arena: &[NoteData],
        relay_amongs: &[NoteIdx],
        bar_stop: Fraction,
        left: &BezierPoints,
        right: &BezierPoints,
        amongs: &mut Vec<AmongCommand>,
    ) {
        let size = self.drawing.config.lane_width as f64;
        for &among_idx in relay_amongs {
            let y = self.drawing.config.time_height
                * score.get_time_delta_f64(arena[among_idx].bar(), bar_stop)
                + self.drawing.config.time_padding as f64;
            let x = (binary_solution_for_x(y, left) + binary_solution_for_x(y, right)) / 2.0;
            amongs.push(AmongCommand {
                kind: if arena[among_idx].is_critical(arena) {
                    AmongKind::LongAmongCritical
                } else {
                    AmongKind::LongAmong
                },
                x: x - size / 2.0,
                y: y - size / 2.0,
                width: size,
                height: size,
            });
        }
    }

    fn draw_note(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        arena: &[NoteData],
        note_idx: NoteIdx,
        bar_stop: Fraction,
    ) {
        let cfg = &self.drawing.config;
        let note = &arena[note_idx];
        if note.is_none(arena) {
            return;
        }

        let y = cfg.time_height * score.get_time_delta_f64(note.bar(), bar_stop)
            + cfg.time_padding as f64;
        let x = cfg.lane_width as f64 * (note.lane() as f64 - 2.5) + cfg.lane_padding as f64;
        let w = cfg.lane_width as f64 * (note.width() + 1) as f64;
        let h = cfg.lane_width as f64 / 64.0 * 56.0 * 2.0;

        if note.is_trend(arena) {
            self.draw_friction_among(canvas, score, arena, note_idx, bar_stop);
        }
        let note_number = skia_note_number(note, arena);

        if self.draw_note_image_asset(canvas, note_number, note.width() + 1, x, y - h / 2.0, w, h) {
            return;
        }

        let (x, w) = if matches!(note_number, 4..=6) {
            (
                cfg.lane_width as f64 * (note.lane() as f64 - 2.125) + cfg.lane_padding as f64,
                cfg.lane_width as f64 * (note.width() as f64 + 0.25),
            )
        } else {
            (x, w)
        };
        draw_vector_note_body(canvas, note_number, x, y - h / 2.0, w, h);
    }

    fn draw_friction_among(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        arena: &[NoteData],
        note_idx: NoteIdx,
        bar_stop: Fraction,
    ) {
        let cfg = &self.drawing.config;
        let note = &arena[note_idx];
        let y = cfg.time_height * score.get_time_delta_f64(note.bar(), bar_stop)
            + cfg.time_padding as f64;
        let x = cfg.lane_width as f64 * (note.lane() as f64 + note.width() as f64 / 2.0 - 2.0)
            + cfg.lane_padding as f64;
        let w = cfg.lane_width as f64 * 0.75;
        let h = cfg.lane_width as f64 * 0.75;
        let kind = if note.is_critical(arena) {
            AmongKind::FrictionCritical
        } else if note.is_directional() {
            AmongKind::FrictionFlick
        } else {
            AmongKind::FrictionLong
        };
        self.draw_among(canvas, kind, x - w / 2.0, y - h / 2.0, w, h);
    }

    fn draw_flick(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        arena: &[NoteData],
        note_idx: NoteIdx,
        bar_stop: Fraction,
    ) {
        let cfg = &self.drawing.config;
        let note = &arena[note_idx];
        if note.is_none(arena) {
            return;
        }

        let y = cfg.time_height * score.get_time_delta_f64(note.bar(), bar_stop)
            + cfg.time_padding as f64;
        let dir_type = if note.is_directional() {
            DirectionalType::from_i32(note.note_type())
        } else if note.is_slide() {
            note.as_slide().and_then(|slide| {
                if slide.directional_idx != NO_NOTE {
                    DirectionalType::from_i32(arena[slide.directional_idx].note_type())
                } else {
                    None
                }
            })
        } else {
            None
        };

        let flick_type = match dir_type {
            Some(DirectionalType::UpperLeft) => Some(DirectionalType::UpperLeft),
            Some(DirectionalType::UpperRight) => Some(DirectionalType::UpperRight),
            Some(DirectionalType::Up) => Some(DirectionalType::Up),
            Some(_) => None,
            None => Some(DirectionalType::Up),
        };
        let Some(flick_type) = flick_type else {
            return;
        };

        let width = if note.width() < 6 { note.width() } else { 6 };
        let h0 = cfg.flick_height as f64;
        let h = h0 * ((width as f64 + 3.0) / 3.0_f64).powf(0.75);
        let w = h0 * 1.5 * ((width as f64 + 0.5) / 3.0_f64).powf(0.75);
        let x = cfg.lane_width as f64 * (note.lane() as f64 - 2.0 + note.width() as f64 / 2.0)
            + cfg.lane_padding as f64;
        let bias = match flick_type {
            DirectionalType::UpperLeft => -(cfg.note_size as f64) / 4.0,
            DirectionalType::UpperRight => cfg.note_size as f64 / 4.0,
            _ => 0.0,
        };
        let is_diagonal = matches!(
            flick_type,
            DirectionalType::UpperLeft | DirectionalType::UpperRight
        );
        let is_crit = note.is_critical(arena);
        let img_x = x - w / 2.0 + bias;
        let img_y = y + cfg.note_size as f64 / 4.0 - h;
        if self.draw_flick_image_asset(
            canvas,
            is_crit,
            is_diagonal,
            matches!(flick_type, DirectionalType::UpperRight),
            width,
            img_x,
            img_y,
            w,
            h,
            x + bias,
        ) {
            return;
        }

        draw_vector_flick(
            canvas,
            is_crit,
            is_diagonal,
            matches!(flick_type, DirectionalType::UpperRight),
            img_x,
            img_y,
            w,
            h,
        );
    }

    fn draw_tick(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        arena: &[NoteData],
        tick: TickCommand,
        bar_stop: Fraction,
    ) {
        let cfg = &self.drawing.config;
        match tick {
            TickCommand::Short { bar } => {
                let y = cfg.time_height * score.get_time_delta_f64(bar, bar_stop)
                    + cfg.time_padding as f64;
                self.draw_line(
                    canvas,
                    cfg.lane_padding as f64 - cfg.tick_2_length as f64,
                    y,
                    cfg.lane_padding as f64,
                    y,
                    "tick-line",
                    RGBA::rgb(0xe2, 0xe2, 0xe2),
                    1.0,
                );
            }
            TickCommand::Text { note_idx, next_idx } => {
                let note = &arena[note_idx];
                let y = cfg.time_height * score.get_time_delta_f64(note.bar(), bar_stop)
                    + cfg.time_padding as f64;
                let next = &arena[next_idx];
                let note_bar = note.bar();
                let next_bar = next.bar();
                let bar_delta = next_bar - note_bar;
                let crosses_half_bar_boundary =
                    bar_delta.to_f64() > 0.5 && next_bar.floor() != note_bar.floor();
                let interval_frac = if next_bar == note_bar
                    || bar_delta.to_f64() > 1.0
                    || crosses_half_bar_boundary
                {
                    Fraction::from_integer(note_bar.floor() + 1) - note_bar
                } else {
                    bar_delta
                };
                self.draw_tick_with_interval(canvas, score, y, interval_frac, note.bar());
            }
        }
    }

    fn draw_tick_with_interval(
        &self,
        canvas: &mut Canvas<'_>,
        score: &mut Score,
        y: f64,
        interval: Fraction,
        bar: Fraction,
    ) {
        let cfg = &self.drawing.config;
        let event = score.get_event(bar);
        let bar_length = event.bar_length.unwrap_or(Fraction::from_integer(4));
        let interval = (interval * bar_length / Fraction::from_integer(4)).limit_denominator(100);
        if interval == Fraction::zero() {
            return;
        }

        let text = if *interval.numer() != 1 {
            format!("{}/{}", interval.numer(), interval.denom())
        } else {
            format!("/{}", interval.denom())
        };
        self.draw_line(
            canvas,
            cfg.lane_padding as f64 - cfg.tick_length as f64,
            y,
            cfg.lane_padding as f64,
            y,
            "tick-line",
            RGBA::rgb(0xe2, 0xe2, 0xe2),
            1.0,
        );
        self.draw_text(
            canvas,
            &text,
            cfg.lane_padding as f64 - 4.0,
            y - 2.0,
            "tick-text",
            TextDefaults::new(RGBA::rgb(0xe2, 0xe2, 0xe2), 12.0, 400),
            TextAnchor::End,
        );
    }

    fn draw_among(
        &self,
        canvas: &mut Canvas<'_>,
        kind: AmongKind,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) {
        if self.draw_among_image_asset(canvas, kind, x, y, width, height) {
            return;
        }
        draw_vector_among(canvas, kind, x, y, width, height);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_note_image_asset(
        &self,
        canvas: &mut Canvas<'_>,
        note_number: i32,
        width_units: i32,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> bool {
        if let Some(image) = self.note_assets.sliced_note(note_number, width_units) {
            draw_image(canvas, image, x, y, width, height);
            return true;
        }

        let name = format!("notes_{note_number}");
        let Some(image) = self.note_assets.get(&name) else {
            return false;
        };
        draw_sliced_note_image(canvas, image, x, y, width, height);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_flick_image_asset(
        &self,
        canvas: &mut Canvas<'_>,
        is_critical: bool,
        is_diagonal: bool,
        flip_right: bool,
        width_lanes: i32,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        origin_x: f64,
    ) -> bool {
        let name = format!(
            "notes_flick_arrow{}_{:02}{}",
            if is_critical { "_crtcl" } else { "" },
            width_lanes,
            if is_diagonal { "_diagonal" } else { "" },
        );
        let Some(image) = self.note_assets.get(&name) else {
            return false;
        };
        if flip_right {
            canvas.save();
            canvas.translate((as_f32(origin_x), 0.0));
            canvas.scale((-1.0, 1.0));
            canvas.translate((as_f32(-origin_x), 0.0));
            draw_image(canvas, image, x, y, width, height);
            canvas.restore();
        } else {
            draw_image(canvas, image, x, y, width, height);
        }
        true
    }

    fn draw_among_image_asset(
        &self,
        canvas: &mut Canvas<'_>,
        kind: AmongKind,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> bool {
        let name = match kind {
            AmongKind::LongAmong => "notes_long_among",
            AmongKind::LongAmongCritical => "notes_long_among_crtcl",
            AmongKind::FrictionLong => "notes_friction_among_long",
            AmongKind::FrictionFlick => "notes_friction_among_flick",
            AmongKind::FrictionCritical => "notes_friction_among_crtcl",
        };
        let Some(image) = self.note_assets.get(name) else {
            return false;
        };
        draw_image(canvas, image, x, y, width, height);
        true
    }

    fn draw_jacket(
        &self,
        canvas: &mut Canvas<'_>,
        score: &Score,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> Result<(), SkiaDirectError> {
        let rect = Rect::from_xywh(as_f32(x), as_f32(y), as_f32(width), as_f32(height));
        let jacket = score.meta.jacket.as_deref().filter(|s| !s.is_empty());
        let Some(path) = jacket.and_then(local_image_path) else {
            self.draw_jacket_placeholder(canvas, x, y, width, height);
            return Ok(());
        };

        let image = load_jacket(&path)?;
        canvas.draw_image_rect(&image, None, rect);
        Ok(())
    }

    fn draw_jacket_placeholder(
        &self,
        canvas: &mut Canvas<'_>,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) {
        let fill = self.color("lane", RGBA::rgb(0xcf, 0xd8, 0xdc));
        canvas.draw_rect(rect(x, y, width, height), &fill_paint(fill));
        self.draw_line(
            canvas,
            x,
            y,
            x + width,
            y + height,
            "meta-line",
            RGBA::rgb(0xe2, 0xe2, 0xe2),
            2.0,
        );
        self.draw_line(
            canvas,
            x + width,
            y,
            x,
            y + height,
            "meta-line",
            RGBA::rgb(0xe2, 0xe2, 0xe2),
            2.0,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rect(
        &self,
        canvas: &mut Canvas<'_>,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        class_name: &str,
        fallback: RGBA,
    ) {
        let paint = fill_paint(self.color(class_name, fallback));
        canvas.draw_rect(rect(x, y, width, height), &paint);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_line(
        &self,
        canvas: &mut Canvas<'_>,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        class_name: &str,
        fallback: RGBA,
        fallback_width: f32,
    ) {
        let style = self.styles.get(class_name);
        let color = style.stroke.unwrap_or(fallback);
        let width = style.stroke_width.unwrap_or(fallback_width);
        let paint = stroke_paint(color, width);
        canvas.draw_line((as_f32(x1), as_f32(y1)), (as_f32(x2), as_f32(y2)), &paint);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        canvas: &mut Canvas<'_>,
        text: &str,
        x: f64,
        y: f64,
        class_name: &str,
        defaults: TextDefaults,
        anchor: TextAnchor,
    ) {
        if text.is_empty() {
            return;
        }
        let style = self.styles.get(class_name);
        let color = style.fill.unwrap_or(defaults.color);
        let size = style.font_size.unwrap_or(defaults.size);
        let weight = style.font_weight.unwrap_or(defaults.weight);
        let font = self.font(size, weight, style.font_families.as_deref(), text);
        let mut draw_x = x;
        if matches!(anchor, TextAnchor::End) {
            let width = font.measure_str(text);
            draw_x -= width as f64;
        }
        let glyphs = font.glyphs(text, (as_f32(draw_x), as_f32(y)), canvas.transform());
        canvas.draw_glyphs(
            &glyphs,
            color.to_color(),
            text::glyph_coverage_lut(color.to_color()),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rotated_text(
        &self,
        canvas: &mut Canvas<'_>,
        text: &str,
        x: f64,
        y: f64,
        pivot_x: f64,
        pivot_y: f64,
        class_name: &str,
        defaults: TextDefaults,
        anchor: TextAnchor,
    ) {
        canvas.save();
        canvas.translate((as_f32(pivot_x), as_f32(pivot_y)));
        canvas.rotate(-90.0);
        self.draw_text(
            canvas,
            text,
            x - pivot_x,
            y - pivot_y,
            class_name,
            defaults,
            anchor,
        );
        canvas.restore();
    }

    fn color(&self, class_name: &str, fallback: RGBA) -> RGBA {
        self.styles.get(class_name).fill.unwrap_or(fallback)
    }

    fn font(&self, size: f32, weight: i32, font_families: Option<&[String]>, text: &str) -> Font {
        let required_cjk_glyphs = required_cjk_glyphs(text);
        let key = FontKey::new(size, weight, font_families, &required_cjk_glyphs);
        let mut cache = self.font_cache.lock().expect("font cache lock poisoned");
        if let Some(font) = cache.get(&key) {
            return font.clone();
        }

        let bold = weight >= 700;
        let style = if bold {
            FontStyle::bold()
        } else {
            FontStyle::normal()
        };
        let typeface = font_families
            .into_iter()
            .flatten()
            .map(String::as_str)
            .chain(FALLBACK_FONT_FAMILIES.iter().copied())
            .filter_map(|family| self.match_font_family(family, style, &required_cjk_glyphs))
            .next()
            // The default typeface: the closest custom font, else a system one.
            .or_else(|| self.match_any_custom_font(style, &required_cjk_glyphs))
            .or_else(|| system_default_typeface(style, &required_cjk_glyphs));
        let mut font = if let Some(typeface) = typeface {
            Font::new(typeface, Some(size))
        } else {
            let mut font = Font::default();
            font.set_size(size);
            font
        };
        font.set_subpixel(true);
        if bold {
            font.set_embolden(true);
        }
        cache.insert(key, font.clone());
        font
    }

    fn match_font_family(
        &self,
        family: &str,
        style: FontStyle,
        required_cjk_glyphs: &[Unichar],
    ) -> Option<Typeface> {
        let family = family.trim();
        if family.is_empty() {
            return None;
        }

        // Registered font files first, then (feature `system-fonts`) the system
        // fonts, which also resolve generic families such as `sans-serif`.
        self.match_custom_font_family(family, style, required_cjk_glyphs)
            .or_else(|| system_match_family(family, style, required_cjk_glyphs))
    }

    fn match_custom_font_family(
        &self,
        family: &str,
        style: FontStyle,
        required_cjk_glyphs: &[Unichar],
    ) -> Option<Typeface> {
        let requested = normalize_family_lookup(family);
        let candidates = self.custom_typefaces.get(&requested)?;
        let best = candidates
            .iter()
            .filter(|typeface| typeface_supports_glyphs(typeface, required_cjk_glyphs))
            .min_by_key(|typeface| font_style_distance(typeface.font_style(), style))?;
        Some(best.clone())
    }

    fn match_any_custom_font(
        &self,
        style: FontStyle,
        required_cjk_glyphs: &[Unichar],
    ) -> Option<Typeface> {
        self.custom_typefaces
            .values()
            .flatten()
            .filter(|typeface| typeface_supports_glyphs(typeface, required_cjk_glyphs))
            .min_by_key(|typeface| font_style_distance(typeface.font_style(), style))
            .cloned()
    }
}

#[derive(Default)]
struct SegmentLayers {
    slide_paths: Vec<NoteIdx>,
    notes: Vec<NoteIdx>,
    flicks: Vec<NoteIdx>,
    ticks: Vec<TickCommand>,
}

struct SegmentRaster {
    width: i32,
    height: i32,
    image: Image,
    /// Every pixel is opaque (the usual case: the background fills the segment).
    opaque: bool,
}

struct RenderIndex {
    active_notes: Vec<NoteIdx>,
    note_bars: Vec<Fraction>,
    slide_starts: Vec<NoteIdx>,
    slide_start_bars: Vec<Fraction>,
    next_ticks: Vec<NoteIdx>,
    /// Sorted judgment bars for the combo labels, when they are enabled.
    combo_bars: Option<Vec<Fraction>>,
}

impl RenderIndex {
    fn new(active_notes: &[NoteIdx], notes: &[NoteData]) -> Self {
        let active_notes = active_notes.to_vec();
        let note_bars = active_notes
            .iter()
            .map(|&idx| notes[idx].bar())
            .collect::<Vec<_>>();
        let slide_starts = active_notes
            .iter()
            .copied()
            .filter(|&idx| {
                matches!(
                    notes[idx],
                    NoteData::Slide(_, ref slide)
                        if matches!(SlideType::from_i32(notes[idx].note_type()), Some(SlideType::Start))
                            && slide.head_idx != NO_NOTE
                )
            })
            .collect::<Vec<_>>();
        let slide_start_bars = slide_starts
            .iter()
            .map(|&idx| notes[idx].bar())
            .collect::<Vec<_>>();

        let mut next_ticks = vec![NO_NOTE; notes.len()];
        let tick_notes = active_notes
            .iter()
            .copied()
            .filter(|&idx| notes[idx].is_tick(notes) == Some(true))
            .collect::<Vec<_>>();
        let mut group_start = 0;
        while group_start < tick_notes.len() {
            let group_bar = notes[tick_notes[group_start]].bar();
            let mut group_end = group_start + 1;
            while group_end < tick_notes.len() && notes[tick_notes[group_end]].bar() == group_bar {
                group_end += 1;
            }

            let next_group_idx = tick_notes.get(group_end).copied();
            for &idx in &tick_notes[group_start..group_end] {
                next_ticks[idx] = next_group_idx.unwrap_or(idx);
            }
            group_start = group_end;
        }

        Self {
            active_notes,
            note_bars,
            slide_starts,
            slide_start_bars,
            next_ticks,
            combo_bars: None,
        }
    }
}

enum TickCommand {
    Short {
        bar: Fraction,
    },
    Text {
        note_idx: NoteIdx,
        next_idx: NoteIdx,
    },
}

struct AmongCommand {
    kind: AmongKind,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Clone, Copy)]
enum AmongKind {
    LongAmong,
    LongAmongCritical,
    FrictionLong,
    FrictionFlick,
    FrictionCritical,
}

#[derive(Clone)]
struct NoteAssets {
    images: HashMap<String, Image>,
    sliced_notes: HashMap<NoteBodyKey, Image>,
}

/// Identifies a decoded sprite set: every sprite file (path, modified time,
/// size) and the lane width the note bodies are pre-sliced for.
#[derive(Clone, Hash, PartialEq, Eq)]
struct NoteAssetsKey {
    lane_width: i32,
    files: Vec<(String, FontFileKey)>,
}

impl NoteAssets {
    /// The decoded sprites for `cfg`, shared between renders (and threads) while
    /// the files are unchanged, like the custom font cache.
    fn load(cfg: &DrawingConfig) -> Arc<Self> {
        let paths = note_asset_names()
            .into_iter()
            .filter_map(|name| note_asset_path(cfg, &name).map(|path| (name, path)))
            .collect::<Vec<_>>();
        let key = NoteAssetsKey {
            lane_width: cfg.lane_width,
            files: paths
                .iter()
                .filter_map(|(name, path)| Some((name.clone(), file_key(path)?)))
                .collect(),
        };
        if let Some(assets) = NOTE_ASSET_CACHE
            .lock()
            .expect("note asset cache lock poisoned")
            .get(&key)
        {
            return Arc::clone(assets);
        }
        let assets = Arc::new(Self::decode(cfg, &paths));
        let mut cache = NOTE_ASSET_CACHE
            .lock()
            .expect("note asset cache lock poisoned");
        if cache.len() >= NOTE_ASSET_CACHE_MAX_ENTRIES {
            cache.clear();
        }
        cache.insert(key, Arc::clone(&assets));
        assets
    }

    fn decode(cfg: &DrawingConfig, paths: &[(String, PathBuf)]) -> Self {
        // Decoding the ~40 sprites with the pure-Rust `png` crate runs in parallel.
        // A sprite that fails to decode, even by a panic, is left out.
        let images: HashMap<String, Image> = paths
            .par_iter()
            .filter_map(|(name, path)| {
                let bytes = fs::read(path).ok()?;
                let image = catch_panic(|| codec::decode_image(&bytes))??;
                Some((name.clone(), Arc::new(image)))
            })
            .collect();

        let mut sliced_notes = HashMap::new();
        let note_height = cfg.lane_width as f64 / 64.0 * 56.0 * 2.0;
        for note_number in 0..=6 {
            let name = format!("notes_{note_number}");
            let Some(image) = images.get(&name) else {
                continue;
            };
            for width_units in 1..=13 {
                let width = cfg.lane_width as f64 * width_units as f64;
                if let Some(sliced) = render_sliced_note_image(image, width, note_height) {
                    sliced_notes.insert(
                        NoteBodyKey {
                            note_number,
                            width_units,
                        },
                        sliced,
                    );
                }
            }
        }

        Self {
            images,
            sliced_notes,
        }
    }

    fn get(&self, name: &str) -> Option<&Image> {
        self.images.get(name)
    }

    fn sliced_note(&self, note_number: i32, width_units: i32) -> Option<&Image> {
        self.sliced_notes.get(&NoteBodyKey {
            note_number,
            width_units,
        })
    }
}

fn build_font_manager(config: &DrawingConfig) -> Result<SharedCustomTypefaces, SkiaDirectError> {
    let font_paths = collect_font_paths(config);
    if font_paths.is_empty() {
        return Ok(Arc::new(HashMap::new()));
    }
    let cache_key = font_cache_key(&font_paths)?;

    if let Some(custom_typefaces) = CUSTOM_FONT_CACHE
        .lock()
        .expect("custom font cache lock poisoned")
        .get(&cache_key)
        .cloned()
    {
        return Ok(custom_typefaces);
    }

    let mut custom_typefaces = HashMap::<String, Vec<Typeface>>::new();
    for path in &font_paths {
        let bytes = fs::read(path.as_path()).map_err(|source| SkiaDirectError::Font {
            path: path.clone(),
            source,
        })?;
        for typeface in text::load_typefaces_from_data(bytes) {
            register_custom_typeface(&mut custom_typefaces, typeface);
        }
    }

    let custom_typefaces = Arc::new(custom_typefaces);
    let mut cache = CUSTOM_FONT_CACHE
        .lock()
        .expect("custom font cache lock poisoned");
    if cache.len() >= CUSTOM_FONT_CACHE_MAX_ENTRIES {
        cache.clear();
    }
    cache.insert(cache_key, Arc::clone(&custom_typefaces));

    Ok(custom_typefaces)
}

fn collect_font_paths(config: &DrawingConfig) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for path in &config.font_paths {
        let path = PathBuf::from(path);
        if is_font_path(&path) {
            paths.push(path);
        }
    }
    for dir in &config.font_dirs {
        collect_font_paths_from_dir(Path::new(dir), &mut paths);
    }
    paths.sort();
    paths.dedup();
    paths
}

fn collect_font_paths_from_dir(dir: &Path, paths: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_font_paths_from_dir(&path, paths);
        } else if is_font_path(&path) {
            paths.push(path);
        }
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct FontFileKey {
    path: PathBuf,
    modified_nanos: Option<u128>,
    len: u64,
}

fn font_cache_key(font_paths: &[PathBuf]) -> Result<Vec<FontFileKey>, SkiaDirectError> {
    font_paths
        .iter()
        .map(|path| {
            let metadata = fs::metadata(path).map_err(|source| SkiaDirectError::Font {
                path: path.clone(),
                source,
            })?;
            Ok(FontFileKey {
                path: path.clone(),
                modified_nanos: metadata.modified().ok().and_then(system_time_nanos),
                len: metadata.len(),
            })
        })
        .collect()
}

/// The decoded jacket at `path`, from a small per-process cache keyed like the
/// font cache (path, modified time, size): charts of the same song are
/// usually rendered more than once (difficulties, re-requests).
fn load_jacket(path: &Path) -> Result<Image, SkiaDirectError> {
    let key = file_key(path);
    if let Some(key) = &key {
        let mut cache = JACKET_CACHE.lock().expect("jacket cache lock poisoned");
        if let Some(index) = cache.iter().position(|(cached, _)| cached == key) {
            let entry = cache.remove(index);
            let image = entry.1.clone();
            cache.push(entry);
            return Ok(image);
        }
    }
    let bytes = fs::read(path).map_err(|source| SkiaDirectError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let image = Arc::new(
        codec::decode_image(&bytes).ok_or_else(|| SkiaDirectError::Decode(path.to_path_buf()))?,
    );
    if let Some(key) = key {
        let mut cache = JACKET_CACHE.lock().expect("jacket cache lock poisoned");
        if cache.len() >= JACKET_CACHE_MAX_ENTRIES {
            cache.remove(0);
        }
        cache.push((key, image.clone()));
    }
    Ok(image)
}

fn file_key(path: &Path) -> Option<FontFileKey> {
    let metadata = fs::metadata(path).ok()?;
    Some(FontFileKey {
        path: path.to_path_buf(),
        modified_nanos: metadata.modified().ok().and_then(system_time_nanos),
        len: metadata.len(),
    })
}

fn system_time_nanos(time: SystemTime) -> Option<u128> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_nanos())
}

fn is_font_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("ttf")
                || extension.eq_ignore_ascii_case("otf")
                || extension.eq_ignore_ascii_case("ttc")
        })
}

fn register_custom_typeface(
    custom_typefaces: &mut HashMap<String, Vec<Typeface>>,
    typeface: Typeface,
) {
    let mut names = typeface.family_names().to_vec();
    names.push(typeface.family_name());
    if let Some(post_script_name) = typeface.post_script_name() {
        names.push(post_script_name);
    }

    for name in names {
        let name = normalize_family_lookup(&name);
        if !name.is_empty() {
            custom_typefaces
                .entry(name)
                .or_default()
                .push(typeface.clone());
        }
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct NoteBodyKey {
    note_number: i32,
    width_units: i32,
}

fn note_asset_names() -> Vec<String> {
    let mut names = Vec::new();
    for note_number in 0..=6 {
        names.push(format!("notes_{note_number}"));
    }
    names.extend(
        [
            "notes_long_among",
            "notes_long_among_crtcl",
            "notes_friction_among_long",
            "notes_friction_among_flick",
            "notes_friction_among_crtcl",
        ]
        .into_iter()
        .map(str::to_string),
    );
    for critical in [false, true] {
        for width in 1..=6 {
            for diagonal in [false, true] {
                names.push(format!(
                    "notes_flick_arrow{}_{:02}{}",
                    if critical { "_crtcl" } else { "" },
                    width,
                    if diagonal { "_diagonal" } else { "" },
                ));
            }
        }
    }
    names
}

fn note_asset_path(cfg: &DrawingConfig, name: &str) -> Option<PathBuf> {
    if cfg.note_host.starts_with("http://") || cfg.note_host.starts_with("https://") {
        return None;
    }
    let host = cfg
        .note_host
        .strip_prefix("file://")
        .unwrap_or(&cfg.note_host);
    let path = Path::new(host).join(format!("{}.{}", name, cfg.note_asset_extension));
    if path.exists() { Some(path) } else { None }
}

/// Whether the segments are drawn into rasters of their own and composited,
/// rather than straight onto the page. The two ways place text and edges a
/// fraction of a pixel apart, so the choice follows from the chart alone: not
/// from the size of the pool, with which the pixels would change from one
/// machine to the next. A pool of one thread renders the rasters in turn.
fn renders_segment_rasters(layout: &Layout) -> bool {
    layout.segments.len() > 1
}

#[cfg(feature = "system-fonts")]
fn system_fonts_available() -> bool {
    system_fonts::available()
}

#[cfg(not(feature = "system-fonts"))]
fn system_fonts_available() -> bool {
    false
}

#[cfg(feature = "system-fonts")]
fn system_match_family(
    family: &str,
    style: FontStyle,
    required_glyphs: &[Unichar],
) -> Option<Typeface> {
    system_fonts::match_family(family, style, required_glyphs)
}

#[cfg(not(feature = "system-fonts"))]
fn system_match_family(_: &str, _: FontStyle, _: &[Unichar]) -> Option<Typeface> {
    None
}

#[cfg(feature = "system-fonts")]
fn system_default_typeface(style: FontStyle, required_glyphs: &[Unichar]) -> Option<Typeface> {
    system_fonts::default_typeface(style, required_glyphs)
}

#[cfg(not(feature = "system-fonts"))]
fn system_default_typeface(_: FontStyle, _: &[Unichar]) -> Option<Typeface> {
    None
}

/// The worker pool every render of the process runs in, started by the first
/// one (`RAYON_NUM_THREADS` sizes it; the default is `available_parallelism`).
/// A thread per segment and per band, as before 0.6.1, spent more time creating
/// threads than drawing once several renders ran at the same time.
///
/// The pool belongs to the process that started it: threads do not exist in a
/// forked child, where a render would wait on them forever, so a child starts
/// a pool of its own. That is also why this is not rayon's global pool.
///
/// `SkiaDirectError::RenderWorker` if the threads cannot be started.
fn render_pool() -> Result<Arc<rayon::ThreadPool>, SkiaDirectError> {
    static POOL: Mutex<Option<(u32, Arc<rayon::ThreadPool>)>> = Mutex::new(None);

    let process = std::process::id();
    let mut pool = POOL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((owner, threads)) = pool.as_ref()
        && *owner == process
    {
        return Ok(Arc::clone(threads));
    }
    let threads = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .thread_name(|index| format!("pjs-render-{index}"))
            .build()
            .map_err(|_| SkiaDirectError::RenderWorker)?,
    );
    if let Some((_, inherited)) = pool.replace((process, Arc::clone(&threads))) {
        // Left over from the parent of a fork, and never dropped: it has no
        // threads to shut down here, and a shutdown would take locks that the
        // parent's threads may have held when the process was forked.
        let _inherited = std::mem::ManuallyDrop::new(inherited);
    }
    Ok(threads)
}

/// Threads of the pool the current render runs in.
fn worker_threads() -> usize {
    rayon::current_num_threads()
}

/// `f()`, or `None` if it panics: a task on the pool must not take the render
/// that waits for it down with a panic of its own.
fn catch_panic<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

fn segment_score(source: &Score) -> Score {
    Score {
        meta: source.meta.clone(),
        notes: Vec::new(),
        active_notes: source.active_notes.clone(),
        events: source.events.clone(),
        timed_events_cache: source.timed_events_cache.clone(),
        time_cache: HashMap::new(),
        time_f64_cache: HashMap::new(),
    }
}

#[derive(Clone, Copy)]
enum TextAnchor {
    Start,
    End,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct FontKey {
    size_bits: u32,
    weight: i32,
    family_hash: u64,
    cjk_hash: u64,
}

impl FontKey {
    fn new(
        size: f32,
        weight: i32,
        font_families: Option<&[String]>,
        required_cjk_glyphs: &[Unichar],
    ) -> Self {
        Self {
            size_bits: size.to_bits(),
            weight,
            family_hash: hash_font_families(font_families),
            cjk_hash: hash_required_glyphs(required_cjk_glyphs),
        }
    }
}

#[derive(Clone, Copy)]
struct TextDefaults {
    color: RGBA,
    size: f32,
    weight: i32,
}

impl TextDefaults {
    fn new(color: RGBA, size: f32, weight: i32) -> Self {
        Self {
            color,
            size,
            weight,
        }
    }
}

fn collect_tick_command(
    layers: &mut SegmentLayers,
    render_index: &RenderIndex,
    arena: &[NoteData],
    note_idx: NoteIdx,
    note: &NoteData,
) {
    match note.is_tick(arena) {
        Some(true) => layers.ticks.push(TickCommand::Text {
            note_idx,
            next_idx: render_index.next_ticks[note_idx],
        }),
        Some(false) => layers.ticks.push(TickCommand::Short { bar: note.bar() }),
        None => {}
    }
}

fn skia_sentence_events(score: &Score, bar_start: i32, bar_stop: i32) -> Vec<Event> {
    let visible_from = Fraction::from_integer(bar_start as i64 - 1);
    let visible_to = Fraction::from_integer(bar_stop as i64 + 1);
    let mut events = (bar_start..=bar_stop)
        .map(|bar| Event::new(Fraction::from_integer(bar as i64)))
        .collect::<Vec<_>>();
    events.extend(
        score
            .events
            .iter()
            .filter(|event| visible_from <= event.bar && event.bar < visible_to)
            .cloned(),
    );
    events.sort_by(|left, right| {
        left.bar
            .partial_cmp(&right.bar)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    events
}

fn merge_skia_print_event(events: &mut Vec<Event>, event: &Event) {
    let Some(last) = events.last_mut() else {
        events.push(event.clone());
        return;
    };
    if (event.bar - last.bar).to_f64() <= 1.0 / 16.0 {
        last.merge_from(event);
    } else {
        events.push(event.clone());
    }
}

fn skia_event_special(event: &Event) -> bool {
    event.bpm.is_some()
        || event.bar_length.is_some()
        || event.speed.is_some()
        || event.section.is_some()
        || event.text.is_some()
}

fn collect_slide_commands(
    layers: &mut SegmentLayers,
    note_idx: NoteIdx,
    note: &NoteData,
    slide: &crate::notes::slide::Slide,
) {
    if slide.decoration {
        collect_decoration_slide_commands(layers, note_idx, note, slide);
        return;
    }
    match SlideType::from_i32(note.note_type()) {
        Some(SlideType::Start) => {
            layers.slide_paths.push(note_idx);
            layers.notes.push(note_idx);
        }
        Some(SlideType::End) => {
            if slide.directional_idx != NO_NOTE {
                layers.flicks.push(note_idx);
            }
            layers.notes.push(note_idx);
        }
        _ => {}
    }
}

fn collect_decoration_slide_commands(
    layers: &mut SegmentLayers,
    note_idx: NoteIdx,
    note: &NoteData,
    slide: &crate::notes::slide::Slide,
) {
    if matches!(
        SlideType::from_i32(note.note_type()),
        Some(SlideType::Start)
    ) {
        layers.slide_paths.push(note_idx);
    }
    if slide.tap_idx == NO_NOTE {
        return;
    }
    layers.notes.push(slide.tap_idx);
    if slide.directional_idx != NO_NOTE {
        layers.flicks.push(note_idx);
    }
}

fn skia_note_number(note: &NoteData, arena: &[NoteData]) -> i32 {
    if note.is_trend(arena) {
        return if note.is_critical(arena) {
            5
        } else if note.is_directional() {
            6
        } else {
            4
        };
    }
    if note.is_critical(arena) {
        return 0;
    }
    if note.is_directional() {
        return 3;
    }
    if !note.is_slide() {
        return 2;
    }
    let directional_end = matches!(SlideType::from_i32(note.note_type()), Some(SlideType::End))
        && note
            .as_slide()
            .is_some_and(|slide| slide.directional_idx != NO_NOTE);
    if directional_end { 3 } else { 1 }
}

fn skia_bar_visible(bar: Fraction, bar_start: Fraction, bar_stop: Fraction) -> bool {
    bar_start - Fraction::from_integer(1) <= bar && bar < bar_stop + Fraction::from_integer(1)
}

fn skia_slide_visible(
    head_idx: NoteIdx,
    arena: &[NoteData],
    bar_start: Fraction,
    bar_stop: Fraction,
) -> bool {
    if head_idx == NO_NOTE {
        return false;
    }
    let mut current_idx = next_skia_visible_slide_path_node(head_idx, arena);
    let mut found_before = false;
    while let Some(note_idx) = current_idx {
        let bar = arena[note_idx].bar();
        if skia_bar_visible(bar, bar_start, bar_stop) {
            return true;
        }
        if bar < bar_start - Fraction::from_integer(1) {
            found_before = true;
        } else if found_before && bar_stop + Fraction::from_integer(1) < bar {
            return true;
        }
        current_idx = following_skia_visible_slide_path_node(note_idx, arena);
    }
    false
}

fn next_skia_visible_slide_path_node(start_idx: NoteIdx, arena: &[NoteData]) -> Option<NoteIdx> {
    let mut note_idx = start_idx;
    loop {
        let note = &arena[note_idx];
        let slide = note.as_slide()?;
        if slide.is_path(note.note_type()) {
            return Some(note_idx);
        }
        if slide.next_idx == NO_NOTE {
            return None;
        }
        note_idx = slide.next_idx;
    }
}

fn following_skia_visible_slide_path_node(
    note_idx: NoteIdx,
    arena: &[NoteData],
) -> Option<NoteIdx> {
    let next_idx = arena[note_idx].as_slide()?.next_idx;
    (next_idx != NO_NOTE)
        .then(|| next_skia_visible_slide_path_node(next_idx, arena))
        .flatten()
}

fn slide_paint_style(
    decoration: bool,
    critical: bool,
) -> (&'static str, RGBA, Option<&'static str>) {
    match (decoration, critical) {
        (true, true) => (
            "decoration-critical",
            RGBA::rgba(0xfc, 0xf1, 0xc3, 0x99),
            Some("decoration-critical-gradient"),
        ),
        (true, false) => (
            "decoration",
            RGBA::rgba(0xc9, 0xfc, 0xe2, 0x99),
            Some("decoration-gradient"),
        ),
        (false, true) => ("slide-critical", RGBA::rgba(0xfc, 0xf1, 0xc3, 0xcc), None),
        (false, false) => ("slide", RGBA::rgba(0xc9, 0xfc, 0xe2, 0xcc), None),
    }
}

fn note_visible(
    note: &NoteData,
    arena: &[NoteData],
    bar_start_f: Fraction,
    bar_stop_f: Fraction,
) -> bool {
    if !note.is_slide() {
        return skia_bar_visible(note.bar(), bar_start_f, bar_stop_f);
    }
    note.as_slide()
        .is_some_and(|slide| skia_slide_visible(slide.head_idx, arena, bar_start_f, bar_stop_f))
}

fn binary_solution_for_x(y: f64, curve: &BezierPoints) -> f64 {
    binary_solution_for_x_inner(y, curve, 0.0, 1.0, 0.1, 100)
}

fn binary_solution_for_x_inner(
    y: f64,
    curve: &BezierPoints,
    start: f64,
    end: f64,
    epsilon: f64,
    max_depth: u32,
) -> f64 {
    let t = (start + end) / 2.0;
    let t1 = 1.0 - t;
    let px = curve[0].0 * t1 * t1 * t1
        + curve[1].0 * 3.0 * t1 * t1 * t
        + curve[2].0 * 3.0 * t1 * t * t
        + curve[3].0 * t * t * t;
    let py = curve[0].1 * t1 * t1 * t1
        + curve[1].1 * 3.0 * t1 * t1 * t
        + curve[2].1 * 3.0 * t1 * t * t
        + curve[3].1 * t * t * t;

    if (py - y).abs() < epsilon || max_depth == 0 {
        px
    } else if py > y {
        binary_solution_for_x_inner(y, curve, t, end, epsilon, max_depth - 1)
    } else {
        binary_solution_for_x_inner(y, curve, start, t, epsilon, max_depth - 1)
    }
}

fn draw_vector_note_body(
    canvas: &mut Canvas<'_>,
    note_number: i32,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    let p = note_palette(note_number);
    let long_bar = matches!(note_number, 4..=6);
    let body_x = x + width * 0.08;
    let body_y = y + if long_bar {
        height * 0.28
    } else {
        height * 0.22
    };
    let body_w = width * 0.84;
    let body_h = if long_bar {
        height * 0.46
    } else {
        height * 0.56
    };
    let radius = body_h * 0.16;

    draw_round_rect(
        canvas,
        body_x - body_h * 0.28,
        body_y - body_h * 0.28,
        body_w + body_h * 0.56,
        body_h + body_h * 0.56,
        radius * 1.6,
        p.glow.with_alpha_factor(0.18),
    );
    draw_round_rect(
        canvas,
        body_x - body_h * 0.12,
        body_y - body_h * 0.12,
        body_w + body_h * 0.24,
        body_h + body_h * 0.24,
        radius * 1.25,
        p.glow.with_alpha_factor(0.24),
    );
    draw_round_rect(canvas, body_x, body_y, body_w, body_h, radius, p.fill);

    if long_bar {
        draw_round_rect(
            canvas,
            body_x + body_h * 0.10,
            body_y + body_h * 0.62,
            body_w - body_h * 0.20,
            body_h * 0.20,
            body_h * 0.10,
            p.accent.with_alpha_factor(0.48),
        );
    } else {
        draw_round_rect(
            canvas,
            body_x + body_h * 0.14,
            body_y + body_h * 0.16,
            body_w - body_h * 0.28,
            body_h * 0.56,
            radius * 0.78,
            p.inner.with_alpha_factor(0.72),
        );
        let cap_w = body_h * 0.32;
        let cap_h = body_h * 0.32;
        for cap_x in [body_x + body_h * 0.16, body_x + body_w - body_h * 0.48] {
            draw_round_rect(
                canvas,
                cap_x,
                body_y + body_h * 0.34,
                cap_w,
                cap_h,
                cap_h * 0.16,
                p.accent.with_alpha_factor(0.68),
            );
        }
    }

    let paint = stroke_paint(
        p.stroke.with_alpha_factor(0.82),
        (height * 0.045).max(1.0) as f32,
    );
    canvas.draw_round_rect(
        rect(body_x, body_y, body_w, body_h),
        as_f32(radius),
        as_f32(radius),
        &paint,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_vector_flick(
    canvas: &mut Canvas<'_>,
    is_critical: bool,
    is_diagonal: bool,
    flip_right: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    let note_number = if is_critical { 0 } else { 3 };
    let p = note_palette(note_number);

    canvas.save();
    if flip_right {
        canvas.translate((as_f32(x + width), as_f32(y)));
        canvas.scale((-1.0, 1.0));
    } else {
        canvas.translate((as_f32(x), as_f32(y)));
    }

    let shadow = [
        (width * 0.20, height * 0.62),
        (width * 0.80, height * 0.62),
        (width * 0.88, height * 0.98),
        (width * 0.12, height * 0.98),
    ];
    draw_polygon(
        canvas,
        &shadow,
        fill_paint(RGBA::WHITE.with_alpha_factor(0.28)),
    );

    let (arrow, rotation) = if is_diagonal {
        (
            [
                (width * 0.50, height * 0.06),
                (width * 0.88, height * 0.30),
                (width * 0.96, height * 0.64),
                (width * 0.62, height * 0.56),
                (width * 0.50, height * 0.74),
                (width * 0.38, height * 0.56),
                (width * 0.04, height * 0.64),
                (width * 0.12, height * 0.30),
            ],
            Some(-18.0),
        )
    } else {
        (
            [
                (width * 0.50, height * 0.08),
                (width * 0.88, height * 0.34),
                (width * 0.94, height * 0.70),
                (width * 0.61, height * 0.56),
                (width * 0.50, height * 0.72),
                (width * 0.39, height * 0.56),
                (width * 0.06, height * 0.70),
                (width * 0.12, height * 0.34),
            ],
            None,
        )
    };

    canvas.save();
    if let Some(angle) = rotation {
        canvas.translate((as_f32(width * 0.5), as_f32(height * 0.48)));
        canvas.rotate(angle);
        canvas.translate((as_f32(-width * 0.5), as_f32(-height * 0.48)));
    }
    draw_polygon_stroke(
        canvas,
        &arrow,
        p.glow.with_alpha_factor(0.18),
        width.max(height) * 0.09,
    );
    draw_polygon(canvas, &arrow, fill_paint(p.fill));
    draw_polygon_stroke(canvas, &arrow, p.stroke, width.max(height) * 0.04);
    canvas.restore();
    canvas.restore();
}

fn draw_vector_among(
    canvas: &mut Canvas<'_>,
    kind: AmongKind,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    let palette = match kind {
        AmongKind::LongAmong | AmongKind::FrictionLong => note_palette(1),
        AmongKind::FrictionFlick => note_palette(3),
        AmongKind::LongAmongCritical | AmongKind::FrictionCritical => note_palette(0),
    };

    let cx = x + width * 0.5;
    let top = y + height * 0.16;
    let mid = y + height * 0.52;
    let bottom = y + height * 0.82;
    let left = x + width * 0.08;
    let right = x + width * 0.92;

    let shadow = [
        (left, mid),
        (cx, y + height * 0.94),
        (right, mid),
        (cx, bottom),
    ];
    let diamond = [(cx, top), (right, mid), (cx, bottom), (left, mid)];
    let left_face = [(cx, top), (cx, bottom), (left, mid)];
    let right_face = [(cx, top), (right, mid), (cx, bottom)];

    draw_polygon(
        canvas,
        &shadow,
        fill_paint(RGBA::rgb(0x11, 0x18, 0x20).with_alpha_factor(0.22)),
    );
    draw_polygon_stroke(
        canvas,
        &diamond,
        palette.glow.with_alpha_factor(0.18),
        width.max(height) * 0.18,
    );
    draw_polygon(canvas, &left_face, fill_paint(palette.inner));
    draw_polygon(
        canvas,
        &right_face,
        fill_paint(palette.fill.with_alpha_factor(0.72)),
    );
    draw_polyline(
        canvas,
        &[(left, mid), (cx, top), (right, mid)],
        palette.stroke,
        width.max(height) * 0.08,
    );
    draw_polyline(
        canvas,
        &[(left, mid), (cx, bottom), (right, mid)],
        palette.accent.with_alpha_factor(0.72),
        width.max(height) * 0.05,
    );
}

fn draw_round_rect(
    canvas: &mut Canvas<'_>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    radius: f64,
    color: RGBA,
) {
    canvas.draw_round_rect(
        rect(x, y, width, height),
        as_f32(radius),
        as_f32(radius),
        &fill_paint(color),
    );
}

fn draw_polygon(canvas: &mut Canvas<'_>, points: &[(f64, f64)], paint: Paint) {
    if points.is_empty() {
        return;
    }
    let mut path = PathBuilder::new();
    path.move_to(as_f32(points[0].0), as_f32(points[0].1));
    for point in &points[1..] {
        path.line_to(as_f32(point.0), as_f32(point.1));
    }
    path.close();
    if let Some(path) = path.finish() {
        canvas.draw_path(&path, &paint);
    }
}

fn draw_polygon_stroke(canvas: &mut Canvas<'_>, points: &[(f64, f64)], color: RGBA, width: f64) {
    draw_polygon(canvas, points, stroke_paint(color, as_f32(width)));
}

fn draw_polyline(canvas: &mut Canvas<'_>, points: &[(f64, f64)], color: RGBA, width: f64) {
    if points.is_empty() {
        return;
    }
    let mut path = PathBuilder::new();
    path.move_to(as_f32(points[0].0), as_f32(points[0].1));
    for point in &points[1..] {
        path.line_to(as_f32(point.0), as_f32(point.1));
    }
    if let Some(path) = path.finish() {
        canvas.draw_path(&path, &stroke_paint(color, as_f32(width)));
    }
}

fn draw_sliced_note_image(
    canvas: &mut Canvas<'_>,
    image: &Image,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    let src_w = f64::from(image.width());
    let src_h = f64::from(image.height());
    if src_w <= 0.0 || src_h <= 0.0 {
        return;
    }

    let src_cap = (src_w * 32.0 / 112.0).min(src_w / 2.0);
    let dst_cap = (height * 32.0 / 56.0).min(width / 2.0);
    let src_mid_w = (src_w - src_cap * 2.0).max(0.0);
    let dst_mid_w = (width - dst_cap * 2.0).max(0.0);

    if dst_cap > 0.0 {
        draw_image_src_dst(
            canvas,
            image,
            rect(0.0, 0.0, src_cap, src_h),
            rect(x, y, dst_cap, height),
        );
        draw_image_src_dst(
            canvas,
            image,
            rect(src_w - src_cap, 0.0, src_cap, src_h),
            rect(x + width - dst_cap, y, dst_cap, height),
        );
    }
    if src_mid_w > 0.0 && dst_mid_w > 0.0 {
        draw_image_src_dst(
            canvas,
            image,
            rect(src_cap, 0.0, src_mid_w, src_h),
            rect(x + dst_cap, y, dst_mid_w, height),
        );
    }
}

fn render_sliced_note_image(image: &Image, width: f64, height: f64) -> Option<Image> {
    let width_px = round_even(width) as i32;
    let height_px = round_even(height) as i32;
    if width_px <= 0 || height_px <= 0 {
        return None;
    }

    let mut surface = Pixmap::new(width_px as u32, height_px as u32)?;
    let mut canvas = Canvas::new(surface.as_mut());
    canvas.clear(Color::TRANSPARENT);
    draw_sliced_note_image(&mut canvas, image, 0.0, 0.0, width, height);
    Some(Arc::new(surface))
}

/// Bilinear, anti-aliased image draw (Skia: `FilterMode::Linear`, AA paint).
fn draw_image(canvas: &mut Canvas<'_>, image: &Image, x: f64, y: f64, width: f64, height: f64) {
    canvas.draw_image_rect(image, None, rect(x, y, width, height));
}

/// Like `draw_image` with a source rect and Skia's `SrcRectConstraint::Fast`.
fn draw_image_src_dst(canvas: &mut Canvas<'_>, image: &Image, src: Rect, dst: Rect) {
    canvas.draw_image_rect(image, Some(src), dst);
}

fn fill_paint(color: RGBA) -> Paint {
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_style(PaintStyle::Fill);
    paint.set_color(color.to_color());
    paint
}

fn gradient_fill_paint(bounds: Rect, stops: GradientStops) -> Option<Paint> {
    if bounds.is_empty() {
        return None;
    }
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_style(PaintStyle::Fill);
    paint.set_linear_gradient(
        (bounds.left(), bounds.bottom()),
        (bounds.left(), bounds.top()),
        [stops.start.to_color(), stops.stop.to_color()],
    );
    Some(paint)
}

fn stroke_paint(color: RGBA, width: f32) -> Paint {
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_style(PaintStyle::Stroke);
    paint.set_stroke_width(width);
    paint.set_color(color.to_color());
    paint
}

fn point(point: (f64, f64)) -> (f32, f32) {
    (as_f32(point.0), as_f32(point.1))
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect::from_xywh(as_f32(x), as_f32(y), as_f32(width), as_f32(height))
}

fn as_f32(value: f64) -> f32 {
    value as f32
}

#[derive(Debug, Clone, Copy)]
struct NotePalette {
    glow: RGBA,
    fill: RGBA,
    stroke: RGBA,
    accent: RGBA,
    inner: RGBA,
}

fn note_palette(note_number: i32) -> NotePalette {
    match note_number {
        0 | 5 => NotePalette {
            glow: RGBA::rgb(0xff, 0xd8, 0x4a),
            fill: RGBA::rgb(0xff, 0xf5, 0x8a),
            stroke: RGBA::rgb(0xff, 0xf9, 0xd9),
            accent: RGBA::rgb(0xff, 0xb7, 0x33),
            inner: RGBA::rgb(0xff, 0xfb, 0xd6),
        },
        1 | 4 => NotePalette {
            glow: RGBA::rgb(0x3c, 0xf0, 0xa2),
            fill: RGBA::rgb(0x66, 0xf4, 0xbd),
            stroke: RGBA::rgb(0xe4, 0xff, 0xf6),
            accent: RGBA::rgb(0x22, 0xd9, 0x89),
            inner: RGBA::rgb(0xdf, 0xff, 0xf2),
        },
        2 => NotePalette {
            glow: RGBA::rgb(0x68, 0xe2, 0xff),
            fill: RGBA::rgb(0x90, 0xef, 0xff),
            stroke: RGBA::rgb(0xf2, 0xf4, 0xff),
            accent: RGBA::rgb(0x75, 0x6d, 0xff),
            inner: RGBA::rgb(0xea, 0xff, 0xff),
        },
        _ => NotePalette {
            glow: RGBA::rgb(0xff, 0x70, 0xbc),
            fill: RGBA::rgb(0xff, 0x8f, 0xcc),
            stroke: RGBA::rgb(0xff, 0xf0, 0xfa),
            accent: RGBA::rgb(0xee, 0x5a, 0xaa),
            inner: RGBA::rgb(0xff, 0xe7, 0xf5),
        },
    }
}

#[derive(Debug, Clone, Copy)]
#[allow(clippy::upper_case_acronyms)]
struct RGBA {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

impl RGBA {
    const WHITE: Self = Self::rgb(0xff, 0xff, 0xff);
    const BLACK: Self = Self::rgb(0x00, 0x00, 0x00);

    const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 0xff }
    }

    #[allow(clippy::self_named_constructors)]
    const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    fn with_alpha_factor(self, factor: f64) -> Self {
        Self {
            a: ((self.a as f64 * factor).round().clamp(0.0, 255.0)) as u8,
            ..self
        }
    }

    fn to_color(self) -> Color {
        Color::from_rgba8(self.r, self.g, self.b, self.a)
    }
}

#[derive(Debug, Clone, Copy)]
struct GradientStops {
    start: RGBA,
    stop: RGBA,
}

fn decoration_gradient_fallback(is_critical: bool) -> GradientStops {
    if is_critical {
        GradientStops {
            start: RGBA::rgba(0xfc, 0xf1, 0xc3, 0x99),
            stop: RGBA::rgba(0xfc, 0xf1, 0xc3, 0x33),
        }
    } else {
        GradientStops {
            start: RGBA::rgba(0xc9, 0xfc, 0xe2, 0x99),
            stop: RGBA::rgba(0xc9, 0xfc, 0xe2, 0x33),
        }
    }
}

#[derive(Clone, Default)]
struct CssRuleStyle {
    fill: Option<RGBA>,
    stroke: Option<RGBA>,
    stroke_width: Option<f32>,
    stroke_opacity: Option<f64>,
    fill_opacity: Option<f64>,
    font_size: Option<f32>,
    font_weight: Option<i32>,
    font_families: Option<Vec<String>>,
}

#[derive(Clone)]
struct CssStyles {
    rules: HashMap<String, CssRuleStyle>,
    gradient_stops: HashMap<String, GradientStops>,
}

fn next_css_block(css: &str, cursor: usize) -> Option<(&str, &str, usize)> {
    let open = cursor + css[cursor..].find('{')?;
    let close = open + 1 + css[open + 1..].find('}')?;
    Some((css[cursor..open].trim(), &css[open + 1..close], close + 1))
}

fn apply_css_selectors(
    selectors: &str,
    parsed: &CssRuleStyle,
    parsed_gradient: Option<GradientStops>,
    rules: &mut HashMap<String, CssRuleStyle>,
    gradient_stops: &mut HashMap<String, GradientStops>,
) {
    for selector in selectors.split(',').map(str::trim) {
        if let Some(class_name) = css_selector_name(selector, '.') {
            rules
                .entry(class_name.to_string())
                .or_default()
                .merge(parsed);
        } else if let (Some(id), Some(stops)) = (css_selector_name(selector, '#'), parsed_gradient)
        {
            gradient_stops.insert(id.to_string(), stops);
        }
    }
}

fn css_selector_name(selector: &str, prefix: char) -> Option<&str> {
    let name = selector
        .strip_prefix(prefix)?
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim();
    (!name.is_empty()).then_some(name)
}

impl CssStyles {
    fn parse(css: &str) -> Self {
        let css = strip_css_comments(css);
        let mut rules = HashMap::<String, CssRuleStyle>::new();
        let mut gradient_stops = HashMap::<String, GradientStops>::new();
        let mut cursor = 0usize;
        while let Some((selectors, body, next_cursor)) = next_css_block(&css, cursor) {
            let parsed = parse_css_body(body);
            let parsed_gradient = parse_gradient_stops(body);
            apply_css_selectors(
                selectors,
                &parsed,
                parsed_gradient,
                &mut rules,
                &mut gradient_stops,
            );
            cursor = next_cursor;
        }
        Self {
            rules,
            gradient_stops,
        }
    }

    fn get(&self, class_name: &str) -> CssRuleStyle {
        self.rules.get(class_name).cloned().unwrap_or_default()
    }

    fn gradient_stops(&self, id: &str, fallback: GradientStops) -> GradientStops {
        self.gradient_stops.get(id).copied().unwrap_or(fallback)
    }
}

impl CssRuleStyle {
    fn merge(&mut self, other: &CssRuleStyle) {
        if other.fill.is_some() {
            self.fill = other.fill;
        }
        if other.stroke.is_some() {
            self.stroke = other.stroke;
        }
        if other.stroke_width.is_some() {
            self.stroke_width = other.stroke_width;
        }
        if other.stroke_opacity.is_some() {
            self.stroke_opacity = other.stroke_opacity;
        }
        if other.fill_opacity.is_some() {
            self.fill_opacity = other.fill_opacity;
        }
        if other.font_size.is_some() {
            self.font_size = other.font_size;
        }
        if other.font_weight.is_some() {
            self.font_weight = other.font_weight;
        }
        if other.font_families.is_some() {
            self.font_families.clone_from(&other.font_families);
        }
    }
}

fn parse_css_opacity(value: &str) -> Option<f64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0))
}

fn parse_css_body(body: &str) -> CssRuleStyle {
    let mut style = CssRuleStyle::default();
    for declaration in body.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        match name {
            "fill" => style.fill = parse_color(value),
            "stroke" => style.stroke = parse_color(value),
            "stroke-width" => style.stroke_width = parse_css_number(value),
            "stroke-opacity" => style.stroke_opacity = parse_css_opacity(value),
            "fill-opacity" => style.fill_opacity = parse_css_opacity(value),
            "font-size" => style.font_size = parse_css_number(value),
            "font-weight" => style.font_weight = value.parse::<i32>().ok(),
            "font-family" => style.font_families = parse_font_families(value),
            _ => {}
        }
    }
    style
}

fn parse_gradient_stops(body: &str) -> Option<GradientStops> {
    let mut start = None;
    let mut stop = None;
    for declaration in body.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        match name.trim() {
            "--color-start" => start = parse_color(value.trim()),
            "--color-stop" => stop = parse_color(value.trim()),
            _ => {}
        }
    }
    Some(GradientStops {
        start: start?,
        stop: stop?,
    })
}

fn parse_font_families(value: &str) -> Option<Vec<String>> {
    let families = split_css_list(value)
        .into_iter()
        .filter_map(|family| normalize_font_family(&family))
        .collect::<Vec<_>>();
    if families.is_empty() {
        None
    } else {
        Some(families)
    }
}

fn split_css_list(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in value.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote.is_some() {
            escaped = true;
            continue;
        }
        if let Some(quote_char) = quote {
            if ch == quote_char {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            ',' => {
                items.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() {
        items.push(current.trim().to_string());
    }
    items
}

fn normalize_font_family(value: &str) -> Option<String> {
    let family = value.trim();
    if family.is_empty()
        || family.eq_ignore_ascii_case("inherit")
        || family.eq_ignore_ascii_case("initial")
    {
        return None;
    }
    Some(family.to_string())
}

fn parse_css_number(value: &str) -> Option<f32> {
    value
        .trim()
        .trim_end_matches("px")
        .trim()
        .parse::<f32>()
        .ok()
}

fn hash_font_families(font_families: Option<&[String]>) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    if let Some(families) = font_families {
        for family in families {
            for byte in family.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            hash ^= 0xff;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    hash
}

fn hash_required_glyphs(glyphs: &[Unichar]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for glyph in glyphs {
        for byte in glyph.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    hash
}

fn normalize_family_lookup(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn font_style_distance(candidate: FontStyle, requested: FontStyle) -> i32 {
    ((candidate.weight() - requested.weight()).abs() * 100)
        + ((candidate.width() - requested.width()).abs() * 10)
        + i32::from(candidate.slant() != requested.slant())
}

fn required_cjk_glyphs(text: &str) -> Vec<Unichar> {
    let mut glyphs = text
        .chars()
        .filter(|ch| is_cjk_char(*ch))
        .map(|ch| ch as Unichar)
        .collect::<Vec<_>>();
    glyphs.sort_unstable();
    glyphs.dedup();
    glyphs
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2e80..=0x2eff
            | 0x3000..=0x303f
            | 0x3040..=0x30ff
            | 0x31f0..=0x31ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xf900..=0xfaff
            | 0xff00..=0xffef
            | 0x20000..=0x2ebef
            | 0x30000..=0x3134f
    )
}

fn typeface_supports_glyphs(typeface: &Typeface, required_glyphs: &[Unichar]) -> bool {
    required_glyphs
        .iter()
        .all(|glyph| typeface.unichar_to_glyph(*glyph) != 0)
}

fn parse_color(value: &str) -> Option<RGBA> {
    let value = value.trim();
    match value {
        "black" => return Some(RGBA::BLACK),
        "white" => return Some(RGBA::WHITE),
        "transparent" | "none" => return None,
        _ => {}
    }
    let hex = value.strip_prefix('#')?;
    let expand = |c: char| -> Option<u8> {
        let d = c.to_digit(16)? as u8;
        Some((d << 4) | d)
    };
    match hex.len() {
        3 => {
            let mut chars = hex.chars();
            Some(RGBA::rgb(
                expand(chars.next()?)?,
                expand(chars.next()?)?,
                expand(chars.next()?)?,
            ))
        }
        4 => {
            let mut chars = hex.chars();
            Some(RGBA::rgba(
                expand(chars.next()?)?,
                expand(chars.next()?)?,
                expand(chars.next()?)?,
                expand(chars.next()?)?,
            ))
        }
        6 => Some(RGBA::rgb(
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
        )),
        8 => Some(RGBA::rgba(
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            u8::from_str_radix(&hex[6..8], 16).ok()?,
        )),
        _ => None,
    }
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        if let Some(end) = after_start.find("*/") {
            rest = &after_start[end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn local_image_path(value: &str) -> Option<PathBuf> {
    if value.starts_with("http://") || value.starts_with("https://") {
        return None;
    }
    let value = value.strip_prefix("file://").unwrap_or(value);
    let path = Path::new(value);
    if path.exists() {
        Some(path.to_path_buf())
    } else {
        None
    }
}

fn round_even(v: f64) -> i64 {
    let floor = v.floor();
    let diff = v - floor;
    if diff > 0.5 {
        (floor + 1.0) as i64
    } else if diff < 0.5 {
        floor as i64
    } else {
        let floor_i = floor as i64;
        if floor_i.rem_euclid(2) == 0 {
            floor_i
        } else {
            floor_i + 1
        }
    }
}

fn format_g(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let abs_v = v.abs();
    let exp = abs_v.log10().floor() as i32;

    if (-4..6).contains(&exp) {
        let decimals = (5 - exp).max(0) as usize;
        let s = format!("{:.prec$}", v, prec = decimals);
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    } else {
        let mantissa = v / 10.0_f64.powi(exp);
        let s = format!("{mantissa:.5}");
        let m = s.trim_end_matches('0').trim_end_matches('.');
        if exp >= 0 {
            format!("{m}e+{exp:02}")
        } else {
            format!("{m}e-{:02}", -exp)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::JpegSubsampling;
    use super::SkiaDirectError;
    use super::{
        SkiaRasterColorType, canvas::Canvas, canvas::Paint, canvas::Rect, codec, parse_css_body,
        parse_font_families, score_to_skia_raster,
    };
    use crate::Drawing;
    use crate::score_json::parse_score_json;
    use tiny_skia::{Color, Pixmap};

    #[test]
    fn pool_task_panics_are_caught() {
        assert_eq!(super::catch_panic(|| 7), Some(7));
        assert_eq!(super::catch_panic(|| -> u8 { panic!("task panic") }), None);
    }

    #[test]
    fn png_round_trips_unpremultiplied_rgba_pixels() {
        let mut surface = Pixmap::new(3, 2).expect("pixmap");
        {
            let mut canvas = Canvas::new(surface.as_mut());
            canvas.clear(Color::TRANSPARENT);
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(20, 80, 140, 127));
            canvas.draw_rect(Rect::from_xywh(0.0, 0.0, 2.0, 2.0), &paint);
            paint.set_color(Color::from_rgba8(240, 10, 60, 255));
            canvas.draw_rect(Rect::from_xywh(2.0, 0.0, 1.0, 1.0), &paint);
        }
        let expected = codec::unpremultiplied_rgba(surface.as_ref());

        let encoded = codec::encode_png(surface.as_ref()).expect("PNG encode");
        let decoded = codec::decode_image(&encoded).expect("PNG decode");
        assert_eq!(decoded.data(), surface.data());
        assert_eq!(codec::unpremultiplied_rgba(decoded.as_ref()), expected);
    }

    #[test]
    fn jpeg_encoder_writes_a_baseline_jpeg() {
        // A gradient with detail in every MCU, so a scan that a decoder reads
        // wrongly (as zune-jpeg did with jpeg-encoder's three-scan optimized
        // output) cannot pass.
        let (w, h) = (67, 45);
        let mut surface = Pixmap::new(w, h).expect("pixmap");
        for (i, px) in surface.pixels_mut().iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            *px = tiny_skia::ColorU8::from_rgba(
                (x * 3) as u8,
                (y * 5) as u8,
                ((x + y) * 2) as u8,
                255,
            )
            .premultiply();
        }
        for subsampling in [JpegSubsampling::Yuv420, JpegSubsampling::Yuv444] {
            let encoded =
                codec::encode_jpeg(surface.as_ref(), 90, subsampling).expect("jpeg encode");
            assert!(encoded.starts_with(&[0xff, 0xd8]));
            // Exactly one scan (baseline, interleaved).
            assert_eq!(encoded.windows(2).filter(|m| *m == [0xff, 0xda]).count(), 1);
            let decoded = codec::decode_image(&encoded).expect("JPEG decode");
            assert_eq!((decoded.width(), decoded.height()), (w, h));
            let mut max = 0;
            for (a, b) in surface.pixels().iter().zip(decoded.pixels()) {
                for (u, v) in [
                    (a.red(), b.red()),
                    (a.green(), b.green()),
                    (a.blue(), b.blue()),
                ] {
                    max = max.max((i32::from(u) - i32::from(v)).abs());
                }
                assert_eq!(b.alpha(), 255);
            }
            assert!(max <= 24, "{subsampling:?}: max channel error {max}");
        }
        assert_eq!(
            JpegSubsampling::parse("4:4:4"),
            Some(JpegSubsampling::Yuv444)
        );
        assert_eq!(JpegSubsampling::parse("422"), None);
    }

    #[test]
    fn fractional_translate_blit_resamples_bilinearly() {
        let mut image = Pixmap::new(1, 2).expect("image");
        image
            .data_mut()
            .copy_from_slice(&[0, 0, 0, 255, 255, 255, 255, 255]);
        let mut surface = Pixmap::new(1, 4).expect("pixmap");
        {
            let mut canvas = Canvas::new(surface.as_mut());
            canvas.clear(Color::BLACK);
            canvas.draw_image_rect(&image, None, Rect::from_xywh(0.0, 1.5, 1.0, 2.0));
        }
        let rows: Vec<u8> = surface.pixels().iter().map(|p| p.red()).collect();
        // Rows 1 and 3 are half covered; row 2 samples halfway between the two texels.
        assert_eq!(rows[0], 0);
        assert_eq!(rows[2], 128);
        assert!((i32::from(rows[3]) - 128).abs() <= 1, "{rows:?}");
    }

    #[test]
    fn raster_output_owns_native_premultiplied_pixels() {
        let mut score = parse_score_json(
            r#"{
                "MusicScoreEventDataList": [
                    {"id": 1, "ticks": 0, "eventType": 0, "changeValue": 120}
                ],
                "NoteList": []
            }"#,
        )
        .expect("score");
        let mut drawing = Drawing::new(None, None, false, None, None, None);

        // Without registered fonts, text needs the system font fallback.
        let raster = match score_to_skia_raster(&mut drawing, &mut score, None) {
            Ok(raster) => raster,
            Err(SkiaDirectError::NoFonts) => {
                assert!(!super::system_fonts_available());
                return;
            }
            Err(error) => panic!("raster: {error}"),
        };

        assert!(raster.width > 0);
        assert!(raster.height > 0);
        assert!(raster.row_bytes >= raster.width as usize * 4);
        assert_eq!(
            raster.pixels.len(),
            raster.row_bytes * raster.height as usize
        );
        assert_eq!(raster.color_type, SkiaRasterColorType::Rgba8888);
        assert_eq!(raster.row_bytes, raster.width as usize * 4);
        assert_eq!(raster.stats.encode, std::time::Duration::ZERO);
        assert_eq!(raster.stats.copy, std::time::Duration::ZERO);
    }

    #[test]
    fn parses_unquoted_rodin_font_family() {
        assert_eq!(
            parse_font_families("FOT-RodinNTLG Pro DB"),
            Some(vec!["FOT-RodinNTLG Pro DB".to_string()])
        );
    }

    #[test]
    fn parses_quoted_font_family_list() {
        assert_eq!(
            parse_font_families(
                "\"ヒラギノ角ゴ Pro W3\", \"Hiragino Kaku Gothic Pro\", Osaka, sans-serif",
            ),
            Some(vec![
                "ヒラギノ角ゴ Pro W3".to_string(),
                "Hiragino Kaku Gothic Pro".to_string(),
                "Osaka".to_string(),
                "sans-serif".to_string(),
            ])
        );
    }

    #[test]
    fn keeps_font_family_from_css_rule() {
        let style = parse_css_body(
            r#"
            font-family: FOT-RodinNTLG Pro DB;
            font-size: 36px;
            font-weight: 700;
            "#,
        );
        assert_eq!(
            style.font_families,
            Some(vec!["FOT-RodinNTLG Pro DB".to_string()])
        );
        assert_eq!(style.font_size, Some(36.0));
        assert_eq!(style.font_weight, Some(700));
    }
}
