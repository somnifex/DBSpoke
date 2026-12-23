use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo, DmValueRef};
use sqlx_core::error::BoxDynError;

fn int_compatible(ty: &DmTypeInfo) -> bool {
    matches!(ty.type_code, 2 | 4 | 5 | 6)
}

fn decode_i64(value: DmValueRef<'_>) -> Result<i64, BoxDynError> {
    let buf = value.as_bytes()?;
    match buf.len() {
        1 => Ok(buf[0] as i8 as i64),
        2 => Ok(i16::from_le_bytes([buf[0], buf[1]]) as i64),
        4 => Ok(i32::from_le_bytes(buf[..4].try_into()?) as i64),
        8 => Ok(i64::from_le_bytes(buf[..8].try_into()?)),
        n => Err(format!("invalid integer length {n}").into()),
    }
}

macro_rules! int_type {
    ($ty:ty, $info:expr) => {
        impl Type<Dameng> for $ty {
            fn type_info() -> DmTypeInfo {
                $info
            }

            fn compatible(ty: &DmTypeInfo) -> bool {
                int_compatible(ty)
            }
        }

        impl Encode<'_, Dameng> for $ty {
            fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
                buf.extend_from_slice(&self.to_le_bytes());
                Ok(IsNull::No)
            }
        }

        impl Decode<'_, Dameng> for $ty {
            fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
                Ok(decode_i64(value)?.try_into()?)
            }
        }
    };
}

int_type!(i8, DmTypeInfo::tinyint());
int_type!(i16, DmTypeInfo::smallint());
int_type!(i32, DmTypeInfo::int());
int_type!(i64, DmTypeInfo::bigint());
