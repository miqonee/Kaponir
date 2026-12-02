//! Domain targets discovered in text use the same scoped list as the domain editor.
use crate::State;
use kaponir_core::Scope;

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
    let set = ctl
        .rules()?
        .into_iter()
        .find(|s| s.scope == scope)
        .unwrap_or_else(|| crate::RuleSet {
            scope,
            location: String::new(),
            file: Default::default(),
        });
    let revision = set.revision()?;
    let mut corp = set.file.corp;
    if add {
        if corp
            .domains
            .iter()
            .map(String::as_str)
            .chain(set.file.rules.iter().filter_map(|r| r.domain_host()))
            .any(|host| host.trim_matches('.').eq_ignore_ascii_case(domain))
        {
            return Ok(false);
        }
        corp.domains.push(domain.to_owned());
        corp.domain_rule_ids.insert(domain.into(), id.into());
    } else {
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
    }
    st.replace_engine(ctl.set_managed_domains(scope, &corp, &revision)?);
    Ok(true)
}
