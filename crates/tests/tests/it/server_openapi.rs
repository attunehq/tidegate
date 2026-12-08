//! The OpenAPI document: generated from the Rust types, committed as
//! `crates/server/assets/openapi.json`, and served at `/openapi.json`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use axum::body::Body;
use tidegate_server::system::{OPENAPI_JSON, openapi_document};

use crate::server_support::{app, get, send};

/// The document as committed: pretty JSON with a final newline.
fn generated() -> String {
    let mut json = openapi_document()
        .to_pretty_json()
        .expect("the document encodes");
    json.push('\n');
    json
}

#[test]
fn the_committed_document_is_the_one_the_types_generate() {
    let generated = generated();
    #[expect(
        clippy::disallowed_methods,
        reason = "the test rewrites the committed document only when asked to"
    )]
    let update = std::env::var_os("UPDATE_OPENAPI").is_some();
    if update {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../server/assets/openapi.json");
        std::fs::write(&path, &generated).unwrap();
        return;
    }
    assert!(
        generated == OPENAPI_JSON,
        "crates/server/assets/openapi.json is stale: the API's types changed. Regenerate it with \
         `UPDATE_OPENAPI=1 cargo nextest run -E 'test(the_committed_document)'` and commit it."
    );
}

/// Every `$ref` in `value`.
fn references(value: &serde_json::Value, found: &mut BTreeSet<String>) {
    match value {
        serde_json::Value::Object(object) => {
            for (key, value) in object {
                if let (true, Some(reference)) = (key == "$ref", value.as_str()) {
                    found.insert(reference.to_owned());
                } else {
                    references(value, found);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                references(item, found);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

#[test]
fn every_reference_in_the_document_resolves() {
    let document: serde_json::Value = serde_json::from_str(&generated()).unwrap();
    let mut found = BTreeSet::new();
    references(&document, &mut found);
    assert!(!found.is_empty());
    for reference in found {
        let name = reference
            .strip_prefix("#/components/schemas/")
            .unwrap_or_else(|| panic!("{reference} points outside the schemas"));
        assert!(
            document["components"]["schemas"].get(name).is_some(),
            "{reference} names no schema"
        );
    }
}

#[tokio::test]
async fn every_operation_it_documents_is_routed_and_asks_for_its_credential() {
    let document: serde_json::Value = serde_json::from_str(&generated()).unwrap();
    let (app, _) = app();
    let mut operations = 0;
    for (path, item) in document["paths"].as_object().unwrap() {
        // Each parameter filled with a value its rule accepts, so the route matches.
        let uri = path
            .replace("{tenant}", "org_a")
            .replace("{startsAt}", "1")
            .replace("{person}", "user_a")
            .replace("{meter}", "calls")
            .replace("{id}", "x")
            .replace("{installation}", "1");
        for (method, operation) in item.as_object().unwrap() {
            operations += 1;
            let answer = send(&app, &method.to_uppercase(), &uri, &[], Body::empty()).await;
            if operation.get("security").is_some() {
                assert!(
                    operation["responses"].get("401").is_some(),
                    "{method} {path} lists 401"
                );
                answer.envelope(401, "Unauthorized");
            } else {
                // Routed, and asking for no credential: an empty body is refused as one, not as
                // a route it doesn't have.
                let status = answer.status.as_u16();
                assert!(
                    answer.status.is_success() || status == 400,
                    "{method} {path}: {answer:?}"
                );
            }
        }
    }
    assert_eq!(operations, 54);
}

#[tokio::test]
async fn it_is_served_as_committed() {
    let (app, _) = app();
    let answer = get(&app, "/openapi.json").await;
    assert_eq!(answer.status.as_u16(), 200);
    assert_eq!(answer.header("content-type"), "application/json");
    assert_eq!(answer.body, OPENAPI_JSON);
    let document = answer.json();
    assert_eq!(document["openapi"], "3.1.0");
    assert_eq!(
        document["paths"]["/tenants/{tenant}/keys"]["post"]["operationId"],
        "tenant.createKey"
    );
    assert!(document["paths"]["/tenants/{tenant}/keys"]["post"]["responses"]["201"].is_object());
    // A reservation's 429 is a budget's denial, or the load gate's refusal.
    let refusals: Vec<_> = document["paths"]["/tenants/{tenant}/reservations"]["post"]["responses"]
        ["429"]["content"]["application/json"]["schema"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|schema| schema["$ref"].as_str().unwrap())
        .collect();
    assert_eq!(
        refusals,
        [
            "#/components/schemas/TooManyRequests",
            "#/components/schemas/Denied"
        ]
    );
}

#[test]
fn a_changes_actor_may_be_a_person_a_key_or_the_deployment_itself_by_its_label() {
    let document: serde_json::Value = serde_json::from_str(&generated()).unwrap();
    let variants = document["components"]["schemas"]["Actor"]["oneOf"]
        .as_array()
        .expect("the actor is one of its variants");
    let tags: Vec<_> = variants
        .iter()
        .map(|variant| variant["properties"]["_tag"]["enum"][0].as_str().unwrap())
        .collect();
    assert_eq!(tags, ["Person", "Key", "Deployment"]);
    let deployment = &variants[2];
    assert_eq!(deployment["required"], serde_json::json!(["label", "_tag"]));
    assert_eq!(
        deployment["properties"]["label"]["$ref"],
        "#/components/schemas/ActorLabel"
    );
}
