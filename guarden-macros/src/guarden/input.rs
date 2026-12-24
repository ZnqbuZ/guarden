//! The parsed input of the macro, which the code is generated from.

use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::token::{Brace, Bracket};
use syn::{Error, Ident, Result, Token, braced, bracketed, parenthesized};

use super::args::{Capture, Export, Mode, kw};

/// Everything the guard is generated from.
pub(super) struct Input {
    /// `$crate`, passed in by the `macro_rules!` wrappers.
    pub(super) krate: Ident,
    pub(super) mode: Mode,
    pub(super) export: Export,
    pub(super) move_token: Option<Token![move]>,
    pub(super) captures: Vec<Capture>,
    pub(super) sync_token: Option<kw::sync>,
    /// The body, as the block of a closure.
    pub(super) body: TokenStream,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        input.parse::<Token![@]>()?;
        let krate = input.parse()?;
        let mode = input.parse()?;

        let sync_token = input.parse()?;
        let move_token = input.parse()?;

        let export = if let Some(kw) = input.parse::<Option<kw::export>>()? {
            let export;
            parenthesized!(export in input);
            let export = export.parse()?;

            if matches!(mode, Mode::Expr) && !matches!(export, Export::Wrapped) {
                return Err(Error::new_spanned(
                    kw,
                    "Only `export(wrapped)` is allowed in expression mode",
                ));
            }

            export
        } else {
            Export::Default
        };

        let captures = if input.peek(Bracket) {
            let captures;
            bracketed!(captures in input);
            captures
                .parse_terminated(Capture::parse, Token![,])?
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };

        let body = block(input)?;

        Ok(Self {
            krate,
            mode,
            export,
            move_token,
            captures,
            sync_token,
            body,
        })
    }
}

/// The rest of `input` as the block of a closure.
///
/// A block stays as it is, or rustc would report the user's own braces as unused. Only one with
/// inner attributes needs another around it: they are an error in the block of a closure.
fn block(input: ParseStream<'_>) -> Result<TokenStream> {
    let rest = input.fork();
    let body = input.parse()?;
    // This also finds the block in a `$body:block` or `$body:expr` of another macro, because
    // syn looks through the invisible group around it.
    if rest.peek(Brace) {
        let content;
        braced!(content in rest);
        if rest.is_empty() && !(content.peek(Token![#]) && content.peek2(Token![!])) {
            return Ok(body);
        }
    }
    Ok(quote!({ #body }))
}
