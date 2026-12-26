//! The code that the input expands to: an expression, or a statement that also exports captures.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::Token;

use super::args::{Capture, Mode};
use super::input::Input;

impl Input {
    pub fn expand(&self) -> TokenStream {
        // The expression that creates the guard. It first evaluates the spawner and the captures, in
        // the order in which they are written.
        let guard = {
            let (definition, context, pattern) = {
                let vars = self.captures.iter().map(Capture::var);
                if self.struct_token.is_some() {
                    let fields = self
                        .captures
                        .iter()
                        .map(|capture| &capture.ident)
                        .collect::<Vec<_>>();
                    let definition = {
                        let generics = (0..fields.len())
                            .map(|i| format_ident!("__gCtxFieldType{}", i))
                            .collect::<Vec<_>>();
                        quote! {
                            #[derive(Debug)]
                            #[allow(non_snake_case, non_camel_case_types)]
                            struct __gCtx<#(#generics),*> {
                                #(#fields: #generics),*
                            }
                        }
                    };
                    let context = quote! {{
                        #[allow(unused_parens)]
                        let (#(#fields),*) = __context;
                        __gCtx { #(#fields),* }
                    }};
                    (Some(definition), context, quote!(__gCtx { #(#vars),* }))
                } else {
                    (None, quote!(__context), quote!((#(#vars),*)))
                }
            };

            let closure = {
                let (move_token, body) = (&self.move_token, &self.body);
                // rustc points at the start of the closure, and suggests to add `move` there if the
                // guard outlives what its body borrows. So put it where the macro accepts `move`.
                let span = Span::mixed_site().located_at(self.span);
                quote_spanned! {span=>
                    #move_token |#[allow(unused_parens, unused_mut)] #pattern| #body
                }
            };

            let (constructor, init, spawner) = match (&self.sync_token, &self.spawner) {
                (Some(_), _) => (quote!(sync), None, None),
                (None, Some(spawner)) => (
                    quote!(with_spawner),
                    Some(quote!(#spawner,)),
                    Some(quote!(__spawner,)),
                ),
                (None, None) => (quote!(new), None, None),
            };

            // NOTE: When there is exactly 1 capture (e.g., `[mut a]`), `#(#inits),*` expands to
            // `(a)`, which is NOT a tuple but a parenthesized scalar expression.
            let inits = self.captures.iter().map(Capture::init);
            let krate = &self.krate;
            // In the scrutinee of a `match`, temporaries live until the end of the statement around
            // the macro, as in a call. In a block, they would be gone before one can trigger the
            // guard.
            //
            // Do not take the values apart in the pattern: rustc would keep them until the end of
            // the statement, and a future that awaits the guard there might not be `Send`.
            quote! {
                match (#init (#(#inits),*),) {
                    __values => {
                        let (#spawner __context,) = __values;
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
        let exports_mut = self
            .captures
            .iter()
            .any(|capture| self.export.includes(capture) && capture.mut_token.is_some());
        let mut_token = mut_token.or_else(|| exports_mut.then(<Token![mut]>::default));
        let exports = if self.struct_token.is_some() {
            let (patterns, fields): (Vec<_>, Vec<_>) = self
                .captures
                .iter()
                .filter(|capture| self.export.includes(capture))
                .map(|capture| (capture.export(), &capture.ident))
                .unzip();
            let borrow = exports_mut.then(<Token![mut]>::default);
            // The struct has no name here, so take the fields one by one from a single borrow.
            quote! {
                let __context = &#borrow *#name;
                #(
                    #[allow(unused_variables, clippy::toplevel_ref_arg)]
                    let #patterns = __context.#fields;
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
