//! A chef walks into a room, a "pstack" pill follows the chef's hat through a camera push, and a
//! hand-placed note covers the wall clock on purpose: `inspect --layout` reports it.
use fframes::{
    Color, Edge, FFramesContext, FontQuery, Frame, Scale, Svgr, Transform, Video,
    animation::Easing, include_media_dir, label,
};

include_media_dir!(pub struct LabelsMedia, "examples/labels/media");

#[derive(Debug)]
pub struct LabelsVideo<'a> {
    pub media: &'a LabelsMedia,
}

fn camera(scale: f64, x: f64, y: f64) -> Transform {
    Transform {
        translate_x: x,
        translate_y: y,
        scale: Scale { x: scale, y: scale },
        ..Default::default()
    }
}

impl Video for LabelsVideo<'_> {
    const FPS: usize = 30;
    const WIDTH: usize = 1920;
    const HEIGHT: usize = 1080;
    const BACKGROUND_COLOR: Color = Color::rgb(15, 23, 42);

    fn duration(&self) -> fframes::Duration<'_> {
        fframes::Duration::Seconds(6.)
    }

    fn audio(&self) -> fframes::AudioMap<'_> {
        fframes::AudioMap::none()
    }

    fn render_frame<'a>(&'a self, mut frame: Frame, ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {
        let walk = frame.animate(&fframes::timeline!(
            at 0.0 => 2.2, animate Transform::translate(-260, 0) => Transform::translate(980, 0), Easing::EaseOut
        ));
        // Pushes in on the chef: 1.5x, the chef's centre to the middle of the frame.
        let push = frame.animate(&fframes::timeline!(
            at 3.0 => 5.5, animate camera(1., 0., 0.) => camera(1.5, -675., -292.), Easing::EaseInOut
        ));
        let pill_in = frame
            .animate(&fframes::timeline!(at 2.2 => 2.5, animate 0.0_f32 => 1.0, Easing::EaseOut));
        let rise = (1. - pill_in) * 14.;
        let note_in = frame
            .animate(&fframes::timeline!(at 2.4 => 2.7, animate 0.0_f32 => 1.0, Easing::EaseOut));

        let font = FontQuery {
            family: "DM Sans",
            size: 26,
            weight: 500,
            ..Default::default()
        };
        let pill_width = frame
            .text_width(ctx, font, "pstack")
            .map_or(110., |width| width as f32 + 40.);
        let pill = fframes::svgr!(
            <g opacity={pill_in}>
                <rect x="0" y="0" width={pill_width} height="44" rx="22" fill="#4f46e5" />
                <text x="20" y="31" font-family="DM Sans" font-size="26" font-weight="500" fill="#fff">"pstack"</text>
            </g>
        );
        // Placed by hand over the clock: `about` tells the checks what it labels, nothing moves it.
        let note = fframes::svgr!(
            <g opacity={note_in}>
                <rect x="1170" y="250" width="300" height="104" rx="16" fill="#fefce8" stroke="#ca8a04" stroke-width="3" />
                <text x="1192" y="294" font-family="DM Sans" font-size="26" fill="#1c1917">"hand-placed note"</text>
                <text x="1192" y="330" font-family="DM Sans" font-size="20" fill="#57534e">"covers the clock"</text>
            </g>
        );

        fframes::svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080"
                 width={ctx.current_video_size.width} height={ctx.current_video_size.height}>
                <g transform={push}>
                    <rect id="wall" x="-400" y="-300" width="2720" height="1060" fill="#1e293b" />
                    <rect id="floor" x="-400" y="760" width="2720" height="620" fill="#334155" />
                    <g id="clock">
                        <circle cx="1240" cy="300" r="46" fill="#f8fafc" stroke="#94a3b8" stroke-width="6" />
                        <path d="M1240 300 L1240 268 M1240 300 L1262 312" stroke="#0f172a" stroke-width="5" stroke-linecap="round" />
                    </g>
                    <g id="chef" transform={walk}>
                        <rect x="0" y="560" width="140" height="200" rx="30" fill="#f1f5f9" />
                        <circle cx="70" cy="510" r="44" fill="#e8b48a" />
                        <rect x="34" y="430" width="72" height="56" rx="14" fill="#ffffff" />
                    </g>
                    {label("note", note).about("chef").within(260.)}
                </g>
                // In screen space: the same size at every zoom, 24 units above the chef's hat.
                {label("pstack", pill).pin_to("chef", Edge::Top, 24.).offset(0., rise)}
            </svg>
        )
    }
}
