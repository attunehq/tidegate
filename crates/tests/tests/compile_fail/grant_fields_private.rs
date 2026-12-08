// A grant can't be built by hand: its fields are private.
use std::marker::PhantomData;

use tidegate_domain::access::{Grant, Read, Role};
use tidegate_domain::ids::EnvironmentId;
use tidegate_domain::model::{Actor, PersonRole};

pub fn forge() -> Grant<Read> {
    Grant {
        actor: Actor::person("user_a"),
        role: Role::Person(PersonRole::Admin),
        app: None,
        environment: EnvironmentId::production(),
        _capability: PhantomData,
    }
}

fn main() {}
