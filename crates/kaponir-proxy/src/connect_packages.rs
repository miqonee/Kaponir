//! Only public, release-pinned files. These handlers never read the host's
//! filesystem, accept a filename or render credentials into a package.
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

#[derive(Serialize)]
struct Package {
    filename: &'static str,
    sha256: &'static str,
    #[serde(skip)]
    mime: &'static str,
    #[serde(skip)]
    bytes: &'static [u8],
}

const CHROMIUM: Package = Package {
    filename: env!("KAPONIR_CONNECT_CHROMIUM_NAME"),
    sha256: env!("KAPONIR_CONNECT_CHROMIUM_SHA256"),
    mime: "application/zip",
    bytes: include_bytes!("../connect-release/chromium.zip"),
};
const FIREFOX: Package = Package {
    filename: env!("KAPONIR_CONNECT_FIREFOX_NAME"),
    sha256: env!("KAPONIR_CONNECT_FIREFOX_SHA256"),
    mime: "application/zip",
    bytes: include_bytes!("../connect-release/firefox.zip"),
};
const CLI: Package = Package {
    filename: env!("KAPONIR_CONNECT_CLI_NAME"),
    sha256: env!("KAPONIR_CONNECT_CLI_SHA256"),
    mime: "application/gzip",
    bytes: include_bytes!("../connect-release/cli.tgz"),
};
const CHECKSUMS: Package = Package {
    filename: "SHA256SUMS",
    sha256: env!("KAPONIR_CONNECT_SUMS_SHA256"),
    mime: "text/plain; charset=utf-8",
    bytes: include_bytes!("../connect-release/SHA256SUMS"),
};

const HEADERS: [(header::HeaderName, &str); 3] = [
    (header::CACHE_CONTROL, "no-cache"),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::REFERRER_POLICY, "no-referrer"),
];

fn download(package: &Package) -> Response {
    (
        HEADERS,
        [(header::CONTENT_TYPE, package.mime)],
        [(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", package.filename),
        )],
        package.bytes,
    )
        .into_response()
}

pub(crate) fn routes() -> Router<crate::Shared> {
    Router::new()
        .route(
            "/ui/connect/packages.json",
            get(|| async {
                (
                    HEADERS,
                    Json(serde_json::json!({
                        "version": env!("KAPONIR_CONNECT_VERSION"),
                        "chromium": CHROMIUM,
                        "firefox": FIREFOX,
                        "cli": CLI,
                    })),
                )
            }),
        )
        .route(
            "/ui/connect/download/chromium",
            get(|| async { download(&CHROMIUM) }),
        )
        .route(
            "/ui/connect/download/firefox",
            get(|| async { download(&FIREFOX) }),
        )
        .route("/ui/connect/download/cli", get(|| async { download(&CLI) }))
        .route(
            "/ui/connect/download/checksums",
            get(|| async { download(&CHECKSUMS) }),
        )
}
