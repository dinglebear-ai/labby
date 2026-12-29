//! Which name this Labby uses for each namespace behind a linked Labby.
//!
//! A namespace keeps the name it has there. When that name is taken here it is
//! reached as `<link>.<namespace>`, a form that always works:
//!
//! - A configured upstream has its name, even while it is disabled, and so does
//!   Labby itself (`labby`, `state`, ...). What a name means never depends on
//!   whether the local server happens to be up.
//! - Two links with the same namespace: neither gets the bare name. Labby does
//!   not guess which one a call meant.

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

/// Name every namespace in LINKS (link, then the namespaces behind it), given
/// the CONFIGURED upstream names. The result is keyed by link and namespace. A
/// namespace whose both forms are taken has no name and is left out.
pub(crate) fn public_names<'a>(
    configured: impl IntoIterator<Item = &'a str>,
    links: &BTreeMap<String, Vec<String>>,
) -> BTreeMap<(String, String), String> {
    let taken = configured
        .into_iter()
        .map(namespace_alias_key)
        .chain(reserved().map(namespace_alias_key))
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
                && !namespace
                    .starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
                && claims.get(&key).is_some_and(|links| links.len() == 1);
            let name = if bare {
                namespace.clone()
            } else {
                let name = qualified(link, namespace);
                if taken.contains(&namespace_alias_key(&name)) {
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
