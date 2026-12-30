//! Which defs one macro invocation emitted around a declaration of the
//! user's (schema 17, [`wl_ir::ItemFact::through_macro`]).
//!
//! `#[server(GetUser)] pub async fn get_user()` emits the fn the user
//! declared plus items it invents: a `GetUser` struct callers name instead of
//! the fn, impls, helpers. So a use of `GetUser` is a use of `get_user`, and
//! what pins the one `pub` pins the other (the macro reuses the token).
//!
//! This only ever *adds* reach. References out of the macro's output count as
//! uses of what they name, like any other: telling the macro's own plumbing
//! from a body of the user's it moved into a helper is not possible, and
//! dropping the wrong one reports a live item as unused.

use std::collections::BTreeMap;

use super::assembly::{DefMap, FastMap};
use super::def_info::DefInfo;

#[derive(Default)]
pub(super) struct Expansions {
    /// Def key → its invocation, for every def of a tracked invocation.
    members: FastMap<String, Member>,
    /// Invocation → the keys of what the user declared there, one per path.
    declared: Vec<BTreeMap<String, String>>,
}

#[derive(Clone, Copy)]
struct Member {
    invocation: usize,
    invented: bool,
}

/// A source position in one crate's compile of the file (two crates can
/// compile the same one).
type Site<'a> = (&'a str, &'a str, u32, u32);

fn site<'a>(def: &'a DefInfo, span: &'a wl_ir::Span) -> Site<'a> {
    (&def.krate, &span.file, span.lo, span.hi)
}

impl Expansions {
    /// Track every invocation that emitted a declared item. Most have none
    /// (derives, `println!`), which keeps the index small.
    pub(super) fn index(defs: &DefMap) -> Self {
        let mut declared: Vec<BTreeMap<String, String>> = Vec::new();
        let mut by_site: FastMap<Site<'_>, usize> = FastMap::default();
        let mut by_token: FastMap<Site<'_>, (usize, &str)> = FastMap::default();
        for (key, def) in defs
            .iter()
            .filter(|(_, d)| d.through_macro && d.kind != "mod")
        {
            let (Some(span), Some(token)) = (&def.span, &def.vis_span) else {
                continue;
            };
            let invocation = *by_site.entry(site(def, span)).or_insert_with(|| {
                declared.push(BTreeMap::new());
                declared.len() - 1
            });
            declared[invocation]
                .entry(def.path.clone())
                .or_insert_with(|| key.clone());
            by_token.insert(site(def, token), (invocation, def.name()));
        }
        if declared.is_empty() {
            return Self::default();
        }
        let member = |def: &DefInfo| {
            let emitted = def.span.as_ref().filter(|s| s.from_expansion);
            if let Some(&invocation) = emitted.and_then(|s| by_site.get(&site(def, s))) {
                let invented = !def.through_macro;
                return Some(Member {
                    invocation,
                    invented,
                });
            }
            // A helper built from the user's `pub` AND body (`#[cached]`'s
            // `fib_no_cache`) has a source span. The token still tells: it
            // declares one name, and this is another.
            let token = def.vis_span.as_ref()?;
            let &(invocation, name) = by_token.get(&site(def, token))?;
            (name != def.name()).then_some(Member {
                invocation,
                invented: true,
            })
        };
        let members = defs
            .iter()
            .filter_map(|(key, def)| Some((key.clone(), member(def)?)))
            .collect();
        Self { members, declared }
    }

    /// Did a macro invent this def next to something the user declared?
    pub(super) fn invented(&self, key: &str) -> bool {
        self.members.get(key).is_some_and(|m| m.invented)
    }

    /// The declared items (path, key) a reference to `target` is also a use
    /// of, when a macro invented `target` next to them: the item `target` is a
    /// member of (`Flags::empty`), else all of them — bar `target`'s own
    /// members (naming `MockFoo` is no use of `MockFoo::bar`). Not when
    /// `origin` is that macro's own output (props struct → its builder), and
    /// never the item `origin` is part of (the component fn naming its props).
    pub(super) fn credited<'a>(
        &'a self,
        target: &str,
        origin: Origin<'a>,
        defs: &'a DefMap,
    ) -> impl Iterator<Item = (&'a str, &'a str)> {
        let from = origin.def.and_then(|o| self.members.get(o));
        let target = self.members.get_key_value(target).filter(|(_, t)| {
            t.invented && !from.is_some_and(|f| f.invented && f.invocation == t.invocation)
        });
        target.into_iter().flat_map(move |(key, member)| {
            let declared = &self.declared[member.invocation];
            let target = &defs[key];
            // By key: an impl in a `const _` block (`bitflags!`) renders its
            // items as `<impl ui::Flags>::empty`.
            let self_type = target.self_type.as_ref().and_then(|k| defs.get(k));
            let place = self_type.unwrap_or(target).path.as_str();
            let target = target.path.as_str();
            let owned = declared.keys().any(|path| is_within(place, path));
            declared
                .iter()
                .filter(move |(path, _)| !owned || is_within(place, path))
                .filter(move |(path, _)| !is_within(path, target))
                .filter(move |(path, _)| !origin.is_part_of(path, defs))
                .map(|(path, key)| (path.as_str(), key.as_str()))
        })
    }
}

/// Who makes a reference, as def keys: the enclosing def, and the self type
/// of the impl it is written in.
#[derive(Clone, Copy, Default)]
pub(super) struct Origin<'a> {
    pub(super) def: Option<&'a str>,
    pub(super) self_type: Option<&'a str>,
}

impl Origin<'_> {
    /// By path: a crate's plain and `+test` builds key one item differently.
    fn is_part_of(&self, item: &str, defs: &DefMap) -> bool {
        let mut defs = [self.def, self.self_type]
            .into_iter()
            .flatten()
            .filter_map(|key| defs.get(key));
        defs.any(|def| is_within(&def.path, item))
    }
}

/// Is `path` the item `item`, or nested in it?
fn is_within(path: &str, item: &str) -> bool {
    path.strip_prefix(item)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}
