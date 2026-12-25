//! The parsed input of the macro, which the code is generated from.

use proc_macro2::{Span, TokenStream, TokenTree};
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::token::{Brace, Bracket, Paren};
use syn::{Error, Expr, Ident, Result, Token, braced, bracketed, parenthesized};

use super::args::{Capture, Export, Mode, kw};

/// Everything the guard is generated from.
pub(super) struct Input {
    /// `$crate`, passed in by the `macro_rules!` wrappers.
    pub(super) krate: Ident,
    pub(super) mode: Mode,
    pub(super) export: Export,
    pub(super) spawner: Option<Expr>,
    pub(super) move_token: Option<Token![move]>,
    /// Where the captures start, or the body if there are none.
    pub(super) span: Span,
    /// The captures are the fields of a struct instead of a tuple.
    pub(super) struct_token: Option<Token![struct]>,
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
        let mut mode = input.parse()?;
        input.parse::<Token![;]>()?;

        let (mut export, mut spawner) = (None, None);
        if arrow(input)? {
            while !input.peek(Token![=>]) {
                if input.peek(kw::spawner) && input.peek2(Paren) {
                    set(input, &mut spawner)?;
                    continue;
                }
                let Mode::Stmt(mut_token, guard) = &mut mode else {
                    return Err(input.error(
                        "expected `spawner(...)`: guards have no name and export nothing in expression mode",
                    ));
                };
                if input.peek(kw::export) && input.peek2(Paren) {
                    set(input, &mut export)?;
                    continue;
                }
                *mut_token = input.parse()?;
                *guard = input.parse()?;
                break;
            }
            input.parse::<Token![=>]>()?;
        }

        let move_token = input.parse::<Option<Token![move]>>()?;

        let mut span = input.span();
        // HACK: only here because of a bug in rustc. To find the place for `move`, its
        // `report_escaping_closure_capture` checks whether the text at this span starts with
        // `async`, `gen`, or `static`, but not whether the word ends there. So it would suggest
        // `guard!(gen moveerate(&x))` for `guard!(generate(&x))`. The empty span in front of a name
        // has no text. (In unit tests, there is no rustc that could make one.)
        if input.peek(Ident) && proc_macro::is_available() {
            span = span.unwrap().start().into();
        }
        let struct_token = if input.peek(Token![struct]) && input.peek2(Bracket) {
            input.parse()?
        } else {
            None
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

        let (sync_token, block_move) = keywords(input).unwrap_or_default();
        let move_token = move_token.or(block_move);
        if let Some(sync_token) = sync_token {
            if spawner.is_some() {
                return Err(Error::new_spanned(
                    sync_token,
                    "`sync` cannot be combined with `spawner(...)`: sync guards never spawn",
                ));
            }
            // Unlike `async`, rustc does not know this keyword, so leave only the block.
            input.parse::<kw::sync>()?;
            input.parse::<Option<Token![move]>>()?;
        }

        let body = block(input)?;

        Ok(Self {
            krate,
            mode,
            export: export.unwrap_or(Export::Default),
            spawner,
            move_token,
            span,
            struct_token,
            captures,
            sync_token,
            body,
        })
    }
}

/// Whether there is a `=>`, with the options and the name of the guard to its left.
///
/// No body has one outside of brackets, so neither side can be mistaken for the other.
fn arrow(input: ParseStream<'_>) -> Result<bool> {
    let rest = input.fork();
    while !rest.is_empty() && !rest.peek(Token![=>]) {
        rest.parse::<TokenTree>()?;
    }
    Ok(!rest.is_empty())
}

/// Sets `option` to the value of `name(value)`.
fn set<T: Parse>(input: ParseStream<'_>, option: &mut Option<T>) -> Result<()> {
    let name = input.parse::<Ident>()?;
    let value;
    parenthesized!(value in input);
    if option.replace(value.parse()?).is_some() {
        return Err(Error::new_spanned(name, "this option is already set"));
    }
    Ok(())
}

/// The keywords of a body that is a `sync` or an `async` block, such as `async move { ... }`.
///
/// Like `async`, `sync` only means something in front of a block. Anywhere else, it is a name
/// that belongs to the user.
///
/// A `move` block takes its variables from the closure around it, so the closure has to own them
/// as well. If there is more to the body than the block, the rest may want to borrow.
///
/// What is in the block is up to rustc, which may know syntax that syn does not.
fn keywords(input: ParseStream<'_>) -> Option<(Option<kw::sync>, Option<Token![move]>)> {
    let body = input.fork();
    let sync_token = body.parse::<Option<kw::sync>>().ok()?;
    if sync_token.is_none() {
        body.parse::<Token![async]>().ok()?;
    }
    let move_token = body.parse().ok()?;
    let is_block = body.peek(Brace) && body.parse::<TokenTree>().is_ok() && body.is_empty();
    is_block.then_some((sync_token, move_token))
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
