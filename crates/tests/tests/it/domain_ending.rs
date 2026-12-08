//! What a purged organization and an erased person keep in place of their own: values the value
//! rules still accept, that identify no one.

use tidegate_domain::credentials::sha256_hex;
use tidegate_domain::ending::{
    ERASED_NAME, PURGED_ORGANIZATION_NAME, erased_email, erased_subject,
};
use tidegate_domain::ids::{Email, OrganizationName, PersonId};

fn person(id: &str) -> PersonId {
    PersonId::parse(id).unwrap()
}

#[test]
fn an_erased_email_is_a_lowercase_address_on_a_domain_that_takes_no_mail() {
    // An id with capitals, as a Clerk user id has.
    let id = person("user_2AbCdEf");
    let email = erased_email(&id);
    assert_eq!(
        email.as_str(),
        format!("deleted-{}@deleted.invalid", sha256_hex("user_2AbCdEf"))
    );
    assert_eq!(email.as_str(), email.as_str().to_lowercase());
    assert_eq!(Email::parse(email.as_str()), Ok(email.clone()));
    assert_eq!(email.as_str().len(), 88);
}

#[test]
fn each_person_erases_to_an_email_and_subject_of_their_own() {
    let (ada, bea) = (person("user_ada"), person("user_bea"));
    assert_ne!(erased_email(&ada), erased_email(&bea));
    assert_eq!(erased_email(&ada), erased_email(&ada));
    assert_eq!(erased_subject(&ada), "deleted:user_ada");
    assert_ne!(erased_subject(&ada), erased_subject(&bea));
}

#[test]
fn the_placeholder_names_keep_their_rules() {
    assert!(OrganizationName::parse(PURGED_ORGANIZATION_NAME).is_ok());
    assert_eq!(ERASED_NAME, "Deleted person");
    assert_eq!(PURGED_ORGANIZATION_NAME, "Deleted organization");
}
