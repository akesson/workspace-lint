//! Per-candidate unused-pub classification across the config matrix — the
//! query surface the ported `unused-pub` lint consumes.
//!
//! Where [`super::union::UnionVerdict`] reduces the matrix to lead/retired
//! *identities*, the lint needs the full per-candidate picture: the
//! cross-vs-intra usage split (drives the "tighten to `pub(crate)`" vs
//! "consider removing" message), the structural must-stay-`pub` guards
//! (re-export target, named in a public signature), the pub-module-hop
//! external reachability (the publish-gated exemption), and the spans the
//! diagnostic and its `--fix` suggestion anchor to. All of it is derived from
//! the fact union — no config knowledge lives here; kind/allowlist/path
//! filters and publish policy belong to the lint layer.

use std::collections::{BTreeMap, BTreeSet};

use wl_ir::Span;

use super::assembly::{Assembly, CANDIDATE_KINDS, Category, Reach};
use super::clippy_guard::NarrowUnmask;
use super::covering_configs;
use super::expansions::Origin;
use super::removal::{DegreeView, RemovalSet};

/// How a candidate is used, unioned across every extracted config. Mirrors the
/// syn lint's `Usage` vocabulary, plus the dispatch/export class the rustc
/// engine can see and syn couldn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PubUsage {
    /// A real (non-import) **production** use-site in another crate under some
    /// config — sibling bins compile as their own crates, so "keep it `pub`"
    /// cases land here exactly like the syn sibling-target rule. Also the
    /// mixed shape: production use-sites in the owning crate *plus* cross-crate
    /// test reach — not dead, and tightening would break the referencing test
    /// (`pub(crate)` cannot reach an integration-test crate). Leave alone.
    CrossCrate,
    /// Reached only through dispatch, linker export or the test harness
    /// (external/internal trait dispatch, `#[no_mangle]`-style export roots,
    /// `#[test]` fns). No direct edge to judge,
    /// but provably not dead — leave alone. (This class retires the
    /// `ffi_no_mangle_export` false positive syn couldn't avoid. Dispatch
    /// edges carry no unit provenance, so a dispatched-only-from-tests item
    /// conservatively stays here.)
    DispatchReached,
    /// Production use-sites exist but every one is in the owning crate — the
    /// "tighten to `pub(crate)`" advice is valid in every config that saw it
    /// (intra-crate *test* reach survives a narrow, so it doesn't block).
    IntraCrate,
    /// Real use-sites exist, but **every one is test code** — a `+test` cfg
    /// variant, an integration test, or a bench, in any crate. The item ships
    /// in the production build with nothing production reaching it: dead code
    /// the tests embalm. The dead-family verdict.
    TestOnly,
    /// No reaching edge under any config — the "appears unused" verdict.
    Unused,
}

/// One kind of test code that references a def — the unused-pub "only used
/// by test code" finding's *which tests* answer, which decides the fix: only
/// the defining crate's own unit tests compile it with `cfg(test)` on, so a
/// `#[cfg(test)]` gate keeps exactly [`TestUser::OwnUnitTests`] working and
/// breaks every other kind. Recorded by the same edge fold that produces the
/// [`PubUsage::TestOnly`] verdict (own-impl edges skipped, trait-member reach
/// folded onto the trait, the cascade's removals honored), plus import edges:
/// a test's `use` of a gated item breaks as surely as a call.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum TestUser {
    /// The defining crate's own `+test` unit (`#[cfg(test)]` code, `#[test]`
    /// fns in the same crate).
    OwnUnitTests,
    /// Another lib crate's unit tests — it compiles the defining one as a
    /// plain dependency, `cfg(test)` off.
    UnitTests { krate: String },
    /// A binary's unit tests (`krate` is the bin's crate name, which may
    /// equal the defining lib's: same package, still a separate crate).
    BinUnitTests { krate: String },
    /// An integration-test or bench target (`krate` is the target's crate
    /// name, i.e. its file stem) — a separate crate even in the same package,
    /// so the library it links is compiled without `cfg(test)` too.
    TestTarget { krate: String },
}

/// One pub candidate with everything the lint needs to filter, classify, and
/// anchor a diagnostic. Spans come from the first config (matrix order) that
/// defines the item, so the primary config wins when it can see the def.
#[derive(Debug)]
pub struct PubCandidate {
    /// Cross-config identity: the definition path `crate::module::…::name`.
    pub id: String,
    /// Owning crate (code form) — the leading `id` segment.
    pub krate: String,
    /// The item's own name — the trailing `id` segment.
    pub name: String,
    /// rustc `DefKind` in the shared vocabulary (`fn`/`struct`/…).
    pub kind: String,
    pub category: Category,
    pub usage: PubUsage,
    /// Whole-definition span (on-disk byte offsets; see [`wl_ir::Span`]) — the
    /// diagnostic-anchor line (the signature). For a
    /// [`through_macro`](Self::through_macro) item, the `pub` the user wrote,
    /// not the macro invocation its def span projects to.
    pub span: Option<Span>,
    /// Whole-**item** span (attrs/doc through body) — the `--fix` *delete*
    /// write surface (see [`wl_ir::ItemFact::full_span`]). `None` for a
    /// [`through_macro`](Self::through_macro) item, in whichever config.
    pub full_span: Option<Span>,
    /// Visibility-token span — the `--fix` *tighten* write surface.
    pub vis_span: Option<Span>,
    /// The user declared the item, but what compiles is a macro's re-emission
    /// of it (`#[component] pub fn Card`). The verdict is as good as any
    /// other; no edit is — the macro may put the same `pub` on items it
    /// generates, and the item's extent is unknown — so fixes are shown,
    /// never applied.
    pub through_macro: bool,
    /// Named in a `pub` item's signature under some config: tightening would
    /// not compile (E0446 / `private_interfaces`) — must stay `pub`.
    pub signature_exposed: bool,
    /// `pub`-module-hop reachable from outside the crate under some config —
    /// the substrate for the publish-gated external-API exemption.
    pub externally_reachable: bool,
    /// Target of a `use`/`pub use` under some config: tightening or deleting
    /// can break the re-export (E0364/E0365) — must stay `pub`.
    pub reexport_target: bool,
    /// `IntraCrate` reached ONLY outside the crate's home config (code gated
    /// behind a cfg the home build never compiles — `--target`-only or
    /// feature-gated callers): `pub(crate)` still compiles, but the item is
    /// dead code on the plain build — `-D warnings` gates reject the narrowed
    /// tree, so the fix must not be machine-applied. (The test/bench-gated
    /// flavor of this used to land here too; it is now the [`PubUsage::TestOnly`]
    /// verdict, judged by unit provenance rather than home-config inference.)
    pub intra_off_home: bool,
    /// A trait with a member — or a type with an inherent assoc fn — no
    /// primary-config edge reaches: narrowing un-exempts the members from
    /// rustc `dead_code`, which then flags the never-called ones — same
    /// `-D warnings` consequence, same gating.
    pub dead_members: bool,
    /// A type with a field no primary-config READ edge reaches: narrowing
    /// un-exempts its fields from rustc `dead_code`, which flags write-only
    /// fields — same `-D warnings` consequence, same gating.
    pub dead_fields: bool,
    /// Narrowing would activate a clippy lint the item's exported status
    /// currently suppresses (`avoid-breaking-exported-api`) — same
    /// `-D warnings` consequence, same gating. See [`NarrowUnmask`].
    pub narrow_unmask: Option<NarrowUnmask>,
    /// Re-exported through a glob/module re-export (`pub use m::*`):
    /// narrowing every item behind it would leave the glob re-exporting
    /// nothing (`unused_imports`), so a narrowing is shown, never
    /// machine-applied. (Deletion is judged on the whole removal set
    /// instead: [`SemanticModel::glob_emptied`](super::SemanticModel::glob_emptied).)
    pub glob_reexported: bool,
    /// The test code reaching the item, sorted — filled only for a
    /// [`PubUsage::TestOnly`] verdict (it decides that finding's advice),
    /// empty otherwise.
    pub test_users: Vec<TestUser>,
}

/// The per-config fold of one identity: OR-accumulated over every
/// `DefPathHash` key sharing the definition path (a `--tests` compile emits
/// both the plain and `+test` cfg variants of a crate).
#[derive(Default)]
struct Fold {
    cross: bool,
    intra: bool,
    /// `cross` restricted to production referring units (not `+test` /
    /// integration-test / bench). `cross && !prod_cross` means every
    /// cross-crate use-site is test code.
    prod_cross: bool,
    /// `intra` restricted to production referring units.
    prod_intra: bool,
    /// Intra reach seen in the crate's HOME config — its absence while
    /// `intra` holds means every use-site is gated behind a cfg the home
    /// build never compiles (the `-D warnings` narrow gate).
    intra_home: bool,
    dispatch: bool,
    signature_exposed: bool,
    externally_reachable: bool,
    reexport_target: bool,
    /// See [`PubCandidate::dead_members`] — home-config judgement.
    dead_members: bool,
    /// See [`PubCandidate::dead_fields`] — home-config judgement.
    dead_fields: bool,
    /// See [`PubCandidate::glob_reexported`].
    glob_reexported: bool,
    /// See [`PubCandidate::test_users`].
    test_users: BTreeSet<TestUser>,
    /// The written `pub` of a [`PubCandidate::through_macro`] def. Any config
    /// seeing one is enough: a `#[cfg_attr(test, component)]` item is plain
    /// source to the others, yet an edit reaches the macro's output too.
    through_macro: Option<Span>,
    /// The `--test` harness generated a descriptor const at this path. A fn
    /// can only share its path with a const that way, so it is a test: an
    /// entry point nothing names.
    test_descriptor: bool,
}

impl Fold {
    /// Union `other`'s facts into this one: the two describe one declaration.
    fn absorb(&mut self, other: Fold) {
        self.cross |= other.cross;
        self.intra |= other.intra;
        self.prod_cross |= other.prod_cross;
        self.prod_intra |= other.prod_intra;
        self.intra_home |= other.intra_home;
        self.dispatch |= other.dispatch;
        self.signature_exposed |= other.signature_exposed;
        self.externally_reachable |= other.externally_reachable;
        self.reexport_target |= other.reexport_target;
        self.dead_members |= other.dead_members;
        self.dead_fields |= other.dead_fields;
        self.glob_reexported |= other.glob_reexported;
        self.test_users.extend(other.test_users);
        self.through_macro = self.through_macro.take().or(other.through_macro);
        self.test_descriptor |= other.test_descriptor;
    }
}

/// The def an identity is reported as: the first config's that declares it.
type Display<'a> = BTreeMap<String, (&'a Assembly, String)>;

/// A macro can emit one declaration at several paths (`#[automock]` copies
/// `Foo::bar` to `MockFoo::bar`, a sync/async pair shares one `pub fn get`).
/// The user wrote, and can only change, the one: judge the paths sharing its
/// `pub` token together, reported as the one the user most likely wrote.
fn unite_copies(folds: &mut BTreeMap<String, Fold>, display: &mut Display<'_>) {
    // Per crate: the lib's and the bin's compile of one shared module file
    // are two items, each judged in its own crate.
    let krate = |id: &str| display.get(id).map(|(a, key)| a.defs[key].krate.clone());
    let mut declarations: BTreeMap<(String, String, u32), Vec<String>> = folds
        .iter()
        .filter_map(|(id, f)| {
            let pub_token = f.through_macro.as_ref()?;
            Some((krate(id)?, pub_token.file.clone(), pub_token.lo))
        })
        .map(|declaration| (declaration, Vec::new()))
        .collect();
    if declarations.is_empty() {
        return;
    }
    for (id, (assembly, key)) in display.iter() {
        let def = &assembly.defs[key];
        let Some(vis) = &def.vis_span else { continue };
        let declaration = (def.krate.clone(), vis.file.clone(), vis.lo);
        if let Some(ids) = declarations.get_mut(&declaration) {
            ids.push(id.clone());
        }
    }
    for ids in declarations.into_values().filter(|ids| ids.len() > 1) {
        // If all came through the macro, the shortest: a copy's name decorates
        // the written one (`Foo` → `MockFoo`).
        let rank = |id: &&String| {
            let (assembly, key) = &display[*id];
            (assembly.defs[key].through_macro, id.len())
        };
        let Some(reported) = ids.iter().min_by_key(rank).cloned() else {
            continue;
        };
        for id in ids.into_iter().filter(|id| *id != reported) {
            display.remove(&id);
            if let Some(copy) = folds.remove(&id) {
                folds.entry(reported.clone()).or_default().absorb(copy);
            }
        }
    }
}

pub(super) fn compute(configs: &[(String, Assembly)]) -> Vec<PubCandidate> {
    compute_impl(configs, None)
}

/// [`compute`] with a cascade removal set: each config's degrees are recomputed
/// as if `removed`'s defs had been deleted, so items a deleted item solely
/// reached surface as `Unused` in the *same* pass. Candidates whose own
/// identity is in `removed` are still returned (they read `Unused` once their
/// referrers vanish) — the caller dedups against what it has already scheduled.
pub(super) fn compute_excluding(
    configs: &[(String, Assembly)],
    removed: &RemovalSet,
) -> Vec<PubCandidate> {
    let overlays: Vec<_> = configs
        .iter()
        .map(|(_, a)| a.refold_excluding(removed))
        .collect();
    let views: Vec<DegreeView> = overlays.iter().map(|o| o.view()).collect();
    compute_impl(configs, Some(&views))
}

/// The shared fold. `overlay_views`, when present, supplies each config's
/// removal-recomputed degree source (index-aligned with `configs`); otherwise
/// the prebuilt indexes are used. Only the three removal-sensitive reads
/// (in/intra degree, signature exposure, and reach — which consults in-degree)
/// route through the view; `is_externally_reachable` / `is_import_target` are
/// invariant under item deletion and stay direct.
fn compute_impl(
    configs: &[(String, Assembly)],
    overlay_views: Option<&[DegreeView<'_>]>,
) -> Vec<PubCandidate> {
    // Each crate is judged by its **home** config: the first config whose
    // lib/bin units cover it. Under the plain build+test matrix that is the
    // primary for every lib; a crate only a `--target` config compiles gets
    // that config as home instead of escaping judgment entirely.
    let covering = covering_configs(configs);
    let prebuilt: Vec<DegreeView>;
    let views: &[DegreeView] = match overlay_views {
        Some(vs) => vs,
        None => {
            prebuilt = configs.iter().map(|(_, a)| a.degree_view()).collect();
            &prebuilt
        }
    };

    // Union fold across configs, keyed by the cross-config identity. Def
    // display fields (spans, kind, category) come from the first config that
    // defines the identity — matrix order, primary first.
    let mut folds: BTreeMap<String, Fold> = BTreeMap::new();
    let mut display = Display::new();

    for (ci, (_, assembly)) in configs.iter().enumerate() {
        let view = &views[ci];
        for (key, def) in &assembly.defs {
            let Some(&home) = covering.get(&def.krate) else {
                continue; // test/bench target crate — usage only, never judged
            };
            if !def.public
                || def.synthetic
                || !def.category.is_candidate()
                || !CANDIDATE_KINDS.contains(&def.kind.as_str())
            {
                continue;
            }
            let fold = folds.entry(def.path.clone()).or_default();
            let workspace_wide = view.in_degree.get(key).copied().unwrap_or(0);
            let intra_only = view.intra_degree.get(key).copied().unwrap_or(0);
            let test_wide = view.test_in_degree.get(key).copied().unwrap_or(0);
            let test_intra = view.test_intra_degree.get(key).copied().unwrap_or(0);
            fold.cross |= workspace_wide > intra_only;
            fold.intra |= intra_only > 0;
            // Production reach = total minus the test-unit subset, per axis.
            fold.prod_cross |= workspace_wide - intra_only > test_wide - test_intra;
            fold.prod_intra |= intra_only > test_intra;
            if ci == home {
                fold.intra_home |= intra_only > 0;
                if def.kind == "trait" {
                    fold.dead_members |= assembly.has_unreached_trait_member(key, view.in_degree);
                }
                if matches!(def.kind.as_str(), "struct" | "enum" | "union") {
                    fold.dead_fields |= assembly.has_unread_field(key, view.in_degree);
                    fold.dead_members |=
                        assembly.has_unreached_inherent_member(key, view.in_degree);
                }
            }
            fold.dispatch |= matches!(
                assembly.reach_with(key, def, view.in_degree),
                Reach::ExternalDispatch | Reach::InternalDispatch | Reach::ExportRoot
            );
            fold.signature_exposed |= view.signature_exposed.contains(key);
            fold.externally_reachable |= assembly.is_externally_reachable(key, def);
            fold.reexport_target |= assembly.is_import_target(key);
            fold.glob_reexported |= assembly.is_glob_reexported(key);
            if let Some(users) = view.test_users.get(key) {
                fold.test_users.extend(users.iter().cloned());
            }
            // An item a macro invented (a derive's `builder()`, `#[cached]`'s
            // `fib_no_cache`) is not the user's to act on, so it is never a candidate itself. What it
            // shares a path with may be (a route macro's `struct list` next to
            // the user's `fn list`), and a use of either is a use of the name.
            if def.pub_from_macro() || assembly.expansions.invented(key) {
                fold.test_descriptor |= def.kind == "const";
                continue;
            }
            if def.through_macro && fold.through_macro.is_none() {
                fold.through_macro = def.vis_span.clone();
            }
            display
                .entry(def.path.clone())
                .or_insert_with(|| (assembly, key.clone()));
        }
    }

    // Foreign reach: a config that never extracted the defining crate at all
    // (harness flag off) credits the identity directly — merged after the main
    // fold so it only ever ORs into identities some config actually defines
    // (a foreign-only identity has no display def and no candidate anyway).
    //
    // Reach of an item a macro invented holds for the declarations it was
    // emitted with, as in the per-config fold; the configs that did extract
    // the crate know which.
    for view in views {
        for (id, fr) in view.foreign_reach {
            let declared = configs.iter().flat_map(|(_, a)| {
                let key = a.key_for_identity(id);
                key.into_iter()
                    .flat_map(|k| a.expansions.credited(k, Origin::default(), &a.defs))
            });
            let ids = std::iter::once(id.as_str()).chain(declared.map(|(path, _)| path));
            for id in ids {
                let Some(fold) = folds.get_mut(id) else {
                    continue;
                };
                fold.cross |= fr.cross;
                fold.intra |= fr.intra;
                fold.prod_cross |= fr.prod_cross;
                fold.prod_intra |= fr.prod_intra;
                fold.signature_exposed |= fr.signature_exposed;
                fold.test_users.extend(fr.test_users.iter().cloned());
            }
        }
    }

    unite_copies(&mut folds, &mut display);

    folds
        .into_iter()
        .filter_map(|(id, fold)| {
            let (assembly, key) = display.get(&id)?;
            let def = &assembly.defs[key];
            let usage = if fold.prod_cross || (fold.cross && fold.prod_intra) {
                // Production cross-crate reach; or production intra reach plus
                // cross-crate TEST reach (tightening would break the
                // referencing test — `pub(crate)` cannot reach it).
                PubUsage::CrossCrate
            } else if fold.dispatch || (fold.test_descriptor && def.kind == "fn") {
                PubUsage::DispatchReached
            } else if fold.prod_intra {
                PubUsage::IntraCrate
            } else if fold.cross || fold.intra {
                // Reached, but every use-site is a test unit's.
                PubUsage::TestOnly
            } else {
                PubUsage::Unused
            };
            let through_macro = fold.through_macro.is_some();
            Some(PubCandidate {
                krate: def.krate.clone(),
                name: id.rsplit("::").next().unwrap_or(&id).to_string(),
                kind: def.kind.clone(),
                category: def.category,
                usage,
                narrow_unmask: assembly.narrow_unmask(key, def),
                span: fold.through_macro.clone().or_else(|| def.span.clone()),
                through_macro,
                full_span: def.full_span.clone().filter(|_| !through_macro),
                vis_span: fold.through_macro.or_else(|| def.vis_span.clone()),
                signature_exposed: fold.signature_exposed,
                externally_reachable: fold.externally_reachable,
                reexport_target: fold.reexport_target,
                intra_off_home: fold.intra && !fold.intra_home && !fold.cross,
                dead_members: fold.dead_members,
                dead_fields: fold.dead_fields,
                glob_reexported: fold.glob_reexported,
                test_users: if usage == PubUsage::TestOnly {
                    fold.test_users.into_iter().collect()
                } else {
                    Vec::new()
                },
                id,
            })
        })
        .collect()
}
