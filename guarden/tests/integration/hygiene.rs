//! Names in the generated code, which must not get in the way of those of the user.

use guarden::{guard, guarded};
use std::pin::pin;
use std::task::Poll;

use super::poll_once;

#[test]
fn the_variables_of_the_macros_are_invisible() {
    // The macros use all of these names as well.
    let (__guarden_guard, __guarden_context, __guarden_values, __guarden_spawner) = (1, 2, 3, 4);

    let sum = guard!([__guarden_context, extra = 10] sync {
        __guarden_guard + __guarden_context + __guarden_values + extra
    });
    assert_eq!(sum.trigger(), 16);
    let sum = guard!(spawner({ drop }) => struct [__guarden_context, extra = 10] async move {
        __guarden_context + __guarden_values + __guarden_spawner + extra
    });
    assert_eq!(poll_once(pin!(sum.trigger())), Poll::Ready(19));

    guarded!([__guarden_context, __guarden_values = 30] {
        assert_eq!(__guarden_guard + __guarden_context + __guarden_values, 33);
    });
    guarded!(struct [__guarden_values, __guarden_context = 20] {
        assert_eq!(__guarden_guard + __guarden_context + __guarden_values, 24);
    });
    assert_eq!((__guarden_guard, __guarden_spawner), (1, 4));
    assert_eq!((*__guarden_context, *__guarden_values), (2, 3));
}

#[test]
#[allow(dead_code, non_upper_case_globals)]
fn constants_can_be_called_like_a_part_of_a_guard() {
    // Unlike a variable, a constant is visible in the code that a macro generates, and changes the
    // meaning of a pattern with its name.
    const guard: i32 = 1;
    const context: i32 = 2;
    const values: i32 = 3;
    const spawner: i32 = 4;

    let sum = guard!(struct [n = 10] sync { n + guard + context + values + spawner });
    assert_eq!(sum.trigger(), 20);
    guarded!([n = 10] assert_eq!(n + guard + context, 13));
}

#[test]
fn another_derive_can_be_called_debug() {
    // Imports the trait and the derive.
    #[allow(unused_imports)]
    use std::hash::Hash as Debug;

    let guard = guard!(struct [n = 1] sync { n });
    assert!(format!("{guard:?}").contains("{ n: 1 }"));
}
