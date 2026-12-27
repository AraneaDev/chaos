//! A macro runs while another program is compiled, where no change is on.

use proc_macro::TokenStream;

/// Tested by a test of its own.
fn sum_of(text: &str) -> u32 {
    text.split('+')
        .filter_map(|part| part.trim().parse::<u32>().ok())
        .sum()
}

/// Only comes to run while `tests/use_it.rs` is compiled.
#[proc_macro]
pub fn sum(input: TokenStream) -> TokenStream {
    let sum = sum_of(&input.to_string());
    (sum + 0).to_string().parse().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sum() {
        assert_eq!(sum_of("3 + 4"), 7);
    }
}
