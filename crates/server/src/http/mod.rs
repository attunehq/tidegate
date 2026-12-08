//! What every API handler shares: the extractors that authenticate and decode a request
//! ([`extract`]), and the one mapping from an error to its response ([`error`]).

pub mod error;
pub mod extract;
