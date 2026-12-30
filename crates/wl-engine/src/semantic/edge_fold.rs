//! [`EdgeFold`]: the edge-derived indexes one pass of
//! [`Assembly::fold_edges`](super::Assembly::fold_edges) produces — the degree maps'
//! single write points, so the visibility, provenance and test-user splits
//! can never drift apart — and that pass itself.

use std::collections::{BTreeMap, BTreeSet};

use wl_ir::{ArchivedIrFragment, ArchivedRefEdge};

use super::assembly::Assembly;
use super::expansions::Origin;
use super::join::ForeignReach;
use super::pub_usage::TestUser;
use super::removal::{DegreeMaps, RemovalSet};

/// The edge-derived indexes produced by one pass of
/// [`Assembly::fold_edges`](super::Assembly::fold_edges) — the reverse index the reachability verdicts read.
#[derive(Default)]
pub(super) struct EdgeFold {
    pub(super) in_degree: BTreeMap<String, usize>,
    pub(super) intra_degree: BTreeMap<String, usize>,
    /// The subset of `in_degree` contributed by **test** units (a `+test` cfg
    /// variant, an integration test, or a bench — see
    /// [`Assembly::is_test_unit`](super::Assembly::is_test_unit)). `in_degree - test_in_degree` is the
    /// production reach unused-pub's test-only classification judges.
    pub(super) test_in_degree: BTreeMap<String, usize>,
    /// The subset of `intra_degree` contributed by test units.
    pub(super) test_intra_degree: BTreeMap<String, usize>,
    pub(super) referenced: BTreeSet<String>,
    pub(super) import_edges: usize,
    pub(super) signature_exposed: BTreeSet<String>,
    pub(super) import_targets: BTreeSet<String>,
    pub(super) reexporters: BTreeMap<String, Vec<String>>,
    /// Module keys some `pub use m::*` GLOB re-exports (a plain `pub use m;`
    /// re-exports the module's name, never empties, and isn't one).
    pub(super) glob_reexported_mods: BTreeSet<String>,
    pub(super) foreign_reach: BTreeMap<String, ForeignReach>,
    /// Key → the kinds of test code reaching it (use-sites AND imports) —
    /// see [`TestUser`].
    pub(super) test_users: BTreeMap<String, BTreeSet<TestUser>>,
}

impl EdgeFold {
    pub(super) fn record_test_user(&mut self, key: &str, user: Option<&TestUser>) {
        if let Some(user) = user {
            self.test_users
                .entry(key.to_string())
                .or_default()
                .insert(user.clone());
        }
    }

    /// Count one real use-site of `key` — the single write point of the four
    /// degree maps, so the visibility (cross/intra) and provenance
    /// (test/production) splits can never drift apart.
    pub(super) fn count_use(&mut self, key: String, cross: bool, test_unit: bool) {
        if test_unit {
            *self.test_in_degree.entry(key.clone()).or_insert(0) += 1;
            if !cross {
                *self.test_intra_degree.entry(key.clone()).or_insert(0) += 1;
            }
        }
        *self.in_degree.entry(key.clone()).or_insert(0) += 1;
        if !cross {
            *self.intra_degree.entry(key).or_insert(0) += 1;
        }
    }

    /// Move the removal-sensitive subset out of the fold — the one
    /// [`DegreeMaps`] construction site, shared by the build pass and
    /// [`Assembly::refold_excluding`](super::Assembly::refold_excluding).
    pub(super) fn take_degrees(&mut self) -> DegreeMaps {
        DegreeMaps {
            in_degree: std::mem::take(&mut self.in_degree),
            intra_degree: std::mem::take(&mut self.intra_degree),
            test_in_degree: std::mem::take(&mut self.test_in_degree),
            test_intra_degree: std::mem::take(&mut self.test_intra_degree),
            signature_exposed: std::mem::take(&mut self.signature_exposed),
            foreign_reach: std::mem::take(&mut self.foreign_reach),
            test_users: std::mem::take(&mut self.test_users),
        }
    }
}

impl Assembly {
    /// One pass over every fragment's forward edges, folded onto the def each
    /// [`resolve_key`](Self::resolve_key)s to — the reverse index the
    /// reachability verdicts read. An edge whose target no config extracted is
    /// ignored.
    ///
    /// `removed` (the unused-pub `--fix` cascade) drops the outgoing edges of
    /// any def it segment-covers, so a callee that def solely reached falls to
    /// zero in-degree; the build pass passes `None`. Two edge policies:
    /// `in_degree`/`intra_degree` count only real use-sites (`!import`) so a
    /// `pub use` can't mask a dead name; `referenced` counts every cross-crate
    /// edge (importing B's item is a use of B).
    pub(super) fn fold_edges(&self, removed: Option<&RemovalSet>) -> EdgeFold {
        let mut f = EdgeFold::default();
        for frag in self.archived_fragments() {
            let test_unit = Self::is_test_unit(frag);
            for e in frag.references.iter() {
                // A trait-scope fact is import-resolution evidence, not a
                // use-site: the method call it certifies has its own edge,
                // so counting it here would double the trait's in-degree.
                if e.trait_scope {
                    continue;
                }
                // The removed item's own use-sites disappear with it.
                if removed.is_some_and(|r| self.edge_removed(r, frag, e)) {
                    continue;
                }
                let own_impl = Self::is_own_impl_edge(frag, e);
                // Recorded with the reach (plus on imports, below) — so the
                // edges the verdict skips (own impl, removed, trait scope)
                // never name a test user either.
                let user = test_unit.then(|| self.test_user(frag, e)).flatten();
                let Some(key) = self.resolve_key(e) else {
                    // No landing def anywhere local — but if the GLOBAL index
                    // knows the target, this config never extracted its crate
                    // (harness flag off) and the reach is recorded at identity
                    // level. A genuine out-of-workspace target isn't in the
                    // index and stays ignored.
                    if !own_impl {
                        self.fold_foreign(e, test_unit, user.as_ref(), &mut f);
                    }
                    continue;
                };
                let def = &self.defs[key];
                // A macro-invented target stands for the declarations it was
                // emitted with (see `Expansions`): each fact below holds for
                // them too.
                let origin = self.edge_origin(frag, e, key);
                let credited = || self.expansions.credited(key, origin, &self.defs);
                // Signature exposure: the target is named in a PUB item's
                // signature (`from_key` is this fragment's own def — always a
                // local key; an unknown `from` can't be a pub API surface).
                // A trait member's visibility is inherited, so a bound like
                // `trait DateFn { type Date: ChronoExt; }` exposes ChronoExt
                // iff the OWNING TRAIT is pub (`private_bounds` otherwise).
                let from_public = self.defs.get(e.from_key.as_str()).is_some_and(|d| d.public)
                    || self
                        .trait_parent
                        .get(e.from_key.as_str())
                        .and_then(|tk| self.defs.get(tk))
                        .is_some_and(|t| t.public);
                // A reference from the target's OWN impl (header, `&self`,
                // `Self { .. }`) is part of the type, not a user of it: it
                // neither exposes the type (narrowing it still compiles) nor
                // counts as a use-site below.
                if e.in_signature && from_public && !own_impl {
                    f.signature_exposed.insert(key.to_string());
                    let also = credited().map(|(_, declared)| declared.to_owned());
                    f.signature_exposed.extend(also);
                }
                // Package-granularity dependency tracking keeps the crate-NAME
                // comparison: a bin's use of its own package's lib is not a
                // dependency edge.
                let from_crate = e.from.first().map(|s| s.as_str()).unwrap_or_default();
                if from_crate != def.krate {
                    f.referenced.insert(def.krate.clone());
                }
                if e.import {
                    f.import_edges += 1;
                    // Not a use-site, but a test's `use` of an item a
                    // `#[cfg(test)]` gate hides breaks that test: a user.
                    f.record_test_user(key, user.as_ref());
                    // Only a `pub use` (re-export) pins its target `pub`
                    // (E0364/E0365) or exposes it through the importing module.
                    if e.reexport {
                        // A `pub use` right beside the declaration is the
                        // macro's own (Dioxus' `pub use Row_completions::…`,
                        // spanned like the user's code): it pins nothing.
                        let module = wl_ir::join_paths(&e.from, "::");
                        let elsewhere = |path: &str| {
                            path.rsplit_once("::").map(|(parent, _)| parent) != Some(&*module)
                        };
                        let also = credited().filter(|(path, _)| elsewhere(path));
                        for pinned in std::iter::once(key).chain(also.map(|(_, d)| d)) {
                            f.import_targets.insert(pinned.to_string());
                            let by = f.reexporters.entry(pinned.to_string()).or_default();
                            by.push(module.clone());
                        }
                        if e.glob {
                            f.glob_reexported_mods.insert(key.to_string());
                        }
                    }
                    continue; // import: not a use-site for unused-pub
                }
                if own_impl {
                    continue; // own impl: part of the type, not a use-site
                }
                // The VISIBILITY split trusts the extractor's `CrateNum`
                // comparison, not the name: a sibling target of the same
                // package (bin `main.rs`, integration test) shares the crate
                // name but compiles as its OWN crate — `pub(crate)` cannot
                // reach it, so its edges must count as cross-crate.
                let cross = e.external;
                f.count_use(key.to_string(), cross, test_unit);
                f.record_test_user(key, user.as_ref());
                for (_, declared) in credited() {
                    f.count_use(declared.to_owned(), cross, test_unit);
                    f.record_test_user(declared, user.as_ref());
                }
                // A method-call edge lands on a trait *member* — the decl
                // (`parent_kind == "trait"`) or an impl's method (whose
                // `trait_item` names the decl) — never on the trait itself.
                // The owning trait must survive wherever its members are
                // used, so the member's reach folds onto the trait
                // declaration too.
                let member = def.trait_item.as_deref().unwrap_or(key);
                if let Some(trait_key) = self.trait_parent.get(member) {
                    f.count_use(trait_key.clone(), cross, test_unit);
                    f.record_test_user(trait_key, user.as_ref());
                    for (_, declared) in self.expansions.credited(trait_key, origin, &self.defs) {
                        f.count_use(declared.to_owned(), cross, test_unit);
                        f.record_test_user(declared, user.as_ref());
                    }
                }
            }
        }
        f
    }

    /// Who makes the reference `e` to `target`. An impl header has no def of
    /// its own: its self type stands in. If that is foreign (`impl Optional for
    /// ()`), a header written at the invocation that emitted `target` is that
    /// macro's, like `target` itself.
    fn edge_origin<'a>(
        &'a self,
        frag: &'a ArchivedIrFragment,
        e: &'a ArchivedRefEdge,
        target: &'a str,
    ) -> Origin<'a> {
        let from = e.from_key.as_str();
        let self_type = Self::origin_impl(frag, e).map(|i| i.self_key.as_str());
        let emitted_with_target = || {
            let (written, site) = (e.span.as_ref()?, self.defs[target].span.as_ref()?);
            let same = written.from_expansion
                && site.from_expansion
                && (written.lo.to_native(), written.hi.to_native()) == (site.lo, site.hi)
                && written.file.as_str() == site.file;
            same.then_some(target)
        };
        let known = e.import || self.defs.contains_key(from);
        Origin {
            def: known
                .then_some(from)
                .or(self_type)
                .or_else(emitted_with_target),
            self_type,
        }
    }

    /// Which [`TestUser`] a test unit's edge `e` is. `None` for an edge out of
    /// a compiler-synthesized def (the `--test` harness `main`): plumbing,
    /// not authored test code. The own/other split trusts the extractor's
    /// `CrateNum` comparison ([`RefEdge::external`]), like the verdict's.
    fn test_user(&self, frag: &ArchivedIrFragment, e: &ArchivedRefEdge) -> Option<TestUser> {
        if self
            .defs
            .get(e.from_key.as_str())
            .is_some_and(|d| d.synthetic)
        {
            return None;
        }
        let krate = frag.crate_name.as_str().to_owned();
        Some(if frag.target_kind == "test" {
            TestUser::TestTarget { krate }
        } else if !e.external {
            TestUser::OwnUnitTests
        } else if frag.target_kind == "bin" {
            TestUser::BinUnitTests { krate }
        } else {
            TestUser::UnitTests { krate }
        })
    }

    /// Credit an edge whose target the global index knows but this config has
    /// no def for (see [`ForeignReach`]). Mirrors the fold's own policies:
    /// signature exposure gated on a pub `from`, imports discounted from the
    /// use-site reach, cross/intra split by the extractor's `CrateNum`
    /// comparison ([`RefEdge::external`] — a same-package sibling target is a
    /// different crate despite the shared name), test/production split by the
    /// referring unit's provenance. Trait-member reach is not folded onto the
    /// parent trait here: an identity-only target has no `parent_kind`, and
    /// the config that extracted the trait credits it.
    fn fold_foreign(
        &self,
        e: &ArchivedRefEdge,
        test_unit: bool,
        user: Option<&TestUser>,
        f: &mut EdgeFold,
    ) {
        let Some(id) = self.ids.identity_of(e.to_key.as_str()) else {
            return;
        };
        let fr = f.foreign_reach.entry(id.to_string()).or_default();
        if let Some(user) = user {
            fr.test_users.insert(user.clone());
        }
        if e.in_signature && self.defs.get(e.from_key.as_str()).is_some_and(|d| d.public) {
            fr.signature_exposed = true;
        }
        if e.import {
            return; // import: not a use-site for unused-pub
        }
        if e.external {
            fr.cross = true;
            fr.prod_cross |= !test_unit;
        } else {
            fr.intra = true;
            fr.prod_intra |= !test_unit;
        }
    }
}
