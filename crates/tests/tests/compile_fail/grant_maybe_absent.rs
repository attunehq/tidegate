// A grant that may be absent is not a grant.
use tidegate_domain::access::{Grant, Read, Refused};
use tidegate_store::ledger::Ledger;

pub fn list_apps(ledger: &mut Ledger<'_>, grant: &Result<Grant<Read>, Refused>) {
    drop(ledger.apps(grant));
}

pub fn list_meters(ledger: &mut Ledger<'_>, grant: &Option<Grant<Read>>) {
    drop(ledger.meters(grant));
}

fn main() {}
