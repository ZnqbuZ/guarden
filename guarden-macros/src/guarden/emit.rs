//! The code that the input expands to: an expression, or a statement that also exports captures.
//!
//! The variables in it are invisible to the user, and the other way round. Constants and types are
//! not. If a constant were called `context`, a pattern `context` would only match its value. So
//! the names that the macro makes up start with `__guarden_` or `__Guarden`, except for type
//! parameters, which nobody sees outside of their struct.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};

use super::args::{Capture, Mode};
use super::input::Input;

impl Input {
    pub fn expand(&self) -> TokenStream {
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

            // NOTE: When there is exactly 1 capture (e.g., `[mut a]`), `#(#inits),*` expands to
            // `(a)`, which is NOT a tuple but a parenthesized scalar expression.
            let inits = self.captures.iter().map(Capture::init);

            let (definition, context) = if self.struct_token.is_some() {
                let fields = self
                    .captures
                    .iter()
                    .map(|capture| &capture.ident)
                    .collect::<Vec<_>>();
                (
                    Some({
                        let Types = (0..fields.len())
                            .map(|i| format_ident!("T{}", i))
                            .collect::<Vec<_>>();
                        quote! {
                            #[derive(::core::fmt::Debug)]
                            #[allow(non_snake_case)]
                            struct __GuardenContext<#(#Types),*> {
                                #(#fields: #Types),*
                            }
                        }
                    }),
                    quote! {{
                        #[allow(unused_parens)]
                        let (#(#fields),*) = __guarden_context;
                        __GuardenContext { #(#fields),* }
                    }},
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
                        quote!((#(#vars),*))
                    }
                };
                let body = &self.body;
                // rustc points at the start of the closure, and suggests to add `move` there if the
                // guard outlives what its body borrows. So put it where the macro accepts `move`.
                quote_spanned! { Span::mixed_site().located_at(self.span) =>
                    #move_token |#[allow(unused_parens, unused_mut)] #pattern| #body
                }
            };

            // In the scrutinee of a `match`, temporaries live until the end of the statement around
            // the macro, as in a call. In a block, they would be gone before one can trigger the
            // guard.
            //
            // Do not take the values apart in the pattern: rustc would keep them until the end of
            // the statement, and a future that awaits the guard there might not be `Send`.
            quote! {
                match (#init (#(#inits),*),) {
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
        let export_mut = self
            .captures
            .iter()
            .filter(|capture| self.export.includes(capture))
            .find_map(|capture| capture.mut_token);
        let mut_token = mut_token.or(export_mut);
        let exports = if self.struct_token.is_some() {
            let (patterns, fields): (Vec<_>, Vec<_>) = self
                .captures
                .iter()
                .filter(|capture| self.export.includes(capture))
                .map(|capture| (capture.export(), &capture.ident))
                .unzip();
            // The struct has no name here, so take the fields one by one from a single borrow.
            quote! {
                let __guarden_context = &#export_mut *#name;
                #(
                    #[allow(unused_variables, clippy::toplevel_ref_arg)]
                    let #patterns = __guarden_context.#fields;
                )*
            }
        } else {
            let patterns = self.captures.iter().map(|capture| {
                if self.export.includes(capture) {
                    capture.export()
                } else {
                    quote!(_)
                }
            });
            quote! {
                #[allow(unused_parens, unused_variables, clippy::toplevel_ref_arg)]
                let (#(#patterns),*) = *#name;
            }
        };
        quote! {
            let #mut_token #name = #guard;
            #exports
        }
    }
}
