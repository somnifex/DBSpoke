use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo, DmValueRef};
use sqlx_core::error::BoxDynError;

fn str_compatible(ty: &DmTypeInfo) -> bool {
    matches!(ty.type_code, 3 | 14 | 16 | 23)
}

impl Type<Dameng> for str {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::varchar()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        str_compatible(ty)
    }
}

impl Type<Dameng> for String {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::varchar()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        str_compatible(ty)
    }
}

impl Encode<'_, Dameng> for &'_ str {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(self.as_bytes());
        Ok(IsNull::No)
    }
}

impl Encode<'_, Dameng> for String {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        <&str as Encode<Dameng>>::encode_by_ref(&self.as_str(), buf)
    }
}

impl Decode<'_, Dameng> for String {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let bytes = value.as_bytes()?;
        if value.type_info.type_code == 14 && bytes.len() >= 13 && bytes[0] == 1 {
            let length = u32::from_le_bytes(bytes[9..13].try_into()?) as usize;
            if length <= bytes.len() - 13 {
                return Ok(String::from_utf8(bytes[13..13 + length].to_vec())?);
            }
        }
        Ok(value.as_str()?.to_owned())
    }
}
