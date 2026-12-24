//! The code that the input expands to: an expression, or a statement that also exports captures.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::{Index, Token};

use super::args::{Capture, Export, Mode};
use super::input::Input;

impl Input {
    pub(super) fn expand(&self) -> TokenStream {
        let guard = self.guard();
        let Mode::Stmt(mut_token, name) = &self.mode else {
            return guard;
        };

        // Exporting a `mut` capture goes through `DerefMut`, which takes a `mut` guard.
        let exports_mut = self
            .captures
            .iter()
            .any(|capture| self.export.includes(capture) && capture.mut_token.is_some());
        let mut_token = mut_token.or_else(|| exports_mut.then(<Token![mut]>::default));
        let guard = quote!(let #mut_token #name = #guard;);
        if matches!(self.export, Export::Wrapped) {
            return guard;
        }

        let exports = self.captures.iter().map(|capture| {
            if self.export.includes(capture) {
                capture.export()
            } else {
                quote!(_)
            }
        });
        quote! {
            #guard

            #[allow(unused_parens, unused_variables, clippy::toplevel_ref_arg)]
            let (#(#exports),*) = *#name;
        }
    }

    /// The expression that creates the guard.
    fn guard(&self) -> TokenStream {
        let inits = self.captures.iter().map(Capture::init);
        let vars = self.captures.iter().map(Capture::var);
        if !matches!(self.export, Export::Wrapped) {
            // NOTE: When there is exactly 1 capture (e.g., `[mut a]`), `#(#inits),*` expands to `(a)`,
            // which is NOT a tuple but a parenthesized scalar expression.
            let context = quote!((#(#inits),*));
            let pattern = quote!(#[allow(unused_parens, unused_mut)] (#(#vars),*));
            return match self.spawner {
                Some(_) => self.evaluate(context, self.call(quote!(__context), pattern)),
                None => self.call(context, pattern),
            };
        }

        let fields = self
            .captures
            .iter()
            .map(|capture| &capture.ident)
            .collect::<Vec<_>>();
        let generics = (0..fields.len())
            .map(|i| format_ident!("__gCtxFieldType{}", i))
            .collect::<Vec<_>>();
        let indices = (0..fields.len()).map(Index::from);
        let guard = self.call(
            quote!(__gCtx { #(#fields: __context.#indices),* }),
            quote!(#[allow(unused_mut)] __gCtx { #(#vars),* }),
        );
        self.evaluate(
            quote!((#(#inits,)*)),
            quote! {
                #[derive(Debug)]
                #[allow(non_snake_case, non_camel_case_types)]
                struct __gCtx<#(#generics),*> {
                    #(#fields: #generics),*
                }
                #guard
            },
        )
    }

    /// Evaluates the spawner and `context`, in the order in which they are written, as
    /// `__spawner` and `__context` for `guard`.
    ///
    /// In the scrutinee of a `match`, their temporaries live until the end of the statement around
    /// the macro, as in a call. In a block, they would be gone before one can trigger the guard.
    fn evaluate(&self, context: TokenStream, guard: TokenStream) -> TokenStream {
        let Some(spawner) = &self.spawner else {
            return quote!(match #context { __context => { #guard } });
        };
        // Do not take the pair apart in the pattern: rustc would keep it until the end of the
        // statement, and a future that awaits the guard there might not be `Send`.
        quote! {
            match (#spawner, #context) {
                __values => {
                    let (__spawner, __context) = __values;
                    #guard
                }
            }
        }
    }

    /// The call that creates the guard from its `context`, which the body takes apart with
    /// `pattern`. It expects the spawner in `__spawner`.
    fn call(&self, context: TokenStream, pattern: TokenStream) -> TokenStream {
        let (krate, move_token, body) = (&self.krate, &self.move_token, &self.body);
        let guard = quote!(#krate::guard::ContextGuard);
        // rustc points at the start of the closure, and suggests to add `move` there if the guard
        // outlives what its body borrows. So put it where the macro accepts `move`.
        let span = Span::mixed_site().located_at(self.span);
        let closure = quote_spanned!(span=> #move_token |#pattern| #body);
        if self.sync_token.is_some() {
            quote!(#guard::sync(#context, #closure))
        } else if self.spawner.is_some() {
            quote!(#guard::with_spawner(#context, __spawner, #closure))
        } else {
            quote!(#guard::new(#context, #closure))
        }
    }
}
