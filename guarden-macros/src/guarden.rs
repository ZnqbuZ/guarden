mod args;
mod emit;
mod input;

use proc_macro2::TokenStream;
use syn::{Result, parse2};

use input::Input;

pub fn proc(input: TokenStream) -> Result<TokenStream> {
    Ok(parse2::<Input>(input)?.expand())
}

#[cfg(test)]
mod tests;
