//! Shared matching and scoped rule operations. No dependency on HTTP review handlers.
pub(crate) mod coverage;
pub(crate) mod domains;
pub(crate) mod path_prefixes;

use crate::RuleReader;
use kaponir_core::Scope;

pub(crate) fn random_id() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!(e))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

pub fn scope_file(
    ctl: &dyn RuleReader,
    scope: Scope,
) -> anyhow::Result<kaponir_core::rules::RuleFile> {
    Ok(ctl
        .rules()?
        .into_iter()
        .find(|set| set.scope == scope)
        .map(|set| set.file)
        .unwrap_or_default())
}

pub(crate) fn active_rules(
    st: &crate::State,
) -> anyhow::Result<std::sync::Arc<coverage::ActiveRules>> {
    st.review_cache.rules(
        st.control
            .as_ref()
            .map(|ctl| ctl.rules())
            .transpose()?
            .unwrap_or_default(),
        st.engine().codec(),
    )
}

/// Include identifiers already present in findings and labelled datasets.
pub(crate) fn supported_kinds() -> impl Iterator<Item = &'static str> {
    kaponir_core::kinds::STANDARD.iter().copied().chain(["ID"])
}
