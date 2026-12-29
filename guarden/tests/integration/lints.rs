//! Lints, which must not report code that the user has not written.

use guarden::{guard, guarded};

#[test]
#[deny(unused_mut)]
fn mut_fields_do_not_warn() {
    // `mut` marks a capture as editable from outside; a body that only reads it is fine.
    let mut guard = guard!(struct [mut n = 1usize] { assert_eq!(n, 2); });
    guard.n += 1;
    guard.trigger();

    guarded!(mut guard => struct [mut n = 1usize] { assert_eq!(n, 2); });
    guard.n += 1;
}

#[test]
#[deny(clippy::redundant_field_names)]
fn shorthand_fields_do_not_warn() {
    let n = 1usize;
    guard!(struct [n] { assert_eq!(n, 1); }).trigger();
}

#[test]
#[deny(unused_braces)]
fn single_expression_block_does_not_warn() {
    assert_eq!(guard!([n = 1usize] sync { n + 1 }).trigger(), 2);
    assert_eq!(guard!(struct [n = 1usize] sync { n + 1 }).trigger(), 2);
}

#[test]
#[deny(unused_braces)]
fn forwarded_block_does_not_warn() {
    macro_rules! block {
        ($captures:tt $body:block) => {
            guard!($captures sync $body)
        };
    }
    macro_rules! expr {
        ($captures:tt $body:expr) => {
            guard!($captures $body)
        };
    }

    assert_eq!(block!([n = 1usize] { n + 1 }).trigger(), 2);
    expr!([text = String::new()] { drop(text) }).trigger();
}
