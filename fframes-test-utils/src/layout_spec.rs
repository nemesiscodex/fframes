use fframes::layout::{Bounds, Layout};
use fframes::{Edge, Svgr, label, svgr, usvgr};

use crate::dm_sans;

fn layout(frame: Svgr) -> Layout {
    let options = usvgr::Options {
        font_family: "DM Sans".to_owned(),
        ..Default::default()
    };
    let tree = frame
        .into_svg_tree(&options, &mut usvgr::Cache::default(), &dm_sans())
        .unwrap();
    Layout::from_tree(&tree)
}

fn camera_push(target: &str) -> Svgr<'_> {
    let tag = svgr!(
        <g>
            <rect x="0" y="0" width="90" height="30" rx="15" fill="#111" />
            <text x="12" y="21" font-family="DM Sans" font-size="18" fill="#fff">"pstack"</text>
        </g>
    );
    svgr!(
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="500" height="500">
            <g transform="translate(300 200) scale(2)">
                <rect id="chef" x="10" y="20" width="50" height="40" fill="#000" />
                {label("pstack", tag).pin_to(target, Edge::Top, 12.).along(0.25)}
            </g>
        </svg>
    )
}

#[test]
fn pinned_labels_land_on_the_same_box_in_both_builds() {
    let layout = layout(camera_push("chef"));
    let chef = layout.get("chef").unwrap().bounds;
    let pill = layout.get("pstack").unwrap().bounds;

    assert_eq!(chef, Bounds::new(320., 240., 100., 80.));
    // The pill is drawn inside the zoomed camera layer, at twice its size.
    assert!((pill.width - 180.).abs() < 0.01, "{pill:?}");
    assert!((pill.height - 60.).abs() < 0.01, "{pill:?}");
    assert!(
        (pill.bottom() - (chef.top() - 12.)).abs() < 0.01,
        "{pill:?}"
    );
    assert!(
        (pill.center().0 - (chef.left() + 0.25 * chef.width)).abs() < 0.01,
        "{pill:?}"
    );
}

#[test]
fn a_label_without_its_target_is_not_drawn_in_both_builds() {
    let layout = layout(camera_push("ghost"));
    assert!(layout.get("pstack").is_err());
    assert!(layout.get("chef").is_ok());
}
