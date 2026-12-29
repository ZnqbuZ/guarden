//! Procedural macro backend for the `guarden` workspace.
//!
//! This crate exposes the internal `guarded` proc macro that powers the public
//! macros of `guarden`.

// A variable that stands for types is written like a type parameter, with a capital letter:
// `#(#fields: #Types),*`.
#![allow(non_snake_case)]

use proc_macro::TokenStream;

mod guarden;

#[doc(hidden)]
#[proc_macro]
pub fn guarded(input: TokenStream) -> TokenStream {
    guarden::proc(input.into())
        .unwrap_or_else(|error| error.to_compile_error())
        .into()
}
