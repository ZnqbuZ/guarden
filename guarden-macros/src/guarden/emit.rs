//! The code that the input expands to: an expression, or a statement that also exports captures.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Token;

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
            return self.call(
                quote!((#(#inits),*)),
                quote!(#[allow(unused_parens, unused_mut)] (#(#vars),*)),
            );
        }

        let fields = self
            .captures
            .iter()
            .map(|capture| &capture.ident)
            .collect::<Vec<_>>();
        let generics = (0..fields.len())
            .map(|i| format_ident!("__gCtxFieldType{}", i))
            .collect::<Vec<_>>();
        let guard = self.call(
            quote!(__gCtx { #(#fields: #inits),* }),
            quote!(#[allow(unused_mut)] __gCtx { #(#vars),* }),
        );
        quote! {
            {
                #[derive(Debug)]
                #[allow(non_snake_case, non_camel_case_types)]
                struct __gCtx<#(#generics),*> {
                    #(#fields: #generics),*
                }
                #[allow(clippy::redundant_field_names)]
                #guard
            }
        }
    }

    /// The call that creates the guard from its `context`, which the body takes apart with
    /// `pattern`.
    fn call(&self, context: TokenStream, pattern: TokenStream) -> TokenStream {
        let (krate, move_token, body) = (&self.krate, &self.move_token, &self.body);
        let guard = quote!(#krate::guard::ContextGuard);
        let closure = quote!(#move_token |#pattern| #body);
        if self.sync_token.is_some() {
            quote!(#guard::sync(#context, #closure))
        } else if let Some(spawner) = &self.spawner {
            // Evaluate both in the order in which they are written. Inside the arm, their
            // temporaries would not live until the guard can be triggered.
            //
            // Do not take the pair apart in the pattern: rustc would keep it until the end of
            // the statement, and a future that awaits the guard there might not be `Send`.
            quote! {
                match (#spawner, #context) {
                    __values => {
                        let (__spawner, __context) = __values;
                        #guard::with_spawner(__context, __spawner, #closure)
                    }
                }
            }
        } else {
            quote!(#guard::new(#context, #closure))
        }
    }
}
