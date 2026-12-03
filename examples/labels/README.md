# labels

A chef walks into a room and the camera pushes in. The "pstack" pill is pinned to the chef
with `label("pstack", pill).pin_to("chef", Edge::Top, 24.)`, so it sits above the chef's hat in
every frame, appears only once the chef is there, and keeps its size on screen while the
camera zooms. A hand-placed note (`.about("chef")`) covers the wall clock on purpose.

```bash
cargo run --release -p labels-example -- inspect --layout   # reports the note over "clock"
cargo run --release -p labels-example -- frame 2.8s --ids   # every id and label with its box
cargo run --release -p labels-example -- frame 2.8s --layout   # what was checked, passed and failed
```

The web editor draws labels where they were authored: `just run labels` shows the pill at the
top left corner.
