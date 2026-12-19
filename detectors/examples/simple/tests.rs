use super::Detector;
use crate::support::check;
use kaponir_core::{Format, Recognizer};

#[test]
fn matches_whole_lot_numbers_in_utf8() {
    assert_eq!(Detector.id(), "example-lot");
    check(
        Detector,
        Format::Auto,
        "CUSTOM",
        "📦[[LOT-13579]]🙂[[LOT-13579]]。",
    );
    check(
        Detector,
        Format::Auto,
        "CUSTOM",
        "📦 Партии [[LOT-13579]], [[LOT-24680]] и снова [[LOT-13579]].",
    );
}

#[test]
fn keeps_longer_words_short_numbers_and_non_ascii_digits() {
    for case in [
        "",
        "LOT-1234 LOT-123456",
        "яLOT-13579 LOT-13579_x",
        "LOT-１２３４５",
        "LOT-13579\u{0301}",
    ] {
        check(Detector, Format::Auto, "CUSTOM", case);
    }
}
