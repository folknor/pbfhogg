//! Lightweight wire-format scanners that bypass full PrimitiveBlock construction.
//!
//! Used by performance-critical paths that need only a subset of element data
//! (e.g. ID + coordinate tuples for nodes, or ID + ref list for ways) and
//! cannot afford the string-table parsing and group allocation overhead of
//! the standard read pipeline.

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod classify;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod kinds;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod node;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod way;
