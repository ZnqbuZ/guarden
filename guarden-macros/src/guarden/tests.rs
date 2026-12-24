use super::*;
use proc_macro2::{Span, TokenTree};
use quote::quote;

/// Whether `body` makes a sync guard, and whether its closure is a `move` closure.
fn parse(body: TokenStream) -> (bool, bool) {
    let input: Input =
        parse2(quote!(@guarden expr; #body)).expect("the macro must accept this body");
    (input.sync_token.is_some(), input.move_token.is_some())
}

/// The error for `input` in `guard!`.
fn error(input: TokenStream) -> String {
    proc(quote!(@guarden expr; #input))
        .expect_err("the macro must reject this input")
        .to_string()
}

#[test]
fn the_keywords_of_a_block_apply_to_the_guard() {
    assert_eq!(parse(quote!(sync { n })), (true, false));
    assert_eq!(parse(quote!(sync move { n })), (true, true));
    assert_eq!(parse(quote!(async { n })), (false, false));
    assert_eq!(parse(quote!(async move { n })), (false, true));

    // Whatever is in the block: rustc may know syntax that syn does not.
    assert_eq!(parse(quote!(sync move { ? })), (true, true));
    assert_eq!(parse(quote!(async move { ? })), (false, true));

    // But only if the block is the whole body.
    assert_eq!(parse(quote!(sync move { n }.f())), (false, false));
    assert_eq!(parse(quote!(async move { n }.f())), (false, false));
}

#[test]
fn options_can_only_be_set_once() {
    for input in [
        quote!(export(wrapped) export(wrapped) => [n] { n; }),
        quote!(spawner(drop) export(wrapped) spawner(drop) => [n] async move { n }),
    ] {
        assert_eq!(error(input), "this option is already set");
    }
}

#[test]
fn expressions_only_take_options_that_make_sense() {
    assert_eq!(
        error(quote!(export(all) => [n] { n; })),
        "only `export(wrapped)` is allowed in expression mode"
    );
    assert_eq!(
        error(quote!(export(wrapped) name => [n] { n; })),
        "expected `export(wrapped)` or `spawner(...)`: guards have no name in expression mode"
    );
}

#[test]
fn sync_blocks_reject_a_spawner() {
    assert_eq!(
        error(quote!(spawner(drop) => [n] sync { n + 1 })),
        "`sync` cannot be combined with `spawner(...)`: sync guards never spawn"
    );
}

/// Where the first closure in `tokens` starts.
fn closure(tokens: TokenStream) -> Option<Span> {
    tokens.into_iter().find_map(|tree| match tree {
        TokenTree::Group(group) => closure(group.stream()),
        TokenTree::Punct(punct) if punct.as_char() == '|' => Some(punct.span()),
        _ => None,
    })
}

#[test]
fn the_closure_starts_where_the_user_can_write_move() {
    for input in [
        "[n] { n; }",
        "[n] sync { n }",
        "[n] async { n }",
        "[n] drop(n)",
        "{ n; }",
        "sync { n }",
        "async { n }",
        "drop(n)",
        "export(wrapped) => [n] { n; }",
        "spawner(drop) => [n] async { n }",
    ] {
        let mut input = format!("@guarden expr; {input}");
        let output = proc(input.parse().unwrap()).unwrap();
        let start = closure(output).expect("a guard has a closure").start();

        // This is what rustc suggests.
        input.insert_str(start.column, "move ");
        let input: Input = syn::parse_str(&input).expect("the macro must accept `move` here");
        assert!(input.move_token.is_some());
    }
}
