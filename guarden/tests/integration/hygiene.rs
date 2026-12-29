//! Names in the generated code, which must not get in the way of those of the user.

use guarden::{guard, guarded};

#[test]
fn test_macro_hygiene() {
    let guard = 1;
    let context = 2;
    let action = 3;
    let state = 4;
    let inner = 5;

    guarded! {
        [guard, mut context, action = action * 2, state, inner] sync {
            context += guard + action + state + inner;
            // guard = 1, action = 6, state = 4, inner = 5. Sum = 16. Original context = 2. Total = 18.
            assert_eq!(context, 18);
        }
    }
}

#[test]
fn another_derive_can_be_called_debug() {
    // Imports the trait and the derive.
    #[allow(unused_imports)]
    use std::hash::Hash as Debug;

    let guard = guard!(struct [n = 1] sync { n });
    assert!(format!("{guard:?}").contains("{ n: 1 }"));
}
