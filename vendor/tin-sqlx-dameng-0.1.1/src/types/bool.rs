use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo, DmValueRef};
use sqlx_core::error::BoxDynError;

impl Type<Dameng> for bool {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::bit()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        matches!(ty.type_code, 1 | 21)
    }
}

impl Encode<'_, Dameng> for bool {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.push(u8::from(*self));
        Ok(IsNull::No)
    }
}

impl Decode<'_, Dameng> for bool {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        Ok(value.as_bytes()?.first().copied().unwrap_or(0) != 0)
    }
}
