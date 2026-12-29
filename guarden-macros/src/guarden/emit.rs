//! The code that the input expands to: an expression, or a statement that also exports captures.
//!
//! The variables in it are invisible to the user, and the other way round. Constants and types are
//! not. If a constant were called `context`, a pattern `context` would only match its value. So
//! the names that the macro makes up start with `__guarden_` or `__Guarden`, except for type
//! parameters, which nobody sees outside of their struct.
//!
//! There is no `allow` in it, because that is an error for users who forbid the lint. Instead, the
//! code gives rustc nothing to complain about.

use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, format_ident, quote, quote_spanned};

use super::args::{Capture, Mode};
use super::input::Input;

impl Input {
    pub fn expand(&self) -> TokenStream {
        let exported = self
            .captures
            .iter()
            .filter(|capture| self.export.includes(capture))
            .collect::<Vec<_>>();

        // The expression that creates the guard. It first evaluates the spawner and the captures, in
        // the order in which they are written.
        let guard = {
            let (init, spawner, constructor) = match (&self.sync_token, &self.spawner) {
                (Some(_), _) => (None, None, quote!(sync)),
                (None, Some(spawner)) => (
                    Some(quote!(#spawner,)),
                    Some(quote!(__guarden_spawner,)),
                    quote!(with_spawner),
                ),
                (None, None) => (None, None, quote!(new)),
            };

            let inits = tuple(self.captures.iter().map(Capture::init));

            let (definition, context) = if self.struct_token.is_some() {
                // Lints such as `non_snake_case` ignore the names in the code of a macro. The user
                // has already heard about the original.
                let fields = self
                    .captures
                    .iter()
                    .map(|capture| {
                        let mut field = capture.ident.clone();
                        field.set_span(Span::mixed_site().located_at(field.span()));
                        field
                    })
                    .collect::<Vec<_>>();
                (
                    Some({
                        let Types = (0..fields.len())
                            .map(|i| format_ident!("T{}", i))
                            .collect::<Vec<_>>();
                        quote! {
                            #[derive(::core::fmt::Debug)]
                            struct __GuardenContext<#(#Types),*> {
                                #(#fields: #Types),*
                            }
                        }
                    }),
                    {
                        let vars = tuple(fields.iter().map(ToTokens::to_token_stream));
                        quote! {{
                            let #vars = __guarden_context;
                            __GuardenContext { #(#fields),* }
                        }}
                    },
                )
            } else {
                (None, quote!(__guarden_context))
            };

            let krate = &self.krate;

            let closure = {
                let move_token = &self.move_token;
                let pattern = {
                    let vars = self.captures.iter().map(Capture::var);
                    if self.struct_token.is_some() {
                        quote!(__GuardenContext { #(#vars),* })
                    } else {
                        tuple(vars)
                    }
                };
                let body = {
                    // rustc checks whether the body needs the `mut` of its variable. It does not know
                    // that the same `mut` is also there for what is exported, and would suggest to
                    // remove it. This assignment never runs, but is a reason for `mut`. It is no use
                    // of the variable, so rustc still tells if the body does not need that at all.
                    let edits = exported
                        .iter()
                        .filter(|capture| capture.is_mut())
                        .map(|capture| &capture.ident);
                    let (brace, body) = &self.body;
                    let mut block = TokenStream::new();
                    brace.surround(&mut block, |block| {
                        block.extend(quote! {
                            #(if false { #edits = ::core::option::Option::None.unwrap(); })*
                            #body
                        });
                    });
                    block
                };
                // rustc points at the start of the closure, and suggests to add `move` there if the
                // guard outlives what its body borrows. So put it where the macro accepts `move`.
                quote_spanned! { Span::mixed_site().located_at(self.span) =>
                    #move_token |#pattern| #body
                }
            };

            // In the scrutinee of a `match`, temporaries live until the end of the statement around
            // the macro, as in a call. In a block, they would be gone before one can trigger the
            // guard.
            //
            // Do not take the values apart in the pattern: rustc would keep them until the end of
            // the statement, and a future that awaits the guard there might not be `Send`.
            quote! {
                match (#init #inits,) {
                    __guarden_values => {
                        let (#spawner __guarden_context,) = __guarden_values;
                        #definition
                        #krate::guard::ContextGuard::#constructor(#context, #spawner #closure)
                    }
                }
            }
        };

        let Mode::Stmt(mut_token, name) = &self.mode else {
            return guard;
        };

        // Exporting a `mut` capture goes through `DerefMut`, which takes a `mut` guard.
        let export_mut = exported.iter().find_map(|capture| capture.mut_token);
        let mut_token = mut_token.or(export_mut);
        let exports = if self.struct_token.is_some() {
            let patterns = exported.iter().map(|capture| capture.export());
            let fields = exported.iter().map(|capture| &capture.ident);
            // The struct has no name here, so take the fields one by one from a single borrow.
            quote! {
                let __guarden_context = &#export_mut *#name;
                #(let #patterns = __guarden_context.#fields;)*
            }
        } else {
            let patterns = tuple(self.captures.iter().map(|capture| {
                if self.export.includes(capture) {
                    capture.export()
                } else {
                    quote!(_)
                }
            }));
            quote!(let #patterns = *#name;)
        };
        // Counts as a use of what is exported, because nobody has to use that. With a `&` in front
        // of the names, rustc would keep them for every later `.await`, and a future around the macro
        // would only be `Send` if the captures are `Sync`.
        let names = exported.iter().map(|capture| &capture.ident);
        quote! {
            let #mut_token #name = #guard;
            #exports
            #(_ = #names;)*
        }
    }
}

/// Puts `items` into a tuple. If there is only one, it is not a tuple, but the item itself, without
/// parentheses that rustc would call unnecessary.
fn tuple(items: impl Iterator<Item = TokenStream>) -> TokenStream {
    let items = items.collect::<Vec<_>>();
    match &items[..] {
        [item] => quote!(#item),
        _ => quote!((#(#items),*)),
    }
}
