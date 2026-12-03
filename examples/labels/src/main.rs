use fframes::{RenderOptions, StaticMediaProvider, cli};
#[cfg(all(
    not(test),
    feature = "dynamic-linking",
    any(target_os = "macos", target_os = "linux"),
    not(target_feature = "crt-static")
))]
use fframes_dylib as _;
use fframes_skia_renderer::cli::SkiaRenderers;
use labels_example::{LabelsMedia, LabelsVideo};
use std::process::ExitCode;

fn main() -> ExitCode {
    let media = LabelsMedia::prepare().unwrap();
    let video = LabelsVideo { media: &media };

    cli::new(
        &video,
        RenderOptions {
            media: Some(&media),
            ..Default::default()
        },
    )
    .preview(fframes_native_player::cli_preview)
    .renderers(SkiaRenderers::default())
    .run()
}
