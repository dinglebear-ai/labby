//! The MCP Registry: finding servers and reading how each one runs.

use std::collections::BTreeMap;

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;

use labby_runtime::redact::is_sensitive_key;

use super::run::{Arg, Goes, Need, Run};
use super::{Item, Kind, LeftOut, REGISTRY, plain, safety, web};

const SERVERS: &str = "https://registry.modelcontextprotocol.io/v0.1/servers";
/// Most needs read from one way to run a server.
const MAX_NEEDS: usize = 64;

/// A server as the registry has it.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub(crate) item: Item,
    pub(crate) runs: Vec<Run>,
}

/// The servers for `query`, and the ones that are left out because of where they
/// lead.
///
/// The registry only looks for a text inside a server's name, in the order of
/// the names, and a hundred others can come before the maker's own. So the forms
/// a maker's own name has are asked for as well.
pub(crate) async fn search(query: &str) -> Result<(Vec<Entry>, Vec<LeftOut>), String> {
    let name = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    let mut wanted = vec![
        name.clone(),
        format!("{name}/"),
        format!("/{name}"),
        format!("com.{name}"),
    ];
    wanted.extend(
        query
            .split_whitespace()
            .filter(|word| word.chars().count() > 2)
            .map(str::to_ascii_lowercase)
            .take(4),
    );
    wanted.sort();
    wanted.dedup();
    let asked = wanted.iter().map(|search| {
        let query = [
            ("search", search.as_str()),
            ("version", "latest"),
            ("limit", "100"),
        ];
        async move { web::json(SERVERS, &query).await }
    });
    let answers = futures::future::join_all(asked).await;
    let mut why = String::new();
    let mut read = Vec::new();
    for answer in answers {
        match answer {
            Ok(answer) => read.push(answer),
            Err(reason) => why = reason,
        }
    }
    if read.is_empty() {
        return Err(why);
    }
    Ok(entries(&read))
}

/// One server by its full name.
pub(crate) async fn read(name: &str) -> Result<Option<Entry>, String> {
    let name = utf8_percent_encode(name, NON_ALPHANUMERIC);
    let url = format!("{SERVERS}/{name}/versions/latest");
    let answer = web::json(&url, &[]).await?;
    Ok(entry(&answer).and_then(Result::ok))
}

pub(super) fn entries(answers: &[Value]) -> (Vec<Entry>, Vec<LeftOut>) {
    let mut found: BTreeMap<String, Result<Entry, LeftOut>> = BTreeMap::new();
    for answer in answers {
        let servers = answer.get("servers").and_then(Value::as_array);
        for server in servers.into_iter().flatten() {
            if let Some(entry) = entry(server) {
                let name = match &entry {
                    Ok(entry) => entry.item.name.clone(),
                    Err(left) => left.name.clone(),
                };
                found.entry(name).or_insert(entry);
            }
        }
    }
    let (mut entries, mut left_out) = (Vec::new(), Vec::new());
    for entry in found.into_values() {
        match entry {
            Ok(entry) => entries.push(entry),
            Err(left) => left_out.push(left),
        }
    }
    (entries, left_out)
}

/// `None` for an entry that is withdrawn, or that no Labby can run.
fn entry(answer: &Value) -> Option<Result<Entry, LeftOut>> {
    let status = answer
        .pointer("/_meta/io.modelcontextprotocol.registry~1official/status")
        .and_then(Value::as_str);
    if status.is_some_and(|status| status != "active") {
        return None;
    }
    let server = answer.get("server")?;
    let text = |key: &str| {
        let text = server.get(key)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let name = text("name")?;
    let mut why = None;
    let mut runs: Vec<Run> = Vec::new();
    for remote in list(server, "remotes") {
        match web_run(remote) {
            Some(Ok(run)) => runs.push(run),
            Some(Err(refusal)) => why = Some(refusal),
            None => {}
        }
    }
    runs.extend(list(server, "packages").filter_map(package_run));
    for (at, run) in runs.iter_mut().enumerate() {
        run.id = format!("{}-{at}", if run.local { "local" } else { "web" });
    }
    if runs.is_empty() {
        let why = why?.to_string();
        return Some(Err(LeftOut { name, why }));
    }
    let title = text("title").unwrap_or_else(|| title_of(&name));
    let mut item = Item::new(
        format!("server:{name}"),
        Kind::Server,
        &title,
        REGISTRY,
        &name,
    );
    let repository = server
        .pointer("/repository/url")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://"))
        .map(str::to_string);
    let website = text("websiteUrl").filter(|url| url.starts_with("https://"));
    let (maker, proven) = maker(&name);
    item.official = proven && is_official(&name, &title, &maker, &runs);
    item.by = Some(maker);
    item.description = text("description");
    item.version = text("version");
    item.link = repository.or(website);
    item.keys = runs.iter().filter_map(Run::key).collect();
    Some(Ok(Entry { item, runs }))
}

fn list<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// Who published `name`, and whether by proving to own a domain. The registry
/// lets someone publish under `io.github.<them>` or under a domain, backwards.
fn maker(name: &str) -> (String, bool) {
    let space = name.split('/').next().unwrap_or(name);
    if let Some(user) = space.strip_prefix("io.github.") {
        return (user.to_string(), false);
    }
    let mut labels: Vec<&str> = space.split('.').collect();
    labels.reverse();
    let labels = match labels.as_slice() {
        [first, rest @ ..] if rest.len() > 1 && matches!(*first, "mcp" | "www" | "api") => rest,
        all => all,
    };
    (labels.join("."), true)
}

/// The part of a domain that its owner registered: `figma.com`, `acme.co.uk`, or
/// `someone.vercel.app`.
fn registered(domain: &str) -> Option<&str> {
    psl::domain_str(domain)
}

/// The word of a maker that a service is named by: `figma` of `figma.com`.
fn brand(maker: &str) -> String {
    let site = registered(maker).unwrap_or(maker);
    plain(site.split('.').next().unwrap_or(site))
}

/// Whether the maker of the service itself publishes it: under a domain of theirs
/// that every address of it is on. An account name proves nothing, since anyone
/// can take one.
fn is_official(name: &str, title: &str, maker: &str, runs: &[Run]) -> bool {
    let Some(site) = registered(maker) else {
        return false;
    };
    // Whoever owns a domain can still call a server after another service.
    let brand = brand(maker);
    let own = maker.strip_suffix(site).unwrap_or_default();
    let is_theirs =
        |word: &str| plain(word) == brand || own.split('.').any(|own| plain(own) == plain(word));
    let named = |text: &str| {
        is_theirs(text)
            || text
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| !word.is_empty() && is_theirs(word))
    };
    let mut addresses = runs.iter().filter_map(|run| run.url.as_deref()).peekable();
    named(&short_name(name))
        && named(title)
        && addresses.peek().is_some()
        && addresses.all(|url| {
            let host = url::Url::parse(url).ok();
            let host = host.as_ref().and_then(url::Url::host_str);
            host.is_some_and(|host| host == maker || host.ends_with(&format!(".{maker}")))
        })
}

/// A short name to call a server by: what is left of its name without the words
/// that every server has, or else its maker.
pub(crate) fn short_name(name: &str) -> String {
    let local = name.split('/').nth(1).unwrap_or(name);
    let words: Vec<String> = local
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .filter(|word| !matches!(word.as_str(), "mcp" | "server" | "remote" | "official"))
        .collect();
    if words.is_empty() {
        brand(&maker(name).0)
    } else {
        words.join("-")
    }
}

fn title_of(name: &str) -> String {
    capitals(&short_name(name))
}

/// The words of a name with dashes, each with a capital.
pub(super) fn capitals(name: &str) -> String {
    let words = name.split(['-', '_']).filter(|word| !word.is_empty());
    let words = words.map(|word| {
        let mut letters = word.chars();
        let first = letters.next().map(|c| c.to_ascii_uppercase());
        first.into_iter().chain(letters).collect::<String>()
    });
    words.collect::<Vec<_>>().join(" ")
}

/// The registry writes `{name}` where this module's texts have `${name}`.
fn template(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before.strip_suffix('$').unwrap_or(before));
        out.push_str("${");
        rest = after;
    }
    out.push_str(rest);
    out
}

fn names_in(template: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = template;
    while let Some((_, after)) = rest.split_once("${") {
        let Some((name, next)) = after.split_once('}') else {
            break;
        };
        names.push(name.to_string());
        rest = next;
    }
    names
}

/// What the registry says of one input.
fn need(name: &str, input: &Value, goes: Goes) -> Need {
    let text = |key: &str| {
        let text = input.get(key)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let flag = |key: &str| input.get(key).and_then(Value::as_bool).unwrap_or(false);
    // What is not sent apart stays readable, so a key is known by its name too.
    let secret = flag("isSecret") || (goes == Goes::Text && is_sensitive_key(name));
    Need {
        name: name.to_string(),
        description: text("description"),
        required: flag("isRequired"),
        secret,
        default: text("default").filter(|_| !secret),
        example: text("placeholder").or_else(|| text("valueHint")),
        choices: list(input, "choices")
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        goes,
        also: Vec::new(),
    }
}

/// The needs of the names that `template` leaves open.
fn open_needs(template: &str, input: &Value, goes: &Goes) -> Vec<Need> {
    let needs = names_in(template).into_iter().map(|name| {
        let said = input.get("variables").and_then(|all| all.get(&name));
        let mut need = need(&name, said.unwrap_or(&Value::Null), goes.clone());
        // Without a value there is nothing to send, so an open name is needed.
        need.required = need.default.is_none();
        need
    });
    needs.collect()
}

fn add_needs(run: &mut Run, needs: Vec<Need>) {
    for need in needs {
        let room = run.needs.len() < MAX_NEEDS;
        let known = run.needs.iter_mut().find(|known| known.name == need.name);
        match known {
            // One value can go to several places.
            Some(known) => {
                if !known.places().any(|goes| *goes == need.goes) {
                    known.also.push(need.goes);
                }
                known.secret |= need.secret;
                known.required |= need.required;
                known.default = known.default.take().filter(|_| !known.secret);
            }
            None if room => run.needs.push(need),
            None => {}
        }
    }
}

/// Whether Labby can send `value` as an `Authorization` header: it always says
/// `Bearer` in front of one key.
fn is_bearer(value: &str) -> bool {
    let value = value.trim();
    let (scheme, rest) = value.split_once(char::is_whitespace).unwrap_or(("", value));
    let bearer = scheme.eq_ignore_ascii_case("bearer");
    let rest = rest.trim();
    match names_in(rest).as_slice() {
        [] => bearer || scheme.is_empty(),
        [only] => (bearer || scheme.is_empty()) && rest == format!("${{{only}}}"),
        _ => false,
    }
}

fn web_run(remote: &Value) -> Option<Result<Run, &'static str>> {
    // Labby does not speak the older SSE transport.
    if remote.get("type").and_then(Value::as_str) != Some("streamable-http") {
        return None;
    }
    let url = template(remote.get("url")?.as_str()?.trim());
    let needs = open_needs(&url, remote, &Goes::Text);
    let mut ready = url.clone();
    for need in &needs {
        if let Some(default) = &need.default {
            ready = ready.replace(&format!("${{{}}}", need.name), default);
        }
    }
    if let Some(refusal) = safety::refusal(&ready) {
        return Some(Err(refusal));
    }
    let mut run = Run::default();
    add_needs(&mut run, needs);
    run.url = Some(url);
    for header in list(remote, "headers") {
        let Some(name) = header.get("name").and_then(Value::as_str) else {
            continue;
        };
        let value = header.get("value").and_then(Value::as_str).map(template);
        let open = value.as_deref().map(names_in).unwrap_or_default();
        let bearer = name.eq_ignore_ascii_case("authorization");
        if bearer && value.as_deref().is_some_and(|value| !is_bearer(value)) {
            if header.get("isRequired").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            return Some(Err("It signs in with a kind of key that Labby can't send."));
        }
        let secret = header.get("isSecret").and_then(Value::as_bool) == Some(true);
        match (value, open.as_slice()) {
            (Some(value), []) if !secret && !bearer => {
                run.headers.insert(name.to_string(), value);
            }
            (Some(value), [only]) => {
                let goes = if bearer {
                    Goes::Bearer
                } else {
                    Goes::Headers(vec![(name.to_string(), Some(value.clone()))])
                };
                let mut needs = open_needs(&value, header, &goes);
                for need in &mut needs {
                    debug_assert_eq!(&need.name, only);
                    need.secret |= secret || bearer;
                    let required = header.get("isRequired").and_then(Value::as_bool);
                    need.required = required.unwrap_or(need.required) && need.default.is_none();
                    let said = header.get("description").and_then(Value::as_str);
                    need.description = need.description.take().or(said.map(str::to_string));
                }
                add_needs(&mut run, needs);
            }
            _ => {
                let goes = if bearer {
                    Goes::Bearer
                } else {
                    Goes::Headers(vec![(name.to_string(), None)])
                };
                let mut need = need(name, header, goes);
                need.secret |= bearer;
                add_needs(&mut run, vec![need]);
            }
        }
    }
    if run.needs.iter().any(Need::is_open_secret) {
        return Some(Err("It wants a key in its address, where it can be read."));
    }
    Some(Ok(run.told()))
}

/// The arguments the registry lists under `key`. `None` when a needed one is a
/// secret: Labby would have to keep it in the open.
fn args(run: &mut Run, package: &Value, key: &str) -> Option<Vec<Arg>> {
    let mut args = Vec::new();
    for (at, input) in list(package, key).enumerate() {
        let text = |key: &str| input.get(key).and_then(Value::as_str);
        let flag = |key: &str| input.get(key).and_then(Value::as_bool).unwrap_or(false);
        let named = text("type") == Some("named");
        let name = text("name").filter(|_| named).map(str::trim);
        let mut words: Vec<String> = name.map(str::to_string).into_iter().collect();
        let mut needs = Vec::new();
        let optional = if let Some(value) = text("value") {
            let value = template(value);
            needs = open_needs(&value, input, &Goes::Text);
            words.push(value);
            !flag("isRequired") && needs.iter().any(|need| need.default.is_none())
        } else {
            let hinted = ["default", "valueHint", "placeholder", "choices", "isSecret"];
            let hinted = hinted.iter().any(|key| input.get(key).is_some());
            if named && !hinted && !flag("isRequired") {
                // A flag that stays off until someone turns it on.
                continue;
            }
            let hint = text("valueHint").map(str::to_string);
            let flagged = name.map(|name| name.trim_start_matches('-').to_string());
            let label = flagged
                .or(hint)
                .unwrap_or_else(|| format!("argument-{}", at + 1));
            needs.push(need(&label, input, Goes::Text));
            words.push(format!("${{{label}}}"));
            !flag("isRequired")
        };
        if needs.iter().any(|need| need.secret) {
            if optional {
                continue;
            }
            return None;
        }
        if optional {
            for need in &mut needs {
                need.required = false;
            }
        }
        add_needs(run, needs);
        args.push(Arg { words, optional });
    }
    Some(args)
}

fn package_run(package: &Value) -> Option<Run> {
    let text = |key: &str| package.get(key).and_then(Value::as_str).map(str::trim);
    if package.pointer("/transport/type").and_then(Value::as_str) != Some("stdio") {
        return None;
    }
    let id = text("identifier").filter(|id| !id.is_empty() && !id.starts_with('-'))?;
    let version = text("version").filter(|version| !version.is_empty() && *version != "latest");
    let mut run = Run {
        local: true,
        ..Run::default()
    };
    let fixed = |words: &[&str]| -> Vec<Arg> {
        words
            .iter()
            .map(|word| Arg {
                words: vec![(*word).to_string()],
                optional: false,
            })
            .collect()
    };
    let before = args(&mut run, package, "runtimeArguments")?;
    let after = args(&mut run, package, "packageArguments")?;
    let (command, mut all, name) = match text("registryType")? {
        "npm" => {
            let name = version.map_or_else(|| id.to_string(), |version| format!("{id}@{version}"));
            ("npx", fixed(&["-y"]), name)
        }
        "pypi" => {
            let name = version.map_or_else(|| id.to_string(), |version| format!("{id}=={version}"));
            ("uvx", Vec::new(), name)
        }
        "oci" => {
            let tagged = id
                .rsplit('/')
                .next()
                .is_some_and(|end| end.contains([':', '@']));
            let name = match version {
                Some(version) if !tagged => format!("{id}:{version}"),
                _ => id.to_string(),
            };
            ("docker", fixed(&["run", "-i", "--rm"]), name)
        }
        _ => return None,
    };
    // The registry's own list can name the words that are here already.
    let known: Vec<Vec<String>> = all.iter().map(|arg| arg.words.clone()).collect();
    all.extend(before.into_iter().filter(|arg| !known.contains(&arg.words)));
    all.extend(fixed(&[&name]));
    all.extend(after);
    run.command = Some(command.to_string());
    run.args = all;
    for variable in list(package, "environmentVariables") {
        let Some(name) = variable.get("name").and_then(Value::as_str) else {
            continue;
        };
        match variable.get("value").and_then(Value::as_str) {
            Some(value) if names_in(&template(value)).is_empty() => {
                run.env.insert(name.to_string(), value.to_string());
            }
            _ => add_needs(
                &mut run,
                vec![need(name, variable, Goes::Env(name.to_string()))],
            ),
        }
    }
    if run.needs.iter().any(Need::is_open_secret) {
        return None;
    }
    run.refuse_steering();
    Some(run.told())
}
