// A `#[component] pub fn` compiles as the macro's re-emission of it, but the
// user declared it, so it is judged like any other `pub` item. What the macro
// invents (`SlackProps`, its `builder()`, the derive's `level()`) is not
// reported, even though it is built from the user's `pub` and names.
use component::{Getter, component};

/// Used nowhere: reported at its own line, not the attribute's.
#[component]
pub fn Slack() {}

/// Used only by `Page` below.
#[component]
pub fn Row() {}

/// Used by `app`.
#[component]
pub fn Page() {
    Row();
}

#[derive(Getter)]
pub struct Gauge {
    pub level: u32,
}
