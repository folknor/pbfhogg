//! Reverse geocoding index: binary format, reader, and builder.
//!
//! `builder` makes an index from a PBF once, and `reader` finds what is near a
//! coordinate in it. Each has an example.
//!
//! The index is a directory of flat binary files optimized for mmap + binary
//! search queries. See the `format` module for the on-disk layout.
//!
//! # Feature gates
//!
//! - `geocode-reader`: enables `reader`.
//! - `geocode-builder`: enables `builder` (implies `geocode-reader`). 64-bit
//!   targets only.
//! - `format` needs no feature.

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub mod format;

#[cfg(feature = "geocode-reader")]
pub mod reader;

#[cfg(feature = "geocode-builder")]
pub mod builder;
