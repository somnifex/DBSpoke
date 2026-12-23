use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo, DmValueRef};
use sqlx_core::error::BoxDynError;

fn bytes_compatible(ty: &DmTypeInfo) -> bool {
    matches!(ty.type_code, 13 | 17 | 18 | 29)
}

impl Type<Dameng> for [u8] {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::varbinary()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        bytes_compatible(ty)
    }
}

impl Type<Dameng> for Vec<u8> {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::varbinary()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        bytes_compatible(ty)
    }
}

impl Encode<'_, Dameng> for &'_ [u8] {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(self);
        Ok(IsNull::No)
    }
}

impl Encode<'_, Dameng> for Vec<u8> {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        <&[u8] as Encode<Dameng>>::encode_by_ref(&self.as_slice(), buf)
    }
}

impl Decode<'_, Dameng> for Vec<u8> {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let bytes = value.as_bytes()?;
        if value.type_info.type_code == 13 && bytes.len() >= 13 && bytes[0] == 1 {
            let length = u32::from_le_bytes(bytes[9..13].try_into()?) as usize;
            if length <= bytes.len() - 13 {
                return Ok(bytes[13..13 + length].to_vec());
            }
        }
        if value.type_info.type_code == 13 && bytes.len() >= 13 && bytes[0] == 2 {
            return Err("out-of-row BLOB requires LOB streaming support".into());
        }
        Ok(bytes.to_vec())
    }
}
