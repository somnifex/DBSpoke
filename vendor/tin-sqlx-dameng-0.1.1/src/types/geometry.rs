use std::fmt::{self, Display, Formatter};

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo, DmValueRef};
use sqlx_core::error::BoxDynError;
use sqlx_core::type_info::TypeInfo;

/// A DM `SYSGEO.ST_GEOMETRY` value represented by SRID plus standard WKB.
#[derive(Clone, Debug, PartialEq)]
pub struct DmGeometry {
    srid: i32,
    wkb: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Coordinate {
    x: f64,
    y: f64,
    z: Option<f64>,
    m: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
enum Geometry {
    Point(Option<Coordinate>),
    LineString(Vec<Coordinate>),
    Polygon(Vec<Vec<Coordinate>>),
    MultiPoint(Vec<Option<Coordinate>>),
    MultiLineString(Vec<Vec<Coordinate>>),
    MultiPolygon(Vec<Vec<Vec<Coordinate>>>),
    Collection(Vec<Geometry>),
}

impl DmGeometry {
    /// Construct from standard little- or big-endian WKB. EWKB SRID is honored.
    pub fn from_wkb(wkb: impl Into<Vec<u8>>) -> Result<Self, GeometryError> {
        let wkb = wkb.into();
        let (geometry, srid) = parse_wkb(&wkb)?;
        Ok(Self {
            srid,
            wkb: write_wkb(&geometry),
        })
    }

    /// Construct from WKB and an explicit SRID.
    pub fn from_wkb_with_srid(wkb: impl Into<Vec<u8>>, srid: i32) -> Result<Self, GeometryError> {
        let wkb = wkb.into();
        let (geometry, _) = parse_wkb(&wkb)?;
        Ok(Self {
            srid,
            wkb: write_wkb(&geometry),
        })
    }

    /// Parse common OGC WKT geometry types.
    pub fn from_wkt(wkt: &str) -> Result<Self, GeometryError> {
        let (geometry, srid) = WktParser::parse(wkt)?;
        Ok(Self {
            srid,
            wkb: write_wkb(&geometry),
        })
    }

    pub fn with_srid(mut self, srid: i32) -> Self {
        self.srid = srid;
        self
    }

    pub fn srid(&self) -> i32 {
        self.srid
    }

    pub fn as_wkb(&self) -> &[u8] {
        &self.wkb
    }

    pub fn to_wkb(self) -> Vec<u8> {
        self.wkb
    }

    pub fn to_wkt(&self) -> Result<String, GeometryError> {
        let (geometry, _) = parse_wkb(&self.wkb)?;
        Ok(format_wkt(&geometry))
    }

    pub(crate) fn decode_dm(raw: &[u8], type_name: &str) -> Result<Self, GeometryError> {
        if type_name.eq_ignore_ascii_case("ST_GEOMETRY")
            || type_name.eq_ignore_ascii_case("SYSGEO.ST_GEOMETRY")
        {
            extract_dm_geometry(raw)
        } else {
            Self::from_wkb(raw.to_vec())
        }
    }
}

impl Display for DmGeometry {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.to_wkt() {
            Ok(wkt) => write!(f, "SRID={};{wkt}", self.srid),
            Err(_) => write!(f, "SRID={};WKB({} bytes)", self.srid, self.wkb.len()),
        }
    }
}

impl Type<Dameng> for DmGeometry {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::geometry()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        ty.is_geometry()
    }
}

impl Encode<'_, Dameng> for DmGeometry {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&self.srid.to_le_bytes());
        buf.extend_from_slice(&self.wkb);
        Ok(IsNull::No)
    }
}

impl Decode<'_, Dameng> for DmGeometry {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let raw = value.as_bytes()?;
        Self::decode_dm(raw, value.type_info.name()).map_err(Into::into)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeometryError(String);

impl GeometryError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl Display for GeometryError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GeometryError {}

fn extract_dm_geometry(raw: &[u8]) -> Result<DmGeometry, GeometryError> {
    if parse_wkb(raw).is_ok() {
        return DmGeometry::from_wkb(raw.to_vec());
    }

    let mut candidates = Vec::new();
    for offset in 0..raw.len().saturating_sub(4) {
        let len = u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap()) as usize;
        if len < 5 || offset + 4 + len > raw.len() {
            continue;
        }
        let wkb = &raw[offset + 4..offset + 4 + len];
        if parse_wkb(wkb).is_ok() {
            candidates.push((offset, wkb.to_vec()));
        }
    }
    let (offset, wkb) = candidates
        .into_iter()
        .max_by_key(|(_, wkb)| wkb.len())
        .ok_or_else(|| GeometryError::new("DM ST_GEOMETRY payload does not contain WKB"))?;

    let srid = (offset.saturating_sub(6)..offset.saturating_sub(1))
        .find_map(|start| {
            let bytes = raw.get(start..start + 4)?;
            let value = i32::from_le_bytes(bytes.try_into().ok()?);
            (0..=1_000_000).contains(&value).then_some(value)
        })
        .unwrap_or(0);
    DmGeometry::from_wkb_with_srid(wkb, srid)
}

struct WkbReader<'a> {
    data: &'a [u8],
    position: usize,
    little_endian: bool,
    srid: i32,
}

impl<'a> WkbReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            position: 0,
            little_endian: true,
            srid: 0,
        }
    }

    fn u8(&mut self) -> Result<u8, GeometryError> {
        let value = *self
            .data
            .get(self.position)
            .ok_or_else(|| GeometryError::new("truncated WKB"))?;
        self.position += 1;
        Ok(value)
    }

    fn u32(&mut self) -> Result<u32, GeometryError> {
        let bytes: [u8; 4] = self
            .data
            .get(self.position..self.position + 4)
            .ok_or_else(|| GeometryError::new("truncated WKB"))?
            .try_into()
            .unwrap();
        self.position += 4;
        Ok(if self.little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    fn i32(&mut self) -> Result<i32, GeometryError> {
        Ok(self.u32()? as i32)
    }

    fn f64(&mut self) -> Result<f64, GeometryError> {
        let bytes: [u8; 8] = self
            .data
            .get(self.position..self.position + 8)
            .ok_or_else(|| GeometryError::new("truncated WKB"))?
            .try_into()
            .unwrap();
        self.position += 8;
        Ok(if self.little_endian {
            f64::from_le_bytes(bytes)
        } else {
            f64::from_be_bytes(bytes)
        })
    }

    fn geometry(&mut self) -> Result<Geometry, GeometryError> {
        let byte_order = self.u8()?;
        self.little_endian = match byte_order {
            0 => false,
            1 => true,
            _ => return Err(GeometryError::new("invalid WKB byte order")),
        };
        let raw_type = self.u32()?;
        let has_z = raw_type & 0x8000_0000 != 0;
        let has_m = raw_type & 0x4000_0000 != 0;
        if raw_type & 0x2000_0000 != 0 {
            self.srid = self.i32()?;
        }
        let geometry_type = raw_type & 0x0FFF_FFFF;
        let dimensions = 2 + usize::from(has_z) + usize::from(has_m);
        match geometry_type {
            1 => Ok(Geometry::Point(Some(self.coordinate(dimensions)?))),
            2 => Ok(Geometry::LineString(self.coordinates(dimensions)?)),
            3 => Ok(Geometry::Polygon(self.rings(dimensions)?)),
            4 => {
                let count = self.checked_count()?;
                let mut points = Vec::with_capacity(count);
                for _ in 0..count {
                    match self.geometry()? {
                        Geometry::Point(point) => points.push(point),
                        _ => return Err(GeometryError::new("invalid MULTIPOINT child")),
                    }
                }
                Ok(Geometry::MultiPoint(points))
            }
            5 => {
                let count = self.checked_count()?;
                let mut lines = Vec::with_capacity(count);
                for _ in 0..count {
                    match self.geometry()? {
                        Geometry::LineString(line) => lines.push(line),
                        _ => return Err(GeometryError::new("invalid MULTILINESTRING child")),
                    }
                }
                Ok(Geometry::MultiLineString(lines))
            }
            6 => {
                let count = self.checked_count()?;
                let mut polygons = Vec::with_capacity(count);
                for _ in 0..count {
                    match self.geometry()? {
                        Geometry::Polygon(polygon) => polygons.push(polygon),
                        _ => return Err(GeometryError::new("invalid MULTIPOLYGON child")),
                    }
                }
                Ok(Geometry::MultiPolygon(polygons))
            }
            7 => {
                let count = self.checked_count()?;
                let mut geometries = Vec::with_capacity(count);
                for _ in 0..count {
                    geometries.push(self.geometry()?);
                }
                Ok(Geometry::Collection(geometries))
            }
            other => Err(GeometryError::new(format!(
                "unsupported WKB geometry type {other}"
            ))),
        }
    }

    fn checked_count(&mut self) -> Result<usize, GeometryError> {
        let count = self.u32()? as usize;
        if count > 1_000_000 {
            return Err(GeometryError::new("unreasonable WKB item count"));
        }
        Ok(count)
    }

    fn coordinate(&mut self, dimensions: usize) -> Result<Coordinate, GeometryError> {
        let x = self.f64()?;
        let y = self.f64()?;
        let z = if dimensions >= 3 {
            Some(self.f64()?)
        } else {
            None
        };
        let m = if dimensions == 4 {
            Some(self.f64()?)
        } else {
            None
        };
        Ok(Coordinate { x, y, z, m })
    }

    fn coordinates(&mut self, dimensions: usize) -> Result<Vec<Coordinate>, GeometryError> {
        let count = self.checked_count()?;
        let mut coordinates = Vec::with_capacity(count);
        for _ in 0..count {
            coordinates.push(self.coordinate(dimensions)?);
        }
        Ok(coordinates)
    }

    fn rings(&mut self, dimensions: usize) -> Result<Vec<Vec<Coordinate>>, GeometryError> {
        let count = self.checked_count()?;
        let mut rings = Vec::with_capacity(count);
        for _ in 0..count {
            rings.push(self.coordinates(dimensions)?);
        }
        Ok(rings)
    }
}

fn parse_wkb(wkb: &[u8]) -> Result<(Geometry, i32), GeometryError> {
    let mut reader = WkbReader::new(wkb);
    let geometry = reader.geometry()?;
    Ok((geometry, reader.srid))
}

fn write_wkb(geometry: &Geometry) -> Vec<u8> {
    let mut output = Vec::new();
    write_geometry(geometry, &mut output);
    output
}

fn write_geometry(geometry: &Geometry, output: &mut Vec<u8>) {
    output.push(1);
    match geometry {
        Geometry::Point(point) => {
            output.extend_from_slice(&1_u32.to_le_bytes());
            let point = point.unwrap_or(Coordinate {
                x: f64::NAN,
                y: f64::NAN,
                z: None,
                m: None,
            });
            write_coordinate(point, output);
        }
        Geometry::LineString(line) => {
            output.extend_from_slice(&2_u32.to_le_bytes());
            write_coordinates(line, output);
        }
        Geometry::Polygon(polygon) => {
            output.extend_from_slice(&3_u32.to_le_bytes());
            output.extend_from_slice(&(polygon.len() as u32).to_le_bytes());
            for ring in polygon {
                write_coordinates(ring, output);
            }
        }
        Geometry::MultiPoint(points) => {
            output.extend_from_slice(&4_u32.to_le_bytes());
            output.extend_from_slice(&(points.len() as u32).to_le_bytes());
            for point in points {
                write_geometry(&Geometry::Point(*point), output);
            }
        }
        Geometry::MultiLineString(lines) => {
            output.extend_from_slice(&5_u32.to_le_bytes());
            output.extend_from_slice(&(lines.len() as u32).to_le_bytes());
            for line in lines {
                write_geometry(&Geometry::LineString(line.clone()), output);
            }
        }
        Geometry::MultiPolygon(polygons) => {
            output.extend_from_slice(&6_u32.to_le_bytes());
            output.extend_from_slice(&(polygons.len() as u32).to_le_bytes());
            for polygon in polygons {
                write_geometry(&Geometry::Polygon(polygon.clone()), output);
            }
        }
        Geometry::Collection(geometries) => {
            output.extend_from_slice(&7_u32.to_le_bytes());
            output.extend_from_slice(&(geometries.len() as u32).to_le_bytes());
            for geometry in geometries {
                write_geometry(geometry, output);
            }
        }
    }
}

fn write_coordinates(coordinates: &[Coordinate], output: &mut Vec<u8>) {
    output.extend_from_slice(&(coordinates.len() as u32).to_le_bytes());
    for coordinate in coordinates {
        write_coordinate(*coordinate, output);
    }
}

fn write_coordinate(coordinate: Coordinate, output: &mut Vec<u8>) {
    output.extend_from_slice(&coordinate.x.to_le_bytes());
    output.extend_from_slice(&coordinate.y.to_le_bytes());
}

fn format_wkt(geometry: &Geometry) -> String {
    match geometry {
        Geometry::Point(point) => point
            .map(|point| format!("POINT({})", format_coordinate(point)))
            .unwrap_or_else(|| "POINT EMPTY".to_string()),
        Geometry::LineString(line) => format!("LINESTRING({})", format_coordinates(line)),
        Geometry::Polygon(polygon) => format!("POLYGON({})", format_polygon(polygon)),
        Geometry::MultiPoint(points) => {
            let values = points
                .iter()
                .map(|point| {
                    point
                        .map(|point| format!("({})", format_coordinate(point)))
                        .unwrap_or_else(|| "EMPTY".to_string())
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("MULTIPOINT({values})")
        }
        Geometry::MultiLineString(lines) => {
            let values = lines
                .iter()
                .map(|line| format!("({})", format_coordinates(line)))
                .collect::<Vec<_>>()
                .join(",");
            format!("MULTILINESTRING({values})")
        }
        Geometry::MultiPolygon(polygons) => {
            let values = polygons
                .iter()
                .map(|polygon| format!("({})", format_polygon(polygon)))
                .collect::<Vec<_>>()
                .join(",");
            format!("MULTIPOLYGON({values})")
        }
        Geometry::Collection(geometries) => {
            let values = geometries
                .iter()
                .map(format_wkt)
                .collect::<Vec<_>>()
                .join(",");
            format!("GEOMETRYCOLLECTION({values})")
        }
    }
}

fn format_polygon(polygon: &[Vec<Coordinate>]) -> String {
    polygon
        .iter()
        .map(|ring| format!("({})", format_coordinates(ring)))
        .collect::<Vec<_>>()
        .join(",")
}

fn format_coordinates(coordinates: &[Coordinate]) -> String {
    coordinates
        .iter()
        .map(|coordinate| format_coordinate(*coordinate))
        .collect::<Vec<_>>()
        .join(",")
}

fn format_coordinate(coordinate: Coordinate) -> String {
    let mut values = vec![coordinate.x, coordinate.y];
    values.extend(coordinate.z);
    values.extend(coordinate.m);
    values
        .into_iter()
        .map(format_number)
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_number(value: f64) -> String {
    let mut text = format!("{value:.15}");
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text == "-0" { "0".to_string() } else { text }
}

struct WktParser<'a> {
    input: &'a [u8],
    position: usize,
}

impl<'a> WktParser<'a> {
    fn parse(input: &'a str) -> Result<(Geometry, i32), GeometryError> {
        let mut parser = Self {
            input: input.trim().as_bytes(),
            position: 0,
        };
        let mut srid = 0;
        if parser.consume_word("SRID") {
            parser.expect(b'=')?;
            srid = parser.parse_number()? as i32;
            parser.expect(b';')?;
        }
        let geometry = parser.parse_geometry()?;
        parser.skip_whitespace();
        if parser.position != parser.input.len() {
            return Err(GeometryError::new("trailing WKT input"));
        }
        Ok((geometry, srid))
    }

    fn parse_geometry(&mut self) -> Result<Geometry, GeometryError> {
        let kind = self.parse_word()?;
        self.skip_whitespace();
        if self.consume_word("EMPTY") {
            return match kind.as_str() {
                "POINT" => Ok(Geometry::Point(None)),
                "LINESTRING" => Ok(Geometry::LineString(vec![])),
                "POLYGON" => Ok(Geometry::Polygon(vec![])),
                "MULTIPOINT" => Ok(Geometry::MultiPoint(vec![])),
                "MULTILINESTRING" => Ok(Geometry::MultiLineString(vec![])),
                "MULTIPOLYGON" => Ok(Geometry::MultiPolygon(vec![])),
                "GEOMETRYCOLLECTION" => Ok(Geometry::Collection(vec![])),
                _ => Err(GeometryError::new(format!("unsupported WKT type {kind}"))),
            };
        }
        match kind.as_str() {
            "POINT" => {
                self.expect(b'(')?;
                let point = self.parse_coordinate()?;
                self.expect(b')')?;
                Ok(Geometry::Point(Some(point)))
            }
            "LINESTRING" => {
                self.expect(b'(')?;
                let line = self.parse_coordinate_list()?;
                self.expect(b')')?;
                Ok(Geometry::LineString(line))
            }
            "POLYGON" => Ok(Geometry::Polygon(self.parse_ring_list()?)),
            "MULTIPOINT" => Ok(Geometry::MultiPoint(self.parse_multi_points()?)),
            "MULTILINESTRING" => Ok(Geometry::MultiLineString(self.parse_multi_lines()?)),
            "MULTIPOLYGON" => Ok(Geometry::MultiPolygon(self.parse_multi_polygons()?)),
            "GEOMETRYCOLLECTION" => Ok(Geometry::Collection(self.parse_collection()?)),
            _ => Err(GeometryError::new(format!("unsupported WKT type {kind}"))),
        }
    }

    fn parse_multi_points(&mut self) -> Result<Vec<Option<Coordinate>>, GeometryError> {
        self.expect(b'(')?;
        let mut points = Vec::new();
        loop {
            if self.consume_word("EMPTY") {
                points.push(None);
            } else if self.consume(b'(') {
                points.push(Some(self.parse_coordinate()?));
                self.expect(b')')?;
            } else {
                points.push(Some(self.parse_coordinate()?));
            }
            if self.consume(b',') {
                continue;
            }
            self.expect(b')')?;
            break;
        }
        Ok(points)
    }

    fn parse_multi_lines(&mut self) -> Result<Vec<Vec<Coordinate>>, GeometryError> {
        self.expect(b'(')?;
        let mut lines = Vec::new();
        loop {
            self.expect(b'(')?;
            lines.push(self.parse_coordinate_list()?);
            self.expect(b')')?;
            if self.consume(b',') {
                continue;
            }
            self.expect(b')')?;
            break;
        }
        Ok(lines)
    }

    fn parse_multi_polygons(&mut self) -> Result<Vec<Vec<Vec<Coordinate>>>, GeometryError> {
        self.expect(b'(')?;
        let mut polygons = Vec::new();
        loop {
            polygons.push(self.parse_ring_list()?);
            if self.consume(b',') {
                continue;
            }
            self.expect(b')')?;
            break;
        }
        Ok(polygons)
    }

    fn parse_collection(&mut self) -> Result<Vec<Geometry>, GeometryError> {
        self.expect(b'(')?;
        let mut geometries = Vec::new();
        loop {
            geometries.push(self.parse_geometry()?);
            if self.consume(b',') {
                continue;
            }
            self.expect(b')')?;
            break;
        }
        Ok(geometries)
    }

    fn parse_ring_list(&mut self) -> Result<Vec<Vec<Coordinate>>, GeometryError> {
        self.expect(b'(')?;
        let mut rings = Vec::new();
        loop {
            self.expect(b'(')?;
            rings.push(self.parse_coordinate_list()?);
            self.expect(b')')?;
            if self.consume(b',') {
                continue;
            }
            self.expect(b')')?;
            break;
        }
        Ok(rings)
    }

    fn parse_coordinate_list(&mut self) -> Result<Vec<Coordinate>, GeometryError> {
        let mut coordinates = Vec::new();
        loop {
            coordinates.push(self.parse_coordinate()?);
            if self.consume(b',') {
                continue;
            }
            break;
        }
        Ok(coordinates)
    }

    fn parse_coordinate(&mut self) -> Result<Coordinate, GeometryError> {
        let x = self.parse_number()?;
        let y = self.parse_number()?;
        self.skip_whitespace();
        let mut extra = Vec::new();
        while !self.is_end() && self.peek() != b',' && self.peek() != b')' {
            extra.push(self.parse_number()?);
            self.skip_whitespace();
        }
        Ok(Coordinate {
            x,
            y,
            z: extra.first().copied(),
            m: extra.get(1).copied(),
        })
    }

    fn parse_word(&mut self) -> Result<String, GeometryError> {
        self.skip_whitespace();
        let start = self.position;
        while !self.is_end() && self.peek().is_ascii_alphabetic() {
            self.position += 1;
        }
        if start == self.position {
            return Err(GeometryError::new("expected WKT type"));
        }
        Ok(String::from_utf8_lossy(&self.input[start..self.position]).to_ascii_uppercase())
    }

    fn parse_number(&mut self) -> Result<f64, GeometryError> {
        self.skip_whitespace();
        let start = self.position;
        if self.peek() == b'-' || self.peek() == b'+' {
            self.position += 1;
        }
        while !self.is_end() && self.peek().is_ascii_digit() {
            self.position += 1;
        }
        if !self.is_end() && self.peek() == b'.' {
            self.position += 1;
            while !self.is_end() && self.peek().is_ascii_digit() {
                self.position += 1;
            }
        }
        if !self.is_end() && (self.peek() == b'e' || self.peek() == b'E') {
            self.position += 1;
            if !self.is_end() && (self.peek() == b'-' || self.peek() == b'+') {
                self.position += 1;
            }
            while !self.is_end() && self.peek().is_ascii_digit() {
                self.position += 1;
            }
        }
        let text = std::str::from_utf8(&self.input[start..self.position])
            .map_err(|_| GeometryError::new("invalid WKT number"))?;
        text.parse::<f64>()
            .map_err(|_| GeometryError::new("invalid WKT number"))
    }

    fn expect(&mut self, expected: u8) -> Result<(), GeometryError> {
        self.skip_whitespace();
        if !self.is_end() && self.peek() == expected {
            self.position += 1;
            Ok(())
        } else {
            Err(GeometryError::new(format!(
                "expected '{}' in WKT",
                expected as char
            )))
        }
    }

    fn consume(&mut self, expected: u8) -> bool {
        self.skip_whitespace();
        if !self.is_end() && self.peek() == expected {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn consume_word(&mut self, expected: &str) -> bool {
        self.skip_whitespace();
        if self
            .input
            .get(self.position..self.position + expected.len())
            .map(|value| value.eq_ignore_ascii_case(expected.as_bytes()))
            .unwrap_or(false)
        {
            self.position += expected.len();
            true
        } else {
            false
        }
    }

    fn skip_whitespace(&mut self) {
        while !self.is_end() && self.peek().is_ascii_whitespace() {
            self.position += 1;
        }
    }

    fn peek(&self) -> u8 {
        self.input[self.position]
    }

    fn is_end(&self) -> bool {
        self.position >= self.input.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_wkb_wkt_roundtrip() {
        let geometry = DmGeometry::from_wkt("POINT(120 30)")
            .unwrap()
            .with_srid(4326);
        assert_eq!(geometry.srid(), 4326);
        assert_eq!(geometry.to_wkt().unwrap(), "POINT(120 30)");
        assert_eq!(DmGeometry::from_wkb(geometry.as_wkb()).unwrap().srid(), 0);
    }

    #[test]
    fn polygon_with_hole_roundtrip() {
        let geometry =
            DmGeometry::from_wkt("POLYGON((0 0,10 0,10 10,0 10,0 0),(2 2,4 2,4 4,2 4,2 2))")
                .unwrap();
        assert_eq!(
            geometry.to_wkt().unwrap(),
            "POLYGON((0 0,10 0,10 10,0 10,0 0),(2 2,4 2,4 4,2 4,2 2))"
        );
    }

    #[test]
    fn ewkt_srid_is_preserved() {
        let geometry = DmGeometry::from_wkt("SRID=4326;POINT(120 30)").unwrap();
        assert_eq!(geometry.srid(), 4326);
        assert_eq!(geometry.to_wkt().unwrap(), "POINT(120 30)");
    }

    #[test]
    fn ewkb_srid_is_normalized_to_wkb() {
        let ewkb = hex_bytes("0101000020e61000000000000000005e400000000000003e40");
        let geometry = DmGeometry::from_wkb(ewkb).unwrap();
        assert_eq!(geometry.srid(), 4326);
        assert_eq!(geometry.to_wkt().unwrap(), "POINT(120 30)");
        assert_eq!(
            geometry.as_wkb(),
            hex_bytes("01010000000000000000005e400000000000003e40")
        );
    }

    #[test]
    fn extract_dm_object_payload() {
        let raw = hex_bytes(
            "ffe4a7041700000077000003000700040000000c00000000000700040000000030\
             00000000010400e610000000011500000001010000000000000000005e40000000\
             0000003e400001040000000000",
        );
        let geometry = DmGeometry::decode_dm(&raw, "ST_GEOMETRY").unwrap();
        assert_eq!(geometry.srid(), 4326);
        assert_eq!(geometry.to_wkt().unwrap(), "POINT(120 30)");
    }

    fn hex_bytes(value: &str) -> Vec<u8> {
        let compact: String = value.chars().filter(|ch| !ch.is_whitespace()).collect();
        (0..compact.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&compact[index..index + 2], 16).unwrap())
            .collect()
    }
}
