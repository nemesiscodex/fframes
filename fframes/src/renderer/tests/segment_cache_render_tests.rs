//! Renders with a render cache (`RenderOptions::render_cache`) on the CPU backend, which
//! draws the same pixels every time, so a cached render can be compared packet for packet
//! with a plain one.

use crate::ffmpeg_sys_fframes::*;
use crate::{
    AudioMap, Color, Duration, EncoderOptions, FFramesContext, Frame, RenderOptions, Scene, Scenes,
    Svgr, Video, cpu::CpuRenderingBackend, fframes_logger::FFramesLoggerVariant,
};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone, Copy)]
struct Part {
    frames: usize,
    color: Color,
    /// Draws something else every time a frame is built, like a film that keeps state.
    unstable: bool,
}

static BUILDS: AtomicUsize = AtomicUsize::new(0);

impl Scene for Part {
    fn duration(&self) -> Duration<'_> {
        Duration::Frames(self.frames)
    }

    fn render_frame(&self, frame: Frame, _: &FFramesContext) -> Svgr<'_> {
        let x = frame.index % 40;
        let width = if self.unstable {
            1 + BUILDS.fetch_add(1, Ordering::Relaxed) % 7
        } else {
            8
        };
        crate::svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">
                <rect x={x} y="8" width={width} height="24" fill={self.color} />
            </svg>
        )
    }
}

struct TwoParts([Part; 2]);

impl Video for TwoParts {
    const FPS: usize = 10;
    const WIDTH: usize = 64;
    const HEIGHT: usize = 48;
    const BACKGROUND_COLOR: Color = Color::rgb(20, 20, 20);

    fn duration(&self) -> Duration<'_> {
        Duration::Auto
    }

    fn audio(&self) -> AudioMap<'_> {
        AudioMap::none()
    }

    fn define_scenes(&self) -> Scenes<'_> {
        Scenes::from(vec![&self.0[0] as &dyn Scene, &self.0[1] as &dyn Scene])
    }

    fn render_frame<'a>(&'a self, frame: Frame, ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {
        ctx.render_scenes(&frame)
    }
}

const RED: Color = Color::rgb(220, 40, 40);
const BLUE: Color = Color::rgb(40, 40, 220);
const GREEN: Color = Color::rgb(40, 220, 40);

fn part(frames: usize, color: Color) -> Part {
    Part {
        frames,
        color,
        unstable: false,
    }
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fframes-cache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    /// Renders with the shared cache, with a cache of its own (every segment drawn, in the
    /// layout of a cached render) or without a cache.
    fn render(&self, video: &TwoParts, name: &str, cache: Option<&str>) -> PathBuf {
        let output = self.0.join(format!("{name}.mp4"));
        crate::render(
            &output,
            video,
            CpuRenderingBackend {
                concurrency: 3,
                ..Default::default()
            },
            &RenderOptions {
                logger: FFramesLoggerVariant::Silent,
                tmp_files_directory: Some(&self.0.join(format!("{name}-chunks"))),
                render_cache: cache.map(|cache| self.0.join(cache)),
                video_encoder_options: EncoderOptions {
                    preferred_encoder: Some("libx264"),
                    codec_params: Some(&[("crf", "20"), ("preset", "veryfast")]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap_or_else(|err| panic!("{name}: {err}"));
        output
    }

    fn cached_files(&self) -> usize {
        std::fs::read_dir(self.0.join("cache"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "mp4"))
            .count()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `(first frame, status)` of every segment in the manifest next to `output`.
fn statuses(output: &Path) -> Vec<(usize, String)> {
    let text = std::fs::read_to_string(crate::render_cache_manifest_path(output)).unwrap();
    text.lines()
        .filter_map(|line| {
            let frames = line.split("\"frames\": [").nth(1)?;
            let start = frames.split(',').next()?.trim().parse().ok()?;
            let status = line.split("\"status\": \"").nth(1)?.split('"').next()?;
            Some((start, status.to_owned()))
        })
        .collect()
}

/// The data of every video packet with its timestamp in frames.
fn packets(path: &Path) -> Vec<(i64, Vec<u8>)> {
    unsafe {
        let filename = CString::new(path.to_str().unwrap()).unwrap();
        let mut input = std::ptr::null_mut();
        assert_eq!(
            avformat_open_input(
                &raw mut input,
                filename.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut()
            ),
            0
        );
        assert!(avformat_find_stream_info(input, std::ptr::null_mut()) >= 0);
        let stream = *(*input).streams;
        let packet = av_packet_alloc();
        let mut packets = Vec::new();
        while av_read_frame(input, packet) >= 0 {
            if (*packet).stream_index == (*stream).index {
                av_packet_rescale_ts(
                    packet,
                    (*stream).time_base,
                    AVRational {
                        num: 1,
                        den: TwoParts::FPS as i32,
                    },
                );
                packets.push((
                    (*packet).pts,
                    std::slice::from_raw_parts((*packet).data, (*packet).size as usize).to_vec(),
                ));
            }
            av_packet_unref(packet);
        }
        let mut packet = packet;
        av_packet_free(&raw mut packet);
        avformat_close_input(&raw mut input);
        packets.sort_by_key(|(pts, _)| *pts);
        packets
    }
}

/// Every frame of `a` and `b` decoded, a mean difference of encoding noise.
fn assert_frames_close(a: &Path, b: &Path, frames: i64) {
    use crate::media::FFmpegDecoder;
    unsafe {
        let mut a_decoder = FFmpegDecoder::new(a, TwoParts::FPS, 1).unwrap();
        let mut b_decoder = FFmpegDecoder::new(b, TwoParts::FPS, 1).unwrap();
        for frame in 0..frames {
            let pixels = |decoder: &mut FFmpegDecoder| {
                assert!(decoder.decode_up_to(frame).unwrap(), "frame {frame}");
                decoder
                    .get_raw_frame()
                    .convert_last_decoded_frame_into_svg_image(None)
                    .unwrap()
                    .data
                    .to_vec()
            };
            let (a_pixels, b_pixels) = (pixels(&mut a_decoder), pixels(&mut b_decoder));
            let total: u64 = a_pixels
                .iter()
                .zip(&b_pixels)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum();
            let mean = total as f64 / a_pixels.len() as f64;
            assert!(mean < 1.5, "frame {frame} differs by {mean:.2} on average");
        }
    }
}

#[test]
fn a_cached_render_reuses_unchanged_segments_and_matches_a_plain_render() {
    let workspace = Workspace::new();
    // At 10 fps segments are 30 frames from each scene start: 0..30, 30..45 | 45..75, 75..85
    let first = TwoParts([part(45, RED), part(40, BLUE)]);
    let cold = workspace.render(&first, "cold", Some("cache"));
    assert_eq!(
        statuses(&cold),
        [(0, "miss"), (30, "miss"), (45, "miss"), (75, "miss")].map(|(f, s)| (f, s.to_owned()))
    );
    assert_eq!(workspace.cached_files(), 4);

    let warm = workspace.render(&first, "warm", Some("cache"));
    assert!(statuses(&warm).iter().all(|(_, status)| status == "hit"));
    assert_eq!(packets(&warm), packets(&cold));
    assert_eq!(packets(&warm).len(), 85);

    // the second scene changes color: only its segments are drawn
    let recolored = TwoParts([part(45, RED), part(40, GREEN)]);
    let changed = workspace.render(&recolored, "changed", Some("cache"));
    assert_eq!(
        statuses(&changed),
        [(0, "hit"), (30, "hit"), (45, "miss"), (75, "miss")].map(|(f, s)| (f, s.to_owned()))
    );
    // the same as drawing every segment again
    let fresh = workspace.render(&recolored, "fresh", Some("fresh-cache"));
    assert_eq!(packets(&changed), packets(&fresh));
    // and as a plain render, but for its other segment cuts
    let plain = workspace.render(&recolored, "plain", None);
    assert!(!crate::render_cache_manifest_path(&plain).exists());
    assert_frames_close(&changed, &plain, 85);

    // the first scene grows by 10 frames: the second scene moved, its segments are reused
    let longer = TwoParts([part(55, RED), part(40, GREEN)]);
    let shifted = workspace.render(&longer, "shifted", Some("cache"));
    assert_eq!(
        statuses(&shifted),
        [(0, "hit"), (30, "miss"), (55, "hit"), (85, "hit")].map(|(f, s)| (f, s.to_owned()))
    );
    let fresh_longer = workspace.render(&longer, "fresh-longer", Some("fresh-longer-cache"));
    assert_eq!(packets(&shifted), packets(&fresh_longer));
    let plain_longer = workspace.render(&longer, "plain-longer", None);
    assert_frames_close(&shifted, &plain_longer, 95);
    assert_eq!(packets(&shifted).len(), 95);
}

#[test]
fn frames_built_differently_than_hashed_are_not_stored() {
    let workspace = Workspace::new();
    let unstable = TwoParts([
        part(30, RED),
        Part {
            frames: 30,
            color: BLUE,
            unstable: true,
        },
    ]);
    let output = workspace.render(&unstable, "unstable", Some("cache"));
    assert_eq!(
        statuses(&output),
        [(0, "miss"), (30, "uncached")].map(|(f, s)| (f, s.to_owned()))
    );
    assert_eq!(workspace.cached_files(), 1);
    assert_eq!(packets(&output).len(), 60);
}
