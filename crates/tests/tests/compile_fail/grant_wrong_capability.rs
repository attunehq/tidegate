// A grant to read can't define a budget or reserve.
use tidegate_domain::access::{Grant, Read};
use tidegate_domain::ids::KeyHash;
use tidegate_domain::model::{NewBudget, ReserveRequest};
use tidegate_store::ledger::Ledger;

pub fn define(ledger: &mut Ledger<'_>, grant: &Grant<Read>, definition: &NewBudget) {
    drop(ledger.define_budget(grant, definition));
}

pub fn reserve(
    ledger: &mut Ledger<'_>,
    grant: &Grant<Read>,
    key: &KeyHash,
    request: &ReserveRequest,
) {
    drop(ledger.reserve(grant, key, request));
}

fn main() {}
