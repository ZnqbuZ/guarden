use super::*;
use quote::quote;

/// Whether `body` makes a sync guard, and whether its closure is a `move` closure.
fn parse(body: TokenStream) -> (bool, bool) {
    let input: Input =
        parse2(quote!(@guarden expr; #body)).expect("the macro must accept this body");
    (input.sync_token.is_some(), input.move_token.is_some())
}

#[test]
fn the_keywords_of_a_block_apply_to_the_guard() {
    assert_eq!(parse(quote!(sync { n })), (true, false));
    assert_eq!(parse(quote!(sync move { n })), (true, true));

    // Whatever is in the block: rustc may know syntax that syn does not.
    assert_eq!(parse(quote!(sync move { ? })), (true, true));

    // But only if the block is the whole body.
    assert_eq!(parse(quote!(sync move { n }.f())), (false, false));
}
