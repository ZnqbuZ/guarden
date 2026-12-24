//! The parsed input of the macro, which the code is generated from.

use proc_macro2::{TokenStream, TokenTree};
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
    /// The body is a `sync` block.
    pub(super) sync_token: Option<kw::sync>,
    /// The body, as the block of a closure.
    pub(super) body: TokenStream,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        input.parse::<Token![@]>()?;
        let krate = input.parse()?;
        let mode = input.parse()?;

        let move_token: Option<Token![move]> = input.parse()?;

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

        let (sync_token, block_move) = keywords(input).unzip();
        let move_token = move_token.or(block_move.flatten());
        if sync_token.is_some() {
            // Unlike `async`, rustc does not know this keyword, so leave only the block.
            input.parse::<kw::sync>()?;
            input.parse::<Option<Token![move]>>()?;
        }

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

/// The keywords of a body that is a `sync` block, such as `sync move { ... }`.
///
/// Like `async`, `sync` only means something in front of a block. Anywhere else, it is a name
/// that belongs to the user.
///
/// What is in the block is up to rustc, which may know syntax that syn does not.
fn keywords(input: ParseStream<'_>) -> Option<(kw::sync, Option<Token![move]>)> {
    let body = input.fork();
    let keywords = (body.parse().ok()?, body.parse().ok()?);
    let is_block = body.peek(Brace) && body.parse::<TokenTree>().is_ok() && body.is_empty();
    is_block.then_some(keywords)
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
