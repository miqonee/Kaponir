//! Domain targets discovered in text use the same scoped list as the domain editor.
use crate::State;
use kaponir_core::{
    Scope,
    rules::{CorpSection, Rule},
};

// Callers hold State::rule_changes. A duplicate never acquires ownership of an existing domain.
pub(crate) fn change(
    st: &State,
    scope: Scope,
    domain: &str,
    id: &str,
    add: bool,
) -> anyhow::Result<bool> {
    let ctl = st
        .control
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("read_only"))?;
    let Some((revision, corp)) = plan(ctl, scope, domain, id, add)? else {
        return Ok(false);
    };
    st.replace_engine(ctl.set_managed_domains(scope, &corp, &revision)?);
    Ok(true)
}

pub(super) fn plan(
    ctl: &dyn crate::RuleReader,
    scope: Scope,
    domain: &str,
    id: &str,
    add: bool,
) -> anyhow::Result<Option<(String, kaponir_core::rules::CorpSection)>> {
    let mut file = crate::decisions::scope_file(ctl, scope)?;
    let revision = crate::RuleSet::file_revision(&file)?;
    if add {
        if !insert(&mut file.corp, &file.rules, domain, id) {
            return Ok(None);
        }
    } else if !remove(&mut file.corp, domain, id)? {
        return Ok(None);
    }
    Ok(Some((revision, file.corp)))
}

pub(crate) fn insert(corp: &mut CorpSection, rules: &[Rule], domain: &str, id: &str) -> bool {
    if corp
        .domains
        .iter()
        .map(String::as_str)
        .chain(rules.iter().filter_map(|r| r.domain_host()))
        .any(|host| host.trim_matches('.').eq_ignore_ascii_case(domain))
    {
        return false;
    }
    corp.domains.push(domain.to_owned());
    corp.domain_rule_ids.insert(domain.into(), id.into());
    true
}

pub(crate) fn remove(corp: &mut CorpSection, domain: &str, id: &str) -> anyhow::Result<bool> {
    if !corp.domains.iter().any(|d| d == domain) {
        return Ok(false);
    }
    anyhow::ensure!(
        corp.domain_rule_ids
            .get(domain)
            .is_some_and(|owner| owner == id),
        "rule_was_edited"
    );
    corp.domains.retain(|d| d != domain);
    corp.domain_rule_ids.remove(domain);
    Ok(true)
}
