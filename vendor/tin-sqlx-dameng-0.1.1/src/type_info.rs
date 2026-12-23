use std::fmt::{self, Display, Formatter};

use dameng_types::DmValueType;

pub(crate) use sqlx_core::type_info::TypeInfo;

/// Type information for a Dameng SQL type.
#[derive(Debug, Clone)]
pub struct DmTypeInfo {
    pub(crate) type_code: i32,
    pub(crate) name: String,
}

impl DmTypeInfo {
    pub fn new(type_code: i32, name: impl Into<String>) -> Self {
        Self {
            type_code,
            name: name.into(),
        }
    }

    pub fn from_type_code(code: i32) -> Self {
        let name = DmValueType::from_type_code(code)
            .map(|t| t.type_name().to_string())
            .unwrap_or_else(|| format!("TYPE_{code}"));
        Self::new(code, name)
    }

    pub fn from_dm_type(ty: DmValueType) -> Self {
        Self::new(ty.type_code(), ty.type_name())
    }

    fn named(code: i32, name: &'static str) -> Self {
        Self {
            type_code: code,
            name: name.to_string(),
        }
    }

    pub fn bit() -> Self {
        Self::named(1, "BIT")
    }

    pub fn tinyint() -> Self {
        Self::named(2, "TINYINT")
    }
    pub fn smallint() -> Self {
        Self::named(6, "SMALLINT")
    }
    pub fn int() -> Self {
        Self::named(4, "INT")
    }
    pub fn bigint() -> Self {
        Self::named(5, "BIGINT")
    }
    pub fn float() -> Self {
        Self::named(7, "FLOAT")
    }
    pub fn double() -> Self {
        Self::named(8, "DOUBLE")
    }
    pub fn varchar() -> Self {
        Self::named(3, "VARCHAR")
    }
    pub fn varbinary() -> Self {
        Self::named(18, "VARBINARY")
    }
    pub fn decimal() -> Self {
        Self::named(9, "DECIMAL")
    }
    pub fn date() -> Self {
        Self::named(10, "DATE")
    }
    pub fn time() -> Self {
        Self::named(11, "TIME")
    }
    pub fn timestamp() -> Self {
        Self::named(12, "TIMESTAMP")
    }
    pub fn geometry() -> Self {
        Self::named(-1000, "ST_GEOMETRY")
    }
    pub fn null() -> Self {
        Self::named(0, "NULL")
    }

    pub fn is_geometry(&self) -> bool {
        self.type_code == -1000
            || self.name.eq_ignore_ascii_case("ST_GEOMETRY")
            || self.name.eq_ignore_ascii_case("SYSGEO.ST_GEOMETRY")
    }
}

impl Display for DmTypeInfo {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad(self.name())
    }
}

impl TypeInfo for DmTypeInfo {
    fn is_null(&self) -> bool {
        self.type_code == 0 || self.name.eq_ignore_ascii_case("NULL")
    }

    fn name(&self) -> &str {
        if self.name.is_empty() {
            "BIT"
        } else {
            &self.name
        }
    }
}

impl PartialEq for DmTypeInfo {
    fn eq(&self, other: &Self) -> bool {
        // Compatibility by type family rather than exact name.
        compatible_codes(self.type_code, other.type_code)
    }
}

fn compatible_codes(a: i32, b: i32) -> bool {
    if a == b {
        return true;
    }
    matches!(
        (a, b),
        (2 | 4 | 5 | 6, 2 | 4 | 5 | 6)
            | (7 | 8 | 31, 7 | 8 | 31)
            | (3 | 16 | 23, 3 | 16 | 23)
            | (9 | 20, 9 | 20)
            | (1 | 21, 1 | 21)
            | (12 | 22 | 24, 12 | 22 | 24)
            | (17 | 18 | 29, 17 | 18 | 29)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_family_compatible() {
        assert_eq!(DmTypeInfo::int(), DmTypeInfo::bigint());
        assert_eq!(DmTypeInfo::tinyint(), DmTypeInfo::smallint());
        assert_ne!(DmTypeInfo::int(), DmTypeInfo::varchar());
    }

    #[test]
    fn from_type_code_names() {
        assert_eq!(DmTypeInfo::from_type_code(4).name(), "INT");
        assert!(DmTypeInfo::null().is_null());
    }
}
