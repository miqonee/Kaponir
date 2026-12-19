use super::Detector;
use crate::support::check;
use kaponir_core::{Format, Recognizer};

#[test]
fn follows_the_header_and_preserves_utf8_tabs_and_line_endings() {
    assert_eq!(Detector.id(), "example-client-column");
    check(
        Detector,
        Format::Tsv,
        "CLIENT",
        "город\tclient_ref\tpublic\r\nОмск\t[[CL-1024]]\tCL-1024\r\nТула\t[[CL-2048]]\tверсия",
    );
    check(
        Detector,
        Format::Tsv,
        "CLIENT",
        "client_ref\tгород\n[[CL-1024]]\tОмск\n",
    );
    check(
        Detector,
        Format::Tsv,
        "CLIENT",
        "a\tclient_ref\tz\r\n\t[[CL-1111]]\t\r\n👩‍🔧\t[[CL-1111]]\tCL-1111",
    );
}

#[test]
fn rejects_wrong_formats_and_ambiguous_columns() {
    check(Detector, Format::Auto, "CLIENT", "client_ref\nCL-1024");
    for case in [
        "",
        "ref\tpublic\nCL-1024\tCL-2048",
        "client_ref\tclient_ref\nCL-1024\tCL-2048",
        "client_ref\tpublic\nCL-1024\t\"two\nlines\"",
        "client_ref\nCL-12A4\nCL-10240",
    ] {
        check(Detector, Format::Tsv, "CLIENT", case);
    }
}

#[test]
fn skips_malformed_rows_without_shifting_the_next_match() {
    check(
        Detector,
        Format::Tsv,
        "CLIENT",
        "n\tclient_ref\n1\n2\tCL-0001\textra\n3\t\n4\t[[CL-0002]]",
    );
}
