//! Bind safety, token scopes, the login cookie, trusted-header SSO and Origin checks.

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use reveal_app::app::{build_state, router, serve};
use reveal_app::config::Settings;
use reveal_app::state::AppState;
use reveal_app::tokens::{self, Scope};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tower::ServiceExt;

fn settings(dir: &std::path::Path) -> Settings {
    Settings {
        debug: false,
        database_url: dir.join("t.db").display().to_string(),
        data_dir: dir.join("data"),
        secret: "test-secret".into(),
        max_upload_bytes: 1 << 30,
        host: "127.0.0.1".into(),
        port: 0,
        chrome_bin: None,
        admin_password: None,
        trusted_user_header: None,
        insecure_no_auth: false,
        allowed_hosts: Vec::new(),
        trusted_proxy: false,
    }
}

struct Harness {
    app: Router,
    st: AppState,
    _dir: tempfile::TempDir,
}

async fn harness(configure: impl FnOnce(&mut Settings)) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let mut s = settings(dir.path());
    configure(&mut s);
    let st = build_state(s).await.unwrap();
    Harness { app: router(st.clone()), st, _dir: dir }
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    text: String,
}

impl Resp {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
    }
}

impl Harness {
    async fn send(&self, method: Method, uri: &str, headers: &[(&str, &str)], body: &str) -> Resp {
        let mut req = Request::builder().method(method).uri(uri);
        if !headers.iter().any(|(k, _)| *k == "host") {
            req = req.header("host", "localhost:8000");
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = self.app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let body = res.into_body().collect().await.unwrap().to_bytes();
        Resp { status, headers, text: String::from_utf8_lossy(&body).into_owned() }
    }
    /// A login attempt arriving from `peer`.
    async fn login(&self, peer: &str, password: &str, forwarded_for: Option<&str>) -> Resp {
        let mut req = Request::post("/login")
            .header("host", "localhost:8000")
            .header("content-type", "application/x-www-form-urlencoded")
            .extension(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 40000)));
        if let Some(chain) = forwarded_for {
            req = req.header("x-forwarded-for", chain);
        }
        let req = req.body(Body::from(format!("password={password}"))).unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let body = res.into_body().collect().await.unwrap().to_bytes();
        Resp { status, headers, text: String::from_utf8_lossy(&body).into_owned() }
    }
    async fn get(&self, uri: &str, headers: &[(&str, &str)]) -> Resp {
        self.send(Method::GET, uri, headers, "").await
    }
    async fn token(&self, scope: Scope) -> String {
        format!("Bearer {}", tokens::create(&self.st.db, scope.as_str(), scope).await.unwrap().1)
    }
}

const FORM: (&str, &str) = ("content-type", "application/x-www-form-urlencoded");

#[tokio::test]
async fn refuses_a_non_loopback_bind_without_auth() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = settings(dir.path());
    s.host = "0.0.0.0".into();
    let err = serve(s.clone()).await.unwrap_err();
    for needle in ["0.0.0.0", "PERFSAGE_ADMIN_PASSWORD", "--insecure-no-auth", "REVEAL_INSECURE_NO_AUTH"] {
        assert!(err.contains(needle), "{needle}: {err}");
    }
    // A revoked token is not a way to log in, so it does not allow the bind either.
    let st = build_state(s.clone()).await.unwrap();
    let (row, _) = tokens::create(&st.db, "t", Scope::Admin).await.unwrap();
    tokens::revoke(&st.db, &row.id).await.unwrap();
    assert!(serve(s).await.is_err());
}

#[tokio::test]
async fn every_way_of_configuring_auth_allows_the_bind() {
    use reveal_app::app::check_bind;
    let dir = tempfile::tempdir().unwrap();
    let st = build_state(settings(dir.path())).await.unwrap();
    let mut s = settings(dir.path());
    s.host = "0.0.0.0".into();
    assert!(check_bind(&s, &st.db).await.is_err());
    for configure in [
        (|s: &mut Settings| s.admin_password = Some("pw".into())) as fn(&mut Settings),
        |s| s.trusted_user_header = Some("x-user".into()),
        |s| s.insecure_no_auth = true,
        |s| s.host = "127.0.0.1".into(),
    ] {
        let mut s = s.clone();
        configure(&mut s);
        check_bind(&s, &st.db).await.unwrap();
    }
    tokens::create(&st.db, "t", Scope::Admin).await.unwrap();
    check_bind(&s, &st.db).await.unwrap();
}

#[tokio::test]
async fn an_exposed_server_stays_closed_after_the_last_token_is_revoked() {
    let h = harness(|s| s.host = "0.0.0.0".into()).await;
    assert_eq!(h.get("/api/reports", &[]).await.status, StatusCode::UNAUTHORIZED);
    let explicit = harness(|s| {
        s.host = "0.0.0.0".into();
        s.insecure_no_auth = true;
    })
    .await;
    assert_eq!(explicit.get("/api/reports", &[]).await.status, StatusCode::OK);
}

#[tokio::test]
async fn token_scopes_distinguish_401_from_403() {
    let h = harness(|_| {}).await;
    assert_eq!(h.get("/api/reports", &[]).await.status, StatusCode::OK, "no auth configured yet");
    let read = h.token(Scope::Read).await;
    let ingest = h.token(Scope::Ingest).await;
    let write = h.token(Scope::Write).await;
    let admin = h.token(Scope::Admin).await;

    let anon = h.get("/api/reports", &[]).await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED, "creating a token turns auth on");
    assert_eq!(anon.header("www-authenticate"), "Bearer");
    let bad = h.get("/api/reports", &[("authorization", "Bearer rvl_x_y")]).await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    assert_eq!(h.get("/healthz", &[]).await.status, StatusCode::OK);
    let lower = read.replacen("Bearer", "bearer", 1);
    let r = h.get("/api/reports", &[("authorization", &lower)]).await;
    assert_eq!(r.status, StatusCode::OK, "auth schemes are case-insensitive");
    assert_eq!(h.get("/static/app.css", &[]).await.status, StatusCode::OK);

    // (method, path, the scopes that get past auth)
    let cases = [
        (Method::GET, "/api/reports", [true, true, true, true]),
        (Method::POST, "/api/uploads/paste", [false, true, false, true]),
        (Method::DELETE, "/api/uploads/sessions/x", [false, true, false, true]),
        (Method::POST, "/api/jobs/x/cancel", [false, true, false, true]),
        (Method::PATCH, "/api/reports/x", [false, false, true, true]),
        (Method::PATCH, "/api/reports/x/metadata", [false, false, true, true]),
        (Method::POST, "/api/ai/x/generate", [false, false, true, true]),
        (Method::DELETE, "/api/reports/x", [false, false, false, true]),
        (Method::POST, "/api/reports/flush", [false, false, false, true]),
        (Method::POST, "/api/settings/ai-key", [false, false, false, true]),
        (Method::POST, "/api/settings/slo", [false, false, false, true]),
        (Method::POST, "/api/anything-new", [false, false, false, true]),
    ];
    for (method, path, allowed) in cases {
        for (auth, ok) in [&read, &ingest, &write, &admin].into_iter().zip(allowed) {
            let r = h.send(method.clone(), path, &[("authorization", auth)], "").await;
            assert_ne!(r.status, StatusCode::UNAUTHORIZED, "{method} {path}");
            assert_eq!(
                r.status != StatusCode::FORBIDDEN,
                ok,
                "{method} {path} {auth}: {} {}",
                r.status,
                r.text
            );
        }
    }
}

#[tokio::test]
async fn login_sets_a_signed_cookie_that_opens_the_ui() {
    let h = harness(|s| s.admin_password = Some("correct horse".into())).await;
    let page = h.get("/reports?project=a", &[]).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    assert_eq!(page.header("location"), "/login?next=%2Freports%3Fproject%3Da");
    assert_eq!(h.get("/api/reports", &[]).await.status, StatusCode::UNAUTHORIZED);
    let hx = h.get("/reports", &[("hx-request", "true")]).await;
    assert_eq!((hx.status, hx.header("hx-redirect")), (StatusCode::UNAUTHORIZED, "/login"));
    let form = h.get("/login", &[]).await;
    assert!(form.status == StatusCode::OK && form.text.contains("name=\"password\""), "{}", form.text);

    let wrong = h.send(Method::POST, "/login", &[FORM], "password=nope&next=%2F").await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert!(wrong.text.contains("Wrong password") && wrong.header("set-cookie").is_empty());

    let ok = h.send(Method::POST, "/login", &[FORM], "password=correct+horse&next=%2Freports").await;
    assert_eq!((ok.status, ok.header("location")), (StatusCode::SEE_OTHER, "/reports"));
    let set = ok.header("set-cookie").to_string();
    for flag in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=43200"] {
        assert!(set.contains(flag), "{flag}: {set}");
    }
    assert!(!set.contains("Secure"), "plain HTTP: {set}");
    let cookie = set.split(';').next().unwrap();
    let page = h.get("/reports", &[("cookie", cookie)]).await;
    assert!(page.status == StatusCode::OK && page.text.contains("action=\"/logout\""));
    let del = h.send(Method::DELETE, "/api/reports/x", &[("cookie", cookie)], "").await;
    assert_eq!(del.status, StatusCode::NOT_FOUND, "a session is admin");

    let flipped = if cookie.ends_with('0') { "1" } else { "0" };
    let forged = format!("{}{flipped}", &cookie[..cookie.len() - 1]);
    let extended = cookie.replacen("reveal_session=", "reveal_session=9", 1);
    for bad in [forged.as_str(), extended.as_str(), "reveal_session=junk"] {
        assert_eq!(h.get("/api/reports", &[("cookie", bad)]).await.status, StatusCode::UNAUTHORIZED, "{bad}");
    }

    let other = harness(|s| s.admin_password = Some("changed".into())).await;
    assert_eq!(
        other.get("/api/reports", &[("cookie", cookie)]).await.status,
        StatusCode::UNAUTHORIZED,
        "a new password ends old sessions"
    );

    let out = h.send(Method::POST, "/logout", &[("cookie", cookie)], "").await;
    assert!(out.header("set-cookie").contains("Max-Age=0"), "{:?}", out.headers);

    let tls = h
        .send(Method::POST, "/login", &[FORM, ("x-forwarded-proto", "https")], "password=correct+horse")
        .await;
    assert!(tls.header("set-cookie").contains("Secure"));
    let open =
        h.send(Method::POST, "/login", &[FORM], "password=correct+horse&next=%2F%2Fevil.example").await;
    assert_eq!(open.header("location"), "/", "no open redirect");
}

#[tokio::test]
async fn cross_origin_posts_are_rejected() {
    let h = harness(|s| s.admin_password = Some("pw".into())).await;
    let login = h.send(Method::POST, "/login", &[FORM], "password=pw").await;
    let cookie = login.header("set-cookie").split(';').next().unwrap().to_string();
    let post = |origin: &'static str| {
        let h = &h;
        let cookie = cookie.clone();
        async move {
            let headers =
                [("cookie", cookie.as_str()), ("host", "reveal.local:8000"), ("origin", origin), FORM];
            h.send(Method::POST, "/api/settings/slo", &headers, "p90_ms=10").await
        }
    };
    assert_eq!(post("http://reveal.local:8000").await.status, StatusCode::OK);
    for origin in ["http://evil.example", "http://reveal.local:9000", "null"] {
        let r = post(origin).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{origin}");
        assert!(r.text.contains("Origin"), "{}", r.text);
    }
    let login_csrf = h
        .send(
            Method::POST,
            "/login",
            &[FORM, ("host", "a"), ("origin", "http://evil.example")],
            "password=pw",
        )
        .await;
    assert_eq!(login_csrf.status, StatusCode::FORBIDDEN);
    let bearer = h.token(Scope::Admin).await;
    let api = h
        .send(
            Method::POST,
            "/api/settings/slo",
            &[("authorization", &bearer), ("origin", "http://x"), FORM],
            "p90_ms=10",
        )
        .await;
    assert_eq!(api.status, StatusCode::OK, "bearer tokens are not ambient credentials");

    let open = harness(|_| {}).await;
    let r = open
        .send(
            Method::POST,
            "/api/settings/slo",
            &[("host", "127.0.0.1:8000"), ("origin", "http://evil.example"), FORM],
            "",
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "drive-by form posts are blocked even without auth");
}

#[tokio::test]
async fn a_trusted_proxy_header_authenticates() {
    let h = harness(|s| s.trusted_user_header = Some("x-forwarded-user".into())).await;
    assert_eq!(h.get("/api/reports", &[]).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(h.get("/api/reports", &[("x-forwarded-user", "")]).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(h.get("/api/reports", &[("x-forwarded-user", "ana")]).await.status, StatusCode::OK);
    let page = h.get("/", &[]).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    assert!(page.text.contains("PERFSAGE_ADMIN_PASSWORD"), "no login form to send them to: {}", page.text);
    let r = h.get("/api/reports", &[("x-user", "ana")]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn without_auth_only_local_host_names_are_served() {
    let h = harness(|_| {}).await;
    let rebound = [("host", "evil.example:8000"), ("origin", "http://evil.example:8000"), FORM];
    for (method, path) in [
        (Method::GET, "/api/reports"),
        (Method::GET, "/"),
        (Method::POST, "/healthz"),
        (Method::GET, "/static/app.js"),
        (Method::POST, "/api/settings/ai-key"),
        (Method::DELETE, "/api/reports/x"),
    ] {
        let r = h.send(method.clone(), path, &rebound, "provider=openai&api_key=sk-evil").await;
        assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST, "{method} {path}: {}", r.text);
        assert!(r.text.contains("evil.example") && r.text.contains("REVEAL_ALLOWED_HOSTS"), "{}", r.text);
    }
    assert_eq!(h.st.db.setting("openai_key").await.unwrap(), None);
    for host in ["localhost", "LocalHost:8000", "127.0.0.1", "127.0.0.1:8000", "[::1]", "[::1]:8000"] {
        assert_eq!(h.get("/api/reports", &[("host", host)]).await.status, StatusCode::OK, "{host}");
    }
    for host in
        ["", "localhost.evil.example", "127.0.0.1.evil.example", "localhost:x", "[::1]evil", "127.0.0.2"]
    {
        let r = h.get("/api/reports", &[("host", host)]).await;
        assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST, "{host:?}");
    }
    let no_host =
        h.app.clone().oneshot(Request::get("/api/reports").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(no_host.status(), StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn allowed_hosts_admit_a_reverse_proxy_name() {
    let h = harness(|s| s.allowed_hosts = vec!["reveal.corp".into(), "perf.corp:8443".into()]).await;
    for (host, status) in [
        ("reveal.corp", StatusCode::OK),
        ("Reveal.Corp:9000", StatusCode::OK),
        ("perf.corp:8443", StatusCode::OK),
        ("perf.corp:9000", StatusCode::MISDIRECTED_REQUEST),
        ("localhost", StatusCode::OK),
        ("evil.example", StatusCode::MISDIRECTED_REQUEST),
    ] {
        assert_eq!(h.get("/api/reports", &[("host", host)]).await.status, status, "{host}");
    }
    // With auth enforced the credentials decide, not the host name.
    let h = harness(|s| s.admin_password = Some("pw".into())).await;
    let r = h.get("/api/reports", &[("host", "reveal.corp")]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn only_reveal_tokens_count_as_bearer_credentials() {
    let h = harness(|s| s.trusted_user_header = Some("x-forwarded-user".into())).await;
    let proxy = [("x-forwarded-user", "ana"), ("authorization", "Bearer eyJhbGciOi.id.token")];
    assert_eq!(h.get("/api/reports", &proxy).await.status, StatusCode::OK, "the SSO header applies");
    let csrf = [proxy[0], proxy[1], ("origin", "http://evil.example"), FORM];
    let r = h.send(Method::POST, "/api/settings/slo", &csrf, "p90_ms=10").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "a foreign token earns no Origin exemption");
    let bad = [("x-forwarded-user", "ana"), ("authorization", "Bearer rvl_nope_nope")];
    assert_eq!(h.get("/api/reports", &bad).await.status, StatusCode::UNAUTHORIZED);
    let alone = [("authorization", "Bearer eyJhbGciOi.id.token")];
    assert_eq!(h.get("/api/reports", &alone).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn parallel_wrong_passwords_are_delayed_one_after_another() {
    let h = harness(|s| s.admin_password = Some("pw".into())).await;
    let wrong = || h.send(Method::POST, "/login", &[FORM], "password=nope");
    let started = std::time::Instant::now();
    let (a, b, c) = tokio::join!(wrong(), wrong(), wrong());
    for r in [a, b, c] {
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    assert!(started.elapsed() >= std::time::Duration::from_millis(1500), "{:?}", started.elapsed());
}

#[tokio::test]
async fn the_cookie_is_secure_when_the_first_forwarded_proto_is_https() {
    let h = harness(|s| s.admin_password = Some("pw".into())).await;
    for (proto, secure) in [("HTTPS", true), (" https , http", true), ("http, https", false), ("", false)] {
        let r = h.send(Method::POST, "/login", &[FORM, ("x-forwarded-proto", proto)], "password=pw").await;
        assert_eq!(r.header("set-cookie").contains("; Secure"), secure, "{proto:?}");
    }
}

#[tokio::test]
async fn an_exposed_sso_header_only_server_warns_at_startup() {
    use reveal_app::app::check_bind;
    let dir = tempfile::tempdir().unwrap();
    let st = build_state(settings(dir.path())).await.unwrap();
    let mut s = settings(dir.path());
    s.host = "0.0.0.0".into();
    s.trusted_user_header = Some("x-forwarded-user".into());
    let warnings = check_bind(&s, &st.db).await.unwrap().join(" ");
    assert!(warnings.contains("x-forwarded-user") && warnings.contains("only network path"), "{warnings}");
    assert!(warnings.contains("strip"), "{warnings}");
    s.admin_password = Some("pw".into());
    assert!(check_bind(&s, &st.db).await.unwrap().is_empty());
    s.admin_password = None;
    s.host = "127.0.0.1".into();
    assert!(check_bind(&s, &st.db).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_sso_header_is_only_honoured_for_allowed_hosts() {
    for bind in ["127.0.0.1", "0.0.0.0"] {
        let h = harness(|s| {
            s.host = bind.into();
            s.trusted_user_header = Some("x-forwarded-user".into());
            s.admin_password = Some("pw".into());
            s.allowed_hosts = vec!["reveal.corp".into()];
        })
        .await;
        let rebound = [
            ("host", "evil.example:8000"),
            ("origin", "http://evil.example:8000"),
            ("x-forwarded-user", "mallory"),
            FORM,
        ];
        for (method, path) in [(Method::GET, "/api/reports"), (Method::POST, "/api/settings/ai-key")] {
            let r = h.send(method, path, &rebound, "provider=openai&api_key=sk-evil").await;
            assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST, "{bind} {path}: {}", r.text);
            assert!(r.text.contains("REVEAL_ALLOWED_HOSTS"), "{}", r.text);
        }
        assert_eq!(h.st.db.setting("openai_key").await.unwrap(), None);
        for host in ["localhost:8000", "127.0.0.1", "[::1]:8000", "reveal.corp"] {
            let r = h.get("/api/reports", &[("host", host), ("x-forwarded-user", "ana")]).await;
            assert_eq!(r.status, StatusCode::OK, "{bind} {host}");
        }
        // Tokens and sessions work as before on an allowed host.
        let token = h.token(Scope::Read).await;
        let r = h.get("/api/reports", &[("host", "reveal.corp"), ("authorization", &token)]).await;
        assert_eq!(r.status, StatusCode::OK);
        let cookie = h.login("10.0.0.1", "pw", None).await.header("set-cookie").to_string();
        let cookie = cookie.split(';').next().unwrap();
        let r = h.get("/api/reports", &[("host", "reveal.corp"), ("cookie", cookie)]).await;
        assert_eq!(r.status, StatusCode::OK);
    }
    // Without the SSO header, credentials alone decide: any host name is served.
    let h = harness(|s| s.host = "0.0.0.0".into()).await;
    let token = h.token(Scope::Read).await;
    let r = h.get("/api/reports", &[("host", "10.1.2.3:8000"), ("authorization", &token)]).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn a_burst_of_failures_from_one_address_does_not_lock_out_another() {
    let h = harness(|s| s.admin_password = Some("pw".into())).await;
    let attack = async {
        let wrong = || h.login("203.0.113.9", "nope", None);
        let all = tokio::join!(wrong(), wrong(), wrong(), wrong(), wrong(), wrong(), wrong(), wrong());
        [all.0, all.1, all.2, all.3, all.4, all.5, all.6, all.7].map(|r| r.status)
    };
    let admin = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = Instant::now();
        (h.login("198.51.100.1", "pw", None).await.status, started.elapsed())
    };
    let (statuses, (status, waited)) = tokio::join!(attack, admin);
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(waited < Duration::from_millis(400), "{waited:?}");
    let count = |s| statuses.iter().filter(|x| **x == s).count();
    assert_eq!(
        (count(StatusCode::UNAUTHORIZED), count(StatusCode::TOO_MANY_REQUESTS)),
        (4, 4),
        "{statuses:?}"
    );
    // The attacking address itself gets in with the right password once its queue has drained.
    assert_eq!(h.login("203.0.113.9", "pw", None).await.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn hanging_up_does_not_skip_the_failure_delay() {
    let h = harness(|s| s.admin_password = Some("pw".into())).await;
    let hung_up = tokio::time::timeout(Duration::from_millis(50), h.login("203.0.113.9", "nope", None)).await;
    assert!(hung_up.is_err());
    let started = Instant::now();
    assert_eq!(h.login("203.0.113.9", "pw", None).await.status, StatusCode::SEE_OTHER);
    assert!(started.elapsed() >= Duration::from_millis(350), "{:?}", started.elapsed());
}

#[tokio::test]
async fn forwarded_addresses_are_used_only_behind_a_trusted_proxy() {
    for trusted in [false, true] {
        let h = harness(|s| {
            s.admin_password = Some("pw".into());
            s.trusted_proxy = trusted;
        })
        .await;
        // The proxy appends the address it saw; anything before it is the client's claim.
        let wrong = |chain: &'static str| {
            let h = &h;
            async move { h.login("10.0.0.2", "nope", Some(chain)).await.status }
        };
        let all = tokio::join!(
            wrong("1.1.1.1, 192.0.2.1"),
            wrong("2.2.2.2, 192.0.2.1"),
            wrong("3.3.3.3, 192.0.2.1"),
            wrong("4.4.4.4, 192.0.2.1"),
            wrong("5.5.5.5, 192.0.2.1"),
            wrong("6.6.6.6, 192.0.2.2"),
        );
        assert_eq!(all.4, StatusCode::TOO_MANY_REQUESTS, "trusted={trusted}: spoofed entries do not evade");
        let other = if trusted { StatusCode::UNAUTHORIZED } else { StatusCode::TOO_MANY_REQUESTS };
        assert_eq!(all.5, other, "trusted={trusted}");
    }
}

#[tokio::test]
async fn health_probes_may_use_any_host() {
    let open = harness(|_| {}).await;
    let sso = harness(|s| {
        s.host = "0.0.0.0".into();
        s.trusted_user_header = Some("x-forwarded-user".into());
    })
    .await;
    for h in [&open, &sso] {
        for method in [Method::GET, Method::HEAD] {
            let r = h.send(method.clone(), "/healthz", &[("host", "10.42.0.7:8000")], "").await;
            assert_eq!(r.status, StatusCode::OK, "{method}");
        }
        let body: serde_json::Value =
            serde_json::from_str(&h.get("/healthz", &[("host", "10.42.0.7")]).await.text).unwrap();
        let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["status", "version"], "nothing else is exposed to any host");
        let r = h.send(Method::POST, "/healthz", &[("host", "10.42.0.7")], "").await;
        assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST);
        let r = h.get("/api/reports", &[("host", "10.42.0.7")]).await;
        assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST);
    }
}

#[tokio::test]
async fn forwarded_entries_may_carry_a_port() {
    let h = harness(|s| {
        s.admin_password = Some("pw".into());
        s.trusted_proxy = true;
    })
    .await;
    let wrong = |chain: &'static str| {
        let h = &h;
        async move { h.login("10.0.0.2", "nope", Some(chain)).await.status }
    };
    // One client behind changing source ports, then two others.
    let all = tokio::join!(
        wrong("192.0.2.1:1001"),
        wrong("192.0.2.1:1002"),
        wrong("192.0.2.1:1003"),
        wrong("192.0.2.1"),
        wrong("192.0.2.1:1005"),
        wrong("192.0.2.2:1001"),
        wrong("[2001:db8::1]:443"),
    );
    assert_eq!(all.4, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!((all.5, all.6), (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED));
}

impl Harness {
    /// A ready report uploaded with an ingest token.
    async fn ready_report(&self, name: &str) -> String {
        use reveal_engine::gen::{write_to, GenSpec, Limit};
        use reveal_engine::model::FormatKind;
        let mut csv = Vec::new();
        write_to(&GenSpec::new(FormatKind::JmeterCsv, 2_000), &mut csv, Limit::Rows(2_000)).unwrap();
        let body = serde_urlencoded::to_string([
            ("content", String::from_utf8(csv).unwrap()),
            ("name", name.into()),
        ])
        .unwrap();
        let ingest = self.token(Scope::Ingest).await;
        let up =
            self.send(Method::POST, "/api/uploads/paste", &[("authorization", &ingest), FORM], &body).await;
        assert_eq!(up.status, StatusCode::ACCEPTED, "{}", up.text);
        let ids: serde_json::Value = serde_json::from_str(&up.text).unwrap();
        let read = self.token(Scope::Read).await;
        for _ in 0..400 {
            let job = self
                .get(&format!("/api/jobs/{}", ids["job_id"].as_str().unwrap()), &[("authorization", &read)])
                .await;
            if job.text.contains("\"status\":\"done\"") {
                return ids["report_id"].as_str().unwrap().to_string();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("report {name} did not become ready");
    }
}

fn json_of(r: &Resp) -> serde_json::Value {
    serde_json::from_str(&r.text).unwrap_or_else(|e| panic!("not JSON ({e}): {}", r.text))
}

const JSON: (&str, &str) = ("content-type", "application/json");

#[tokio::test]
async fn share_links_open_one_report_read_only_until_they_expire_or_are_revoked() {
    let h = harness(|s| s.host = "0.0.0.0".into()).await;
    let id = h.ready_report("Shared run").await;
    let (read, write, admin) =
        (h.token(Scope::Read).await, h.token(Scope::Write).await, h.token(Scope::Admin).await);
    let shares = format!("/api/reports/{id}/shares");

    assert_eq!(h.send(Method::POST, &shares, &[JSON], "{}").await.status, StatusCode::UNAUTHORIZED);
    let denied = h.send(Method::POST, &shares, &[("authorization", &read), JSON], "{}").await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text);
    for bad in [r#"{"expires_in_hours": 0}"#, r#"{"expires_in_hours": 2161}"#, r#"{"expires_in_hours": "x"}"#]
    {
        let r = h.send(Method::POST, &shares, &[("authorization", &write), JSON], bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text);
        assert!(r.text.contains("expires_in_hours"), "{}", r.text);
    }
    let created = h.send(Method::POST, &shares, &[("authorization", &write), JSON], "{}").await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let link = json_of(&created);
    let token = link["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("rvs_"), "{link}");
    assert_eq!(link["path"], format!("/s/{token}"));
    assert_eq!(link["url"], format!("http://localhost:8000/s/{token}"));
    assert_eq!(link["expires_in_hours"], 168);
    assert_eq!(link["status"], "active");

    // Anyone with the link sees the report, with headers that keep it out of caches,
    // referrers, search engines and frames.
    let view = h.get(&format!("/s/{token}"), &[]).await;
    assert_eq!(view.status, StatusCode::OK, "{}", view.text);
    assert!(view.text.contains("Shared run") && view.text.contains("fig-rt-time"));
    assert_eq!(view.header("cache-control"), "no-store");
    assert_eq!(view.header("referrer-policy"), "no-referrer");
    assert_eq!(view.header("x-robots-tag"), "noindex, nofollow");
    assert!(view.header("content-security-policy").contains("frame-ancestors 'none'"));
    assert!(view.header("content-type").starts_with("text/html"));

    // The link is not a credential for anything else.
    let bearer = format!("Bearer {token}");
    assert_eq!(
        h.get(&format!("/api/reports/{id}"), &[("authorization", &bearer)]).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(h.get(&format!("/s/{token}x"), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(h.get("/s/rvs_nope_nope", &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(h.get("/s/anything", &[]).await.status, StatusCode::NOT_FOUND);

    // Listing needs read and shows no secrets.
    let list = h.get(&shares, &[("authorization", &read)]).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    assert!(!list.text.contains(&token) && !list.text.contains("secret"), "{}", list.text);
    let items = json_of(&list)["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    let share_id = items[0]["id"].as_str().unwrap().to_string();

    let revoke = format!("{shares}/{share_id}");
    assert_eq!(
        h.send(Method::DELETE, &revoke, &[("authorization", &read)], "").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.send(Method::DELETE, &revoke, &[("authorization", &write)], "").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.send(Method::DELETE, &revoke, &[("authorization", &write)], "").await.status,
        StatusCode::NOT_FOUND
    );
    let gone = h.get(&format!("/s/{token}"), &[]).await;
    assert_eq!(gone.status, StatusCode::GONE);
    assert!(gone.text.contains("revoked"), "{}", gone.text);
    assert_eq!(gone.header("cache-control"), "no-store");

    // Expired links stop working.
    let short = json_of(
        &h.send(Method::POST, &shares, &[("authorization", &write), JSON], r#"{"expires_in_hours": 1}"#)
            .await,
    );
    let short_token = short["token"].as_str().unwrap();
    assert_eq!(h.get(&format!("/s/{short_token}"), &[]).await.status, StatusCode::OK);
    sqlx::query("UPDATE share_link SET expires_at = '2000-01-01 00:00:00.000000' WHERE id = ?")
        .bind(short["id"].as_str().unwrap())
        .execute(h.st.db.pool())
        .await
        .unwrap();
    let expired = h.get(&format!("/s/{short_token}"), &[]).await;
    assert_eq!(expired.status, StatusCode::GONE);
    assert!(expired.text.contains("expired"), "{}", expired.text);
    let statuses: Vec<String> = json_of(&h.get(&shares, &[("authorization", &read)]).await)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["status"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(statuses, ["expired", "revoked"], "newest first");

    // Deleting the report deletes its links.
    let live = json_of(&h.send(Method::POST, &shares, &[("authorization", &write), JSON], "{}").await);
    let live_token = live["token"].as_str().unwrap();
    let del = h.send(Method::DELETE, &format!("/api/reports/{id}"), &[("authorization", &admin)], "").await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);
    assert_eq!(h.get(&format!("/s/{live_token}"), &[]).await.status, StatusCode::NOT_FOUND);
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM share_link").fetch_one(h.st.db.pool()).await.unwrap();
    assert_eq!(left, 0);
}
