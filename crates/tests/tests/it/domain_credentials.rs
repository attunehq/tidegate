//! Credentials: token formats, hashing, PKCE, and reading a bearer token out of a header.

use std::convert::Infallible;

use rand::{TryCryptoRng, TryRng};
use tidegate_domain::credentials::{
    ApiBearer, TokenKind, bearer_credential, classify_bearer, hash_key, mcp_access_token,
    new_client_id, new_grant_id, new_key, new_key_id, new_organization_id, new_person_id,
    new_token, pkce_challenge, sha256_hex,
};
use tidegate_domain::ids::KeyId;

/// A "random" source that gives the same byte forever, so tokens and ids are predictable.
struct Repeating(u8);

impl TryRng for Repeating {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        Ok(u32::from_ne_bytes([self.0; 4]))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        Ok(u64::from_ne_bytes([self.0; 8]))
    }

    fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), Infallible> {
        bytes.fill(self.0);
        Ok(())
    }
}

impl TryCryptoRng for Repeating {}

/// 43 base64url characters of random part, as `new_token` makes them.
fn random_part() -> String {
    "a".repeat(43)
}

#[test]
fn pkce_is_s256_as_rfc_7636_gives_it() {
    assert_eq!(
        pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn hashes_are_lower_case_hex_sha256_of_the_whole_token() {
    assert_eq!(
        sha256_hex("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let secret = format!("tg_{}", random_part());
    assert_eq!(hash_key(&secret).as_str(), sha256_hex(&secret));
}

#[test]
fn a_new_key_is_a_uuid_id_and_a_tg_secret_kept_as_its_hash() {
    let key = new_key(&mut Repeating(0));
    assert_eq!(key.id.as_str(), "00000000-0000-4000-8000-000000000000");
    assert_eq!(key.secret.expose(), format!("tg_{}", "A".repeat(43)));
    assert_eq!(key.hash, hash_key(key.secret.expose()));
}

#[test]
fn a_token_is_its_prefix_and_32_random_bytes_in_unpadded_base64url() {
    // 32 zero bytes are 43 'A's; 32 bytes of 0xff are 42 '_' and an '8' holding the last four
    // bits.
    let zeros = new_token(TokenKind::Session, &mut Repeating(0));
    assert_eq!(zeros.expose(), format!("tgs_{}", "A".repeat(43)));
    let ones = new_token(TokenKind::Key, &mut Repeating(0xff));
    assert_eq!(ones.expose(), format!("tg_{}8", "_".repeat(42)));

    for (kind, prefix) in [
        (TokenKind::Key, "tg_"),
        (TokenKind::Session, "tgs_"),
        (TokenKind::Access, "tga_"),
        (TokenKind::Refresh, "tgr_"),
        (TokenKind::Code, "tgc_"),
    ] {
        let token = new_token(kind, &mut rand::rng());
        assert_eq!(&token.expose()[..prefix.len()], prefix);
        assert_eq!(token.expose().len(), prefix.len() + 43);
        assert_eq!(token.hash(), sha256_hex(token.expose()));
    }
}

#[test]
fn a_token_never_shows_in_debug_output() {
    let token = new_token(TokenKind::Session, &mut Repeating(0));
    assert!(!format!("{token:?}").contains("AAAA"));
}

#[test]
fn ids_are_their_prefix_and_lower_case_hex() {
    let mut rng = Repeating(0xab);
    assert_eq!(
        new_person_id(&mut rng).as_str(),
        format!("user_{}", "ab".repeat(12))
    );
    assert_eq!(
        new_organization_id(&mut rng).as_str(),
        format!("org_{}", "ab".repeat(12))
    );
    assert_eq!(
        new_client_id(&mut rng),
        format!("client_{}", "ab".repeat(16))
    );
    assert_eq!(
        new_grant_id(&mut rng).as_str(),
        format!("grant_{}", "ab".repeat(16))
    );
}

#[test]
fn a_key_id_is_a_lower_case_version_4_uuid() {
    assert_eq!(
        new_key_id(&mut Repeating(0)).as_str(),
        "00000000-0000-4000-8000-000000000000"
    );
    assert_eq!(
        new_key_id(&mut Repeating(0xff)).as_str(),
        "ffffffff-ffff-4fff-bfff-ffffffffffff"
    );
    let id = new_key_id(&mut rand::rng());
    assert!(KeyId::parse(id.as_str()).is_ok());
}

#[test]
fn a_bearer_credential_follows_a_case_insensitive_scheme_and_spaces() {
    for (header, expected) in [
        ("Bearer abc", Some("abc")),
        ("bearer abc", Some("abc")),
        ("BEARER abc", Some("abc")),
        ("Bearer    abc", Some("abc")),
        ("  bearer    tg_abc  ", Some("tg_abc")),
        ("\tBearer abc\t", Some("abc")),
        ("Bearer a b", Some("a b")),
        ("Bearer", None),
        ("Bearer ", None),
        ("Bearer    ", None),
        ("Bearerabc", None),
        ("Bearer\tabc", None),
        ("Basic abc", None),
        ("", None),
        ("Bé abc", None),
    ] {
        assert_eq!(bearer_credential(header), expected, "for {header:?}");
    }
}

#[test]
fn a_bearer_token_is_a_key_a_session_or_nothing_without_a_lookup() {
    let secret = format!("tg_{}", random_part());
    assert_eq!(
        classify_bearer(&secret),
        Some(ApiBearer::Key(hash_key(&secret)))
    );
    let session = format!("tgs_{}", random_part());
    let classified = classify_bearer(&session);
    assert!(
        matches!(&classified, Some(ApiBearer::Session(token)) if token.expose() == session),
        "{session:?} classified as {classified:?}"
    );
    // A session token is a live credential: printing the classification must not repeat it.
    assert!(!format!("{classified:?}").contains(&session));

    let short = format!("tg_{}", "a".repeat(42));
    let long = format!("tg_{}", "a".repeat(44));
    let newline = format!("tg_{}\n", random_part());
    let plus = format!("tg_{}+", "a".repeat(42));
    let upper = format!("TG_{}", random_part());
    for token in [
        format!("tga_{}", random_part()),
        format!("tgr_{}", random_part()),
        format!("tgc_{}", random_part()),
        short,
        long,
        newline,
        plus,
        upper,
        "eyJhbGciOiJIUzI1NiJ9.e30.sig".to_owned(),
        String::new(),
    ] {
        assert_eq!(classify_bearer(&token), None, "for {token:?}");
    }
}

#[test]
fn an_mcp_token_is_an_access_token_after_exactly_one_space() {
    let access = format!("tga_{}", random_part());
    assert_eq!(
        mcp_access_token(&format!("Bearer {access}")),
        Some(access.as_str())
    );
    assert_eq!(
        mcp_access_token(&format!("bearer {access}")),
        Some(access.as_str())
    );
    assert_eq!(mcp_access_token(&format!("Bearer  {access}")), None);
    assert_eq!(
        mcp_access_token(&format!("Bearer tgs_{}", random_part())),
        None
    );
    assert_eq!(mcp_access_token(&format!("Bearer {access}x")), None);
    assert_eq!(mcp_access_token("Bearer"), None);
}
