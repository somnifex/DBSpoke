use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo, DmValueRef};
use sqlx_core::error::BoxDynError;

impl Type<Dameng> for f32 {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::float()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        matches!(ty.type_code, 7 | 8 | 31)
    }
}

impl Encode<'_, Dameng> for f32 {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&self.to_le_bytes());
        Ok(IsNull::No)
    }
}

impl Decode<'_, Dameng> for f32 {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let buf = value.as_bytes()?;
        Ok(match buf.len() {
            4 => f32::from_le_bytes(buf.try_into()?),
            8 => f64::from_le_bytes(buf.try_into()?) as f32,
            n => return Err(format!("invalid float length {n}").into()),
        })
    }
}

impl Type<Dameng> for f64 {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::double()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        matches!(ty.type_code, 7 | 8 | 31)
    }
}

impl Encode<'_, Dameng> for f64 {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&self.to_le_bytes());
        Ok(IsNull::No)
    }
}

impl Decode<'_, Dameng> for f64 {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let buf = value.as_bytes()?;
        Ok(match buf.len() {
            4 => f32::from_le_bytes(buf.try_into()?) as f64,
            8 => f64::from_le_bytes(buf.try_into()?),
            n => return Err(format!("invalid double length {n}").into()),
        })
    }
}
