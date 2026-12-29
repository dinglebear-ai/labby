use std::path::Path;
use std::sync::Arc;

use super::*;

/// A stand-in sealer: reversible, and refuses a value sealed under another
/// account's `aad`.
pub(super) struct TestSealer;

impl SecretSealer for TestSealer {
    fn seal(&self, aad: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
        let mut out = aad.to_vec();
        out.push(0);
        out.extend(secret.iter().rev().map(|byte| byte ^ 0x5a));
        Ok(out)
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<SecretValue> {
        let body = sealed
            .strip_prefix(aad)
            .and_then(|rest| rest.strip_prefix(&[0]))
            .ok_or(AgentHostError::Forbidden)?;
        let plain: Vec<u8> = body.iter().rev().map(|byte| byte ^ 0x5a).collect();
        Ok(SecretValue::new(String::from_utf8(plain).unwrap()))
    }
}

pub(crate) fn fixture() -> (tempfile::TempDir, Accounts) {
    let dir = tempfile::tempdir().unwrap();
    let accounts = Accounts::memory(dir.path().join("codex"), Arc::new(TestSealer)).unwrap();
    (dir, accounts)
}

pub(super) fn owner(name: &str) -> OwnerId {
    OwnerId::new(name)
}

fn token(value: &str) -> SecretValue {
    SecretValue::new(value)
}

#[tokio::test]
async fn first_claude_account_is_the_default_and_resolves_to_its_token() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let added = accounts
        .add_claude(&jake, "personal", token("sk-ant-oat-not-real"))
        .await
        .unwrap();
    assert!(added.is_default);

    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert_eq!(launch.account_id, added.id);
    assert_eq!(launch.env[CLAUDE_TOKEN_ENV].expose(), "sk-ant-oat-not-real");
    assert!(!format!("{launch:?}").contains("not-real"));

    let stored = accounts
        .blocking({
            let id = added.id.clone();
            move |connection| store::get(connection, &id)
        })
        .await
        .unwrap()
        .unwrap();
    let sealed = stored.sealed.unwrap();
    assert!(!sealed.windows(8).any(|window| window == b"not-real"));
}

#[tokio::test]
async fn set_default_moves_the_default_and_a_pick_overrides_it() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let first = accounts
        .add_claude(&jake, "personal", token("tok-one"))
        .await
        .unwrap();
    let second = accounts
        .add_claude(&jake, "work", token("tok-two"))
        .await
        .unwrap();
    assert!(!second.is_default);

    let picked = accounts
        .resolve(&jake, ProviderKind::Claude, Some(&second.id))
        .await
        .unwrap();
    assert_eq!(picked.env[CLAUDE_TOKEN_ENV].expose(), "tok-two");

    accounts.set_default(&jake, &second.id).await.unwrap();
    let listed = accounts.list(&jake, None).await.unwrap();
    assert_eq!(listed[0].id, second.id);
    assert!(listed[0].is_default);
    assert!(!listed.iter().find(|a| a.id == first.id).unwrap().is_default);
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert_eq!(launch.account_id, second.id);
}

#[tokio::test]
async fn another_owner_cannot_use_check_or_remove_an_account() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let eli = owner("user-eli");
    let added = accounts
        .add_claude(&jake, "personal", token("tok"))
        .await
        .unwrap();

    for result in [
        accounts
            .resolve(&eli, ProviderKind::Claude, Some(&added.id))
            .await
            .map(|_| ()),
        accounts.check(&eli, &added.id).await.map(|_| ()),
        accounts.set_default(&eli, &added.id).await.map(|_| ()),
        accounts.remove(&eli, &added.id).await.map(|_| ()),
    ] {
        assert!(matches!(result, Err(AgentHostError::Forbidden)));
    }
    assert_eq!(accounts.list(&eli, None).await.unwrap(), Vec::new());
    assert!(matches!(
        accounts.resolve(&eli, ProviderKind::Claude, None).await,
        Err(AgentHostError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_pick_for_the_wrong_provider_is_refused() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let claude = accounts
        .add_claude(&jake, "personal", token("tok"))
        .await
        .unwrap();
    assert!(matches!(
        accounts
            .resolve(&jake, ProviderKind::Codex, Some(&claude.id))
            .await,
        Err(AgentHostError::InvalidRequest(_))
    ));
}

#[tokio::test]
async fn a_reference_in_place_of_a_token_is_refused_without_repeating_it() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    for reference in [
        "op://Pool/item/field",
        " OP://Pool/item/field\n",
        "OP://My Pool/item/field",
        "op:/Pool/item/field",
        "op:Pool/item/field",
        "op//Pool/item/field",
        "op:",
        "\"op://Pool/item/field\"",
        "'Op:/Pool/item/field'",
        "\u{feff}op://Pool/item/field",
        "https://example.com/Pool",
    ] {
        let refused = accounts.add_claude(&jake, "work", token(reference)).await;
        assert!(
            matches!(
                &refused,
                Err(AgentHostError::InvalidRequest(why))
                    if why.contains("op://vault/item/field") && !why.contains("Pool")
            ),
            "{reference:?}: {refused:?}"
        );
    }
    assert_eq!(accounts.list(&jake, None).await.unwrap(), []);
    // Any other single word stays the agent program's to judge.
    let words = [
        "sk-ant-oat01-op-made-up",
        "sk-ant-api03-made-up",
        "operator",
        "op/x+y=",
        "op",
    ];
    for (label, word) in ["a", "b", "c", "d", "e"].into_iter().zip(words) {
        accounts
            .add_claude(&jake, label, token(word))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_stored_reference_is_not_a_ready_account() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let id = AccountId::new("stored");
    let row = store::NewAccount {
        id: id.clone(),
        owner: jake.clone(),
        provider: ProviderKind::Claude,
        label: "work".into(),
        sealed: Some(TestSealer.seal(&aad(&id), b"op:/Pool/item").unwrap()),
    };
    accounts
        .blocking(move |connection| store::insert(connection, &row))
        .await
        .unwrap();

    let health = accounts.check(&jake, &id).await.unwrap();
    assert!(!health.ready);
    assert!(health.message.contains("not a token"), "{}", health.message);
    assert!(
        health.message.contains("auth account login"),
        "{}",
        health.message
    );
    assert!(!health.message.contains("Pool"), "{}", health.message);
    assert!(matches!(
        accounts
            .resolve(&jake, ProviderKind::Claude, Some(&id))
            .await,
        Err(AgentHostError::Conflict(_))
    ));
    accounts.remove(&jake, &id).await.unwrap();
}

#[tokio::test]
async fn bad_input_and_duplicate_labels_are_refused() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    for bad in ["", "two words", &"x".repeat(MAX_TOKEN_BYTES + 1)] {
        assert!(matches!(
            accounts.add_claude(&jake, "personal", token(bad)).await,
            Err(AgentHostError::InvalidRequest(_))
        ));
    }
    assert!(matches!(
        accounts.add_claude(&jake, "  ", token("tok")).await,
        Err(AgentHostError::InvalidRequest(_))
    ));
    accounts
        .add_claude(&jake, "personal", token("tok"))
        .await
        .unwrap();
    assert!(matches!(
        accounts.add_claude(&jake, "personal", token("tok")).await,
        Err(AgentHostError::Conflict(_))
    ));
    // The same label is fine for the other provider.
    accounts.add_codex(&jake, "personal").await.unwrap();
}

#[tokio::test]
async fn codex_account_gets_its_own_home_and_signs_in_there() {
    let (dir, accounts) = fixture();
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    let home = dir.path().join("codex").join(account.id.as_str());
    assert_eq!(login.codex_home, home);
    assert_eq!(login.args, ["login", "--device-auth"]);
    assert!(login.command.contains("codex login --device-auth"));
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(config.contains("cli_auth_credentials_store = \"file\""));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&home).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }

    let launch = accounts
        .resolve(&jake, ProviderKind::Codex, None)
        .await
        .unwrap();
    assert_eq!(launch.env[CODEX_HOME_ENV].expose(), home.to_string_lossy());
    assert!(!launch.env.contains_key(CLAUDE_TOKEN_ENV));

    let health = accounts.check(&jake, &account.id).await.unwrap();
    assert!(!health.ready);
    assert!(health.message.contains("--device-auth"));

    accounts.remove(&jake, &account.id).await.unwrap();
    assert!(!home.exists());
    assert!(matches!(
        accounts.check(&jake, &account.id).await,
        Err(AgentHostError::NotFound(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn codex_check_asks_codex_login_status() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, accounts) = fixture();
    let fake = dir.path().join("fake-codex");
    std::fs::write(
        &fake,
        "#!/bin/sh\n[ \"$1 $2\" = \"login status\" ] && [ -f \"$CODEX_HOME/ok\" ]\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let accounts = accounts.with_codex_program(&fake);
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();

    let health = accounts.check(&jake, &account.id).await.unwrap();
    assert!(!health.ready, "{}", health.message);

    std::fs::write(login.codex_home.join("ok"), "").unwrap();
    let health = accounts.check(&jake, &account.id).await.unwrap();
    assert!(health.ready, "{}", health.message);
}

/// Labby's environment can hold its own secrets, or a key that makes Codex
/// answer for another login.
#[cfg(unix)]
#[tokio::test]
async fn codex_check_does_not_hand_over_labbys_environment() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, accounts) = fixture();
    let fake = dir.path().join("fake-codex");
    // Cargo sets this for the tests, so it stands for any variable of Labby's.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    std::fs::write(&fake, "#!/bin/sh\n[ -z \"$CARGO_MANIFEST_DIR\" ]\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let accounts = accounts.with_codex_program(&fake);
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();

    let health = accounts.check(&jake, &account.id).await.unwrap();
    assert!(health.ready, "{}", health.message);
}

/// Codex reads `.codex/config.toml` in its working folder as project config,
/// so a folder Labby itself runs in can fail the check (an unreadable one did
/// on a sandboxed install). The check runs in the account's own home.
#[cfg(unix)]
#[tokio::test]
async fn codex_check_runs_in_the_accounts_home() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, accounts) = fixture();
    let fake = dir.path().join("fake-codex");
    std::fs::write(
        &fake,
        "#!/bin/sh\n[ \"$(pwd -P)\" = \"$(cd \"$CODEX_HOME\" && pwd -P)\" ]\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let accounts = accounts.with_codex_program(&fake);
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();

    let health = accounts.check(&jake, &account.id).await.unwrap();
    assert!(health.ready, "{}", health.message);
}

#[tokio::test]
async fn missing_codex_program_is_reported_not_raised() {
    let (dir, accounts) = fixture();
    let accounts = accounts.with_codex_program(dir.path().join("no-such-codex"));
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();
    let health = accounts.check(&jake, &account.id).await.unwrap();
    assert!(!health.ready);
    assert!(health.message.contains("not installed"));
}

#[tokio::test]
async fn a_token_that_cannot_be_opened_names_the_account_and_the_next_step() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let added = accounts
        .add_claude(&jake, "my work", token("tok"))
        .await
        .unwrap();
    let id = added.id.clone();
    accounts
        .blocking(move |connection| store::reseal(connection, &added.owner, &id, b"other key"))
        .await
        .unwrap();
    let refused = accounts
        .resolve(&jake, ProviderKind::Claude, Some(&added.id))
        .await
        .unwrap_err()
        .to_string();
    let health = accounts.check(&jake, &added.id).await.unwrap();
    assert!(!health.ready);
    for said in [refused, health.message] {
        assert!(
            said.contains("Claude account `my work`")
                && said.contains("labby auth account login --provider claude 'my work'"),
            "{said}"
        );
    }
}

#[tokio::test]
async fn a_refused_login_is_explained_to_its_owner_only() {
    let (_dir, accounts) = fixture();
    let (jake, ada) = (owner("user-jake"), owner("user-ada"));
    let (account, _) = accounts.add_codex(&jake, "work").await.unwrap();
    let told = accounts
        .login_refused(&jake, &account.id, "Your plan has ended.")
        .await
        .unwrap();
    assert!(
        told.contains(
            "Codex did not accept the login of the account `work`: Your plan has ended. "
        ) && told.contains("labby auth account login --provider codex work"),
        "{told}"
    );
    assert_eq!(accounts.login_refused(&ada, &account.id, "").await, None);

    let of_the_machine = Account {
        machine_login: true,
        ..account.clone()
    };
    let told = login::refused(&of_the_machine, "");
    assert!(
        told.contains("run `codex login` on the machine") && !told.contains("labby auth"),
        "{told}"
    );

    // Else it would be read as an option.
    let dashed = Account {
        label: "-x".into(),
        ..account
    };
    assert!(login::sign_in_again(&dashed).contains(" --provider codex -- -x`"));
    let secret = accounts.add_codex(&jake, "sk-ant-oat01-made-up").await;
    assert!(!secret.unwrap_err().to_string().contains("made-up"));
}

#[tokio::test]
async fn claude_check_opens_the_sealed_token_only() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let added = accounts
        .add_claude(&jake, "personal", token("tok"))
        .await
        .unwrap();
    let health = accounts.check(&jake, &added.id).await.unwrap();
    assert!(health.ready);
    assert!(!health.message.contains("tok "));
    assert!(matches!(
        accounts.codex_login(&jake, &added.id).await,
        Err(AgentHostError::InvalidRequest(_))
    ));
}

#[tokio::test]
async fn removing_the_default_falls_back_only_when_one_account_is_left() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let a = accounts.add_claude(&jake, "a", token("ta")).await.unwrap();
    let b = accounts.add_claude(&jake, "b", token("tb")).await.unwrap();
    let c = accounts.add_claude(&jake, "c", token("tc")).await.unwrap();

    accounts.remove(&jake, &a.id).await.unwrap();
    assert!(matches!(
        accounts.resolve(&jake, ProviderKind::Claude, None).await,
        Err(AgentHostError::NotFound(_))
    ));

    accounts.remove(&jake, &b.id).await.unwrap();
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert_eq!(launch.account_id, c.id);
}

#[tokio::test]
async fn session_config_property_lists_the_owners_accounts() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    assert!(
        accounts
            .session_config_property(&jake, ProviderKind::Claude)
            .await
            .unwrap()
            .is_none()
    );
    let first = accounts
        .add_claude(&jake, "personal", token("t1"))
        .await
        .unwrap();
    let second = accounts
        .add_claude(&jake, "work", token("t2"))
        .await
        .unwrap();
    accounts.add_codex(&jake, "codex-only").await.unwrap();

    let property = accounts
        .session_config_property(&jake, ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(property.r#type, "string");
    assert_eq!(property.default, Some(first.id.as_str().into()));
    assert_eq!(
        property.r#enum,
        Some(vec![first.id.as_str().into(), second.id.as_str().into()])
    );
    assert_eq!(
        property.enum_labels,
        Some(vec!["personal".to_owned(), "work".to_owned()])
    );
    assert_eq!(property.session_mutable, Some(false));
    let wire = serde_json::to_string(&property).unwrap();
    assert!(!wire.contains("t1") && !wire.contains("t2"));
}

#[tokio::test]
async fn accounts_survive_reopening_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("accounts.sqlite3");
    let jake = owner("user-jake");
    let added = {
        let accounts =
            Accounts::open(&database, dir.path().join("codex"), Arc::new(TestSealer)).unwrap();
        accounts
            .add_claude(&jake, "personal", token("tok"))
            .await
            .unwrap()
    };
    let accounts =
        Accounts::open(&database, dir.path().join("codex"), Arc::new(TestSealer)).unwrap();
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert_eq!(launch.account_id, added.id);
    assert_eq!(launch.env[CLAUDE_TOKEN_ENV].expose(), "tok");
}

#[test]
fn a_newer_schema_is_refused() {
    let mut connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.pragma_update(None, "user_version", 99).unwrap();
    assert!(matches!(
        store::migrate(&mut connection, Vec::new),
        Err(AgentHostError::Conflict(_))
    ));
}

#[test]
fn malformed_account_ids_never_become_paths() {
    let root = Path::new("/tmp/codex");
    assert!(codex::home(root, &AccountId::new("../escape")).is_err());
    assert!(codex::home(root, &AccountId::new(uuid::Uuid::new_v4().to_string())).is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_codex_cleanup_keeps_the_account_for_a_retry() {
    use std::os::unix::fs::PermissionsExt as _;

    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    let locked = login.codex_home.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("auth.json"), "{}").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();

    if accounts.remove(&jake, &account.id).await.is_ok() {
        // Running as root: permissions do not stop the delete.
        return;
    }
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(accounts.list(&jake, None).await.unwrap().len(), 1);
    accounts.remove(&jake, &account.id).await.unwrap();
    assert!(!login.codex_home.exists());
}

#[test]
fn opening_an_initialized_file_twice_keeps_one_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("accounts.sqlite3");
    let mut first = rusqlite::Connection::open(&path).unwrap();
    let mut second = rusqlite::Connection::open(&path).unwrap();
    store::migrate(&mut first, Vec::new).unwrap();
    store::migrate(&mut second, Vec::new).unwrap();
}

#[tokio::test]
async fn custom_agents_bring_their_own_login() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let happier = ProviderKind::from_name("happier").unwrap();
    // No account is needed, and a stored id from an earlier start resolves the same way.
    for requested in [None, Some(AccountId::new("happier:own-login"))] {
        let launch = accounts
            .resolve(&jake, happier, requested.as_ref())
            .await
            .unwrap();
        assert_eq!(launch.account_id.as_str(), "happier:own-login");
        assert!(launch.env.is_empty());
    }
    assert!(
        accounts
            .session_config_property(&jake, happier)
            .await
            .unwrap()
            .is_none()
    );
}

#[test]
fn provider_names_round_trip_and_refuse_bad_names() {
    let happier = ProviderKind::from_name("happier").unwrap();
    assert_eq!(happier, ProviderKind::from_name("happier").unwrap());
    assert_eq!(
        serde_json::to_value(happier).unwrap(),
        serde_json::json!("happier")
    );
    assert_eq!(
        serde_json::from_value::<ProviderKind>(serde_json::json!("codex")).unwrap(),
        ProviderKind::Codex
    );
    assert!(!happier.has_accounts() && ProviderKind::Claude.has_accounts());
    for bad in ["", "Happier", "1st", "has space", "a/b", &"x".repeat(33)] {
        assert!(ProviderKind::from_name(bad).is_err(), "{bad:?}");
    }
}

/// Accounts on a made-up machine whose own logins only `user-jake` may use.
pub(super) fn on_a_machine() -> (tempfile::TempDir, Accounts) {
    let (dir, accounts) = fixture();
    let accounts = accounts.on_machine(owner("user-jake"), &dir.path().join("home"));
    (dir, accounts)
}

impl Accounts {
    /// On a made-up machine with this home, whose logins are open to `owner`.
    pub(crate) fn on_machine(mut self, owner: OwnerId, home: &Path) -> Self {
        let codex_home = home.join(".codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::write(codex_home.join("auth.json"), "the machine's login").unwrap();
        self.machine = machine::Machine {
            owners: vec![owner],
            home: Some(home.to_path_buf()),
            claude_config: None,
            codex_home: Some(codex_home),
        };
        self
    }
}

/// Its chats name the account, so they are its own again. Nothing else that
/// was set for it comes back by itself.
#[tokio::test]
async fn the_machines_login_added_again_is_the_same_account() {
    let (_dir, accounts) = on_a_machine();
    let jake = owner("user-jake");
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let add = |label| accounts.add_machine_login(&jake, provider, label);
        let before = add("machine").await.unwrap();
        accounts.set_default(&jake, &before.id).await.unwrap();
        let members = vec![before.id.clone()];
        let pool = accounts.create_pool(&jake, provider.as_str(), members);
        let pool = pool.await.unwrap();
        let began = Instant::now();
        accounts.remove(&jake, &before.id).await.unwrap();
        let gone = accounts.resolve(&jake, provider, Some(&before.id)).await;
        let gone = gone.unwrap_err();
        assert_eq!(gone.kind(), "not_found");
        assert!(gone.to_string().contains("--machine-login"), "{gone}");

        let again = add("another name").await.unwrap();
        assert_eq!(again.id, before.id);
        assert!(!again.is_default);
        let launch = accounts.resolve(&jake, provider, Some(&before.id)).await;
        assert_eq!(launch.unwrap().account_id, before.id);
        // Agents that run on it since before still do.
        assert!(!accounts.claude_reports.is_old_login(&before.id, began));
        let pools = accounts.pools(&jake).await.unwrap();
        let left = pools.iter().find(|other| other.id == pool.id).unwrap();
        assert_eq!((left.accounts.len(), &left.active), (0, &None));
        // Put back, it still waits for its owner to pick it.
        let change = PoolChange {
            accounts: Some(vec![again.id.clone()]),
            ..PoolChange::default()
        };
        let back = accounts.update_pool(&jake, &pool.id, change).await.unwrap();
        assert_eq!((back.accounts, back.active), (vec![again.id], None));
    }
}

/// Another person's, agent's or folder's login is never taken for it.
#[tokio::test]
async fn only_the_same_login_of_the_machine_is_the_same_account() {
    let (dir, mut accounts) = on_a_machine();
    let (jake, eli) = (owner("user-jake"), owner("user-eli"));
    accounts.machine.owners.push(eli.clone());
    let mut ids = Vec::new();
    for elsewhere in [false, true] {
        if elsewhere {
            let folder = Some(dir.path().join("elsewhere"));
            accounts.machine.claude_config.clone_from(&folder);
            accounts.machine.codex_home = folder;
        }
        for who in [&jake, &eli] {
            for provider in [ProviderKind::Claude, ProviderKind::Codex] {
                let added = accounts.add_machine_login(who, provider, "machine").await;
                let id = added.unwrap().id;
                assert!(is_machine_login(&id));
                accounts.remove(who, &id).await.unwrap();
                ids.push(id);
            }
        }
    }
    // Nor does one that stays an account when Labby gets another folder.
    let codex = accounts.add_machine_login(&jake, ProviderKind::Codex, "machine");
    let codex = codex.await.unwrap().id;
    accounts.machine.codex_home = Some(dir.path().join("home/.codex"));
    let moved = accounts.resolve(&jake, ProviderKind::Codex, Some(&codex));
    let moved = moved.await.unwrap_err();
    assert_eq!(moved.kind(), "invalid_param");
    assert!(moved.to_string().contains("CODEX_HOME"), "{moved}");
    let health = accounts.check(&jake, &codex).await.unwrap();
    assert!(!health.ready && health.message.contains("CODEX_HOME"));
    let different: std::collections::BTreeSet<_> = ids.iter().map(AccountId::as_str).collect();
    assert_eq!(different.len(), 8, "{ids:?}");
    // Naming the usual folder leads to the same chats.
    accounts.machine.claude_config = Some(dir.path().join("home/.claude"));
    let named = accounts.add_machine_login(&jake, ProviderKind::Claude, "machine");
    assert_eq!(named.await.unwrap().id, ids[0]);
}

#[tokio::test]
async fn the_machines_login_is_only_for_owners_the_configuration_names() {
    let (_dir, mut accounts) = on_a_machine();
    let (jake, link) = (owner("user-jake"), owner("static-bearer"));
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let refused = accounts.add_machine_login(&link, provider, "machine").await;
        let refused = refused.unwrap_err();
        assert_eq!(refused.kind(), "invalid_param");
        assert!(
            refused.to_string().contains("\"static-bearer\"")
                && refused.to_string().contains("everyone"),
            "{refused}"
        );
        let added = accounts
            .add_machine_login(&jake, provider, "machine")
            .await
            .unwrap();
        assert!(added.machine_login);
        // Knowing its id does not help another owner.
        assert!(matches!(
            accounts.resolve(&link, provider, Some(&added.id)).await,
            Err(AgentHostError::Forbidden)
        ));
        accounts.set_default(&jake, &added.id).await.unwrap();
    }

    // Taken off the list, it can no longer be used. A pick of it stays one, so
    // that it is refused and not swapped for another account.
    accounts.machine.owners.clear();
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let id = accounts.list(&jake, Some(provider)).await.unwrap()[0]
            .id
            .clone();
        for wanted in [Some(&id), None] {
            assert!(matches!(
                accounts.resolve(&jake, provider, wanted).await,
                Err(AgentHostError::InvalidRequest(_))
            ));
        }
        let health = accounts.check(&jake, &id).await.unwrap();
        assert!(!health.ready && health.message.contains("machine_login_owners"));
        let offered = accounts.session_config_property(&jake, provider).await;
        let choices = offered.unwrap().unwrap().r#enum.unwrap();
        assert_eq!(choices, [serde_json::json!(id.as_str())]);
    }
}

#[tokio::test]
async fn nobody_may_use_the_machines_login_unless_told() {
    let (_dir, accounts) = fixture();
    let refused = accounts
        .add_machine_login(&owner("user-jake"), ProviderKind::Claude, "machine")
        .await;
    assert!(matches!(refused, Err(AgentHostError::InvalidRequest(_))));
}

#[tokio::test]
async fn the_machines_login_runs_only_when_picked() {
    let (dir, accounts) = on_a_machine();
    let jake = owner("user-jake");
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let machine = accounts
            .add_machine_login(&jake, provider, "machine")
            .await
            .unwrap();
        assert!(!machine.is_default);
        assert!(matches!(
            accounts.resolve(&jake, provider, None).await,
            Err(AgentHostError::NotFound(_))
        ));
        let offered = accounts.session_config_property(&jake, provider).await;
        assert!(offered.unwrap().unwrap().default.is_none());

        let twice = accounts.add_machine_login(&jake, provider, "again").await;
        assert!(matches!(twice, Err(AgentHostError::Conflict(_))));

        let launch = accounts
            .resolve(&jake, provider, Some(&machine.id))
            .await
            .unwrap();
        assert_eq!(launch.account_id, machine.id);
        if provider == ProviderKind::Codex {
            let home = dir.path().join("home/.codex");
            assert_eq!(launch.env[CODEX_HOME_ENV].expose(), home.to_str().unwrap());
        } else {
            assert!(launch.env.is_empty());
        }

        accounts.set_default(&jake, &machine.id).await.unwrap();
        let launch = accounts.resolve(&jake, provider, None).await.unwrap();
        assert_eq!(launch.account_id, machine.id);
    }

    // A login of one's own goes on being the default of the first added.
    let (_dir, accounts) = on_a_machine();
    accounts
        .add_machine_login(&jake, ProviderKind::Claude, "machine")
        .await
        .unwrap();
    let own = accounts
        .add_claude(&jake, "own", token("tok"))
        .await
        .unwrap();
    assert!(own.is_default);

    // The only one of one's own runs unnamed, with the machine's beside it.
    let second = accounts
        .add_claude(&jake, "second", token("tok-2"))
        .await
        .unwrap();
    accounts.remove(&jake, &own.id).await.unwrap();
    let launch = accounts.resolve(&jake, ProviderKind::Claude, None).await;
    assert_eq!(launch.unwrap().account_id, second.id);
}

#[test]
fn the_machines_folders_are_the_ones_its_programs_use() {
    let dir = tempfile::tempdir().unwrap();
    let home = Some(dir.path().to_path_buf());
    let usual = machine::Machine::found(vec![], home.clone(), |_| Some("".into()));
    assert_eq!(usual.codex_home, Some(dir.path().join(".codex")));
    assert_eq!(usual.claude_config, None);
    assert!(usual.env(ProviderKind::Claude).unwrap().is_empty());

    let elsewhere = dir.path().join("elsewhere");
    let set = machine::Machine::found(vec![], home, |_| Some(elsewhere.clone().into()));
    assert_eq!(set.codex_home, Some(elsewhere.clone()));
    let env = set.env(ProviderKind::Claude).unwrap();
    assert_eq!(
        env["CLAUDE_CONFIG_DIR"].expose(),
        elsewhere.to_str().unwrap()
    );

    for home in [None, Some("".into()), Some("relative".into())] {
        let none = machine::Machine::found(vec![], home, |_| None);
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            assert!(matches!(
                none.env(provider),
                Err(AgentHostError::InvalidRequest(_))
            ));
        }
    }
}

/// Labby writes nothing in the machine's own Codex folder and never removes it.
#[cfg(unix)]
#[tokio::test]
async fn labby_leaves_the_machines_login_as_it_is() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, accounts) = on_a_machine();
    let (fake, ran) = (dir.path().join("fake"), dir.path().join("ran"));
    std::fs::write(&fake, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let accounts = accounts
        .with_codex_program(&fake)
        .with_claude_program(&fake);
    let jake = owner("user-jake");
    let mut added = Vec::new();
    for provider in [ProviderKind::Codex, ProviderKind::Claude] {
        let account = accounts
            .add_machine_login(&jake, provider, "machine")
            .await
            .unwrap();
        let login = accounts.codex_login(&jake, &account.id).await;
        let again = SignInFor::Existing(account.id.clone());
        let sign_in = accounts.sign_in(&jake, again).await;
        for refused in [
            login.unwrap_err().to_string(),
            sign_in.unwrap_err().to_string(),
        ] {
            assert!(refused.contains("this machine's own login"), "{refused}");
        }
        added.push(account);
    }
    let [codex, claude] = added.try_into().unwrap();
    accounts.remove(&jake, &claude.id).await.unwrap();
    let usage = accounts.usage(&jake, &codex.id).await.unwrap();
    assert!(usage.windows.is_empty() && usage.message.is_some());
    assert!(!ran.exists(), "a program was started on the login");
    accounts.remove(&jake, &codex.id).await.unwrap();
    assert_eq!(accounts.list(&jake, None).await.unwrap(), Vec::new());

    let home = dir.path().join("home/.codex");
    let left: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["auth.json"]);
    let login = std::fs::read_to_string(home.join("auth.json")).unwrap();
    assert_eq!(login, "the machine's login");
}

#[tokio::test]
async fn a_machine_without_a_codex_folder_says_so() {
    let (dir, accounts) = on_a_machine();
    let jake = owner("user-jake");
    let codex = accounts
        .add_machine_login(&jake, ProviderKind::Codex, "machine")
        .await
        .unwrap();
    std::fs::remove_dir_all(dir.path().join("home/.codex")).unwrap();
    let refused = accounts
        .resolve(&jake, ProviderKind::Codex, Some(&codex.id))
        .await;
    assert!(matches!(refused, Err(AgentHostError::InvalidRequest(_))));
    let health = accounts.check(&jake, &codex.id).await.unwrap();
    assert!(!health.ready && health.message.contains("codex login"));
}

/// The programs are asked with the same folders an agent gets, and nothing
/// else of Labby's.
#[cfg(unix)]
#[tokio::test]
async fn the_machines_login_is_checked_where_an_agent_would_use_it() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, mut accounts) = on_a_machine();
    accounts.machine.claude_config = Some(dir.path().join("claude-config"));
    let fake = dir.path().join("fake");
    std::fs::write(
        &fake,
        "#!/bin/sh\n[ -z \"$CARGO_MANIFEST_DIR\" ] || exit 1\ncase \"$1 $2\" in\n'login status') [ -f \"$CODEX_HOME/auth.json\" ];;\n'auth status') [ -f \"$CLAUDE_CONFIG_DIR/signed-in\" ];;\n*) exit 1;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let accounts = accounts
        .with_codex_program(&fake)
        .with_claude_program(&fake);
    let jake = owner("user-jake");
    let mut added = Vec::new();
    for provider in [ProviderKind::Codex, ProviderKind::Claude] {
        added.push(
            accounts
                .add_machine_login(&jake, provider, "machine")
                .await
                .unwrap(),
        );
    }
    assert!(accounts.check(&jake, &added[0].id).await.unwrap().ready);
    let claude = accounts.check(&jake, &added[1].id).await.unwrap();
    assert!(!claude.ready && claude.message.contains("claude auth login"));
    std::fs::create_dir(dir.path().join("claude-config")).unwrap();
    std::fs::write(dir.path().join("claude-config/signed-in"), "").unwrap();
    assert!(accounts.check(&jake, &added[1].id).await.unwrap().ready);
}

/// What every path that writes to or deletes a Codex home goes through, and
/// all that an older Labby knows of such an account, has no folder for it.
#[tokio::test]
async fn the_machines_login_never_leads_to_a_folder_or_token_of_labbys() {
    let (dir, accounts) = on_a_machine();
    let jake = owner("user-jake");
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let added = accounts
            .add_machine_login(&jake, provider, "machine")
            .await
            .unwrap();
        assert!(codex::home(&dir.path().join("codex"), &added.id).is_err());
        let record = accounts.owned(&jake, &added.id).await.unwrap();
        assert!(accounts.claude_token(&record).is_err());
    }
}

#[test]
fn a_codex_session_is_copied_and_only_its_newest_copy_counts() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    let day = "sessions/2026/12/25";
    let id = "01a2abf9-7ca2-70d2-a50c-aa72af722c66";
    let name = format!("rollout-2026-12-25T06-53-04-{id}.jsonl");
    for home in [&a, &b] {
        std::fs::create_dir_all(home.join(day)).unwrap();
    }
    std::fs::write(a.join(day).join(&name), "{}").unwrap();
    std::fs::write(a.join(day).join("rollout-other.jsonl"), "other").unwrap();
    // From when it ran under b before, compressed since.
    std::fs::write(b.join(day).join(format!("{name}.zst")), "old").unwrap();
    codex::copy_session(&a, &b, id).unwrap();
    let files: Vec<_> = std::fs::read_dir(b.join(day))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(files, [name.clone()]);
    assert_eq!(std::fs::read(b.join(day).join(&name)).unwrap(), b"{}");
    assert!(a.join(day).join(&name).exists());

    let unknown = uuid::Uuid::new_v4().to_string();
    let missing = codex::copy_session(&a, &b, &unknown);
    assert!(matches!(missing, Err(AgentHostError::NotFound(_))));
    assert!(codex::copy_session(&a, &b, "../x").is_err());
}

/// A delete takes no original from a fork that lives in the same home.
#[test]
fn a_copy_stays_while_a_fork_needs_it_or_may() {
    let dir = tempfile::tempdir().unwrap();
    let [first, fork] = [
        "01a2ac1b-8af8-72f0-8b43-000000000001",
        "01a2ac1b-8dda-7570-8118-000000000002",
    ]
    .map(str::to_owned);
    let day = dir.path().join("sessions/2026/12/25");
    let copy = |id: &str| codex::copy_in(dir.path(), id, &[]).unwrap();
    assert_eq!(copy(&first), codex::Kept::Missing);
    std::fs::create_dir_all(&day).unwrap();
    let file = |id: &str| day.join(format!("rollout-x-{id}.jsonl"));
    std::fs::write(file(&first), "{\"payload\":{}}\n").unwrap();
    assert_eq!(copy(&first), codex::Kept::Free);
    let meta = serde_json::json!({"payload": {"history_base": {"thread_id": first}}});
    std::fs::write(file(&fork), format!("{meta}\n")).unwrap();
    assert_eq!(copy(&first), codex::Kept::Needed);
    assert_eq!(copy(&fork), codex::Kept::Free);
    let both = codex::copy_in(dir.path(), &first, std::slice::from_ref(&fork));
    assert_eq!(both.unwrap(), codex::Kept::Free, "the fork goes too");

    // Compressed, it cannot be read, and may be a fork of an earlier one only.
    std::fs::rename(file(&fork), day.join(format!("rollout-x-{fork}.jsonl.zst"))).unwrap();
    assert_eq!(copy(&first), codex::Kept::Unclear);
    assert_eq!(copy(&fork), codex::Kept::Free);
    let last = "01a2ac1b-8dda-7570-8118-000000000003";
    std::fs::write(file(last), "{\"payload\":{}}\n").unwrap();
    assert_eq!(copy(last), codex::Kept::Free);
}

/// A fork that moved took its original's file along. Deleting the original
/// leaves that file while the fork is there.
#[tokio::test]
async fn deleting_a_chat_leaves_its_moved_fork_whole() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let mut homes = Vec::new();
    let mut ids = Vec::new();
    for label in ["one", "two", "three"] {
        let (account, login) = accounts.add_codex(&jake, label).await.unwrap();
        homes.push(login.codex_home);
        ids.push(account.id);
    }
    let [first, fork] = [1, 2].map(|n| uuid::Uuid::from_u128(n).to_string());
    let day = homes[0].join("sessions/2026/12/25");
    std::fs::create_dir_all(&day).unwrap();
    let meta = serde_json::json!({"payload": {"history_base": {"thread_id": first}}});
    std::fs::write(day.join(format!("rollout-x-{first}.jsonl")), "{}\n").unwrap();
    std::fs::write(
        day.join(format!("rollout-x-{fork}.jsonl")),
        format!("{meta}\n"),
    )
    .unwrap();
    codex::copy_session(&homes[0], &homes[1], &fork).unwrap();
    codex::copy_session(&homes[0], &homes[2], &first).unwrap();

    let copies = async |at: &AccountId, session: &str| {
        let copies = accounts
            .copies(&jake, ProviderKind::Codex, at, session, &[])
            .await?;
        Ok::<_, AgentHostError>(
            copies
                .into_iter()
                .map(|copy| copy.account_id)
                .collect::<Vec<_>>(),
        )
    };
    // The chat is with the third now. The first two still have the fork.
    assert_eq!(
        copies(&ids[2], &first).await.unwrap(),
        Vec::<AccountId>::new()
    );
    let refused = copies(&ids[1], &first).await;
    assert!(
        matches!(refused, Err(AgentHostError::Conflict(_))),
        "{refused:?}"
    );
    // With the fork gone, nothing needs the chat any more.
    assert_eq!(copies(&ids[1], &fork).await.unwrap(), [ids[0].clone()]);
    for home in &homes[..2] {
        let day = home.join("sessions/2026/12/25");
        std::fs::remove_file(day.join(format!("rollout-x-{fork}.jsonl"))).unwrap();
    }
    let mut left = copies(&ids[2], &first).await.unwrap();
    left.sort_by_key(ToString::to_string);
    let mut both = ids[..2].to_vec();
    both.sort_by_key(ToString::to_string);
    assert_eq!(left, both);
}

/// Codex 0.180 does not open a fork without the file of its original.
#[test]
fn a_codex_fork_brings_its_originals_along() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    let [first, second, third] = [1, 2, 3].map(|n| uuid::Uuid::from_u128(n).to_string());
    let file = |home: &std::path::Path, id: &str| {
        let folder = if id == first {
            "archived_sessions"
        } else {
            "sessions/2026/12/25"
        };
        std::fs::create_dir_all(home.join(folder)).unwrap();
        home.join(folder).join(format!("rollout-x-{id}.jsonl"))
    };
    let meta = |base: Option<&str>| {
        let base = base.map(|id| serde_json::json!({ "thread_id": id }));
        format!(
            "{}\n",
            serde_json::json!({ "payload": { "history_base": base } })
        )
    };
    std::fs::write(file(&a, &first), meta(None)).unwrap();
    std::fs::write(file(&a, &second), meta(Some(&first)) + "more").unwrap();
    std::fs::write(file(&a, &third), meta(Some(&second))).unwrap();
    // The first one goes on under b, and an older copy of the second is there.
    std::fs::write(file(&b, &first), meta(None) + "went on").unwrap();
    std::fs::write(file(&b, &second), meta(Some(&first))).unwrap();
    codex::copy_session(&a, &b, &third).unwrap();
    let read = |id: &str| std::fs::read_to_string(file(&b, id)).unwrap();
    assert_eq!(read(&first), meta(None) + "went on");
    assert_eq!(read(&second), meta(Some(&first)) + "more");
    assert_eq!(read(&third), meta(Some(&second)));

    std::fs::remove_file(file(&a, &first)).unwrap();
    assert!(codex::copy_session(&a, &b, &third).is_err());
}

#[tokio::test]
async fn usable_accounts_are_those_signed_in_and_a_new_sign_in_shows() {
    let (dir, accounts) = fixture();
    let (jake, eli) = (owner("user-jake"), owner("user-eli"));
    let claude = accounts
        .add_claude(&jake, "personal", token("tok-one"))
        .await
        .unwrap();
    let (codex, _) = accounts.add_codex(&eli, "work").await.unwrap();
    let usable = async || accounts.usable().await.unwrap();

    // Codex is not signed in yet, and nobody's login is in what tells them apart.
    let first = usable().await;
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!((&first[0].owner, &first[0].account), (&jake, &claude.id));
    assert!(!first[0].login.contains("tok"), "{first:?}");
    assert_eq!(usable().await, first);

    let home = dir.path().join("codex").join(codex.id.as_str());
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(LOGIN_FILE), "{}").unwrap();
    assert_eq!(usable().await.len(), 2);
    let sealed = accounts.sealed(&claude.id, &token("tok-two")).unwrap();
    let (of, id) = (jake.clone(), claude.id.clone());
    let reseal =
        move |connection: &mut rusqlite::Connection| store::reseal(connection, &of, &id, &sealed);
    accounts.blocking(reseal).await.unwrap();
    let now = usable().await;
    let now = now.iter().find(|one| one.account == claude.id).unwrap();
    assert_ne!(now.login, first[0].login);
}

#[tokio::test]
async fn a_session_runs_under_the_account_it_names_or_the_default() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let first = accounts
        .add_claude(&jake, "one", token("tok-one"))
        .await
        .unwrap();
    let second = accounts
        .add_claude(&jake, "two", token("tok-two"))
        .await
        .unwrap();
    let under = async |who: &OwnerId, provider, asked: Option<&AccountId>| {
        accounts.runs_under(who, provider, asked).await
    };
    assert_eq!(
        under(&jake, ProviderKind::Claude, None).await,
        Some(first.id.clone())
    );
    assert_eq!(
        under(&jake, ProviderKind::Claude, Some(&second.id)).await,
        Some(second.id)
    );
    assert_eq!(
        under(&jake, ProviderKind::Codex, Some(&first.id)).await,
        None
    );
    assert_eq!(
        under(&owner("user-eli"), ProviderKind::Claude, Some(&first.id)).await,
        None
    );
}

#[tokio::test]
async fn continue_here_keeps_the_id_and_excludes_unfinished_chats() {
    use crate::{
        SessionStore as _, host::Host, map::AcpMapper, provider::AcpProviderRuntime,
        store::SqliteSessionStore,
    };
    let (dir, mut accounts) = on_a_machine();
    let config = dir.path().join("home/.claude");
    accounts.machine.claude_config = Some(config.clone());
    let project = config.join("projects/work");
    std::fs::create_dir_all(&project).unwrap();
    let me = owner("user-jake");
    let provider = ProviderKind::Claude;
    let login = accounts
        .add_machine_login(&me, provider, "here")
        .await
        .unwrap()
        .id;
    let (events, _rx) = tokio::sync::mpsc::channel(8);
    let runtime = Arc::new(AcpProviderRuntime::new(Default::default(), events.clone()));
    let store = SqliteSessionStore::memory().unwrap();
    let host = Host::new(
        Default::default(),
        store.clone(),
        runtime,
        Arc::new(accounts),
        AcpMapper::new(events),
    );
    let id = uuid::Uuid::new_v4().to_string();
    let path = project.join(format!("{id}.jsonl"));
    let user = serde_json::json!({"type":"user","sessionId":id,"cwd":dir.path(),"message":{"content":"blue jay"}});
    std::fs::write(&path, user.to_string()).unwrap();
    let forbidden = host
        .chat_history(&owner("other"), provider, &login, &id, None)
        .await;
    assert!(forbidden.is_err());
    let resume = || host.continue_chat(&me, provider, &login, &id);
    assert!(matches!(resume().await, Err(AgentHostError::Conflict(_))));
    assert!(store.list_sessions(&me).await.unwrap().is_empty());
    let end = serde_json::json!({"type":"assistant","sessionId":id,"message":{"stop_reason":"end_turn","content":"hello"}});
    let contents = format!("{user}\n{end}\n");
    std::fs::write(&path, &contents).unwrap();
    #[cfg(unix)]
    {
        let pid = std::process::id();
        let record = config.join("sessions").join(format!("{pid}.json"));
        std::fs::create_dir_all(config.join("sessions")).unwrap();
        let writer = serde_json::json!({"pid":pid,"sessionId":id,"status":"waiting","updatedAt":jiff::Timestamp::now().as_millisecond()});
        std::fs::write(&record, writer.to_string()).unwrap();
        let page = host
            .chat_history(&me, provider, &login, &id, None)
            .await
            .unwrap();
        assert_eq!(page["status"], "waiting");
        assert!(matches!(resume().await, Err(AgentHostError::Conflict(_))));
        assert!(store.list_sessions(&me).await.unwrap().is_empty());
        std::fs::remove_file(record).unwrap();
    }
    let added = resume().await.unwrap();
    assert!(added[0].session.is_some());
    let records = store.list_sessions(&me).await.unwrap();
    assert_eq!(records[0].provider_session_id.as_ref(), Some(&id));
    assert_eq!(records[0].working_directories, [dir.path()]);
    let outside = host
        .outside_chats(&me, provider, &login, None, 10, false)
        .await
        .unwrap();
    assert!(outside.chats.is_empty());
    assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
}

#[tokio::test]
async fn outside_first_page_of_two_thousand_chats() {
    use crate::{
        host::Host, map::AcpMapper, provider::AcpProviderRuntime, store::SqliteSessionStore,
    };
    let (dir, mut accounts) = on_a_machine();
    let config = dir.path().join("home/.claude");
    accounts.machine.claude_config = Some(config.clone());
    let project = config.join("projects/work");
    std::fs::create_dir_all(&project).unwrap();
    let me = owner("user-jake");
    let provider = ProviderKind::Claude;
    let login = accounts
        .add_machine_login(&me, provider, "here")
        .await
        .unwrap()
        .id;
    let (events, _rx) = tokio::sync::mpsc::channel(8);
    let runtime = Arc::new(AcpProviderRuntime::new(Default::default(), events.clone()));
    let host = Host::new(
        Default::default(),
        SqliteSessionStore::memory().unwrap(),
        runtime,
        Arc::new(accounts),
        AcpMapper::new(events),
    );
    for _ in 0..2000 {
        let id = uuid::Uuid::new_v4().to_string();
        let row = serde_json::json!({"sessionId":id,"type":"user","message":{"content":"hello"},"cwd":dir.path()});
        std::fs::write(project.join(format!("{id}.jsonl")), row.to_string()).unwrap();
    }
    let page = || host.outside_chats(&me, provider, &login, None, 50, false);
    let start = std::time::Instant::now();
    let first = page().await.unwrap();
    let cold = start.elapsed();
    let start = std::time::Instant::now();
    let again = page().await.unwrap();
    eprintln!(
        "2000 sessions, first page {cold:?}, refresh {:?}",
        start.elapsed()
    );
    assert_eq!(first.chats.len(), 50);
    assert_eq!(first.chats[0].id, again.chats[0].id);
    let next = host
        .outside_chats(
            &me,
            provider,
            &login,
            first.next_cursor.as_deref(),
            50,
            false,
        )
        .await
        .unwrap();
    assert!(
        next.chats
            .iter()
            .all(|new| first.chats.iter().all(|one| one.id != new.id))
    );
}
