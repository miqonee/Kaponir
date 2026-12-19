use super::Detector;
use crate::support::check;
use kaponir_core::{Format, Recognizer};

#[test]
fn finds_private_values_and_preserves_surrounding_text() {
    assert_eq!(Detector.id(), "community-example");
    check(
        Detector,
        Format::Auto,
        "CUSTOM",
        "Метка [[DEMO-AB12]], повтор [[DEMO-AB12]] и [[DEMO-CD34]].",
    );
}

#[test]
fn keeps_similar_public_values() {
    for case in [
        "",
        "DEMO-AB1",
        "DEMO-AB123",
        "prefix_DEMO-AB12",
        "DEMO-AЖ12",
        "DEMO-AB１２",
    ] {
        check(Detector, Format::Auto, "CUSTOM", case);
    }
}
