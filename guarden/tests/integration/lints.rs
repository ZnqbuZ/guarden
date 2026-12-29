//! Lints, which must not report code that the user has not written.

use guarden::{guard, guarded};
use std::pin::pin;
use std::task::Poll;

use super::poll_once;

// With `forbid`, an `allow` for one of these lints in the generated code is an error.
#[test]
#[forbid(
    clippy::toplevel_ref_arg,
    non_camel_case_types,
    non_snake_case,
    unused_assignments,
    unused_braces,
    unused_mut,
    unused_parens,
    unused_variables
)]
fn macros_can_be_used_where_lints_are_forbidden() {
    let (name, mut log) = (String::from("db"), Vec::new());
    {
        // Nobody has to use what is exported.
        guarded!(export(all) => [&mut log, name, mut step = 1] log.extend([name.len(), step]));
    }
    {
        guarded!(export(all) => struct [&mut log, mut step = 2] {
            step += 1;
            log.push(step);
        });
    }
    {
        guarded!({});
        guarded!([&mut log] log.push(4));
    }
    assert_eq!(log, [2, 1, 3, 4]);

    assert_eq!(guard!([n = 1] sync { n + 1 }).trigger(), 2);
    assert_eq!(guard!(struct [n = 1] sync { n + 1 }).trigger(), 2);
    let guard = guard!(spawner(()) => struct [n = 1, m = 2] async move { n + m });
    assert_eq!(poll_once(pin!(guard.trigger())), Poll::Ready(3));
}

#[test]
#[deny(unused_mut)]
fn a_mut_is_needed_to_change_what_is_exported() {
    // The bodies only read the variable. The `mut` is for the code behind the macro.
    let n = 1;
    guarded!([mut n] assert_eq!(n, 2));
    *n += 1;
    guarded!(export(all) => struct [mut m = 1] assert_eq!(m, 3));
    *m += 2;
}

#[test]
#[deny(unfulfilled_lint_expectations)]
fn a_mut_that_nothing_needs_is_reported() {
    // A guard gives access to its captures if it is `mut` itself. This does not depend on theirs.
    #[expect(unused_mut)]
    let mut guard = guard!(struct [mut n = 1] { assert_eq!(n, 2); });
    guard.n += 1;
    guard.trigger();

    #[expect(unused_mut)]
    {
        guarded!([mut n = 1] assert_eq!(n, 1));
    }
    #[expect(unused_mut)]
    {
        guarded!(export(none) => struct [mut n = 1] assert_eq!(n, 1));
    }
}

#[test]
#[deny(unfulfilled_lint_expectations)]
fn a_variable_that_the_body_does_not_use_is_reported() {
    #[expect(unused_variables)]
    drop(guard!([n = 1] {}));
    let n = 1;
    #[expect(unused_variables)]
    {
        guarded!([mut n] {});
        *n += 1;
    }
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
