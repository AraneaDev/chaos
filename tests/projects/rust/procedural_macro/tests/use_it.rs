#[test]
fn a_sum_in_the_code() {
    assert_eq!(procedural_macro::sum!(1 + 2), 3);
}
