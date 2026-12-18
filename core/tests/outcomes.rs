use radar_core::outcomes::label_outcome;

#[test]
fn labels_rug_when_unsellable() {
    assert_eq!(label_outcome(true /*unsellable*/, 0.0, 5000.0), "rugged");
}
#[test]
fn labels_died_when_liquidity_collapses() {
    assert_eq!(label_outcome(false, -0.5, 500.0), "died");
}
#[test]
fn labels_ran_on_big_sustained_gain() {
    assert_eq!(label_outcome(false, 6.0, 40000.0), "ran");
}
#[test]
fn labels_survived_otherwise() {
    assert_eq!(label_outcome(false, 0.3, 20000.0), "survived");
}
