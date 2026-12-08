//! Signing a person in, the pure parts: where they go back to, the pending sign-in cookie, the
//! callback's first checks, and the pages.

use tidegate_domain::credentials::{TokenKind, new_token, pkce_challenge};
use tidegate_domain::model::SignInProvider::{self, GitHub, Google};
use tidegate_domain::sign_in::{
    ACCOUNT_PAGE, Callback, CallbackRefusal, PendingSignIn, Purpose, SIGN_IN_SECONDS, clear_cookie,
    cookie_name, cookie_value, read_callback, return_path, sign_in_cookie, signed_in_page,
};
use tidegate_domain::site::Origin;

fn https() -> Origin {
    Origin::parse("https://tidegate.example.com").unwrap()
}

fn http() -> Origin {
    Origin::parse("http://127.0.0.1:48111").unwrap()
}

fn pending() -> PendingSignIn {
    PendingSignIn {
        provider: Google,
        state: "0123456789abcdef".repeat(2),
        verifier: "fedcba9876543210".repeat(4),
        back: "/spend?range=7d#x".to_owned(),
        purpose: Purpose::SignIn,
    }
}

#[test]
fn a_person_goes_back_only_to_tidegates_own_pages() {
    #[track_caller]
    fn check(value: Option<&str>, expected: &str) {
        assert_eq!(return_path(value, &https()), expected, "for {value:?}");
        assert_eq!(return_path(value, &http()), expected, "for {value:?}");
    }
    // Another site, however it is spelled to slip past a check on the text.
    check(Some("https://evil.example.com/"), "/spend");
    check(Some("//evil.example.com/"), "/spend");
    check(Some("/\t/evil.example.com/"), "/spend");
    check(Some("/\\evil.example.com/"), "/spend");
    check(Some("/\n/evil.example.com/"), "/spend");
    // A path whose dot segments resolve to `//`, which the browser reads as another site.
    check(Some("/.//evil.example.com/"), "/spend");
    check(Some("/%2e//evil.example.com/"), "/spend");
    check(Some("/a/..//evil.example.com/"), "/spend");
    check(Some("/.\\/evil.example.com/"), "/spend");
    // Nothing, or not a path.
    check(None, "/spend");
    check(Some(""), "/spend");
    check(Some("meters"), "/spend");
    check(Some("https://tidegate.example.com/meters"), "/spend");
    // A page, as the browser will read it.
    check(Some("/meters"), "/meters");
    check(Some("/spend?range=7d"), "/spend?range=7d");
    check(Some("/spend?range=7d#x"), "/spend?range=7d#x");
    check(Some("/settings/../meters"), "/meters");
    check(Some("/spend?#"), "/spend");
    check(Some("/caf\u{e9} x"), "/caf%C3%A9%20x");
}

#[test]
fn a_pending_sign_in_is_its_state_verifier_return_path_and_provider_in_one_cookie_value() {
    let pending = pending();
    let value = pending.encode();
    assert_eq!(
        value,
        format!(
            "{}.{}.L3NwZW5kP3JhbmdlPTdkI3g.google",
            pending.state, pending.verifier
        )
    );
    assert_eq!(PendingSignIn::parse(Some(&value), &https()), Some(pending));

    let link = PendingSignIn {
        provider: GitHub,
        back: ACCOUNT_PAGE.to_owned(),
        purpose: Purpose::Link,
        ..self::pending()
    };
    let value = link.encode();
    assert_eq!(
        value,
        format!(
            "{}.{}.L3NldHRpbmdzL2FjY291bnQ.github.link",
            link.state, link.verifier
        )
    );
    assert_eq!(PendingSignIn::parse(Some(&value), &https()), Some(link));
}

#[test]
fn a_cookie_the_build_before_wrote_is_a_google_sign_in() {
    // Its three parts, and nothing after: a sign-in that started there finishes here.
    let pending = pending();
    let value = format!(
        "{}.{}.L3NwZW5kP3JhbmdlPTdkI3g",
        pending.state, pending.verifier
    );
    assert_eq!(PendingSignIn::parse(Some(&value), &https()), Some(pending));
}

#[test]
fn a_new_sign_in_has_a_fresh_state_and_verifier_and_reads_its_return_to() {
    let origin = https();
    let query = Some("x=1&return_to=%2Fspend%3Frange%3D7d&return_to=%2Fmeters");
    let first = PendingSignIn::start(Google, query, &origin, &mut rand::rng());
    let second = PendingSignIn::start(Google, query, &origin, &mut rand::rng());

    assert_eq!(first.back, "/spend?range=7d");
    assert_eq!(first.provider, Google);
    assert_eq!(first.purpose, Purpose::SignIn);
    assert!(PendingSignIn::parse(Some(&first.encode()), &origin).is_some());
    assert_eq!(first.code_challenge(), pkce_challenge(&first.verifier));
    assert_ne!(first.state, second.state);
    assert_ne!(first.verifier, second.verifier);

    let elsewhere = PendingSignIn::start(
        GitHub,
        Some("return_to=https://evil.example.com/"),
        &origin,
        &mut rand::rng(),
    );
    assert_eq!(elsewhere.back, "/spend");
    assert_eq!(elsewhere.provider, GitHub);
    assert_eq!(
        PendingSignIn::start(Google, None, &origin, &mut rand::rng()).back,
        "/spend"
    );
}

#[test]
fn a_new_link_goes_back_to_the_account_page_whatever_it_is_asked() {
    let link = PendingSignIn::start_link(GitHub, &mut rand::rng());
    assert_eq!(link.provider, GitHub);
    assert_eq!(link.purpose, Purpose::Link);
    assert_eq!(link.back, "/settings/account");
    assert_eq!(
        PendingSignIn::parse(Some(&link.encode()), &https()),
        Some(link)
    );
}

#[test]
fn a_malformed_cookie_names_no_sign_in() {
    let state = "a".repeat(32);
    let verifier = "b".repeat(64);
    for value in [
        String::new(),
        state.clone(),
        format!("{state}.{verifier}"),
        format!("{}.{verifier}.L21ldGVycw", "A".repeat(32)),
        format!("{}.{verifier}.L21ldGVycw", "a".repeat(31)),
        format!("{state}.{}.L21ldGVycw", "b".repeat(65)),
        format!("{state}.{verifier}.!!"),
        // A provider Tidegate doesn't know, a purpose other than a link, or anything after.
        format!("{state}.{verifier}.L21ldGVycw.gitlab"),
        format!("{state}.{verifier}.L21ldGVycw.github.unlink"),
        format!("{state}.{verifier}.L21ldGVycw.github.link.again"),
        format!("{state}.{verifier}.L21ldGVycw."),
        // Standard base64's `/` is not base64url.
        format!("{state}.{verifier}.L/9"),
    ] {
        assert_eq!(
            PendingSignIn::parse(Some(&value), &https()),
            None,
            "for {value:?}"
        );
    }
    assert_eq!(PendingSignIn::parse(None, &https()), None);
}

#[test]
fn a_cookies_return_path_is_read_again() {
    let state = "a".repeat(32);
    let verifier = "b".repeat(64);
    let back_of = |value: String| PendingSignIn::parse(Some(&value), &https()).unwrap().back;
    // `https://evil.example.com/`, planted.
    assert_eq!(
        back_of(format!(
            "{state}.{verifier}.aHR0cHM6Ly9ldmlsLmV4YW1wbGUuY29tLw"
        )),
        "/spend"
    );
    // `/meters`, padded, for GitHub.
    assert_eq!(
        back_of(format!("{state}.{verifier}.L21ldGVycw==.github")),
        "/meters"
    );
    // `/` and a byte that isn't UTF-8, which reads as U+FFFD.
    assert_eq!(back_of(format!("{state}.{verifier}.L_8")), "/%EF%BF%BD");
}

#[test]
fn the_sign_in_cookie_is_found_by_name_first_one_winning_across_headers() {
    #[track_caller]
    fn check(headers: &[&str], expected: Option<&str>) {
        assert_eq!(
            cookie_value(headers.iter().copied(), "tidegate-sign-in"),
            expected,
            "for {headers:?}"
        );
    }
    check(&["tidegate-sign-in=abc"], Some("abc"));
    check(&["theme=dark; tidegate-sign-in=abc; x=1"], Some("abc"));
    check(&[" tidegate-sign-in = abc ;x=1"], Some("abc"));
    check(
        &["tidegate-sign-in=first; tidegate-sign-in=second"],
        Some("first"),
    );
    check(&["theme=dark", "tidegate-sign-in=abc"], Some("abc"));
    check(&["tidegate-sign-in=a=b"], Some("a=b"));
    check(&["tidegate-sign-in="], Some(""));
    check(&["xtidegate-sign-in=abc; tidegate-sign-in"], None);
    check(&[], None);
}

#[test]
fn the_cookie_is_host_only_and_secure_over_https_and_plain_over_http() {
    let pending = pending();
    let value = pending.encode();
    assert_eq!(cookie_name(&https()), "__Host-tidegate-sign-in");
    assert_eq!(cookie_name(&http()), "tidegate-sign-in");
    assert_eq!(SIGN_IN_SECONDS, 600);
    assert_eq!(
        sign_in_cookie(&https(), &pending),
        format!(
            "__Host-tidegate-sign-in={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600; Secure"
        )
    );
    assert_eq!(
        sign_in_cookie(&http(), &pending),
        format!("tidegate-sign-in={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600")
    );
    assert_eq!(
        clear_cookie(&https()),
        "__Host-tidegate-sign-in=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Secure"
    );
    assert_eq!(
        clear_cookie(&http()),
        "tidegate-sign-in=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
    );
}

#[test]
fn a_callback_finishes_only_the_sign_in_whose_state_it_carries() {
    let state = pending().state;
    let with_state = format!("code=the-code&state={state}");
    assert_eq!(
        read_callback(Some(pending()), Google, Some(&with_state)),
        Ok(Callback {
            code: "the-code".to_owned(),
            pending: pending(),
        })
    );
    assert_eq!(
        read_callback(None, Google, Some(&with_state)),
        Err(CallbackRefusal::Expired)
    );
    let other = format!("code=the-code&state={}", "c".repeat(32));
    assert_eq!(
        read_callback(Some(pending()), Google, Some(&other)),
        Err(CallbackRefusal::Expired)
    );
    assert_eq!(
        read_callback(Some(pending()), Google, Some("code=the-code")),
        Err(CallbackRefusal::Expired)
    );
    assert_eq!(
        read_callback(Some(pending()), Google, None),
        Err(CallbackRefusal::Expired)
    );
    // A sign-in that started at one provider finishes at no other's callback.
    assert_eq!(
        read_callback(Some(pending()), GitHub, Some(&with_state)),
        Err(CallbackRefusal::Expired)
    );
}

#[test]
fn a_callback_without_a_code_is_not_signed_in_but_an_empty_code_goes_on() {
    let state = pending().state;
    let declined = format!("error=access_denied&state={state}");
    assert_eq!(
        read_callback(Some(pending()), Google, Some(&declined)),
        Err(CallbackRefusal::NotSignedIn { provider: Google })
    );
    let empty = format!("state={state}&code=");
    assert_eq!(
        read_callback(Some(pending()), Google, Some(&empty)).map(|callback| callback.code),
        Ok(String::new())
    );
    // The first of each parameter counts, decoded as a form decodes it.
    let twice = format!("code=a+b%2B&code=other&state={state}&state=nope");
    assert_eq!(
        read_callback(Some(pending()), Google, Some(&twice)).map(|callback| callback.code),
        Ok("a b+".to_owned())
    );
}

#[test]
fn a_signed_in_page_keeps_the_session_and_goes_where_the_person_was() {
    let token = new_token(TokenKind::Session, &mut rand::rng());
    assert_eq!(
        signed_in_page(&token, "/spend?range=7d#x"),
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Signing in · Tidegate</title></head><body><script>localStorage.setItem(\"tidegate:session\", \"{}\");\nlocation.replace(\"/spend?range=7d#x\");</script></body></html>",
            token.expose()
        )
    );
}

#[test]
fn a_signed_in_pages_strings_cannot_close_its_script() {
    let token = new_token(TokenKind::Session, &mut rand::rng());
    let page = signed_in_page(&token, "/x\"</script><script>alert(1)\\\u{2028}");
    assert!(page.contains(
        "location.replace(\"/x\\\"\\u003c/script>\\u003cscript>alert(1)\\\\\u{2028}\");"
    ));
    assert_eq!(page.matches("</script>").count(), 1);
}

#[test]
fn each_refusal_has_its_status_and_title() {
    for (refusal, status, title) in [
        (CallbackRefusal::Expired, 400, "Sign-in expired"),
        (
            CallbackRefusal::NotSignedIn { provider: Google },
            400,
            "Not signed in",
        ),
        (
            CallbackRefusal::ProviderFailed { provider: GitHub },
            502,
            "Not signed in",
        ),
        (
            CallbackRefusal::Off { provider: GitHub },
            404,
            "GitHub sign-in is off",
        ),
        (
            CallbackRefusal::NotLinked { provider: GitHub },
            403,
            "GitHub isn&#39;t linked",
        ),
        (
            CallbackRefusal::LinkedElsewhere { provider: GitHub },
            409,
            "Linked to someone else",
        ),
        (
            CallbackRefusal::NotInvited {
                email: "ada@example.com".to_owned(),
            },
            403,
            "Not in Tidegate yet",
        ),
    ] {
        assert_eq!(refusal.status().as_u16(), status, "for {refusal:?}");
        let page = refusal.page();
        assert!(
            page.contains(&format!("<title>{title} · Tidegate</title>"))
                && page.contains(&format!("<h1>{title}</h1>")),
            "for {refusal:?}: {page}"
        );
    }
}

#[test]
fn an_expired_sign_in_draws_the_whole_page() {
    assert_eq!(
        CallbackRefusal::Expired.page(),
        r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>Sign-in expired · Tidegate</title>
    <style>
      body { margin: 0; font: 15px/1.5 system-ui, sans-serif; color: #0b1d2c; background: #f6f4ef; }
      main { max-width: 32rem; margin: 15vh auto 0; padding: 0 1rem; }
      h1 { font: italic 2rem/1.2 Georgia, serif; margin: 0 0 1rem; }
      a { color: inherit; }
      @media (prefers-color-scheme: dark) { body { color: #e8eef3; background: #0b1520; } }
    </style>
  </head>
  <body>
    <main>
      <h1>Sign-in expired</h1>
      <p>This sign-in session expired or couldn't be verified. Please try again.</p>
      <p><a href="/sign-in">Sign in again</a> · <a href="/">Tidegate</a></p>
    </main>
  </body>
</html>
"#
    );
}

#[test]
fn the_other_refusals_say_why_naming_their_provider() {
    let says = |refusal: CallbackRefusal, text: &str| {
        let page = refusal.page();
        assert!(page.contains(text), "{refusal:?}: {page}");
    };
    for provider in [Google, GitHub] {
        let name = SignInProvider::title(provider);
        says(
            CallbackRefusal::NotSignedIn { provider },
            &format!("\n      <p>{name} didn't sign you in. Try again.</p>\n"),
        );
        says(
            CallbackRefusal::ProviderFailed { provider },
            &format!("\n      <p>Couldn't complete sign-in with {name}. Please try again.</p>\n"),
        );
    }
    says(
        CallbackRefusal::NotLinked { provider: GitHub },
        "<p>This GitHub account isn't linked to anyone in Tidegate yet. Ask an admin to\n        add your GitHub username, or sign in with Google and link GitHub in Settings → Your account.</p>",
    );
    says(
        CallbackRefusal::LinkedElsewhere { provider: GitHub },
        "Try a different GitHub\n        account.</p>",
    );
}

#[test]
fn someone_not_invited_is_told_their_email_escaped() {
    let page = CallbackRefusal::NotInvited {
        email: "o'brien+<b>&\"x\"@example.com".to_owned(),
    }
    .page();
    assert!(page.contains(
        "\n      <p><strong>o&#39;brien+&lt;b&gt;&amp;&quot;x&quot;@example.com</strong> hasn't been added to any organization in Tidegate yet.
        Ask an admin to add you in Settings → People, then sign in again.</p>\n"
    ), "{page}");
}
