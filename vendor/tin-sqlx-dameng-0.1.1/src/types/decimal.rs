use rust_decimal::Decimal;

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo, DmValueRef};
use dameng_types::{decode_dm_decimal, encode_dm_decimal};
use sqlx_core::error::BoxDynError;

impl Type<Dameng> for Decimal {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::decimal()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        matches!(ty.type_code, 9 | 20)
    }
}

impl Encode<'_, Dameng> for Decimal {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        let encoded = encode_dm_decimal(*self)
            .ok_or_else(|| format!("decimal {self} cannot be represented by DM"))?;
        buf.extend_from_slice(&encoded);
        Ok(IsNull::No)
    }
}

impl Decode<'_, Dameng> for Decimal {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let bytes = value.as_bytes()?;
        if let Some(decimal) = decode_dm_decimal(bytes) {
            return Ok(decimal);
        }
        Ok(std::str::from_utf8(bytes)?.parse()?)
    }
}
