//! Cached renders ([`RenderOptions::render_cache`], `render --cache DIR` on the command
//! line): a render that reuses the encoded segments whose frames did not change.
//!
//! A cached render cuts the video into segments that start on every scene's first frame and
//! then every [`cache_segment_frames`], so a scene that only moved in time keeps its
//! segments. A scene's last segment may be short. Before anything is drawn, every frame is
//! built with `Video::render_frame` and hashed (see [`ContentHasher`]). The key of a segment
//! hashes its frames and everything else that decides its pixels and its encoding
//! ([`global_key`]): fonts, the fframes sources and `Cargo.lock`, `FFmpeg`, the encoder and
//! its options, the backend, the size, the frame rate and the background.
//!
//! A segment whose key has a file in the cache directory is neither drawn nor encoded: the
//! join copies the packets of the cached file. The others render as in a plain render and
//! their files are copied into the cache. The join and the audio work as before.
//!
//! The render hashes every frame it draws again. A frame that comes out different from the
//! hash pass (state kept between frames, randomness, a clock) keeps its segment out of the
//! cache, so content the hash did not see is never reused. Frames with content the hash
//! cannot see (`fframes::wgpu_layer` textures) are never cached.
//!
//! Next to the output, `<output>.render-cache.json` lists every segment with its key and
//! whether it was reused.

use super::fframes_logger::{FFramesLogger, json_string};
use super::renderer_error::{FFramesRendererError, FFramesRendererResult};
use super::scheduler::{FrameClaim, FrameScheduler};
use super::segment_writer::SegmentWriter;
use crate::usvgr::{self, fontdb};
use crate::{FFramesContext, Frame, RenderOptions, Svgr, TextCache, Video, VideoDecodersWorker};
use siphasher::sip128::{Hasher128, SipHasher13};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::Hasher;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

/// Changes whenever the keys mean something else.
const FORMAT: &str = "fframes-render-cache-1";
/// The id of the images [`content_key_image`] returns.
const CONTENT_KEY_PREFIX: &str = "fframes-svgr-key:";
/// Ends the id of a [`content_key_image`] whose tree has content the hash can not see.
const HIDDEN_SUFFIX: &str = ":hidden";
/// Fewer reused frames than this do not measure the time a frame takes.
const MIN_MEASURED_FRAMES: usize = 240;

type Key = u128;

fn hasher() -> SipHasher13 {
    SipHasher13::new_with_keys(0x6666_7261_6d65_735f, 0x7365_676d_656e_7473)
}

fn hex(key: Key) -> String {
    format!("{key:032x}")
}

/// The length of the segments of a cached render, before scene starts cut them: about
/// three seconds, a multiple of the shortest segment the encoder options allow. Unlike a
/// plain render's it does not depend on the length of the video, so a film that grows
/// keeps its keys. With `EncoderOptions::segment_frames` set it is that value.
pub fn cache_segment_frames(options: &super::EncoderOptions, fps: usize) -> usize {
    let min = options.min_segment_frames(fps);
    match options.segment_frames {
        Some(_) => min,
        None => (3 * fps.max(1)).next_multiple_of(min).max(min),
    }
}

/// Cuts `range` (video frames) into the segments of a cached render: a cut on every scene
/// start, and from each scene start every `length` frames until the next one. A range that
/// starts inside a scene keeps the cuts of the whole render after its first frame, so its
/// segments share keys with a full render's.
pub fn cache_segments(
    range: Range<usize>,
    scene_starts: &[usize],
    length: usize,
) -> Vec<Range<usize>> {
    if range.is_empty() {
        return Vec::new();
    }
    let length = length.max(1);
    let mut anchors: Vec<usize> = scene_starts.iter().copied().chain([0]).collect();
    anchors.sort_unstable();
    anchors.dedup();

    let mut cuts = vec![range.start];
    for (index, anchor) in anchors.iter().enumerate() {
        let next = anchors.get(index + 1).copied().unwrap_or(usize::MAX);
        if next <= range.start || *anchor >= range.end {
            continue;
        }
        let mut cut = *anchor;
        if cut < range.start {
            // the first cut of this scene after the start of the range
            cut += (range.start - cut).div_ceil(length) * length;
        }
        while cut < next.min(range.end) {
            if cut > range.start {
                cuts.push(cut);
            }
            cut += length;
        }
    }
    cuts.push(range.end);
    cuts.dedup();
    cuts.windows(2).map(|pair| pair[0]..pair[1]).collect()
}

/// Where a render that uses a cache writes its manifest: `out.mp4` gets
/// `out.render-cache.json`.
pub fn render_cache_manifest_path(output: &Path) -> PathBuf {
    output.with_extension("render-cache.json")
}

thread_local! {
    /// Content hashes of the images seen last on this thread. The image is kept so its
    /// address is not reused while it is in here.
    static IMAGE_KEYS: RefCell<HashMap<usize, (Arc<usvgr::PreloadedImageData>, Key)>> =
        RefCell::new(HashMap::new());
}

/// The images a thread remembers, enough for the still images of a film. Video frames
/// change every frame and push them out.
const REMEMBERED_IMAGES: usize = 64;

fn image_content_key(image: &Arc<usvgr::PreloadedImageData>) -> Key {
    let address = Arc::as_ptr(image) as usize;
    if let Some(key) = IMAGE_KEYS.with_borrow(|keys| keys.get(&address).map(|(_, key)| *key)) {
        return key;
    }

    let mut hasher = hasher();
    hasher.write_u32(image.width);
    hasher.write_u32(image.height);
    hasher.write_usize(image.data.len());
    hasher.write(&image.data);
    let key = hasher.finish128().as_u128();

    IMAGE_KEYS.with_borrow_mut(|keys| {
        if keys.len() >= REMEMBERED_IMAGES {
            keys.clear();
        }
        keys.insert(address, (Arc::clone(image), key));
    });
    key
}

/// What a frame was made of, as far as its pixels go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameContent {
    key: Key,
    /// Has content the hash cannot see: never cached.
    hidden: bool,
    /// Has images of `render_svgr`, which the hash pass names by their tree and the render
    /// rasterizes. The render can not hash such a frame the same way.
    svgr_images: bool,
}

/// Feeds what decides a frame's pixels to a hash: every node and attribute of the tree,
/// with exact numbers (the `Display` of the tree rounds colors and leaves paths out), the
/// pixels of every image and of every named image an attribute refers to, and the inputs of
/// every shader.
pub(crate) struct ContentHasher<'i> {
    hasher: SipHasher13,
    named_images: &'i HashMap<String, Key>,
    text: String,
    hidden: bool,
    svgr_images: bool,
}

impl<'i> ContentHasher<'i> {
    pub(crate) fn new(named_images: &'i HashMap<String, Key>) -> Self {
        Self {
            hasher: hasher(),
            named_images,
            text: String::new(),
            hidden: false,
            svgr_images: false,
        }
    }

    pub(crate) fn finish(self) -> FrameContent {
        FrameContent {
            key: self.hasher.finish128().as_u128(),
            hidden: self.hidden,
            svgr_images: self.svgr_images,
        }
    }

    fn tag(&mut self, tag: u8) {
        self.hasher.write_u8(tag);
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.hasher.write_usize(bytes.len());
        self.hasher.write(bytes);
    }

    fn str(&mut self, value: &str) {
        self.bytes(value.as_bytes());
    }

    /// `Debug` prints floats exactly (the shortest text that parses back to the same value).
    fn debug(&mut self, value: &dyn std::fmt::Debug) {
        let mut text = std::mem::take(&mut self.text);
        text.clear();
        let _ = write!(text, "{value:?}");
        self.str(&text);
        self.text = text;
    }

    /// A string attribute, and the pixels of the named image it refers to.
    fn string_value(&mut self, value: &str) {
        self.str(value);
        if let Some(key) = self.named_images.get(value) {
            self.tag(1);
            self.hasher.write_u128(*key);
        } else {
            self.tag(0);
        }
    }

    pub(crate) fn svgr(&mut self, svgr: &Svgr<'_>) {
        #[cfg(feature = "compile-time-svgtree")]
        self.nodes(&svgr.svg_tree.nodes);
        #[cfg(not(feature = "compile-time-svgtree"))]
        {
            // The named images it refers to are part of `global_key`.
            self.str(&svgr.value);
        }
    }

    #[cfg(feature = "compile-time-svgtree")]
    fn nodes(&mut self, nodes: &[Option<usvgr::svgtree::NestedNodeData<'_>>]) {
        self.hasher.write_usize(nodes.len());
        for node in nodes {
            match node {
                None => self.tag(0),
                Some(node) => {
                    self.tag(1);
                    self.node(node);
                }
            }
        }
    }

    #[cfg(feature = "compile-time-svgtree")]
    fn node(&mut self, node: &usvgr::svgtree::NestedNodeData<'_>) {
        use usvgr::svgtree::NestedNodeKind;

        match &node.kind {
            NestedNodeKind::Root => self.tag(0),
            NestedNodeKind::Element { tag_name } => {
                self.tag(1);
                self.hasher.write_u32(*tag_name as u32);
            }
            NestedNodeKind::Text(text) => {
                self.tag(2);
                self.str(text.as_str());
            }
        }
        // `static_hash` only names the node for the converter's caches.
        self.hasher.write_usize(node.attrs.len());
        for attribute in &node.attrs {
            self.hasher.write_u32(attribute.name as u32);
            self.value(&attribute.value);
        }
        self.nodes(&node.children);
    }

    #[cfg(feature = "compile-time-svgtree")]
    fn value(&mut self, value: &usvgr::svgtree::SvgAttributeValue<'_>) {
        use usvgr::svgtree::SvgAttributeValue;

        match value {
            SvgAttributeValue::Float(number, text) => {
                self.tag(0);
                self.hasher.write_u32(number.to_bits());
                self.string_value(text.as_str());
            }
            SvgAttributeValue::Length(length) => {
                self.tag(1);
                self.debug(length);
            }
            SvgAttributeValue::Transform(transform) => {
                self.tag(2);
                self.debug(transform);
            }
            SvgAttributeValue::Color(color) => {
                self.tag(3);
                self.debug(color);
            }
            SvgAttributeValue::StringStorage(text) => {
                self.tag(4);
                self.string_value(text.as_str());
            }
            SvgAttributeValue::ImageData(image) => {
                self.tag(5);
                self.image(image);
            }
            SvgAttributeValue::PathData(segments) => {
                self.tag(6);
                self.debug(&segments.as_ref());
            }
            SvgAttributeValue::StaticPath(path) => {
                self.tag(7);
                self.debug(&path.segments());
            }
        }
    }

    fn image(&mut self, image: &Arc<usvgr::PreloadedImageData>) {
        if let Some(key) = image.id.strip_prefix(CONTENT_KEY_PREFIX) {
            self.svgr_images = true;
            // a `render_svgr` tree with hidden content
            self.hidden |= key.ends_with(HIDDEN_SUFFIX);
            self.tag(0);
            self.str(key);
            return;
        }
        if let Some(draw) = crate::resolve_shader_draw(image) {
            self.tag(1);
            self.shader(&draw);
            return;
        }
        if is_marker(image) {
            // a texture or another value only the backend can see
            self.hidden = true;
            self.tag(2);
            return;
        }
        self.tag(3);
        self.hasher.write_u128(image_content_key(image));
    }

    fn shader(&mut self, draw: &crate::ShaderDraw) {
        self.str(draw.shader.sksl_source());
        self.hasher.write_usize(draw.uniforms.len());
        for (name, value) in &draw.uniforms {
            self.str(name);
            match value {
                crate::ShaderUniformValue::Image(image) => self.image(image),
                value => self.debug(value),
            }
        }
        self.hasher.write_u32(draw.time.to_bits());
        self.hasher.write_u32(draw.time_delta.to_bits());
        self.hasher.write_usize(draw.frame);
    }
}

/// A marker image (`fframes_media::markers`): 1x1, transparent, an id like
/// `fframes-wgpu:12`. What it draws lives outside the frame.
fn is_marker(image: &usvgr::PreloadedImageData) -> bool {
    image.width == 1
        && image.height == 1
        && image.data.iter().all(|byte| *byte == 0)
        && image
            .id
            .strip_prefix("fframes-")
            .is_some_and(|rest| rest.contains(':'))
}

/// What `render_svgr` returns while frames are hashed: a 1x1 image named by the hash of
/// the tree and its size, see `SvgrImages::for_content_keys`.
pub(crate) fn content_key_image(
    svgr: &Svgr<'_>,
    width: u32,
    height: u32,
) -> crate::media::ImageData<'static> {
    let named = HashMap::new();
    let mut content = ContentHasher::new(&named);
    content.svgr(svgr);
    content.hasher.write_u32(width);
    content.hasher.write_u32(height);
    let content = content.finish();
    // a tree with hidden content makes the frame that shows it hidden
    let id = format!(
        "{CONTENT_KEY_PREFIX}{}{}",
        hex(content.key),
        if content.hidden { HIDDEN_SUFFIX } else { "" }
    );
    let image = Arc::new(usvgr::PreloadedImageData {
        data: std::borrow::Cow::Borrowed(&[0; 4]),
        width: 1,
        height: 1,
        id: id.clone(),
    });
    crate::media::ImageData::new_from_raw_data(
        image,
        id,
        crate::media::ImageMetadata { width, height },
    )
}

fn frame_content(svgr: &Svgr<'_>, named_images: &HashMap<String, Key>) -> FrameContent {
    let mut content = ContentHasher::new(named_images);
    content.svgr(svgr);
    content.finish()
}

/// The project's `Cargo.lock`: the first one in the folders above the running program
/// (`target/release/film` finds `Cargo.lock` of the film). It names the version of every
/// crate the pixels go through, Skia and usvgr among them.
fn project_lock() -> Option<Vec<u8>> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    exe.ancestors()
        .skip(1)
        .map(|folder| folder.join("Cargo.lock"))
        .find(|lock| lock.is_file())
        .and_then(|lock| std::fs::read(lock).ok())
}

fn ffmpeg_version() -> String {
    use crate::ffmpeg_sys_fframes::{av_version_info, avcodec_configuration, avcodec_version};
    unsafe {
        let text = |text: *const std::ffi::c_char| {
            if text.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(text)
                    .to_string_lossy()
                    .into_owned()
            }
        };
        format!(
            "{} {} {}",
            text(av_version_info()),
            avcodec_version(),
            text(avcodec_configuration())
        )
    }
}

/// The content hash of every named image (`MediaProvider::populate_image_source`).
fn named_image_keys(options: &usvgr::Options<'_>) -> HashMap<String, Key> {
    options.image_data.map_or_default(|images| {
        images
            .iter()
            .map(|(name, image)| (name.clone(), image_content_key(image)))
            .collect()
    })
}

/// Everything besides the frames that decides the pixels and the encoding of a segment.
#[allow(clippy::too_many_arguments)]
fn global_key(
    backend: &str,
    writer: &SegmentWriter<'_, '_, '_>,
    render_options: &RenderOptions<'_, '_>,
    usvg_options: &usvgr::Options<'_>,
    font_db: &fontdb::Database,
    named_images: &HashMap<String, Key>,
    background: crate::Color,
    lock: Option<&[u8]>,
) -> FFramesRendererResult<Key> {
    let mut content = ContentHasher::new(named_images);
    content.str(FORMAT);
    content.str(env!("CARGO_PKG_VERSION"));
    content.str(env!("FFRAMES_SOURCE_FINGERPRINT"));
    content.bytes(lock.unwrap_or(b"no Cargo.lock"));
    content.str(&ffmpeg_version());
    content.str(backend);

    let encoder = writer
        .encoder_info()
        .map_err(|err| FFramesRendererError::RenderChunkError(0, err))?;
    content.str(encoder.name());
    content.debug(&(encoder.width, encoder.height, encoder.fps));
    content.debug(encoder.options);
    let input = writer.encoder_input();
    content.debug(&(input.pixel_format, input.color_matrix));
    content.str(writer.extension());
    content
        .hasher
        .write_u64(render_options.scale_resolution.to_bits());
    content.debug(&background);

    content.debug(&(
        &usvg_options.resources_dir,
        usvg_options.dpi,
        &usvg_options.font_family,
        usvg_options.font_size,
        &usvg_options.languages,
        usvg_options.shape_rendering,
        usvg_options.fast_shapes,
        usvg_options.text_rendering,
        usvg_options.image_rendering,
        usvg_options.default_size,
        usvg_options.sub_svg_data.map(|trees| {
            let mut names: Vec<_> = trees.keys().collect();
            names.sort();
            names
        }),
    ));
    #[cfg(not(feature = "compile-time-svgtree"))]
    {
        // the tree is text that names its images
        let mut names: Vec<_> = named_images.iter().collect();
        names.sort();
        for (name, key) in names {
            content.str(name);
            content.hasher.write_u128(*key);
        }
    }

    // The faces in the order the database lists them, which decides the fallbacks.
    let mut fonts: HashMap<(usize, usize), Key> = HashMap::new();
    for face in font_db.faces() {
        content.debug(&(
            &face.families,
            &face.post_script_name,
            face.index,
            face.style,
            face.weight,
            face.stretch,
            face.monospaced,
        ));
        let data = font_db.with_face_data(face.id, |data, _| {
            *fonts
                .entry((data.as_ptr() as usize, data.len()))
                .or_insert_with(|| {
                    let mut hasher = hasher();
                    hasher.write(data);
                    hasher.finish128().as_u128()
                })
        });
        content.debug(&data);
    }

    Ok(content.finish().key)
}

/// The status of a segment of a cached render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// The cache has it: not drawn.
    Hit,
    /// Drawn and stored.
    Miss,
    /// Drawn, not stored: its frames have content the hash does not see, or the render
    /// built one of them differently than the hash pass.
    Uncached,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Hit => "hit",
            Status::Miss => "miss",
            Status::Uncached => "uncached",
        }
    }
}

struct PlannedSegment {
    /// Output frames.
    frames: Range<usize>,
    key: Option<Key>,
    hit: bool,
    scene: String,
}

struct CachedRender {
    directory: PathBuf,
    extension: String,
    segments: Vec<PlannedSegment>,
    /// The content of every output frame, from the hash pass.
    frames: Vec<FrameContent>,
    /// A frame of the segment rendered differently than in the hash pass.
    unstable: Vec<AtomicBool>,
    named_images: HashMap<String, Key>,
    hash_seconds: f32,
    draw_started: std::sync::Mutex<Option<Instant>>,
}

impl CachedRender {
    fn segment_of(&self, frame: usize) -> usize {
        self.segments
            .partition_point(|segment| segment.frames.start <= frame)
            .saturating_sub(1)
    }

    fn path(&self, key: Key) -> PathBuf {
        self.directory
            .join(format!("{}.{}", hex(key), self.extension))
    }
}

/// The segments a render encodes, and with a cache, which of them it takes from there.
/// Rendering backends create it after negotiating the encoder input, render the frames of
/// [`Self::scheduler`], pass every frame they build to [`Self::check_frame`] and the files
/// of the segment writer to [`Self::finish`].
pub struct SegmentPlan {
    total_frames: usize,
    min_segment_frames: usize,
    cache: Option<CachedRender>,
}

impl SegmentPlan {
    /// A render without cache: the segments of a plain render.
    pub fn plain(total_frames: usize, min_segment_frames: usize) -> Self {
        Self {
            total_frames,
            min_segment_frames,
            cache: None,
        }
    }

    /// The plan of the render `render_options` describes. Without
    /// [`RenderOptions::render_cache`] it is [`Self::plain`]. With it, builds and hashes every
    /// frame of the render on all threads and looks the segments up in the cache.
    ///
    /// `backend` names the backend and anything of it that changes pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare<'a, 'media: 'a, TVideo: Video + Sync>(
        video: &'a TVideo,
        ctx: &'a FFramesContext<'a, 'media>,
        render_options: &RenderOptions<'a, 'media>,
        usvg_options: &usvgr::Options<'_>,
        font_db: &fontdb::Database,
        writer: &SegmentWriter<'_, '_, '_>,
        backend: &str,
        background: crate::Color,
        logger: &Arc<dyn FFramesLogger>,
    ) -> FFramesRendererResult<Self> {
        let range = render_options.output_frame_range(ctx.duration_in_frames);
        let fps = ctx.time_base.fps;
        let min_segment_frames = render_options.video_encoder_options.min_segment_frames(fps);
        let Some(directory) = &render_options.render_cache else {
            return Ok(Self::plain(range.len(), min_segment_frames));
        };
        std::fs::create_dir_all(directory)?;
        let started = Instant::now();

        let scene_starts: Vec<usize> = ctx.scenes.map_or_default(|scenes| {
            scenes
                .timeline
                .iter()
                .map(|(frames, _, _)| frames.start)
                .collect()
        });
        let length = cache_segment_frames(&render_options.video_encoder_options, fps);
        let video_segments = cache_segments(range.clone(), &scene_starts, length);

        let named_images = named_image_keys(usvg_options);
        let global = global_key(
            backend,
            writer,
            render_options,
            usvg_options,
            font_db,
            &named_images,
            background,
            project_lock().as_deref(),
        )?;

        let frames_content = hash_frames(
            video,
            ctx,
            &video_segments,
            range.start,
            usvg_options,
            font_db,
            &named_images,
        )?;

        let directory = directory.clone();
        let extension = writer.extension().to_owned();
        let mut hit_frames = 0;
        let segments: Vec<PlannedSegment> = video_segments
            .iter()
            .map(|video_frames| {
                let frames = video_frames.start - range.start..video_frames.end - range.start;
                let key = segment_key(global, &frames_content[frames.clone()]);
                let hit = key.is_some_and(|key| {
                    directory
                        .join(format!("{}.{}", hex(key), extension))
                        .is_file()
                });
                if hit {
                    hit_frames += frames.len();
                }
                let scene = ctx
                    .scenes_at(video_frames.start)
                    .last()
                    .map_or_default(|(_, name)| crate::short_scene_name(name).to_owned());
                PlannedSegment {
                    frames,
                    key,
                    hit,
                    scene,
                }
            })
            .collect();

        // the progress counts the frames the cache has as done
        for frame in 0..hit_frames {
            logger.log_frame(frame, 0);
        }

        Ok(Self {
            total_frames: range.len(),
            min_segment_frames,
            cache: Some(CachedRender {
                directory,
                extension,
                unstable: segments.iter().map(|_| AtomicBool::new(false)).collect(),
                segments,
                frames: frames_content,
                named_images,
                hash_seconds: started.elapsed().as_secs_f32(),
                draw_started: std::sync::Mutex::new(None),
            }),
        })
    }

    /// Hands out the frames of the segments to draw.
    pub fn scheduler(&self, workers: usize) -> FrameScheduler {
        self.scheduler_with_max_runs(workers, workers)
    }

    pub fn scheduler_with_max_runs(&self, workers: usize, max_runs: usize) -> FrameScheduler {
        let Some(cache) = &self.cache else {
            return FrameScheduler::with_max_runs(
                self.total_frames,
                workers,
                self.min_segment_frames,
                max_runs,
            );
        };
        *cache.draw_started.lock().unwrap() = Some(Instant::now());
        let missing: Vec<Range<usize>> = cache
            .segments
            .iter()
            .filter(|segment| !segment.hit)
            .map(|segment| segment.frames.clone())
            .collect();
        FrameScheduler::for_segments(&missing, workers, max_runs, false)
    }

    /// Checks a frame the render built against the hash pass. A frame that differs keeps
    /// its segment out of the cache. Call it for every claimed frame, before converting the
    /// tree. Does nothing without a cache.
    pub fn check_frame(&self, claim: FrameClaim, svgr: &Svgr<'_>) {
        let Some(cache) = &self.cache else {
            return;
        };
        let Some(expected) = cache.frames.get(claim.frame) else {
            return;
        };
        // the render rasterizes `render_svgr` trees the hash pass only named
        if expected.hidden || expected.svgr_images {
            return;
        }
        if frame_content(svgr, &cache.named_images) != *expected {
            let segment = cache.segment_of(claim.frame);
            if !cache.unstable[segment].swap(true, Ordering::Relaxed) {
                crate::log::warn!(
                    "render cache: frame {} came out different than when it was hashed \
                     (state kept between frames, randomness or a clock?); its segment is \
                     not stored",
                    claim.frame
                );
            }
        }
    }

    /// The files to join, in timeline order: the cached ones and the ones the writer
    /// finished (`SegmentWriter::finish_segments`). Stores the new segments in the cache and
    /// writes the manifest next to `output`.
    pub fn finish(
        self,
        rendered: Vec<(usize, PathBuf)>,
        output: &Path,
    ) -> FFramesRendererResult<Vec<PathBuf>> {
        let Some(cache) = self.cache else {
            return Ok(rendered.into_iter().map(|(_, path)| path).collect());
        };
        let draw_seconds = cache
            .draw_started
            .lock()
            .unwrap()
            .map_or(0.0, |started| started.elapsed().as_secs_f32());

        let mut rendered: HashMap<usize, PathBuf> = rendered.into_iter().collect();
        let mut files = Vec::with_capacity(cache.segments.len());
        let mut statuses = Vec::with_capacity(cache.segments.len());
        for (index, segment) in cache.segments.iter().enumerate() {
            if segment.hit {
                let path = cache.path(segment.key.expect("a hit has a key"));
                touch(&path);
                files.push(path);
                statuses.push(Status::Hit);
                continue;
            }

            let file = rendered.remove(&segment.frames.start).ok_or_else(|| {
                FFramesRendererError::Internal(format!(
                    "segment {:?} was not rendered",
                    segment.frames
                ))
            })?;
            let status = match segment.key {
                Some(key) if !cache.unstable[index].load(Ordering::Relaxed) => {
                    store(&file, &cache.path(key))?;
                    Status::Miss
                }
                _ => Status::Uncached,
            };
            files.push(file);
            statuses.push(status);
        }

        let manifest = Manifest::new(&cache, &statuses, draw_seconds, output);
        std::fs::write(render_cache_manifest_path(output), manifest.to_json())?;
        manifest.remember_frame_time(&cache.directory);
        Ok(files)
    }
}

/// Copies a new segment into the cache. A copy that stopped half way is never found: it
/// gets its name once complete. On APFS the copy is a clone and takes no space.
fn store(file: &Path, path: &Path) -> FFramesRendererResult<()> {
    if path.is_file() {
        return Ok(());
    }
    let partial = path.with_extension(format!("partial-{}", uuid::Uuid::new_v4()));
    std::fs::copy(file, &partial)?;
    std::fs::rename(&partial, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&partial);
    })?;
    Ok(())
}

/// Marks a cached file as used, so the ones no render used for a while can be found by
/// their modification time and deleted.
fn touch(path: &Path) {
    if let Ok(file) = std::fs::File::options().append(true).open(path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
}

/// The key of a segment: its frames in order and the global key. `None` when a frame has
/// content the hash can not see.
fn segment_key(global: Key, frames: &[FrameContent]) -> Option<Key> {
    if frames.iter().any(|frame| frame.hidden) {
        return None;
    }
    let mut hasher = hasher();
    hasher.write_u128(global);
    hasher.write_usize(frames.len());
    for frame in frames {
        hasher.write_u128(frame.key);
    }
    Some(hasher.finish128().as_u128())
}

/// Builds and hashes the frames of `segments` (video frames) on all threads. Returns the
/// content of every output frame (`range_start` is the first video frame of the output).
fn hash_frames<'a, 'media: 'a, TVideo: Video + Sync>(
    video: &'a TVideo,
    ctx: &'a FFramesContext<'a, 'media>,
    segments: &[Range<usize>],
    range_start: usize,
    usvg_options: &usvgr::Options<'_>,
    font_db: &fontdb::Database,
    named_images: &HashMap<String, Key>,
) -> FFramesRendererResult<Vec<FrameContent>> {
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let threads = super::get_thread_count().clamp(1, segments.len().max(1));

    let hashed = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                let (next, failed) = (&next, &failed);
                scope.spawn(
                    move || -> FFramesRendererResult<Vec<(usize, Vec<FrameContent>)>> {
                        let images = crate::SvgrImages::for_content_keys();
                        let text_cache = TextCache::new(10);
                        let decoders = VideoDecodersWorker::new(2);
                        let mut done = Vec::new();
                        images.enter(usvg_options, font_db, || {
                            loop {
                                let index = next.fetch_add(1, Ordering::Relaxed);
                                let Some(segment) = segments.get(index) else {
                                    return Ok(done);
                                };
                                let mut contents = Vec::with_capacity(segment.len());
                                for frame in segment.clone() {
                                    if failed.load(Ordering::Relaxed) {
                                        return Ok(done);
                                    }
                                    if ctx.abort_signal.is_some_and(crate::AbortSignal::is_aborted)
                                    {
                                        return Err(FFramesRendererError::Aborted);
                                    }
                                    let svgr = super::render_frame_guarded(
                                        video,
                                        Frame::__internal_make_for_renderer(
                                            frame,
                                            frame,
                                            ctx.time_base.fps,
                                            text_cache.clone(),
                                            decoders.clone(),
                                        ),
                                        ctx,
                                    )
                                    .inspect_err(|_| failed.store(true, Ordering::Relaxed))?;
                                    contents.push(frame_content(&svgr, named_images));
                                }
                                done.push((index, contents));
                            }
                        })
                    },
                )
            })
            .collect();

        workers
            .into_iter()
            .map(|worker| {
                worker.join().map_err(|_| {
                    FFramesRendererError::Internal("a frame hashing thread panicked".to_owned())
                })?
            })
            .collect::<FFramesRendererResult<Vec<_>>>()
    })?;

    let mut by_segment: Vec<Option<Vec<FrameContent>>> = vec![None; segments.len()];
    for (index, contents) in hashed.into_iter().flatten() {
        by_segment[index] = Some(contents);
    }
    let mut frames = Vec::new();
    for (segment, contents) in segments.iter().zip(by_segment) {
        let contents = contents.ok_or_else(|| {
            FFramesRendererError::Internal(format!("frames {segment:?} were not hashed"))
        })?;
        debug_assert_eq!(frames.len() + range_start, segment.start);
        frames.extend(contents);
    }
    Ok(frames)
}

/// What a cached render did, written next to the output.
struct Manifest<'c> {
    cache: &'c CachedRender,
    statuses: &'c [Status],
    output: PathBuf,
    hash_seconds: f32,
    draw_seconds: f32,
    drawn_frames: usize,
    reused_frames: usize,
    /// Seconds a drawn frame took, measured now or by an earlier render with this cache.
    seconds_per_frame: Option<f32>,
    measured: bool,
}

/// The file in the cache directory that keeps the last measured time of a drawn frame, to
/// estimate the time saved by a render that drew too few frames to measure it.
const FRAME_TIME_FILE: &str = "frame-seconds.txt";

impl<'c> Manifest<'c> {
    fn new(
        cache: &'c CachedRender,
        statuses: &'c [Status],
        draw_seconds: f32,
        output: &Path,
    ) -> Self {
        let frames = |wanted: &dyn Fn(Status) -> bool| -> usize {
            cache
                .segments
                .iter()
                .zip(statuses)
                .filter(|(_, status)| wanted(**status))
                .map(|(segment, _)| segment.frames.len())
                .sum()
        };
        let drawn_frames = frames(&|status| status != Status::Hit);
        let reused_frames = frames(&|status| status == Status::Hit);
        let measured = drawn_frames >= MIN_MEASURED_FRAMES;
        let seconds_per_frame = if measured {
            Some(draw_seconds / drawn_frames as f32)
        } else {
            std::fs::read_to_string(cache.directory.join(FRAME_TIME_FILE))
                .ok()
                .and_then(|text| text.trim().parse().ok())
        };

        Self {
            cache,
            statuses,
            output: output.to_owned(),
            hash_seconds: cache.hash_seconds,
            draw_seconds,
            drawn_frames,
            reused_frames,
            seconds_per_frame,
            measured,
        }
    }

    fn count(&self, status: Status) -> usize {
        self.statuses.iter().filter(|s| **s == status).count()
    }

    fn remember_frame_time(&self, directory: &Path) {
        if let (true, Some(seconds)) = (self.measured, self.seconds_per_frame) {
            let _ = std::fs::write(directory.join(FRAME_TIME_FILE), format!("{seconds}\n"));
        }
    }

    fn to_json(&self) -> String {
        let number = |value: Option<f32>| value.map_or("null".to_owned(), |v| format!("{v:.3}"));
        let mut json = String::new();
        let _ = writeln!(json, "{{");
        let _ = writeln!(json, "  \"format\": {},", json_string(FORMAT));
        let _ = writeln!(
            json,
            "  \"output\": {},",
            json_string(&self.output.to_string_lossy())
        );
        let _ = writeln!(
            json,
            "  \"cache\": {},",
            json_string(&self.cache.directory.to_string_lossy())
        );
        let _ = writeln!(json, "  \"segments_total\": {},", self.statuses.len());
        let _ = writeln!(json, "  \"hits\": {},", self.count(Status::Hit));
        let _ = writeln!(json, "  \"misses\": {},", self.count(Status::Miss));
        let _ = writeln!(json, "  \"uncached\": {},", self.count(Status::Uncached));
        let _ = writeln!(json, "  \"frames_reused\": {},", self.reused_frames);
        let _ = writeln!(json, "  \"frames_drawn\": {},", self.drawn_frames);
        let _ = writeln!(json, "  \"hash_seconds\": {:.3},", self.hash_seconds);
        let _ = writeln!(json, "  \"draw_seconds\": {:.3},", self.draw_seconds);
        let _ = writeln!(
            json,
            "  \"seconds_per_drawn_frame\": {},",
            number(self.seconds_per_frame)
        );
        let _ = writeln!(
            json,
            "  \"estimated_seconds_saved\": {},",
            number(
                self.seconds_per_frame
                    .map(|spf| spf * self.reused_frames as f32 - self.hash_seconds)
            )
        );
        let _ = writeln!(json, "  \"segments\": [");
        for (index, (segment, status)) in self.cache.segments.iter().zip(self.statuses).enumerate()
        {
            let _ = writeln!(
                json,
                "    {{\"frames\": [{}, {}], \"scene\": {}, \"key\": {}, \"status\": \"{}\"}}{}",
                segment.frames.start,
                segment.frames.end,
                json_string(&segment.scene),
                segment
                    .key
                    .map_or("null".to_owned(), |key| format!("\"{}\"", hex(key))),
                status.name(),
                if index + 1 == self.statuses.len() {
                    ""
                } else {
                    ","
                }
            );
        }
        let _ = writeln!(json, "  ]");
        let _ = writeln!(json, "}}");
        json
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_start_on_scene_starts_and_end_short() {
        // scenes at 0, 100 and 130, segments of 48 frames
        let segments = cache_segments(0..200, &[0, 100, 130], 48);
        assert_eq!(
            segments,
            vec![0..48, 48..96, 96..100, 100..130, 130..178, 178..200]
        );
        // without scenes the whole video is one scene
        assert_eq!(
            cache_segments(0..100, &[], 48),
            vec![0..48, 48..96, 96..100]
        );
        assert_eq!(cache_segments(5..5, &[0], 48), Vec::<Range<usize>>::new());
    }

    #[test]
    fn a_scene_that_moved_keeps_its_segments() {
        // the scene that started at 100 starts at 160 after the one before grew
        let before = cache_segments(0..300, &[0, 100], 48);
        let after = cache_segments(0..360, &[0, 160], 48);
        let shifted: Vec<_> = before
            .iter()
            .filter(|range| range.start >= 100)
            .map(|range| range.start + 60..range.end + 60)
            .collect();
        assert!(
            shifted.iter().all(|range| after.contains(range)),
            "{after:?}"
        );
    }

    #[test]
    fn a_range_keeps_the_cuts_of_the_whole_video() {
        let whole = cache_segments(0..300, &[0, 100], 48);
        let part = cache_segments(120..250, &[0, 100], 48);
        // the first segment is cut short at the range start, the rest are the whole video's
        assert_eq!(part[0], 120..148);
        for range in &part[1..part.len() - 1] {
            assert!(whole.contains(range), "{range:?} not in {whole:?}");
        }
        assert_eq!(part.last().unwrap().end, 250);
        assert_eq!(part.first().unwrap().start, 120);
        assert!(part.windows(2).all(|pair| pair[0].end == pair[1].start));
    }

    #[test]
    fn segment_length_is_about_three_seconds_on_the_gop() {
        let options = crate::EncoderOptions::default();
        assert_eq!(cache_segment_frames(&options, 24), 72);
        assert_eq!(cache_segment_frames(&options, 30), 96);
        assert_eq!(cache_segment_frames(&options, 60), 192);
        let one_run = crate::EncoderOptions {
            segment_frames: Some(10_000),
            ..Default::default()
        };
        assert_eq!(cache_segment_frames(&one_run, 24), 10_000);
    }

    fn content(key: Key) -> FrameContent {
        FrameContent {
            key,
            hidden: false,
            svgr_images: false,
        }
    }

    #[test]
    fn segment_keys_follow_every_frame_and_the_global_key() {
        let frames = [content(1), content(2), content(3)];
        let key = segment_key(7, &frames).unwrap();
        assert_eq!(segment_key(7, &frames), Some(key));
        assert_ne!(segment_key(8, &frames), Some(key));
        assert_ne!(
            segment_key(7, &[content(1), content(2), content(4)]),
            Some(key)
        );
        assert_ne!(
            segment_key(7, &[content(2), content(1), content(3)]),
            Some(key)
        );
        assert_ne!(segment_key(7, &frames[..2]), Some(key));

        let mut hidden = frames;
        hidden[1].hidden = true;
        assert_eq!(segment_key(7, &hidden), None);
    }

    #[cfg(feature = "compile-time-svgtree")]
    fn rect(fill: crate::Color, d: &'static str) -> Svgr<'static> {
        crate::svgr!(<svg width="10" height="10"><path d={d} fill={fill} /></svg>)
    }

    #[test]
    #[cfg(feature = "compile-time-svgtree")]
    fn frame_keys_see_what_the_tree_display_rounds_away() {
        let named = HashMap::new();
        let key = |svgr: &Svgr| frame_content(svgr, &named).key;
        let base = key(&rect(crate::Color::rgba(10, 20, 30, 255), "M0 0 L5 5"));
        assert_eq!(
            base,
            key(&rect(crate::Color::rgba(10, 20, 30, 255), "M0 0 L5 5"))
        );
        // the alpha of a color and the numbers of a path are not in `Display`
        assert_ne!(
            base,
            key(&rect(crate::Color::rgba(10, 20, 30, 128), "M0 0 L5 5"))
        );
        assert_ne!(
            base,
            key(&rect(crate::Color::rgba(10, 20, 30, 255), "M0 0 L5 6"))
        );
        assert_ne!(
            base,
            key(&rect(crate::Color::rgba(11, 20, 30, 255), "M0 0 L5 5"))
        );
    }

    fn image(id: &str, pixels: Vec<u8>) -> Arc<usvgr::PreloadedImageData> {
        Arc::new(usvgr::PreloadedImageData {
            data: std::borrow::Cow::Owned(pixels),
            width: 1,
            height: 1,
            id: id.to_owned(),
        })
    }

    #[test]
    fn image_keys_follow_pixels_and_markers_are_hidden() {
        let named = HashMap::from([("logo.png".to_owned(), 5)]);
        let hash = |image: &Arc<usvgr::PreloadedImageData>| {
            let mut content = ContentHasher::new(&named);
            content.image(image);
            content.finish()
        };
        let red = hash(&image("a.png", vec![255, 0, 0, 255]));
        assert_eq!(red.key, hash(&image("b.png", vec![255, 0, 0, 255])).key);
        assert_ne!(red.key, hash(&image("a.png", vec![0, 255, 0, 255])).key);
        assert!(!red.hidden);
        assert!(hash(&image("fframes-wgpu:3", vec![0; 4])).hidden);
        // a file whose name starts like a marker is still an image
        assert!(!hash(&image("fframes-logo.png", vec![0; 4])).hidden);

        // a named image counts with its pixels
        let mut with_name = ContentHasher::new(&named);
        with_name.string_value("logo.png");
        let renamed = HashMap::from([("logo.png".to_owned(), 6)]);
        let mut changed = ContentHasher::new(&renamed);
        changed.string_value("logo.png");
        assert_ne!(with_name.finish().key, changed.finish().key);
    }

    #[test]
    fn render_svgr_images_are_named_by_their_tree_and_size() {
        let id =
            |svgr: Svgr<'static>, size: u32| content_key_image(&svgr, size, size).href().id.clone();
        let small = id(crate::svgr!(<rect width="1" height="2" fill="red" />), 10);
        assert!(small.starts_with(CONTENT_KEY_PREFIX));
        assert_eq!(
            small,
            id(crate::svgr!(<rect width="1" height="2" fill="red" />), 10)
        );
        assert_ne!(
            small,
            id(crate::svgr!(<rect width="1" height="3" fill="red" />), 10)
        );
        assert_ne!(
            small,
            id(crate::svgr!(<rect width="1" height="2" fill="red" />), 20)
        );

        let named = HashMap::new();
        let mut content = ContentHasher::new(&named);
        content.image(&content_key_image(&crate::svgr!(<g />), 4, 4).href());
        let content = content.finish();
        assert!(content.svgr_images && !content.hidden);
    }

    #[test]
    fn manifest_sits_next_to_the_output() {
        assert_eq!(
            render_cache_manifest_path(Path::new("deliver/render.mp4")),
            Path::new("deliver/render.render-cache.json")
        );
    }
}
