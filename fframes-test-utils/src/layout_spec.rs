use fframes::layout::{Bounds, Layout};
use fframes::{Edge, label, svgr, usvgr};

use crate::dm_sans;

/// A pill pinned 12 units above the chef, a quarter along, inside a camera zoomed 2x.
#[test]
fn pinned_labels_are_placed_in_the_compile_time_build_only() {
    let tag = svgr!(
        <g>
            <rect x="0" y="0" width="90" height="30" rx="15" fill="#111" />
            <text x="12" y="21" font-family="DM Sans" font-size="18" fill="#fff">"pstack"</text>
        </g>
    );
    let frame = svgr!(
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="500" height="500">
            <g transform="translate(300 200) scale(2)">
                <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                {label("pstack", tag).pin_to("chef", Edge::Top, 12.).along(0.25)}
            </g>
        </svg>
    );
    let options = usvgr::Options {
        font_family: "DM Sans".to_owned(),
        ..Default::default()
    };
    let tree = frame
        .into_svg_tree(&options, &mut usvgr::Cache::default(), &dm_sans())
        .unwrap();
    let pill = Layout::from_tree(&tree).get("pstack").unwrap().bounds();

    // The chef is at 320, 240, 100x80 on screen; without the feature the pill stays at the
    // camera's origin.
    let expected = if cfg!(feature = "compile-time-svgtree") {
        Bounds::new(255., 168., 180., 60.)
    } else {
        Bounds::new(300., 200., 180., 60.)
    };
    for (a, e) in [
        (pill.x, expected.x),
        (pill.y, expected.y),
        (pill.width, expected.width),
        (pill.height, expected.height),
    ] {
        assert!((a - e).abs() < 0.01, "{pill:?}, expected {expected:?}");
    }
}
