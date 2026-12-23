use dameng_protocol::message::{BindParam, ParameterDirection};
use dameng_types::encoding::{ServerEncoding, encode_to_server};
use sqlx_core::error::BoxDynError;
use sqlx_core::type_info::TypeInfo;

use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo};

pub(crate) use sqlx_core::arguments::Arguments;

/// Bound arguments for a Dameng query (`?` placeholders).
#[derive(Debug, Default, Clone)]
pub struct DmArguments {
    pub(crate) values: Vec<Option<Vec<u8>>>,
    pub(crate) types: Vec<DmTypeInfo>,
}

impl DmArguments {
    pub(crate) fn add<'q, T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<'q, Dameng> + Type<Dameng>,
    {
        let ty = value.produces().unwrap_or_else(T::type_info);
        let mut buf = Vec::new();
        let is_null = value.encode(&mut buf)?;
        self.types.push(ty);
        self.values.push(match is_null {
            IsNull::Yes => None,
            IsNull::No => Some(buf),
        });
        Ok(())
    }

    pub(crate) fn into_bound_sql(
        self,
        sql: &str,
        server_encoding: ServerEncoding,
    ) -> Result<(String, Vec<BindParam>), BoxDynError> {
        let mut output = Vec::with_capacity(sql.len() + self.types.len());
        let mut params = Vec::with_capacity(self.types.len());
        let mut in_single = false;
        let mut in_double = false;
        let mut argument_index = 0;

        for &byte in sql.as_bytes() {
            match byte {
                b'\'' if !in_double => {
                    in_single = !in_single;
                    output.push(byte);
                }
                b'"' if !in_single => {
                    in_double = !in_double;
                    output.push(byte);
                }
                b'?' if !in_single && !in_double => {
                    let ty = &self.types[argument_index];
                    let raw_value = self.values[argument_index].as_deref();
                    if ty.is_geometry()
                        && let Some(encoded) = raw_value
                        && encoded.len() >= 4
                    {
                        let srid = i32::from_le_bytes(encoded[..4].try_into().unwrap());
                        let wkb = encoded[4..].to_vec();
                        output.extend_from_slice(b"SYSGEO.ST_GeomFromWKB(?, ?)");
                        params.push(BindParam {
                            type_name: "VARBINARY".to_string(),
                            type_code: 18,
                            precision: wkb.len().max(1) as i32,
                            scale: 0,
                            direction: ParameterDirection::Input,
                            value: Some(wkb),
                        });
                        params.push(BindParam {
                            type_name: "INT".to_string(),
                            type_code: 7,
                            precision: 4,
                            scale: 0,
                            direction: ParameterDirection::Input,
                            value: Some(srid.to_le_bytes().to_vec()),
                        });
                        argument_index += 1;
                        continue;
                    }
                    output.push(b'?');
                    let encoded_text = matches!(ty.type_code, 3 | 14 | 16 | 23)
                        .then(|| {
                            raw_value
                                .map(|value| {
                                    std::str::from_utf8(value)
                                        .map(|text| encode_to_server(server_encoding, text))
                                })
                                .transpose()
                        })
                        .transpose()?
                        .flatten();
                    let value = encoded_text.as_deref().or(raw_value);
                    let (type_code, precision) = if ty.is_geometry() {
                        (18, 1)
                    } else {
                        bind_type_and_precision(ty.type_code, value)
                    };
                    params.push(BindParam {
                        type_name: ty.name().to_string(),
                        type_code,
                        precision,
                        scale: 0,
                        direction: ParameterDirection::Input,
                        value: value.map(ToOwned::to_owned),
                    });
                    argument_index += 1;
                }
                _ => output.push(byte),
            }
        }

        Ok((
            String::from_utf8(output).expect("SQL must remain valid UTF-8"),
            params,
        ))
    }
}

/// DM's SQL type codes and bind (client) type codes are different.
/// These values match the public Go driver's `DmdbType` mapping.
fn bind_type_and_precision(sql_type: i32, value: Option<&[u8]>) -> (i32, i32) {
    let len = value.map_or(0, |bytes| bytes.len()) as i32;
    match sql_type {
        2 | 1 | 21 => (5, 1),
        6 => (6, 2),
        4 => (7, 4),
        5 => (8, 8),
        7 | 31 => (10, 4),
        8 => (11, 8),
        9 | 20 => (9, 0),
        10 => (14, 3),
        11 => (15, 5),
        12 | 22 | 24 => (16, 8),
        14 | 16 | 3 | 23 => (2, len.max(1)),
        13 | 17 | 18 | 29 => (18, len.max(1)),
        _ => (2, len.max(1)),
    }
}

impl Arguments for DmArguments {
    type Database = Dameng;

    fn reserve(&mut self, additional: usize, size: usize) {
        self.types.reserve(additional);
        self.values.reserve(additional);
        let _ = size;
    }

    fn add<'t, T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<'t, Self::Database> + Type<Self::Database>,
    {
        self.add(value)
    }

    fn len(&self) -> usize {
        self.types.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_int_and_str() {
        let mut args = DmArguments::default();
        DmArguments::add(&mut args, 42_i32).unwrap();
        DmArguments::add(&mut args, "hello").unwrap();
        assert_eq!(Arguments::len(&args), 2);

        let (_, params) = args
            .into_bound_sql("SELECT ?, ?", ServerEncoding::Utf8)
            .unwrap();
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].type_code, 7);
        assert_eq!(
            params[0].value.as_deref(),
            Some(42_i32.to_le_bytes().as_slice())
        );
        assert_eq!(params[1].type_name, "VARCHAR");
        assert_eq!(params[1].value.as_deref(), Some(b"hello".as_slice()));
    }

    #[test]
    fn bind_null_option() {
        let mut args = DmArguments::default();
        DmArguments::add(&mut args, Option::<i32>::None).unwrap();
        let (_, params) = args
            .into_bound_sql("SELECT ?", ServerEncoding::Utf8)
            .unwrap();
        assert_eq!(params.len(), 1);
        assert!(params[0].value.is_none());
    }

    #[test]
    fn bind_bool_and_bytes() {
        let mut args = DmArguments::default();
        DmArguments::add(&mut args, true).unwrap();
        DmArguments::add(&mut args, vec![1_u8, 2, 3]).unwrap();
        let (_, params) = args
            .into_bound_sql("SELECT ?, ?", ServerEncoding::Utf8)
            .unwrap();
        assert_eq!(params[0].value.as_deref(), Some([1_u8].as_slice()));
        assert_eq!(params[1].value.as_deref(), Some([1_u8, 2, 3].as_slice()));
    }

    #[test]
    fn bind_text_uses_negotiated_encoding() {
        let mut args = DmArguments::default();
        DmArguments::add(&mut args, "达梦 Rust").unwrap();
        let (_, params) = args
            .into_bound_sql("SELECT ?", ServerEncoding::Gb18030)
            .unwrap();
        assert_eq!(
            params[0].value.as_deref(),
            Some(encode_to_server(ServerEncoding::Gb18030, "达梦 Rust").as_slice())
        );
    }
}
