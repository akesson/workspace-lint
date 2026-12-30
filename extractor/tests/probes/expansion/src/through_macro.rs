//! `ItemFact::through_macro` probes (probe.rs check 27): which macro-emitted
//! items the user *declared*, versus items the macro invented — including
//! ones it built entirely out of the user's own tokens.

/// Doc comment and attributes above the declaration.
#[procmacro::probe_component]
#[inline]
pub fn Widget() {}

#[procmacro::probe_component]
pub async fn AsyncWidget() {}

// Private: declared by the user all the same.
#[procmacro::probe_component]
fn PrivateWidget() {}

// The fn comes out of the inner macro, `StackedProps` out of the outer one.
#[procmacro::probe_component]
/// GET /stacked/{id}
#[doc(alias = "{")]
#[procmacro::probe_rewrap]
pub fn Stacked() {}

// An attribute on the module is not stacked on the items in it.
#[cfg_attr(all(), procmacro::probe_attr)]
pub mod inner {
    #[procmacro::probe_component]
    pub fn First() {}
    #[procmacro::probe_component]
    pub fn Second() {}
}

#[derive(procmacro::ProbeGetter)]
pub struct Gauge {
    pub level: u32,
}

// The user's `pub` and names, handed to a macro that also spends them on an
// invented item: `Both` is declared here, `extra` is not.
macro_rules! declare {
    ($vis:vis struct $name:ident, $extra:ident) => {
        $vis struct $name;
        $vis fn $extra() {}
    };
}
declare!(pub struct Both, extra);

// A private declaration right after the opening parenthesis.
macro_rules! rebuild {
    (fn $name:ident() $body:block) => {
        fn $name() $body
    };
}
rebuild!(fn first() {});

// The same, with a derive among the tokens: the derive's copy is invented,
// though the derive itself sits inside another macro's output.
macro_rules! wrap {
    ($(#[$attr:meta])* $vis:vis struct $name:ident;) => {
        $(#[$attr])* $vis struct $name {}
    };
}
wrap! {
    #[derive(procmacro::ProbeMirror)]
    pub struct Original;
}
