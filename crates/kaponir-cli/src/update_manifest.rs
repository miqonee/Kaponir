//! Operator-invoked discovery of signed Community releases. Release notes are
//! display-only. The attested manifest authorizes the binaries and image digests.
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Response, Url};
use ring::{digest, signature};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const RELEASES_API: &str = "https://api.github.com/repos/miqonee/Kaponir/releases";
const LATEST_PAGE: &str = "https://github.com/miqonee/Kaponir/releases/latest";
const TAG_PREFIX: &str = "https://github.com/miqonee/Kaponir/releases/tag/v";
const DOWNLOAD_BASE: &str = "https://github.com/miqonee/Kaponir/releases/download";
const MANIFEST_NAME: &str = "kaponir-update.json";
const SIGNATURE_NAME: &str = "kaponir-update.json.sig";
const API_LIMIT: usize = 1024 * 1024;
const MANIFEST_LIMIT: usize = 64 * 1024;
pub(crate) const MAX_BINARY_BYTES: u64 = 128 * 1024 * 1024;
const SIGNATURE_BYTES: usize = 64;
const DISPLAY_CHARS: usize = 24_000;

#[derive(Debug)]
pub struct AvailableUpdate {
    pub manifest: Manifest,
    /// Bounded, **unsigned** GitHub release notes. Do not execute or render as HTML.
    pub changelog: Option<String>,
}

#[derive(Default)]
pub(crate) struct ReleaseDiscovery {
    pub update: Option<AvailableUpdate>,
    /// Set only for the exact, currently installed release. An empty body
    /// means GitHub has a release but no notes, not a failed metadata request.
    pub installed_notes: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    schema: u32,
    pub version: String,
    pub git_sha: String,
    pub data_compat: u32,
    pub binaries: Vec<BinaryAsset>,
    pub images: Images,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BinaryAsset {
    pub os: String,
    pub arch: String,
    url: String,
    sha256: String,
    size: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Images {
    pub proxy: String,
    pub worker: String,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    // Presentation is optional and never participates in release identity
    // or signature checks. Unexpected body types can't block discovery.
    #[serde(default)]
    body: Value,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

pub const COMMUNITY_PUBLIC_KEY: &str =
    include_str!("../../../deploy/community-trust/community-ed25519.hex");

/// Never derive the verification key from the release itself.
pub fn parse_trust_key(key_hex: &str) -> Result<[u8; 32]> {
    lower_hex::<32>(key_hex).context("invalid trusted Ed25519 public key")
}

async fn release_metadata(client: &Client, path: &str) -> Result<Option<GitHubRelease>> {
    let response = client
        .get(format!("{RELEASES_API}/{path}"))
        .timeout(if path == "latest" {
            Duration::from_secs(120)
        } else {
            Duration::from_secs(8)
        })
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    if matches!(response.status().as_u16(), 403 | 429) {
        return Ok(None);
    }
    let release_bytes =
        bounded_body(check_response(response, path == "latest")?, API_LIMIT).await?;
    let release: GitHubRelease =
        serde_json::from_slice(&release_bytes).context("invalid GitHub release response")?;
    Ok(Some(release))
}

async fn latest_public_version(client: &Client) -> Result<String> {
    let response = client
        .head(LATEST_PAGE)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    ensure!(
        response.status().is_redirection(),
        "GitHub did not redirect to a stable release"
    );
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .context("missing latest release redirect")?
        .to_str()?;
    let version = location
        .strip_prefix(TAG_PREFIX)
        .context("unexpected latest release redirect")?;
    Ok(version.to_owned())
}

#[derive(Clone, Copy)]
pub enum ReleaseTrust {
    GitHub,
    Ed25519([u8; 32]),
}

impl ReleaseTrust {
    fn for_version(self, version: &[u64; 3]) -> Result<Self> {
        if matches!(self, Self::GitHub) && *version == [1, 0, 4] {
            return Ok(Self::Ed25519(parse_trust_key(COMMUNITY_PUBLIC_KEY.trim())?));
        }
        Ok(self)
    }

    fn proof_asset(self) -> (&'static str, usize) {
        match self {
            Self::GitHub => ("kaponir-update.json.sigstore.json", 256 * 1024),
            Self::Ed25519(_) => (SIGNATURE_NAME, SIGNATURE_BYTES),
        }
    }

    async fn fetch(
        self,
        manifest_url: Url,
        proof_url: Url,
        version: &[u64; 3],
    ) -> Result<Manifest> {
        let client = client()?;
        let bytes = bounded_body(get_asset(&client, manifest_url).await?, MANIFEST_LIMIT).await?;
        let proof =
            bounded_body(get_asset(&client, proof_url).await?, self.proof_asset().1).await?;
        match self {
            Self::Ed25519(key) => verify_manifest(&key, &bytes, &proof, version),
            Self::GitHub => {
                let manifest = parse_manifest(&bytes, version)?;
                crate::update_attestation::verify(
                    &bytes,
                    &proof,
                    &manifest.version,
                    &manifest.git_sha,
                )
                .await?;
                Ok(manifest)
            }
        }
    }
}

pub async fn discover(trust: &ReleaseTrust, installed: &str) -> Result<Option<AvailableUpdate>> {
    Ok(discover_release(trust, installed, false).await?.update)
}

pub(crate) async fn discover_release(
    trust: &ReleaseTrust,
    installed: &str,
    want_installed_notes: bool,
) -> Result<ReleaseDiscovery> {
    let installed_version = parse_version(installed).context("invalid installed version")?;
    let client = client()?;
    let Some(release) = release_metadata(&client, "latest").await? else {
        // GitHub's public latest link still resolves when the shared REST quota is exhausted.
        let version = latest_public_version(&client).await?;
        if parse_version(&version).context("invalid stable release tag")? <= installed_version {
            return Ok(ReleaseDiscovery::default());
        }
        return Ok(ReleaseDiscovery {
            update: Some(AvailableUpdate {
                manifest: installed_release(trust, &version).await?,
                changelog: None,
            }),
            installed_notes: None,
        });
    };
    let Some(version) = newer_release(&release, &installed_version)? else {
        let installed_notes = if want_installed_notes {
            if release.tag_name.strip_prefix('v') == Some(installed) {
                notes_for_tag(&release, installed)
            } else {
                // Latest can point to an earlier release. Never show that
                // release's notes as if they described this installation.
                release_metadata(&client, &format!("tags/v{installed}"))
                    .await
                    .ok()
                    .flatten()
                    .and_then(|exact| notes_for_tag(&exact, installed))
            }
        } else {
            None
        };
        return Ok(ReleaseDiscovery {
            installed_notes,
            ..ReleaseDiscovery::default()
        });
    };
    let policy = trust.for_version(&version)?;
    let manifest = policy
        .fetch(
            metadata_url(&release, MANIFEST_NAME)?,
            metadata_url(&release, policy.proof_asset().0)?,
            &version,
        )
        .await?;
    let changelog = notes_for_tag(&release, &manifest.version);
    Ok(ReleaseDiscovery {
        update: Some(AvailableUpdate {
            manifest,
            changelog,
        }),
        installed_notes: None,
    })
}

fn notes_for_tag(release: &GitHubRelease, version: &str) -> Option<String> {
    if release.draft || release.prerelease || release.tag_name.strip_prefix('v') != Some(version) {
        return None;
    }
    match &release.body {
        Value::String(body) => Some(display_notes(body)),
        Value::Null => Some(String::new()),
        _ => None,
    }
}

/// An upgrade re-verifies both the installed release and its replacement.
pub async fn installed_release(trust: &ReleaseTrust, version: &str) -> Result<Manifest> {
    let canonical = parse_version(version).context("invalid installed release version")?;
    let base = format!("{DOWNLOAD_BASE}/v{version}");
    let policy = trust.for_version(&canonical)?;
    policy
        .fetch(
            Url::parse(&format!("{base}/{MANIFEST_NAME}"))?,
            Url::parse(&format!("{base}/{}", policy.proof_asset().0))?,
            &canonical,
        )
        .await
}

#[cfg(target_os = "linux")]
pub fn verify_binary_file(asset: &BinaryAsset, file: &mut std::fs::File) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};

    ensure!(
        (1..=MAX_BINARY_BYTES).contains(&asset.size) && file.metadata()?.len() == asset.size,
        "binary size does not match the signed release"
    );
    file.seek(SeekFrom::Start(0))?;
    let expected = lower_hex::<32>(&asset.sha256).context("invalid binary checksum")?;
    let mut state = BinaryVerifier::new(expected, asset.size);
    let mut bytes = file.take(asset.size + 1);
    let mut chunk = [0; 32 * 1024];
    loop {
        let count = bytes.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        state.accept(&chunk[..count])?;
    }
    state.finish()
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn test_asset(bytes: &[u8]) -> BinaryAsset {
    BinaryAsset {
        os: "linux".into(),
        arch: "fixture".into(),
        url: String::new(),
        sha256: digest::digest(&digest::SHA256, bytes)
            .as_ref()
            .iter()
            .map(|&b| format!("{b:02x}"))
            .collect(),
        size: bytes.len() as u64,
    }
}

pub async fn download_binary(asset: &BinaryAsset, destination: &Path) -> Result<()> {
    // All callers get this value from a verified Manifest through discover().
    // Check bounds again to keep transport safe if code paths change later.
    ensure!(
        (1..=MAX_BINARY_BYTES).contains(&asset.size),
        "invalid binary size"
    );
    let expected = lower_hex::<32>(&asset.sha256).context("invalid binary checksum")?;
    let url = Url::parse(&asset.url)?;
    ensure!(
        is_https_host(&url, "github.com")
            && url.query().is_none()
            && url
                .path()
                .starts_with("/miqonee/Kaponir/releases/download/"),
        "unexpected binary asset URL"
    );
    let client = client()?;
    let mut response = get_asset(&client, url).await?;
    if let Some(size) = response.content_length() {
        ensure!(
            size == asset.size,
            "binary Content-Length differs from signed size"
        );
    }

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // An unverified download is never executable.
        options.mode(0o600);
    }
    let mut out = options
        .open(destination)
        .context("could not create the binary staging file")?;
    let result = async {
        let mut state = BinaryVerifier::new(expected, asset.size);
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            state.accept(&chunk)?;
            out.write_all(&chunk)
                .context("could not write binary staging file")?;
        }
        state.finish()?;
        out.sync_all()
            .context("could not sync binary staging file")?;
        Ok(())
    }
    .await;
    drop(out);
    if result.is_err() {
        // Destination is in a caller-owned private staging directory.
        let _ = std::fs::remove_file(destination);
    }
    result
}

struct BinaryVerifier {
    hash: digest::Context,
    expected: [u8; 32],
    size: u64,
    received: u64,
}

impl BinaryVerifier {
    fn new(expected: [u8; 32], size: u64) -> Self {
        Self {
            hash: digest::Context::new(&digest::SHA256),
            expected,
            size,
            received: 0,
        }
    }

    fn accept(&mut self, data: &[u8]) -> Result<()> {
        self.received = self
            .received
            .checked_add(data.len() as u64)
            .context("binary size overflow")?;
        ensure!(self.received <= self.size, "binary exceeds signed size");
        self.hash.update(data);
        Ok(())
    }

    fn finish(self) -> Result<()> {
        ensure!(
            self.received == self.size,
            "binary is shorter than signed size"
        );
        ensure!(
            self.hash.finish().as_ref() == self.expected,
            "binary SHA-256 mismatch"
        );
        Ok(())
    }
}

fn client() -> Result<Client> {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent("kaponir-community-updater")
        .build()
        .context("cannot initialize release client")
}

async fn get_asset(client: &Client, url: Url) -> Result<Response> {
    ensure!(
        is_https_host(&url, "github.com")
            && url.query().is_none()
            && url
                .path()
                .starts_with("/miqonee/Kaponir/releases/download/"),
        "unexpected GitHub update URL"
    );
    let mut res = client
        .get(url)
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    if res.status().is_redirection() {
        let target = res
            .headers()
            .get(reqwest::header::LOCATION)
            .context("release asset redirect missing Location")?
            .to_str()
            .context("invalid release asset Location")?;
        let target = cdn_target(target)?;
        res = client
            .get(target)
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
    }
    check_response(res, false)
}

fn check_response(res: Response, release_lookup: bool) -> Result<Response> {
    if let Some(message) = update_http_error(res.status().as_u16(), release_lookup) {
        bail!("{message}");
    }
    if let Some(encoding) = res.headers().get(reqwest::header::CONTENT_ENCODING) {
        ensure!(
            encoding.as_bytes().eq_ignore_ascii_case(b"identity"),
            "unexpected update response encoding"
        );
    }
    Ok(res)
}

fn update_http_error(status: u16, release_lookup: bool) -> Option<String> {
    match (status, release_lookup) {
        (200, _) => None,
        (404, true) => Some(
            "no accessible stable Community release (GitHub HTTP 404); nothing was installed"
                .into(),
        ),
        _ => Some(format!("GitHub update request failed (HTTP {status})")),
    }
}

fn cdn_target(target: &str) -> Result<Url> {
    let url = Url::parse(target).context("invalid absolute release asset redirect")?;
    ensure!(
        is_https_host(&url, "release-assets.githubusercontent.com")
            && url.path().starts_with("/github-production-release-asset"),
        "unexpected release asset redirect target"
    );
    Ok(url)
}

fn is_https_host(url: &Url, host: &str) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some(host)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

async fn bounded_body(mut response: Response, max: usize) -> Result<Vec<u8>> {
    if let Some(size) = response.content_length() {
        ensure!(size <= max as u64, "update response exceeds size limit");
    }
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            chunk.len() <= max - out.len(),
            "update response exceeds size limit"
        );
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn metadata_url(release: &GitHubRelease, name: &str) -> Result<Url> {
    let mut matches = release.assets.iter().filter(|a| a.name == name);
    let asset = matches
        .next()
        .with_context(|| format!("release is missing {name}"))?;
    ensure!(matches.next().is_none(), "multiple {name} assets");
    let expected = format!("{DOWNLOAD_BASE}/{}/{name}", release.tag_name);
    ensure!(
        asset.browser_download_url == expected,
        "unexpected metadata asset URL"
    );
    Ok(Url::parse(&expected)?)
}

fn newer_release(release: &GitHubRelease, installed: &[u64; 3]) -> Result<Option<[u64; 3]>> {
    ensure!(
        !release.draft && !release.prerelease,
        "refusing draft or prerelease"
    );
    let tag = release
        .tag_name
        .strip_prefix('v')
        .context("release tag must start with v")?;
    let version = parse_version(tag).context("invalid stable release tag")?;
    Ok((version > *installed).then_some(version))
}

pub fn parse_version(text: &str) -> Result<[u64; 3]> {
    let mut parts = text.split('.');
    let mut version = [0; 3];
    for component in &mut version {
        let part = parts.next().context("expected stable X.Y.Z version")?;
        ensure!(
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0')),
            "expected canonical stable X.Y.Z version"
        );
        *component = part.parse().context("version component exceeds range")?;
    }
    ensure!(parts.next().is_none(), "expected stable X.Y.Z version");
    Ok(version)
}

fn verify_manifest(
    key: &[u8; 32],
    bytes: &[u8],
    sig: &[u8],
    tag_version: &[u64; 3],
) -> Result<Manifest> {
    ensure!(bytes.len() <= MANIFEST_LIMIT, "manifest exceeds size limit");
    ensure!(
        sig.len() == SIGNATURE_BYTES,
        "invalid manifest signature length"
    );
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(bytes, sig)
        .map_err(|_| anyhow::anyhow!("manifest signature verification failed"))?;
    parse_manifest(bytes, tag_version)
}

fn parse_manifest(bytes: &[u8], tag_version: &[u64; 3]) -> Result<Manifest> {
    ensure!(bytes.len() <= MANIFEST_LIMIT, "manifest exceeds size limit");
    let manifest: Manifest =
        serde_json::from_slice(bytes).context("invalid signed update manifest")?;
    ensure!(manifest.schema == 1, "unsupported update manifest schema");
    ensure!(
        parse_version(&manifest.version)? == *tag_version,
        "manifest version does not match release tag"
    );
    lower_hex::<20>(&manifest.git_sha).context("invalid manifest commit SHA")?;
    ensure!(
        manifest.data_compat > 0,
        "invalid manifest data compatibility"
    );
    ensure!(
        (1..=2).contains(&manifest.binaries.len()),
        "invalid Linux binary asset count"
    );

    let mut targets = BTreeSet::new();
    for asset in &manifest.binaries {
        ensure!(
            asset.os == "linux" && matches!(asset.arch.as_str(), "amd64" | "arm64"),
            "unsupported binary target in manifest"
        );
        ensure!(
            targets.insert(asset.arch.as_str()),
            "duplicate binary target in manifest"
        );
        let expected = format!(
            "{DOWNLOAD_BASE}/v{}/kaponir-linux-{}",
            manifest.version, asset.arch
        );
        ensure!(
            asset.url == expected,
            "unexpected binary asset URL in manifest"
        );
        lower_hex::<32>(&asset.sha256).context("invalid binary checksum")?;
        ensure!(
            (1..=MAX_BINARY_BYTES).contains(&asset.size),
            "invalid binary size"
        );
    }

    verify_image(
        &manifest.images.proxy,
        "ghcr.io/miqonee/kaponir-proxy@sha256:",
    )?;
    verify_image(
        &manifest.images.worker,
        "ghcr.io/miqonee/kaponir-worker@sha256:",
    )?;
    Ok(manifest)
}

fn verify_image(value: &str, expected_prefix: &str) -> Result<()> {
    let digest = value
        .strip_prefix(expected_prefix)
        .context("unexpected OCI image repository")?;
    lower_hex::<32>(digest).context("invalid OCI image digest")?;
    Ok(())
}

fn lower_hex<const N: usize>(text: &str) -> Result<[u8; N]> {
    fn nibble(byte: u8) -> Result<u8> {
        Ok(match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => bail!("expected lowercase hexadecimal"),
        })
    }

    ensure!(text.len() == N * 2, "incorrect hex length");
    let mut bytes = [0; N];
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (out, pair) in bytes.iter_mut().zip(pairs) {
        *out = nibble(pair[0])? * 16 + nibble(pair[1])?;
    }
    Ok(bytes)
}

fn display_notes(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            ch == '\n'
                || (!ch.is_control()
                    && !matches!(ch,
                        '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}'
                        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                    ))
        })
        .take(DISPLAY_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn official_releases_require_actions_evidence_after_the_archived_release() {
        let policy = ReleaseTrust::GitHub;
        assert_eq!(
            policy.for_version(&[1, 0, 4]).unwrap().proof_asset().0,
            SIGNATURE_NAME
        );
        assert_eq!(
            policy.for_version(&[1, 0, 5]).unwrap().proof_asset().0,
            "kaponir-update.json.sigstore.json"
        );
        assert_eq!(
            policy.for_version(&[2, 0, 0]).unwrap().proof_asset().0,
            "kaponir-update.json.sigstore.json"
        );
    }

    #[test]
    fn display_notes_match_only_the_exact_published_tag_and_preserve_the_size_limit() {
        let mut release = GitHubRelease {
            tag_name: "v1.2.3".into(),
            draft: false,
            prerelease: false,
            body: json!("## Изменения\r\n- <em>обычный текст</em>\u{202e}"),
            assets: Vec::new(),
        };
        assert_eq!(
            notes_for_tag(&release, "1.2.3").as_deref(),
            Some("## Изменения\n- <em>обычный текст</em>")
        );
        assert_eq!(notes_for_tag(&release, "1.2.4"), None);
        release.draft = true;
        assert_eq!(notes_for_tag(&release, "1.2.3"), None);
        release.draft = false;
        release.prerelease = true;
        assert_eq!(notes_for_tag(&release, "1.2.3"), None);
        release.prerelease = false;
        release.body = Value::Null;
        assert_eq!(notes_for_tag(&release, "1.2.3"), Some(String::new()));
        release.body = json!("я".repeat(DISPLAY_CHARS + 10));
        assert_eq!(
            notes_for_tag(&release, "1.2.3").unwrap().chars().count(),
            DISPLAY_CHARS
        );
        let unexpected: GitHubRelease = serde_json::from_value(json!({
            "tag_name": "v1.2.3", "draft":false, "prerelease":false, "assets":[],
            "body":{"unexpected":true},
        }))
        .unwrap();
        assert_eq!(
            newer_release(&unexpected, &[1, 2, 2]).unwrap(),
            Some([1, 2, 3])
        );
        assert_eq!(notes_for_tag(&unexpected, "1.2.3"), None);
    }

    #[test]
    fn old_manifest_without_a_valid_signature_cannot_be_authorized() {
        let bytes = serde_json::to_vec(&fixture()).unwrap();
        assert!(verify_manifest(&[0; 32], &bytes, &[0; 64], &[1, 2, 3]).is_err());
        assert!(verify_manifest(&[0; 32], &bytes, &[], &[1, 2, 3]).is_err());
    }

    #[test]
    fn missing_latest_release_is_distinct_from_a_missing_asset_or_access_denial() {
        assert_eq!(update_http_error(200, true), None);
        assert_eq!(
            update_http_error(404, true).as_deref(),
            Some("no accessible stable Community release (GitHub HTTP 404); nothing was installed")
        );
        assert_eq!(
            update_http_error(404, false).as_deref(),
            Some("GitHub update request failed (HTTP 404)")
        );
        assert_eq!(
            update_http_error(403, true).as_deref(),
            Some("GitHub update request failed (HTTP 403)")
        );
    }

    #[test]
    fn malformed_trust_key_is_rejected_by_the_local_parser() {
        assert_eq!(parse_trust_key(&"ab".repeat(32)).unwrap(), [0xab; 32]);
        for invalid in ["", &"ab".repeat(31), &"AB".repeat(32), &"gg".repeat(32)] {
            assert!(parse_trust_key(invalid).is_err());
        }
    }
    use serde_json::json;

    fn fixture() -> serde_json::Value {
        json!({
            "schema": 1,
            "version": "1.2.3",
            "git_sha": "a".repeat(40),
            "data_compat": 1,
            "binaries": [{
                "os": "linux",
                "arch": "amd64",
                "url": format!("{DOWNLOAD_BASE}/v1.2.3/kaponir-linux-amd64"),
                "sha256": "b".repeat(64),
                "size": 3,
            }],
            "images": {
                "proxy": format!("ghcr.io/miqonee/kaponir-proxy@sha256:{}", "c".repeat(64)),
                "worker": format!("ghcr.io/miqonee/kaponir-worker@sha256:{}", "d".repeat(64)),
            }
        })
    }

    fn sign(value: &serde_json::Value) -> ([u8; 32], Vec<u8>, Vec<u8>) {
        let bytes = serde_json::to_vec(value).unwrap();
        let signer = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let pubkey = signer.public_key().as_ref().try_into().unwrap();
        let sig = signer.sign(&bytes).as_ref().to_vec();
        (pubkey, bytes, sig)
    }

    fn verify(value: &serde_json::Value) -> Result<Manifest> {
        let (key, bytes, sig) = sign(value);
        verify_manifest(&key, &bytes, &sig, &[1, 2, 3])
    }

    #[test]
    fn bundled_key_verifies_the_published_community_release() {
        let key = parse_trust_key(COMMUNITY_PUBLIC_KEY.trim()).unwrap();
        let m = verify_manifest(
            &key,
            include_bytes!("../../../deploy/community-trust/v1.0.4.json"),
            include_bytes!("../../../deploy/community-trust/v1.0.4.sig"),
            &[1, 0, 4],
        )
        .unwrap();
        assert_eq!(m.version, "1.0.4");
    }

    #[test]
    fn exact_signature_and_trusted_key_are_required() {
        let (key, mut bytes, sig) = sign(&fixture());
        let tag = [1, 2, 3];
        assert!(verify_manifest(&key, &bytes, &sig, &tag).is_ok());
        assert!(verify_manifest(&[3; 32], &bytes, &sig, &tag).is_err());
        assert!(verify_manifest(&key, &bytes, &sig[..63], &tag).is_err());
        bytes.push(b' ');
        assert!(verify_manifest(&key, &bytes, &sig, &tag).is_err());
    }

    #[test]
    fn invalid_but_validly_signed_metadata_is_refused() {
        for version in [
            "1.2.2",
            "1.2.4",
            "1.2.3-rc.1",
            "1.2.3+build",
            "v1.2.3",
            "01.2.3",
        ] {
            let mut value = fixture();
            value["version"] = json!(version);
            assert!(verify(&value).is_err(), "{version}");
        }
        for (field, invalid) in [
            (
                "url",
                json!(format!("{DOWNLOAD_BASE}/v1.2.3/kaponir-linux-amd64?other")),
            ),
            (
                "url",
                json!("https://github.com.evil.example/kaponir-linux-amd64"),
            ),
            ("size", json!(MAX_BINARY_BYTES + 1)),
            ("size", json!(0)),
            ("os", json!("windows")),
            ("arch", json!("x86_64")),
            ("sha256", json!("B".repeat(64))),
        ] {
            let mut value = fixture();
            value["binaries"][0][field] = invalid;
            assert!(verify(&value).is_err(), "{field}");
        }
        let mut value = fixture();
        value["images"]["proxy"] = json!("ghcr.io/miqonee/kaponir-proxy:latest");
        assert!(verify(&value).is_err());
        let mut value = fixture();
        value["binaries"] = json!([value["binaries"][0].clone(), value["binaries"][0].clone()]);
        assert!(verify(&value).is_err());
    }

    #[test]
    fn no_equal_or_rollback_release_is_discovered() {
        let mut release = GitHubRelease {
            tag_name: "v1.2.3".into(),
            draft: false,
            prerelease: false,
            body: Value::Null,
            assets: vec![],
        };
        assert_eq!(newer_release(&release, &[1, 2, 4]).unwrap(), None);
        assert_eq!(newer_release(&release, &[1, 2, 3]).unwrap(), None);
        assert_eq!(
            newer_release(&release, &[1, 2, 2]).unwrap(),
            Some([1, 2, 3])
        );
        release.prerelease = true;
        assert!(newer_release(&release, &[1, 2, 2]).is_err());
    }

    #[test]
    fn only_expected_release_asset_redirect_and_sanitized_notes() {
        assert!(
            cdn_target(
                "https://release-assets.githubusercontent.com/github-production-release-asset/a?x=1"
            )
            .is_ok()
        );
        for url in [
            "https://release-assets.githubusercontent.com.evil.example/github-production-release-asset/a",
            "http://release-assets.githubusercontent.com/github-production-release-asset/a",
            "https://x@release-assets.githubusercontent.com/github-production-release-asset/a",
            "https://release-assets.githubusercontent.com:8443/github-production-release-asset/a",
            "https://release-assets.githubusercontent.com/unexpected/a",
            "//release-assets.githubusercontent.com/github-production-release-asset/a",
        ] {
            assert!(cdn_target(url).is_err(), "{url}");
        }
        assert_eq!(
            display_notes("line\u{001b}[0m\r\n\u{202e}next"),
            "line[0m\nnext"
        );
    }

    #[test]
    fn streamed_binary_must_match_size_and_digest() {
        let good = digest::digest(&digest::SHA256, b"abc");
        let expected: [u8; 32] = good.as_ref().try_into().unwrap();
        let mut state = BinaryVerifier::new(expected, 3);
        assert!(state.accept(b"a").is_ok());
        assert!(state.accept(b"bc").is_ok());
        assert!(state.finish().is_ok());
        let mut state = BinaryVerifier::new(expected, 3);
        assert!(state.accept(b"abcd").is_err());
        let mut state = BinaryVerifier::new(expected, 3);
        assert!(state.accept(b"ab").is_ok());
        assert!(state.finish().is_err());
        let mut state = BinaryVerifier::new(expected, 3);
        assert!(state.accept(b"abd").is_ok());
        assert!(state.finish().is_err());
    }
}
