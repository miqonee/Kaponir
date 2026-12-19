use super::Detector;
use crate::support::check;
use kaponir_core::{Format, Recognizer};

#[test]
fn masks_only_the_value_even_if_a_public_field_contains_the_same_code() {
    assert_eq!(Detector.id(), "example-ticket");
    check(
        Detector,
        Format::Auto,
        "CUSTOM",
        "ticket=[[REQ-4821]] version=REQ-4821",
    );
    check(
        Detector,
        Format::Auto,
        "CUSTOM",
        "Сводка\nticket = [[REQ-1234]]\tticket=[[REQ-5678]]",
    );
    check(
        Detector,
        Format::Auto,
        "CUSTOM",
        "🧾\r\nticket    =\t[[REQ-0042]] version=REQ-0042 ticket=[[REQ-0042]]。",
    );
}

#[test]
fn keeps_unrelated_keys_and_incomplete_values() {
    for case in [
        "",
        "version=REQ-4821",
        "old_ticket=REQ-4821 no-ticket=REQ-4821",
        "ticket=\nREQ-4821",
        "ticket=REQ-12345",
        "ticket     =REQ-1234",
        "ticket=REQ-1234я",
        "ticket=\0REQ-1234",
    ] {
        check(Detector, Format::Auto, "CUSTOM", case);
    }
}
