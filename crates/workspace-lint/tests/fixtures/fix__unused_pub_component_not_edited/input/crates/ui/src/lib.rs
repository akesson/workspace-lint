use component::component;

const MIN_TIER: u32 = 1;

/// Unused.
#[component]
pub fn Slack() {
    let _ = MIN_TIER;
}

/// Used only inside this crate.
#[component]
pub fn Row() {}

/// Used by `app`.
#[component]
pub fn Page() {
    Row();
}

/// Dead and hand-written: deleted.
pub fn dead() {}
