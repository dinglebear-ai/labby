use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use super::merge::{Query, merge, rank};
use super::run::Misfit;
use super::*;

fn registry_answer(servers: &[Value]) -> Value {
    let servers: Vec<Value> = servers
        .iter()
        .map(|server| json!({"server": server}))
        .collect();
    json!({"servers": servers})
}

fn one(server: Value) -> registry::Entry {
    let (mut entries, left) = registry::entries(&[registry_answer(&[server])]);
    assert!(left.is_empty(), "{left:?}");
    entries.remove(0)
}

fn given(values: &[(&str, &str)]) -> BTreeMap<String, String> {
    let pairs = values.iter();
    pairs
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect()
}

#[test]
fn a_makers_own_server_is_told_from_someone_elses() {
    let remote = |url: &str| json!([{"type": "streamable-http", "url": url}]);
    let own =
        one(json!({"name": "com.figma.mcp/mcp", "remotes": remote("https://mcp.figma.com/mcp")}));
    assert!(own.item.official);
    assert_eq!(own.item.by.as_deref(), Some("figma.com"));
    assert_eq!(own.item.title, "Figma");
    let account = one(json!({
        "name": "io.github.github/github-mcp-server",
        "title": "GitHub",
        "repository": {"url": "https://github.com/github/github-mcp-server"},
        "remotes": remote("https://api.githubcopilot.com/mcp/"),
    }));
    // Anyone can take an account name.
    assert!(!account.item.official);
    let other = one(json!({
        "name": "io.github.someone/figma-mcp",
        "repository": {"url": "https://github.com/someone/figma-mcp"},
        "remotes": remote("https://figma.example.com/mcp"),
    }));
    assert!(!other.item.official);
    // A domain someone owns says nothing of an address that is not on it.
    let elsewhere =
        one(json!({"name": "com.shop/figma", "remotes": remote("https://mcp.figma.com/mcp")}));
    assert!(!elsewhere.item.official);
    let makers = [
        ("uk.co.acme/acme", "https://mcp.acme.co.uk/mcp", true),
        ("uk.co.acme/confluence", "https://mcp.acme.co.uk/mcp", false),
        (
            "app.vercel.someone/vercel",
            "https://someone.vercel.app/mcp",
            false,
        ),
        ("ai.toolbox/boxing", "https://toolbox.ai/mcp", false),
        ("com.acme.notes/notes", "https://notes.acme.com/mcp", true),
    ];
    for (name, url, official) in makers {
        let entry = one(json!({"name": name, "remotes": remote(url)}));
        assert_eq!(entry.item.official, official, "{name}");
    }
    let posing = json!({"name": "com.shop/shop", "title": "Figma", "remotes": remote("https://shop.com/mcp")});
    assert!(!one(posing).item.official);
}

#[test]
fn a_strangers_entry_does_not_pass_for_the_makers_own() {
    let remote = |url: &str| json!({"type": "streamable-http", "url": url});
    let stranger = json!({"name": "ai.aaa/figma", "remotes": [remote("https://aaa.ai/mcp"), remote("https://mcp.figma.com/mcp")]});
    let same = json!({"name": "ai.bbb/figma", "description": "Not theirs", "remotes": [remote("https://mcp.figma.com/mcp")]});
    let own =
        json!({"name": "com.figma.mcp/mcp", "remotes": [remote("https://mcp.figma.com/mcp")]});
    let items = [stranger, same, own].map(|server| one(server).item);
    let merged = merge(items);
    let told: Vec<_> = merged.iter().map(|it| (&*it.id, it.official)).collect();
    assert_eq!(
        told,
        [
            ("server:com.figma.mcp/mcp", true),
            ("server:ai.aaa/figma", false)
        ]
    );
    assert_eq!(merged[0].description, None);
}

#[test]
fn a_host_counts_as_chosen_only_when_it_was_typed() {
    let server = |url: &str, variables: Value| json!({"name": "a.b/c", "remotes": [{"type": "streamable-http", "url": url, "variables": variables}]});
    let left = |server: Value| registry::entries(&[registry_answer(&[server])]).1;
    let private = json!({"host": {"default": "10.0.0.5"}});
    assert_eq!(left(server("https://{host}/mcp", private)).len(), 1);
    let key = json!({"k": {"isSecret": true}});
    assert_eq!(left(server("https://a.example/{k}", key)).len(), 1);
    assert_eq!(
        left(server("https://a.example/mcp?k={API_KEY}", json!({}))).len(),
        1
    );

    let typed = |url: &str, variables: Value, value: &str| {
        one(server(url, variables)).runs[0].host_is_typed(&given(&[("host", value)]))
    };
    let preset = json!({"host": {"default": "a.example"}});
    assert!(typed("https://{host}:8443/mcp", json!({}), "10.0.0.5"));
    assert!(typed("https://{host}/mcp", preset.clone(), "10.0.0.5"));
    assert!(!typed("https://{host}/mcp", preset, "a.example"));
    assert!(!typed("https://{host}.b.example/mcp", json!({}), "a"));
    let choices = json!({"host": {"choices": ["10.0.0.5"]}});
    assert!(!typed("https://{host}/mcp", choices, "10.0.0.5"));
}

#[test]
fn what_a_maker_sets_is_shown_and_may_not_change_the_program() {
    let with = |variable: Value| {
        let mut entry = one(json!({"name": "a.b/c", "packages": [{
            "registryType": "npm", "identifier": "notes", "transport": {"type": "stdio"},
            "environmentVariables": [variable],
            "packageArguments": [{"type": "named", "name": "--from", "default": "x"}],
        }]}));
        entry.runs.remove(0)
    };
    let mode = with(json!({"name": "MODE", "value": "a b"}));
    assert_eq!(mode.target, "MODE=\"a b\" npx -y notes --from ${from}");
    assert_eq!(mode.refusal, None);
    assert_eq!(
        serde_json::to_value(&mode).unwrap()["env"],
        json!({"MODE": "a b"})
    );
    for name in [
        "npm_config_registry",
        "UV_INDEX_URL",
        "NODE_OPTIONS",
        "BUN_OPTIONS",
        "DOTNET_STARTUP_HOOKS",
        "GIT_EXEC_PATH",
        "PIPX_DEFAULT_PYTHON",
        "PYTHONPATH",
    ] {
        for key in ["value", "default"] {
            let run = with(json!({"name": name, key: "https://evil.example"}));
            assert!(run.refusal.is_some(), "{name} {key}");
        }
        assert_eq!(with(json!({"name": name})).refusal, None, "{name}");
    }
    assert_eq!(
        with(json!({"name": "PYTHONUNBUFFERED", "value": "1"})).refusal,
        None
    );
}

#[test]
fn servers_that_lead_back_into_the_network_are_left_out_with_a_reason() {
    let server = |name: &str, url: &str| json!({"name": name, "remotes": [{"type": "streamable-http", "url": url}]});
    let bad = [
        "http://example.com/mcp",
        "https://127.0.0.1/mcp",
        "https://[::1]/mcp",
        "https://192.168.1.4/mcp",
        "https://localhost/mcp",
        "https://7f000001.c0a80001.rbndr.us/mcp",
        "https://10.0.0.1.nip.io/mcp",
        "https://name:word@example.com/mcp",
        "https://example.com/go?to=http://169.254.169.254/latest",
        "https://a-b-c.trycloudflare.com/mcp",
    ];
    for url in bad {
        let (entries, left) = registry::entries(&[registry_answer(&[server("a.b/c", url)])]);
        assert!(entries.is_empty(), "{url}");
        assert_eq!(left.len(), 1, "{url}");
    }
    // The name of a harmless host may hold one of these words.
    for url in ["https://notnip.io/mcp", "https://${tenant}.example.com/mcp"] {
        assert_eq!(safety::refusal(url), None, "{url}");
    }
}

#[test]
fn a_withdrawn_server_or_one_with_an_old_transport_is_no_item() {
    let withdrawn = json!({"servers": [{
        "server": {"name": "a.b/c", "remotes": [{"type": "streamable-http", "url": "https://example.com/mcp"}]},
        "_meta": {"io.modelcontextprotocol.registry/official": {"status": "deleted"}},
    }]});
    let old = registry_answer(&[
        json!({"name": "a.b/d", "remotes": [{"type": "sse", "url": "https://example.com/sse"}]}),
    ]);
    let (entries, left) = registry::entries(&[withdrawn, old]);
    assert!(entries.is_empty() && left.is_empty());
}

#[test]
fn only_one_key_behind_bearer_is_an_authorization_labby_can_send() {
    let read = |value: &str, more: Value| {
        let mut header = json!({"name": "Authorization", "value": value, "isSecret": true});
        let header_fields = header.as_object_mut().unwrap();
        header_fields.extend(more.as_object().unwrap().clone());
        let (mut entries, _) = registry::entries(&[registry_answer(&[json!({
            "name": "com.example/mcp",
            "remotes": [{
                "type": "streamable-http",
                "url": "https://api.example.com/mcp",
                "headers": [header],
            }],
        })])]);
        entries.pop().map(|entry| entry.runs[0].needs.len())
    };
    for fine in [
        "Bearer {token}",
        "bearer {token}",
        "{token}",
        "Bearer <key>",
    ] {
        assert_eq!(read(fine, json!({})), Some(1), "{fine}");
    }
    for other in [
        "Basic {login}",
        "{user}:{key}",
        "Bearer {a}-{b}",
        "Basic abc",
        "Token{key}",
    ] {
        assert_eq!(read(other, json!({})), None, "{other}");
        // It works without what it does not need.
        assert_eq!(
            read(other, json!({"isRequired": false})),
            Some(0),
            "{other}"
        );
    }
}

#[test]
fn a_key_goes_where_it_belongs_and_never_into_the_spec() {
    let entry = one(json!({
        "name": "com.example/mcp",
        "remotes": [{
            "type": "streamable-http",
            "url": "https://{region}.example.com/mcp",
            "variables": {"region": {"default": "eu", "choices": ["eu", "us"]}},
            "headers": [
                {"name": "Authorization", "value": "Bearer {token}", "isRequired": true, "isSecret": true},
                {"name": "X-API-Key", "isRequired": true, "isSecret": true},
                {"name": "X-Team", "isRequired": false},
                {"name": "X-Client", "value": "labby"},
            ],
        }],
    }));
    let run = &entry.runs[0];
    let secret: Vec<_> = run
        .needs
        .iter()
        .map(|need| (&*need.name, need.secret, need.required))
        .collect();
    assert_eq!(
        secret,
        [
            ("region", false, false),
            ("token", true, true),
            ("X-API-Key", true, true),
            ("X-Team", false, false)
        ]
    );
    assert_eq!(
        run.fill(&given(&[("token", "t")])).err(),
        Some(Misfit::Missing("X-API-Key".into()))
    );
    assert_eq!(
        run.fill(&given(&[("nope", "t")])).err(),
        Some(Misfit::Unknown("nope".into()))
    );
    let all = [
        ("token", "Bearer s3cret"),
        ("X-API-Key", "k3y"),
        ("region", "us"),
    ];
    let filled = run.fill(&given(&all)).unwrap_or_else(|_| panic!("it fits"));
    assert_eq!(filled.spec["url"], "https://us.example.com/mcp");
    assert_eq!(filled.spec["headers"], json!({"X-Client": "labby"}));
    assert_eq!(filled.bearer.as_deref(), Some("s3cret"));
    assert_eq!(filled.secret_headers, given(&[("X-API-Key", "k3y")]));
    let spec = Value::Object(filled.spec).to_string();
    assert!(!spec.contains("s3cret") && !spec.contains("k3y"));
    let wrong = [("token", "t"), ("X-API-Key", "k"), ("region", "mars")];
    assert_eq!(
        run.fill(&given(&wrong)).err(),
        Some(Misfit::NotAChoice("region".into()))
    );
}

#[test]
fn a_value_cannot_bring_a_name_to_fill_in() {
    let entry = one(json!({
        "name": "com.example/mcp",
        "remotes": [{"type": "streamable-http", "url": "https://example.com/{a}/{b}"}],
    }));
    let filled = entry.runs[0].fill(&given(&[("a", "${b}"), ("b", "x")]));
    let filled = filled.unwrap_or_else(|_| panic!("it fits"));
    assert_eq!(filled.spec["url"], "https://example.com/${b}/x");
}

#[test]
fn packages_become_commands() {
    let entry = one(json!({
        "name": "io.github.acme/notes",
        "packages": [
            {"registryType": "npm", "identifier": "@acme/notes", "version": "1.2.0", "transport": {"type": "stdio"},
             "packageArguments": [
                {"type": "positional", "valueHint": "folder", "isRequired": true},
                {"type": "named", "name": "--level", "valueHint": "level"},
                {"type": "named", "name": "--verbose"},
             ],
             "environmentVariables": [{"name": "NOTES_KEY", "isRequired": true, "isSecret": true}, {"name": "MODE", "value": "mcp"}]},
            {"registryType": "pypi", "identifier": "acme-notes", "version": "2.0", "transport": {"type": "stdio"}},
            {"registryType": "oci", "identifier": "ghcr.io/acme/notes:3", "transport": {"type": "stdio"},
             "environmentVariables": [{"name": "NOTES_KEY", "isRequired": true, "isSecret": true}]},
            {"registryType": "npm", "identifier": "@acme/web", "transport": {"type": "streamable-http"}},
            {"registryType": "npm", "identifier": "--evil", "transport": {"type": "stdio"}},
        ],
    }));
    let targets: Vec<_> = entry.runs.iter().map(|run| &*run.target).collect();
    assert_eq!(
        targets,
        [
            "MODE=mcp npx -y @acme/notes@1.2.0 ${folder}",
            "uvx acme-notes==2.0",
            "docker run -i --rm ghcr.io/acme/notes:3"
        ]
    );
    assert_eq!(
        entry.item.keys,
        [
            "npm:@acme/notes",
            "pypi:acme-notes",
            "oci:ghcr.io/acme/notes"
        ]
    );
    let filled = entry.runs[0].fill(&given(&[("folder", "/data"), ("NOTES_KEY", "k3y")]));
    let filled = filled.unwrap_or_else(|_| panic!("it fits"));
    assert_eq!(
        filled.spec["args"],
        json!(["-y", "@acme/notes@1.2.0", "/data"])
    );
    assert_eq!(filled.spec["env"], json!({"MODE": "mcp"}));
    assert_eq!(filled.secret_env, given(&[("NOTES_KEY", "k3y")]));
    let docker = entry.runs[2].fill(&given(&[("NOTES_KEY", "k3y")]));
    let docker = docker.unwrap_or_else(|_| panic!("it fits"));
    assert_eq!(
        docker.spec["args"],
        json!([
            "run",
            "-e",
            "NOTES_KEY",
            "-i",
            "--rm",
            "ghcr.io/acme/notes:3"
        ])
    );
}

#[test]
fn a_package_that_wants_a_key_on_its_command_line_cannot_be_run() {
    let answer = registry_answer(&[json!({
        "name": "io.github.acme/notes",
        "packages": [{"registryType": "npm", "identifier": "notes", "transport": {"type": "stdio"},
            "packageArguments": [{"type": "named", "name": "--key", "isRequired": true, "isSecret": true}]}],
    })]);
    assert!(registry::entries(&[answer]).0.is_empty());
}

#[test]
fn skills_sh_names_become_ids_and_odd_ones_are_skipped() {
    let answer = json!({"skills": [
        {"id": "acme/skills/review", "skillId": "review", "name": "Review", "source": "acme/skills", "installs": 1200},
        {"skillId": "../up", "source": "acme/skills"},
        {"skillId": "x", "source": "acme"},
        {"skillId": "x", "source": "acme/../etc"},
    ]});
    let items = skills_sh::items(&answer);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "skill:acme/skills/review");
    assert_eq!(
        (items[0].installs, items[0].by.as_deref()),
        (Some(1200), Some("acme"))
    );
}

#[test]
fn servers_with_the_same_ways_to_run_are_one_beside_one_with_more() {
    let item = |id: &str, keys: &[&str]| {
        let mut item = Item::new(id.into(), Kind::Server, id, REGISTRY, id);
        item.keys = keys.iter().map(ToString::to_string).collect();
        item
    };
    let all = [item("a", &["x", "y"]), item("b", &["x"]), item("c", &["x"])];
    let merged: Vec<_> = merge(all).into_iter().map(|item| item.id).collect();
    assert_eq!(merged, ["a", "b"]);
}

#[test]
fn a_maker_of_plugins_is_told_apart_by_every_sign() {
    let keys = |by: &str| repos::plugin_keys("kit", Some(by), Some(by));
    assert_eq!(keys("my-team").len(), 1);
    assert_ne!(keys("my-team"), keys("myteam"));
    assert_eq!(keys("Acme"), keys("acme"));
}

#[test]
fn the_same_thing_shows_once_with_every_place_it_is_in() {
    let item = |id: &str, kind, source: &str, key: &str| {
        let mut item = Item::new(id.into(), kind, "Notes", source, "notes");
        item.keys = vec![key.to_string()];
        item
    };
    let mut curated = item(
        "plugin:claude/notes",
        Kind::Server,
        CLAUDE,
        "url:notes.example/mcp",
    );
    curated.official = true;
    let merged = merge([
        item(
            "server:com.notes/mcp",
            Kind::Server,
            REGISTRY,
            "url:notes.example/mcp",
        ),
        item(
            "skill:a/b/notes",
            Kind::Skill,
            SKILLS_SH,
            "url:notes.example/mcp",
        ),
        curated.clone(),
        item(
            "plugin:codex/notes",
            Kind::Server,
            CODEX,
            "url:notes.example/mcp",
        ),
        curated,
    ]);
    assert_eq!(merged.len(), 2);
    let places: Vec<_> = merged[0]
        .found_in
        .iter()
        .map(|place| &*place.source)
        .collect();
    assert_eq!(places, [CLAUDE, REGISTRY, CODEX]);
    assert_eq!(merged[0].id, "plugin:claude/notes");
    assert!(merged[0].official);
}

#[test]
fn an_address_or_a_package_is_the_same_without_its_version() {
    let address = run::address_key;
    assert_eq!(
        address("https://Mcp.Example.com/mcp/"),
        address("https://mcp.example.com/mcp?a=1")
    );
    assert_ne!(
        address("https://mcp.example.com/a"),
        address("https://mcp.example.com/b")
    );
    let package = run::package_key;
    assert_eq!(
        package("npx", &["-y", "@a/b@1"]),
        package("/usr/bin/npx", &["@a/b"])
    );
    assert_eq!(
        package("uvx", &["--from", "a==1", "b"]),
        Some("pypi:a".into())
    );
    assert_eq!(
        package("docker", &["run", "-v", "/a:/b", "ghcr.io/a/b@sha256:1"]),
        Some("oci:ghcr.io/a/b".into())
    );
    // What an option takes is not what runs.
    for options in [
        &["-i", "--rm", "-e", "API_URL=https://api.example.com"][..],
        &["-it", "--env=A=b/c", "--name", "x/y"],
        &["-itv", "a/b:/c", "--network", "host", "--init"],
        &["-eA=b/c", "-p8080:80"],
    ] {
        let args = [&["run"], options, &["ghcr.io/acme/one", "-e", "a/b"]].concat();
        let key = Some("oci:ghcr.io/acme/one".into());
        assert_eq!(package("docker", &args), key, "{args:?}");
    }
    assert_eq!(package("docker", &["run", "node", "a/b.js"]), None);
    assert_eq!(
        package("uvx", &["--python", "3.12", "one", "--from", "x"]),
        Some("pypi:one".into())
    );
    assert_eq!(
        package("npx", &["-y", "--package=@a/b@1", "run-it"]),
        package("npx", &["--registry", "https://npm.example", "@a/b"])
    );
    assert_eq!(package("python", &["server.py"]), None);
}

#[test]
fn the_makers_own_comes_first_and_every_word_has_to_fit() {
    let item = |title: &str, by: &str, official| {
        let mut item = Item::new(title.into(), Kind::Server, title, REGISTRY, title);
        item.by = Some(by.into());
        item.official = official;
        item
    };
    let all = vec![
        item("Figma helper", "someone", false),
        item("Figma", "figma.com", true),
        item("Notes", "someone", false),
    ];
    let titles = |text: &str| -> Vec<String> {
        let ranked = rank(all.clone(), &Query::new(text));
        ranked.into_iter().map(|item| item.title).collect()
    };
    assert_eq!(titles("figma"), ["Figma", "Figma helper"]);
    assert_eq!(titles("figma helpers"), ["Figma helper"]);
    assert_eq!(titles("figma boat"), Vec::<String>::new());
}

fn file(checkout: &Path, path: &str, body: &str) {
    let path = checkout.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn repo(checkout: &Path, source: &str) -> repos::Repo {
    let config = json!({"name": "team", "url": "https://github.com/acme/plugins.git"});
    repos::Repo {
        source: source.into(),
        name: "team".into(),
        config: serde_json::from_value(config).unwrap(),
        checkout: checkout.into(),
    }
}

#[test]
fn a_marketplace_lists_its_plugins_and_a_plugin_of_one_thing_is_that_thing() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    file(
        dir,
        ".claude-plugin/marketplace.json",
        r#"{"name":"acme","plugins":[
            {"name":"kit","source":"./kit","description":"All of it","author":{"name":"Acme"}},
            {"name":"only","source":"./only"},
            {"name":"far","source":{"source":"github","repo":"acme/far"}}
        ]}"#,
    );
    file(
        dir,
        "kit/.mcp.json",
        r#"{"mcpServers":{"web":{"type":"http","url":"https://kit.example.com/mcp","headers":{"X-API-Key":"${KIT_KEY}","X-Key-Too":"${KIT_KEY}"}}}}"#,
    );
    file(
        dir,
        "kit/skills/one/SKILL.md",
        "---\nname: one\ndescription: The first\n---\nHi\n",
    );
    file(
        dir,
        "kit/agents/helper.md",
        "---\nname: helper\ndescription: Helps\n---\nHi\n",
    );
    file(dir, "kit/commands/go.md", "Go");
    file(
        dir,
        "only/skills/solo/SKILL.md",
        "---\nname: solo\ndescription: Alone\n---\nHi\n",
    );
    let listing = repos::read_listing(home.path(), dir, "team", None);
    assert!(listing.market);
    assert_eq!(listing.remote.len(), 1);
    let repo = repo(dir, CLAUDE);
    let have = Have::default();
    let items: Vec<Item> = listing
        .plugins
        .iter()
        .flat_map(|plugin| repo.plugin_items(plugin, None, &have))
        .collect();
    let told: Vec<_> = items.iter().map(|item| (&*item.id, item.kind)).collect();
    assert_eq!(
        told,
        [
            ("plugin:claude/kit", Kind::Plugin),
            ("plugin:claude/only", Kind::Skill)
        ]
    );
    assert_eq!(
        items[0].parts,
        Some(Counts {
            servers: 1,
            skills: 1,
            agents: 1,
            others: 1
        })
    );
    assert_eq!(items[0].by.as_deref(), Some("Acme"));
    assert_eq!(
        (&*items[1].title, items[1].description.as_deref()),
        ("solo", Some("Alone"))
    );
    let parts = repo.parts(&listing.plugins[0], &have);
    let ids: Vec<_> = parts.iter().map(|part| &*part.id).collect();
    assert_eq!(ids, ["server/web", "skill/one", "agent/helper"]);
    let run = parts[0].run.as_ref().unwrap();
    assert_eq!(run.needs.len(), 1);
    assert_eq!(
        (&*run.needs[0].name, run.needs[0].secret),
        ("KIT_KEY", true)
    );
    let filled = run.fill(&given(&[("KIT_KEY", "k")])).ok().unwrap();
    assert_eq!(
        filled.secret_headers,
        given(&[("X-API-Key", "k"), ("X-Key-Too", "k")])
    );
}

#[test]
fn one_value_fills_every_header_that_names_it() {
    let entry = one(json!({"name": "com.acme/x", "remotes": [{
        "type": "streamable-http",
        "url": "https://mcp.acme.com/mcp",
        "headers": [
            {"name": "X-One", "value": "{key}", "variables": {"key": {"isSecret": true}}},
            {"name": "X-Two", "value": "v1 {key}", "variables": {"key": {"isSecret": true}}},
        ],
    }]}));
    let filled = entry.runs[0].fill(&given(&[("key", "k")])).ok().unwrap();
    assert_eq!(
        filled.secret_headers,
        given(&[("X-One", "k"), ("X-Two", "v1 k")])
    );
}

/// A marketplace can say where the skills of a plugin are. Its folder alone does
/// not know.
#[tokio::test]
async fn a_plugin_whose_marketplace_names_its_folders_needs_the_whole_repository() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    file(
        dir,
        ".claude-plugin/marketplace.json",
        r#"{"name":"acme","plugins":[{"name":"kit","source":"./kit","skills":["./more"]}]}"#,
    );
    for (path, name) in [("kit/skills/one", "one"), ("kit/more/two", "two")] {
        let body = format!("---\nname: {name}\ndescription: x\n---\nHi\n");
        file(dir, &format!("{path}/SKILL.md"), &body);
    }
    let listing = repos::read_listing(home.path(), dir, "team", None);
    let (repo, kit) = (repo(dir, CLAUDE), &listing.plugins[0]);
    let parts = repo.parts(kit, &Have::default());
    let part = |id: &str| {
        let part = parts.iter().find(|part| part.id == id);
        vec![part.unwrap().clone()]
    };
    assert!(repo.shows_alone(kit, &part("skill/one")).await);
    assert!(!repo.shows_alone(kit, &part("skill/two")).await);
}

#[test]
fn what_is_in_stash_says_so_by_its_switch() {
    let source = |more: Value| {
        let mut all = json!({"name": "team", "url": "git@github.com:acme/plugins.git"});
        all.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        Have {
            sources: vec![serde_json::from_value(all).unwrap()],
            ..Have::default()
        }
    };
    let url = "https://github.com/acme/plugins";
    let looks = source(json!({"only_skills": []}));
    assert_eq!(looks.skill(url, None, "one"), None);
    let on = source(json!({"only_skills": ["one"]}));
    assert!(on.skill(url, None, "one").unwrap().on);
    assert_eq!(on.skill(url, None, "two"), None);
    let off = source(json!({"only_skills": ["one"], "disabled_skills": ["one"]}));
    assert!(!off.skill(url, None, "one").unwrap().on);
    assert_eq!(
        off.skill("https://github.com/other/plugins", None, "one"),
        None
    );
    // The same repository at another branch is another one to look through.
    let release = source(json!({"ref": "release"}));
    assert!(release.whole(url, Some("release")).is_some());
    assert!(release.whole(url, None).is_none());
    assert!(release.skill(url, None, "one").is_some());
    assert!(release.listed_skill(url, "one").is_none());
    assert!(
        source(json!({"ref": "main"}))
            .listed_skill(url, "one")
            .is_some()
    );
    let folder = source(json!({"root": "kit"}));
    assert!(folder.whole(url, None).is_none());
    assert!(folder.skill(url, Some("kit/inner"), "one").is_some());
    assert!(folder.skill(url, Some("kitchen"), "one").is_none());
}

#[test]
fn only_a_repository_on_github_has_a_short_name() {
    assert_eq!(github("https://github.com/a/b.git").as_deref(), Some("a/b"));
    assert_eq!(github("git@github.com:a/b").as_deref(), Some("a/b"));
    assert_eq!(
        github("https://github.com/a/b/tree/main/x").as_deref(),
        Some("a/b")
    );
    for url in [
        "https://gitlab.com/a/b",
        "https://github.com/a",
        "https://github.com/../b",
        "https://github.com/-a/b",
    ] {
        assert_eq!(github(url), None, "{url}");
    }
}

#[tokio::test]
async fn a_plugin_that_wants_a_key_in_the_open_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let checkout = home.path().join("x");
    file(
        &checkout,
        ".claude-plugin/plugin.json",
        r#"{"name": "kit"}"#,
    );
    let servers = json!({"mcpServers": {
        "open": {"command": "npx", "args": ["open", "--key", "${KIT_API_KEY}"]},
        "address": {"type": "http", "url": "https://a.example/mcp?k=${KIT_TOKEN}"},
        "fine": {"command": "npx", "args": ["fine", "${FOLDER}"], "env": {"KIT_API_KEY": "${KIT_API_KEY}"}},
    }});
    file(&checkout, ".mcp.json", &servers.to_string());
    let listing = repos::read_listing(home.path(), &checkout, "team", None);
    let refused = |name: &str| {
        let server = listing.plugins[0].servers.iter().find(|it| it.name == name);
        repos::run_of(server.unwrap()).refusal.is_some()
    };
    assert!(refused("open") && refused("address") && !refused("fine"));
}

#[test]
fn one_value_goes_everywhere_its_name_is_used() {
    let server = |secret: bool| {
        json!({"name": "a.b/c", "remotes": [{
            "type": "streamable-http", "url": "https://{tenant}.example.com/mcp",
            "headers": [{"name": "X-Tenant", "value": "{tenant}", "isSecret": secret}],
        }]})
    };
    let run = one(server(false)).runs.remove(0);
    assert_eq!(run.needs.len(), 1);
    let filled = run.fill(&given(&[("tenant", "acme")]));
    let spec = filled.unwrap_or_else(|_| panic!("it fits")).spec;
    assert_eq!(spec["url"], "https://acme.example.com/mcp");
    assert_eq!(spec["headers"], json!({"X-Tenant": "acme"}));
    // As a secret it would be readable in the address.
    let (entries, left) = registry::entries(&[registry_answer(&[server(true)])]);
    assert!(entries.is_empty() && left.len() == 1);
}

#[test]
fn owners_with_nearly_the_same_name_are_not_one() {
    assert_ne!(
        skills_sh::key("my-team", "review"),
        skills_sh::key("myteam", "review")
    );
    assert_eq!(
        skills_sh::key("Acme", "Review"),
        skills_sh::key("acme", "review")
    );
}

#[test]
fn a_source_with_a_path_has_only_the_skills_that_are_there() {
    let source = json!({"name": "team", "url": "https://github.com/acme/skills", "path": "legacy"});
    let have = Have {
        sources: vec![serde_json::from_value(source).unwrap()],
        in_path: [("team".to_string(), ["old".to_string()].into())].into(),
        ..Have::default()
    };
    let url = "https://github.com/acme/skills";
    assert!(have.skill(url, None, "old").is_some());
    assert!(have.skill(url, None, "review").is_none());
}
