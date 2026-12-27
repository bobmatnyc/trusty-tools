//! The destination check of `secrets.grant` and `secrets.resolve` (#14196).
//!
//! A child of `wire_tests`, so it shares that module's fixture, fake process
//! table and grant helpers. Every test keeps two files apart: the account's
//! own config, which the server must read, and the file `--machine-config`
//! names, which lists the sites as a decoy and must never count.
//!
//! Test: itself.

use super::*;
use crate::api::SiteOrigin;
use crate::api::methods::{ExecGrantRequest, ResolveRequest};

const SITE: &str = "https://preview.example.com";
const OTHER_SITE: &str = "https://other.example.com";
/// `API_KEY` for [`SITE`] and [`OTHER_SITE`], under a differently cased name.
/// The default backend is named, so every host runs one path.
const LISTED: &str = "secrets:\n  default_backend: keychain\n  header_sites:\n    ACME/Web:\n      API_KEY: ['https://preview.example.com', 'https://other.example.com']\n";

fn site(origin: &str) -> SiteOrigin {
    SiteOrigin::new(origin).unwrap()
}

/// A server whose backend opens are counted and whose account config is
/// `account.yaml`, apart from `--machine-config`.
struct Sites {
    fx: Fixture,
    grants: Arc<GrantRegistry>,
    opens: Arc<AtomicUsize>,
    server: Running,
}

impl Sites {
    /// Start with `API_KEY` in the project vault, the account file holding
    /// `account`, and this process under an agent when `agent`.
    async fn start(account: Option<&str>, agent: bool) -> Self {
        let fx = fixture();
        seed(&fx, "API_KEY", SENTINEL_VALUE, true);
        // The decoy: the spawner's file lists the site and must not count.
        std::fs::write(&fx.settings.machine_config, LISTED).unwrap();
        let procs = procs_with_me();
        if agent {
            procs.set_agent(10);
        }
        let opens = Arc::new(AtomicUsize::new(0));
        let (counter, base) = (Arc::clone(&opens), fx.backends());
        let factory: BackendFactory = Arc::new(move |id: &BackendId| {
            counter.fetch_add(1, Ordering::SeqCst);
            base(id)
        });
        let mut state = fx.state(factory);
        let grants = Arc::new(GrantRegistry::new(
            procs,
            Arc::new(FakeClock::at(T0)),
            DEFAULT_MAX_TTL,
        ));
        state.grants = Arc::clone(&grants);
        state.file_consent_config = Some(Self::account_file(&fx));
        if let Some(text) = account {
            std::fs::write(Self::account_file(&fx), text).unwrap();
        }
        let server = fx.start_state(state).await;
        Self {
            fx,
            grants,
            opens,
            server,
        }
    }

    fn account_file(fx: &Fixture) -> PathBuf {
        fx.tmp.path().join("account.yaml")
    }

    /// Replace the account file; `None` removes it.
    fn account(&self, text: Option<&str>) {
        let path = Self::account_file(&self.fx);
        match text {
            Some(text) => std::fs::write(path, text).unwrap(),
            None => std::fs::remove_file(path).unwrap(),
        }
    }

    async fn grant(&self, keys: &[&str], destination: Option<&str>) -> RpcResponse {
        let mut request = ExecGrantRequest::new(me(), keys.iter().map(|k| key(k)), 600);
        request.destination = destination.map(site);
        let mut params = serde_json::to_value(request).unwrap();
        params["project"] = json!(self.fx.project());
        call(&self.fx.settings.socket, method::GRANT, params).await
    }

    async fn token(&self, keys: &[&str], destination: Option<&str>) -> String {
        let answer = ok(self.grant(keys, destination).await);
        answer["token"].as_str().unwrap().to_owned()
    }

    async fn resolve(&self, token: &str, name: &str, destination: Option<&str>) -> RpcResponse {
        let mut request = ResolveRequest::new(token, key(name));
        request.destination = destination.map(site);
        let params = serde_json::to_value(request).unwrap();
        call(&self.fx.settings.socket, method::RESOLVE, params).await
    }

    fn opened(&self) -> usize {
        self.opens.load(Ordering::SeqCst)
    }
}

/// The reply is `site_not_listed`, names `name` and `origin`, has no value.
fn assert_not_listed(response: &RpcResponse, name: &str, origin: &str) {
    assert_no_value(response);
    let error = response.error.as_ref().unwrap();
    assert_eq!(error.code, -32091, "{error:?}");
    assert_eq!(error.data, Some(json!({"kind": "site_not_listed"})));
    assert!(error.message.contains(name), "{}", error.message);
    assert!(error.message.contains(origin), "{}", error.message);
}

/// Why: the refusal tells the user which file to edit, wherever it is, and
/// says so when the server has none.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_refusal_names_the_file_the_server_read() {
    const START: &str = "secrets.grant: API_KEY is not allowed for https://preview.example.com: the site is not listed for that key under acme/web in secrets.header_sites of ";
    let mut s = Sites::start(None, false).await;
    let path = Sites::account_file(&s.fx).display().to_string();
    let refused = s.grant(&["API_KEY"], Some(SITE)).await;
    assert_not_listed(&refused, "API_KEY", SITE);
    assert_eq!(
        refused.error.unwrap().message,
        format!("{START}the machine config {path}; the key was not read")
    );

    s.server.stop().await;
    let (mut state, _) = state_with(&s.fx, procs_with_me());
    state.file_consent_config = None;
    s.server = s.fx.start_state(state).await;
    let refused = s.grant(&["API_KEY"], Some(SITE)).await;
    s.server.stop().await;
    assert_eq!(
        refused.error.unwrap().message,
        format!(
            "{START}this account's machine config (this server has none to read); the key was not read"
        )
    );
}

/// Why: point 1 — a listed site gets the value; the project name compares
/// without case, and both records name the site. A key from the shared owner
/// vault is listed under the project too.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_listed_origin_resolves_and_is_audited() {
    let s = Sites::start(Some(LISTED), false).await;
    let token = s.token(&["API_KEY"], Some(SITE)).await;
    let answer = ok(s.resolve(&token, "API_KEY", Some(SITE)).await);
    assert_eq!(answer["value"], SENTINEL_VALUE);

    let store = SecretStore::new(
        Arc::clone(&s.fx.keychain) as Arc<dyn SecretBackend>,
        NamesIndex::at(&s.fx.settings.index_root),
    );
    store
        .set(
            &vault("trusty/acme"),
            &key("SHARED_KEY"),
            &SecretValue::new(OPEN_VALUE),
        )
        .unwrap();
    let refused = s.grant(&["SHARED_KEY"], Some(SITE)).await;
    assert_not_listed(&refused, "SHARED_KEY", SITE);
    s.account(Some(&LISTED.replace("API_KEY", "SHARED_KEY")));
    let token = s.token(&["SHARED_KEY"], Some(SITE)).await;
    let answer = ok(s.resolve(&token, "SHARED_KEY", Some(SITE)).await);
    s.server.stop().await;
    assert_eq!(answer["value"], OPEN_VALUE);

    let all = records(&s.fx);
    assert_eq!(all.len(), 5, "{all:?}");
    assert!(all.iter().all(|r| r.destination == Some(site(SITE))));
}

/// Why: points 2 and 5 — an unlisted origin is refused at the grant, before
/// a backend opens; the refusal and its one record name the key and the site.
/// The registrar is an agent, whose grant otherwise opens the backend for the
/// deny check, so an open here means the check ran too late.
/// Red when `require_listed` is removed from `grant`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_unlisted_origin_is_refused_before_any_backend_opens() {
    let s = Sites::start(Some(LISTED), true).await;
    let unlisted = [
        "https://preview.example.com:8443",
        "https://a.preview.example.com",
        "https://example.com",
        "http://localhost",
    ];
    for origin in unlisted {
        let refused = s.grant(&["API_KEY"], Some(origin)).await;
        assert_not_listed(&refused, "API_KEY", origin);
    }
    assert_eq!(s.opened(), 0, "a backend was opened for an unlisted site");
    assert_eq!(s.grants.has_unexpired(), Ok(false), "nothing was minted");
    // The control: the same agent's listed grant does open the backend.
    s.token(&["API_KEY"], Some(SITE)).await;
    assert!(s.opened() > 0);
    s.server.stop().await;

    let all = records(&s.fx);
    assert_eq!(all.len(), unlisted.len() + 1, "{all:?}");
    for (record, origin) in all.iter().zip(unlisted) {
        assert_eq!(
            shape(record),
            (
                AuditMethod::Grant,
                AuditDecision::Deny,
                Some("site_not_listed"),
                Some("API_KEY")
            )
        );
        assert_eq!(record.destination, Some(site(origin)));
    }
}

/// Why: points 2 and 4 of #14196, fail closed — with the list missing,
/// empty, unreadable or malformed, or the entry a wildcard, neither a grant
/// nor a resolve under an older grant passes, and no backend opens.
/// Red when a file that does not load counts as "no limit".
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_missing_or_malformed_list_refuses() {
    let s = Sites::start(Some(LISTED), false).await;
    let token = s.token(&["API_KEY"], Some(SITE)).await;
    let entry = |sites: &str| format!("secrets:\n  header_sites: {sites}\n");
    let bad = [
        None,
        Some(String::new()),
        Some("secrets: {}\n".to_owned()),
        Some("secrets: [unclosed\n".to_owned()),
        Some(entry("'https://preview.example.com'")),
        Some(entry("['https://preview.example.com']")),
        Some(entry("{acme/web: 'https://preview.example.com'}")),
        Some(entry(
            "{acme/web: {API_KEY: 'https://preview.example.com'}}",
        )),
        Some(entry(
            "{acme/web: {API_KEY: [{a: b}, 'https://preview.example.com']}}",
        )),
        Some(entry("{acme/web: {API_KEY: []}}")),
        Some(entry("{acme/web: {API_KEY: ['*', 'https://*']}}")),
        Some(entry(
            "{acme/web: {API_KEY: ['https://preview.example.com/']}}",
        )),
        Some(entry("{acme/web: {'*': ['https://preview.example.com']}}")),
        Some(entry(
            "{acme/other: {API_KEY: ['https://preview.example.com']}}",
        )),
        Some(entry("{'*': {API_KEY: ['https://preview.example.com']}}")),
    ];
    for text in bad {
        s.account(text.as_deref());
        for refused in [
            s.grant(&["API_KEY"], Some(SITE)).await,
            s.resolve(&token, "API_KEY", Some(SITE)).await,
        ] {
            assert!(refused.error.is_some(), "allowed by {text:?}");
            assert_not_listed(&refused, "API_KEY", SITE);
        }
        s.account(Some(LISTED));
    }
    // Not a regular file: cannot be read at all.
    let path = Sites::account_file(&s.fx);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let refused = s.resolve(&token, "API_KEY", Some(SITE)).await;
    assert_not_listed(&refused, "API_KEY", SITE);
    assert_eq!(s.opened(), 0, "a backend was opened with no usable list");
    s.server.stop().await;
}

/// Why: point 3 — leaving the site out, or naming another listed one, never
/// opens a grant made for a site; and a grant made for none never opens for a
/// resolve that names one, so a broker that always names its site refuses it.
/// Red when `resolve` does not compare the two destinations.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_resolve_cannot_leave_out_or_change_the_destination() {
    let s = Sites::start(Some(LISTED), false).await;
    let for_site = s.token(&["API_KEY"], Some(SITE)).await;
    let for_none = s.token(&["API_KEY"], None).await;
    for (token, destination) in [
        (&for_site, None),
        (&for_site, Some(OTHER_SITE)),
        (&for_none, Some(SITE)),
    ] {
        let refused = s.resolve(token, "API_KEY", destination).await;
        assert_no_value(&refused);
        assert_eq!(
            fixed_error(&refused, method::RESOLVE),
            ErrorKind::GrantRefused
        );
    }
    assert_eq!(s.opened(), 0);
    for (token, destination) in [(&for_site, Some(SITE)), (&for_none, None)] {
        let answer = ok(s.resolve(token, "API_KEY", destination).await);
        assert_eq!(answer["value"], SENTINEL_VALUE);
    }
    s.server.stop().await;
}

/// Why: point 4 — a request with one unlisted key is refused whole; the
/// record and the reply name that key, and nothing is minted.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_one_unlisted_key_refuses_the_whole_grant() {
    let s = Sites::start(Some(LISTED), false).await;
    seed(&s.fx, "SECOND_KEY", OPEN_VALUE, true);
    let refused = s.grant(&["API_KEY", "SECOND_KEY"], Some(SITE)).await;
    s.server.stop().await;
    assert_not_listed(&refused, "SECOND_KEY", SITE);
    assert_eq!(s.grants.has_unexpired(), Ok(false), "nothing was minted");
    let all = records(&s.fx);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(shape(&all[0]).3, Some("SECOND_KEY"));
}

/// Why: point 7 — an edit counts at the next call of the running server: a
/// removed site stops a live grant with no backend opened and leaves a deny
/// record, and an added one lets the same grant resolve.
/// Red when `require_listed` is removed from `resolve`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_list_edit_counts_without_a_restart() {
    let s = Sites::start(Some(LISTED), false).await;
    let token = s.token(&["API_KEY"], Some(SITE)).await;
    s.account(Some(&LISTED.replace(SITE, "https://moved.example.com")));
    let refused = s.resolve(&token, "API_KEY", Some(SITE)).await;
    assert_not_listed(&refused, "API_KEY", SITE);
    assert_eq!(s.opened(), 0);
    s.account(Some(LISTED));
    let answer = ok(s.resolve(&token, "API_KEY", Some(SITE)).await);
    s.server.stop().await;
    assert_eq!(answer["value"], SENTINEL_VALUE);
    let all = records(&s.fx);
    assert_eq!(all.len(), 3, "{all:?}");
    assert_eq!(
        shape(&all[1]),
        (
            AuditMethod::Resolve,
            AuditDecision::Deny,
            Some("site_not_listed"),
            Some("API_KEY")
        )
    );
}

/// Why: point 1 — only the account's own file counts. The fixture's
/// `--machine-config` file lists the site; the account has no file.
/// Red when the list is read from `settings.machine_config`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_list_is_read_from_the_account_file_only() {
    let s = Sites::start(None, false).await;
    let refused = s.grant(&["API_KEY"], Some(SITE)).await;
    s.server.stop().await;
    assert_not_listed(&refused, "API_KEY", SITE);
}

/// Why: point 6 — a call naming no site needs no list, and its records carry
/// no `destination` field, so the audit line is the one it always was.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_calls_without_a_destination_are_unchanged() {
    let s = Sites::start(None, false).await;
    let token = granted(&s.fx, me(), &["API_KEY"]).await;
    let params = resolve_params(&token, "API_KEY");
    let answer = ok(call(&s.fx.settings.socket, method::RESOLVE, params).await);
    s.server.stop().await;
    assert_eq!(answer["value"], SENTINEL_VALUE);
    let log = std::fs::read_to_string(&s.fx.settings.audit_log).unwrap();
    assert_eq!(log.lines().count(), 2, "{log}");
    assert!(!log.contains("destination"), "{log}");
}

/// Why: a broker holds only a token, so the client's `resolve_for` must give
/// the value for the granted site and refuse a grant made for none.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_granted_client_resolves_only_for_the_granted_site() {
    use crate::granted::{GrantedClient, GrantedError};
    use std::os::fd::OwnedFd;

    let s = Sites::start(Some(LISTED), false).await;
    let for_site = s.token(&["API_KEY"], Some(SITE)).await;
    let for_none = s.token(&["API_KEY"], None).await;
    let mut got = Vec::new();
    for token in [for_site, for_none] {
        let socket = s.fx.settings.socket.clone();
        let path = s.fx.tmp.path().join("token");
        got.push(
            tokio::task::spawn_blocking(move || {
                std::fs::write(&path, token).unwrap();
                let file = std::fs::File::open(&path).unwrap();
                std::fs::remove_file(&path).unwrap();
                GrantedClient::from_token_fd(OwnedFd::from(file)).and_then(|c| {
                    c.with_socket(socket)
                        .resolve_for(&key("API_KEY"), &site(SITE))
                })
            })
            .await
            .unwrap(),
        );
    }
    s.server.stop().await;
    let refused = got.pop().unwrap();
    assert_eq!(got.pop().unwrap().unwrap().expose(), SENTINEL_VALUE);
    match refused {
        Err(GrantedError::Refused(refusal)) => {
            assert_eq!(refusal.kind.as_deref(), Some("grant_refused"));
        }
        other => panic!("{other:?}"),
    }
}

/// The settings that give a project its own vault or backend: a name, the
/// project file's text, the `--machine-config` file's text, and the value a
/// request that names no site reads.
const OWN_SETTINGS: [(&str, Option<&str>, &str, &str); 5] = [
    (
        "tracked vault",
        Some("secrets:\n  vault: trusty/acme/shared\n"),
        LISTED,
        OPEN_VALUE,
    ),
    (
        "machine vault",
        None,
        "secrets:\n  default_backend: keychain\n  project_vaults:\n    acme/web: trusty/acme/shared\n",
        OPEN_VALUE,
    ),
    (
        "tracked backend",
        Some("secrets:\n  backend: spare\n"),
        LISTED,
        OPEN_VALUE,
    ),
    (
        "tracked backend that is the default one",
        Some("secrets:\n  backend: keychain\n"),
        LISTED,
        SENTINEL_VALUE,
    ),
    (
        "another machine config's backend",
        None,
        "secrets:\n  default_backend: spare\n",
        OPEN_VALUE,
    ),
];

impl Sites {
    /// Put `API_KEY` = [`OPEN_VALUE`] where [`OWN_SETTINGS`] lead.
    fn seed_own(&self) {
        for (backend, name) in [
            (&self.fx.keychain, "trusty/acme/shared"),
            (&self.fx.spare, PROJECT_VAULT),
        ] {
            let index = NamesIndex::at(&self.fx.settings.index_root);
            SecretStore::new(Arc::clone(backend) as Arc<dyn SecretBackend>, index)
                .set(&vault(name), &key("API_KEY"), &SecretValue::new(OPEN_VALUE))
                .unwrap();
        }
    }

    /// Write the project file, or remove it, and the `--machine-config` file.
    fn settings(&self, tracked: Option<&str>, machine: &str) {
        let file = self.fx.repo.join(PROJECT_CONFIG_SUBPATH);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        match tracked {
            Some(text) => std::fs::write(file, text).unwrap(),
            None => drop(std::fs::remove_file(file)),
        }
        std::fs::write(&self.fx.settings.machine_config, machine).unwrap();
    }
}

/// The reply is `site_not_listed` with the one fixed text: no value, no key,
/// no vault and no backend.
fn assert_not_default(response: &RpcResponse, method: &str, case: &str) {
    assert_no_value(response);
    let error = response.error.as_ref().unwrap();
    assert_eq!(error.code, -32091, "{case}: {error:?}");
    assert_eq!(error.data, Some(json!({"kind": "site_not_listed"})));
    assert_eq!(
        error.message,
        format!(
            "{method}: header sites are not available for a project with its own vault or backend setting"
        ),
        "{case}"
    );
}

/// Why: header sites work only for a project that uses its default vaults and
/// backend. The registrar is an agent, whose grant otherwise opens the
/// backend, so an open here means the check ran too late.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_grant_needs_the_default_vaults_and_backend() {
    let s = Sites::start(Some(LISTED), true).await;
    s.seed_own();
    for (case, tracked, machine, _) in OWN_SETTINGS {
        s.settings(tracked, machine);
        let refused = s.grant(&["API_KEY"], Some(SITE)).await;
        assert_not_default(&refused, method::GRANT, case);
    }
    assert_eq!(s.opened(), 0, "a backend was opened");
    assert_eq!(s.grants.has_unexpired(), Ok(false), "nothing was minted");
    // The control: the same grant with the defaults opens the backend.
    s.settings(None, LISTED);
    s.token(&["API_KEY"], Some(SITE)).await;
    assert!(s.opened() > 0);
    s.server.stop().await;
    let all = records(&s.fx);
    assert_eq!(all.len(), OWN_SETTINGS.len() + 1, "{all:?}");
    for record in &all[..OWN_SETTINGS.len()] {
        let want = (AuditMethod::Grant, AuditDecision::Deny);
        assert_eq!((record.method, record.decision), want);
        assert_eq!(shape(record).2, Some("site_not_listed"));
        assert_eq!(record.destination, Some(site(SITE)));
    }
}

/// Why: the settings count as they are at the read: a grant made with the
/// defaults does not open once the project has its own setting, and opens
/// again when that setting is gone.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_resolve_needs_the_default_vaults_and_backend() {
    let s = Sites::start(Some(LISTED), false).await;
    s.seed_own();
    let token = s.token(&["API_KEY"], Some(SITE)).await;
    for (case, tracked, machine, _) in OWN_SETTINGS {
        s.settings(tracked, machine);
        let refused = s.resolve(&token, "API_KEY", Some(SITE)).await;
        assert_not_default(&refused, method::RESOLVE, case);
    }
    assert_eq!(s.opened(), 0, "a backend was opened");
    s.settings(None, LISTED);
    let answer = ok(s.resolve(&token, "API_KEY", Some(SITE)).await);
    assert_eq!(answer["value"], SENTINEL_VALUE);
    s.server.stop().await;
}

/// Why: a call that names no site works with every setting, as it did.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_own_settings_leave_calls_without_a_site_unchanged() {
    let s = Sites::start(Some(LISTED), false).await;
    s.seed_own();
    for (case, tracked, machine, value) in OWN_SETTINGS {
        s.settings(tracked, machine);
        let token = s.token(&["API_KEY"], None).await;
        let answer = ok(s.resolve(&token, "API_KEY", None).await);
        assert_eq!(answer["value"], value, "{case}");
    }
    s.server.stop().await;
}

/// Why: a vault setting that names the default vault changes nothing.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_settings_that_name_the_defaults_are_accepted() {
    let s = Sites::start(Some(LISTED), false).await;
    for (tracked, machine) in [
        (Some("secrets:\n  vault: trusty/acme/web\n"), LISTED),
        (
            None,
            "secrets:\n  default_backend: keychain\n  project_vaults:\n    acme/web: trusty/acme/web\n",
        ),
        (Some("secrets: {}\n"), LISTED),
    ] {
        s.settings(tracked, machine);
        let token = s.token(&["API_KEY"], Some(SITE)).await;
        let answer = ok(s.resolve(&token, "API_KEY", Some(SITE)).await);
        assert_eq!(answer["value"], SENTINEL_VALUE);
    }
    s.server.stop().await;
}

/// Why: the backend the user sets for the whole machine is the default one.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_machine_default_backend_is_accepted() {
    let text = LISTED.replace("keychain", "spare");
    let s = Sites::start(Some(&text), false).await;
    s.seed_own();
    s.settings(None, &text);
    let token = s.token(&["API_KEY"], Some(SITE)).await;
    let answer = ok(s.resolve(&token, "API_KEY", Some(SITE)).await);
    s.server.stop().await;
    assert_eq!(answer["value"], OPEN_VALUE);
}

/// Why: a project file or machine file that is there and cannot be read
/// refuses, at the grant and at the resolve, before a backend opens.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn header_site_unreadable_settings_refuse() {
    let s = Sites::start(Some(LISTED), false).await;
    let token = s.token(&["API_KEY"], Some(SITE)).await;
    for (tracked, machine) in [
        (Some("secrets: [unclosed\n"), LISTED),
        (Some("secrets: [not, a, mapping]\n"), LISTED),
        (Some("secrets:\n  vault: 7/../x\n"), LISTED),
        (Some("secrets:\n  backend: [spare]\n"), LISTED),
        (None, "secrets: [unclosed\n"),
        (None, "secrets:\n  project_vaults: 3\n"),
    ] {
        s.settings(tracked, machine);
        for (method, refused) in [
            (method::GRANT, s.grant(&["API_KEY"], Some(SITE)).await),
            (
                method::RESOLVE,
                s.resolve(&token, "API_KEY", Some(SITE)).await,
            ),
        ] {
            assert!(refused.error.is_some(), "allowed: {tracked:?} {machine:?}");
            assert_no_value(&refused);
            assert_eq!(fixed_error(&refused, method), ErrorKind::ConfigInvalid);
        }
    }
    // Not a regular file: cannot be read at all.
    s.settings(None, LISTED);
    std::fs::create_dir(s.fx.repo.join(PROJECT_CONFIG_SUBPATH)).unwrap();
    let refused = s.resolve(&token, "API_KEY", Some(SITE)).await;
    assert_eq!(
        fixed_error(&refused, method::RESOLVE),
        ErrorKind::ConfigInvalid
    );
    assert_eq!(s.opened(), 0, "a backend was opened");
    s.server.stop().await;
}
