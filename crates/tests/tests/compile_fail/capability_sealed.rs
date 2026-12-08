// Only the access module makes capabilities.
use tidegate_domain::access::{Capability, CapabilityKind};

pub enum Everything {}

impl Capability for Everything {
    const KIND: CapabilityKind = CapabilityKind::Read;
}

fn main() {}
