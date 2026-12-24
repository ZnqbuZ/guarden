//! Procedural macro backend for the `guarden` workspace.
//!
//! This crate exposes the internal `guarded` proc macro that powers the public
//! macros of `guarden`.

use proc_macro::TokenStream;

mod guarded;

#[doc(hidden)]
#[proc_macro]
pub fn guarded(input: TokenStream) -> TokenStream {
    guarded::proc(input.into())
        .unwrap_or_else(|error| error.to_compile_error())
        .into()
}
