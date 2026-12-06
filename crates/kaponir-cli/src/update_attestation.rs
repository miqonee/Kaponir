//! Verify GitHub Actions' SLSA attestation before trusting a release manifest.
use anyhow::{Context, Result, ensure};
use sigstore_verify::{
    VerificationPolicy,
    trust_root::{SigstoreInstance, TrustedRoot},
    types::{Bundle, SignatureContent},
};
use std::time::Duration;

pub async fn verify(bytes: &[u8], proof: &[u8], version: &str, commit: &str) -> Result<()> {
    let bundle =
        Bundle::from_json(std::str::from_utf8(proof)?).context("invalid Sigstore bundle")?;
    let SignatureContent::DsseEnvelope(envelope) = &bundle.content else {
        anyhow::bail!("expected a GitHub build provenance attestation");
    };
    let statement: serde_json::Value = serde_json::from_slice(envelope.payload.as_bytes())?;
    ensure!(
        statement["_type"] == "https://in-toto.io/Statement/v1"
            && statement["predicateType"] == "https://slsa.dev/provenance/v1"
            && statement["subject"]
                .as_array()
                .is_some_and(|s| s.len() == 1)
            && statement["subject"][0]["name"] == "kaponir-update.json",
        "expected provenance for the Community release manifest"
    );
    let git_ref = format!("refs/tags/v{version}");
    let workflow = format!(
        "https://github.com/miqonee/Kaponir/.github/workflows/community-release.yml@{git_ref}"
    );
    let policy = VerificationPolicy::new(workflow, "https://token.actions.githubusercontent.com");
    let root = TrustedRoot::from_embedded(SigstoreInstance::PublicGood)?;
    let result = match sigstore_verify::verify(bytes, &bundle, &policy, &root) {
        Ok(result) => result,
        Err(original) => {
            // A client installed before a Fulcio or Rekor key rotation can still update.
            // The library authenticates refreshed root metadata using its built-in TUF root.
            let root = tokio::time::timeout(Duration::from_secs(20), TrustedRoot::production())
                .await
                .ok()
                .and_then(Result::ok)
                .with_context(|| format!("cannot verify GitHub release attestation: {original}"))?;
            sigstore_verify::verify(bytes, &bundle, &policy, &root)
                .context("GitHub release attestation verification failed")?
        }
    };
    let claims = &result
        .certificate()
        .context("missing GitHub signing certificate")?
        .ci_claims;
    ensure!(
        claims.source_repository_identifier.as_deref() == Some("1443350996")
            && claims.source_repository_ref.as_deref() == Some(git_ref.as_str())
            && claims.source_repository_digest.as_deref() == Some(commit)
            && claims.runner_environment.as_deref() == Some("github-hosted"),
        "attestation does not identify this repository, release tag, commit and GitHub-hosted runner"
    );
    Ok(())
}
