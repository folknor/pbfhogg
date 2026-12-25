//! Extract elements within a geographic bounding box. Equivalent to `osmium extract`.

use std::path::{Path, PathBuf};

use crate::commands::clean::CleanAttrs;
use crate::error::Error;
use crate::read::input::{InputSource, PinnedInput};
use crate::write::WriteOptions;

use super::Result;
use crate::commands::header_overrides::HeaderOverrides;

mod common;
mod complete;
mod fused;
mod membership;
mod multi;
mod multi_dep;
mod multi_fused;
mod node_frames;
mod polygon;
mod simple;
mod smart;
mod way_frames;

// ---------------------------------------------------------------------------
// Bounding box
// ---------------------------------------------------------------------------

pub use crate::geo::Bbox;
pub use polygon::{Polygon, PolygonRings};

/// Parse a bbox string in osmium convention: `minlon,minlat,maxlon,maxlat`.
///
/// The values are validated as typed, then each edge is quantized from its
/// own text to the decimicrodegree that decimal names, rounding half away
/// from zero (see `geo::quantize_decimal_text`), and stored as that
/// decimicrodegree over `1e7`. So `12.4` selects column `124000000` exactly,
/// as osmium's parser does, rather than whatever an f64 product of it
/// rounds to, and an edge typed with more than seven decimals is resolved
/// from its digits, not from the nearest f64.
// The messages show the bad input value, which is more useful to users than the
// underlying ParseFloatError ("invalid float literal").
pub fn parse_bbox(s: &str) -> Result<Bbox> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 4 {
        return Err(Error::invalid_argument(format!(
            "bbox must have 4 comma-separated values, got {}",
            parts.len()
        )));
    }
    let min_lon: f64 = parts[0]
        .trim()
        .parse()
        .map_err(|_| Error::invalid_argument(format!("invalid min_lon: {}", parts[0])))?;
    let min_lat: f64 = parts[1]
        .trim()
        .parse()
        .map_err(|_| Error::invalid_argument(format!("invalid min_lat: {}", parts[1])))?;
    let max_lon: f64 = parts[2]
        .trim()
        .parse()
        .map_err(|_| Error::invalid_argument(format!("invalid max_lon: {}", parts[2])))?;
    let max_lat: f64 = parts[3]
        .trim()
        .parse()
        .map_err(|_| Error::invalid_argument(format!("invalid max_lat: {}", parts[3])))?;

    Bbox::try_new(min_lon, min_lat, max_lon, max_lat)?
        .quantized_from_tokens([parts[0], parts[1], parts[2], parts[3]])
        .ok_or_else(|| Error::invalid_argument(format!("bbox is not four decimal numbers: {s}")))
}

// ---------------------------------------------------------------------------
// Region
// ---------------------------------------------------------------------------

/// A geographic region filter for extraction.
pub enum Region {
    /// Rectangular bounding box.
    Bbox(Bbox),
    /// Prepared polygon region (see [`Polygon`]): osmium extract's integer
    /// point-in-polygon rule over one or more unioned geometries.
    Polygon(Polygon),
}

impl Region {
    /// Returns true if the point (lat, lon) in degrees falls within this region.
    ///
    /// A bbox quantizes the point by `geo::quantize_f64`, a polygon by the
    /// vertex rule `round(v * 1e7)`; both map an f64 made from a stored
    /// decimicrodegree back to that integer, so this agrees with what
    /// `extract` selects for every PBF node.
    pub fn contains(&self, lat: f64, lon: f64) -> bool {
        match self {
            Region::Bbox(bbox) => bbox.contains(lat, lon),
            Region::Polygon(polygon) => polygon.contains_degrees(lat, lon),
        }
    }

    /// Fast containment test using decimicrodegree integer coordinates.
    ///
    /// `exact` must be `BboxInt::inside_bbox(self.bbox())`, computed once by
    /// the caller. For a bbox region it is the membership rule itself: four
    /// integer compares against the quantized, inclusive box. For a polygon
    /// it is the integer envelope of every geometry, so a sound prefilter;
    /// the polygon's own integer test decides the rest.
    fn contains_decimicro(&self, exact: &common::BboxInt, lat: i32, lon: i32) -> bool {
        match self {
            Region::Bbox(_) => exact.contains(lat, lon),
            Region::Polygon(polygon) => {
                exact.contains(lat, lon) && polygon.contains_decimicro(lat, lon)
            }
        }
    }

    /// Refuse a box outside the WGS84 domain or with an inverted axis.
    ///
    /// `Bbox`'s fields are public, so a box can bypass [`Bbox::try_new`]. A
    /// region must lie in the domain: a deleted node record classifies at
    /// libosmium's undefined location (`i32::MAX` decimicrodegrees on each
    /// axis, 214.7483647 degrees), and only the domain keeps every region
    /// from containing it. Equal edges are allowed: a parsed box whose two
    /// edges quantize to one column is a valid one-column box. A polygon is
    /// built only through [`Polygon::new`], which validates its rings.
    fn check_domain(&self) -> Result<()> {
        let Region::Bbox(b) = self else {
            return Ok(());
        };
        for (name, value) in [("min_lat", b.min_lat), ("max_lat", b.max_lat)] {
            crate::coord_pack::validate_lat(name, value).map_err(Error::invalid_argument_from)?;
        }
        for (name, value) in [("min_lon", b.min_lon), ("max_lon", b.max_lon)] {
            crate::coord_pack::validate_lon(name, value).map_err(Error::invalid_argument_from)?;
        }
        if b.min_lon > b.max_lon || b.min_lat > b.max_lat {
            return Err(Error::invalid_argument(format!(
                "extract bbox edges are inverted: lon {}..{}, lat {}..{}",
                b.min_lon, b.max_lon, b.min_lat, b.max_lat
            )));
        }
        Ok(())
    }

    /// Returns the bounding box of this region.
    pub fn bbox(&self) -> &Bbox {
        match self {
            Region::Bbox(bbox) => bbox,
            Region::Polygon(polygon) => polygon.bbox(),
        }
    }
}

// ---------------------------------------------------------------------------
// GeoJSON parsing
// ---------------------------------------------------------------------------

/// Parse a GeoJSON file and extract polygon geometry as a `Region`.
///
/// Accepts:
/// - A bare Geometry with type "Polygon" or "MultiPolygon"
/// - A Feature with a Polygon/MultiPolygon geometry
/// - A FeatureCollection whose Polygon/MultiPolygon features are all
///   included, unioned (osmium takes the first feature only)
///
/// A failure to read or parse the file names it.
pub fn parse_geojson(path: &Path) -> Result<Region> {
    let data = crate::read::input::read_to_string(path)?;
    parse_geojson_text(&data).map_err(|e| e.locate(crate::error::Location::in_file(path)))
}

fn parse_geojson_text(data: &str) -> Result<Region> {
    let value: serde_json::Value =
        serde_json::from_str(data).map_err(|e| Error::invalid_data_with("invalid GeoJSON", e))?;
    let geometries = extract_geometries(&value)?;
    let mut prepared = Vec::with_capacity(geometries.len());
    for geometry in geometries {
        let geo_type = geometry
            .get("type")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| Error::invalid_data("geometry missing 'type' field"))?;
        let coords = geometry
            .get("coordinates")
            .ok_or_else(|| Error::invalid_data("geometry missing 'coordinates' field"))?;
        prepared.push(parse_geometry_by_type(geo_type, coords)?);
    }
    Ok(Region::Polygon(Polygon::new(&prepared)?))
}

/// Navigate Feature/FeatureCollection to find the geometry object.
fn extract_geometries(value: &serde_json::Value) -> Result<Vec<&serde_json::Value>> {
    let obj_type = value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| Error::invalid_data("GeoJSON missing 'type' field"))?;
    match obj_type {
        "Polygon" | "MultiPolygon" => Ok(vec![value]),
        "Feature" => {
            let geom = value
                .get("geometry")
                .ok_or_else(|| Error::invalid_data("Feature missing 'geometry' field"))?;
            Ok(vec![geom])
        }
        "FeatureCollection" => {
            let features = value
                .get("features")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| Error::invalid_data("FeatureCollection missing 'features' array"))?;
            if features.is_empty() {
                return Err(Error::invalid_data("FeatureCollection has no features"));
            }
            features
                .iter()
                .enumerate()
                .map(|(i, feature)| {
                    feature.get("geometry").ok_or_else(|| {
                        Error::invalid_data(format!(
                            "FeatureCollection feature {i} missing 'geometry' field"
                        ))
                    })
                })
                .collect()
        }
        other => Err(Error::invalid_data(format!(
            "unsupported GeoJSON type: {other}"
        ))),
    }
}

/// Dispatch to the right parser based on geometry type.
fn parse_geometry_by_type(geo_type: &str, coords: &serde_json::Value) -> Result<Vec<PolygonRings>> {
    match geo_type {
        "Polygon" => {
            let poly = parse_polygon_coordinates(coords)?;
            Ok(vec![poly])
        }
        "MultiPolygon" => {
            let arr = coords
                .as_array()
                .ok_or_else(|| Error::invalid_data("MultiPolygon coordinates must be an array"))?;
            let mut polygons = Vec::with_capacity(arr.len());
            for polygon_coords in arr {
                polygons.push(parse_polygon_coordinates(polygon_coords)?);
            }
            Ok(polygons)
        }
        other => Err(Error::invalid_data(format!(
            "unsupported geometry type: {other}"
        ))),
    }
}

/// Parse one polygon's coordinate array: `[exterior_ring, hole1, hole2, ...]`.
fn parse_polygon_coordinates(coords: &serde_json::Value) -> Result<PolygonRings> {
    let rings = coords
        .as_array()
        .ok_or_else(|| Error::invalid_data("polygon coordinates must be an array of rings"))?;
    let exterior_val = rings
        .first()
        .ok_or_else(|| Error::invalid_data("polygon must have at least one ring"))?;
    let exterior = parse_ring(exterior_val)?;
    let mut holes = Vec::new();
    for hole_val in rings.iter().skip(1) {
        holes.push(parse_ring(hole_val)?);
    }
    Ok(PolygonRings { exterior, holes })
}

/// Parse one ring's coordinate array: `[[lon, lat], ...]`.
fn parse_ring(ring: &serde_json::Value) -> Result<Vec<(f64, f64)>> {
    let points = ring
        .as_array()
        .ok_or_else(|| Error::invalid_data("ring must be an array of coordinate pairs"))?;
    // Refused here as osmium's parser does; `Polygon::new` repeats the check
    // with the domain and area refusals, for rings built in code too.
    if points.len() < 3 {
        return Err(Error::invalid_data(
            "polygon ring must contain at least 3 coordinate positions",
        ));
    }
    let mut result = Vec::with_capacity(points.len());
    for point in points {
        let pair = point
            .as_array()
            .ok_or_else(|| Error::invalid_data("coordinate must be a [lon, lat] array"))?;
        // osmium requires exactly two numbers; a GeoJSON position may carry
        // an altitude, which is ignored here.
        if pair.len() < 2 {
            return Err(Error::invalid_data(
                "coordinate array must have at least 2 elements",
            ));
        }
        let lon = pair[0]
            .as_f64()
            .ok_or_else(|| Error::invalid_data("coordinate lon must be a number"))?;
        let lat = pair[1]
            .as_f64()
            .ok_or_else(|| Error::invalid_data("coordinate lat must be a number"))?;
        result.push((lon, lat));
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// Config file parsing (multi-extract)
// ---------------------------------------------------------------------------

/// A single extract slot parsed from a config file.
pub struct ExtractSlot {
    pub region: Region,
    pub output: std::path::PathBuf,
    /// The GeoJSON file this slot's region was read from (its `polygon_file`
    /// entry resolved against the config's directory), when it names one. An
    /// input of the run, so callers refuse an output that aliases it.
    pub polygon_file: Option<std::path::PathBuf>,
}

/// Parse a multi-extract JSON config file.
///
/// Returns `(directory, extracts)` where `directory` is the optional output
/// directory from the config and `extracts` is the list of extract slots.
///
/// Config format:
/// ```json
/// {
///   "directory": "/output",
///   "extracts": [
///     { "output": "denmark.osm.pbf", "bbox": [8.09, 54.80, 12.69, 57.73] },
///     { "output": "berlin.osm.pbf", "polygon": { "type": "Polygon", "coordinates": [...] } },
///     { "output": "hamburg.osm.pbf", "polygon_file": "hamburg.geojson" }
///   ]
/// }
/// ```
pub fn parse_extract_config(
    config_path: &Path,
) -> Result<(Option<std::path::PathBuf>, Vec<ExtractSlot>)> {
    parse_extract_config_with_output_directory(config_path, None)
}

/// Parse a multi-extract config, optionally rebasing its outputs under a CLI
/// output-directory override.
///
/// Under an override, every output must land below it: an output whose kept
/// subpath holds `..` or names no file is refused. An absolute output is
/// compared with the configured output directory, which is derived from
/// `config_path`; when that directory is relative (a relative `config_path`)
/// an absolute output is refused, because only the caller knows the working
/// directory that anchors it. Pass an absolute `config_path` to rebase
/// absolute outputs.
///
/// A failure names the file it is about: the config itself, or the polygon
/// file an entry names.
pub fn parse_extract_config_with_output_directory(
    config_path: &Path,
    directory_override: Option<&Path>,
) -> Result<(Option<PathBuf>, Vec<ExtractSlot>)> {
    let data = crate::read::input::read_to_string(config_path)?;
    parse_extract_config_text(&data, config_path, directory_override)
        .map_err(|e| e.locate(crate::error::Location::in_file(config_path)))
}

fn parse_extract_config_text(
    data: &str,
    config_path: &Path,
    directory_override: Option<&Path>,
) -> Result<(Option<PathBuf>, Vec<ExtractSlot>)> {
    let value: serde_json::Value = serde_json::from_str(data)
        .map_err(|e| Error::invalid_data_with("invalid extract config JSON", e))?;

    let directory = value
        .get("directory")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from);

    let extracts_arr = value
        .get("extracts")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| Error::invalid_data("config must have an 'extracts' array"))?;

    if extracts_arr.is_empty() {
        return Err(Error::invalid_data("'extracts' array must not be empty"));
    }
    if extracts_arr.len() > crate::tunables::MAX_EXTRACTS {
        return Err(Error::invalid_data(format!(
            "too many extracts: {} (max {})",
            extracts_arr.len(),
            crate::tunables::MAX_EXTRACTS
        )));
    }

    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));

    // A relative config directory is anchored at the config file, by design.
    // osmium extract uses a relative directory from the process working
    // directory, so the same config can select different output roots there.
    let configured_output_dir = directory.as_deref().map(|dir| {
        if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            config_dir.join(dir)
        }
    });
    let default_output_dir = configured_output_dir.as_deref().unwrap_or(config_dir);
    let resolve_dir = directory_override.unwrap_or(default_output_dir);

    // The same document again, keeping each entry's raw text, so a bbox edge
    // can be quantized from its own number token (see `parse_bbox`).
    let raw_entries: Vec<&serde_json::value::RawValue> = raw_member(data, "extracts")
        .and_then(|raw| serde_json::from_str(raw.get()).ok())
        .ok_or_else(|| Error::internal("extract config: raw reparse disagrees with parse"))?;

    let mut slots = Vec::with_capacity(extracts_arr.len());
    let mut output_paths: Vec<std::path::PathBuf> = Vec::with_capacity(extracts_arr.len());

    for (i, entry) in extracts_arr.iter().enumerate() {
        let output_name = entry
            .get("output")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| Error::invalid_data(format!("extract[{i}] missing 'output' field")))?;

        let output_name_path = Path::new(output_name);
        let output_path = if directory_override.is_some() {
            rebase_config_output(i, output_name_path, default_output_dir, resolve_dir)?
        } else {
            resolve_dir.join(output_name_path)
        };
        if output_paths.contains(&output_path) {
            return Err(Error::invalid_data(format!(
                "duplicate output path: {}",
                output_path.display()
            )));
        }
        output_paths.push(output_path.clone());

        let region = parse_extract_geometry(entry, raw_entries.get(i).copied(), i, config_dir)?;
        let polygon_file = entry
            .get("polygon_file")
            .and_then(serde_json::Value::as_str)
            .map(|name| config_dir.join(name));
        slots.push(ExtractSlot {
            region,
            output: output_path,
            polygon_file,
        });
    }

    Ok((directory, slots))
}

/// Place one configured output under the `-d` override, or say why it cannot
/// be placed there.
///
/// osmium extract concatenates its output-directory string and configured
/// output string, including when the latter is absolute. Under pbfhogg's -d
/// override, absolute paths below the configured root keep their relative
/// suffix, while paths outside that root are reduced to their filename. The
/// comparison is lexical, by whole components, with `..` in the root kept as
/// spelled. The suffix kept must name a file below the override: it may hold
/// only ordinary components (`.` is dropped), so `..` or an empty suffix is
/// refused rather than allowed to leave the override or name it. A symlinked
/// directory inside the override is followed; containment is lexical.
fn rebase_config_output(
    index: usize,
    output: &Path,
    old_root: &Path,
    new_root: &Path,
) -> Result<PathBuf> {
    use std::path::Component;
    let suffix: &Path = if output.is_absolute() {
        if !old_root.is_absolute() {
            // Comparing an absolute output with a relative root always fails
            // and would silently drop the output's subdirectories. Anchoring
            // the root needs the working directory, which is the caller's
            // (ADR-0016): the caller passes an absolute config path.
            return Err(Error::invalid_data(format!(
                "extract[{index}] output {} is absolute but the configured output directory {} is relative; \
                 give the config as an absolute path",
                output.display(),
                old_root.display()
            )));
        }
        match output.strip_prefix(old_root) {
            Ok(rest) => rest,
            Err(_) => output.file_name().map_or(Path::new(""), Path::new),
        }
    } else {
        output
    };
    let mut kept = PathBuf::new();
    for component in suffix.components() {
        match component {
            Component::Normal(part) => kept.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::invalid_data(format!(
                    "extract[{index}] output {} would leave the output directory {}",
                    output.display(),
                    new_root.display()
                )));
            }
        }
    }
    if kept.as_os_str().is_empty() {
        return Err(Error::invalid_data(format!(
            "extract[{index}] output '{}' names no file below the output directory {}",
            output.display(),
            new_root.display()
        )));
    }
    Ok(new_root.join(kept))
}

/// The raw text of `key` in the JSON object `text`, or `None` when `text` is
/// not an object or has no such member. A repeated key resolves to its last
/// occurrence, as `serde_json::Value` resolves it.
fn raw_member<'a>(text: &'a str, key: &str) -> Option<&'a serde_json::value::RawValue> {
    let map: std::collections::HashMap<String, &serde_json::value::RawValue> =
        serde_json::from_str(text).ok()?;
    map.get(key).copied()
}

/// Parse the geometry for a single extract entry in a config file. `raw` is
/// the same entry's raw JSON text, from which bbox edges are quantized.
fn parse_extract_geometry(
    entry: &serde_json::Value,
    raw: Option<&serde_json::value::RawValue>,
    index: usize,
    config_dir: &Path,
) -> Result<Region> {
    let has_bbox = entry.get("bbox").is_some();
    let has_polygon = entry.get("polygon").is_some();
    let has_polygon_file = entry.get("polygon_file").is_some();

    let geo_count =
        usize::from(has_bbox) + usize::from(has_polygon) + usize::from(has_polygon_file);
    if geo_count == 0 {
        return Err(Error::invalid_data(format!(
            "extract[{index}] must have exactly one of 'bbox', 'polygon', or 'polygon_file'"
        )));
    }
    if geo_count > 1 {
        return Err(Error::invalid_data(format!(
            "extract[{index}] has multiple geometry fields; use exactly one of 'bbox', 'polygon', or 'polygon_file'"
        )));
    }

    if has_bbox {
        let arr = entry
            .get("bbox")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| {
                Error::invalid_data(format!("extract[{index}] 'bbox' must be an array"))
            })?;
        if arr.len() != 4 {
            return Err(Error::invalid_data(format!(
                "extract[{index}] 'bbox' must have 4 elements, got {}",
                arr.len()
            )));
        }
        let number = |slot: usize| {
            arr[slot].as_f64().ok_or_else(|| {
                Error::invalid_data(format!("extract[{index}] bbox[{slot}] must be a number"))
            })
        };
        let min_lon = number(0)?;
        let min_lat = number(1)?;
        let max_lon = number(2)?;
        let max_lat = number(3)?;
        // The config is the input here, so a bad box is invalid data, not an
        // invalid argument: a deliberate reclassification that keeps the
        // `Bbox` refusal as the cause.
        let validated = Bbox::try_new(min_lon, min_lat, max_lon, max_lat)
            .map_err(|e| Error::invalid_data_with(format!("extract[{index}] bbox"), e))?;
        // Each edge is then quantized from its own number token, as a `-b`
        // edge is, rather than from the f64 it parsed to: past seven decimals
        // the f64 can sit on the other side of a half-unit than the digits do.
        let tokens: Vec<&serde_json::value::RawValue> = raw
            .and_then(|raw| raw_member(raw.get(), "bbox"))
            .and_then(|raw| serde_json::from_str(raw.get()).ok())
            .filter(|tokens: &Vec<_>| tokens.len() == 4)
            .ok_or_else(|| Error::internal("extract config: raw bbox disagrees with parse"))?;
        return validated
            .quantized_from_tokens([
                tokens[0].get(),
                tokens[1].get(),
                tokens[2].get(),
                tokens[3].get(),
            ])
            .map(Region::Bbox)
            .ok_or_else(|| {
                Error::invalid_data(format!(
                    "extract[{index}] bbox edges must be decimal numbers"
                ))
            });
    }

    if has_polygon {
        let geom = entry
            .get("polygon")
            .ok_or_else(|| Error::invalid_data(format!("extract[{index}] missing 'polygon'")))?;
        let mut geometries = Vec::new();
        for geometry in extract_geometries(geom)? {
            let geo_type = geometry
                .get("type")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    Error::invalid_data(format!("extract[{index}] polygon missing 'type' field"))
                })?;
            let coords = geometry.get("coordinates").ok_or_else(|| {
                Error::invalid_data(format!(
                    "extract[{index}] polygon missing 'coordinates' field"
                ))
            })?;
            geometries.push(parse_geometry_by_type(geo_type, coords)?);
        }
        return Ok(Region::Polygon(Polygon::new(&geometries)?));
    }

    // has_polygon_file
    let file_str = entry
        .get("polygon_file")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            Error::invalid_data(format!("extract[{index}] 'polygon_file' must be a string"))
        })?;
    let polygon_path = config_dir.join(file_str);
    parse_geojson(&polygon_path)
}

/// Extract every region in one run, writing region `i` to member `i` of
/// `outputs`, and publish the whole set once every extract has succeeded.
///
/// `outputs` is checked in full when it is built, so a refusal for any
/// region costs no extraction work, and a failure in any region publishes
/// nothing.
///
/// The input is read in several passes, so it must be a regular file
/// (`InvalidArgument` otherwise), and is pinned once for the
/// whole run, every region included (see [`InputSource::pin`] and
/// [`PinnedInput`]): a path is pinned here, a caller's pin is used as it is.
/// Where a later open cannot reach the pinned file, an input replaced
/// mid-run fails with `InputReplaced`.
///
/// Every strategy, cleaned or not, sorted input or not, serves every region
/// from one run over the input rather than one extract per region. On a
/// sorted input simple reads each blob of a kind once when every blob of the
/// kind carries an indexdata ID range, blobs whose ranges overlap read
/// together, refusing a blob whose range or count is not exact, and
/// otherwise (an overlap the planner refuses) visits the kind twice, a
/// classify pass and a write pass; on an unsorted input it classifies every
/// kind, then writes once in file order, copying no node blob raw, as its
/// single extract does. Complete-ways and smart classify every kind into
/// shared region masks, smart sweeps the way blobs once more, and one write
/// pass in file order follows. The run writes every output through a
/// buffered synchronous writer and refuses a named backend, and no node
/// blob is copied raw under complete-ways or smart. The run holds a writer per
/// region, so before the input is pinned it asks the host for those
/// descriptors (`ProcessActions::fd_allowance`), plus the pin and a fixed
/// allowance, whatever the strategy. The library never
/// raises the open-file limit: a caller extracting more regions than its
/// soft `RLIMIT_NOFILE` leaves room for raises the limit itself, has its
/// `ProcessActions` grant more, or extracts fewer regions per call. Each
/// output's staging descriptor is the caller's, opened when it built
/// `outputs`.
///
/// # Errors
/// Besides read, decode and write failures: a backend named in `write`
/// (`InvalidArgument`), a region count unequal to the
/// output count, an input that is not a regular file, or a host that allows
/// fewer descriptors than the run holds, refused before the input is read.
#[allow(clippy::too_many_arguments)]
pub fn extract_multi<'a>(
    input: impl Into<InputSource<'a>>,
    regions: &[Region],
    outputs: impl crate::output::BindOutputSet,
    strategy: ExtractStrategy,
    set_bounds: bool,
    clean: &CleanAttrs,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Host,
) -> Result<Vec<ExtractStats>> {
    if write.backend.is_some() {
        return Err(Error::invalid_argument(
            "an extract of several regions has a writer of its own and takes no output backend",
        ));
    }
    for region in regions {
        region.check_domain()?;
    }
    let host = &host.enter()?;
    let outputs = crate::output::bind_unissued(outputs, &host.invocation)?;
    host.invocation.check()?;
    if regions.len() != outputs.len() {
        return Err(Error::invalid_argument(format!(
            "got {} outputs for {} extract regions",
            outputs.len(),
            regions.len()
        )));
    }
    let source: InputSource<'a> = input.into();
    // Held to the end of the run, past the pin and every writer: declared
    // before the pin, so it drops after it.
    let _reservation = admit_multi_descriptors(source, regions.len(), host)?;
    // One pin for the run: every pass of the shared run opens the input
    // again through it.
    let pin = source.pin(host)?;
    let stats = extract_multi_to(
        &pin, regions, &outputs, strategy, set_bounds, clean, write, overrides, host,
    )?;
    outputs.publish()?;
    Ok(stats)
}

/// Ask the host for the descriptors a multi-region run opens and holds, and
/// refuse it up front when allowed fewer, before the input is pinned or
/// read. Every strategy takes one shared run, which holds one synchronous
/// writer per region for the whole scan, so it asks for one per region. It
/// adds the new pin (none for a caller's pin)
/// and [`EXTRACT_MULTI_EXTRA_FDS`]. The outputs' staging descriptors were opened
/// when the caller built the set and are already counted as open.
///
/// [`EXTRACT_MULTI_EXTRA_FDS`]: crate::tunables::EXTRACT_MULTI_EXTRA_FDS
fn admit_multi_descriptors(
    source: InputSource<'_>,
    regions: usize,
    host: &crate::host::Entered<'_>,
) -> Result<crate::process::FdReservation> {
    let writers = regions;
    let new_pins = crate::read::input::new_pins(&[source]);
    let what = format!(
        "a single-pass multi-region extract holds a writer per region for the whole \
         scan: {regions} regions ({writers} writers, {new_pins} input to pin)"
    );
    super::descriptors::admit(
        &super::descriptors::Demand {
            held: writers.saturating_add(new_pins),
            extra: crate::tunables::EXTRACT_MULTI_EXTRA_FDS,
            what: &what,
            fewer: "extract fewer regions per call",
        },
        host,
    )
}

#[allow(clippy::too_many_arguments)]
fn extract_multi_to(
    input: &PinnedInput,
    regions: &[Region],
    outputs: &crate::output::BoundOutputSet,
    strategy: ExtractStrategy,
    set_bounds: bool,
    clean: &CleanAttrs,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<Vec<ExtractStats>> {
    // One shared run for every input, sorted or not: simple's pass, or the
    // dependency engine for complete-ways and smart. Both write through the
    // synchronous writer, so only the compression and
    // the input-side direct-IO flag reach them.
    match strategy {
        ExtractStrategy::Simple => multi::try_extract_multi_single_pass(
            input,
            regions,
            outputs,
            set_bounds,
            clean,
            write.compression,
            write.direct_reads,
            overrides,
            host,
        ),
        ExtractStrategy::CompleteWays | ExtractStrategy::Smart => {
            // The admission `extract_to` applies to these strategies, once
            // for the run: refused without indexdata unless forced.
            require_dependency_indexdata(input, write, host)?;
            multi_dep::try_extract_multi_dependent(
                input,
                regions,
                outputs,
                strategy,
                set_bounds,
                clean,
                write.compression,
                write.direct_reads,
                overrides,
                host,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Stats
// ---------------------------------------------------------------------------

/// Extraction strategy determining how referential completeness is handled.
///
/// Every strategy starts from the nodes inside the region (for a bbox: the
/// node's decimicrodegree coordinates within the edges, each quantized to a
/// decimicrodegree, inclusive on all four sides) and the ways with at least
/// one of those nodes. A relation is *matched* when it has a member node
/// inside the region or a member way among those ways. The strategies differ
/// in what they add; `docs/cli/commands.md` "### extract" states the rules
/// and their relation to osmium extract's strategies of the same names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractStrategy {
    /// Nodes in the region, ways with a node in the region (their other
    /// nodes are not added, so ways may reference absent nodes), matched
    /// relations. No relation-to-relation step.
    Simple,
    /// As simple, plus every node of every included way, plus every relation
    /// that has an included relation as a member, recursively.
    CompleteWays,
    /// As complete-ways, plus, for each directly matched relation whose
    /// first `type` tag is `multipolygon` or `boundary`, its member nodes and
    /// member ways (wherever they lie) and every node of those ways. Nested
    /// relations and parent relations are not completed.
    Smart,
}

/// Element counts for one extract. Every counter is observed - counted from
/// elements this command decoded - never taken from `BlobHeader.indexdata`.
pub struct ExtractStats {
    /// Node records written for IDs selected inside the region. Where an ID
    /// repeats (history-shaped input), every record written for it counts,
    /// including a deleted one or one outside the region. A blob copied
    /// through raw contributes the node count its classify-phase decode
    /// observed, not its indexdata `count`; see `common::Passthrough`.
    pub nodes_in_bbox: u64,
    pub nodes_from_ways: u64,
    pub nodes_from_relations: u64,
    pub ways_written: u64,
    pub ways_from_relations: u64,
    pub relations_written: u64,
    pub strategy: &'static str,
}

impl ExtractStats {
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let total_nodes = self.nodes_in_bbox + self.nodes_from_ways + self.nodes_from_relations;
        let total_ways = self.ways_written + self.ways_from_relations;
        if self.nodes_from_relations > 0 || self.ways_from_relations > 0 {
            writeln!(
                w,
                "Extract ({}): {} nodes ({} in bbox, {} from ways, {} from relations), \
                 {} ways ({} from relations), {} relations",
                self.strategy,
                total_nodes,
                self.nodes_in_bbox,
                self.nodes_from_ways,
                self.nodes_from_relations,
                total_ways,
                self.ways_from_relations,
                self.relations_written,
            )?;
        } else {
            writeln!(
                w,
                "Extract ({}): {} nodes ({} in bbox, {} from ways), {} ways, {} relations",
                self.strategy,
                total_nodes,
                self.nodes_in_bbox,
                self.nodes_from_ways,
                total_ways,
                self.relations_written,
            )?;
        }

        Ok(())
    }
}

/// What every extract strategy states about its output header.
///
/// Order is the input's: every strategy writes the selected elements in input
/// order (per kind, or in file order on the unsorted simple fallback), so an
/// extract of a sorted file is sorted and an extract of an unsorted file must
/// not say it is. Ways are re-encoded (only node blobs are ever copied raw),
/// so no prepass enrichment survives; each way keeps its inline coordinates
/// under `coords`, which follows the input's `LocationsOnWays` declaration. The bbox is the input's, which contains
/// every extracted coordinate, unless `--set-bounds` asks for the region's
/// envelope - which complete_ways and smart exceed by design with the
/// out-of-region nodes of selected ways (osmium's `--set-bounds` does the
/// same). That envelope is the effective one, each edge quantized to the
/// decimicrodegree membership uses (`BboxInt::inside_bbox`), so it names the
/// columns actually selected and is the same whether the box came from `-b`
/// text, a `--config` entry or a library caller's f64.
fn output_facts(
    set_bounds: bool,
    bbox: &Bbox,
    coords: crate::owned::WayCoords,
) -> crate::commands::output_header::OutputFacts {
    use crate::commands::output_header::{Bbox as HeaderBbox, OutputFacts};
    use crate::coord_fmt::from_decimicro;
    OutputFacts {
        bbox: if set_bounds {
            let q = common::BboxInt::inside_bbox(bbox);
            HeaderBbox::Region(
                from_decimicro(q.min_lon),
                from_decimicro(q.min_lat),
                from_decimicro(q.max_lon),
                from_decimicro(q.max_lat),
            )
        } else {
            HeaderBbox::Carry
        },
        ..OutputFacts::carry(coords.rewritten())
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Extract elements within `region` from `input` and write to `output`.
///
/// The input is read in several passes, so it must be a regular file
/// (`InvalidArgument` otherwise), and is pinned for the run
/// (see [`InputSource::pin`] and [`PinnedInput`]): a path is pinned here, a
/// caller's pin is used as it is. Where a later open cannot reach the pinned
/// file, an input replaced mid-run fails with `InputReplaced`.
#[allow(clippy::too_many_arguments)]
pub fn extract<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    region: &Region,
    strategy: ExtractStrategy,
    set_bounds: bool,
    clean: &CleanAttrs,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Host,
) -> Result<ExtractStats> {
    region.check_domain()?;
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    // Every pass opens the input again, each through its own open file
    // description (the probes, the schedule walks, the header read, the
    // classify descriptors and the write passes), and each is derived from
    // this one pin, so a file renamed over the input mid-run cannot be read
    // partly from each: where `/proc/self/fd` reopens the pin every open
    // reaches the pinned file, otherwise on Unix a replaced input fails the
    // run (`PinnedInput` says what it does off Unix). Taken before any
    // other open of it.
    let pin = input.into().pin(host)?;
    let result = extract_to(
        &pin, &output, region, strategy, set_bounds, clean, write, overrides, host,
    )?;
    output.publish()?;
    Ok(result)
}

/// [`extract`] writing to a borrowed output it does not publish.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn extract_to(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    region: &Region,
    strategy: ExtractStrategy,
    set_bounds: bool,
    clean: &CleanAttrs,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<ExtractStats> {
    if !matches!(strategy, ExtractStrategy::Simple) {
        require_dependency_indexdata(input, write, host)?;
    }
    extract_admitted(
        input,
        output,
        region,
        strategy,
        set_bounds,
        clean,
        write,
        overrides,
        Some(node_frames::Limits::DEFAULT),
        host,
    )
}

/// [`extract_to`] after its indexdata admission, with the node-frame limits
/// chosen by the caller (the node-frame tests run it without frames or with
/// small limits).
#[allow(clippy::too_many_arguments)]
fn extract_admitted(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    region: &Region,
    strategy: ExtractStrategy,
    set_bounds: bool,
    clean: &CleanAttrs,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    frame_limits: Option<node_frames::Limits>,
    host: &crate::host::Entered<'_>,
) -> Result<ExtractStats> {
    let result = match strategy {
        ExtractStrategy::Simple => simple::extract_simple(
            input,
            output,
            region,
            set_bounds,
            clean,
            write,
            overrides,
            frame_limits,
            host,
        ),
        ExtractStrategy::CompleteWays => complete::extract_complete_ways(
            input,
            output,
            region,
            set_bounds,
            clean,
            write,
            overrides,
            frame_limits,
            host,
        ),
        ExtractStrategy::Smart => smart::extract_smart(
            input,
            output,
            region,
            set_bounds,
            clean,
            write,
            overrides,
            frame_limits,
            host,
        ),
    }?;
    host.invocation
        .counter("extract_nodes_in_bbox", result.nodes_in_bbox);
    host.invocation
        .counter("extract_nodes_from_ways", result.nodes_from_ways);
    host.invocation
        .counter("extract_nodes_from_relations", result.nodes_from_relations);
    host.invocation
        .counter("extract_ways_written", result.ways_written);
    host.invocation
        .counter("extract_ways_from_relations", result.ways_from_relations);
    host.invocation
        .counter("extract_relations_written", result.relations_written);
    Ok(result)
}

/// Complete-ways and smart refuse an input without blob-level indexdata
/// unless `write.force` is set.
fn require_dependency_indexdata(
    input: &PinnedInput,
    write: &WriteOptions,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    // A front read of its own, dropped at once: the passes read the header
    // again on their own descriptions.
    super::input_front::InputFront::open(input, write.direct_reads, host)?.require_indexdata(
        write.force,
        "input PBF has no blob-level indexdata. Without it, blobs cannot be skipped by \
         element type or node bounding box, and may be decompressed repeatedly across \
         processing phases.",
        host,
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// Tests use `unwrap()` throughout because panicking is the correct failure mode
// for unit tests -- it immediately fails the test with a clear backtrace pointing
// to the exact call site. Propagating Results via `-> Result<()>` in tests would
// lose the backtrace and produce less actionable error messages. The crate-wide
// `unwrap_used = "deny"` lint is designed for production code where panics are
// unacceptable; test code is exempt via this module-level allow.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::coord_fmt::from_decimicro;
    use pbfhogg_test_scratch::TestScratch;
    use std::io::Write as _;

    const SCOPED_STRINGS: [&str; 5] = ["", "name", "fixture", "type", "multipolygon"];

    fn scoped_fixture(discarded: bool) -> [Vec<u8>; 3] {
        scoped_groups(discarded)
            .map(|groups| crate::read::wire_fixtures::block(&SCOPED_STRINGS, &groups))
    }

    /// The fixture's groups in one block, ways first, then nodes, then
    /// relations: kinds out of order inside one unindexed blob.
    fn scoped_mixed_block(discarded: bool) -> Vec<u8> {
        let [nodes, ways, relations] = scoped_groups(discarded);
        let groups: Vec<_> = ways.into_iter().chain(nodes).chain(relations).collect();
        crate::read::wire_fixtures::block(&SCOPED_STRINGS, &groups)
    }

    fn scoped_groups(discarded: bool) -> [Vec<crate::read::wire_fixtures::Group>; 3] {
        use crate::read::wire_fixtures::{
            Group, dense, field_bytes, packed, plain_node, relation, way,
        };

        let bad_sid = SCOPED_STRINGS.len() as u64;
        let mut plain = plain_node(7, 70_000_000, 70_000_000, &[(1, 2)], None);
        if discarded {
            // A well-framed Info whose user_sid lies past the string table:
            // classification reads only `visible` from a plain node's Info
            // (a truncated Info is refused there), so only the write walk of
            // a retained node would meet this.
            let mut info = Vec::new();
            crate::read::wire_fixtures::field_varint(&mut info, 5, bad_sid);
            field_bytes(&mut plain, 4, &info);
        }
        let mut nodes = dense(
            &[
                (1, 0, 0),
                (2, 20_000_000, 20_000_000),
                (4, 40_000_000, 40_000_000),
                (5, 50_000_000, 50_000_000),
                (6, 60_000_000, 60_000_000),
            ],
            &[1, 2, 0, 0, 0, 0, 1, if discarded { bad_sid } else { 2 }, 0],
        );
        let mut info = Vec::new();
        field_bytes(&mut info, 1, &packed([3; 5]));
        field_bytes(&mut nodes, 5, &info);

        let mut matched_way = way(10, &[1, 2], (1, 2));
        field_bytes(&mut matched_way, 4, &[0x08, 0x03]);
        let mut matched_relation = relation(20, &[(0, 10, 1), (0, 11, 1)]);
        field_bytes(&mut matched_relation, 2, &packed([3]));
        field_bytes(&mut matched_relation, 3, &packed([4]));
        let mut discarded_relation = relation(22, &[(if discarded { bad_sid } else { 0 }, 7, 0)]);
        field_bytes(&mut discarded_relation, 2, &packed([3]));
        field_bytes(
            &mut discarded_relation,
            3,
            &packed([if discarded { bad_sid } else { 4 }]),
        );
        [
            // An indexed block may have both encodings, each in its own
            // group. The index scanner refuses mixed group fields.
            vec![
                Group {
                    dense: Some(nodes),
                    ..Group::default()
                },
                Group {
                    nodes: vec![plain],
                    ..Group::default()
                },
            ],
            vec![Group {
                ways: vec![
                    matched_way,
                    way(11, &[4, 5], (1, 2)),
                    way(12, &[7], (1, if discarded { bad_sid } else { 2 })),
                ],
                ..Group::default()
            }],
            vec![Group {
                relations: vec![
                    matched_relation,
                    relation(21, &[(0, 20, 2)]),
                    discarded_relation,
                ],
                ..Group::default()
            }],
        ]
    }

    /// The scoped fixture as one unindexed, unsorted blob holding every kind,
    /// ways first.
    fn write_scoped_mixed_fixture(path: &Path, discarded: bool) {
        use crate::block_builder::HeaderBuilder;
        use crate::write::compression::Compression;
        use crate::writer::PbfWriter;

        let mut writer = PbfWriter::new(std::fs::File::create(path).unwrap(), Compression::None);
        writer
            .write_header(&HeaderBuilder::new().build().unwrap())
            .unwrap();
        writer
            .write_primitive_block_no_indexdata(&scoped_mixed_block(discarded))
            .unwrap();
        writer.flush().unwrap();
    }

    fn write_scoped_fixture(path: &Path, discarded: bool, indexed: bool, sorted: bool) {
        use crate::block_builder::{HeaderBuilder, OwnedBlock};
        use crate::write::compression::Compression;
        use crate::writer::PbfWriter;

        let mut writer = PbfWriter::new(std::fs::File::create(path).unwrap(), Compression::None);
        let mut header = HeaderBuilder::new();
        if sorted {
            header = header.sorted();
        }
        writer.write_header(&header.build().unwrap()).unwrap();
        for (bytes, good) in scoped_fixture(discarded)
            .into_iter()
            .zip(scoped_fixture(false))
        {
            if indexed {
                writer
                    .write_primitive_block_owned(OwnedBlock {
                        bytes,
                        index: crate::blob_meta::scan_block_ids(&good).unwrap_or_else(|| {
                            panic!("well-formed fixture block must be indexable")
                        }),
                        tagdata: None,
                        way_members: None,
                    })
                    .unwrap();
            } else {
                writer.write_primitive_block_no_indexdata(&bytes).unwrap();
            }
        }
        writer.flush().unwrap();
    }

    fn scoped_extract(
        input: &Path,
        output: &Path,
        region: &Region,
        strategy: ExtractStrategy,
        force: bool,
    ) -> Result<ExtractStats> {
        extract(
            input,
            crate::Output::new(
                output,
                crate::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )?,
            region,
            strategy,
            false,
            &CleanAttrs::default(),
            &WriteOptions {
                compression: crate::write::compression::Compression::None,
                force,
                ..WriteOptions::default()
            },
            &HeaderOverrides::default(),
            &crate::host::Host::for_tests(),
        )
    }

    fn scoped_extract_multi(
        input: &Path,
        outputs: &[PathBuf],
        regions: &[Region],
        strategy: ExtractStrategy,
        force: bool,
    ) -> Result<Vec<ExtractStats>> {
        extract_multi(
            input,
            regions,
            crate::OutputSet::files(
                outputs,
                crate::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )?,
            strategy,
            false,
            &CleanAttrs::default(),
            &WriteOptions {
                compression: crate::write::compression::Compression::None,
                force,
                ..WriteOptions::default()
            },
            &HeaderOverrides::default(),
            &crate::host::Host::for_tests(),
        )
    }

    const STRATEGIES: [ExtractStrategy; 3] = [
        ExtractStrategy::Simple,
        ExtractStrategy::CompleteWays,
        ExtractStrategy::Smart,
    ];

    fn assert_scoped_fixture_selection(path: &Path, strategy: ExtractStrategy) {
        use crate::Element::{DenseNode, Node, Relation, Way};

        let (mut nodes, mut ways, mut relations) = (Vec::new(), Vec::new(), Vec::new());
        crate::ElementReader::open_with(path, false, &crate::host::Host::for_tests())
            .unwrap()
            .for_each(|element| match element {
                DenseNode(n) => {
                    assert_eq!(n.info().unwrap().version(), 3);
                    nodes.push(n.id());
                }
                Node(n) => nodes.push(n.id()),
                Way(w) => {
                    if w.id() == 10 {
                        assert_eq!(w.info().version(), Some(3));
                        assert_eq!(w.tags().next(), Some(("name", "fixture")));
                    }
                    ways.push(w.id());
                }
                Relation(r) => relations.push(r.id()),
            })
            .unwrap();
        let expected = match strategy {
            ExtractStrategy::Simple => (&[1][..], &[10][..], &[20][..]),
            ExtractStrategy::CompleteWays => (&[1, 2][..], &[10][..], &[20, 21][..]),
            ExtractStrategy::Smart => (&[1, 2, 4, 5][..], &[10, 11][..], &[20, 21][..]),
        };
        assert_eq!(
            (nodes.as_slice(), ways.as_slice(), relations.as_slice()),
            expected
        );
    }

    #[test]
    fn extract_scoped_validation_preserves_output_bytes() {
        let scratch = pbfhogg_test_scratch::scratch();
        let regions = [
            Region::Bbox(parse_bbox("-1,-1,1,1").unwrap()),
            Region::Bbox(parse_bbox("1.5,1.5,2.5,2.5").unwrap()),
        ];
        // The last case holds every kind in one unsorted, unindexed blob,
        // ways first, so the shared file-order write meets kind changes
        // inside one block.
        for (case, (indexed, sorted, mixed)) in [
            (true, true, false),
            (false, true, false),
            (false, false, false),
            (false, false, true),
        ]
        .into_iter()
        .enumerate()
        {
            let input = scratch.path().join(format!("good-{case}.pbf"));
            let malformed = scratch.path().join(format!("discarded-{case}.pbf"));
            if mixed {
                write_scoped_mixed_fixture(&input, false);
                write_scoped_mixed_fixture(&malformed, true);
            } else {
                write_scoped_fixture(&input, false, indexed, sorted);
                write_scoped_fixture(&malformed, true, indexed, sorted);
            }
            for strategy in STRATEGIES {
                let outputs = [0, 1].map(|region| {
                    scratch
                        .path()
                        .join(format!("multi-{case}-{strategy:?}-{region}.pbf"))
                });
                scoped_extract_multi(&input, &outputs, &regions, strategy, !indexed).unwrap();
                for (slot, (region, multi)) in regions.iter().zip(outputs).enumerate() {
                    let single = scratch
                        .path()
                        .join(format!("single-{case}-{strategy:?}-{slot}.pbf"));
                    scoped_extract(&input, &single, region, strategy, !indexed).unwrap();
                    if slot == 0 {
                        assert_scoped_fixture_selection(&single, strategy);
                    }
                    let good = std::fs::read(single).unwrap();
                    assert_eq!(
                        good,
                        std::fs::read(multi).unwrap(),
                        "{case} {strategy:?} region {slot}"
                    );
                    if slot == 0 {
                        let bad = scratch.path().join(format!("bad-{case}-{strategy:?}.pbf"));
                        scoped_extract(&malformed, &bad, region, strategy, !indexed).unwrap();
                        assert_eq!(good, std::fs::read(bad).unwrap(), "{case} {strategy:?}");
                    }
                }
                let outputs = [0, 1].map(|region| {
                    scratch
                        .path()
                        .join(format!("multi-bad-{case}-{strategy:?}-{region}.pbf"))
                });
                scoped_extract_multi(&malformed, &outputs, &regions, strategy, !indexed).unwrap();
                for (region, bad) in outputs.into_iter().enumerate() {
                    let good = scratch
                        .path()
                        .join(format!("multi-{case}-{strategy:?}-{region}.pbf"));
                    assert_eq!(std::fs::read(good).unwrap(), std::fs::read(bad).unwrap());
                }
            }
        }
    }

    /// A deleted node record has no location, as libosmium reads it, so its
    /// stored coordinates never put its ID in a region. The record sits in a
    /// second dense group of a node blob whose indexdata bbox (which covers
    /// stored coordinates) lies inside the region, so fused simple would
    /// otherwise copy the blob raw, and a way referencing only it must not
    /// be selected by any strategy, single or multi-region.
    #[test]
    fn extract_never_places_a_deleted_node_record_in_a_region() {
        use crate::block_builder::{HeaderBuilder, OwnedBlock};
        use crate::read::wire_fixtures::{
            Group, block, dense, field_bytes, field_varint, packed, way,
        };
        use crate::write::compression::Compression;
        use crate::writer::PbfWriter;

        // Node 1's second version is deleted: written because its visible
        // version selects the ID.
        let mut visible = dense(&[(1, 1_000_000, 1_000_000), (1, 3_000_000, 3_000_000)], &[]);
        let mut info = Vec::new();
        field_bytes(&mut info, 1, &packed([1, 2]));
        field_bytes(&mut info, 6, &packed([1, 0]));
        field_bytes(&mut visible, 5, &info);
        let mut deleted = dense(&[(2, 2_000_000, 2_000_000)], &[]);
        let mut info = Vec::new();
        field_bytes(&mut info, 1, &packed([2]));
        field_varint(&mut info, 6, 0);
        field_bytes(&mut deleted, 5, &info);
        let nodes = block(
            &["", "k", "v"],
            &[
                Group {
                    dense: Some(visible),
                    ..Group::default()
                },
                Group {
                    dense: Some(deleted),
                    ..Group::default()
                },
            ],
        );
        let ways = block(
            &["", "k", "v"],
            &[Group {
                ways: vec![way(10, &[2], (1, 2)), way(11, &[1], (1, 2))],
                ..Group::default()
            }],
        );

        let scratch = pbfhogg_test_scratch::scratch();
        let region = Region::Bbox(parse_bbox("-1,-1,1,1").unwrap());
        let regions = [
            Region::Bbox(parse_bbox("-1,-1,1,1").unwrap()),
            Region::Bbox(parse_bbox("-0.5,-0.5,0.5,0.5").unwrap()),
        ];
        for indexed in [true, false] {
            let input = scratch.path().join(format!("deleted-{indexed}.pbf"));
            let mut writer =
                PbfWriter::new(std::fs::File::create(&input).unwrap(), Compression::None);
            writer
                .write_header(&HeaderBuilder::new().sorted().build().unwrap())
                .unwrap();
            for bytes in [&nodes, &ways] {
                if indexed {
                    writer
                        .write_primitive_block_owned(OwnedBlock {
                            bytes: bytes.clone(),
                            index: crate::blob_meta::scan_block_ids(bytes).unwrap(),
                            tagdata: None,
                            way_members: None,
                        })
                        .unwrap();
                } else {
                    writer.write_primitive_block_no_indexdata(bytes).unwrap();
                }
            }
            writer.flush().unwrap();

            for strategy in STRATEGIES {
                let case = format!("indexed {indexed} {strategy:?}");
                let single = scratch
                    .path()
                    .join(format!("deleted-single-{indexed}-{strategy:?}.pbf"));
                scoped_extract(&input, &single, &region, strategy, !indexed).unwrap();
                let outputs = [0, 1].map(|slot| {
                    scratch
                        .path()
                        .join(format!("deleted-multi-{indexed}-{strategy:?}-{slot}.pbf"))
                });
                scoped_extract_multi(&input, &outputs, &regions, strategy, !indexed).unwrap();
                for path in std::iter::once(&single).chain(&outputs) {
                    let (mut node_ids, mut way_ids) = (Vec::new(), Vec::new());
                    crate::ElementReader::open_with(path, false, &crate::host::Host::for_tests())
                        .unwrap()
                        .for_each(|element| match element {
                            crate::Element::DenseNode(n) => node_ids.push(n.id()),
                            crate::Element::Node(n) => node_ids.push(n.id()),
                            crate::Element::Way(w) => way_ids.push(w.id()),
                            crate::Element::Relation(_) => {}
                        })
                        .unwrap();
                    assert_eq!(node_ids, [1, 1], "{case} {}", path.display());
                    assert_eq!(way_ids, [11], "{case} {}", path.display());
                }
            }
        }
    }

    /// Simple writes records of a selected node ID only from node blobs its
    /// region's bbox test admits, and that test runs on the blob's stored
    /// box. A box claiming the visible records only (v4) leaves out a deleted
    /// record's position, so a blob whose visible records all miss the region
    /// is not read and its deleted version of a selected ID is not written;
    /// an all-records box (v3) over the same payload admits it. Complete-ways
    /// and smart admit node blobs by ID range and write it either way.
    #[test]
    fn simple_admits_node_blobs_on_their_stored_box() {
        use crate::blob_meta::BlobBbox;
        use crate::block_builder::{HeaderBuilder, OwnedBlock};
        use crate::read::wire_fixtures::{Group, block, dense, field_bytes, packed};
        use crate::write::compression::Compression;
        use crate::writer::PbfWriter;

        // Blob X: node 42 v1, visible, inside. Blob Y: node 42 v2, deleted at
        // its last position inside, then node 43 v1, visible, outside.
        let node_block = |rows: &[(i64, i64, i64)], versions: [u64; 2], visible: [u64; 2]| {
            let n = rows.len();
            let mut d = dense(rows, &[]);
            let mut info = Vec::new();
            field_bytes(&mut info, 1, &packed(versions[..n].iter().copied()));
            field_bytes(&mut info, 6, &packed(visible[..n].iter().copied()));
            field_bytes(&mut d, 5, &info);
            block(
                &[""],
                &[Group {
                    dense: Some(d),
                    ..Group::default()
                }],
            )
        };
        let x = node_block(&[(42, 1_000_000, 1_000_000)], [1, 0], [1, 0]);
        let y = node_block(&[(42, 0, 0), (43, 49_000_000, 49_000_000)], [2, 1], [0, 1]);

        let scratch = pbfhogg_test_scratch::scratch();
        let region = Region::Bbox(parse_bbox("-1,-1,1,1").unwrap());
        for visible_only in [true, false] {
            let input = scratch.path().join(format!("admission-{visible_only}.pbf"));
            let mut writer =
                PbfWriter::new(std::fs::File::create(&input).unwrap(), Compression::None);
            writer
                .write_header(&HeaderBuilder::new().sorted().build().unwrap())
                .unwrap();
            for bytes in [&x, &y] {
                let mut index = crate::blob_meta::scan_block_ids(bytes).unwrap();
                if !visible_only {
                    // The same payload under an all-records claim.
                    index.bbox = index
                        .bbox
                        .map(|b| BlobBbox::new(0, b.max_lat, 0, b.max_lon));
                }
                writer
                    .write_primitive_block_owned(OwnedBlock {
                        bytes: bytes.clone(),
                        index,
                        tagdata: None,
                        way_members: None,
                    })
                    .unwrap();
            }
            writer.flush().unwrap();
            for strategy in STRATEGIES {
                let output = scratch
                    .path()
                    .join(format!("admission-{visible_only}-{strategy:?}.pbf"));
                scoped_extract(&input, &output, &region, strategy, false).unwrap();
                let mut ids = Vec::new();
                crate::ElementReader::open_with(&output, false, &crate::host::Host::for_tests())
                    .unwrap()
                    .for_each(|element| {
                        if let crate::Element::DenseNode(n) = element {
                            ids.push(n.id());
                        }
                    })
                    .unwrap();
                let expected: &[i64] = if visible_only && strategy == ExtractStrategy::Simple {
                    &[42]
                } else {
                    &[42, 42]
                };
                assert_eq!(ids, expected, "visible-only {visible_only} {strategy:?}");
            }
        }
    }

    /// A library caller can build a `Bbox` past `Bbox::try_new`; extract
    /// refuses one outside the WGS84 domain, which is what keeps the
    /// undefined location (`i32::MAX` decimicrodegrees) outside every region.
    #[test]
    fn extract_refuses_a_bbox_outside_the_domain() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("domain.pbf");
        write_scoped_fixture(&input, false, true, true);
        let region = Region::Bbox(Bbox {
            min_lon: 214.0,
            min_lat: 214.0,
            max_lon: 214.748_364_7,
            max_lat: 214.748_364_7,
        });
        // A one-column box (equal edges, as a parsed box whose edges quantize
        // to one decimicrodegree) stays valid.
        let column = Region::Bbox(Bbox {
            min_lon: 0.0,
            min_lat: -1.0,
            max_lon: 0.0,
            max_lat: 1.0,
        });
        for strategy in STRATEGIES {
            let output = scratch.path().join(format!("domain-{strategy:?}.pbf"));
            crate::test_support::assert_err_kind!(
                scoped_extract(&input, &output, &region, strategy, false),
                crate::ErrorKind::InvalidArgument { .. },
            );
            let output = scratch.path().join(format!("column-{strategy:?}.pbf"));
            scoped_extract(&input, &output, &column, strategy, false).unwrap();
        }
    }

    #[test]
    fn parse_valid_bbox() {
        let b = parse_bbox("12.4,55.6,12.7,55.8").unwrap();
        assert!((b.min_lon - 12.4).abs() < 1e-9);
        assert!((b.min_lat - 55.6).abs() < 1e-9);
        assert!((b.max_lon - 12.7).abs() < 1e-9);
        assert!((b.max_lat - 55.8).abs() < 1e-9);
    }

    #[test]
    fn parse_bbox_wrong_count() {
        crate::test_support::assert_err_kind!(
            parse_bbox("12.4,55.6,12.7"),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("got 3"),
        );
        crate::test_support::assert_err_kind!(
            parse_bbox("12.4,55.6,12.7,55.8,1.0"),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("got 5"),
        );
    }

    #[test]
    fn parse_bbox_invalid_number() {
        crate::test_support::assert_err_kind!(
            parse_bbox("abc,55.6,12.7,55.8"),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("invalid min_lon"),
        );
    }

    #[test]
    fn parse_bbox_min_ge_max() {
        crate::test_support::assert_err_kind!(
            parse_bbox("12.7,55.6,12.4,55.8"),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("min_lon (12.7) must be less"),
        );
        crate::test_support::assert_err_kind!(
            parse_bbox("12.4,55.8,12.7,55.6"),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("min_lat (55.8) must be less"),
        );
    }

    /// A bbox outside the geographic domain used to parse cleanly, then
    /// saturate to `i32::MAX` inside the old `BboxInt::from_bbox` (Rust
    /// float-to-int casts saturate rather than wrap) and produce an empty
    /// extract with exit code 0 - a wrong answer reported as a successful
    /// run.
    ///
    /// Latitude and longitude are checked separately because their domains
    /// differ: 100 degrees is a perfectly good longitude and not a latitude
    /// at all.
    #[test]
    fn parse_bbox_rejects_values_outside_the_geographic_domain() {
        for (input, expected) in [
            ("200,0,300,1", "min_lon"),
            ("0,0,181,1", "max_lon"),
            ("0,-91,1,1", "min_lat"),
            ("0,0,1,91", "max_lat"),
            ("0,0,1,inf", "max_lat"),
            ("-181,0,1,1", "min_lon"),
        ] {
            let err = parse_bbox(input)
                .err()
                .unwrap_or_else(|| panic!("{input} must be refused"))
                .to_string();
            assert!(
                err.contains(expected) && err.contains("degrees"),
                "expected the domain guard naming {expected} for {input}. Got: {err}"
            );
        }

        // Passing counterparts: the exact corners of the domain are legal
        // places, so the guard must not be an off-by-one on the boundary.
        assert!(parse_bbox("-180,-90,180,90").is_ok());
        // And 100 degrees east is a real longitude even though 100 degrees
        // north is not a latitude.
        assert!(parse_bbox("99,0,100,1").is_ok());
    }

    #[test]
    fn bbox_contains_inside() {
        let b = Bbox {
            min_lon: 12.0,
            min_lat: 55.0,
            max_lon: 13.0,
            max_lat: 56.0,
        };
        assert!(b.contains(55.5, 12.5));
    }

    #[test]
    fn bbox_contains_outside() {
        let b = Bbox {
            min_lon: 12.0,
            min_lat: 55.0,
            max_lon: 13.0,
            max_lat: 56.0,
        };
        assert!(!b.contains(54.0, 12.5));
        assert!(!b.contains(55.5, 14.0));
    }

    #[test]
    fn bbox_contains_edge() {
        let b = Bbox {
            min_lon: 12.0,
            min_lat: 55.0,
            max_lon: 13.0,
            max_lat: 56.0,
        };
        assert!(b.contains(55.0, 12.0));
        assert!(b.contains(56.0, 13.0));
    }

    // -----------------------------------------------------------------------
    // Region::Polygon tests (the rule itself is pinned in polygon.rs)
    // -----------------------------------------------------------------------

    fn polygon_region(exterior: Vec<(f64, f64)>, holes: Vec<Vec<(f64, f64)>>) -> Region {
        Region::Polygon(Polygon::new(&[vec![PolygonRings { exterior, holes }]]).unwrap())
    }

    fn square(lon0: f64, lat0: f64, size: f64) -> Vec<(f64, f64)> {
        vec![
            (lon0, lat0),
            (lon0 + size, lat0),
            (lon0 + size, lat0 + size),
            (lon0, lat0 + size),
            (lon0, lat0),
        ]
    }

    #[test]
    fn polygon_region_contains() {
        let region = polygon_region(square(10.0, 50.0, 2.0), vec![]);
        assert!(region.contains(51.0, 11.0));
        assert!(!region.contains(53.0, 11.0));
        assert!(!region.contains(51.0, 13.0));
        assert!(!region.contains(0.0, 0.0));
        // The north-east vertex, which an f64 ray cast excluded.
        assert!(region.contains(52.0, 12.0));
    }

    #[test]
    fn polygon_region_hole() {
        let region = polygon_region(square(0.0, 0.0, 10.0), vec![square(3.0, 3.0, 4.0)]);
        assert!(region.contains(1.0, 1.0));
        assert!(!region.contains(5.0, 5.0));
        assert!(!region.contains(15.0, 5.0));
    }

    /// The f64 entry point and the integer one agree on every node, edges
    /// and vertices included, because both land a stored decimicrodegree on
    /// its own column.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    #[test]
    fn polygon_region_f64_and_integer_paths_agree() {
        let region = polygon_region(square(10.0, 50.0, 2.0), vec![square(10.5, 50.5, 0.5)]);
        let exact = common::BboxInt::inside_bbox(region.bbox());
        assert_eq!(
            (exact.min_lon, exact.min_lat, exact.max_lon, exact.max_lat),
            (100_000_000, 500_000_000, 120_000_000, 520_000_000)
        );
        for lat in (499_999_998..=520_000_002)
            .step_by(2_500_000)
            .chain([505_000_000, 510_000_000])
        {
            for lon in (99_999_998..=120_000_002)
                .step_by(2_500_000)
                .chain([105_000_000, 110_000_000])
            {
                assert_eq!(
                    region.contains(from_decimicro(lat), from_decimicro(lon)),
                    region.contains_decimicro(&exact, lat, lon),
                    "({lat},{lon})"
                );
            }
        }
    }

    #[test]
    fn polygon_region_antimeridian_contains() {
        let region = polygon_region(
            vec![
                (179.0, 10.0),
                (-179.0, 10.0),
                (-179.0, 12.0),
                (179.0, 12.0),
                (179.0, 10.0),
            ],
            vec![],
        );
        assert!(region.contains(11.0, 179.5));
        assert!(region.contains(11.0, -179.5));
        assert!(!region.contains(11.0, 0.0));
    }

    // -----------------------------------------------------------------------
    // Grid-pruned vs linear classify parity (real contains_decimicro)
    // -----------------------------------------------------------------------

    /// The grid narrows the candidate regions per point; every candidate is
    /// still re-tested with the exact `contains_decimicro`. This pins that the
    /// grid-pruned classify reproduces the brute-force linear classify exactly,
    /// including per-region push order, over a mix of bbox and polygon regions
    /// (with a hole, an antimeridian full-width polygon, and a pole-adjacent
    /// polygon) using the real containment test - so conservative-cover false
    /// positives are rejected identically.
    /// Build the 24-region mix (bbox band, polygon squares, a holed polygon,
    /// an antimeridian full-width polygon, and a pole-adjacent polygon) used by
    /// [`polygon_mixed_grid_parity`]. Split out to keep that test's body within
    /// the line budget.
    fn mixed_parity_regions() -> Vec<Region> {
        let poly = polygon_region;

        let mut regions: Vec<Region> = Vec::new();
        // 12 bbox regions tiling a longitude band.
        for k in 0..12 {
            let lon0 = -30.0 + f64::from(k) * 6.0;
            regions.push(Region::Bbox(Bbox {
                min_lon: lon0,
                min_lat: 0.0,
                max_lon: lon0 + 5.0,
                max_lat: 20.0,
            }));
        }
        // 8 polygon squares.
        for k in 0..8 {
            let lon0 = -20.0 + f64::from(k) * 5.0;
            regions.push(poly(square(lon0, -10.0, 6.0), vec![]));
        }
        // Polygon with a hole.
        regions.push(poly(square(0.0, 0.0, 10.0), vec![square(3.0, 3.0, 4.0)]));
        // Antimeridian-crossing polygon -> full-width bbox.
        regions.push(poly(
            vec![
                (179.0, 10.0),
                (-179.0, 10.0),
                (-179.0, 12.0),
                (179.0, 12.0),
                (179.0, 10.0),
            ],
            vec![],
        ));
        // Pole-adjacent polygon.
        regions.push(poly(square(0.0, 85.0, 4.0), vec![]));
        // One more bbox in the southern hemisphere to reach 24.
        regions.push(Region::Bbox(Bbox {
            min_lon: 100.0,
            min_lat: -80.0,
            max_lon: 120.0,
            max_lat: -60.0,
        }));
        assert_eq!(regions.len(), 24);
        regions
    }

    // The two `(-.. + (xs(..) % ..) as i64) as i32` narrowings sample a point
    // whose latitude stays in +/-9e8 and longitude in +/-1.8e9 - both inside the
    // i32 decimicrodegree domain - so the u64->i64 and i64->i32 casts are lossless.
    #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
    #[test]
    fn polygon_mixed_grid_parity() {
        use crate::read::region_grid::RegionGrid;

        fn xs(state: &mut u64) -> u64 {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            *state
        }

        let regions = mixed_parity_regions();

        let bbox_ints: Vec<common::BboxInt> = regions
            .iter()
            .map(|r| common::BboxInt::from_bbox(r.bbox()))
            .collect();
        let region_bboxes: Vec<(i32, i32, i32, i32)> = bbox_ints
            .iter()
            .map(|b| (b.min_lat, b.max_lat, b.min_lon, b.max_lon))
            .collect();
        let grid = RegionGrid::build(&region_bboxes).expect("fixture within budget");
        // Membership runs against the exact box; the grid above is built on
        // the conservative one, a superset.
        let bbox_ints: Vec<common::BboxInt> = regions
            .iter()
            .map(|r| common::BboxInt::inside_bbox(r.bbox()))
            .collect();

        let n = regions.len();
        let mut linear = vec![Vec::<i64>::new(); n];
        let mut pruned = vec![Vec::<i64>::new(); n];
        let mut state = 0xDEAD_BEEF_CAFE_F00D_u64;
        for id in 0..2_000_i64 {
            let lat = (-900_000_000_i64 + (xs(&mut state) % 1_800_000_001) as i64) as i32;
            let lon = (-1_800_000_000_i64 + (xs(&mut state) % 3_600_000_001) as i64) as i32;
            for i in 0..n {
                if regions[i].contains_decimicro(&bbox_ints[i], lat, lon) {
                    linear[i].push(id);
                }
            }
            for &j in grid.candidates(lat, lon) {
                let j = j as usize;
                if regions[j].contains_decimicro(&bbox_ints[j], lat, lon) {
                    pruned[j].push(id);
                }
            }
        }
        assert_eq!(linear, pruned);
    }

    // -----------------------------------------------------------------------
    // Region::Bbox pass-through
    // -----------------------------------------------------------------------

    #[test]
    fn region_bbox_contains() {
        let region = Region::Bbox(Bbox {
            min_lon: 12.0,
            min_lat: 55.0,
            max_lon: 13.0,
            max_lat: 56.0,
        });
        assert!(region.contains(55.5, 12.5));
        assert!(!region.contains(54.0, 12.5));
    }

    #[test]
    fn region_bbox_accessor() {
        let region = Region::Bbox(Bbox {
            min_lon: 1.0,
            min_lat: 2.0,
            max_lon: 3.0,
            max_lat: 4.0,
        });
        let b = region.bbox();
        assert!((b.min_lon - 1.0).abs() < 1e-9);
        assert!((b.min_lat - 2.0).abs() < 1e-9);
        assert!((b.max_lon - 3.0).abs() < 1e-9);
        assert!((b.max_lat - 4.0).abs() < 1e-9);
    }

    // -----------------------------------------------------------------------
    // parse_geojson tests
    // -----------------------------------------------------------------------

    fn write_temp_geojson(dir: &TestScratch, name: &str, content: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn parse_geojson_bare_polygon() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "type": "Polygon",
            "coordinates": [
                [[10.0, 50.0], [12.0, 50.0], [12.0, 52.0], [10.0, 52.0], [10.0, 50.0]]
            ]
        }"#;
        let path = write_temp_geojson(&dir, "bare.geojson", json);
        let region = parse_geojson(&path).unwrap();
        // Should contain a point inside
        assert!(region.contains(51.0, 11.0));
        // Should not contain a point outside
        assert!(!region.contains(53.0, 11.0));
        // Check bbox
        let b = region.bbox();
        assert!((b.min_lon - 10.0).abs() < 1e-9);
        assert!((b.max_lat - 52.0).abs() < 1e-9);
    }

    #[test]
    fn parse_ring_rejects_degenerate_rings_and_accepts_open_ones() {
        for ring in [
            serde_json::json!([]),
            serde_json::json!([[12.0, 55.0], [13.0, 56.0]]),
        ] {
            let err = parse_ring(&ring)
                .expect_err("rings with fewer than three positions must be rejected");
            assert!(err.to_string().contains("at least 3"), "wrong error: {err}");
        }

        let polygon = |ring: serde_json::Value| {
            parse_geojson_text(
                &serde_json::json!({"type": "Polygon", "coordinates": [ring]}).to_string(),
            )
        };
        // Implicitly closed: the region gets the closing segment.
        let open_ring = serde_json::json!([[12.0, 55.0], [13.0, 55.0], [13.0, 56.0], [12.0, 56.0]]);
        let region = polygon(open_ring).expect("open rings are closed implicitly");
        assert!(region.contains(55.5, 12.5));
        let open_triangle = serde_json::json!([[12.0, 55.0], [13.0, 55.0], [12.0, 56.0]]);
        polygon(open_triangle).expect("an open triangle has an interior");

        for ring in [
            // Closed but collinear.
            serde_json::json!([[12.0, 55.0], [13.0, 56.0], [14.0, 57.0], [12.0, 55.0]]),
            // Open and collinear.
            serde_json::json!([[12.0, 55.0], [13.0, 56.0], [14.0, 57.0]]),
            // Three positions, two distinct.
            serde_json::json!([[12.0, 55.0], [13.0, 56.0], [12.0, 55.0]]),
        ] {
            let err = polygon(ring)
                .err()
                .expect("zero-area rings must be rejected");
            assert!(
                err.to_string().contains("non-zero area"),
                "wrong error: {err}"
            );
        }
    }

    #[test]
    fn parse_geojson_feature() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "type": "Feature",
            "properties": {},
            "geometry": {
                "type": "Polygon",
                "coordinates": [
                    [[0.0, 0.0], [5.0, 0.0], [5.0, 5.0], [0.0, 5.0], [0.0, 0.0]]
                ]
            }
        }"#;
        let path = write_temp_geojson(&dir, "feature.geojson", json);
        let region = parse_geojson(&path).unwrap();
        assert!(region.contains(2.5, 2.5));
        assert!(!region.contains(6.0, 2.5));
    }

    #[test]
    fn parse_geojson_feature_collection() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "type": "FeatureCollection",
            "features": [{
                "type": "Feature",
                "properties": {},
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [
                        [[1.0, 1.0], [3.0, 1.0], [3.0, 3.0], [1.0, 3.0], [1.0, 1.0]]
                    ]
                }
            }, {
                "type": "Feature",
                "properties": {},
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [
                        [[10.0, 10.0], [12.0, 10.0], [12.0, 12.0], [10.0, 12.0], [10.0, 10.0]]
                    ]
                }
            }]
        }"#;
        let path = write_temp_geojson(&dir, "fc.geojson", json);
        let region = parse_geojson(&path).unwrap();
        assert!(region.contains(2.0, 2.0));
        assert!(region.contains(11.0, 11.0));
        assert!(!region.contains(0.0, 0.0));
    }

    #[test]
    fn parse_geojson_rejects_out_of_domain_ring_coordinate() {
        let dir = crate::path_guard::tests::scratch();
        let path = write_temp_geojson(
            &dir,
            "bad-domain.geojson",
            r#"{"type":"Polygon","coordinates":[[[0,0],[181,0],[0,1],[0,0]]]}"#,
        );
        let err = parse_geojson(&path)
            .err()
            .expect("longitude must be rejected");
        assert!(
            err.to_string()
                .contains("polygon longitude (181) must be within -180 and 180 degrees"),
            "wrong guard: {err}"
        );
    }

    #[test]
    fn parse_geojson_multipolygon() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "type": "MultiPolygon",
            "coordinates": [
                [[[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0], [0.0, 0.0]]],
                [[[5.0, 5.0], [7.0, 5.0], [7.0, 7.0], [5.0, 7.0], [5.0, 5.0]]]
            ]
        }"#;
        let path = write_temp_geojson(&dir, "multi.geojson", json);
        let region = parse_geojson(&path).unwrap();
        // Inside first polygon: lat=1, lon=1
        assert!(region.contains(1.0, 1.0));
        // Inside second polygon: lat=6, lon=6
        assert!(region.contains(6.0, 6.0));
        // Between the two polygons: lat=3, lon=3
        assert!(!region.contains(3.0, 3.0));
        // Check bbox spans both
        let b = region.bbox();
        assert!((b.min_lon - 0.0).abs() < 1e-9);
        assert!((b.min_lat - 0.0).abs() < 1e-9);
        assert!((b.max_lon - 7.0).abs() < 1e-9);
        assert!((b.max_lat - 7.0).abs() < 1e-9);
    }

    #[test]
    fn parse_geojson_antimeridian_polygon() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "type": "Polygon",
            "coordinates": [
                [[179.0, 10.0], [-179.0, 10.0], [-179.0, 12.0], [179.0, 12.0], [179.0, 10.0]]
            ]
        }"#;
        let path = write_temp_geojson(&dir, "antimeridian.geojson", json);
        let region = parse_geojson(&path).unwrap();
        assert!(region.contains(11.0, 179.5));
        assert!(region.contains(11.0, -179.5));
        assert!(!region.contains(11.0, 0.0));
        let b = region.bbox();
        assert!((b.min_lon + 180.0).abs() < 1e-9);
        assert!((b.max_lon - 180.0).abs() < 1e-9);
    }

    #[test]
    fn parse_geojson_invalid_type() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "type": "Point",
            "coordinates": [10.0, 50.0]
        }"#;
        let path = write_temp_geojson(&dir, "point.geojson", json);
        crate::test_support::assert_err_kind!(
            parse_geojson(&path),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("unsupported GeoJSON type: Point"),
        );
    }

    // -----------------------------------------------------------------------
    // Config file parsing tests
    // -----------------------------------------------------------------------

    fn write_temp_json(dir: &TestScratch, name: &str, content: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn config_bbox_extracts() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "extracts": [
                { "output": "a.osm.pbf", "bbox": [8.0, 54.0, 13.0, 58.0] },
                { "output": "b.osm.pbf", "bbox": [0.0, 0.0, 5.0, 5.0] }
            ]
        }"#;
        let path = write_temp_json(&dir, "config.json", json);
        let (directory, slots) = parse_extract_config(&path).unwrap();
        assert!(directory.is_none());
        assert_eq!(slots.len(), 2);
        assert!(slots[0].output.ends_with("a.osm.pbf"));
        assert!(slots[1].output.ends_with("b.osm.pbf"));
        // First extract should contain Copenhagen area
        assert!(slots[0].region.contains(55.6, 12.5));
        assert!(!slots[0].region.contains(1.0, 1.0));
        // Second extract should contain (1,1)
        assert!(slots[1].region.contains(1.0, 1.0));
        assert!(!slots[1].region.contains(55.6, 12.5));
    }

    #[test]
    fn config_with_directory() {
        let dir = crate::path_guard::tests::scratch();
        let outdir = dir.path().join("out");
        std::fs::create_dir(&outdir).unwrap();
        let json = format!(
            r#"{{
                "directory": "{}",
                "extracts": [
                    {{ "output": "generated.osm.pbf", "bbox": [0.0, 0.0, 1.0, 1.0] }}
                ]
            }}"#,
            outdir.display()
        );
        let path = write_temp_json(&dir, "config.json", &json);
        let (directory, slots) = parse_extract_config(&path).unwrap();
        assert!(directory.is_some());
        assert_eq!(slots[0].output, outdir.join("generated.osm.pbf"));
    }

    #[test]
    fn config_inline_polygon() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "extracts": [{
                "output": "poly.osm.pbf",
                "polygon": {
                    "type": "Polygon",
                    "coordinates": [
                        [[10.0, 50.0], [12.0, 50.0], [12.0, 52.0], [10.0, 52.0], [10.0, 50.0]]
                    ]
                }
            }]
        }"#;
        let path = write_temp_json(&dir, "config.json", json);
        let (_, slots) = parse_extract_config(&path).unwrap();
        assert_eq!(slots.len(), 1);
        assert!(slots[0].region.contains(51.0, 11.0));
        assert!(!slots[0].region.contains(53.0, 11.0));
    }

    #[test]
    fn config_polygon_file() {
        let dir = crate::path_guard::tests::scratch();
        let geojson = r#"{
            "type": "Polygon",
            "coordinates": [
                [[10.0, 50.0], [12.0, 50.0], [12.0, 52.0], [10.0, 52.0], [10.0, 50.0]]
            ]
        }"#;
        write_temp_geojson(&dir, "area.geojson", geojson);
        let json = r#"{
            "extracts": [{
                "output": "from_file.osm.pbf",
                "polygon_file": "area.geojson"
            }]
        }"#;
        let path = write_temp_json(&dir, "config.json", json);
        let (_, slots) = parse_extract_config(&path).unwrap();
        assert_eq!(slots.len(), 1);
        assert!(slots[0].region.contains(51.0, 11.0));
    }

    #[test]
    fn config_no_geometry_fails() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "extracts": [{ "output": "bad.osm.pbf" }]
        }"#;
        let path = write_temp_json(&dir, "config.json", json);
        crate::test_support::assert_err_kind!(
            parse_extract_config(&path),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("must have exactly one of"),
        );
    }

    #[test]
    fn config_duplicate_output_fails() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "extracts": [
                { "output": "same.osm.pbf", "bbox": [0.0, 0.0, 1.0, 1.0] },
                { "output": "same.osm.pbf", "bbox": [2.0, 2.0, 3.0, 3.0] }
            ]
        }"#;
        let path = write_temp_json(&dir, "config.json", json);
        crate::test_support::assert_err_kind!(
            parse_extract_config(&path),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("duplicate output path"),
        );
    }

    #[test]
    fn rebased_outputs_stay_below_the_override() {
        let old = Path::new("/work/cfg/out");
        let new = Path::new("/new");
        let ok = |o: &str| rebase_config_output(0, Path::new(o), old, new);
        let is = |o: &str, want: &str| assert_eq!(ok(o).ok(), Some(PathBuf::from(want)), "{o}");
        is("part/a.pbf", "/new/part/a.pbf");
        is("./part/./a.pbf", "/new/part/a.pbf");
        is("/work/cfg/out/part/a.pbf", "/new/part/a.pbf");
        is("/elsewhere/b.pbf", "/new/b.pbf");
        // Escapes and outputs naming no file below the override are refused;
        // a matched suffix holding `..` is not retried as a basename.
        for bad in [
            "../escaped.pbf",
            "part/../../escaped.pbf",
            "part/../a.pbf",
            "/work/cfg/out/../x.pbf",
            "",
            ".",
            "/work/cfg/out",
            "/",
            "/elsewhere/..",
        ] {
            crate::test_support::assert_err_kind!(
                ok(bad),
                crate::ErrorKind::InvalidData { msg, .. } if msg.contains("would leave") || msg.contains("names no file"),
                "{bad:?} must be refused",
            );
        }
    }

    #[test]
    fn an_absolute_output_against_a_relative_root_is_refused() {
        let r = rebase_config_output(
            0,
            Path::new("/work/cfg/out/part/a.pbf"),
            Path::new("cfg/out"),
            Path::new("/new"),
        );
        crate::test_support::assert_err_kind!(
            r,
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("is absolute but"),
        );
        let rel = rebase_config_output(
            0,
            Path::new("a.pbf"),
            Path::new("cfg/out"),
            Path::new("/new"),
        );
        assert_eq!(rel.ok(), Some(PathBuf::from("/new/a.pbf")));
    }

    #[test]
    fn config_empty_extracts_fails() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{ "extracts": [] }"#;
        let path = write_temp_json(&dir, "config.json", json);
        crate::test_support::assert_err_kind!(
            parse_extract_config(&path),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("must not be empty"),
        );
    }

    #[test]
    fn config_missing_output_fails() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "extracts": [{ "bbox": [0.0, 0.0, 1.0, 1.0] }]
        }"#;
        let path = write_temp_json(&dir, "config.json", json);
        crate::test_support::assert_err_kind!(
            parse_extract_config(&path),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("missing 'output'"),
        );
    }

    #[test]
    fn config_multiple_geometry_fails() {
        let dir = crate::path_guard::tests::scratch();
        let json = r#"{
            "extracts": [{
                "output": "bad.osm.pbf",
                "bbox": [0.0, 0.0, 1.0, 1.0],
                "polygon": { "type": "Polygon", "coordinates": [[[0.0,0.0],[1.0,0.0],[1.0,1.0],[0.0,0.0]]] }
            }]
        }"#;
        let path = write_temp_json(&dir, "config.json", json);
        crate::test_support::assert_err_kind!(
            parse_extract_config(&path),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("multiple geometry fields"),
        );
    }
}
