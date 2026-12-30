//! One entry point per proc-macro flavor; each must carry the `proc_macro`
//! export attr in the emitted fragment. Bodies are the identity transform —
//! the probe asserts attrs, not expansion behavior.

use proc_macro::{Delimiter, Group, Ident, TokenStream, TokenTree};

#[proc_macro_derive(ProbeDerive)]
pub fn probe_derive(_item: TokenStream) -> TokenStream {
    TokenStream::new()
}

/// The custom-derive shape (`EnumStringify`): an inherent impl of the
/// annotated type — `ImplOrigin::Derived`, deleted with the type (probe.rs
/// check 26).
#[proc_macro_derive(ProbeInherent)]
pub fn probe_inherent(item: TokenStream) -> TokenStream {
    format!("impl {} {{ pub fn derived_probe() -> u32 {{ 0 }} }}", adt_name(item))
        .parse()
        .unwrap()
}

/// A derive emitting an impl of ANOTHER type: deleting that type leaves the
/// derive regenerating an impl of a missing type, so it stays `Written`.
#[proc_macro_derive(ProbeElsewhere)]
pub fn probe_elsewhere(_item: TokenStream) -> TokenStream {
    "impl crate::own_impl::OwnVictim {}".parse().unwrap()
}

/// `ProbeInherent`'s impl with every token spanned at the input's type name
/// (the `quote_spanned!(input.ident.span()=> …)` shape): the impl's own
/// span has no expansion context, so only the defining expansion says it
/// came from a derive.
#[proc_macro_derive(ProbeSpanned)]
pub fn probe_spanned(item: TokenStream) -> TokenStream {
    let (name, span) = adt_ident(item);
    let out: TokenStream = format!("impl {name} {{}}").parse().unwrap();
    respan(out, span)
}

/// Emits its impl through a helper `macro_rules!` (the `impl_x!(T)`-inside-
/// a-derive shape): the impl's defining expansion is the helper's, a child
/// of the derive's.
#[proc_macro_derive(ProbeViaMacro)]
pub fn probe_via_macro(item: TokenStream) -> TokenStream {
    let name = adt_name(item);
    format!(
        "macro_rules! __probe_impl {{ ($t:ident) => {{ impl $t {{}} }} }} __probe_impl!({name});"
    )
    .parse()
    .unwrap()
}

/// Like `ProbeElsewhere`, for the macro-wrapped host (`wrap!` in
/// own_impl.rs): the impl is for `OwnWrapVictim`, written right after it.
#[proc_macro_derive(ProbeNext)]
pub fn probe_next(_item: TokenStream) -> TokenStream {
    "impl crate::own_impl::OwnWrapVictim {}".parse().unwrap()
}

fn respan(ts: TokenStream, span: proc_macro::Span) -> TokenStream {
    ts.into_iter()
        .map(|mut tt| {
            if let proc_macro::TokenTree::Group(g) = &tt {
                let mut inner = proc_macro::Group::new(g.delimiter(), respan(g.stream(), span));
                inner.set_span(span);
                tt = proc_macro::TokenTree::Group(inner);
            }
            tt.set_span(span);
            tt
        })
        .collect()
}

/// The identifier after `struct` / `enum` / `union` (no `syn` dep).
fn adt_name(item: TokenStream) -> String {
    adt_ident(item).0
}

fn adt_ident(item: TokenStream) -> (String, proc_macro::Span) {
    let mut after_kw = false;
    for tt in item {
        if let proc_macro::TokenTree::Ident(id) = tt {
            let s = id.to_string();
            if after_kw {
                return (s, id.span());
            }
            after_kw = matches!(s.as_str(), "struct" | "enum" | "union");
        }
    }
    panic!("derive input has no ADT name")
}

#[proc_macro]
pub fn probe_bang(item: TokenStream) -> TokenStream {
    item
}

#[proc_macro_attribute]
pub fn probe_attr(_attr: TokenStream, item: TokenStream) -> TokenStream {
    item
}

/// The `#[component]` shape: re-emits the annotated `pub fn Name` as a
/// macro-spanned fn, plus items it invents out of the user's own tokens — a
/// `NameProps` struct (the fn's `pub`, a name spanned at `Name`) and its
/// `builder()` (the fn's `pub`). The macro-made braces around the body are what
/// makes rustc attribute the whole fn to the expansion.
#[proc_macro_attribute]
pub fn probe_component(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut attrs = Vec::new();
    let mut head = Vec::new();
    let mut tokens = item.into_iter().peekable();
    while matches!(tokens.peek(), Some(TokenTree::Punct(p)) if p.as_char() == '#') {
        attrs.extend(tokens.by_ref().take(2));
    }
    for tt in tokens.by_ref() {
        if tt.to_string() == "fn" {
            break;
        }
        head.push(tt);
    }
    let name = tokens.next().expect("fn name");
    let props = Ident::new(&format!("{name}Props"), name.span());

    let mut rest: Vec<TokenTree> = tokens.collect();
    let body = rest.pop().expect("fn body");

    let vis: TokenStream = head.iter().take_while(|t| t.to_string() != "async").cloned().collect();
    let code = |s: &str| s.parse::<TokenStream>().unwrap();
    let group = |ts| TokenStream::from(TokenTree::Group(Group::new(Delimiter::Brace, ts)));
    let props = TokenStream::from(TokenTree::Ident(props));
    [
        vis.clone(),
        code("struct"),
        props.clone(),
        code(";"),
        code("impl"),
        props,
        group([vis, code("fn builder() {}")].into_iter().collect()),
        code("#[allow(non_snake_case)]"),
        attrs.into_iter().collect(),
        head.into_iter().collect(),
        code("fn"),
        name.into(),
        rest.into_iter().collect(),
        group(body.into()),
    ]
    .into_iter()
    .collect()
}

/// Re-emits the fn around macro-made body braces (the `#[cached]` shape), so
/// rustc attributes it to this expansion.
#[proc_macro_attribute]
pub fn probe_rewrap(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut tokens: Vec<TokenTree> = item.into_iter().collect();
    let body = tokens.pop().expect("fn body");
    tokens.push(TokenTree::Group(Group::new(Delimiter::Brace, body.into())));
    tokens.into_iter().collect()
}

/// `#vis fn #field(&self)` per named field — the getter-derive shape: both
/// the `pub` and the name are the user's tokens, the declaration is not.
#[proc_macro_derive(ProbeGetter)]
pub fn probe_getter(item: TokenStream) -> TokenStream {
    let mut tokens = item.into_iter().skip_while(|t| t.to_string() != "struct").skip(1);
    let name = tokens.next().expect("struct name");
    let Some(TokenTree::Group(fields)) = tokens.next() else {
        panic!("named fields expected")
    };
    let mut fields = fields.stream().into_iter();
    let (vis, field) = (fields.next().unwrap(), fields.next().unwrap());
    let code = |s: &str| s.parse::<TokenStream>().unwrap();
    let getter = [vis.into(), code("fn"), field.into(), code("(&self) {}")]
        .into_iter()
        .collect();
    [
        code("impl"),
        name.into(),
        TokenStream::from(TokenTree::Group(Group::new(Delimiter::Brace, getter))),
    ]
    .into_iter()
    .collect()
}

/// Copies the type into a module under its own `pub` and name: the copy reads
/// exactly like the user's declaration, but a derive never re-emits its input.
#[proc_macro_derive(ProbeMirror)]
pub fn probe_mirror(item: TokenStream) -> TokenStream {
    let code = |s: &str| s.parse::<TokenStream>().unwrap();
    let copy = item.into_iter().chain(code("")).collect();
    let body = TokenTree::Group(Group::new(Delimiter::Brace, copy));
    code("pub mod mirror").into_iter().chain([body]).collect()
}

/// A plain helper next to the entries — must NOT get the `proc_macro` attr
/// (the root is per-item, not per-crate). Private: a proc-macro crate cannot
/// export anything but its entry points.
#[allow(dead_code)]
fn plain_helper() {}
