use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::{Expr, Ident, Result, Token};

pub mod kw {
    use syn::custom_keyword;

    custom_keyword!(stmt);
    custom_keyword!(expr);

    custom_keyword!(export);
    custom_keyword!(all);
    custom_keyword!(none);

    custom_keyword!(spawner);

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
pub enum Mode {
    Stmt(Option<Token![mut]>, Ident),
    Expr,
}

impl Parse for Mode {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        kw::parse! {
            input;
            stmt => Self::Stmt(None, format_ident!("__guarden_guard")),
            expr => Self::Expr,
        }
    }
}

/// Which captures are accessible by name after the statement.
#[derive(Default)]
pub enum Export {
    All,
    None,
    #[default]
    Default,
}

impl Parse for Export {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        kw::parse! {
            input;
            all => Self::All,
            none => Self::None,
        }
    }
}

impl Export {
    /// Whether `capture` is accessible by name after the statement.
    pub fn includes(&self, capture: &Capture) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Default => !matches!(capture.source, Source::Init(_)),
        }
    }
}

/// Where the captured value comes from.
enum Source {
    /// `x` or `mut x`
    Move,
    /// `&x` or `&mut x`
    Borrow(Token![&]),
    /// `x = expr` or `mut x = expr`
    Init(Box<Expr>),
}

pub struct Capture {
    pub mut_token: Option<Token![mut]>,
    pub ident: Ident,
    source: Source,
}

impl Capture {
    /// The value that is moved into the guard.
    pub fn init(&self) -> TokenStream {
        let (mut_token, ident) = (&self.mut_token, &self.ident);
        match &self.source {
            Source::Move => quote!(#ident),
            Source::Borrow(and) => quote!(#and #mut_token #ident),
            Source::Init(expr) => quote!(#expr),
        }
    }

    /// Whether the variable inside the body is `mut`. In `&mut x`, the reference is instead.
    pub fn is_mut(&self) -> bool {
        self.mut_token.is_some() && !matches!(self.source, Source::Borrow(_))
    }

    /// The binding for the value inside the body.
    pub fn var(&self) -> TokenStream {
        let mut_token = self.mut_token.filter(|_| self.is_mut());
        let ident = &self.ident;
        quote!(#mut_token #ident)
    }

    /// The pattern that exports the value as `&T` or `&mut T`.
    pub fn export(&self) -> TokenStream {
        let (mut_token, ident) = (&self.mut_token, &self.ident);
        match (&self.source, mut_token) {
            // Reborrow what the reference points to, instead of adding another reference.
            (Source::Borrow(_), Some(_)) => quote!(&mut ref mut #ident),
            (Source::Borrow(_), None) => quote!(#ident),
            _ => quote!(ref #mut_token #ident),
        }
    }
}

impl Parse for Capture {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let and = input.parse::<Option<Token![&]>>()?;
        Ok(Self {
            mut_token: input.parse()?,
            ident: input.parse()?,
            source: if let Some(and) = and {
                Source::Borrow(and)
            } else if input.parse::<Option<Token![=]>>()?.is_some() {
                Source::Init(input.parse()?)
            } else {
                Source::Move
            },
        })
    }
}
