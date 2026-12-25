//! Reverse geocoding index: binary format, reader, and builder.
//!
//! The index is a set of flat binary files optimized for mmap + binary search
//! queries. See the `format` module for the on-disk layout.
//!
//! # Feature gates
//!
//! - `geocode-reader`: enables `reader::Reader` and its S2 dependency.
//! - `geocode-builder`: enables `builder` (implies `geocode-reader`). 64-bit
//!   targets only.

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub mod format;

#[cfg(feature = "geocode-reader")]
pub mod reader;

#[cfg(feature = "geocode-builder")]
pub mod builder;
