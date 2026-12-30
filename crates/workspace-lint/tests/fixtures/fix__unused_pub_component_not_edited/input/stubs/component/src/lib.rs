//! Offline stand-in for the shape of Dioxus' `#[component]` expansion.
use proc_macro::{Delimiter, Group, Ident, TokenStream, TokenTree};

/// The `#[component]` shape: re-emits the annotated `pub fn Name` as a
/// macro-spanned fn, plus items it invents out of the user's own tokens — a
/// `NameProps` struct (the fn's `pub`, a name spanned at `Name`) and its
/// `builder()` (the fn's `pub`). The macro-made braces around the body are what
/// makes rustc attribute the whole fn to the expansion.
#[proc_macro_attribute]
pub fn component(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut attrs = Vec::new();
    let mut vis = Vec::new();
    let mut tokens = item.into_iter().peekable();
    while matches!(tokens.peek(), Some(TokenTree::Punct(p)) if p.as_char() == '#') {
        attrs.extend(tokens.by_ref().take(2));
    }
    for tt in tokens.by_ref() {
        if tt.to_string() == "fn" {
            break;
        }
        vis.push(tt);
    }
    let name = tokens.next().expect("fn name");
    let props = Ident::new(&format!("{name}Props"), name.span());

    let mut rest: Vec<TokenTree> = tokens.collect();
    let body = rest.pop().expect("fn body");

    let vis = TokenStream::from_iter(vis);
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
        group([vis.clone(), code("fn builder() {}")].into_iter().collect()),
        code("#[allow(non_snake_case)]"),
        attrs.into_iter().collect(),
        vis,
        code("fn"),
        name.into(),
        rest.into_iter().collect(),
        group(body.into()),
    ]
    .into_iter()
    .collect()
}
