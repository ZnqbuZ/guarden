use super::*;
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
    assert_eq!(
        error(quote!(export(wrapped) export(wrapped) => [n] { n; })),
        "this option is already set"
    );
}

#[test]
fn expressions_only_take_options_that_make_sense() {
    assert_eq!(
        error(quote!(export(all) => [n] { n; })),
        "only `export(wrapped)` is allowed in expression mode"
    );
    assert_eq!(
        error(quote!(export(wrapped) name => [n] { n; })),
        "expected `export(wrapped)`: guards have no name in expression mode"
    );
}
