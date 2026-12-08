// A struct shaped like a grant is not one: only `authorize` makes a `Grant`.
use std::marker::PhantomData;

use tidegate_domain::access::Read;
use tidegate_domain::ids::{AppId, EnvironmentId};
use tidegate_domain::model::Actor;
use tidegate_store::ledger::Ledger;

pub struct Grant<C> {
    pub actor: Actor,
    pub app: Option<AppId>,
    pub environment: EnvironmentId,
    pub capability: PhantomData<C>,
}

pub fn list_apps(ledger: &mut Ledger<'_>, lookalike: &Grant<Read>) {
    drop(ledger.apps(lookalike));
}

fn main() {}
