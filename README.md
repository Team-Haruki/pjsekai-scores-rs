# pjsekai-scores-rs

Project SEKAI score (`.sus`) parser, SVG chart renderer, and direct PNG/JPEG renderer, rewritten in Rust.

- Original Python project: [pjsekai/scores](https://gitlab.com/pjsekai/scores)
- Skill information previewer based on [xfl03's fork](https://github.com/xfl03/SekaiMusicChart)

## Features

- Parses `.sus` score files and Project SEKAI custom chart JSON
- Counts game judgments, including automatic long-hold ticks
- Generates SVG chart images with full note rendering (Tap / Directional / Slide)
- Generates PNG/JPEG chart images directly, without SVG rasterization, on a pure-Rust renderer (tiny-skia + skrifa) that reproduces the Linux Skia output of earlier releases
- Honors CSS `font-family` in image output, with custom font files/directories for CJK and JP fonts
- BPM rebase support (custom timing via JSON)
- Lyric overlay support
- Skill/Fever cover overlay support
- Dual distribution: **Rust crate** and **Python wheel** (via PyO3)
- Python 3.13 / 3.14t (free-threaded) compatible

## Note and combo counts

| Count | Rust | Python | WebAssembly |
|---|---|---|---|
| Active objects | `score.active_notes.len()` | `score.note_count()` | `score.noteCount` |
| Judgments | `score.combo_count()` | `score.combo_count()` | `score.comboCount` |

Active objects include the individual nodes of slides, guides and hidden notes. Attached modifiers and automatic hold ticks are excluded. The combo count includes playable taps, flicks, traces, slide endpoints and visible relays. Each completed hold also earns one judgment at every eighth of a bar strictly between its endpoints, even when a relay occupies the same position. A one-bar hold with just a visible head and end has **2 active objects and 9 judgments**.

Rust returns a `u64` combo count, exposed as an `int` in Python. The count saturates at `2^64 - 1`. WebAssembly exposes `comboCount` as a JavaScript `number`. The getter throws if the count exceeds `Number.MAX_SAFE_INTEGER` (`2^53 - 1`), so it never returns a rounded value.

For `.sus`, cells at the same time and lane merge in file order before slides are linked. The first cell sets the width and the last explicit slide channel wins. Guides merge separately and never score. Standalone skip markers and skill or fever events add no judgments. Slide and guide channel IDs accept a single hexadecimal digit in either case. Lane and width letters must be lowercase. Invalid lanes and widths are dropped.

Both counts use the current score. After a rebase, hold ticks follow the new bar grid. Custom chart JSON keeps its explicit note connections.

`score.combo_bars()` lists the bar position of every judgment, and `Score::combo_at(&bars, bar)` gives the combo reached once every judgment at or before `bar` has been hit.

## Chart overlays

Both SVG and raster output write the combo at each bar line just under the line, left-aligned at the page edge, so it stays clear of the right-aligned tick labels and the rotated bar number. A judgment exactly on the line counts. A run of at least four speed changes, each within 16 px of the previous one, is drawn as dashed lines at its first and last change joined by an arrow to the right of the lanes. Isolated changes keep their solid line. When two labelled lines are closer than a label's height, the lower label moves under its line, and a third is pushed up clear of the others.

| Option | Rust `DrawingConfig` | CLI | Python `Drawing` | WebAssembly `Drawing` |
|---|---|---|---|---|
| Combo at bar lines | `combo_labels` | `--no-combo-labels` | `combo_labels` | `comboLabels` |
| Condensed speed runs | `condense_speed_trend` | `--no-speed-trend` | `condense_speed_trend` | `condenseSpeedTrend` |

Both default to on. The combo number uses the `combo-text` class, the arrow uses the `speed-trend-line` and `speed-trend-head` classes, and the dashed ends use `speed-line-condensed`.

## Performance

Benchmarked against the original Python implementation (`pjsekai/scores`) on the same input (`.sus` → SVG, 30 iterations, median):

| Phase | Python | Rust | Speedup |
|---|---|---|---|
| Parse (`.sus` → `Score`) | 14.454ms | 3.265ms | **4.4×** |
| Render (`Score` → SVG string) | 382.670ms | 20.163ms | **19.0×** |
| **Total** | **404.806ms** | **23.229ms** | **17.4×** |

> **Environment:** Mac mini M4 · macOS 26.4.1 · Python 3.13 · ARM64

The dominant win is SVG generation: Rust replaces thousands of Python `svgwrite` object allocations and DOM traversals with direct `String` building and pre-computed layout arithmetic.

---

## CLI Usage

Install the CLI with image output (the `cli` and `image` features are opt-in):

```bash
cargo install pjsekai-scores-rs --features cli,image
```

Prebuilt binaries for linux-x64, macos-arm64 and windows-x64 on the GitHub releases are built the same way. A plain `cargo install pjsekai-scores-rs` installs nothing (the binary needs the `cli` feature), and `--features cli` alone builds an SVG-only CLI that stops with a message to rebuild with `--features cli,image` when asked for `.png` / `.jpg`.

```
Usage: pjsekai-scores-rs [OPTIONS] <SCORE>

Arguments:
  <SCORE>  The score file (.sus or Project SEKAI custom chart JSON)

Options:
      --score-format <SCORE_FORMAT>
                                 Input score format [default: auto] [possible values: auto, sus, json]
      --rebase <REBASE>          Customized BPM, beats and sections (JSON)
      --lyric <LYRIC>            Lyrics file
      --css <CSS>                Custom CSS stylesheet
      --note-host <NOTE_HOST>    Base URL for SVG note assets, or local directory for PNG/JPEG note assets
                                 [default: https://asset3.pjsekai.moe/live/note/custom01]
      --note-asset-extension <NOTE_ASSET_EXTENSION>
                                 File extension for note asset files [default: png]
      --font-path <FONT_PATHS>   Font file path to load for PNG/JPEG output; may be repeated
      --font-dir <FONT_DIRS>     Directory containing .ttf/.otf/.ttc fonts for PNG/JPEG output; may be repeated
      --title <TITLE>            Music title shown in the chart footer
      --artist <ARTIST>          Music artist shown in the chart footer
      --difficulty <DIFFICULTY>  Difficulty shown in the chart footer
      --play-level <PLAY_LEVEL>  Play level shown in the chart footer
      --music-id <MUSIC_ID>      Music ID shown in the chart footer
      --jacket <JACKET>          Jacket image URI/path shown in the chart footer
      --skill                    Render skill and fever overlay coverage
      --music-meta <MUSIC_META>  Music metadata JSON or JSON file path for skill score overlay
      --jpeg-quality <JPEG_QUALITY>
                                 JPEG quality for .jpg/.jpeg output (0-100) [default: 90]
      --jpeg-subsampling <JPEG_SUBSAMPLING>
                                 JPEG chroma subsampling for .jpg/.jpeg output: 420 (default) or 444 [default: 420]
      --perf                     Print render/write timing statistics
  -o, --output <OUTPUT>          Output file path (.svg, .png, .jpg, or .jpeg)
      --generator <GENERATOR>    Generator name shown in the SVG subtitle
      --no-combo-labels          Do not write the combo reached at each bar line
      --no-speed-trend           Draw every speed change instead of condensing dense runs into an arrow
  -h, --help                     Print help
```

### Example

```bash
# Basic conversion
pjsekai-scores-rs master.sus -o master.svg

# Project SEKAI custom chart JSON is auto-detected from .json files.
pjsekai-scores-rs custom-chart.json -o custom-chart.svg

# With custom BPM rebase and lyrics
pjsekai-scores-rs master.sus --rebase rebase.json --lyric lyrics.txt -o master.svg

# SVG with custom CSS theme and local note assets
pjsekai-scores-rs master.sus --css dark.css --note-host /path/to/notes -o master.svg

# PNG via direct rendering.
pjsekai-scores-rs master.sus --css dark.css --note-host /path/to/notes -o master.png

# JPEG via direct rendering. JPEG quality defaults to 90.
pjsekai-scores-rs master.sus --css dark.css --note-host /path/to/notes --jpeg-quality 92 -o master.jpg

# Image output with CSS-declared fonts.
pjsekai-scores-rs master.sus \
  --css black.css \
  --note-host /path/to/chart_asset/notes \
  --font-path /path/to/SourceHanSansSC-Regular.otf \
  --font-path /path/to/SourceHanSansSC-Bold.otf \
  --font-path /path/to/FOT-RodinNTLGPro-DB.otf \
  -o master.png

# A font directory can be used for ad-hoc runs; it is scanned recursively.
pjsekai-scores-rs master.sus --font-dir /path/to/fonts -o master.png --perf

# With Haruki/Saika chart request metadata
pjsekai-scores-rs master.sus \
  --note-host /path/to/chart_asset/notes \
  --jacket /path/to/jacket.png \
  --title "Tell Your World" \
  --artist kz \
  --difficulty master \
  --play-level 26 \
  --music-id 1 \
  -o master.svg
```

---

## Rust Crate Usage

Add to `Cargo.toml`:

```toml
[dependencies]
pjsekai-scores-rs = "0.6"                                          # parser + SVG renderer
# pjsekai-scores-rs = { version = "0.6", features = ["image"] }    # + PNG/JPEG/raster output
```

### Basic example

```rust
use pjsekai_scores_rs::{Score, Drawing};

fn main() {
    let mut score = Score::open("master.sus").expect("failed to open score");
    score.meta.title = Some("Song Title".to_string());
    println!("{} judgments", score.combo_count());

    let mut drawing = Drawing::new(
        Some("https://asset3.pjsekai.moe/live/note/custom01".to_string()),
        None,   // extra CSS
        false,  // skill overlay
        None,   // music meta
        None,   // target segment seconds
        None,   // generator (default: "HarukiBot NEO")
    );

    let svg = drawing.svg(&mut score, None);
    std::fs::write("master.svg", svg).unwrap();
}
```

### With rebase (custom BPM)

```rust
use pjsekai_scores_rs::{Score, Rebase, Drawing};

let mut score = Score::open("master.sus").unwrap();
let rebase = Rebase::from_json(r#"{"musicId":1,"events":[{"bar":0,"bpm":160}]}"#).unwrap();
let mut rebased = rebase.apply(&mut score);

let mut drawing = Drawing::new(None, None, false, None, None, None);
let svg = drawing.svg(&mut rebased, None);
```

### Building (Rust only)

```bash
# CLI with SVG and PNG/JPEG output (what the GitHub releases ship)
cargo build --release --features cli,image --bin pjsekai-scores-rs

# Also resolve CSS font families from the system fonts
cargo build --release --features cli,image,system-fonts --bin pjsekai-scores-rs

# Library only: parser + SVG renderer (the default features), or with image output
cargo build --release
cargo build --release --features image
```

Everything is pure Rust: no C/C++ toolchain, no Skia download and no FreeType, fontconfig or zlib from the system, so the CLI also builds as a static musl binary. GitHub releases ship the CLI built with `--features cli,image` (SVG, PNG and JPEG output) for linux-x64, macos-arm64 and windows-x64.

### Cargo features

| Feature | Default | What it adds |
|---|---|---|
| `image` | no | PNG/JPEG/raster output (tiny-skia, skrifa, png and flate2 with zlib-rs, zune-jpeg, mozjpeg-rs, rayon); the PyPI wheels and the release CLI binaries include it |
| `cli` | no | The `pjsekai-scores-rs` binary and its `clap` dependency; the library itself never needs clap |
| `system-fonts` | no | With `image`: CSS font families that are not in `font_paths` / `font_dirs` resolve from the system fonts (fontdb) |
| `python` | no | PyO3 bindings (the PyPI wheels use `python` + `image`) |
| `wasm` | no | `wasm-bindgen` bindings; build with `--features wasm` |

The default features are empty: the parser and SVG renderer. 0.6.0 removed the Skia (`skia-safe`) renderer and the `skia-image` feature; the opt-in `image` feature replaces it with the same Rust and Python API.

---

## Python Wheel Usage

### Installation

```bash
# Parser + SVG renderer + direct PNG/JPEG output.
pip install pjsekai-scores-rs
```

or with uv:

```bash
uv add pjsekai-scores-rs
```

```python
import pjsekai_scores_rs
```

The wheels need no system libraries. They have no system-font fallback: pass the fonts to draw text with in `font_paths` / `font_dirs` (rendering text without any font raises an error).

`pjsekai-scores-rs-skia-image`, the separate Skia image package of 0.5.x and earlier, is deprecated. Its 0.6.0 release contains no code and only depends on `pjsekai-scores-rs>=0.6.0`, so old requirements keep working; depend on `pjsekai-scores-rs` instead. When pip upgrades an environment that has the 0.5 `pjsekai-scores-rs-skia-image` wheel in place, removing that wheel's files also deletes the `pjsekai_scores_rs` module: run `pip uninstall pjsekai-scores-rs-skia-image` before upgrading, or `pip install --force-reinstall --no-deps pjsekai-scores-rs` afterwards (uv and fresh environments are not affected).

Or build and install from source (requires [maturin](https://github.com/PyO3/maturin)):

```bash
# The same build as the published wheels (features python + image).
maturin develop --release
```

### WebAssembly

The `wasm` feature exposes the parser, timing APIs, rebase transform, lyric parser, and SVG renderer through `wasm-bindgen`. It does not include `image`; browser and worker builds should render SVG directly or let the host application rasterize it.

Build with [wasm-pack](https://rustwasm.github.io/wasm-pack/):

```bash
wasm-pack build --release --target web --features wasm
```

Or check the core wasm target directly:

```bash
rustup target add wasm32-unknown-unknown
cargo check --target wasm32-unknown-unknown --features wasm --lib
```

Example browser usage:

```js
import init, { Drawing, Score, scoreToSvg } from "./pkg/pjsekai_scores_rs.js";

await init();

const svg = scoreToSvg(susOrJsonText);

const score = Score.load(susOrJsonText);
console.log(score.noteCount, score.comboCount);
const drawing = new Drawing();
drawing.setNoteHost("/live/note/custom01");
drawing.setGenerator("My Web Preview");

const customSvg = drawing.svg(score);
```

The wasm API accepts in-memory strings instead of file paths. Use `Score.fromSus()`, `Score.fromJson()`, or `Score.load()` rather than `Score::open()` style filesystem APIs.

### Python API

#### Score loading

`Score` is the shared parsed chart type used by SVG, PNG/JPEG, timing APIs, and rebase. It accepts both `.sus` and Project SEKAI custom chart JSON.

```python
import pjsekai_scores_rs as scores

# Auto-detect by file extension/content: .sus or custom chart JSON.
score = scores.Score.open("master.sus")
score = scores.Score.open("chart.json")

# Force a format when needed.
score = scores.Score.open_sus("master.sus")
score = scores.Score.open_json("chart.json")

# Load from in-memory content.
score = scores.Score.from_str(sus_text)          # SUS only
score = scores.Score.from_json(json_text)        # JSON string or file-like object
score = scores.Score.from_dict(chart_dict)       # Python dict
score = scores.Score.load(sus_text_or_json_dict) # auto-detect string/file-like/dict
```

#### Score metadata and timing

```python
score.set_meta(
    title="Song Title",
    artist="Artist Name",
    difficulty="master",
    playlevel="30",
    jacket="file:///path/to/jacket.png",
    songid="1",
    subtitle="Optional subtitle",
)

score.title()        # -> str | None
score.artist()       # -> str | None
score.difficulty()   # -> str | None
score.playlevel()    # -> str | None
score.note_count()   # active objects, including guide and hidden nodes
score.combo_count()  # judgments, including automatic hold ticks
score.event_count()  # -> int

meta = score.meta
meta.title           # -> str | None
meta.subtitle        # -> str | None
meta.artist          # -> str | None
meta.genre           # -> str | None
meta.designer        # -> str | None
meta.difficulty      # -> str | None
meta.playlevel       # -> str | None
meta.songid          # -> str | None
meta.wave            # -> str | None
meta.waveoffset      # -> str | None
meta.jacket          # -> str | None
meta.background      # -> str | None
meta.movie           # -> str | None
meta.movieoffset     # -> float | None
meta.basebpm         # -> float | None

bar = scores.Fraction(4, 3)
time = score.get_time(bar)                    # -> Fraction
event = score.get_event(bar)                  # -> Event
delta = score.get_time_delta(0, bar)          # -> Fraction
bar_again = score.get_bar_by_time(float(time))

for event in score.events():
    event.bar              # -> Fraction
    event.bpm              # -> Fraction | None
    event.bar_length       # -> Fraction | None
    event.sentence_length  # -> int | None
    event.speed            # -> float | None
    event.section          # -> str | None
    event.text             # -> str | None
```

#### Fraction

`Fraction` is accepted by timing methods. Plain `int`, `float`, and fraction-like strings such as `"3/2"` are also accepted where a bar value is expected.

```python
bar = scores.Fraction(3, 2)
bar.numerator       # -> int
bar.denominator     # -> int
float(bar)          # -> 1.5
bar.limit_denominator(1000)
```

#### Rebase and lyric

```python
rebase = scores.Rebase.from_json('{"musicId":1,"events":[{"bar":0,"bpm":160}]}')
rebase = scores.Rebase.from_dict({"musicId": 1, "events": [{"bar": 0, "bpm": 160}]})
rebase = scores.Rebase.load(rebase_json_or_dict_or_file)

rebased_score = rebase.apply(score)
rebased_score = rebase.rebase(score)
rebased_score = rebase(score)

lyric = scores.Lyric.load(lyric_text_or_file)
lyric.word_count()  # -> int
```

#### Drawing

`Drawing` can render any `Score`, whether it came from SUS or JSON. `png()`, `jpg()`, `jpeg()`, and `raster()` need at least one font in `font_paths` / `font_dirs`.

```python
drawing = scores.Drawing(
    score=None,             # optional stored score
    lyric=None,             # optional stored lyric
    note_host="https://asset3.pjsekai.moe/live/note/custom01",
    style_sheet="",         # extra CSS appended after the built-in theme
    skill=False,            # render skill/fever overlays
    music_meta={            # optional, for skill overlay
        "fever_end_time": 45.0,
        "fever_score": 0.025,
        "skill_score_solo": [0.10, 0.15, 0.20, 0.25],
        "skill_score_multi": [0.05, 0.10, 0.15, 0.20],
    },
    generator="MyBot v1.0",
    note_asset_extension="png",
    font_paths=[
        "/path/to/SourceHanSansSC-Regular.otf",
        "/path/to/SourceHanSansSC-Bold.otf",
        "/path/to/FOT-RodinNTLGPro-DB.otf",
    ],
    font_dirs=None,
)

drawing.note_size = 18
drawing.time_height = 240.0
drawing.lane_width = 16

svg_string = drawing.svg(score)
svg_string = drawing.svg(score, lyric=lyric)

png_bytes = drawing.png(score)
jpg_bytes = drawing.jpg(score, jpeg_quality=90)
jpeg_bytes = drawing.jpeg(score, jpeg_quality=90)
# 4:4:4 chroma keeps thin coloured lines and small coloured text sharper ("420" is the default).
jpeg_444 = drawing.jpeg(score, jpeg_quality=90, jpeg_subsampling="444")

# Native N32 premultiplied pixels for zero-copy extension-to-extension composition.
raster = drawing.raster(score)
assert raster.nbytes == raster.row_bytes * raster.height
pixel_view = memoryview(raster)  # read-only; no PNG encode or pixel copy
```

`RasterImage` owns the pixel allocation and exports it through Python's read-only buffer protocol. Its `color_type` is `"rgba8888"` (consumers should still accept `"bgra8888"`), and `alpha_type` is `"premul"`. Keep the object alive while a consumer borrows its buffer; use `to_bytes()` only when an owned copy is actually required.

`font_paths` and `font_dirs` only affect direct PNG/JPEG rendering. SVG output keeps CSS as text and lets the viewer resolve fonts. For services, prefer explicit `font_paths` over broad `font_dirs`: directory inputs are scanned recursively before rendering, while loaded custom typefaces are cached per process by font path, modified time, and file size.

Image output parses CSS `font-family` declarations from the built-in theme plus `style_sheet`. It matches custom fonts loaded from `font_paths` / `font_dirs` (and system fonts in builds with the `system-fonts` feature), including family names such as `Source Han Sans SC` and `FOT-RodinNTLG Pro DB`. When CJK glyphs are present, the renderer only uses a candidate typeface if it covers the required glyphs, then falls back to another matching font, and finally to any registered font.

Custom font paths can also be changed after construction:

```python
drawing.set_font_paths(["/path/to/SourceHanSansSC-Regular.otf"])
drawing.add_font_path("/path/to/SourceHanSansSC-Bold.otf")
drawing.set_font_dirs(["/path/to/fonts"])
drawing.add_font_dir("/path/to/more-fonts")
```

#### Convenience functions

Use `score_to_*` for new code. The `sus_to_*` names are kept for compatibility and now also use the same auto-detecting score loader.

```python
svg = scores.score_to_svg(
    "master.sus",  # or "chart.json"
    note_host="https://asset3.pjsekai.moe/live/note/custom01",
    style_sheet="",
    rebase_json='{"musicId":1,"events":[{"bar":0,"bpm":160}]}',
    lyric_content=None,
    skill=False,
    music_meta=None,
    generator=None,
    note_asset_extension=None,
)

png = scores.score_to_png(
    "chart.json",
    note_host="/path/to/notes",
    style_sheet="",
    font_paths=[
        "/path/to/SourceHanSansSC-Regular.otf",
        "/path/to/FOT-RodinNTLGPro-DB.otf",
    ],
)

jpg = scores.score_to_jpg(
    "chart.json",
    note_host="/path/to/notes",
    style_sheet="",
    jpeg_quality=90,
)

jpeg = scores.score_to_jpeg("chart.json", note_host="/path/to/notes")

# Backward-compatible aliases.
svg = scores.sus_to_svg("master.sus")
png = scores.sus_to_png("master.sus", note_host="/path/to/notes")
jpg = scores.sus_to_jpg("master.sus", note_host="/path/to/notes")
jpeg = scores.sus_to_jpeg("master.sus", note_host="/path/to/notes")
```

#### Writing output files

```python
with open("master.svg", "w", encoding="utf-8") as f:
    f.write(svg_string)

with open("master.png", "wb") as f:
    f.write(png_bytes)

with open("master.jpg", "wb") as f:
    f.write(jpg_bytes)
```

---

## Building Wheels

### Current platform

```bash
# Parser, SVG renderer and PNG/JPEG renderer (features python + image).
maturin build --release
```

The release workflow publishes this build as `pjsekai-scores-rs`, plus the metadata-only `pjsekai-scores-rs-skia-image` 0.6.0 deprecation shim from `python/skia-image-shim/`.

### Cross-compile for Linux x64 (from macOS/Windows, requires [zig](https://ziglang.org))

```bash
# Python 3.14t
PYO3_CROSS=1 PYO3_CROSS_PYTHON_VERSION=3.14 \
  maturin build --release --target x86_64-unknown-linux-gnu --zig -i python3.14t

# Python 3.13
PYO3_CROSS=1 PYO3_CROSS_PYTHON_VERSION=3.13 \
  maturin build --release --target x86_64-unknown-linux-gnu --zig -i python3.13
```

### Cross-compile for Windows x64 (requires MinGW `x86_64-w64-mingw32-gcc`)

```bash
PYO3_CROSS=1 PYO3_CROSS_PYTHON_VERSION=3.14 \
  maturin build --release --target x86_64-pc-windows-gnu -i python3.14t
```

---

## Project Structure

```
pjsekai-scores-rs/
├── Cargo.toml          # Rust package manifest + feature flags (image, system-fonts, python, wasm)
├── pyproject.toml      # maturin build config (module name: pjsekai_scores_rs)
├── css/                # CSS themes; default.css is built in, black/white/guess/color are for --css
├── python/skia-image-shim/  # deprecated metadata-only pjsekai-scores-rs-skia-image package
├── tests/              # core flows; image_render.rs + golden/ for PNG/JPEG output
└── src/
    ├── main.rs         # CLI entry point (clap; feature `cli`)
    ├── lib.rs          # Crate root + PyO3 module registration
    ├── fraction.rs     # Exact rational arithmetic (wraps num::Rational64)
    ├── meta.rs         # Score metadata (title, artist, difficulty, …)
    ├── line.rs         # .sus format line parser (ASCII fast paths, regex fallback, base36)
    ├── score.rs        # Score struct + 3-pass note linking + timing
    ├── score_json.rs   # Project SEKAI custom chart JSON parser
    ├── lyric.rs        # Lyric / Word structs + parser
    ├── rebase.rs       # BPM/timing rebase transformation
    ├── drawing.rs      # SVG renderer (direct String building)
    ├── tiny_skia_direct.rs # Direct PNG/JPEG renderer (tiny-skia + skrifa)
    ├── tiny_skia_direct/   # canvas.rs, aaa.rs + raster.rs (Skia-style AA), text.rs (skrifa fonts), codec.rs (png/zune-jpeg/mozjpeg-rs), system_fonts.rs
    ├── python.rs       # PyO3 bindings (Fraction, Meta, Event, Score, Lyric, Rebase, Drawing, RasterImage)
    ├── wasm.rs         # wasm-bindgen bindings (Score, Drawing, Rebase, Lyric)
    ├── notes.rs        # NoteData enum + NoteBase + arena index pattern
    └── notes/
        ├── tap.rs          # TapType (8 variants)
        ├── directional.rs  # DirectionalType (6 variants)
        ├── slide.rs        # SlideType (4 variants) + Bézier path data
        └── event.rs        # Event struct (BPM / bar-length / speed / text)
```

## Notes

- The `python` feature gate enables PyO3. Without it, the crate builds as a pure Rust library with no Python dependency; the CLI binary needs the `cli` feature, so library users never compile clap.
- `Score::open()` and `Score::parse_auto()` auto-detect JSON-looking custom chart input; use `Score::open_sus()` / `Score::parse()` or `Score::open_json()` / `Score::parse_json()` to force a format.
- The `wasm` feature enables `wasm-bindgen` exports for in-memory parsing and SVG rendering. It is independent from `python` and `image`; do not use local file-path APIs in browser builds.
- The opt-in `image` feature enables direct PNG/JPEG output and `Drawing.raster()` on a pure-Rust renderer: tiny-skia for pixels, skrifa for fonts. It emulates what Skia rasterized on Linux (analytic anti-aliasing, FreeType-style glyph masks), so output stays close to the Skia renderer it replaced in 0.6.0. It needs no C/C++ toolchain and no system libraries, and builds as a static musl binary. Its raster is always `rgba8888` premultiplied, and the Python module reports the renderer in `pjsekai_scores_rs.RASTER_BACKEND` (`"tiny-skia"`). Set `PJSEKAI_SCORES_TINY_SKIA_HINTING=0` to draw unhinted glyph outlines.
- Text uses the fonts from `font_paths` / `font_dirs` (CLI `--font-path` / `--font-dir`). The `system-fonts` feature (`--features image,system-fonts`, or `cli,image,system-fonts` for the CLI; not in the PyPI wheels or release binaries) also resolves other CSS families, including generic ones such as `sans-serif`, from the system fonts via fontdb, scanned once per process on first use. Without registered fonts and without `system-fonts`, rendering fails with a "no fonts to draw text with" error instead of drawing a chart without text.
- Image output parses CSS colors, font sizes, font weights, and `font-family`.
- `--perf` reports render, layout, setup, draw, encode, copy, write, and total timings. PNG encoding is lossless and deflates the page in bands on the render thread pool; JPEG encoding runs on one thread and takes longer on large charts.
- PNG output uses the Up filter and zlib-rs deflate level 2, deflated in parallel bands (the bytes do not depend on the machine or the thread count); JPEG output uses mozjpeg-rs in its libjpeg-turbo-compatible mode. Set `PJSEKAI_SCORES_PROFILE=1` to log per-render phase timings.
- Image rendering runs on one thread pool (rayon) shared by every render in the process; `RAYON_NUM_THREADS` sizes it (default: all cores); the pixels and the encoded bytes do not depend on it. A process forked after rendering gets a pool of its own on its first render; do not fork while a render is running.
- `Drawing.raster()` renders directly into a read-only native N32 buffer. It is intended for in-process consumers that can compose the pixels without an intermediate PNG encode/decode cycle.
- All `#[pyclass]` types are `Send + Sync` (no `Rc`/`RefCell`), satisfying Python 3.13t / 3.14t free-threaded requirements.
- The default CSS theme is embedded at compile time via `include_str!` — no runtime file lookup required. To use another theme from `css/`, pass it as a custom stylesheet (CLI `--css`, Python `style_sheet=`); it is appended after the default theme.
- The `generate-import-lib` PyO3 feature is enabled so the Windows wheel can be cross-compiled without a local Windows Python installation.

## SVG rendering differences from Python original

The SVG output is functionally equivalent to the Python reference implementation, with the following intentional differences:

| Aspect | Python original | This implementation |
|---|---|---|
| `<use>` attribute | `xlink:href` (SVG 1.1) | `href` (SVG 2.0) |
| `<defs>` blocks | One per sub-SVG | Single merged block |
| Speed-change line layer | Below notes | **Above notes** (drawn last, for readability) |

The speed-change lines (purple horizontal lines marking BPM-speed events) are rendered on top of notes so they are not obscured when a note lands on the same row.

## License

MIT
