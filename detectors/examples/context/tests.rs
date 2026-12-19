use super::Detector;
use crate::support::check;
use kaponir_core::Format;

#[test]
fn masks_only_the_value_even_if_a_public_field_contains_the_same_code() {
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
}

#[test]
fn keeps_unrelated_keys_and_incomplete_values() {
    for case in [
        "version=REQ-4821",
        "old_ticket=REQ-4821 no-ticket=REQ-4821",
        "ticket=\nREQ-4821",
        "ticket=REQ-12345",
    ] {
        check(Detector, Format::Auto, "CUSTOM", case);
    }
}
