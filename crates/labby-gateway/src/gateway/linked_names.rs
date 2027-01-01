//! Which name this Labby uses for each namespace behind a linked Labby.
//!
//! A namespace keeps the name it has there. When that name is taken here it is
//! reached as `<link>.<namespace>`, a form that always works:
//!
//! - A configured upstream has its name, even while it is disabled, and so does
//!   Labby itself (`labby`, `state`, ...). What a name means never depends on
//!   whether the local server happens to be up.
//! - Two links with the same namespace: neither gets the bare name. Labby does
//!   not guess which one a call meant. A link keeps its claim while it is down.
//! - `<link>.<namespace>` belongs to that link alone. A namespace that is itself
//!   called so behind another link is shown under that other link.

use std::collections::{BTreeMap, BTreeSet};

use labby_codemode::namespace_alias_key;

/// Names that Labby itself answers to in Code Mode.
fn reserved() -> impl Iterator<Item = &'static str> {
    labby_codemode::LOCAL_PROVIDER_NAMESPACES
        .iter()
        .copied()
        .chain([
            super::code_mode::native::NATIVE_NAMESPACE,
            crate::core_provider::CORE_PROVIDER_NAMESPACE,
            "codemode",
            "lab",
            "snippet",
        ])
}

/// The form of a namespace's name that never clashes.
pub(crate) fn qualified(link: &str, namespace: &str) -> String {
    format!("{link}.{namespace}")
}

/// The configured upstream whose `<link>.` starts NAME; the longest one, since
/// a configured name can have a dot itself.
pub(crate) fn leading_link<'a>(
    configured: impl IntoIterator<Item = &'a str>,
    name: &str,
) -> Option<&'a str> {
    let starts = name
        .match_indices('.')
        .map(|(end, _)| namespace_alias_key(&name[..end]))
        .collect::<BTreeSet<_>>();
    configured
        .into_iter()
        .filter(|link| starts.contains(&namespace_alias_key(link)))
        .max_by_key(|link| link.len())
}

/// Name every namespace in LINKS (link, then the namespaces behind it), given
/// the CONFIGURED upstream names. WAITING are links that have yet to say what is
/// behind them; until then only their own namespaces can have a bare name. The
/// result is keyed by link and namespace. A namespace whose both forms are taken
/// has no name and is left out.
pub(crate) fn public_names(
    configured: &[&str],
    links: &BTreeMap<String, Vec<String>>,
    waiting: &BTreeSet<&str>,
) -> BTreeMap<(String, String), String> {
    let taken = configured
        .iter()
        .map(|name| namespace_alias_key(name))
        .chain(reserved().map(namespace_alias_key))
        .collect::<BTreeSet<String>>();
    let qualified_forms = links
        .iter()
        .flat_map(|(link, namespaces)| {
            namespaces
                .iter()
                .map(|namespace| namespace_alias_key(&qualified(link, namespace)))
        })
        .collect::<BTreeSet<String>>();
    let mut claims = BTreeMap::<String, BTreeSet<&str>>::new();
    for (link, namespaces) in links {
        for namespace in namespaces {
            claims
                .entry(namespace_alias_key(namespace))
                .or_default()
                .insert(link);
        }
    }
    let mut names = BTreeMap::new();
    for (link, namespaces) in links {
        for namespace in namespaces {
            let key = namespace_alias_key(namespace);
            let bare = !taken.contains(&key)
                && !qualified_forms.contains(&key)
                && leading_link(configured.iter().copied(), namespace).is_none()
                && waiting.iter().all(|other| other == link)
                && !namespace
                    .starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
                && claims.get(&key).is_some_and(|links| links.len() == 1);
            let name = if bare {
                namespace.clone()
            } else {
                let name = qualified(link, namespace);
                if taken.contains(&namespace_alias_key(&name))
                    || leading_link(configured.iter().copied(), &name)
                        .is_some_and(|owner| owner != link)
                {
                    continue;
                }
                name
            };
            names.insert((link.clone(), namespace.clone()), name);
        }
    }
    names
}

#[cfg(test)]
#[path = "linked_names_tests.rs"]
mod tests;
