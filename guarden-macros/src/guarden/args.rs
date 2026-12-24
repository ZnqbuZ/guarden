use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::{Expr, Ident, Result, Token};

pub(super) mod kw {
    use syn::custom_keyword;

    custom_keyword!(stmt);
    custom_keyword!(expr);

    custom_keyword!(export);
    custom_keyword!(all);
    custom_keyword!(wrapped);

    custom_keyword!(sync);

    macro_rules! parse {
        ($input:ident; $($kw:ident => $variant:expr),+ $(,)?) => {
            let lookahead = $input.lookahead1();
            $(
                if lookahead.peek(kw::$kw) {
                    $input.parse::<kw::$kw>()?;
                    return Ok($variant);
                }
            )+
            return Err(lookahead.error());
        }
    }

    pub(super) use parse;
}

/// Whether the macro expands to a statement or to an expression.
pub(super) enum Mode {
    Stmt(Option<Token![mut]>, Ident),
    Expr,
}

impl Parse for Mode {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let lookahead = input.lookahead1();

        if lookahead.peek(kw::stmt) {
            input.parse::<kw::stmt>()?;
            input.parse::<Token![;]>()?;

            let mut_token = input.parse()?;

            let guard = if input.peek(Ident) && input.peek2(Token![=>]) {
                let ident: Ident = input.parse()?;
                input.parse::<Token![=>]>()?;
                ident
            } else {
                format_ident!("__guard")
            };

            return Ok(Self::Stmt(mut_token, guard));
        }

        if lookahead.peek(kw::expr) {
            input.parse::<kw::expr>()?;
            input.parse::<Token![;]>()?;

            return Ok(Self::Expr);
        }

        Err(lookahead.error())
    }
}

pub(super) enum Export {
    All,
    Wrapped,
    Default,
}

impl Parse for Export {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        kw::parse! {
            input;
            all => Self::All,
            wrapped => Self::Wrapped,
        }
    }
}

impl Export {
    /// Whether `capture` is accessible by name after the statement.
    pub(super) fn includes(&self, capture: &Capture) -> bool {
        match self {
            Self::All => true,
            Self::Wrapped => false,
            Self::Default => capture.init.is_none(),
        }
    }
}

pub(super) struct Capture {
    pub(super) mut_token: Option<Token![mut]>,
    pub(super) ident: Ident,
    init: Option<Expr>,
}

impl Capture {
    /// The value that is moved into the guard.
    pub(super) fn init(&self) -> TokenStream {
        let ident = &self.ident;
        match &self.init {
            Some(expr) => quote!(#expr),
            None => quote!(#ident),
        }
    }

    /// The binding for the value inside the body.
    pub(super) fn var(&self) -> TokenStream {
        let (mut_token, ident) = (&self.mut_token, &self.ident);
        quote!(#mut_token #ident)
    }

    /// The pattern that exports the value as `&T` or `&mut T`.
    pub(super) fn export(&self) -> TokenStream {
        let (mut_token, ident) = (&self.mut_token, &self.ident);
        quote!(ref #mut_token #ident)
    }
}

impl Parse for Capture {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let mut_token = input.parse()?;
        let ident = input.parse()?;
        let init = input
            .parse::<Option<Token![=]>>()?
            .map(|_| input.parse())
            .transpose()?;
        Ok(Self {
            mut_token,
            ident,
            init,
        })
    }
}
